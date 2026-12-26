//! MCP client over stdio and streamable HTTP.
//!
//! The caller decides which servers may start: pass the result of
//! `ocode_config::Config::mcp_servers`, which leaves out untrusted project servers.
//!
//! Speaks protocol revision 2026-07-28 (stateless, `server/discover`) and falls back to the
//! `initialize` handshake for 2025-11-25 and earlier.
//!
//! `${NAME}` in a server's `env` and `headers` values is replaced by the environment variable of
//! that name, so secrets can stay out of the config file.

mod content;
mod http;
mod manager;
mod names;
mod process;
mod protocol;
mod secrets;
mod session;
mod stdio;
mod transport;

pub use manager::McpManager;
pub use protocol::{LATEST_PROTOCOL_VERSION, SUPPORTED_PROTOCOL_VERSIONS};

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl McpTool {
    /// Name under which the tool is offered to a model: `mcp__server__tool`.
    ///
    /// Always matches `^[a-zA-Z0-9_-]{1,64}$`. Names that had to be rewritten or shortened end in
    /// a hash of the original server and tool, so two tools never share a name.
    pub fn qualified_name(&self) -> String {
        names::qualified(&self.server, &self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCallResult {
    pub content: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpState {
    Connected,
    Disabled,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub state: McpState,
    pub tools: usize,
    pub error: Option<String>,
}

/// Limits and timeouts of a [`McpManager`].
#[derive(Debug, Clone)]
pub struct McpOptions {
    /// Whole connection attempt of one server: start, negotiation and first tool list.
    pub connect_timeout: Duration,
    /// Silence after which a stdio server that ignores `server/discover` is also sent `initialize`.
    pub probe_timeout: Duration,
    /// Longest silence during a tool call. A progress notification starts it again.
    pub call_timeout: Duration,
    /// Longest a tool call may take, progress or not.
    pub max_call_duration: Duration,
    /// Pause before the single automatic reconnect.
    pub reconnect_backoff: Duration,
    /// Largest tool result handed back; longer ones lose their middle.
    pub max_output_bytes: usize,
    /// Largest single message accepted from a server.
    pub max_message_bytes: usize,
}

impl Default for McpOptions {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(30),
            probe_timeout: Duration::from_secs(5),
            call_timeout: Duration::from_secs(120),
            max_call_duration: Duration::from_secs(600),
            reconnect_backoff: Duration::from_secs(1),
            max_output_bytes: 64 * 1024,
            max_message_bytes: 8 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct McpProgress {
    pub progress: f64,
    pub total: Option<f64>,
    pub message: Option<String>,
}

/// Per-call settings. Dropping the future of a call cancels it as well.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    pub cancel: Option<CancellationToken>,
    /// Overrides [`McpOptions::call_timeout`].
    pub timeout: Option<Duration>,
    pub progress: Option<mpsc::UnboundedSender<McpProgress>>,
}
