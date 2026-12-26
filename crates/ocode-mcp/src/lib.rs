//! MCP client over stdio and streamable HTTP.
//!
//! The caller decides which servers may start: pass the result of
//! `ocode_config::Config::mcp_servers`, which leaves out untrusted project servers.

use std::collections::BTreeMap;

use ocode_config::McpServerConfig;
use ocode_core::{OcodeError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub server: String,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

impl McpTool {
    /// Name under which the tool is offered to a model: `mcp__server__tool`.
    pub fn qualified_name(&self) -> String {
        format!("mcp__{}__{}", self.server, self.name)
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

#[derive(Debug, Default)]
pub struct McpManager {
    tools: Vec<McpTool>,
    status: Vec<McpServerStatus>,
}

impl McpManager {
    /// Connects every enabled server. One server failing shows up in [`McpManager::status`].
    pub async fn connect(servers: &BTreeMap<String, McpServerConfig>) -> Result<Self> {
        if servers.values().any(|server| server.enabled) {
            return Err(OcodeError::Tool("mcp client is not implemented yet".into()));
        }
        Ok(Self::default())
    }

    pub fn tools(&self) -> Vec<McpTool> {
        self.tools.clone()
    }

    pub async fn call(&self, server: &str, tool: &str, _args: Value) -> Result<McpCallResult> {
        Err(OcodeError::NotFound(format!("mcp tool {server}/{tool}")))
    }

    /// `(server, instructions)` for every server that sent instructions.
    pub fn instructions(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    pub fn status(&self) -> Vec<McpServerStatus> {
        self.status.clone()
    }

    pub async fn shutdown(&self) {}
}
