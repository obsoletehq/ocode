use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use clap::{Parser, Subcommand};
use ocode_config::Config;
use ocode_core::{PrDecision, SessionId, TaskId, TaskStatus, WorkflowMode};
use ocode_protocol::{Command as ProtocolCommand, Event, PROTOCOL_VERSION, ServerMessage, SessionLog, decode_line, encode_line};
use ocode_runtime::{EventSink, SessionsDb, StartTask, TaskManager};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Parser)]
#[command(name = "ocode", version, about = "Headless coding agent harness")]
struct Cli {
    #[arg(long, global = true, help = "Project root (defaults to the current directory)")]
    project: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(about = "Inspect available tools, linkers, providers, and system resources")]
    Doctor {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Run a task directly or through the PR workflow")]
    Run {
        #[arg(trailing_var_arg = true, required = true)]
        prompt: Vec<String>,
        #[arg(long, value_parser = parse_workflow)]
        workflow: Option<WorkflowMode>,
        #[arg(long, help = "Approve the PR without prompting")]
        yes: bool,
    },
    #[command(about = "Talk to the agent in one conversation that keeps context")]
    Chat,
    #[command(about = "Serve the NDJSON protocol on stdin/stdout")]
    Serve,
    #[command(about = "Show the task journal")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove worktrees and clear interrupted tasks")]
    Cleanup {
        #[arg(long)]
        dry_run: bool,
    },
    #[command(about = "Inspect or review the taste graph")]
    Taste {
        #[command(subcommand)]
        action: TasteAction,
    },
}

#[derive(Debug, Subcommand)]
enum TasteAction {
    Pending {
        #[arg(long)]
        json: bool,
    },
    Export,
    Review {
        node_id: String,
        #[arg(long)]
        approve: bool,
    },
    Materialize,
}

struct StdoutSink {
    log: Arc<Mutex<SessionLog>>,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
}

impl EventSink for StdoutSink {
    fn emit(&self, event: Event) {
        let message = match self.log.lock() {
            Ok(mut log) => log.push(event),
            Err(_) => return,
        };
        if let Ok(line) = encode_line(&message) {
            let _ = self.tx.send(line);
        }
    }
}

struct ChannelSink {
    tx: tokio::sync::mpsc::UnboundedSender<Event>,
}

impl EventSink for ChannelSink {
    fn emit(&self, event: Event) {
        let _ = self.tx.send(event);
    }
}

struct ChatPrintSink {
    at_line_start: std::sync::atomic::AtomicBool,
}

impl ChatPrintSink {
    fn new() -> Self {
        Self {
            at_line_start: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

impl EventSink for ChatPrintSink {
    fn emit(&self, event: Event) {
        match event {
            Event::AgentDelta { text, .. } => {
                print!("{text}");
                let _ = std::io::Write::flush(&mut std::io::stdout());
                self.at_line_start
                    .store(text.ends_with('\n'), std::sync::atomic::Ordering::Relaxed);
            }
            Event::ToolCall { name, input, .. } => {
                if !self
                    .at_line_start
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    println!();
                }
                println!("{}", format_tool_call(&name, &input));
            }
            Event::TaskFailed { error, .. } => eprintln!("\n[error] {error}"),
            _ => {}
        }
    }
}

struct InteractiveApproval;

#[async_trait::async_trait]
impl ocode_tools::ApprovalBroker for InteractiveApproval {
    async fn request(&self, request: ocode_tools::ApprovalRequest) -> ocode_core::ApprovalDecision {
        let label = format!("Allow this action? {} [y/N] ", request.description);
        let approved = tokio::task::spawn_blocking(move || prompt_yes_no(&label))
            .await
            .unwrap_or(false);
        if approved {
            ocode_core::ApprovalDecision::Approve
        } else {
            ocode_core::ApprovalDecision::Deny
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let project_root = cli
        .project
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("ocode: failed to start runtime: {error}");
            return ExitCode::from(1);
        }
    };
    let result = runtime.block_on(run_cli(cli.command, project_root));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ocode: {error}");
            ExitCode::from(1)
        }
    }
}

async fn run_cli(command: Command, project_root: PathBuf) -> ocode_core::Result<()> {
    match command {
        Command::Doctor { json } => run_doctor(json, &project_root),
        Command::Run {
            prompt,
            workflow,
            yes,
        } => {
            let prompt = prompt.join(" ");
            run_task(prompt, workflow, yes, project_root).await
        }
        Command::Chat => chat(project_root).await,
        Command::Serve => serve(project_root).await,
        Command::Status { json } => status(json, &project_root),
        Command::Cleanup { dry_run } => cleanup(dry_run, &project_root),
        Command::Taste { action } => taste(action, &project_root),
    }
}

