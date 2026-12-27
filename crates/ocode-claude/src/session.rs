//! A conversation with one long-lived `claude` process, restarted with `--resume` when needed.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use ocode_core::{AgentStop, ApprovalDecision, OcodeError, PolicyMode, Result, Usage};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::process::{self, Output, Process};
use crate::protocol::{self, LaunchArgs, ToolPermission, Transcript};
use crate::{
    ClaudeApprovalRequest, ClaudeApprovals, ClaudeCli, ClaudeCommand, ClaudeControl, ClaudeEvent,
    ClaudeSessionOptions, ClaudeTurn,
};

const START_TIMEOUT: Duration = Duration::from_secs(60);
const INTERRUPT_TIMEOUT: Duration = Duration::from_secs(10);
/// Wait for more output after a result that could belong to someone else's turn.
const UNMATCHED_RESULT_GRACE: Duration = Duration::from_secs(5);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

pub struct ClaudeSession {
    cli: ClaudeCli,
    options: ClaudeSessionOptions,
    control: ClaudeControl,
    commands: mpsc::UnboundedReceiver<ClaudeCommand>,
    process: Option<Process>,
    /// Conversation to continue if the process has to be started again.
    resume: Option<String>,
    session_id: Option<String>,
    /// Mode requests still waiting for the CLI's answer.
    mode_requests: HashMap<String, PolicyMode>,
    /// Set while a turn runs; still set if its future was dropped.
    in_turn: bool,
    /// The running process is not usable for another turn.
    stale: bool,
}

type Approval<'a> = Pin<Box<dyn Future<Output = (String, ApprovalDecision)> + Send + 'a>>;

/// State of the running turn.
struct Turn<'a> {
    transcript: Transcript,
    /// Messages sent but not yet taken up by the CLI.
    queued: HashSet<String>,
    prompt: String,
    started: bool,
    interrupted: bool,
    deadline: Option<Instant>,
    /// A successful result that arrived before the prompt was taken up.
    unmatched: Option<Value>,
    /// Totals of the finished `result` messages.
    usage: Option<Usage>,
    pending: HashMap<String, ToolPermission>,
    approvals: FuturesUnordered<Approval<'a>>,
}

enum Step {
    Cancel,
    Command(ClaudeCommand),
    Approved(String, ApprovalDecision),
    Output(Output),
    Deadline,
}

impl ClaudeSession {
    /// Starts the CLI so that a missing binary or unknown session shows up at once.
    pub async fn start(cli: &ClaudeCli, options: ClaudeSessionOptions) -> Result<Self> {
        let (sender, commands) = mpsc::unbounded_channel();
        let mut session = Self {
            cli: cli.clone(),
            resume: options.resume.clone(),
            options,
            control: ClaudeControl { commands: sender },
            commands,
            process: None,
            session_id: None,
            mode_requests: HashMap::new(),
            in_turn: false,
            stale: false,
        };
        session.process = Some(session.launch().await?);
        Ok(session)
    }

    pub fn options(&self) -> &ClaudeSessionOptions {
        &self.options
    }

    pub fn control(&self) -> ClaudeControl {
        self.control.clone()
    }

    /// Runs one user turn. Cancelling `cancel` interrupts it and leaves the session usable.
    pub async fn run_turn(
        &mut self,
        input: &str,
        on_event: &mut (dyn FnMut(ClaudeEvent) + Send),
        approvals: &dyn ClaudeApprovals,
        cancel: &CancellationToken,
    ) -> Result<ClaudeTurn> {
        if cancel.is_cancelled() {
            return Ok(self.cancelled_turn(Transcript::default()));
        }
        // An abandoned turn's output must not leak into this one.
        if std::mem::take(&mut self.in_turn) | std::mem::take(&mut self.stale) {
            self.process = None;
        }
        let mut texts = vec![input.to_string()];
        while let Ok(command) = self.commands.try_recv() {
            match command {
                ClaudeCommand::SetMode(mode) => self.apply_mode(mode),
                ClaudeCommand::Steer(text) => texts.push(text),
            }
        }
        self.discard_idle_output();
        if std::mem::take(&mut self.stale) {
            self.process = None;
        }
        if self.process.is_none() {
            let launched = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(self.cancelled_turn(Transcript::default())),
                launched = self.launch() => launched?,
            };
            self.process = Some(launched);
        }

