//! `GET /api/ws`: one session's events with replay, or the session list's changes. Server to
//! client only; commands go over HTTP.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{FromRequestParts, Request, State};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::{self, error::RecvError};

use crate::App;
use crate::error::{ApiError, ApiQuery, ApiResult, blocking};
use crate::feed::Line;
use crate::session::Session;
use crate::util::lock;

const PING_EVERY: Duration = Duration::from_secs(20);
/// A client that takes longer than this to accept a message is gone.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_INCOMING_BYTES: usize = 4096;

#[derive(Deserialize)]
struct Subscription {
    session: Option<String>,
    after: Option<u64>,
}

pub(crate) async fn upgrade(State(app): State<Arc<App>>, request: Request) -> ApiResult<Response> {
    let (mut parts, _) = request.into_parts();
    let ApiQuery(query) = ApiQuery::<Subscription>::from_request_parts(&mut parts, &app).await?;
    let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &app)
        .await
        .map_err(|rejection| ApiError::invalid(rejection.body_text()))?;
    let session = match query.session {
        Some(id) => {
            let app = app.clone();
            Some(blocking(move || app.hub.open(&id)).await?)
        }
        None => None,
    };
    let after = query.after;
    Ok(upgrade
        .max_message_size(MAX_INCOMING_BYTES)
        .on_upgrade(move |socket| async move {
            match session {
                Some(session) => follow_session(app, socket, session, after).await,
                None => follow_list(app, socket).await,
            }
        })
        .into_response())
}

/// The events to send first, and the live stream that continues exactly after them.
fn catch_up(
    app: &App,
    session: &Arc<Session>,
    after: Option<u64>,
) -> (Vec<Line>, broadcast::Receiver<Line>) {
    let replay = after.and_then(|after| {
        let mut feed = lock(&session.feed);
        let receiver = feed.subscribe();
        feed.replay(after).map(|lines| (lines, receiver))
    });
    if let Some(found) = replay {
        return found;
    }
    // Subscribe first: the snapshot's flush must not slip between it and the live stream.
    let receiver = {
        let mut feed = lock(&session.feed);
        feed.flush();
        feed.subscribe()
    };
    let detail = app.hub.detail_of(session);
    let snapshot = json!({"type": "snapshot", "seq": detail.seq, "session": detail});
    (vec![snapshot.to_string().into()], receiver)
}

fn sequence(line: &str) -> u64 {
    serde_json::from_str::<Value>(line)
        .ok()
        .and_then(|value| value["seq"].as_u64())
        .unwrap_or(u64::MAX)
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(SEND_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn send_line(socket: &mut WebSocket, line: &str) -> bool {
    send(socket, Message::Text(line.into())).await
}

async fn follow_session(
    app: Arc<App>,
    mut socket: WebSocket,
    session: Arc<Session>,
    after: Option<u64>,
) {
    // Best effort: the context meter needs a running session.
    let started = session.ensure_actor(&mut lock(&session.state)).map(drop);
    if let Err(error) = started {
        eprintln!("ocode ui: session {}: {}", session.id, error.message);
    }
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut after = after;
    'resync: loop {
        let (backlog, mut live) = catch_up(&app, &session, after);
        // Events the backlog already covers may also wait in the live stream.
        let mut sent = backlog.last().map(|line| sequence(line)).or(after);
        for line in backlog {
            if !send_line(&mut socket, &line).await {
                return;
            }
        }
        loop {
            tokio::select! {
                () = app.closing.cancelled() => break 'resync,
                received = live.recv() => match received {
                    Ok(line) => {
                        let seq = sequence(&line);
                        if sent.is_some_and(|sent| seq <= sent) {
                            continue;
                        }
                        sent = Some(seq);
                        if !send_line(&mut socket, &line).await {
                            return;
                        }
                        if lock(&session.state).removed {
                            break 'resync;
                        }
                    }
                    // Too slow for the stream: start over from a snapshot.
                    Err(RecvError::Lagged(_)) => {
                        after = None;
                        continue 'resync;
                    }
                    Err(RecvError::Closed) => break 'resync,
                },
                incoming = socket.recv() => match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(_)) => {}
                },
                _ = ping.tick() => {
                    if !send(&mut socket, Message::Ping(Vec::new().into())).await {
                        return;
                    }
                }
            }
        }
    }
    close(socket).await;
}

async fn follow_list(app: Arc<App>, mut socket: WebSocket) {
    let mut ping = tokio::time::interval(PING_EVERY);
    'resync: loop {
        let mut live = app.hub.subscribe();
        let loader = app.clone();
        let sessions = match blocking(move || loader.hub.list()).await {
            Ok(sessions) => sessions,
            Err(error) => {
                eprintln!("ocode ui: cannot list sessions: {}", error.message);
                break;
            }
        };
        let first = json!({"type": "sessions", "sessions": sessions}).to_string();
        if !send_line(&mut socket, &first).await {
            return;
        }
        loop {
            tokio::select! {
                () = app.closing.cancelled() => break 'resync,
                received = live.recv() => match received {
                    Ok(line) => {
                        if !send_line(&mut socket, &line).await {
                            return;
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue 'resync,
                    Err(RecvError::Closed) => break 'resync,
                },
                incoming = socket.recv() => match incoming {
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                    Some(Ok(_)) => {}
                },
                _ = ping.tick() => {
                    if !send(&mut socket, Message::Ping(Vec::new().into())).await {
                        return;
                    }
                }
            }
        }
    }
    close(socket).await;
}

async fn close(mut socket: WebSocket) {
    let frame = CloseFrame {
        code: close_code::NORMAL,
        reason: "server closed the stream".into(),
    };
    let _ = send(&mut socket, Message::Close(Some(frame))).await;
}
