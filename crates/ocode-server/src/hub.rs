//! All open sessions, and the operations on them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ocode_config::Config;
use ocode_core::{ApprovalDecision, Effort, PolicyMode, TaskId};
use ocode_git::GitRepo;
use ocode_protocol::Event;
use ocode_runtime::{ApprovalRouter, ChatStore, profiles};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{broadcast, oneshot};
use tokio_util::sync::CancellationToken;

use crate::error::{ApiError, ApiResult};
use crate::event::Out;
use crate::feed::{Feed, Line};
use crate::session::{
    Activity, Actor, Command, Session, State, Summary, now_millis, session_config,
    working_directory,
};
use crate::store::{MetaStore, SessionMeta};
use crate::transcript::Transcript;
use crate::util::lock;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(15);

pub(crate) struct PendingApproval {
    pub session_id: String,
    pub router: Arc<ApprovalRouter>,
    pub internal_id: String,
}

/// Keeps a session from starting work while its files are being restored.
pub(crate) struct Restoring(Arc<Session>);

impl Drop for Restoring {
    fn drop(&mut self) {
        lock(&self.0.state).activity = Activity::Idle;
    }
}

/// What every session needs from the server.
pub(crate) struct Shared {
    /// The project the server was started in.
    pub root: PathBuf,
    pub store: Arc<ChatStore>,
    pub meta: MetaStore,
    pub approvals: Mutex<HashMap<String, PendingApproval>>,
    pub closing: AtomicBool,
    pub runtime: tokio::runtime::Handle,
    global: broadcast::Sender<Line>,
}

impl Shared {
    pub fn announce(&self, kind: &str, summary: &Summary) {
        self.publish(&json!({"type": kind, "session": summary}));
    }

