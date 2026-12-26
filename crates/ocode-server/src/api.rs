//! HTTP handlers.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::StreamExt;
use ocode_claude::ClaudeCli;
use ocode_config::{Config, Dialect, global_config_path};
use ocode_core::{ApprovalDecision, Effort, PolicyMode};
use ocode_git::{DiffBase, GitRepo, RestoreReport, repo_info};
use ocode_protocol::PROTOCOL_VERSION;
use ocode_runtime::profiles;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::App;
use crate::error::{ApiError, ApiJson, ApiQuery, ApiResult, blocking};
use crate::hub::{NewSession, SessionPatch, chat_role};
use crate::session::{Session, session_config, working_directory};
use crate::{assets, files, security, settings, trust, ws};

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_DRAINED_BYTES: u64 = 16 * 1024 * 1024;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_FILE_RESULTS: usize = 50;
const MAX_FILE_RESULTS: usize = 200;

type Reply = ApiResult<axum::Json<Value>>;

fn reply(value: impl serde::Serialize) -> Reply {
    serde_json::to_value(value)
        .map(axum::Json)
        .map_err(|error| ApiError::internal(error.to_string()))
}

pub(crate) fn router(app: Arc<App>) -> Router {
    let guard = axum::middleware::from_fn_with_state(app.security.clone(), security::guard);
    Router::new()
        .route("/api/auth", post(sign_in))
        .route("/api/state", get(state))
        .route("/api/sessions", get(list).post(create))
        .route(
            "/api/sessions/{id}",
            get(detail).patch(patch).delete(delete),
        )
        .route("/api/sessions/{id}/messages", post(message))
        .route("/api/sessions/{id}/interrupt", post(interrupt))
        .route("/api/sessions/{id}/compact", post(compact))
        .route("/api/sessions/{id}/context", get(context))
        .route("/api/sessions/{id}/diff", get(diff))
        .route("/api/sessions/{id}/checkpoints", get(checkpoints))
        .route(
            "/api/sessions/{id}/checkpoints/{checkpoint}/restore",
            post(restore),
        )
        .route("/api/sessions/{id}/revert", post(revert))
        .route("/api/approvals/{request_id}", post(approve))
        .route("/api/models", get(models))
        .route("/api/files", get(find_files))
        .route("/api/auth/providers", get(providers))
        .route("/api/auth/claude/login", get(login_status).post(login))
        .route("/api/auth/claude/login/cancel", post(login_cancel))
        .route("/api/settings", get(read_settings).patch(write_settings))
        .route("/api/trust", get(read_trust).post(grant_trust))
        .route("/api/ws", get(ws::upgrade))
        .method_not_allowed_fallback(wrong_method)
        .fallback(static_file)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn(refuse_oversized))
        .layer(guard)
        .with_state(app)
}

/// Refuses a declared oversized body. A moderately oversized one is read and discarded
/// first: closing while the client is still sending would lose the answer. It runs behind the
/// guard, keeps nothing in memory and is bounded in size and time.
async fn refuse_oversized(request: Request, next: Next) -> Response {
    let declared = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    let Some(length) = declared.filter(|length| *length > MAX_BODY_BYTES as u64) else {
        return next.run(request).await;
    };
    if length <= MAX_DRAINED_BYTES {
        let mut body = request.into_body().into_data_stream();
        let drain = async { while let Some(Ok(_)) = body.next().await {} };
        // A client that stalls gets the answer anyway.
        let _ = tokio::time::timeout(DRAIN_TIMEOUT, drain).await;
    }
    ApiError::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "payload_too_large",
        format!("the request body is larger than {MAX_BODY_BYTES} bytes"),
    )
    .into_response()
}

async fn wrong_method() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "this endpoint does not accept that method",
    )
}

async fn static_file(State(app): State<Arc<App>>, request: Request) -> Response {
    assets::respond(
        app.assets.as_deref(),
        request.method(),
        request.uri(),
        request.headers(),
    )
    .await
}

#[derive(Deserialize)]
struct SignIn {
    token: String,
}

