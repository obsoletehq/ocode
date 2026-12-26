//! What both transports share: failures, and routing of messages the server sends on its own.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use tokio::sync::{Notify, mpsc};

use crate::McpProgress;
use crate::protocol::RpcError;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone)]
pub(crate) enum Failure {
    /// The server answered with a JSON-RPC error.
    Rpc(RpcError),
    /// The connection is gone.
    Lost(String),
    /// HTTP status without a JSON-RPC body.
    Status(u16),
    /// The session id is no longer known to the server.
    SessionExpired,
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Rpc(error) => write!(f, "server error {}: {}", error.code, error.message),
            Failure::Lost(reason) | Failure::Other(reason) => f.write_str(reason),
            Failure::Status(status @ (401 | 403)) => write!(
                f,
                "authentication failed (HTTP {status}); check the server's headers"
            ),
            Failure::Status(status) => write!(f, "HTTP status {status}"),
            Failure::SessionExpired => f.write_str("the server forgot the session"),
        }
    }
}

/// Server notifications of one connection.
#[derive(Debug, Default)]
pub(crate) struct Inbound {
    progress: Mutex<HashMap<u64, mpsc::UnboundedSender<McpProgress>>>,
    pub tools_changed: Notify,
}

impl Inbound {
    pub fn watch(
        self: &Arc<Self>,
        token: u64,
    ) -> (ProgressGuard, mpsc::UnboundedReceiver<McpProgress>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        lock(&self.progress).insert(token, sender);
        let guard = ProgressGuard {
            inbound: Arc::clone(self),
            token,
        };
        (guard, receiver)
    }

    pub fn notification(&self, method: &str, params: &Value) {
        match method {
            "notifications/progress" => {
                let (Some(token), Some(progress)) = (
                    params["progressToken"].as_u64(),
                    params["progress"].as_f64(),
                ) else {
                    return;
                };
                if let Some(sender) = lock(&self.progress).get(&token) {
                    let _ = sender.send(McpProgress {
                        progress,
                        total: params["total"].as_f64(),
                        message: params["message"]
                            .as_str()
                            .map(|text| crate::content::cap(text, 512)),
                    });
                }
            }
            "notifications/tools/list_changed" => self.tools_changed.notify_one(),
            _ => {}
        }
    }
}

pub(crate) struct ProgressGuard {
    inbound: Arc<Inbound>,
    token: u64,
}

impl Drop for ProgressGuard {
    fn drop(&mut self) {
        lock(&self.inbound.progress).remove(&self.token);
    }
}
