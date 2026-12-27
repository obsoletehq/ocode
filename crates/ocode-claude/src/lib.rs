//! Claude plan provider: drives the official `claude` binary the user installed and signed in to.
//!
//! This crate never reads, stores or forwards Claude credentials, and never calls Anthropic
//! endpoints itself. Child processes are started without `ANTHROPIC_API_KEY` and
//! `ANTHROPIC_AUTH_TOKEN`.

mod process;
mod protocol;
mod session;

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use ocode_core::{
    AgentStop, ApprovalDecision, CompactionTrigger, Effort, OcodeError, PolicyMode, Result, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use session::ClaudeSession;

const QUERY_TIMEOUT: Duration = Duration::from_secs(30);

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
    /// Whether the repository's own Claude files apply: project and local settings (hooks,
    /// permission rules, env, plugins), `.mcp.json`, agents, skills and commands. Set it only for
    /// a project the user trusted.
    pub trust_project_settings: bool,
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
    /// Sessions of this handle answer one prompt and leave nothing behind.
    one_shot: bool,
}

impl ClaudeCli {
    pub fn new(bin: impl Into<String>) -> Self {
        Self {
            bin: bin.into(),
            one_shot: false,
        }
    }

    pub fn bin(&self) -> &str {
        &self.bin
    }

    pub(crate) fn extra_args(&self) -> &'static [&'static str] {
        if self.one_shot {
            &["--safe-mode", "--no-session-persistence"]
        } else {
            &[]
        }
    }

    /// `claude auth status`. A missing binary is `installed: false`, not an error.
    pub async fn auth_status(&self) -> Result<ClaudeAuthStatus> {
        let Some(version) = self.query(&["--version"]).await? else {
            return Ok(ClaudeAuthStatus::default());
        };
        let Some(status) = self.query(&["auth", "status", "--json"]).await? else {
            return Ok(ClaudeAuthStatus::default());
        };
        // Signed out, the CLI exits non-zero but still prints the status.
        let json: Value = serde_json::from_slice(&status.stdout).map_err(|_| {
            OcodeError::Llm(format!(
                "`claude auth status` printed no JSON ({}): {}",
                status.status,
                process::redact(String::from_utf8_lossy(&status.stderr).trim())
            ))
        })?;
        let text = |key: &str| json[key].as_str().map(String::from);
        Ok(ClaudeAuthStatus {
            installed: true,
            version: String::from_utf8_lossy(&version.stdout)
                .split_whitespace()
                .next()
                .map(String::from),
            logged_in: json["loggedIn"].as_bool().unwrap_or(false),
            plan: text("subscriptionType"),
            email: text("email"),
        })
    }

    /// Starts `claude auth login`; the CLI owns the whole sign-in and shares the caller's
    /// terminal.
    pub fn spawn_login(&self) -> Result<tokio::process::Child> {
        process::command(&self.bin)
            .args(["auth", "login"])
            .spawn()
            .map_err(|error| process::spawn_error(&self.bin, error))
    }

    /// One prompt, one answer, without tools, user customizations or a saved session.
    pub async fn complete(
        &self,
        prompt: &str,
        system: Option<&str>,
        model: Option<&str>,
    ) -> Result<ClaudeTurn> {
        let options = ClaudeSessionOptions {
            cwd: std::env::current_dir()?,
            model: model.map(String::from),
            effort: None,
            mode: PolicyMode::Ask,
            resume: None,
            append_system_prompt: system.map(String::from),
            disable_tools: true,
            trust_project_settings: false,
        };
        let cli = Self {
            bin: self.bin.clone(),
            one_shot: true,
        };
        let mut session = ClaudeSession::start(&cli, options).await?;
        let turn = session
            .run_turn(prompt, &mut |_| {}, &NoTools, &CancellationToken::new())
            .await?;
        session.shutdown().await;
        Ok(turn)
    }

    /// Runs a short command; `None` when the binary does not exist.
    async fn query(&self, args: &[&str]) -> Result<Option<std::process::Output>> {
        let output = process::command(&self.bin)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(QUERY_TIMEOUT, output).await {
            Err(_) => Err(OcodeError::Timeout(QUERY_TIMEOUT.as_millis() as u64)),
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Ok(Err(error)) => Err(process::spawn_error(&self.bin, error)),
            Ok(Ok(output)) => Ok(Some(output)),
        }
    }
}

struct NoTools;

#[async_trait]
impl ClaudeApprovals for NoTools {
    async fn approve(&self, _request: ClaudeApprovalRequest) -> ApprovalDecision {
        ApprovalDecision::Deny
    }
}