async fn sign_in(
    State(app): State<Arc<App>>,
    headers: header::HeaderMap,
    ApiJson(body): ApiJson<SignIn>,
) -> ApiResult<Response> {
    if app.security.is_authenticated(&headers) {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    let cookie = app.security.exchange(&body.token).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "the sign-in token is wrong or was already used",
        )
    })?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

async fn state(State(app): State<Arc<App>>) -> Reply {
    blocking(move || {
        let config = Config::load(Some(&app.root))?;
        let git = repo_info(&app.root);
        let role = config.roles.get(chat_role(&config));
        let providers: Vec<Value> = config
            .providers
            .iter()
            .map(|(name, provider)| json!({"name": name, "dialect": provider.dialect}))
            .collect();
        let agents: Vec<Value> = profiles::load(&app.root)
            .into_iter()
            .map(|agent| {
                json!({
                    "name": agent.name,
                    "description": agent.description,
                    "subagent": agent.is_subagent,
                })
            })
            .collect();
        reply(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "protocol_version": PROTOCOL_VERSION,
            "project": {
                "root": app.root.display().to_string(),
                "name": app.root.file_name().map(|name| name.to_string_lossy()),
                "branch": git.branch.clone(),
            },
            "git": git,
            "providers": providers,
            "modes": PolicyMode::ALL.iter().map(|mode| mode.as_str()).collect::<Vec<_>>(),
            "efforts": Effort::ALL.iter().map(|effort| effort.as_str()).collect::<Vec<_>>(),
            "agents": agents,
            "defaults": {
                "provider": role.map(|role| &role.provider),
                "model": role.map(|role| &role.model),
                "effort": role.and_then(|role| role.effort),
                "mode": config.policy.mode,
                "auto_compact": config.runtime.auto_compact,
            },
        }))
    })
    .await
}

async fn list(State(app): State<Arc<App>>) -> Reply {
    blocking(move || reply(json!({"sessions": app.hub.list()?}))).await
}

async fn create(
    State(app): State<Arc<App>>,
    ApiJson(body): ApiJson<NewSession>,
) -> ApiResult<Response> {
    let created = blocking(move || app.hub.create(body)).await?;
    Ok((StatusCode::CREATED, reply(created)?).into_response())
}

async fn detail(State(app): State<Arc<App>>, Path(id): Path<String>) -> Reply {
    blocking(move || reply(app.hub.detail(&id)?)).await
}

async fn patch(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<SessionPatch>,
) -> Reply {
    reply(app.hub.patch(&id, body).await?)
}

