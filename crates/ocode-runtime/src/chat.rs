//! Multi-turn chat session that keeps conversation context between user turns.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ocode_config::Config;
use ocode_core::{BudgetTracker, Message, Result, TaskId};
use ocode_exec::Executor;
use ocode_llm::LlmClient;
use ocode_policy::PolicyEngine;
use ocode_tools::{ApprovalBroker, ToolContext, ToolRegistry, TodoStore};
use tokio_util::sync::CancellationToken;

use crate::EventSink;
use crate::agent::{AgentLoopParams, AgentStop, run_agent_loop};
use crate::prompts;

pub struct ChatSession {
    task_id: TaskId,
    config: Arc<Config>,
    llm: LlmClient,
    registry: ToolRegistry,
    ctx: ToolContext,
    budget: Arc<BudgetTracker>,
    cancel: CancellationToken,
    sink: Arc<dyn EventSink>,
    system: String,
    messages: Vec<Message>,
    role: String,
    context_window: u32,
    inbox: Mutex<Vec<String>>,
}

impl ChatSession {
    pub fn new(
        config: Arc<Config>,
        project_root: PathBuf,
        approval: Arc<dyn ApprovalBroker>,
        sink: Arc<dyn EventSink>,
    ) -> Result<Self> {
        let secret_keys = config.secret_env_keys();
        let policy = Arc::new(PolicyEngine::new(
            config.policy.clone(),
            project_root.clone(),
            secret_keys.clone(),
        ));
        let executor = Arc::new(Executor::new(
            config.optimization.rtk_enabled,
            config.optimization.rtk_bin.clone(),
            config.optimization.rtk_skip_cmds.clone(),
            secret_keys,
        ));
        let ctx = ToolContext {
            workspace_root: project_root.clone(),
            project_root,
            config: config.clone(),
            policy,
            executor,
            approval,
            taste: None,
            todos: Arc::new(TodoStore::new()),
        };
        let role = if config.roles.contains_key("worker") {
            "worker".to_owned()
        } else {
            "coordinator".to_owned()
        };
        let context_window = config
            .roles
            .get(&role)
            .map(|role| role.context_window)
            .unwrap_or(200_000);
        Ok(Self {
            task_id: TaskId::new("chat"),
            llm: LlmClient::new(config.clone())?,
            registry: ToolRegistry::with_builtins(),
            budget: Arc::new(BudgetTracker::new(config.budget_limits())),
            cancel: CancellationToken::new(),
            config,
            ctx,
            sink,
            system: prompts::MAIN.to_owned(),
            messages: Vec::new(),
            role,
            context_window,
            inbox: Mutex::new(Vec::new()),
        })
    }

    pub fn history_len(&self) -> usize {
        self.messages.len()
    }

    pub fn clear(&mut self) {
        self.messages.clear();
    }

    pub async fn send(&mut self, input: &str) -> Result<AgentStop> {
        self.messages.push(Message::user(input));
        let outcome = run_agent_loop(AgentLoopParams {
            task_id: self.task_id.clone(),
            role: self.role.clone(),
            system: self.system.clone(),
            messages: std::mem::take(&mut self.messages),
            llm: &self.llm,
            registry: &self.registry,
            ctx: &self.ctx,
            config: &self.config,
            sink: &self.sink,
            budget: &self.budget,
            cancel: &self.cancel,
            max_steps: self.config.runtime.max_steps_per_task,
            context_window: self.context_window,
            inbox: &self.inbox,
            emit_deltas: true,
        })
        .await?;
        self.messages = outcome.messages;
        Ok(outcome.stop)
    }
}
