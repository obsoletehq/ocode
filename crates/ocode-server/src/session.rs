//! One open chat: its live state, the actor task that owns the `ChatSession`, and the sink and
//! approval broker that connect the runtime to the event log.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::FutureExt;
use ocode_config::Config;
use ocode_core::{
    AgentStop, ApprovalDecision, ContentBlock, ContextUsage, Effort, Message, PolicyMode, Role,
    TaskId,
};
use ocode_git::GitRepo;
use ocode_protocol::Event;
use ocode_runtime::{ApprovalRouter, ChatHandle, ChatSession, EventSink, ProtocolApprovalBroker};
use ocode_tools::{ApprovalBroker, ApprovalRequest};
use serde::Serialize;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::error::{ApiError, ApiResult};
use crate::event::{Approval, Out};
use crate::feed::{COALESCE_WINDOW, Feed};
use crate::hub::Shared;
use crate::security::random_hex;
use crate::store::{Compaction, SessionMeta};
use crate::transcript::{FOLLOW_UP, trigger_name};
use crate::util::{clip, lock};

const MAX_REMEMBERED_STEERS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Activity {
    Idle,
    Turn,
    Compacting,
    Restoring,
}

pub(crate) enum Command {
    Turn(String),
    Compact {
        instructions: Option<String>,
        cancel: CancellationToken,
    },
    SetModel {
        provider: String,
        model: String,
        effort: Option<Effort>,
        reply: oneshot::Sender<ApiResult<()>>,
    },
    Rename(String),
    Stop,
}

pub(crate) struct Actor {
    pub tx: mpsc::UnboundedSender<Command>,
    pub handle: ChatHandle,
    pub join: JoinHandle<()>,
}

pub(crate) struct State {
    pub actor: Option<Actor>,
    pub activity: Activity,
    pub meta: SessionMeta,
    pub title: String,
    pub updated_at: i64,
    pub message_count: usize,
    pub context: Option<ContextUsage>,
    pub removed: bool,
    pub last_active: Instant,
    /// Set by an interrupt, cleared when the next turn is queued.
    pub interrupted: bool,
    pub cancel_compact: CancellationToken,
    /// Messages sent into the running turn.
    pub steers: Vec<String>,
    /// Steers already announced to clients, so the runtime's own announcement is dropped.
    echoed: Vec<String>,
    /// The next user message from the runtime is the turn's input.
    expect_input: bool,
    /// Held back until the session reports idle again.
    finished: Option<Event>,
}

impl State {
    pub fn new(meta: SessionMeta, title: String, updated_at: i64, message_count: usize) -> Self {
        Self {
            actor: None,
            activity: Activity::Idle,
            meta,
            title,
            updated_at,
            message_count,
            context: None,
            removed: false,
            last_active: Instant::now(),
            interrupted: false,
            cancel_compact: CancellationToken::new(),
            steers: Vec::new(),
            echoed: Vec::new(),
            expect_input: false,
            finished: None,
        }
    }

    pub fn remember_steer(&mut self, text: &str) {
        self.steers.push(text.to_owned());
        if self.echoed.len() == MAX_REMEMBERED_STEERS {
            self.echoed.remove(0);
        }
        self.echoed.push(text.to_owned());
    }
}

/// A row of the session list.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Summary {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub provider: String,
    pub model: String,
    pub effort: Option<Effort>,
    pub mode: PolicyMode,
    pub agent: Option<String>,
    pub updated_at: i64,
    pub message_count: usize,
    pub running: bool,
    pub compacting: bool,
    pub needs_approval: bool,
}

impl Summary {
    pub fn stored(
        id: String,
        title: String,
        updated_at: i64,
        message_count: usize,
        meta: SessionMeta,
    ) -> Self {
        Self {
            id,
            title,
            cwd: meta.cwd,
            provider: meta.provider,
            model: meta.model,
            effort: meta.effort,
            mode: meta.mode,
            agent: meta.agent,
            updated_at,
            message_count,
            running: false,
            compacting: false,
            needs_approval: false,
        }
    }
}

/// Lock order: `state` before `feed`.
pub(crate) struct Session {
    pub id: String,
    pub cwd: PathBuf,
    pub state: Mutex<State>,
    pub feed: Mutex<Feed>,
    pub shared: Arc<Shared>,
}

impl Session {
    pub fn emit(self: &Arc<Self>, event: Out) {
        if lock(&self.feed).push(event) {
            let session = Arc::downgrade(self);
            self.shared.runtime.spawn(async move {
                tokio::time::sleep(COALESCE_WINDOW).await;
                if let Some(session) = session.upgrade() {
                    lock(&session.feed).flush();
                }
            });
        }
    }

