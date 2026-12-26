//! HTTP and WebSocket API of `ocode ui`, bound to `127.0.0.1`. The API is described in
//! `docs/API.md`.

mod api;
mod assets;
mod error;
mod event;
mod feed;
mod files;
mod git;
mod hub;
mod login;
mod models;
mod security;
mod session;
mod settings;
mod store;
mod transcript;
mod trust;
mod util;
mod ws;

use std::future::Future;
use std::io;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ocode_config::{Config, sessions_db_path};
use ocode_core::{OcodeError, Result};
use ocode_runtime::ChatStore;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub use assets::{Assets, embedded_asset};

/// How long open connections may linger once the sessions have stopped.
const CONNECTION_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct ServerOptions {
    pub project_root: PathBuf,
    /// 0 picks a free port.
    pub port: u16,
    pub open_browser: bool,
    /// Serve the web app from this directory instead of the embedded one.
    pub assets: Option<PathBuf>,
}

/// Limits of a running server.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// A session nobody watches or uses for this long is dropped from memory.
    pub idle_unload: Duration,
    /// Events kept per session for replay after a reconnect.
    pub event_log: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            idle_unload: Duration::from_secs(30 * 60),
            event_log: 4096,
        }
    }
}

pub(crate) struct App {
    pub root: PathBuf,
    pub assets: Option<PathBuf>,
    pub security: Arc<security::Security>,
    pub hub: hub::Hub,
    pub models: models::ModelCache,
    pub login: login::LoginTracker,
    pub settings_lock: Mutex<()>,
    /// Cancelled once the sessions stopped, to end the WebSocket streams.
    pub closing: CancellationToken,
}

/// A bound server that is not serving yet.
pub struct Server {
    app: Arc<App>,
    listener: TcpListener,
    url: String,
    idle_unload: Duration,
}

impl Server {
    /// Binds `127.0.0.1`. A busy port falls back to a free one.
    pub async fn bind(options: &ServerOptions, tuning: Tuning) -> Result<Self> {
        let root = std::fs::canonicalize(&options.project_root)?;
        let config = Config::load(Some(&root))?;
        let database = sessions_db_path(&config.runtime.sessions_db, &root);
        let store = Arc::new(ChatStore::open(&database)?);
        let meta = store::MetaStore::open(&database)?;

        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, options.port)).await {
            Ok(listener) => listener,
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?
            }
            Err(error) => return Err(error.into()),
        };
        let port = listener.local_addr()?.port();
        let (security, token) = security::Security::new(port)?;
        let app = Arc::new(App {
            hub: hub::Hub::new(root.clone(), store, meta, tuning.event_log),
            root,
            assets: options.assets.clone(),
            security: Arc::new(security),
            models: models::ModelCache::default(),
            login: login::LoginTracker::default(),
            settings_lock: Mutex::new(()),
            closing: CancellationToken::new(),
        });
        Ok(Self {
            app,
            listener,
            url: format!("http://127.0.0.1:{port}/#token={token}"),
            idle_unload: tuning.idle_unload,
        })
    }

    /// The address to open, with the one-time sign-in token in its fragment.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Serves until `shutdown` resolves, then interrupts running turns and waits for their
    /// transcripts to be saved.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let app = self.app;
        let idle = self.idle_unload;
        let reaper = tokio::spawn({
            let app = app.clone();
            async move {
                let every = (idle / 4).clamp(Duration::from_millis(50), Duration::from_secs(60));
                loop {
                    tokio::time::sleep(every).await;
                    app.hub.unload_idle(idle);
                }
            }
        });
        let stopped = CancellationToken::new();
        let graceful = {
            let app = app.clone();
            let stopped = stopped.clone();
            async move {
                shutdown.await;
                app.login.cancel();
                app.hub.shutdown().await;
                app.closing.cancel();
                stopped.cancel();
            }
        };
        let server = axum::serve(self.listener, api::router(app.clone()))
            .with_graceful_shutdown(graceful);
        let result = tokio::select! {
            result = std::future::IntoFuture::into_future(server) => result,
            () = async {
                stopped.cancelled().await;
                tokio::time::sleep(CONNECTION_GRACE).await;
            } => Ok(()),
        };
        reaper.abort();
        result.map_err(OcodeError::from)
    }
}

/// Runs the server until Ctrl-C or SIGTERM.
pub async fn serve(options: ServerOptions) -> Result<()> {
    let server = Server::bind(&options, Tuning::default()).await?;
    println!("ocode ui: {}", server.url());
    if options.open_browser
        && let Err(error) = open_browser(server.url())
    {
        eprintln!("ocode ui: cannot open a browser ({error}); open the URL above");
    }
    server.run(interrupted()).await
}

async fn interrupted() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    if tokio::signal::ctrl_c().await.is_err() {
        // Without a signal handler the process still ends on Ctrl-C by default.
        std::future::pending::<()>().await;
    }
}

fn open_browser(url: &str) -> io::Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        std::process::Command::new("xdg-open")
    };
    let mut child = command
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
