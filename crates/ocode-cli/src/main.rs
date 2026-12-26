use std::path::PathBuf;
// Linked ahead of `ocode ui`.
use ocode_server as _;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use clap::{Parser, Subcommand};
use ocode_config::Config;
use ocode_core::{PrDecision, SessionId, TaskId, TaskStatus, WorkflowMode};
use ocode_protocol::{
    Command as ProtocolCommand, Event, PROTOCOL_VERSION, ServerMessage, SessionLog, decode_line,
    encode_line,
};
use ocode_runtime::{
    ChatSession, ChatStore, ChatSummary, EventSink, SessionsDb, StartTask, TaskManager,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Parser)]
#[command(name = "ocode", version, about = "Headless coding agent harness")]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "Project root (defaults to the current directory)"
    )]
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
        #[arg(
            long,
            help = "Agent profile: build, plan, general, explore, or a custom name"
        )]
        agent: Option<String>,
        #[arg(long, help = "Continue a saved chat session by id or id prefix")]
        session: Option<String>,
        #[arg(
            long = "continue",
            help = "Continue the most recent chat session, or start one"
        )]
        continue_session: bool,
    },
    #[command(about = "Talk to the agent in one conversation that keeps context")]
    Chat {
        #[arg(long, help = "Resume a saved chat session by id or id prefix")]
        resume: Option<String>,
        #[arg(long, help = "Open a specific chat session by id or id prefix")]
        session: Option<String>,
        #[arg(
            long,
            help = "Agent profile: build, plan, general, explore, or a custom name"
        )]
        agent: Option<String>,
    },
    #[command(about = "List, inspect, export, import, or delete chat sessions")]
    Session {
        #[command(subcommand)]
        action: SessionAction,
    },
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
enum SessionAction {
    #[command(about = "List saved chat sessions")]
    List {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print a saved transcript")]
    Show { id: String },
    #[command(about = "Delete a saved chat session")]
    Delete { id: String },
    #[command(about = "Rename a saved chat session")]
    Rename { id: String, title: String },
    #[command(about = "Export a session as JSON")]
    Export {
        id: String,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    #[command(about = "Import a session from a JSON export")]
    Import { file: PathBuf },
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

enum ApprovalChoice {
    Once,
    Always,
    Deny,
    RejectRest,
}

struct InteractiveApproval {
    reject_rest: std::sync::atomic::AtomicBool,
}

impl InteractiveApproval {
    fn new() -> Self {
        Self {
            reject_rest: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn clear_rejections(&self) {
        self.reject_rest
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

fn prompt_approval(description: &str, rule_preview: &str) -> ApprovalChoice {
    println!("\n{description}");
    print!("Allow? [y] once, [a] always ({rule_preview}), [n] no, [r] reject remaining: ");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return ApprovalChoice::Deny;
    }
    match line.trim().chars().next() {
        Some('y' | 'Y') => ApprovalChoice::Once,
        Some('a' | 'A') => ApprovalChoice::Always,
        Some('r' | 'R') => ApprovalChoice::RejectRest,
        _ => ApprovalChoice::Deny,
    }
}

#[async_trait::async_trait]
impl ocode_tools::ApprovalBroker for InteractiveApproval {
    async fn request(&self, request: ocode_tools::ApprovalRequest) -> ocode_core::ApprovalDecision {
        use ocode_core::ApprovalDecision;
        if self.reject_rest.load(std::sync::atomic::Ordering::Relaxed) {
            return ApprovalDecision::Deny;
        }
        let rule_preview = ocode_policy::always_rule(&request.tool, &request.subject).render();
        let description = request.description.clone();
        let preview = rule_preview.clone();
        let choice = tokio::task::spawn_blocking(move || prompt_approval(&description, &preview))
            .await
            .unwrap_or(ApprovalChoice::Deny);
        match choice {
            ApprovalChoice::Once => ApprovalDecision::Approve,
            ApprovalChoice::Always => {
                println!("(saved rule: {rule_preview})");
                ApprovalDecision::ApproveAlways
            }
            ApprovalChoice::Deny => ApprovalDecision::Deny,
            ApprovalChoice::RejectRest => {
                self.reject_rest
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                println!("(rejecting the remaining approvals in this turn)");
                ApprovalDecision::Deny
            }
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
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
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
            agent,
            session,
            continue_session,
        } => {
            let prompt = prompt.join(" ");
            if session.is_some() || continue_session {
                return run_in_session(prompt, project_root, agent, session, continue_session)
                    .await;
            }
            run_task(prompt, workflow, yes, project_root, agent).await
        }
        Command::Chat {
            resume,
            session,
            agent,
        } => chat(project_root, resume, session, agent).await,
        Command::Session { action } => session_command(action, &project_root),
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

async fn run_in_session(
    prompt: String,
    project_root: PathBuf,
    agent: Option<String>,
    session: Option<String>,
    continue_session: bool,
) -> ocode_core::Result<()> {
    let config = Arc::new(Config::load(Some(&project_root))?);
    let store = Arc::new(open_chat_store(&config, &project_root)?);
    let sink: Arc<dyn EventSink> = Arc::new(ChatPrintSink::new());
    let approval: Arc<dyn ocode_tools::ApprovalBroker> = Arc::new(InteractiveApproval::new());
    let resume = match session {
        Some(id) => Some(id),
        None if continue_session => store.list()?.into_iter().next().map(|summary| summary.id),
        None => None,
    };
    let mut chat_session = ChatSession::open_with_agent(
        config,
        project_root,
        approval,
        sink,
        store,
        resume.as_deref(),
        agent.as_deref(),
    )?;
    let stop = chat_session.send(&prompt).await?;
    println!();
    if stop == ocode_runtime::agent::AgentStop::PausedBudget {
        println!("(budget exceeded: use a new turn or raise [budgets] in config)");
    }
    println!("(session {})", chat_session.session_id());
    Ok(())
}

async fn run_task(
    prompt: String,
    workflow: Option<WorkflowMode>,
    yes: bool,
    project_root: PathBuf,
    agent: Option<String>,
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
        cwd: Some(project_root.clone()),
        agent,
    })?;

    let journal_path = project_root
        .join(".ocode")
        .join("journal")
        .join(format!("{task_id}.ndjson"));
    let mut streamed = String::new();
    let mut at_line_start = true;
    loop {
        let Some(event) = rx.recv().await else {
            break;
        };
        append_event(&journal_path, &event);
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

fn append_event(path: &std::path::Path, event: &Event) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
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

async fn chat(
    project_root: PathBuf,
    resume: Option<String>,
    session_flag: Option<String>,
    agent: Option<String>,
) -> ocode_core::Result<()> {
    let config = Arc::new(Config::load(Some(&project_root))?);
    let store = Arc::new(open_chat_store(&config, &project_root)?);
    let sink: Arc<dyn EventSink> = Arc::new(ChatPrintSink::new());
    let approval_impl = Arc::new(InteractiveApproval::new());
    let approval: Arc<dyn ocode_tools::ApprovalBroker> = approval_impl.clone();
    let resume_id = resume.or(session_flag);
    let repo = ocode_git::GitRepo::open(&project_root).ok();
    let mut undo_stack: Vec<String> = Vec::new();
    let mut redo_stack: Vec<String> = Vec::new();
    let mut last_listing: Vec<ChatSummary> = Vec::new();
    let mut session = ChatSession::open_with_agent(
        config.clone(),
        project_root.clone(),
        approval.clone(),
        sink.clone(),
        store.clone(),
        resume_id.as_deref(),
        agent.as_deref(),
    )?;
    print_chat_banner(&session);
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
        if input.starts_with('/') {
            if input == "/exit" || input == "/quit" {
                break;
            }
            if input == "/help" {
                print_chat_help();
                continue;
            }
            if input == "/clear" {
                session.clear()?;
                println!("(context cleared)");
                continue;
            }
            if input == "/undo" || input == "/redo" {
                let undo = input == "/undo";
                let Some(repo) = repo.as_ref() else {
                    println!("(not a git repository: nothing to restore)");
                    continue;
                };
                let (from, to) = if undo {
                    (&mut undo_stack, &mut redo_stack)
                } else {
                    (&mut redo_stack, &mut undo_stack)
                };
                match from.pop() {
                    Some(target) => {
                        if let Ok(Some(current)) = repo.snapshot() {
                            to.push(current);
                        }
                        match repo.restore_snapshot(&target) {
                            Ok(()) => println!(
                                "(restored the working tree; files created after that point stay)"
                            ),
                            Err(error) => println!("(restore failed: {error})"),
                        }
                    }
                    None => println!("(nothing to {})", if undo { "undo" } else { "redo" }),
                }
                continue;
            }
            if input == "/new" {
                session = ChatSession::open_with_agent(
                    config.clone(),
                    project_root.clone(),
                    approval.clone(),
                    sink.clone(),
                    store.clone(),
                    None,
                    agent.as_deref(),
                )?;
                print_chat_banner(&session);
                continue;
            }
            if input == "/sessions" {
                let list = store.list()?;
                last_listing = list.clone();
                print_session_list(&list);
                continue;
            }
            if let Some(rest) = input.strip_prefix("/resume ") {
                match resolve_session(&store, &last_listing, rest.trim()) {
                    Ok(target) => {
                        session = ChatSession::open_with_agent(
                            config.clone(),
                            project_root.clone(),
                            approval.clone(),
                            sink.clone(),
                            store.clone(),
                            Some(&target),
                            agent.as_deref(),
                        )?;
                        print_chat_banner(&session);
                    }
                    Err(error) => println!("({error})"),
                }
                continue;
            }
            if let Some(rest) = input.strip_prefix("/rename ") {
                session.rename(rest)?;
                println!("(renamed to {})", session.title());
                continue;
            }
            if let Some(rest) = input.strip_prefix("/delete ") {
                match resolve_session(&store, &last_listing, rest.trim()) {
                    Ok(target) => {
                        store.delete(&target)?;
                        println!("(deleted {target})");
                        if target == session.session_id() {
                            session = ChatSession::open_with_agent(
                                config.clone(),
                                project_root.clone(),
                                approval.clone(),
                                sink.clone(),
                                store.clone(),
                                None,
                                agent.as_deref(),
                            )?;
                            print_chat_banner(&session);
                        }
                    }
                    Err(error) => println!("({error})"),
                }
                continue;
            }
            println!("(unknown command {input}; try /help)");
            continue;
        }
        if let Some(repo) = repo.as_ref()
            && let Ok(Some(snapshot)) = repo.snapshot()
        {
            undo_stack.push(snapshot);
            redo_stack.clear();
        }
        let stop = session.send(input).await?;
        approval_impl.clear_rejections();
        println!();
        if stop == ocode_runtime::agent::AgentStop::PausedBudget {
            println!("(budget exceeded: use /clear or raise [budgets] in config)");
        }
    }
    Ok(())
}

fn open_chat_store(
    config: &Config,
    project_root: &std::path::Path,
) -> ocode_core::Result<ChatStore> {
    let db_path = ocode_config::sessions_db_path(&config.runtime.sessions_db, project_root);
    ChatStore::open(&db_path)
}

fn print_chat_banner(session: &ChatSession) {
    println!(
        "ocode chat | session {} | {}",
        session.session_id(),
        session.title()
    );
    println!(
        "/new  /sessions  /resume <id|#>  /rename <title>  /delete <id|#>  /clear  /undo  /redo  /help  /exit"
    );
}

fn print_chat_help() {
    println!("commands:");
    println!("  /new                 start a new chat session");
    println!("  /sessions            list saved sessions");
    println!("  /resume <id|#>       switch to a saved session");
    println!("  /rename <title>      rename the current session");
    println!("  /delete <id|#>       delete a saved session");
    println!("  /clear               clear the current transcript");
    println!("  /undo                restore the working tree to before the last turn");
    println!("  /redo                re-apply the tree restored by /undo");
    println!("  /exit                leave chat");
}

fn print_session_list(list: &[ChatSummary]) {
    if list.is_empty() {
        println!("no saved sessions");
        return;
    }
    for (index, summary) in list.iter().enumerate() {
        println!(
            "{:>2}. {}  {}  ({} msgs, {})",
            index + 1,
            summary.id,
            summary.title,
            summary.message_count,
            format_age(summary.updated_at)
        );
    }
}

fn resolve_session(
    store: &ChatStore,
    listing: &[ChatSummary],
    raw: &str,
) -> ocode_core::Result<String> {
    if raw.is_empty() {
        return Err(ocode_core::OcodeError::Invalid(
            "session id required".into(),
        ));
    }
    if let Ok(index) = raw.parse::<usize>()
        && let Some(summary) = listing.get(index.saturating_sub(1))
    {
        return Ok(summary.id.clone());
    }
    if store.load(raw).is_ok() {
        return Ok(raw.to_owned());
    }
    let matches: Vec<String> = store
        .list()?
        .into_iter()
        .filter(|summary| summary.id.starts_with(raw))
        .map(|summary| summary.id)
        .collect();
    match matches.len() {
        1 => Ok(matches[0].clone()),
        0 => Err(ocode_core::OcodeError::NotFound(format!(
            "chat session {raw:?}"
        ))),
        _ => Err(ocode_core::OcodeError::Invalid(format!(
            "session prefix {raw:?} is ambiguous"
        ))),
    }
}

fn format_age(updated_at_ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    let seconds = ((now - updated_at_ms).max(0) / 1000) as u64;
    if seconds < 60 {
        format!("{seconds}s ago")
    } else if seconds < 3600 {
        format!("{}m ago", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h ago", seconds / 3600)
    } else {
        format!("{}d ago", seconds / 86_400)
    }
}

fn session_command(
    action: SessionAction,
    project_root: &std::path::Path,
) -> ocode_core::Result<()> {
    let config = Config::load(Some(project_root))?;
    let store = open_chat_store(&config, project_root)?;
    match action {
        SessionAction::List { json } => {
            let list = store.list()?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".to_owned())
                );
            } else {
                print_session_list(&list);
            }
        }
        SessionAction::Show { id } => {
            let transcript = store.load(&id)?;
            println!("session {} | {}", transcript.id, transcript.title);
            for message in &transcript.messages {
                let text = message.text();
                if text.trim().is_empty() {
                    continue;
                }
                println!("[{:?}] {}", message.role, text);
            }
        }
        SessionAction::Delete { id } => {
            store.delete(&id)?;
            println!("deleted {id}");
        }
        SessionAction::Rename { id, title } => {
            store.rename(&id, &title)?;
            println!("renamed {id} to {title}");
        }
        SessionAction::Export { id, output } => {
            let json = store.export_json(&id)?;
            match output {
                Some(path) => {
                    std::fs::write(&path, json)?;
                    println!("exported {id} to {}", path.display());
                }
                None => println!("{json}"),
            }
        }
        SessionAction::Import { file } => {
            let json = std::fs::read_to_string(&file)?;
            let id = store.import_json(&json)?;
            println!("imported {id}");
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
                    agent: None,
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
            ProtocolCommand::PrConfirm { task_id, decision } => {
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

    // The manager holds the sink, which holds a sender: the writer ends once all are gone.
    drop(manager);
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