    pub fn summary_of(&self, state: &State) -> Summary {
        let needs_approval = !lock(&self.feed).current().approvals.is_empty();
        Summary {
            running: state.activity == Activity::Turn,
            compacting: state.activity == Activity::Compacting,
            needs_approval,
            ..Summary::stored(
                self.id.clone(),
                state.title.clone(),
                state.updated_at,
                state.message_count,
                state.meta.clone(),
            )
        }
    }

    pub fn summary(&self) -> Summary {
        self.summary_of(&lock(&self.state))
    }

    /// Tells the sidebar subscribers that this row changed.
    pub fn notify(&self) {
        let state = lock(&self.state);
        if !state.removed {
            self.shared
                .announce("session.updated", &self.summary_of(&state));
        }
    }

    /// Starts the actor if the session has none. `state` is this session's state.
    pub fn ensure_actor<'a>(self: &Arc<Self>, state: &'a mut State) -> ApiResult<&'a Actor> {
        if state.removed {
            return Err(ApiError::not_found("the session was deleted"));
        }
        if self.shared.closing.load(Ordering::SeqCst) {
            return Err(ApiError::unavailable("the server is shutting down"));
        }
        if state
            .actor
            .as_ref()
            .is_none_or(|actor| actor.tx.is_closed())
        {
            let actor = self.start_actor(state)?;
            state.actor = Some(actor);
        }
        state
            .actor
            .as_ref()
            .ok_or_else(|| ApiError::internal("the session has no actor"))
    }

    fn start_actor(self: &Arc<Self>, state: &mut State) -> ApiResult<Actor> {
        if !self.cwd.is_dir() {
            return Err(ApiError::conflict(format!(
                "the session directory {} no longer exists",
                self.cwd.display()
            )));
        }
        let config = Arc::new(session_config(&self.shared.root, &self.cwd)?);
        let broker = Arc::new(Broker {
            session: Arc::downgrade(self),
            timeout: Duration::from_millis(config.policy.approval_timeout_ms),
        });
        // Opening the session announces mode and model; the caller holds `state` and clients
        // already know both.
        let muted = Arc::new(AtomicBool::new(true));
        let sink = Arc::new(Sink {
            session: Arc::downgrade(self),
            muted: muted.clone(),
        });
        let mut chat = ChatSession::open_with_agent(
            config,
            self.cwd.clone(),
            broker,
            sink,
            self.shared.store.clone(),
            Some(&self.id),
            state.meta.agent.as_deref(),
        )?;
        let mut model_error = None;
        let meta = &state.meta;
        if !meta.provider.is_empty()
            && !meta.model.is_empty()
            && let Err(error) = chat.set_model(&meta.provider, &meta.model, meta.effort)
        {
            model_error = Some(error.to_string());
        }
        let handle = chat.handle();
        handle.set_mode(meta.mode);
        muted.store(false, Ordering::SeqCst);
        if let Some(message) = model_error {
            self.emit(Out::Failure {
                code: "model_unavailable",
                message,
            });
        }
        state.context = Some(chat.context_usage());
        let (tx, rx) = mpsc::unbounded_channel();
        let join = self
            .shared
            .runtime
            .spawn(run_actor(Arc::downgrade(self), chat, rx));
        Ok(Actor { tx, handle, join })
    }

    async fn checkpoint(self: &Arc<Self>, label: &str) {
        let session = self.clone();
        let label = clip(label.trim(), 200);
        let work = tokio::task::spawn_blocking(move || {
            // Outside a repository there is nothing to record.
            let Ok(repo) = GitRepo::open(&session.cwd) else {
                return Ok(());
            };
            let checkpoint = repo.create_checkpoint(&session.id, &label)?;
            session.emit(Out::Checkpoint { id: checkpoint.id });
            Ok::<_, ocode_core::OcodeError>(())
        });
        // A turn must not fail because its checkpoint could not be taken.
        if let Ok(Err(error)) = work.await {
            eprintln!("ocode ui: no checkpoint for this turn: {error}");
        }
    }
}

pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

struct Sink {
    session: Weak<Session>,
    muted: Arc<AtomicBool>,
}