fn run_doctor(json: bool, project_root: &std::path::Path) -> ocode_core::Result<()> {
    let config = Config::load(Some(project_root))?;
    let report = ocode_tools::doctor::collect(&config, Some(project_root));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_owned())
        );
    } else {
        print!("{}", ocode_tools::doctor::render_text(&report));
    }
    Ok(())
}

async fn run_task(
    prompt: String,
    workflow: Option<WorkflowMode>,
    yes: bool,
    project_root: PathBuf,
) -> ocode_core::Result<()> {
    let config = Arc::new(Config::load(Some(&project_root))?);
    let mode = workflow.unwrap_or_else(|| config.default_workflow_mode());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
    let sink = Arc::new(ChannelSink { tx });
    let manager = TaskManager::new(config.clone(), project_root.clone(), sink)?;
    let task_id = manager.start(StartTask {
        task_id: None,
        prompt,
        mode: Some(mode),
        cwd: Some(project_root),
    })?;

    let mut streamed = String::new();
    let mut at_line_start = true;
    loop {
        let Some(event) = rx.recv().await else {
            break;
        };
        match &event {
            Event::AgentDelta { text, .. } => {
                streamed.push_str(text);
                print!("{text}");
                let _ = std::io::Write::flush(&mut std::io::stdout());
                at_line_start = text.ends_with('\n');
            }
            Event::AgentMessage { text, .. } if !text.is_empty() => {
                if !at_line_start {
                    println!();
                }
                println!("{text}");
                at_line_start = text.ends_with('\n');
            }
            Event::PrReady { task_id, summary } => {
                println!("\nPR ready:\n{summary}");
                let decision = prompt_pr_decision(yes);
                manager.confirm_pr(task_id, decision);
                at_line_start = true;
            }
            Event::TaskCompleted { summary, .. } => {
                if streamed.trim().is_empty() {
                    println!("{summary}");
                } else if !at_line_start {
                    println!();
                }
                return Ok(());
            }
            Event::TaskFailed { error, .. } => {
                println!("\nFailed: {error}");
                return Err(ocode_core::OcodeError::Internal(error.clone()));
            }
            Event::ToolCall { name, input, .. } => {
                if !at_line_start {
                    println!();
                }
                println!("{}", format_tool_call(name, input));
                at_line_start = true;
            }
            Event::ApprovalRequest {
                request_id,
                description,
                ..
            } => {
                println!("\nApproval requested: {description}");
                let approved = prompt_yes_no("Allow? [y/N] ");
                let decision = if approved {
                    ocode_core::ApprovalDecision::Approve
                } else {
                    ocode_core::ApprovalDecision::Deny
                };
                manager.resolve_approval(request_id, decision);
            }
            _ => {}
        }
    }
    let _ = task_id;
    Ok(())
}

const TOOL_PREVIEW_CHARS: usize = 80;

fn preview(value: &str) -> String {
    let line = value.lines().next().unwrap_or("").trim();
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > TOOL_PREVIEW_CHARS {
        let clipped: String = collapsed.chars().take(TOOL_PREVIEW_CHARS).collect();
        format!("{clipped}...")
    } else {
        collapsed
    }
}

fn tool_field(input: &serde_json::Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(value) = input.get(*key).and_then(|value| value.as_str()) {
            return preview(value);
        }
    }
    String::new()
}

fn format_tool_call(name: &str, input: &serde_json::Value) -> String {
    match name {
        "exec_cmd" => format!("⊹ Executing \"{}\"", tool_field(input, &["cmd"])),
        "read_file" => format!("⊹ Read {}", tool_field(input, &["path"])),
        "write_file" => format!("⊹ Write {}", tool_field(input, &["path"])),
        "apply_patch" => format!("⊹ Patch {}", tool_field(input, &["path"])),
        "search_text" => format!("⊹ Search \"{}\"", tool_field(input, &["pattern"])),
        "find_files" => {
            let pattern = tool_field(input, &["pattern"]);
            if pattern.is_empty() {
                "⊹ Find files".to_owned()
            } else {
                format!("⊹ Find files \"{pattern}\"")
            }
        }
        "search_ast" => format!("⊹ AST search \"{}\"", tool_field(input, &["pattern"])),
        "spawn_subagent" => format!("⊹ Spawn subagent \"{}\"", tool_field(input, &["goal"])),
        "message_subagent" => format!("⊹ Message subagent {}", tool_field(input, &["agent_id"])),
        "wait_subagents" => "⊹ Wait for subagents".to_owned(),
        "list_subagents" => "⊹ List subagents".to_owned(),
        "cancel_subagent" => format!("⊹ Cancel subagent {}", tool_field(input, &["agent_id"])),
        "todo_read" => "⊹ Read todos".to_owned(),
        "todo_write" => "⊹ Update todos".to_owned(),
        "todo_update" => format!("⊹ Update todo {}", tool_field(input, &["id"])),
        "config_get" => format!("⊹ Config get {}", tool_field(input, &["key"])),
        "config_set" => format!("⊹ Config set {}", tool_field(input, &["key"])),
        "doctor" => "⊹ Doctor".to_owned(),
        "taste_query" => format!("⊹ Taste query \"{}\"", tool_field(input, &["query"])),
        "taste_record" => format!("⊹ Taste record {}", tool_field(input, &["label"])),
        "web_search" => format!("⊹ Web search \"{}\"", tool_field(input, &["query"])),
        "web_fetch" => format!("⊹ Web fetch {}", tool_field(input, &["url"])),
        "ui_tree" => "⊹ Read UI tree".to_owned(),
        "ui_action" => format!("⊹ UI {}", tool_field(input, &["action"])),
        "ui_screenshot" => "⊹ Screenshot".to_owned(),
        other => format!("⊹ {other}"),
    }
}