        let prompt = Uuid::now_v7().to_string();
        let mut turn = Turn {
            transcript: Transcript::default(),
            queued: HashSet::from([prompt.clone()]),
            prompt: prompt.clone(),
            started: false,
            interrupted: false,
            deadline: None,
            unmatched: None,
            usage: None,
            pending: HashMap::new(),
            approvals: FuturesUnordered::new(),
        };
        self.send(&protocol::user_message(&prompt, &texts));
        self.in_turn = true;
        let outcome = self.drive(&mut turn, on_event, approvals, cancel).await;
        self.in_turn = false;
        turn.transcript.finish_all_thinking(on_event);
        match outcome {
            Ok(stop) => {
                let usage = turn.usage.unwrap_or(turn.transcript.usage);
                Ok(ClaudeTurn {
                    text: turn.transcript.text,
                    usage,
                    stop,
                    session_id: self.session_id.clone(),
                })
            }
            Err(error) => {
                // A fresh process picks up a new login or a lifted limit.
                self.process = None;
                Err(error)
            }
        }
    }

    pub async fn set_mode(&mut self, mode: PolicyMode) -> Result<()> {
        self.apply_mode(mode);
        Ok(())
    }

    /// Lets the CLI save the conversation and exit. Dropping the session kills it instead.
    pub async fn shutdown(mut self) {
        if let Some(process) = self.process.take() {
            process.shutdown(SHUTDOWN_GRACE).await;
        }
    }

    async fn drive<'a>(
        &mut self,
        turn: &mut Turn<'a>,
        on_event: &mut (dyn FnMut(ClaudeEvent) + Send),
        approvals: &'a dyn ClaudeApprovals,
        cancel: &CancellationToken,
    ) -> Result<AgentStop> {
        loop {
            let deadline = turn.deadline;
            let Some(process) = self.process.as_mut() else {
                return Err(OcodeError::Internal("claude process is missing".into()));
            };
            let step = tokio::select! {
                biased;
                _ = cancel.cancelled(), if !turn.interrupted => Step::Cancel,
                Some(command) = self.commands.recv(), if !turn.interrupted => Step::Command(command),
                Some((id, decision)) = turn.approvals.next(), if !turn.approvals.is_empty() => {
                    Step::Approved(id, decision)
                }
                output = process.recv() => Step::Output(output),
                _ = sleep_until(deadline), if deadline.is_some() => Step::Deadline,
            };
            match step {
                Step::Cancel => {
                    turn.interrupted = true;
                    turn.deadline = Some(Instant::now() + INTERRUPT_TIMEOUT);
                    turn.pending.clear();
                    turn.approvals.clear();
                    self.send(&protocol::control_request(
                        &Uuid::now_v7().to_string(),
                        json!({"subtype": "interrupt", "cancel_queued": true}),
                    ));
                }
                Step::Command(ClaudeCommand::SetMode(mode)) => {
                    self.apply_mode(mode);
                    let answers: Vec<(String, Value)> = turn
                        .pending
                        .values()
                        .filter_map(|p| Some((p.id.clone(), p.automatic(mode)?)))
                        .collect();
                    for (id, answer) in answers {
                        turn.pending.remove(&id);
                        self.send(&answer);
                    }
                    if turn.pending.is_empty() {
                        turn.approvals.clear();
                    }
                }
                Step::Command(ClaudeCommand::Steer(text)) => {
                    let id = Uuid::now_v7().to_string();
                    self.send(&protocol::user_message(&id, &[text]));
                    turn.queued.insert(id);
                }
                Step::Approved(id, decision) => {
                    if let Some(permission) = turn.pending.remove(&id) {
                        self.send(&permission.answer(decision));
                    }
                }
                Step::Output(Output::Line(line)) => {
                    // Malformed lines are skipped.
                    let Ok(message) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if let Some(stop) = self.handle(&message, turn, on_event, approvals)? {
                        return Ok(stop);
                    }
                }
                Step::Output(Output::Closed) => {
                    let report = match self.process.take() {
                        Some(process) => process.crash_report().await,
                        None => String::new(),
                    };
                    if turn.interrupted {
                        return Ok(AgentStop::Cancelled);
                    }
                    if let Some(result) = turn.unmatched.take() {
                        return Ok(finish(turn, &result, on_event));
                    }
                    return Err(OcodeError::Llm(format!(
                        "claude exited mid-turn ({report})"
                    )));
                }
                Step::Deadline => {
                    if turn.interrupted {
                        // The CLI ignored the interrupt; the next turn resumes in a new one.
                        self.process = None;
                        return Ok(AgentStop::Cancelled);
                    }
                    if let Some(result) = turn.unmatched.take() {
                        return Ok(finish(turn, &result, on_event));
                    }
                    turn.deadline = None;
                }
            }
        }
    }

    /// Handles one message; `Some` ends the turn.
    fn handle<'a>(
        &mut self,
        message: &Value,
        turn: &mut Turn<'a>,
        on_event: &mut (dyn FnMut(ClaudeEvent) + Send),
        approvals: &'a dyn ClaudeApprovals,
    ) -> Result<Option<AgentStop>> {
        if turn.unmatched.is_some() {
            turn.deadline = Some(Instant::now() + UNMATCHED_RESULT_GRACE);
        }
        match message["type"].as_str() {
            Some("control_request") => self.control_request(message, turn, approvals),
            Some("control_response") => self.control_response(&message["response"]),
            Some("control_cancel_request") => {
                if let Some(id) = message["request_id"].as_str() {
                    turn.pending.remove(id);
                }
            }
            Some("command_lifecycle") if message["state"] == "started" => {
                if let Some(id) = message["command_uuid"].as_str() {
                    take_up(turn, id);
                }
            }
            Some("user") if message["isReplay"] == true => {
                if let Some(id) = message["uuid"].as_str() {
                    take_up(turn, id);
                }
            }
            Some("system") if message["subtype"] == "init" => {
                if let Some(id) = message["session_id"].as_str()
                    && self.session_id.as_deref() != Some(id)
                {
                    self.session_id = Some(id.to_string());
                    on_event(ClaudeEvent::SessionId(id.to_string()));
                }
            }
            Some("result") => return self.result(message, turn, on_event),
            _ => {
                if message["type"] == "assistant" && message["error"].is_null() {
                    // Only now is the conversation known to be saved and resumable.
                    self.resume = self.session_id.clone().or(self.resume.take());
                }
                turn.transcript.ingest(message, on_event);
            }
        }
        Ok(None)
    }

    fn result(
        &mut self,
        message: &Value,
        turn: &mut Turn<'_>,
        on_event: &mut (dyn FnMut(ClaudeEvent) + Send),
    ) -> Result<Option<AgentStop>> {
        let subtype = message["subtype"].as_str().unwrap_or_default();
        let failed = message["is_error"] == true
            && !matches!(subtype, "error_max_turns" | "error_max_budget_usd");
        if let Some(usage) = protocol::parse_usage(&message["usage"]) {
            protocol::add_usage(turn.usage.get_or_insert_default(), usage);
        }
        if turn.interrupted {
            return Ok(Some(AgentStop::Cancelled));
        }
        if failed {
            return Err(turn.transcript.failure(message));
        }
        self.resume = self.session_id.clone().or(self.resume.take());
        if !turn.started {
            turn.unmatched = Some(message.clone());
            turn.deadline = Some(Instant::now() + UNMATCHED_RESULT_GRACE);
            return Ok(None);
        }
        // A steer that came too late for this answer starts another one.
        if !turn.queued.is_empty() {
            return Ok(None);
        }
        Ok(Some(finish(turn, message, on_event)))
    }

    fn control_request<'a>(
        &mut self,
        message: &Value,
        turn: &mut Turn<'a>,
        approvals: &'a dyn ClaudeApprovals,
    ) {
        let Some(id) = message["request_id"].as_str() else {
            return;
        };
        let request = &message["request"];
        if request["subtype"] != "can_use_tool" {
            self.send(&protocol::control_error(id, "unsupported request"));
            return;
        }
        let permission = ToolPermission::parse(id, request);
        if turn.interrupted {
            self.send(&permission.answer(ApprovalDecision::Deny));
            return;
        }
        if let Some(answer) = permission.automatic(self.options.mode) {
            self.send(&answer);
            return;
        }
        let ask = ClaudeApprovalRequest {
            tool: permission.tool.clone(),
            input: permission.input.clone(),
            description: permission.description.clone(),
        };
        let id = permission.id.clone();
        turn.pending.insert(id.clone(), permission);
        turn.approvals
            .push(Box::pin(async move { (id, approvals.approve(ask).await) }));
    }

    fn control_response(&mut self, response: &Value) {
        let Some(mode) = response["request_id"]
            .as_str()
            .and_then(|id| self.mode_requests.remove(id))
        else {
            return;
        };
        // Bypass is also enforced here, so only a refused stricter mode matters: the next
        // turn starts a process that has it from the beginning.
        if response["subtype"] == "error" && mode != PolicyMode::Bypass {
            self.stale = true;
        }
    }

    fn apply_mode(&mut self, mode: PolicyMode) {
        if self.options.mode == mode {
            return;
        }
        self.options.mode = mode;
        if self.process.is_some() {
            let id = Uuid::now_v7().to_string();
            self.send(&protocol::control_request(
                &id,
                json!({"subtype": "set_permission_mode", "mode": protocol::mode_name(mode)}),
            ));
            self.mode_requests.insert(id, mode);
        }
    }

    fn send(&self, message: &Value) {
        if let Some(process) = &self.process {
            process.send(message);
        }
    }

    /// Output produced between turns belongs to no one.
    fn discard_idle_output(&mut self) {
        while let Some(line) = self.process.as_mut().and_then(Process::try_recv) {
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["type"] == "control_response" {
                self.control_response(&message["response"]);
            } else if message["type"] == "control_request"
                && let Some(id) = message["request_id"].as_str()
            {
                let permission = ToolPermission::parse(id, &message["request"]);
                self.send(&permission.answer(ApprovalDecision::Deny));
            }
        }
    }

    fn cancelled_turn(&self, transcript: Transcript) -> ClaudeTurn {
        ClaudeTurn {
            text: transcript.text,
            usage: transcript.usage,
            stop: AgentStop::Cancelled,
            session_id: self.session_id.clone(),
        }
    }

    /// Starts a process and waits for it to answer the `initialize` handshake.
    async fn launch(&mut self) -> Result<Process> {
        self.mode_requests.clear();
        let allow_bypass = !self.options.disable_tools;
        match self.try_launch(allow_bypass).await {
            // Running as root or a managed policy can forbid the flag altogether.
            Err(OcodeError::Llm(message))
                if allow_bypass
                    && self.options.mode != PolicyMode::Bypass
                    && message.contains("skip-permissions") =>
            {
                self.try_launch(false).await
            }
            launched => launched,
        }
    }

    async fn try_launch(&self, allow_bypass: bool) -> Result<Process> {
        let bin = self.cli.bin();
        let mut command = process::command(bin);
        command
            .current_dir(&self.options.cwd)
            .args(protocol::launch_args(&LaunchArgs {
                model: self.options.model.as_deref(),
                effort: self.options.effort,
                mode: self.options.mode,
                resume: self.resume.as_deref(),
                append_system_prompt: self.options.append_system_prompt.as_deref(),
                disable_tools: self.options.disable_tools,
                trust_project_settings: self.options.trust_project_settings,
                allow_bypass,
            }))
            .args(self.cli.extra_args());
        if !self.options.cwd.is_dir() {
            return Err(OcodeError::Invalid(format!(
                "working directory {} does not exist",
                self.options.cwd.display()
            )));
        }
        let mut process = Process::spawn(command, bin)?;
        let id = Uuid::now_v7().to_string();
        process.send(&protocol::control_request(
            &id,
            json!({"subtype": "initialize"}),
        ));
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let output = tokio::time::timeout_at(deadline, process.recv())
                .await
                .map_err(|_| OcodeError::Timeout(START_TIMEOUT.as_millis() as u64))?;
            let line = match output {
                Output::Line(line) => line,
                Output::Closed => {
                    return Err(OcodeError::Llm(format!(
                        "claude failed to start ({})",
                        process.crash_report().await
                    )));
                }
            };
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message["type"] == "control_response" && message["response"]["request_id"] == id {
                if message["response"]["subtype"] == "error" {
                    return Err(OcodeError::Llm(format!(
                        "claude failed to start: {}",
                        message["response"]["error"].as_str().unwrap_or("unknown")
                    )));
                }
                return Ok(process);
            }
            if message["type"] == "result" && message["is_error"] == true {
                return Err(Transcript::default().failure(&message));
            }
        }
    }
}

fn take_up(turn: &mut Turn<'_>, id: &str) {
    turn.queued.remove(id);
    if id == turn.prompt {
        turn.started = true;
        turn.unmatched = None;
        turn.deadline = None;
    }
}

fn finish(
    turn: &mut Turn<'_>,
    result: &Value,
    on_event: &mut (dyn FnMut(ClaudeEvent) + Send),
) -> AgentStop {
    // Local commands answer only in the result, without any stream events.
    if turn.transcript.text.is_empty()
        && let Some(text) = result["result"].as_str().filter(|text| !text.is_empty())
    {
        turn.transcript.text = text.to_string();
        on_event(ClaudeEvent::TextDelta(text.to_string()));
    }
    match result["subtype"].as_str() {
        Some("error_max_turns") => AgentStop::MaxSteps,
        Some("error_max_budget_usd") => AgentStop::PausedBudget,
        _ => AgentStop::Completed,
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}
