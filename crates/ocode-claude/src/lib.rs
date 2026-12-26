//! Claude plan provider: drives the official `claude` binary the user installed and signed in to.
//!
//! This crate never reads, stores or forwards Claude credentials, and never calls Anthropic
//! endpoints itself. Child processes must be started without `ANTHROPIC_API_KEY`.

use std::path::PathBuf;

use async_trait::async_trait;
use ocode_core::{
    AgentStop, ApprovalDecision, CompactionTrigger, Effort, OcodeError, PolicyMode, Result, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeAuthStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub logged_in: bool,
    pub plan: Option<String>,
    pub email: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ClaudeSessionOptions {
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub mode: PolicyMode,
    /// Claude session id to continue.
    pub resume: Option<String>,
    pub append_system_prompt: Option<String>,
    /// Plain completion without any tool.
    pub disable_tools: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ThinkingDone {
        duration_ms: u64,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        id: String,
        content: String,
        is_error: bool,
    },
    Usage(Usage),
    SessionId(String),
    Compaction {
        trigger: CompactionTrigger,
        tokens_before: Option<u64>,
        tokens_after: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeApprovalRequest {
    pub tool: String,
    pub input: Value,
    pub description: Option<String>,
}

/// Answers the permission prompts of a Claude session.
#[async_trait]
pub trait ClaudeApprovals: Send + Sync {
    async fn approve(&self, request: ClaudeApprovalRequest) -> ApprovalDecision;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeTurn {
    pub text: String,
    pub usage: Usage,
    pub stop: AgentStop,
    pub session_id: Option<String>,
}

/// A request sent to a session, also while a turn is running.
#[derive(Debug, Clone, PartialEq)]
pub enum ClaudeCommand {
    SetMode(PolicyMode),
    Steer(String),
}

/// Cloneable remote control of a [`ClaudeSession`]; the session applies commands in order.
#[derive(Debug, Clone)]
pub struct ClaudeControl {
    commands: mpsc::UnboundedSender<ClaudeCommand>,
}

impl ClaudeControl {
    pub fn set_mode(&self, mode: PolicyMode) -> Result<()> {
        self.send(ClaudeCommand::SetMode(mode))
    }

    pub fn steer(&self, text: impl Into<String>) -> Result<()> {
        self.send(ClaudeCommand::Steer(text.into()))
    }

    fn send(&self, command: ClaudeCommand) -> Result<()> {
        self.commands
            .send(command)
            .map_err(|_| OcodeError::Llm("the claude session is closed".into()))
    }
}

#[derive(Debug, Clone)]
pub struct ClaudeCli {
    bin: String,
}

impl ClaudeCli {
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }

    pub fn bin(&self) -> &str {
        &self.bin
    }

    /// `claude auth status`. A missing binary is `installed: false`, not an error.
    pub async fn auth_status(&self) -> Result<ClaudeAuthStatus> {
        Err(unavailable("auth status"))
    }

    /// Starts `claude auth login`; the CLI owns the whole sign-in.
    pub fn spawn_login(&self) -> Result<tokio::process::Child> {
        Err(unavailable("login"))
    }

    /// One prompt, one answer, without tools.
    pub async fn complete(
        &self,
        _prompt: &str,
        _system: Option<&str>,
        _model: Option<&str>,
    ) -> Result<ClaudeTurn> {
        Err(unavailable("completion"))
    }
}

pub struct ClaudeSession {
    options: ClaudeSessionOptions,
    control: ClaudeControl,
    commands: mpsc::UnboundedReceiver<ClaudeCommand>,
}

impl ClaudeSession {
    pub async fn start(_cli: &ClaudeCli, _options: ClaudeSessionOptions) -> Result<Self> {
        Err(unavailable("session"))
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
        _input: &str,
        _on_event: &mut (dyn FnMut(ClaudeEvent) + Send),
        _approvals: &dyn ClaudeApprovals,
        _cancel: &CancellationToken,
    ) -> Result<ClaudeTurn> {
        while self.commands.try_recv().is_ok() {}
        Err(unavailable("turn"))
    }

    pub async fn set_mode(&mut self, mode: PolicyMode) -> Result<()> {
        self.options.mode = mode;
        Ok(())
    }
}

fn unavailable(what: &str) -> OcodeError {
    OcodeError::Llm(format!("claude plan {what} is not implemented yet"))
}