impl EventSink for Sink {
    fn emit(&self, event: Event) {
        if self.muted.load(Ordering::SeqCst) {
            return;
        }
        let Some(session) = self.session.upgrade() else {
            return;
        };
        let mut notify = false;
        match &event {
            Event::TurnStarted { .. } => {
                let mut state = lock(&session.state);
                state.expect_input = true;
                if state.interrupted
                    && let Some(actor) = &state.actor
                {
                    actor.handle.interrupt();
                }
            }
            Event::UserMessage { text, .. } => {
                let mut state = lock(&session.state);
                if std::mem::take(&mut state.expect_input) {
                    if text == FOLLOW_UP {
                        return;
                    }
                } else if let Some(index) = state.echoed.iter().position(|sent| sent == text) {
                    state.echoed.remove(index);
                    return;
                }
            }
            Event::TurnCompleted { .. } => {
                lock(&session.state).finished = Some(event);
                return;
            }
            Event::ThinkingDone { duration_ms, .. } => {
                let thinking = {
                    let mut feed = lock(&session.feed);
                    feed.flush();
                    feed.current().open_thinking().map(str::to_owned)
                };
                if let Some(text) = thinking
                    && let Err(error) =
                        session
                            .shared
                            .meta
                            .record_thinking(&session.id, &text, *duration_ms)
                {
                    eprintln!("ocode ui: {error}");
                }
            }
            Event::CompactionCompleted {
                trigger,
                tokens_before,
                tokens_after,
                summary,
                ..
            } => {
                let compaction = Compaction {
                    trigger: trigger_name(*trigger).to_owned(),
                    tokens_before: *tokens_before,
                    tokens_after: *tokens_after,
                    summary: summary.clone(),
                };
                // An attempt that shrank nothing left the transcript as it was.
                if tokens_after < tokens_before
                    && let Err(error) = session
                        .shared
                        .meta
                        .record_compaction(&session.id, &compaction)
                {
                    eprintln!("ocode ui: {error}");
                }
                let mut state = lock(&session.state);
                if state.activity == Activity::Compacting {
                    state.finished = Some(event);
                    return;
                }
            }
            Event::ContextUsage { usage, .. } => {
                lock(&session.state).context = Some(usage.clone());
            }
            Event::SessionRenamed { title, .. } => {
                lock(&session.state).title.clone_from(title);
                notify = true;
            }
            _ => {}
        }
        session.emit(Out::Core(event));
        if notify {
            session.notify();
        }
    }
}

/// Turns a tool's question into an approval the UI can answer, under a globally unique id.
struct Broker {
    session: Weak<Session>,
    timeout: Duration,
}

#[async_trait]
impl ApprovalBroker for Broker {
    async fn request(&self, request: ApprovalRequest) -> ApprovalDecision {
        let (Some(session), Ok(random)) = (self.session.upgrade(), random_hex(16)) else {
            return ApprovalDecision::Deny;
        };
        let public = format!("apr-{random}");
        let router = Arc::new(ApprovalRouter::new());
        let capture = Arc::new(Capture {
            session: self.session.clone(),
            public: public.clone(),
            router: router.clone(),
        });
        let task_id = TaskId::new(session.id.clone());
        let inner = ProtocolApprovalBroker::new(router, capture, task_id, self.timeout);
        let mut pending = Pending {
            session,
            public,
            decision: ApprovalDecision::Deny,
        };
        pending.decision = inner.request(request).await;
        pending.decision
    }
}

/// Withdraws the question however the request ends, dropped futures included.
struct Pending {
    session: Arc<Session>,
    public: String,
    decision: ApprovalDecision,
}

impl Drop for Pending {
    fn drop(&mut self) {
        lock(&self.session.shared.approvals).remove(&self.public);
        self.session.emit(Out::ApprovalResolved {
            request_id: self.public.clone(),
            decision: self.decision,
        });
        self.session.notify();
    }
}

struct Capture {
    session: Weak<Session>,
    public: String,
    router: Arc<ApprovalRouter>,
}

impl EventSink for Capture {
    fn emit(&self, event: Event) {
        let Event::ApprovalRequest {
            request_id,
            category,
            description,
            command,
            tool,
            rule_preview,
            ..
        } = event
        else {
            return;
        };
        let Some(session) = self.session.upgrade() else {
            self.router.resolve(&request_id, ApprovalDecision::Deny);
            return;
        };
        {
            let state = lock(&session.state);
            if state.interrupted || state.removed {
                self.router.resolve(&request_id, ApprovalDecision::Deny);
                return;
            }
            lock(&session.shared.approvals).insert(
                self.public.clone(),
                crate::hub::PendingApproval {
                    session_id: session.id.clone(),
                    router: self.router.clone(),
                    internal_id: request_id,
                },
            );
            session.emit(Out::Approval(Approval {
                request_id: self.public.clone(),
                category,
                description,
                command,
                tool,
                rule_preview,
            }));
        }
        session.notify();
    }
}

async fn run_actor(
    session: Weak<Session>,
    mut chat: ChatSession,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    while let Some(command) = commands.recv().await {
        let Some(session) = session.upgrade() else {
            break;
        };
        match command {
            Command::Turn(input) => {
                let work = AssertUnwindSafe(run_turns(&session, &mut chat, input));
                if work.catch_unwind().await.is_err() {
                    fail_actor(&session);
                    break;
                }
            }
            Command::Compact {
                instructions,
                cancel,
            } => {
                let work = AssertUnwindSafe(compact(&session, &mut chat, instructions, cancel));
                if work.catch_unwind().await.is_err() {
                    fail_actor(&session);
                    break;
                }
            }
            Command::SetModel {
                provider,
                model,
                effort,
                reply,
            } => {
                let result = chat.set_model(&provider, &model, effort);
                if result.is_ok() {
                    let mut state = lock(&session.state);
                    state.meta.provider = provider;
                    state.meta.model = model;
                    state.meta.effort = effort;
                    state.context = Some(chat.context_usage());
                }
                let _ = reply.send(result.map_err(ApiError::from));
            }
            Command::Rename(title) => {
                if let Err(error) = chat.rename(&title) {
                    session.emit(Out::Failure {
                        code: "rename_failed",
                        message: error.to_string(),
                    });
                }
            }
            Command::Stop => break,
        }
    }
}

