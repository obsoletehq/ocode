//! `claude auth login`, run in the background and watched by polling. The CLI owns the sign-in:
//! its output is discarded and no credential passes through here.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tokio::io::AsyncRead;
use tokio::process::Child;
use tokio_util::sync::CancellationToken;

use crate::error::{ApiError, ApiResult};
use crate::util::lock;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LoginState {
    #[default]
    Idle,
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct LoginStatus {
    pub state: LoginState,
    pub message: Option<String>,
}

#[derive(Default)]
struct Inner {
    status: LoginStatus,
    cancel: CancellationToken,
}

#[derive(Clone, Default)]
pub(crate) struct LoginTracker {
    inner: Arc<Mutex<Inner>>,
}

impl LoginTracker {
    pub fn status(&self) -> LoginStatus {
        lock(&self.inner).status.clone()
    }

    /// Runs `spawn` unless a login is already running, and watches the process.
    pub fn start(
        &self,
        spawn: impl FnOnce() -> ocode_core::Result<Child>,
    ) -> ApiResult<LoginStatus> {
        let mut inner = lock(&self.inner);
        if inner.status.state == LoginState::Running {
            return Ok(inner.status.clone());
        }
        let mut child = spawn().map_err(|error| {
            let mut api = ApiError::from(error);
            api.code = "login_unavailable";
            api
        })?;
        inner.status = LoginStatus {
            state: LoginState::Running,
            message: None,
        };
        inner.cancel = CancellationToken::new();
        let cancel = inner.cancel.clone();
        let tracker = self.clone();
        tokio::spawn(async move {
            discard(child.stdout.take());
            discard(child.stderr.take());
            let outcome = tokio::select! {
                result = child.wait() => match result {
                    Ok(status) if status.success() => Ok(()),
                    Ok(status) => Err(format!("claude auth login failed ({status})")),
                    Err(error) => Err(format!("claude auth login failed: {error}")),
                },
                () = cancel.cancelled() => Err("sign-in was cancelled".to_owned()),
                () = tokio::time::sleep(LOGIN_TIMEOUT) => Err("sign-in timed out".to_owned()),
            };
            // Kills the CLI when it is still running.
            let _ = child.start_kill();
            let _ = child.wait().await;
            lock(&tracker.inner).status = match outcome {
                Ok(()) => LoginStatus {
                    state: LoginState::Succeeded,
                    message: None,
                },
                Err(message) => LoginStatus {
                    state: LoginState::Failed,
                    message: Some(message),
                },
            };
        });
        Ok(inner.status.clone())
    }

    pub fn cancel(&self) {
        lock(&self.inner).cancel.cancel();
    }
}

/// Keeps a chatty child from blocking on a full pipe.
fn discard(pipe: Option<impl AsyncRead + Unpin + Send + 'static>) {
    if let Some(mut pipe) = pipe {
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await;
        });
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Stdio;

    fn shell(script: &'static str) -> impl FnOnce() -> ocode_core::Result<Child> {
        move || {
            Ok(tokio::process::Command::new("sh")
                .args(["-c", script])
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?)
        }
    }

    async fn settled(tracker: &LoginTracker) -> LoginStatus {
        tokio::time::timeout(Duration::from_secs(10), async {
            while tracker.status().state == LoginState::Running {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tracker.status()
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_exit_status_and_cancel_are_reported() {
        let tracker = LoginTracker::default();
        assert_eq!(tracker.status().state, LoginState::Idle);
        tracker.start(shell("echo url; exit 0")).unwrap();
        assert_eq!(settled(&tracker).await.state, LoginState::Succeeded);
        tracker.start(shell("exit 3")).unwrap();
        assert_eq!(settled(&tracker).await.state, LoginState::Failed);
        tracker.start(shell("sleep 60")).unwrap();
        let second = tracker.start(|| panic!("one login at a time")).unwrap();
        assert_eq!(second.state, LoginState::Running);
        tracker.cancel();
        let status = settled(&tracker).await;
        assert!(status.message.unwrap().contains("cancelled"));
    }
}
