//! Multi-turn chat session with persistent transcripts, session switching, and interactive pauses.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ocode_config::Config;
use ocode_core::{BudgetTracker, Message, Result, TaskId};
use ocode_exec::Executor;
use ocode_llm::LlmClient;
use ocode_policy::PolicyEngine;
use ocode_tools::{ApprovalBroker, TodoStore, ToolContext, ToolRegistry};
use tokio_util::sync::CancellationToken;

use crate::EventSink;
use crate::agent::{AgentLoopParams, AgentStop, run_agent_loop};
use crate::chat_store::{ChatStore, DEFAULT_TITLE, derive_title};
use crate::profiles::{self, AgentProfile};
use crate::prompts;

fn profile_section(profile: &AgentProfile) -> String {
    if profile.prompt.is_empty() {
        String::new()
    } else {
        format!("\n\nAgent profile ({}):\n{}", profile.name, profile.prompt)
    }
}

const CHAT_ADDENDUM: &str = "## Chat mode

You are in an interactive chat. When you need the user's decision, ask in plain text and stop there: do not call tools in that turn. The user's next message resumes the conversation.";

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
    store: Option<Arc<ChatStore>>,
    session_id: String,
    title: String,
    persisted: usize,
}

impl ChatSession {
    pub fn new(
        config: Arc<Config>,
        project_root: PathBuf,
        approval: Arc<dyn ApprovalBroker>,
        sink: Arc<dyn EventSink>,
    ) -> Result<Self> {
        Self::build(config, project_root, approval, sink, None, None, None)
    }

    pub fn open(
        config: Arc<Config>,
        project_root: PathBuf,
        approval: Arc<dyn ApprovalBroker>,
        sink: Arc<dyn EventSink>,
        store: Arc<ChatStore>,
        resume: Option<&str>,
    ) -> Result<Self> {
        Self::build(
            config,
            project_root,
            approval,
            sink,
            Some(store),
            resume,
            None,
        )
    }

    pub fn open_with_agent(
        config: Arc<Config>,
        project_root: PathBuf,
        approval: Arc<dyn ApprovalBroker>,
        sink: Arc<dyn EventSink>,
        store: Arc<ChatStore>,
        resume: Option<&str>,
        agent: Option<&str>,
    ) -> Result<Self> {
        Self::build(
            config,
            project_root,
            approval,
            sink,
            Some(store),
            resume,
            agent,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        config: Arc<Config>,
        project_root: PathBuf,
        approval: Arc<dyn ApprovalBroker>,
        sink: Arc<dyn EventSink>,
        store: Option<Arc<ChatStore>>,
        resume: Option<&str>,
        agent: Option<&str>,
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
            project_root: project_root.clone(),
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
        let (session_id, title, messages, persisted) = match (&store, resume) {
            (Some(store), Some(id)) => {
                let transcript = store.load(id)?;
                let count = transcript.messages.len();
                (transcript.id, transcript.title, transcript.messages, count)
            }
            (Some(store), None) => {
                let transcript = store.create(&project_root.display().to_string())?;
                (transcript.id, transcript.title, Vec::new(), 0)
            }
            (None, _) => (
                format!(
                    "c-{}",
                    &uuid::Uuid::now_v7().to_string().replace('-', "")[..10]
                ),
                DEFAULT_TITLE.to_owned(),
                Vec::new(),
                0,
            ),
        };
        let profile =
            profiles::find(&project_root, agent.unwrap_or("build")).unwrap_or_else(|| {
                profiles::builtin()
                    .into_iter()
                    .next()
                    .expect("build profile exists")
            });
        let mut registry = ToolRegistry::with_builtins();
        profiles::filter_registry(&mut registry, &profile);
        let mut system = prompts::MAIN.to_owned();
        if let Some(instructions) = profiles::project_instructions(&project_root) {
            system.push_str("\n\nProject instructions (AGENTS.md):\n");
            system.push_str(&instructions);
        }
        system.push_str(&profile_section(&profile));
        system.push_str("\n\n");
        system.push_str(CHAT_ADDENDUM);
        let budget_limits = config.budget_limits();
        let llm = LlmClient::new(config.clone())?;
        Ok(Self {
            task_id: TaskId::new("chat"),
            config,
            llm,
            registry,
            ctx,
            budget: Arc::new(BudgetTracker::new(budget_limits)),
            cancel: CancellationToken::new(),
            sink,
            system,
            messages,
            role,
            context_window,
            inbox: Mutex::new(Vec::new()),
            store,
            session_id,
            title,
            persisted,
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn history_len(&self) -> usize {
        self.messages.len()
    }

    pub fn clear(&mut self) -> Result<()> {
        self.messages.clear();
        self.persisted = 0;
        if let Some(store) = &self.store {
            store.clear_messages(&self.session_id)?;
        }
        Ok(())
    }

    pub fn rename(&mut self, title: &str) -> Result<()> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        if let Some(store) = &self.store {
            store.rename(&self.session_id, trimmed)?;
        }
        self.title = trimmed.to_owned();
        Ok(())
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
            interactive: true,
        })
        .await?;
        self.messages = outcome.messages;
        self.persist_tail(input)?;
        Ok(outcome.stop)
    }

    fn persist_tail(&mut self, input: &str) -> Result<()> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        if self.messages.len() >= self.persisted {
            let tail = self.messages[self.persisted.min(self.messages.len())..].to_vec();
            store.append_messages(&self.session_id, &tail)?;
        } else {
            store.clear_messages(&self.session_id)?;
            store.append_messages(&self.session_id, &self.messages)?;
        }
        self.persisted = self.messages.len();
        if self.title == DEFAULT_TITLE || self.title.is_empty() {
            let title = derive_title(input);
            if !title.is_empty() {
                store.rename(&self.session_id, &title)?;
                self.title = title;
            }
        }
        Ok(())
    }
}