fn prompt_pr_decision(yes: bool) -> PrDecision {
    if yes {
        return PrDecision::Open;
    }
    print!("Open PR? [y] open, [d] draft, [r] revise, [n] discard: ");
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return PrDecision::Discard;
    }
    match line.trim().chars().next() {
        Some('y' | 'Y') => PrDecision::Open,
        Some('d' | 'D') => PrDecision::OpenDraft,
        Some('r' | 'R') => PrDecision::Revise,
        _ => PrDecision::Discard,
    }
}

fn prompt_yes_no(label: &str) -> bool {
    print!("{label}");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().chars().next(), Some('y' | 'Y'))
}

async fn chat(project_root: PathBuf) -> ocode_core::Result<()> {
    let config = Arc::new(Config::load(Some(&project_root))?);
    let sink: Arc<dyn EventSink> = Arc::new(ChatPrintSink::new());
    let approval: Arc<dyn ocode_tools::ApprovalBroker> = Arc::new(InteractiveApproval);
    let mut session = ocode_runtime::ChatSession::new(config, project_root, approval, sink)?;
    println!("ocode chat. Type a message, /clear to reset context, /exit to quit.");
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        print!("> ");
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let Some(line) = lines.next_line().await? else {
            break;
        };
        let input = line.trim();
        if input.is_empty() {
            continue;
        }
        match input {
            "/exit" | "/quit" => break,
            "/clear" => {
                session.clear();
                println!("(context cleared)");
                continue;
            }
            _ => {}
        }
        let stop = session.send(input).await?;
        println!();
        if stop == ocode_runtime::agent::AgentStop::PausedBudget {
            println!("(budget exceeded: use /clear or raise [budgets] in config)");
        }
    }
    Ok(())
}

async fn serve(project_root: PathBuf) -> ocode_core::Result<()> {
    let config = Arc::new(Config::load(Some(&project_root))?);
    let log = Arc::new(Mutex::new(SessionLog::default()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let sink = Arc::new(StdoutSink {
        log: log.clone(),
        tx: tx.clone(),
    });
    let session_id = SessionId::new(format!("s-{}", &uuid::Uuid::now_v7().to_string()[..8]));
    sink.emit(Event::SessionStarted {
        session_id: session_id.clone(),
        protocol_version: PROTOCOL_VERSION,
    });

    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    });

    let manager = TaskManager::new(config, project_root, sink.clone())?;
    let _ = manager.reconcile();

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let command: ProtocolCommand = match decode_line(&line) {
            Ok(command) => command,
            Err(error) => {
                sink.emit(Event::Error {
                    code: "invalid_command".into(),
                    message: error.to_string(),
                });
                continue;
            }
        };
        match command {
            ProtocolCommand::TaskStart {
                task_id,
                prompt,
                mode,
                cwd,
            } => {
                let request = StartTask {
                    task_id,
                    prompt,
                    mode,
                    cwd: cwd.map(PathBuf::from),
                };
                if let Err(error) = manager.start(request) {
                    sink.emit(Event::Error {
                        code: "task_start_failed".into(),
                        message: error.to_string(),
                    });
                }
            }
            ProtocolCommand::TaskCancel { task_id } => {
                if !manager.cancel(&task_id) {
                    sink.emit(Event::Error {
                        code: "unknown_task".into(),
                        message: format!("no such task {task_id}"),
                    });
                }
            }
            ProtocolCommand::ApprovalRespond {
                request_id,
                decision,
            } => {
                manager.resolve_approval(&request_id, decision);
            }
            ProtocolCommand::PrConfirm {
                task_id,
                decision,
            } => {
                manager.confirm_pr(&task_id, decision);
            }
            ProtocolCommand::SessionResume {
                session_id: resume_id,
                last_seq,
            } => {
                let replayed: Vec<ServerMessage> = log
                    .lock()
                    .map(|log| log.replay_after(last_seq))
                    .unwrap_or_default();
                let count = replayed.len() as u64;
                for message in replayed {
                    if let Ok(line) = encode_line(&message) {
                        let _ = tx.send(line);
                    }
                }
                sink.emit(Event::SessionResumed {
                    session_id: resume_id,
                    from_seq: last_seq,
                    replayed: count,
                });
            }
            ProtocolCommand::BudgetContinue {
                task_id,
                extra_tokens,
                extra_cost_usd,
            } => {
                manager.continue_budget(&task_id, extra_tokens, extra_cost_usd);
            }
            ProtocolCommand::StatusGet { task_id } => {
                for summary in manager.summaries() {
                    if task_id.as_ref().is_none_or(|id| id == &summary.id) {
                        sink.emit(Event::TaskStatus {
                            task_id: summary.id,
                            status: summary.status,
                        });
                    }
                }
            }
            ProtocolCommand::Shutdown => break,
        }
    }

    drop(sink);
    drop(tx);
    let _ = writer.await;
    Ok(())
}

