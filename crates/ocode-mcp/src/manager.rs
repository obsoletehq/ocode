//! All configured servers: parallel startup, status, calls, refresh and reconnect.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::join_all;
use ocode_config::McpServerConfig;
use ocode_core::{OcodeError, Result};
use serde_json::Value;
use tokio::sync::watch;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;

use crate::content::{cap, render};
use crate::secrets::Secrets;
use crate::session::{Session, Tool};
use crate::transport::lock;
use crate::{CallOptions, McpCallResult, McpOptions, McpServerStatus, McpState, McpTool};

struct Slot {
    state: McpState,
    error: Option<String>,
    tools: Arc<BTreeMap<String, Tool>>,
    instructions: Option<String>,
    session: Option<Arc<Session>>,
    reconnecting: bool,
}

struct Server {
    name: String,
    config: McpServerConfig,
    slot: Mutex<Slot>,
    /// Bumped on every change of `slot`.
    changed: watch::Sender<u64>,
    /// Shared by all servers, for [`McpManager::changes`].
    all_changed: Arc<watch::Sender<u64>>,
}

impl Server {
    fn update(&self, change: impl FnOnce(&mut Slot)) {
        change(&mut lock(&self.slot));
        self.changed.send_modify(|revision| *revision += 1);
        self.all_changed.send_modify(|revision| *revision += 1);
    }

    fn failed(&self, error: String, reconnecting: bool) {
        self.update(|slot| {
            slot.state = McpState::Failed;
            slot.error = Some(error);
            slot.session = None;
            slot.reconnecting = reconnecting;
            // Kept while reconnecting so the offered tool set does not flicker.
            if !reconnecting {
                slot.tools = Arc::default();
                slot.instructions = None;
            }
        });
    }

    /// Connects and lists tools, within the connect timeout.
    async fn start(&self, options: &McpOptions) -> std::result::Result<Arc<Session>, String> {
        let attempt = async {
            let mut secrets = Secrets::default();
            let session = Session::connect(&self.config, &mut secrets, options).await?;
            let tools = session
                .list_tools(&self.name)
                .await
                .map_err(|failure| secrets.redact(&failure.to_string()))?;
            Ok::<_, String>((Arc::new(session), tools))
        };
        let (session, tools) = tokio::time::timeout(options.connect_timeout, attempt)
            .await
            .map_err(|_| {
                format!(
                    "did not connect within {} ms",
                    options.connect_timeout.as_millis()
                )
            })??;
        session.subscribe();
        self.update(|slot| {
            slot.state = McpState::Connected;
            slot.error = None;
            slot.instructions = session.instructions();
            slot.tools = Arc::new(tools);
            slot.session = Some(Arc::clone(&session));
            slot.reconnecting = false;
        });
        Ok(session)
    }

    /// Follows one server: refreshes its tools, and reconnects it once if it drops.
    async fn supervise(
        self: Arc<Self>,
        mut session: Arc<Session>,
        options: McpOptions,
        stop: CancellationToken,
    ) {
        let mut reconnected = false;
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => {
                    session.close().await;
                    return;
                }
                () = session.closed() => {}
                () = session.tools_changed() => {
                    let listed = tokio::time::timeout(
                        options.connect_timeout,
                        session.list_tools(&self.name),
                    );
                    // A failed refresh keeps the previous list.
                    tokio::select! {
                        () = stop.cancelled() => {}
                        listed = listed => if let Ok(Ok(tools)) = listed {
                            self.update(|slot| slot.tools = Arc::new(tools));
                        },
                    }
                    continue;
                }
            }
            let reason = session
                .lost_reason()
                .unwrap_or_else(|| "connection lost".into());
            session.close().await;
            if reconnected {
                self.failed(reason, false);
                return;
            }
            reconnected = true;
            self.failed(format!("{reason}; reconnecting"), true);
            let attempt = async {
                tokio::time::sleep(options.reconnect_backoff).await;
                self.start(&options).await
            };
            session = tokio::select! {
                () = stop.cancelled() => return,
                started = attempt => match started {
                    Ok(session) => session,
                    Err(error) => {
                        self.failed(format!("{reason}; reconnect failed: {error}"), false);
                        return;
                    }
                },
            };
        }
    }

    /// The live session, waiting out a reconnect.
    async fn session(&self) -> Result<(Arc<Session>, Arc<BTreeMap<String, Tool>>)> {
        let mut changed = self.changed.subscribe();
        loop {
            {
                let slot = lock(&self.slot);
                // A dead session is about to be replaced by the supervisor.
                let dead = slot
                    .session
                    .as_ref()
                    .is_some_and(|session| session.lost_reason().is_some());
                if let Some(session) = slot.session.as_ref().filter(|_| !dead) {
                    return Ok((Arc::clone(session), Arc::clone(&slot.tools)));
                }
                if !slot.reconnecting && !dead {
                    let reason = slot.error.as_deref().unwrap_or("it is disabled");
                    return Err(OcodeError::Tool(format!(
                        "mcp server {} is not connected: {reason}",
                        self.name
                    )));
                }
            }
            if changed.changed().await.is_err() {
                return Err(OcodeError::Tool("mcp client is shutting down".into()));
            }
        }
    }
}

pub struct McpManager {
    servers: BTreeMap<String, Arc<Server>>,
    options: McpOptions,
    stop: CancellationToken,
    _stop_on_drop: DropGuard,
    supervisors: TaskTracker,
    changed: Arc<watch::Sender<u64>>,
}

impl std::fmt::Debug for McpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Server configs hold secrets, so only the status is shown.
        f.debug_struct("McpManager")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl Default for McpManager {
    fn default() -> Self {
        let stop = CancellationToken::new();
        Self {
            servers: BTreeMap::new(),
            options: McpOptions::default(),
            _stop_on_drop: stop.clone().drop_guard(),
            stop,
            supervisors: TaskTracker::new(),
            changed: Arc::new(watch::Sender::new(0)),
        }
    }
}