/// A panic leaves the `ChatSession` in an unknown state: drop it and report.
fn fail_actor(session: &Arc<Session>) {
    {
        let mut state = lock(&session.state);
        state.activity = Activity::Idle;
        state.actor = None;
        state.finished = None;
        session.emit(Out::Failure {
            code: "internal",
            message: "the session stopped unexpectedly and will be reopened".into(),
        });
    }
    session.notify();
}

fn has_user_message(messages: &[Message], text: &str) -> bool {
    messages.iter().any(|message| {
        message.role == Role::User
            && message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text { text: seen } if seen == text))
    })
}

async fn run_turns(session: &Arc<Session>, chat: &mut ChatSession, mut input: String) {
    loop {
        session.checkpoint(&input).await;
        // The title is derived from the first message; a user's rename must survive that.
        let title_before = chat.title().to_owned();
        let result = chat.send(&input).await;
        let title = chat.title().to_owned();
        if title != title_before {
            lock(&session.state).title.clone_from(&title);
            session.emit(Out::Core(Event::SessionRenamed {
                task_id: TaskId::new(session.id.clone()),
                title,
            }));
        }
        let context = chat.context_usage();
        let follow_up = {
            let mut state = lock(&session.state);
            state.context = Some(context);
            state.updated_at = now_millis();
            state.message_count = chat.history_len();
            let steers = std::mem::take(&mut state.steers);
            // A message that arrived after the runtime last looked is still in its inbox.
            let follow_up = matches!(
                result,
                Ok(AgentStop::Completed | AgentStop::AwaitingInput | AgentStop::MaxSteps)
            ) && !state.interrupted
                && !session.shared.closing.load(Ordering::SeqCst)
                && steers
                    .iter()
                    .any(|text| !has_user_message(chat.messages(), text));
            if !follow_up {
                state.activity = Activity::Idle;
            }
            if let Err(error) = &result {
                session.emit(Out::Failure {
                    code: "turn_failed",
                    message: error.to_string(),
                });
            }
            if let Some(finished) = state.finished.take() {
                session.emit(Out::Core(finished));
            }
            follow_up
        };
        session.notify();
        if !follow_up {
            break;
        }
        FOLLOW_UP.clone_into(&mut input);
    }
}

async fn compact(
    session: &Arc<Session>,
    chat: &mut ChatSession,
    instructions: Option<String>,
    cancel: CancellationToken,
) {
    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => Err("compaction was interrupted".to_owned()),
        result = chat.compact(instructions.as_deref()) => {
            result.map(drop).map_err(|error| error.to_string())
        }
    };
    let context = chat.context_usage();
    {
        let mut state = lock(&session.state);
        state.activity = Activity::Idle;
        state.context = Some(context.clone());
        state.updated_at = now_millis();
        state.message_count = chat.history_len();
        match result {
            Ok(()) => {
                if let Some(finished) = state.finished.take() {
                    session.emit(Out::Core(finished));
                }
                session.emit(Out::Core(Event::ContextUsage {
                    task_id: TaskId::new(session.id.clone()),
                    usage: context,
                }));
            }
            Err(message) => session.emit(Out::Failure {
                code: "compaction_failed",
                message,
            }),
        }
    }
    session.notify();
}

/// The config a session in `cwd` runs with. A directory inside the project that has no config of
/// its own shares the project's.
pub(crate) fn session_config(root: &Path, cwd: &Path) -> ocode_core::Result<Config> {
    if cwd.starts_with(root) && !ocode_config::project_config_path(cwd).exists() {
        Config::load(Some(root))
    } else {
        Config::load(Some(cwd))
    }
}

/// Where a session works, checked before it is created.
pub(crate) fn working_directory(path: &Path) -> ApiResult<PathBuf> {
    if !path.is_absolute() {
        return Err(ApiError::invalid("cwd must be an absolute path"));
    }
    let resolved = std::fs::canonicalize(path)
        .map_err(|_| ApiError::invalid(format!("cwd {} does not exist", path.display())))?;
    if !resolved.is_dir() {
        return Err(ApiError::invalid(format!(
            "cwd {} is not a directory",
            path.display()
        )));
    }
    Ok(resolved)
}