async fn delete(State(app): State<Arc<App>>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    app.hub.delete(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewMessage {
    text: String,
}

async fn message(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<NewMessage>,
) -> ApiResult<Response> {
    let steered = blocking(move || app.hub.post_message(&id, body.text)).await?;
    Ok((StatusCode::ACCEPTED, reply(json!({"steered": steered}))?).into_response())
}

async fn interrupt(State(app): State<Arc<App>>, Path(id): Path<String>) -> Reply {
    let interrupted = blocking(move || app.hub.interrupt(&id)).await?;
    reply(json!({"interrupted": interrupted}))
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CompactRequest {
    instructions: Option<String>,
}

async fn compact(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<CompactRequest>,
) -> ApiResult<StatusCode> {
    blocking(move || app.hub.compact(&id, body.instructions)).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn context(State(app): State<Arc<App>>, Path(id): Path<String>) -> Reply {
    blocking(move || {
        let session = app.hub.open(&id)?;
        let mut state = crate::util::lock(&session.state);
        session.ensure_actor(&mut state)?;
        reply(&state.context)
    })
    .await
}

#[derive(Default, Deserialize)]
struct BaseQuery {
    #[serde(default)]
    base: BaseKind,
    name: Option<String>,
    checkpoint: Option<u32>,
}

#[derive(Default, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BaseKind {
    #[default]
    Head,
    Branch,
    Checkpoint,
}

impl BaseQuery {
    fn resolve(self, session: &str) -> ApiResult<DiffBase> {
        Ok(match self.base {
            BaseKind::Head => DiffBase::Head,
            BaseKind::Branch => DiffBase::Branch {
                name: self
                    .name
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| ApiError::invalid("base=branch needs a name"))?,
            },
            BaseKind::Checkpoint => DiffBase::Checkpoint {
                session: session.to_owned(),
                id: self
                    .checkpoint
                    .ok_or_else(|| ApiError::invalid("base=checkpoint needs a checkpoint"))?,
            },
        })
    }
}

/// The session's repository, for the endpoints that cannot work without one.
fn repository(session: &Session) -> ApiResult<GitRepo> {
    Ok(GitRepo::open(&session.cwd)?)
}

async fn diff(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    ApiQuery(query): ApiQuery<BaseQuery>,
) -> Reply {
    blocking(move || {
        let session = app.hub.open(&id)?;
        let info = repo_info(&session.cwd);
        if !info.available {
            return reply(json!({"is_repo": false, "reason": info.reason, "files": []}));
        }
        let diff = repository(&session)?.workspace_diff(query.resolve(&session.id)?)?;
        let mut value = reply(diff)?;
        value.0["is_repo"] = Value::Bool(true);
        Ok(value)
    })
    .await
}

async fn checkpoints(State(app): State<Arc<App>>, Path(id): Path<String>) -> Reply {
    blocking(move || {
        let session = app.hub.open(&id)?;
        let mut checkpoints = match GitRepo::open(&session.cwd) {
            Ok(repo) => repo.list_checkpoints(&session.id)?,
            Err(_) => Vec::new(),
        };
        checkpoints.reverse();
        reply(json!({"checkpoints": checkpoints}))
    })
    .await
}

fn report(report: RestoreReport) -> Reply {
    reply(json!({
        "restored": report.restored,
        "removed": report.removed,
        "skipped": report.skipped,
        "undo": report.undo.id,
    }))
}

async fn restore(
    State(app): State<Arc<App>>,
    Path((id, checkpoint)): Path<(String, u32)>,
) -> Reply {
    blocking(move || {
        let session = app.hub.open(&id)?;
        let repo = repository(&session)?;
        if !repo
            .list_checkpoints(&session.id)?
            .iter()
            .any(|entry| entry.id == checkpoint)
        {
            return Err(ApiError::not_found("no such checkpoint"));
        }
        let _reserved = app.hub.begin_restore(&session, repo.root())?;
        report(repo.restore_checkpoint(&session.id, checkpoint)?)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revert {
    paths: Vec<String>,
    base: Option<DiffBase>,
}

async fn revert(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Revert>,
) -> Reply {
    blocking(move || {
        if body.paths.is_empty() {
            return Err(ApiError::invalid("paths must not be empty"));
        }
        let session = app.hub.open(&id)?;
        let repo = repository(&session)?;
        let base = match body.base.unwrap_or(DiffBase::Head) {
            // Checkpoints of other sessions are not this one's to read.
            DiffBase::Checkpoint { id, .. } => DiffBase::Checkpoint {
                session: session.id.clone(),
                id,
            },
            base => base,
        };
        let paths: Vec<&str> = body.paths.iter().map(String::as_str).collect();
        let _reserved = app.hub.begin_restore(&session, repo.root())?;
        report(repo.revert_paths(&session.id, &base, &paths)?)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    decision: ApprovalDecision,
}

async fn approve(
    State(app): State<Arc<App>>,
    Path(request_id): Path<String>,
    ApiJson(body): ApiJson<Answer>,
) -> ApiResult<StatusCode> {
    if body.decision == ApprovalDecision::Timeout {
        return Err(ApiError::invalid(
            "decision must be approve, approve_always or deny",
        ));
    }
    app.hub.resolve_approval(&request_id, body.decision)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Directory {
    cwd: Option<PathBuf>,
}

fn directory_or_root(app: &App, cwd: Option<PathBuf>) -> ApiResult<PathBuf> {
    working_directory(cwd.as_deref().unwrap_or(&app.root))
}

async fn models(State(app): State<Arc<App>>, ApiQuery(query): ApiQuery<Directory>) -> Reply {
    let loader = app.clone();
    let config = blocking(move || {
        let cwd = directory_or_root(&loader, query.cwd)?;
        Ok(session_config(&loader.root, &cwd)?)
    })
    .await?;
    reply(app.models.list(&Arc::new(config)).await)
}

#[derive(Deserialize)]
struct FileQuery {
    cwd: Option<PathBuf>,
    #[serde(default)]
    q: String,
    limit: Option<usize>,
}

async fn find_files(State(app): State<Arc<App>>, ApiQuery(query): ApiQuery<FileQuery>) -> Reply {
    blocking(move || {
        let cwd = directory_or_root(&app, query.cwd)?;
        let limit = query
            .limit
            .unwrap_or(DEFAULT_FILE_RESULTS)
            .clamp(1, MAX_FILE_RESULTS);
        reply(files::search(&cwd, &query.q, limit))
    })
    .await
}

/// The `claude` binary of the first `claude_cli` provider.
fn claude_cli(config: &Config) -> ClaudeCli {
    let bin = config
        .providers
        .values()
        .find(|provider| provider.dialect == Dialect::ClaudeCli)
        .map_or("claude", |provider| provider.cli_bin.as_str());
    ClaudeCli::new(bin)
}

/// Sign-in state of the CLI, or why it cannot be read.
async fn claude_status(config: &Config) -> Value {
    match claude_cli(config).auth_status().await {
        Ok(status) => json!({"status": status, "error": null}),
        Err(error) => json!({"status": null, "error": error.to_string()}),
    }
}

async fn providers(State(app): State<Arc<App>>) -> Reply {
    let root = app.root.clone();
    let config = blocking(move || Ok(Config::load(Some(&root))?)).await?;
    let list: Vec<Value> = config
        .providers
        .iter()
        .map(|(name, provider)| {
            let claude = provider.dialect == Dialect::ClaudeCli;
            json!({
                "name": name,
                "dialect": provider.dialect,
                "kind": if claude { "claude_cli" } else { "api_key" },
                "api_key_env": (!claude).then_some(&provider.api_key_env),
                "key_set": !claude && config.api_key(name).is_ok(),
            })
        })
        .collect();
    reply(json!({"providers": list, "claude": claude_status(&config).await}))
}

async fn login(State(app): State<Arc<App>>) -> ApiResult<Response> {
    let root = app.root.clone();
    let config = blocking(move || Ok(Config::load(Some(&root))?)).await?;
    let status = app.login.start(|| claude_cli(&config).spawn_login())?;
    Ok((StatusCode::ACCEPTED, reply(status)?).into_response())
}

async fn login_status(State(app): State<Arc<App>>) -> Reply {
    let root = app.root.clone();
    let config = blocking(move || Ok(Config::load(Some(&root))?)).await?;
    reply(json!({
        "login": app.login.status(),
        "claude": claude_status(&config).await,
    }))
}

async fn login_cancel(State(app): State<Arc<App>>) -> StatusCode {
    app.login.cancel();
    StatusCode::NO_CONTENT
}

async fn read_settings(State(app): State<Arc<App>>) -> Reply {
    blocking(move || reply(settings::read(&app.root)?)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsPatch {
    changes: Map<String, Value>,
}

async fn write_settings(
    State(app): State<Arc<App>>,
    ApiJson(body): ApiJson<SettingsPatch>,
) -> Reply {
    blocking(move || {
        {
            let _writing = crate::util::lock(&app.settings_lock);
            settings::write(&global_config_path(), &body.changes)?;
        }
        app.hub.reload_idle();
        reply(settings::read(&app.root)?)
    })
    .await
}

async fn read_trust(State(app): State<Arc<App>>, ApiQuery(query): ApiQuery<Directory>) -> Reply {
    blocking(move || reply(trust::describe(&directory_or_root(&app, query.cwd)?)?)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    cwd: Option<PathBuf>,
    fingerprint: String,
}

async fn grant_trust(State(app): State<Arc<App>>, ApiJson(body): ApiJson<Grant>) -> Reply {
    blocking(move || {
        let cwd = directory_or_root(&app, body.cwd)?;
        let granted = trust::grant(&cwd, &body.fingerprint)?;
        app.hub.reload_idle();
        reply(granted)
    })
    .await
}