impl McpManager {
    /// Connects every enabled server. One server failing shows up in [`McpManager::status`].
    pub async fn connect(servers: &BTreeMap<String, McpServerConfig>) -> Result<Self> {
        Self::connect_with(servers, McpOptions::default()).await
    }

    pub async fn connect_with(
        servers: &BTreeMap<String, McpServerConfig>,
        options: McpOptions,
    ) -> Result<Self> {
        let mut manager = Self {
            options,
            ..Self::default()
        };
        for (name, config) in servers {
            let server = Server {
                name: name.clone(),
                config: config.clone(),
                slot: Mutex::new(Slot {
                    state: McpState::Disabled,
                    error: None,
                    tools: Arc::default(),
                    instructions: None,
                    session: None,
                    reconnecting: false,
                }),
                changed: watch::Sender::new(0),
                all_changed: Arc::clone(&manager.changed),
            };
            manager.servers.insert(name.clone(), Arc::new(server));
        }
        let enabled = manager.servers.values().filter(|s| s.config.enabled);
        join_all(enabled.map(|server| async {
            match server.start(&manager.options).await {
                Ok(session) => {
                    manager.supervisors.spawn(Arc::clone(server).supervise(
                        session,
                        manager.options.clone(),
                        manager.stop.clone(),
                    ));
                }
                Err(error) => server.failed(error, false),
            }
        }))
        .await;
        Ok(manager)
    }

    pub fn tools(&self) -> Vec<McpTool> {
        self.servers
            .values()
            .flat_map(|server| {
                let tools = Arc::clone(&lock(&server.slot).tools);
                tools.values().map(|t| t.tool.clone()).collect::<Vec<_>>()
            })
            .collect()
    }

    /// Changes whenever a tool list or a server state does.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Calls a tool by its server and original name.
    pub async fn call(&self, server: &str, tool: &str, args: Value) -> Result<McpCallResult> {
        self.call_with(server, tool, args, CallOptions::default())
            .await
    }

    pub async fn call_with(
        &self,
        server: &str,
        tool: &str,
        args: Value,
        call: CallOptions,
    ) -> Result<McpCallResult> {
        let entry = self
            .servers
            .get(server)
            .ok_or_else(|| OcodeError::NotFound(format!("mcp server {server}")))?;
        let args = match args {
            Value::Null => Value::Object(Default::default()),
            Value::Object(_) => args,
            _ => {
                return Err(OcodeError::Invalid(
                    "mcp arguments must be an object".into(),
                ));
            }
        };
        let cancel = call.cancel.unwrap_or_default();
        let idle = call.timeout.unwrap_or(self.options.call_timeout);
        let total = self.options.max_call_duration.max(idle);
        let run = async {
            let (session, tools) = entry.session().await?;
            let found = tools
                .get(tool)
                .ok_or_else(|| OcodeError::NotFound(format!("mcp tool {server}/{tool}")))?;
            let result = session
                .call_tool(found, args, idle, total, call.progress)
                .await
                .map_err(|limit| {
                    OcodeError::Timeout(u64::try_from(limit.as_millis()).unwrap_or(u64::MAX))
                })?
                .map_err(|failure| {
                    OcodeError::Tool(format!(
                        "mcp {server}/{tool}: {}",
                        cap(&failure.to_string(), 4096)
                    ))
                })?;
            if result["resultType"] == "input_required" {
                return Ok(McpCallResult {
                    content: "the server asked for user input or model sampling, \
                              which ocode does not support"
                        .into(),
                    is_error: true,
                });
            }
            Ok(render(&result, self.options.max_output_bytes))
        };
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(OcodeError::Cancelled),
            result = run => result,
        }
    }

    /// Checks that a server still answers.
    pub async fn ping(&self, server: &str) -> Result<()> {
        let entry = self
            .servers
            .get(server)
            .ok_or_else(|| OcodeError::NotFound(format!("mcp server {server}")))?;
        let (session, _) = entry.session().await?;
        let limit: Duration = self.options.call_timeout;
        tokio::time::timeout(limit, session.ping())
            .await
            .map_err(|_| OcodeError::Timeout(u64::try_from(limit.as_millis()).unwrap_or(u64::MAX)))?
            .map_err(|failure| OcodeError::Tool(format!("mcp {server}: {failure}")))
    }

    /// `(server, instructions)` for every server that sent instructions.
    pub fn instructions(&self) -> Vec<(String, String)> {
        self.servers
            .values()
            .filter_map(|server| {
                let instructions = lock(&server.slot).instructions.clone()?;
                Some((server.name.clone(), instructions))
            })
            .collect()
    }

    pub fn status(&self) -> Vec<McpServerStatus> {
        self.servers
            .values()
            .map(|server| {
                let slot = lock(&server.slot);
                McpServerStatus {
                    name: server.name.clone(),
                    state: slot.state,
                    tools: if slot.state == McpState::Connected {
                        slot.tools.len()
                    } else {
                        0
                    },
                    error: slot.error.clone(),
                }
            })
            .collect()
    }

    /// Stops every server and waits for the processes to be gone.
    pub async fn shutdown(&self) {
        self.stop.cancel();
        self.supervisors.close();
        self.supervisors.wait().await;
        for server in self.servers.values() {
            server.update(|slot| {
                if slot.state == McpState::Connected {
                    slot.state = McpState::Disabled;
                }
                slot.session = None;
                slot.reconnecting = false;
                slot.tools = Arc::default();
                slot.instructions = None;
            });
        }
    }
}
