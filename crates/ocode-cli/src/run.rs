//! `ocode run`: one prompt, then exit.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use ocode_config::{Config, Dialect};
use ocode_core::{
    AgentStop, BudgetSnapshot, OcodeError, PolicyMode, PrDecision, TaskId, TaskStatus, WorkflowMode,
};
use ocode_protocol::Event;
use ocode_runtime::{ChatSession, EventSink, StartTask, TaskManager};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::approvals::{Asker, InteractiveApproval, Question, decision};
use crate::args::{OutputFormat, RunArgs};
use crate::turn::{ChannelSink, Driver};
use crate::{
    EXIT_BUDGET, EXIT_FAILURE, EXIT_INTERRUPTED, EXIT_MAX_STEPS, Failure, sessions, setup, ui,
};

/// How a run ended.
struct Report {
    stop: AgentStop,
    text: String,
    id: (&'static str, String),
    error: Option<String>,
    usage: Option<BudgetSnapshot>,
}

fn exit_code(stop: AgentStop) -> u8 {
    match stop {
        AgentStop::Completed | AgentStop::AwaitingInput => 0,
        AgentStop::Failed => EXIT_FAILURE,
        AgentStop::PausedBudget => EXIT_BUDGET,
        AgentStop::MaxSteps => EXIT_MAX_STEPS,
        AgentStop::Cancelled => EXIT_INTERRUPTED,
    }
}

fn result_line(report: &Report, duration_ms: u128) -> Value {
    let (key, id) = &report.id;
    let mut value = json!({
        "type": "result",
        "ok": exit_code(report.stop) == 0,
        "stop": report.stop,
        "result": report.text,
        "duration_ms": u64::try_from(duration_ms).unwrap_or(u64::MAX),
        "error": report.error,
    });
    value[*key] = json!(id);
    if let Some(usage) = report.usage {
        value["usage"] = json!(usage);
    }
    value
}

fn read_prompt(words: &[String]) -> Result<String, Failure> {
    let given = words.join(" ");
    let prompt = if given.is_empty() || given == "-" {
        if std::io::stdin().is_terminal() {
            return Err(Failure::general(
                "no prompt: pass it as an argument or pipe it on standard input",
            ));
        }
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text.trim().to_owned()
    } else {
        given
    };
    if prompt.is_empty() {
        return Err(Failure::general("the prompt is empty"));
    }
    Ok(prompt)
}

fn print_json(value: &impl serde::Serialize) {
    if let Ok(line) = serde_json::to_string(value) {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

pub async fn run(project_root: PathBuf, args: RunArgs) -> Result<u8, Failure> {
    let format = args.output_format;
    let prompt = read_prompt(&args.prompt)?;
    let config = Arc::new(setup::load(&project_root, &args.flags)?);
    let workflow = args
        .workflow
        .unwrap_or_else(|| config.default_workflow_mode());
    // The Claude CLI runs its own agent loop, which only the chat engine drives.
    let claude = config
        .role(setup::active_role(&config))
        .is_ok_and(|(provider, _)| provider.dialect == Dialect::ClaudeCli);
    let started = Instant::now();
    let chat = args.session.is_some()
        || args.continue_session
        || (claude && workflow == WorkflowMode::Direct);
    let report = if chat {
        in_session(config, project_root, prompt, &args).await?
    } else {
        task(config, project_root, prompt, workflow, &args).await?
    };
    match format {
        OutputFormat::Text => {
            if let Some(error) = &report.error {
                eprintln!("ocode: {}", ui::sanitize(error));
            }
            match report.stop {
                AgentStop::PausedBudget => {
                    eprintln!("ocode: budget exceeded; raise [budgets] in the config");
                }
                AgentStop::MaxSteps => {
                    eprintln!("ocode: step limit reached; raise runtime.max_steps_per_task");
                }
                AgentStop::Cancelled => eprintln!("ocode: interrupted"),
                _ => {}
            }
            if chat {
                eprintln!("(session {})", report.id.1);
            }
        }
        OutputFormat::Json | OutputFormat::StreamJson => {
            print_json(&result_line(&report, started.elapsed().as_millis()));
        }
    }
    Ok(exit_code(report.stop))
}

fn driver(
    events: mpsc::UnboundedReceiver<Event>,
    asker: Arc<Asker>,
    format: OutputFormat,
) -> Driver {
    let mut driver = Driver::new(events, asker);
    driver.quiet = format != OutputFormat::Text;
    driver
}

async fn in_session(
    config: Arc<Config>,
    project_root: PathBuf,
    prompt: String,
    args: &RunArgs,
) -> Result<Report, Failure> {
    let format = args.output_format;
    let store = Arc::new(sessions::open_store(&config, &project_root)?);
    let resume = match &args.session {
        Some(id) => Some(sessions::resolve(&store, &[], id)?),
        None if args.continue_session => store.list()?.into_iter().next().map(|summary| summary.id),
        None => None,
    };
    let (tx, rx) = mpsc::unbounded_channel();
    let approval = Arc::new(InteractiveApproval::default());
    let mut session = ChatSession::open_with_agent(
        config,
        project_root,
        approval.clone(),
        Arc::new(ChannelSink { tx }),
        store,
        resume.as_deref(),
        args.agent.as_deref(),
    )?;
    let handle = session.handle();
    approval.follow(handle.clone());
    let mut driver = driver(rx, approval.asker.clone(), format);
    let id = session.session_id().to_owned();
    let mut usage = None;
    let mut observe = |event: &Event| {
        if let Event::TurnCompleted { snapshot, .. } = event {
            usage = Some(*snapshot);
        }
        if format == OutputFormat::StreamJson {
            print_json(event);
        }
    };
    let stopper = handle.clone();
    let outcome = driver
        .drive(
            session.send(&prompt),
            Some(&handle),
            &move || stopper.interrupt(),
            &mut observe,
        )
        .await;
    let (stop, error) = match outcome {
        Some(Ok(stop)) => (stop, None),
        Some(Err(error)) => (AgentStop::Failed, Some(error.to_string())),
        None => (AgentStop::Cancelled, None),
    };
    let text = session
        .messages()
        .last()
        .filter(|message| message.role == ocode_core::Role::Assistant)
        .map(|message| message.text())
        .unwrap_or_default();
    Ok(Report {
        stop,
        text,
        id: ("session_id", id),
        error,
        usage,
    })
}

fn journal(path: &Path, event: &Event) {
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

/// Passes events on, answering what a task asks on the way.
struct Relay {
    manager: Arc<TaskManager>,
    asker: Arc<Asker>,
    task_id: TaskId,
    bypass: bool,
    yes: bool,
}

impl Relay {
    fn react(&self, event: &Event) {
        match event {
            Event::ApprovalRequest {
                request_id,
                description,
                command,
                rule_preview,
                ..
            } => {
                let manager = self.manager.clone();
                let asker = self.asker.clone();
                let request_id = request_id.clone();
                if self.bypass {
                    manager.resolve_approval(&request_id, ocode_core::ApprovalDecision::Approve);
                    return;
                }
                let (question, answer) = Question::permission(
                    description,
                    command.as_deref(),
                    rule_preview.as_deref().unwrap_or("this request"),
                );
                tokio::spawn(async move {
                    let answer = asker.ask(question, answer).await;
                    manager.resolve_approval(&request_id, decision(answer));
                });
            }
            Event::PrReady { task_id, summary } => {
                let manager = self.manager.clone();
                let asker = self.asker.clone();
                let task_id = task_id.clone();
                let (yes, bypass) = (self.yes, self.bypass);
                let (reply, answer) = tokio::sync::oneshot::channel();
                let question = Question {
                    title: "Open a pull request?".to_owned(),
                    body: ui::sanitize(summary),
                    options: "[y] open  [d] draft  [r] keep the worktree  [n] discard".to_owned(),
                    fallback: 'r',
                    reply,
                };
                tokio::spawn(async move {
                    let choice = if yes {
                        PrDecision::Open
                    } else if bypass {
                        // Never prompts, and opening a PR was not asked for.
                        eprintln!(
                            "ocode: pass --yes to open the pull request; the worktree is kept"
                        );
                        PrDecision::Revise
                    } else {
                        match asker.ask(question, answer).await.to_ascii_lowercase() {
                            'y' => PrDecision::Open,
                            'd' => PrDecision::OpenDraft,
                            'n' => PrDecision::Discard,
                            _ => PrDecision::Revise,
                        }
                    };
                    // The task registers for the answer only after announcing the PR.
                    while !manager.confirm_pr(&task_id, choice)
                        && !matches!(
                            manager.status_of(&task_id),
                            None | Some(
                                TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
                            )
                        )
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                });
            }
            // A paused task would wait for a `budget.continue` nobody can send here.
            Event::BudgetExceeded { task_id, .. } if *task_id == self.task_id => {
                self.manager.cancel(task_id);
            }
            _ => {}
        }
    }
}

async fn task(
    config: Arc<Config>,
    project_root: PathBuf,
    prompt: String,
    workflow: WorkflowMode,
    args: &RunArgs,
) -> Result<Report, Failure> {
    let format = args.output_format;
    let (tx, rx) = mpsc::unbounded_channel::<Event>();
    let sink: Arc<dyn EventSink> = Arc::new(ChannelSink { tx });
    let manager = TaskManager::new(config.clone(), project_root.clone(), sink)?;
    let task_id = manager.start(StartTask {
        task_id: None,
        prompt,
        mode: Some(workflow),
        cwd: Some(project_root.clone()),
        agent: args.agent.clone(),
    })?;
    let journal_path = project_root
        .join(".ocode")
        .join("journal")
        .join(format!("{task_id}.ndjson"));
    let asker = Arc::new(Asker::default());
    let relay = Relay {
        manager: manager.clone(),
        asker: asker.clone(),
        task_id: task_id.clone(),
        bypass: config.policy.mode == PolicyMode::Bypass,
        yes: args.yes,
    };
    let mut driver = driver(rx, asker, format);
    let mut streamed = false;
    let mut summary = String::new();
    let mut error = None;
    let mut over_budget = false;
    let mut observe = |event: &Event| {
        journal(&journal_path, event);
        match event {
            Event::AgentDelta { text, .. } => streamed |= !text.trim().is_empty(),
            Event::TaskCompleted { summary: done, .. } => summary = done.clone(),
            Event::TaskFailed { error: failed, .. } => error = Some(failed.clone()),
            Event::BudgetExceeded { task_id: id, .. } => over_budget |= *id == relay.task_id,
            _ => {}
        }
        if format == OutputFormat::StreamJson {
            print_json(event);
        }
        relay.react(event);
    };
    let canceller = manager.clone();
    let cancel_id = task_id.clone();
    let waited = driver
        .drive(
            manager.wait(&task_id),
            None,
            &move || {
                canceller.cancel(&cancel_id);
            },
            &mut observe,
        )
        .await;
    if format == OutputFormat::Text && !streamed && !summary.is_empty() {
        println!("{}", ui::sanitize(&summary));
    }
    let stop = match waited.flatten() {
        _ if over_budget => AgentStop::PausedBudget,
        Some(TaskStatus::Completed) => AgentStop::Completed,
        Some(TaskStatus::Cancelled) | None => AgentStop::Cancelled,
        Some(_) => AgentStop::Failed,
    };
    if stop == AgentStop::Failed && error.is_none() {
        error = Some(OcodeError::Internal("the task did not finish".into()).to_string());
    }
    Ok(Report {
        stop,
        text: summary,
        id: ("task_id", task_id.to_string()),
        error,
        usage: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_stop_has_its_exit_code_and_result_line() {
        assert_eq!(exit_code(AgentStop::Completed), 0);
        assert_eq!(exit_code(AgentStop::PausedBudget), 4);
        assert_eq!(exit_code(AgentStop::MaxSteps), 5);
        assert_eq!(exit_code(AgentStop::Cancelled), 130);
        let report = Report {
            stop: AgentStop::Failed,
            text: "t".into(),
            id: ("task_id", "t-1".into()),
            error: Some("boom".into()),
            usage: None,
        };
        let line = result_line(&report, 5);
        assert_eq!(line["ok"], false);
        assert_eq!(line["stop"], "failed");
        assert_eq!(line["task_id"], "t-1");
        assert_eq!(line["error"], "boom");
    }
}