    fn publish(&self, value: &serde_json::Value) {
        // Nobody listening is not an error.
        let _ = self.global.send(value.to_string().into());
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct NewSession {
    pub cwd: Option<PathBuf>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub mode: Option<PolicyMode>,
    pub agent: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct SessionPatch {
    pub title: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub mode: Option<PolicyMode>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Detail {
    #[serde(flatten)]
    pub summary: Summary,
    pub seq: u64,
    pub items: Vec<crate::transcript::Item>,
    pub pending_approvals: Vec<crate::event::Approval>,
    pub todos: Vec<ocode_core::TodoItem>,
    pub context: Option<ocode_core::ContextUsage>,
}

pub(crate) struct Hub {
    log_capacity: usize,
    pub shared: Arc<Shared>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

/// The role a chat session runs under, mirroring `ChatSession`.
pub(crate) fn chat_role(config: &Config) -> &'static str {
    if config.roles.contains_key("worker") {
        "worker"
    } else {
        "coordinator"
    }
}

fn default_meta(config: &Config, cwd: String) -> SessionMeta {
    let role = config.roles.get(chat_role(config));
    SessionMeta {
        cwd,
        provider: role.map(|role| role.provider.clone()).unwrap_or_default(),
        model: role.map(|role| role.model.clone()).unwrap_or_default(),
        effort: role.and_then(|role| role.effort),
        mode: config.policy.mode,
        agent: None,
    }
}

impl Hub {
    pub fn new(root: PathBuf, store: Arc<ChatStore>, meta: MetaStore, log_capacity: usize) -> Self {
        Self {
            log_capacity,
            shared: Arc::new(Shared {
                root,
                store,
                meta,
                approvals: Mutex::new(HashMap::new()),
                closing: AtomicBool::new(false),
                runtime: tokio::runtime::Handle::current(),
                global: broadcast::channel(256).0,
            }),
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Line> {
        self.shared.global.subscribe()
    }

    /// Settings of a session from the store, filled in for chats created elsewhere.
    fn meta_of(&self, id: &str) -> ApiResult<SessionMeta> {
        if let Some(meta) = self.shared.meta.load(id)? {
            return Ok(meta);
        }
        let cwd = self.shared.store.load(id)?.cwd;
        let path = Path::new(&cwd);
        let root = &self.shared.root;
        let config = session_config(root, if path.is_dir() { path } else { root })?;
        let meta = default_meta(&config, cwd);
        self.shared.meta.save(id, &meta)?;
        Ok(meta)
    }

    pub fn list(&self) -> ApiResult<Vec<Summary>> {
        let stored = self.shared.store.list()?;
        let open = lock(&self.sessions).clone();
        let mut summaries = Vec::with_capacity(stored.len());
        for chat in stored {
            let summary = match open.get(&chat.id) {
                Some(session) => session.summary(),
                None => match self.meta_of(&chat.id) {
                    Ok(meta) => Summary::stored(
                        chat.id,
                        chat.title,
                        chat.updated_at,
                        chat.message_count,
                        meta,
                    ),
                    // One broken record must not hide the others.
                    Err(error) => {
                        eprintln!("ocode ui: skipping session {}: {}", chat.id, error.message);
                        continue;
                    }
                },
            };
            summaries.push(summary);
        }
        summaries.sort_by_key(|summary| std::cmp::Reverse(summary.updated_at));
        Ok(summaries)
    }

    /// The session `id`, loading its transcript if it is not in memory.
    pub fn open(&self, id: &str) -> ApiResult<Arc<Session>> {
        let mut sessions = lock(&self.sessions);
        if let Some(session) = sessions.get(id) {
            lock(&session.state).last_active = Instant::now();
            return Ok(session.clone());
        }
        let transcript = self.shared.store.load(id)?;
        let meta = self.meta_of(id)?;
        let updated_at = self
            .shared
            .store
            .list()?
            .into_iter()
            .find(|chat| chat.id == id)
            .map_or_else(now_millis, |chat| chat.updated_at);
        let view = Transcript::from_messages(id, &transcript.messages, &self.shared.meta);
        let count = transcript.messages.len();
        let state = State::new(meta, transcript.title, updated_at, count);
        let session = self.session(id.to_owned(), state, view);
        sessions.insert(id.to_owned(), session.clone());
        Ok(session)
    }

    fn session(&self, id: String, state: State, view: Transcript) -> Arc<Session> {
        Arc::new(Session {
            cwd: PathBuf::from(&state.meta.cwd),
            feed: Mutex::new(Feed::new(id.clone(), view, self.log_capacity)),
            state: Mutex::new(state),
            id,
            shared: self.shared.clone(),
        })
    }

    pub fn create(&self, request: NewSession) -> ApiResult<Detail> {
        if self.shared.closing.load(Ordering::SeqCst) {
            return Err(ApiError::unavailable("the server is shutting down"));
        }
        let root = &self.shared.root;
        let cwd = working_directory(request.cwd.as_deref().unwrap_or(root))?;
        let config = session_config(root, &cwd)?;
        let mut meta = default_meta(&config, cwd.display().to_string());
        if let Some(provider) = request.provider {
            meta.provider = provider;
        }
        if let Some(model) = request.model {
            meta.model = model;
        }
        meta.effort = request.effort.or(meta.effort);
        meta.mode = request.mode.unwrap_or(meta.mode);
        if !meta.provider.is_empty() && !config.providers.contains_key(&meta.provider) {
            return Err(ApiError::invalid(format!(
                "unknown provider {:?}",
                meta.provider
            )));
        }
        if meta.provider.is_empty() != meta.model.is_empty() {
            return Err(ApiError::invalid("provider and model go together"));
        }
        if let Some(agent) = &request.agent
            && profiles::find(&cwd, agent).is_none()
        {
            return Err(ApiError::invalid(format!("unknown agent {agent:?}")));
        }
        meta.agent = request.agent;

        let chat = self.shared.store.create(&meta.cwd)?;
        self.shared.meta.save(&chat.id, &meta)?;
        let state = State::new(meta, chat.title, now_millis(), 0);
        let session = self.session(chat.id.clone(), state, Transcript::default());
        let started = session.ensure_actor(&mut lock(&session.state)).map(drop);
        if let Err(error) = started {
            self.shared.store.delete(&chat.id)?;
            self.shared.meta.delete(&chat.id)?;
            return Err(error);
        }
        lock(&self.sessions).insert(chat.id, session.clone());
        self.shared.announce("session.created", &session.summary());
        Ok(self.detail_of(&session))
    }

    /// Transcript and live state, consistent with the returned sequence number.
    pub fn detail_of(&self, session: &Arc<Session>) -> Detail {
        let state = lock(&session.state);
        let summary = session.summary_of(&state);
        let context = state.context.clone();
        let mut feed = lock(&session.feed);
        let (seq, view) = feed.view();
        Detail {
            summary,
            seq,
            items: view.items.clone(),
            pending_approvals: view.approvals.clone(),
            todos: view.todos.clone(),
            context,
        }
    }

    pub fn detail(&self, id: &str) -> ApiResult<Detail> {
        let session = self.open(id)?;
        // The context meter needs a running session; the transcript does not.
        if let Err(error) = session.ensure_actor(&mut lock(&session.state)) {
            eprintln!("ocode ui: session {id}: {}", error.message);
        }
        Ok(self.detail_of(&session))
    }

    /// Starts a turn, or steers the running one. Returns whether it steered.
    pub fn post_message(&self, id: &str, text: String) -> ApiResult<bool> {
        if text.trim().is_empty() {
            return Err(ApiError::invalid("text must not be empty"));
        }
        if self.shared.closing.load(Ordering::SeqCst) {
            return Err(ApiError::unavailable("the server is shutting down"));
        }
        let session = self.open(id)?;
        let steered = {
            let mut state = lock(&session.state);
            match state.activity {
                Activity::Compacting | Activity::Restoring => {
                    return Err(ApiError::busy("the session is compacting or restoring"));
                }
                Activity::Turn => {
                    let actor = session.ensure_actor(&mut state)?;
                    actor.handle.steer(text.clone());
                    state.remember_steer(&text);
                    session.emit(Out::User {
                        text,
                        steered: true,
                    });
                    true
                }
                Activity::Idle => {
                    let actor = session.ensure_actor(&mut state)?;
                    send(actor, Command::Turn(text))?;
                    state.activity = Activity::Turn;
                    state.interrupted = false;
                    state.updated_at = now_millis();
                    false
                }
            }
        };
        session.notify();
        Ok(steered)
    }

    pub fn interrupt(&self, id: &str) -> ApiResult<bool> {
        let session = self.open(id)?;
        Ok(self.interrupt_session(&session))
    }

    fn interrupt_session(&self, session: &Arc<Session>) -> bool {
        let interrupted = {
            let mut state = lock(&session.state);
            match state.activity {
                Activity::Idle | Activity::Restoring => false,
                Activity::Turn => {
                    state.interrupted = true;
                    if let Some(actor) = &state.actor {
                        actor.handle.interrupt();
                    }
                    true
                }
                Activity::Compacting => {
                    state.cancel_compact.cancel();
                    true
                }
            }
        };
        if interrupted {
            // A tool waiting for an answer would keep the turn alive.
            self.deny_pending(&session.id);
        }
        interrupted
    }

    pub fn compact(&self, id: &str, instructions: Option<String>) -> ApiResult<()> {
        let session = self.open(id)?;
        {
            let mut state = lock(&session.state);
            if state.activity != Activity::Idle {
                return Err(ApiError::busy("wait for the session to be idle"));
            }
            let cancel = CancellationToken::new();
            let actor = session.ensure_actor(&mut state)?;
            send(
                actor,
                Command::Compact {
                    instructions,
                    cancel: cancel.clone(),
                },
            )?;
            state.cancel_compact = cancel;
            state.activity = Activity::Compacting;
        }
        session.notify();
        Ok(())
    }

    pub async fn patch(&self, id: &str, patch: SessionPatch) -> ApiResult<Summary> {
        let session = self.open(id)?;
        let title = match &patch.title {
            Some(title) if title.trim().is_empty() => {
                return Err(ApiError::invalid("title must not be empty"));
            }
            Some(title) => Some(title.trim().to_owned()),
            None => None,
        };
        if patch.provider.is_some() || patch.model.is_some() || patch.effort.is_some() {
            self.set_model(&session, &patch).await?;
        }
        {
            let mut state = lock(&session.state);
            if let Some(mode) = patch.mode {
                state.meta.mode = mode;
                match &state.actor {
                    // The sink records the event, so the lock must be released first.
                    Some(actor) if !actor.tx.is_closed() => {
                        let handle = actor.handle.clone();
                        drop(state);
                        handle.set_mode(mode);
                        state = lock(&session.state);
                    }
                    _ => session.emit(Out::Core(Event::ModeChanged {
                        task_id: TaskId::new(session.id.clone()),
                        mode,
                    })),
                }
            }
            if let Some(title) = title {
                self.shared.store.rename(&session.id, &title)?;
                state.title.clone_from(&title);
                state.updated_at = now_millis();
                match &state.actor {
                    // Queued behind a running turn, so the derived title cannot win.
                    Some(actor) if !actor.tx.is_closed() => send(actor, Command::Rename(title))?,
                    _ => session.emit(Out::Core(Event::SessionRenamed {
                        task_id: TaskId::new(session.id.clone()),
                        title,
                    })),
                }
            }
            self.shared.meta.save(&session.id, &state.meta)?;
        }
        session.notify();
        Ok(session.summary())
    }

    async fn set_model(&self, session: &Arc<Session>, patch: &SessionPatch) -> ApiResult<()> {
        let receiver = {
            let mut state = lock(&session.state);
            if state.activity != Activity::Idle {
                return Err(ApiError::busy(
                    "the model cannot change while the session is working",
                ));
            }
            let provider = patch
                .provider
                .clone()
                .unwrap_or(state.meta.provider.clone());
            let model = patch.model.clone().unwrap_or(state.meta.model.clone());
            if provider.is_empty() || model.is_empty() {
                return Err(ApiError::invalid("provider and model are required"));
            }
            let effort = patch.effort.or(state.meta.effort);
            let (reply, receiver) = oneshot::channel();
            let actor = session.ensure_actor(&mut state)?;
            send(
                actor,
                Command::SetModel {
                    provider,
                    model,
                    effort,
                    reply,
                },
            )?;
            receiver
        };
        receiver
            .await
            .map_err(|_| ApiError::internal("the session stopped"))?
    }

    /// Reserves the session's directory for a checkpoint restore.
    pub fn begin_restore(&self, session: &Arc<Session>, root: &Path) -> ApiResult<Restoring> {
        let sessions = lock(&self.sessions);
        let shares_directory_with_work = sessions.values().any(|other| {
            other.id != session.id
                && other.cwd.starts_with(root)
                && lock(&other.state).activity != Activity::Idle
        });
        let mut state = lock(&session.state);
        if shares_directory_with_work || state.activity != Activity::Idle {
            return Err(ApiError::busy(
                "stop every session working in this directory first",
            ));
        }
        state.activity = Activity::Restoring;
        Ok(Restoring(session.clone()))
    }

    pub fn resolve_approval(&self, request_id: &str, decision: ApprovalDecision) -> ApiResult<()> {
        let pending = lock(&self.shared.approvals).remove(request_id);
        let answered =
            pending.is_some_and(|entry| entry.router.resolve(&entry.internal_id, decision));
        if answered {
            Ok(())
        } else {
            Err(ApiError::not_found("no such pending approval"))
        }
    }

    fn deny_pending(&self, session_id: &str) {
        let denied: Vec<PendingApproval> = {
            let mut approvals = lock(&self.shared.approvals);
            let ids: Vec<String> = approvals
                .iter()
                .filter(|(_, entry)| entry.session_id == session_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.iter().filter_map(|id| approvals.remove(id)).collect()
        };
        for entry in denied {
            entry
                .router
                .resolve(&entry.internal_id, ApprovalDecision::Deny);
        }
    }

    pub async fn delete(&self, id: &str) -> ApiResult<()> {
        let session = self.open(id)?;
        self.interrupt_session(&session);
        let actor = {
            let mut state = lock(&session.state);
            state.removed = true;
            state.actor.take()
        };
        if let Some(actor) = actor {
            // The actor persists its turn before it stops; deleting earlier would race that.
            stop(actor).await;
        }
        self.shared.store.delete(id)?;
        self.shared.meta.delete(id)?;
        let checkpoints = (session.cwd.clone(), id.to_owned());
        let removed = tokio::task::spawn_blocking(move || match GitRepo::open(&checkpoints.0) {
            Ok(repo) => repo.delete_checkpoints(&checkpoints.1),
            Err(_) => Ok(()),
        })
        .await;
        if let Ok(Err(error)) = removed {
            eprintln!("ocode ui: checkpoints of {id} were kept: {error}");
        }
        lock(&self.sessions).remove(id);
        let gone = json!({"type": "session.deleted", "id": id});
        self.shared.publish(&gone);
        session.emit(Out::Failure {
            code: "session_deleted",
            message: "the session was deleted".into(),
        });
        Ok(())
    }

    /// Drops sessions nobody watched or used for `idle`.
    pub fn unload_idle(&self, idle: Duration) {
        lock(&self.sessions).retain(|_, session| {
            // The map holds the only reference: no request, socket or turn is using it.
            if Arc::strong_count(session) > 1 {
                return true;
            }
            let state = lock(&session.state);
            state.activity != Activity::Idle
                || state.last_active.elapsed() < idle
                || lock(&session.feed).subscribers() > 0
        });
    }

    /// Makes idle sessions reread the configuration on their next use.
    pub fn reload_idle(&self) {
        for session in lock(&self.sessions).values() {
            let mut state = lock(&session.state);
            if state.activity == Activity::Idle {
                state.actor = None;
            }
        }
    }

    /// Interrupts every turn and waits for the transcripts to be written.
    pub async fn shutdown(&self) {
        self.shared.closing.store(true, Ordering::SeqCst);
        let sessions: Vec<_> = lock(&self.sessions).values().cloned().collect();
        let mut actors = Vec::new();
        for session in &sessions {
            self.interrupt_session(session);
            actors.extend(lock(&session.state).actor.take());
        }
        let stopped = futures_util::future::join_all(actors.into_iter().map(stop));
        if tokio::time::timeout(SHUTDOWN_GRACE, stopped).await.is_err() {
            eprintln!("ocode ui: a session did not stop in time; its last turn may be lost");
        }
    }
}

fn send(actor: &Actor, command: Command) -> ApiResult<()> {
    actor
        .tx
        .send(command)
        .map_err(|_| ApiError::internal("the session stopped"))
}

async fn stop(actor: Actor) {
    let _ = actor.tx.send(Command::Stop);
    if let Err(error) = actor.join.await {
        eprintln!("ocode ui: session task failed: {error}");
    }
}