fn status(json: bool, project_root: &std::path::Path) -> ocode_core::Result<()> {
    let config = Config::load(Some(project_root))?;
    let db_path = ocode_config::sessions_db_path(&config.runtime.sessions_db, project_root);
    let db = SessionsDb::open(&db_path)?;
    let _ = db.reconcile()?;
    let records = db.list()?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&records).unwrap_or_else(|_| "[]".to_owned())
        );
        return Ok(());
    }
    if records.is_empty() {
        println!("no tasks recorded");
        return Ok(());
    }
    for record in records {
        println!(
            "{}  {:<12}  {}",
            record.id,
            status_label(record.status),
            record.worktree.unwrap_or_default()
        );
    }
    Ok(())
}

fn status_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Working => "working",
        TaskStatus::Testing => "testing",
        TaskStatus::Reviewing => "reviewing",
        TaskStatus::Fixing => "fixing",
        TaskStatus::PausedBudget => "paused_budget",
        TaskStatus::Interrupted => "interrupted",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
    }
}

fn cleanup(dry_run: bool, project_root: &std::path::Path) -> ocode_core::Result<()> {
    let config = Config::load(Some(project_root))?;
    let worktree_dir = project_root.join(&config.runtime.worktree_dir);
    let repo = ocode_git::GitRepo::open(project_root).ok();
    let db_path = ocode_config::sessions_db_path(&config.runtime.sessions_db, project_root);
    let db = SessionsDb::open(&db_path)?;
    let interrupted = db.interrupted()?;
    if dry_run {
        println!(
            "would clean worktrees under {} and clear {} interrupted task(s)",
            worktree_dir.display(),
            interrupted.len()
        );
        return Ok(());
    }
    if let Some(repo) = repo {
        let report = repo.cleanup(&worktree_dir)?;
        println!(
            "removed {} worktree(s), deleted {} branch(es)",
            report.removed_worktrees.len(),
            report.deleted_branches.len()
        );
    }
    for record in interrupted {
        db.remove(&record.id)?;
    }
    Ok(())
}

fn taste(action: TasteAction, project_root: &std::path::Path) -> ocode_core::Result<()> {
    let config = Config::load(Some(project_root))?;
    let store = ocode_taste::TasteStore::open(&config.taste, project_root)?;
    match action {
        TasteAction::Pending { json } => {
            let nodes = store.pending()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&nodes).unwrap_or_else(|_| "[]".to_owned())
                );
            } else if nodes.is_empty() {
                println!("no pending taste nodes");
            } else {
                for node in nodes {
                    println!("{}  {}: {}", node.id, node.label, node.payload);
                }
            }
        }
        TasteAction::Export => {
            print!("{}", store.export_md()?);
        }
        TasteAction::Review { node_id, approve } => {
            store.review(&node_id, approve)?;
            println!(
                "{} {}",
                node_id,
                if approve { "approved" } else { "rejected" }
            );
        }
        TasteAction::Materialize => {
            store.materialize_project()?;
            println!("materialized project taste graph");
        }
    }
    Ok(())
}

fn parse_workflow(value: &str) -> Result<WorkflowMode, String> {
    match value {
        "direct" => Ok(WorkflowMode::Direct),
        "pr" => Ok(WorkflowMode::Pr),
        other => Err(format!("expected direct or pr, got {other:?}")),
    }
}

#[allow(dead_code)]
fn parse_task_id(value: &str) -> TaskId {
    TaskId::new(value)
}
