//! Tool registry, built-in tools, and shared tool context.

pub mod doctor;
mod fsutil;
mod patch;
mod todo;
mod tools;
pub mod web;

#[cfg(feature = "computer-use")]
pub mod computer_use;

#[cfg(test)]
mod tests;

pub use ocode_core::{TodoItem, TodoStatus};
pub use patch::apply_unified_diff;
pub use todo::TodoStore;
pub use tools::register_builtins;
pub use web::{SearchHit, WebClient, is_blocked_ip, register_web_tools, validate_url};

#[cfg(feature = "computer-use")]
pub use computer_use::register_computer_use;

#[cfg(all(test, not(feature = "computer-use")))]
mod feature_defaults {
    #[test]
    fn computer_use_tools_are_absent_without_the_feature() {
        let names: Vec<String> = crate::ToolRegistry::with_builtins()
            .specs()
            .into_iter()
            .map(|spec| spec.name)
            .collect();
        for name in ["ui_tree", "ui_action", "ui_screenshot"] {
            assert!(!names.contains(&name.to_owned()), "unexpected {name}");
        }
        assert!(names.contains(&"web_search".to_owned()));
        assert!(names.contains(&"web_fetch".to_owned()));
    }
}

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use ocode_config::Config;
use ocode_core::{
    ApprovalCategory, ApprovalDecision, EdgeRelation, NodeType, Result, ToolCall, ToolResult,
    ToolSpec,
};
use ocode_exec::Executor;
use ocode_policy::PolicyEngine;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub category: ApprovalCategory,
    pub description: String,
    pub command: Option<String>,
    pub tool: String,
    pub subject: String,
}

#[async_trait]
pub trait ApprovalBroker: Send + Sync {
    async fn request(&self, request: ApprovalRequest) -> ApprovalDecision;
}

#[async_trait]
pub trait TasteBridge: Send + Sync {
    async fn query(&self, query: &str, path_scope: Option<&str>, max_tokens: u32)
    -> Result<String>;

    async fn record(
        &self,
        node_type: NodeType,
        label: &str,
        payload: &str,
        relation: Option<EdgeRelation>,
        target_id: Option<&str>,
    ) -> Result<String>;
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult>;
}

/// Receives live output of a running tool as `(call_id, chunk)`.
pub type ToolOutput = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct ToolContext {
    pub workspace_root: PathBuf,
    pub project_root: PathBuf,
    pub config: Arc<Config>,
    pub policy: Arc<PolicyEngine>,
    pub executor: Arc<Executor>,
    pub approval: Arc<dyn ApprovalBroker>,
    pub taste: Option<Arc<dyn TasteBridge>>,
    pub todos: Arc<TodoStore>,
    pub output: Option<ToolOutput>,
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<(ToolSpec, Box<dyn Tool>)>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        register_builtins(&mut registry);
        registry
    }

    pub fn register(&mut self, tool: Box<dyn Tool>) {
        let spec = tool.spec();
        self.tools.push((spec, tool));
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|(spec, _)| spec.clone()).collect()
    }

    pub fn retain(&mut self, predicate: impl Fn(&str) -> bool) {
        self.tools.retain(|(spec, _)| predicate(&spec.name));
    }

    pub fn names(&self) -> Vec<String> {
        self.tools
            .iter()
            .map(|(spec, _)| spec.name.clone())
            .collect()
    }

    pub async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        match self.tools.iter().find(|(spec, _)| spec.name == call.name) {
            Some((_, tool)) => tool.execute(call, ctx).await,
            None => Ok(ToolResult::error(
                call.id.clone(),
                format!("unknown tool {:?}", call.name),
            )),
        }
    }
}
