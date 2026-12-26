//! Multi-turn chat session with persistent transcripts, session switching, and interactive pauses.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use ocode_config::Config;
use ocode_core::{
    BudgetTracker, CompactionTrigger, ContextUsage, Effort, Message, PolicyMode, Result, TaskId,
    Usage,
};
use ocode_exec::Executor;
use ocode_llm::LlmClient;
use ocode_policy::PolicyEngine;
use ocode_protocol::Event;
use ocode_tools::{ApprovalBroker, TodoStore, ToolContext, ToolRegistry};
use tokio_util::sync::CancellationToken;

use crate::EventSink;
use crate::agent::{AgentLoopParams, AgentStop, run_agent_loop};
use crate::chat_store::{ChatStore, DEFAULT_TITLE, derive_title};
use crate::context::{self, CompactionOutcome, ContextInputs};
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

/// Controls a [`ChatSession`] from other tasks, also while a turn is running.
#[derive(Clone)]
pub struct ChatHandle {
    shared: Arc<ChatShared>,
}

struct ChatShared {
    task_id: TaskId,
    policy: Arc<PolicyEngine>,
    sink: Arc<dyn EventSink>,
    cancel: Mutex<CancellationToken>,
    inbox: Mutex<Vec<String>>,
}

impl ChatHandle {
    /// Ends the running turn; the session stays usable.
    pub fn interrupt(&self) {
        lock(&self.shared.cancel).cancel();
    }

    /// Adds a user message that the model sees before its next step.
    pub fn steer(&self, text: impl Into<String>) {
        lock(&self.shared.inbox).push(text.into());
    }

    pub fn set_mode(&self, mode: PolicyMode) {
        self.shared.policy.set_mode(mode);
        self.shared.sink.emit(Event::ModeChanged {
            task_id: self.shared.task_id.clone(),
            mode,
        });
    }

    pub fn mode(&self) -> PolicyMode {
        self.shared.policy.mode()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

pub struct ChatSession {
    task_id: TaskId,
    config: Arc<Config>,
    llm: LlmClient,
    registry: ToolRegistry,
    ctx: ToolContext,
    budget: Arc<BudgetTracker>,
    shared: Arc<ChatShared>,
    last_usage: Option<Usage>,
    sink: Arc<dyn EventSink>,
    system: String,
    messages: Vec<Message>,
    role: String,
    context_window: u32,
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
            policy: policy.clone(),
            executor,
            approval,
            taste: None,
            todos: Arc::new(TodoStore::new()),
            output: None,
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
        let task_id = TaskId::new(session_id.clone());
        let shared = Arc::new(ChatShared {
            task_id: task_id.clone(),
            policy,
            sink: sink.clone(),
            cancel: Mutex::new(CancellationToken::new()),
            inbox: Mutex::new(Vec::new()),
        });
        Ok(Self {
            task_id,
            config,
            llm,
            registry,
            ctx,
            budget: Arc::new(BudgetTracker::new(budget_limits)),
            shared,
            last_usage: None,
            sink,
            system,
            messages,
            role,
            context_window,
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
        self.last_usage = None;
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
        self.sink.emit(Event::SessionRenamed {
            task_id: self.task_id.clone(),
            title: self.title.clone(),
        });
        Ok(())
    }

    pub fn handle(&self) -> ChatHandle {
        ChatHandle {
            shared: self.shared.clone(),
        }
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Switches the model used by later turns of this session.
    pub fn set_model(&mut self, provider: &str, model: &str, effort: Option<Effort>) -> Result<()> {
        let mut config = (*self.config).clone();
        let mut role = config.roles.get(&self.role).cloned().unwrap_or_default();
        role.provider = provider.to_owned();
        role.model = model.to_owned();
        role.effort = effort.or(role.effort);
        config.roles.insert(self.role.clone(), role);
        config.validate()?;
        let config = Arc::new(config);
        self.llm = LlmClient::new(config.clone())?;
        self.ctx.config = config.clone();
        self.config = config;
        self.last_usage = None;
        self.sink.emit(Event::ModelChanged {
            task_id: self.task_id.clone(),
            model: model.to_owned(),
        });
        Ok(())
    }

    /// Folds older turns into a summary now.
    pub async fn compact(&mut self, instructions: Option<&str>) -> Result<CompactionOutcome> {
        self.sink.emit(Event::CompactionStarted {
            task_id: self.task_id.clone(),
            trigger: CompactionTrigger::Manual,
            tokens_before: self.context_usage().used_tokens,
        });
        let outcome = context::compact(
            &self.llm,
            &self.role,
            &self.messages,
            &self.system,
            instructions,
            self.config.runtime.compaction_keep_recent_turns,
        )
        .await?;
        if let Some(store) = &self.store {
            store.clear_messages(&self.session_id)?;
            store.append_messages(&self.session_id, &outcome.messages)?;
        }
        self.messages = outcome.messages.clone();
        self.persisted = self.messages.len();
        self.last_usage = None;
        self.sink.emit(Event::CompactionCompleted {
            task_id: self.task_id.clone(),
            trigger: CompactionTrigger::Manual,
            tokens_before: outcome.tokens_before,
            tokens_after: outcome.tokens_after,
            summary: outcome.summary.clone(),
        });
        Ok(outcome)
    }

    pub fn context_usage(&self) -> ContextUsage {
        let tools = self.registry.specs();
        context::compute_usage(
            ContextInputs {
                context_window: self
                    .config
                    .roles
                    .get(&self.role)
                    .map_or(self.context_window, |role| role.context_window),
                system: &self.system,
                messages: &self.messages,
                tools: &tools,
                skills: "",
                mcp_instructions: "",
                reported: self.last_usage,
            },
            &self.config.runtime,
        )
    }

    pub async fn send(&mut self, input: &str) -> Result<AgentStop> {
        let started = Instant::now();
        let cancel = CancellationToken::new();
        *lock(&self.shared.cancel) = cancel.clone();
        self.sink.emit(Event::TurnStarted {
            task_id: self.task_id.clone(),
        });
        self.sink.emit(Event::UserMessage {
            task_id: self.task_id.clone(),
            text: input.to_owned(),
        });
        self.messages.push(Message::user(input));
        let context_window = self.context_usage().context_window;
        let result = run_agent_loop(AgentLoopParams {
            task_id: self.task_id.clone(),
            role: self.role.clone(),
            system: self.system.clone(),
            messages: self.messages.clone(),
            llm: &self.llm,
            registry: &self.registry,
            ctx: &self.ctx,
            config: &self.config,
            sink: &self.sink,
            budget: &self.budget,
            cancel: &cancel,
            max_steps: self.config.runtime.max_steps_per_task,
            context_window: u32::try_from(context_window).unwrap_or(u32::MAX),
            inbox: &self.shared.inbox,
            emit_deltas: true,
            interactive: true,
        })
        .await;
        let result = result.and_then(|outcome| {
            self.messages = outcome.messages;
            self.last_usage = outcome.last_usage;
            self.persist_tail(input)?;
            Ok(outcome.stop)
        });
        self.sink.emit(Event::TurnCompleted {
            task_id: self.task_id.clone(),
            stop: *result.as_ref().unwrap_or(&AgentStop::Failed),
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            snapshot: self.budget.snapshot(),
        });
        if result.is_ok() {
            self.sink.emit(Event::ContextUsage {
                task_id: self.task_id.clone(),
                usage: self.context_usage(),
            });
        }
        result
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
