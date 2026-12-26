//! One negotiated connection to one server.

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ocode_config::McpServerConfig;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::content::cap;
use crate::http::HttpTransport;
use crate::protocol::{self, LATEST_PROTOCOL_VERSION, LEGACY_PROTOCOL_VERSION};
use crate::secrets::Secrets;
use crate::stdio::StdioTransport;
use crate::transport::{Failure, Inbound, lock};
use crate::{McpOptions, McpProgress, McpTool, SUPPORTED_PROTOCOL_VERSIONS};

const MAX_DESCRIPTION: usize = 2048;
const MAX_INSTRUCTIONS: usize = 4096;
const MAX_SCHEMA: usize = 64 * 1024;
const MAX_TOOLS: usize = 512;
const MAX_PAGES: usize = 100;
const MAX_TOOL_NAME: usize = 256;

enum Transport {
    Stdio(StdioTransport),
    Http(HttpTransport),
}

pub(crate) struct Tool {
    pub tool: McpTool,
    /// Arguments the server wants repeated as HTTP headers: path to the property, header name.
    mirrored: Vec<(Vec<String>, String)>,
}

#[derive(Debug, Clone)]
struct Era {
    modern: bool,
    version: String,
    capabilities: Value,
    instructions: Option<String>,
}

pub(crate) struct Session {
    transport: Transport,
    inbound: Arc<Inbound>,
    era: Mutex<Era>,
    /// Held while an expired HTTP session is opened again.
    reopening: tokio::sync::Mutex<()>,
}

enum Probe {
    Modern(Era),
    Legacy,
}

impl Session {
    pub async fn connect(
        config: &McpServerConfig,
        secrets: &mut Secrets,
        options: &McpOptions,
    ) -> Result<Self, String> {
        match Self::open(config, secrets, options, true).await {
            // Some old servers quit on a request they get before `initialize`.
            Err((Failure::Lost(_), true)) => Self::open(config, secrets, options, false).await,
            other => other,
        }
        .map_err(|(failure, _)| secrets.redact(&failure.to_string()))
    }

    /// The flag in the error says whether a stdio server died while being probed.
    async fn open(
        config: &McpServerConfig,
        secrets: &mut Secrets,
        options: &McpOptions,
        probe: bool,
    ) -> Result<Self, (Failure, bool)> {
        let fail = |message: String| (Failure::Other(message), false);
        let inbound = Arc::new(Inbound::default());
        let transport = match (&config.command, &config.url) {
            (Some(command), None) => Transport::Stdio(
                StdioTransport::spawn(
                    config,
                    command,
                    secrets,
                    Arc::clone(&inbound),
                    options.max_message_bytes,
                )
                .map_err(fail)?,
            ),
            (None, Some(url)) => Transport::Http(
                HttpTransport::new(
                    config,
                    url,
                    secrets,
                    Arc::clone(&inbound),
                    options.max_message_bytes,
                )
                .map_err(fail)?,
            ),
            _ => return Err(fail("set exactly one of `command` and `url`".into())),
        };
        let session = Self {
            transport,
            inbound,
            reopening: tokio::sync::Mutex::new(()),
            era: Mutex::new(Era {
                modern: false,
                version: LEGACY_PROTOCOL_VERSION.into(),
                capabilities: Value::Null,
                instructions: None,
            }),
        };
        let era = match (&session.transport, probe) {
            (Transport::Stdio(stdio), true) => session
                .negotiate_stdio(stdio, options.probe_timeout)
                .await
                .map_err(|failure| {
                    let died = matches!(failure, Failure::Lost(_));
                    (failure, died)
                })?,
            (Transport::Stdio(_), false) => {
                session.initialize().await.map_err(|error| (error, false))?
            }
            (Transport::Http(_), _) => session
                .negotiate_http()
                .await
                .map_err(|error| (error, false))?,
        };
        if let Transport::Http(http) = &session.transport {
            http.set_version(&era.version, era.modern);
        }
        let legacy = !era.modern;
        *lock(&session.era) = era;
        if legacy {
            session.notify("notifications/initialized", json!({})).await;
        }
        Ok(session)
    }

    async fn discover(&self, version: &str) -> Result<Probe, Failure> {
        let params = json!({"_meta": protocol::modern_meta(version)});
        if let Transport::Http(http) = &self.transport {
            http.set_version(version, true);
        }
        match self.raw("server/discover", params).await {
            Ok(result) => {
                let supported: Vec<&str> = result["supportedVersions"]
                    .as_array()
                    .map(|versions| versions.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if supported.contains(&version) {
                    Ok(Probe::Modern(Era {
                        modern: true,
                        version: version.to_string(),
                        capabilities: result["capabilities"].clone(),
                        instructions: result["instructions"].as_str().map(str::to_string),
                    }))
                } else {
                    Ok(Probe::Legacy)
                }
            }
            Err(Failure::Rpc(error)) if error.is_modern() => {
                let supported = error.data["supported"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                // A modern server without our version may still offer the handshake.
                if supported.iter().any(|offered| {
                    offered.as_str().is_some_and(|offered| {
                        offered != LATEST_PROTOCOL_VERSION
                            && SUPPORTED_PROTOCOL_VERSIONS.contains(&offered)
                    })
                }) {
                    Ok(Probe::Legacy)
                } else {
                    Err(Failure::Rpc(error))
                }
            }
            Err(Failure::Rpc(_) | Failure::Status(400 | 404 | 405)) => Ok(Probe::Legacy),
            Err(failure) => Err(failure),
        }
    }

    async fn negotiate_stdio(
        &self,
        stdio: &StdioTransport,
        probe_timeout: Duration,
    ) -> Result<Era, Failure> {
        let discover = self.discover(LATEST_PROTOCOL_VERSION);
        tokio::pin!(discover);
        tokio::select! {
            probe = &mut discover => match probe? {
                Probe::Modern(era) => Ok(era),
                Probe::Legacy => self.initialize().await,
            },
            () = tokio::time::sleep(probe_timeout) => {
                // Silent: either an old server, or a new one that is slow to start.
                let initialize = self.initialize();
                tokio::pin!(initialize);
                tokio::select! {
                    probe = &mut discover => match probe {
                        Ok(Probe::Modern(era)) => Ok(era),
                        _ => initialize.await,
                    },
                    era = &mut initialize => match era {
                        Ok(era) => Ok(era),
                        Err(failure) if stdio.lost_reason().is_none() => match discover.await {
                            Ok(Probe::Modern(era)) => Ok(era),
                            _ => Err(failure),
                        },
                        Err(failure) => Err(failure),
                    },
                }
            }
        }
    }

    async fn negotiate_http(&self) -> Result<Era, Failure> {
        match self.discover(LATEST_PROTOCOL_VERSION).await? {
            Probe::Modern(era) => Ok(era),
            Probe::Legacy => {
                if let Transport::Http(http) = &self.transport {
                    http.forget_session();
                }
                self.initialize().await
            }
        }
    }

    async fn initialize(&self) -> Result<Era, Failure> {
        let result = self
            .raw(
                "initialize",
                json!({
                    "protocolVersion": LEGACY_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": protocol::client_info(),
                }),
            )
            .await?;
        let version = result["protocolVersion"].as_str().unwrap_or_default();
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
            return Err(Failure::Other(format!(
                "unsupported protocol version {:?}",
                cap(version, 32)
            )));
        }
        Ok(Era {
            modern: false,
            version: version.to_string(),
            capabilities: result["capabilities"].clone(),
            instructions: result["instructions"].as_str().map(str::to_string),
        })
    }

    async fn raw(&self, method: &str, params: Value) -> Result<Value, Failure> {
        match &self.transport {
            Transport::Stdio(stdio) => stdio.request(stdio.next_id(), method, params).await,
            Transport::Http(http) => http.request(http.next_id(), method, params, &[]).await,
        }
    }

    fn next_id(&self) -> u64 {
        match &self.transport {
            Transport::Stdio(stdio) => stdio.next_id(),
            Transport::Http(http) => http.next_id(),
        }
    }

    /// A request after negotiation. A legacy HTTP session the server dropped is opened again.
    async fn request(
        &self,
        id: u64,
        method: &str,
        mut params: Value,
        headers: &[(String, String)],
    ) -> Result<Value, Failure> {
        let era = lock(&self.era).clone();
        if era.modern {
            let meta = protocol::modern_meta(&era.version);
            let target = &mut params["_meta"];
            if target.is_null() {
                *target = meta;
            } else if let (Some(target), Value::Object(meta)) = (target.as_object_mut(), meta) {
                target.extend(meta);
            }
        }
        let http = match &self.transport {
            Transport::Stdio(stdio) => return stdio.request(id, method, params).await,
            Transport::Http(http) => http,
        };
        drop(self.reopening.lock().await);
        let session = http.session_id();
        match http.request(id, method, params.clone(), headers).await {
            Err(Failure::SessionExpired) => {
                self.reopen(http, session).await?;
                http.request(id, method, params, headers).await
            }
            other => other,
        }
    }

    /// Replaces the expired session, unless another request already has.
    async fn reopen(&self, http: &HttpTransport, expired: Option<String>) -> Result<(), Failure> {
        let _guard = self.reopening.lock().await;
        if http.session_id() != expired {
            return Ok(());
        }
        http.forget_session();
        let fresh = self.initialize().await?;
        http.set_version(&fresh.version, false);
        *lock(&self.era) = fresh;
        self.notify("notifications/initialized", json!({})).await;
        self.subscribe();
        Ok(())
    }

    async fn notify(&self, method: &str, params: Value) {
        match &self.transport {
            Transport::Stdio(stdio) => stdio.notify(method, params),
            Transport::Http(http) => http.notify(method, params).await,
        }
    }

    pub fn instructions(&self) -> Option<String> {
        lock(&self.era)
            .instructions
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| cap(text, MAX_INSTRUCTIONS))
    }

    /// Asks for `list_changed` notifications, where the server sends them.
    pub fn subscribe(&self) {
        let era = lock(&self.era).clone();
        let changes = era.capabilities["tools"]["listChanged"] == true;
        let params = json!({
            "_meta": protocol::modern_meta(&era.version),
            "notifications": {"toolsListChanged": true},
        });
        match &self.transport {
            Transport::Stdio(stdio) if era.modern && changes => {
                // Never answered while the subscription lives, so nobody waits for it.
                stdio.notify_request(stdio.next_id(), "subscriptions/listen", params);
            }
            Transport::Http(http) if era.modern && changes => {
                http.listen(Some((http.next_id(), params)));
            }
            Transport::Http(http) if changes => http.listen(None),
            _ => {}
        }
    }

    pub async fn tools_changed(&self) {
        self.inbound.tools_changed.notified().await;
    }

    pub async fn list_tools(&self, server: &str) -> Result<BTreeMap<String, Tool>, Failure> {
        let era = lock(&self.era).clone();
        let mut tools = BTreeMap::new();
        // A server that declares capabilities but no tools need not implement the method.
        if era.capabilities.is_object() && era.capabilities.get("tools").is_none() {
            return Ok(tools);
        }
        let mirror = era.modern && matches!(self.transport, Transport::Http(_));
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        for _ in 0..MAX_PAGES {
            let mut params = Map::new();
            if let Some(cursor) = &cursor {
                params.insert("cursor".into(), cursor.clone().into());
            }
            let result = self
                .request(self.next_id(), "tools/list", Value::Object(params), &[])
                .await?;
            let Some(page) = result["tools"].as_array() else {
                return Err(Failure::Other("tools/list returned no tool list".into()));
            };
            for entry in page {
                if tools.len() < MAX_TOOLS
                    && let Some(tool) = parse_tool(server, entry, mirror)
                {
                    tools.entry(tool.tool.name.clone()).or_insert(tool);
                }
            }
            cursor = result["nextCursor"].as_str().map(str::to_string);
            match &cursor {
                Some(next) if tools.len() < MAX_TOOLS && seen.insert(next.clone()) => {}
                _ => break,
            }
        }
        Ok(tools)
    }

    /// `idle` restarts with every progress notification; `total` never does.
    pub async fn call_tool(
        &self,
        tool: &Tool,
        arguments: Value,
        idle: Duration,
        total: Duration,
        progress: Option<mpsc::UnboundedSender<McpProgress>>,
    ) -> Result<Result<Value, Failure>, Duration> {
        let id = self.next_id();
        let (_guard, mut updates) = self.inbound.watch(id);
        let headers: Vec<(String, String)> = tool
            .mirrored
            .iter()
            .filter_map(|(path, header)| {
                let value = path
                    .iter()
                    .try_fold(&arguments, |value, key| value.get(key))?;
                let text = match value {
                    Value::String(text) => text.clone(),
                    Value::Bool(_) | Value::Number(_) => value.to_string(),
                    _ => return None,
                };
                Some((format!("mcp-param-{header}"), text))
            })
            .collect();
        let params = json!({
            "name": tool.tool.name,
            "arguments": arguments,
            "_meta": {"progressToken": id},
        });
        let request = self.request(id, "tools/call", params, &headers);
        tokio::pin!(request);
        let deadline = tokio::time::sleep(total);
        tokio::pin!(deadline);
        let silence = tokio::time::sleep(idle);
        tokio::pin!(silence);
        loop {
            tokio::select! {
                biased;
                Some(update) = updates.recv() => {
                    if let Some(sender) = &progress {
                        let _ = sender.send(update);
                    }
                    if let Some(next) = tokio::time::Instant::now().checked_add(idle) {
                        silence.as_mut().reset(next);
                    }
                }
                result = &mut request => {
                    // Progress read together with the answer is still queued.
                    while let Ok(update) = updates.try_recv() {
                        if let Some(sender) = &progress {
                            let _ = sender.send(update);
                        }
                    }
                    return Ok(result);
                }
                () = &mut silence => return Err(idle),
                () = &mut deadline => return Err(total),
            }
        }
    }

    /// `ping`, which the stateless revision replaced with `server/discover`.
    pub async fn ping(&self) -> Result<(), Failure> {
        let method = if lock(&self.era).modern {
            "server/discover"
        } else {
            "ping"
        };
        self.request(self.next_id(), method, json!({}), &[])
            .await
            .map(drop)
    }

    pub async fn closed(&self) {
        match &self.transport {
            Transport::Stdio(stdio) => stdio.closed().await,
            Transport::Http(http) => http.closed().await,
        }
    }

    pub fn lost_reason(&self) -> Option<String> {
        match &self.transport {
            Transport::Stdio(stdio) => stdio.lost_reason(),
            Transport::Http(http) => http.lost_reason(),
        }
    }

    pub async fn close(&self) {
        match &self.transport {
            Transport::Stdio(stdio) => stdio.close().await,
            Transport::Http(http) => http.close().await,
        }
    }
}

fn parse_tool(server: &str, entry: &Value, mirror: bool) -> Option<Tool> {
    let name = entry["name"].as_str()?;
    if name.is_empty() || name.len() > MAX_TOOL_NAME {
        return None;
    }
    let mut schema = match &entry["inputSchema"] {
        Value::Object(schema) => schema.clone(),
        _ => Map::new(),
    };
    schema.entry("type").or_insert_with(|| "object".into());
    let schema = Value::Object(schema);
    if schema.to_string().len() > MAX_SCHEMA {
        return None;
    }
    let mut mirrored = Vec::new();
    if mirror {
        // A tool whose annotations we cannot honour must not be offered at all.
        collect_mirrored(&schema, &mut Vec::new(), &mut mirrored)?;
        let distinct: HashSet<String> = mirrored
            .iter()
            .map(|(_, header): &(Vec<String>, String)| header.to_ascii_lowercase())
            .collect();
        if distinct.len() != mirrored.len() {
            return None;
        }
    }
    Some(Tool {
        tool: McpTool {
            server: server.to_string(),
            name: name.to_string(),
            description: cap(
                entry["description"].as_str().unwrap_or_default(),
                MAX_DESCRIPTION,
            ),
            input_schema: schema,
        },
        mirrored,
    })
}

fn collect_mirrored(
    schema: &Value,
    path: &mut Vec<String>,
    found: &mut Vec<(Vec<String>, String)>,
) -> Option<()> {
    if let Some(header) = schema.get("x-mcp-header") {
        let header = header.as_str()?;
        let token = !header.is_empty()
            && header
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte));
        let primitive = matches!(
            schema["type"].as_str(),
            Some("string" | "integer" | "boolean")
        );
        if !token || !primitive || path.is_empty() {
            return None;
        }
        found.push((path.clone(), header.to_string()));
    }
    if let Some(properties) = schema["properties"].as_object() {
        for (key, property) in properties {
            path.push(key.clone());
            collect_mirrored(property, path, found)?;
            path.pop();
        }
    }
    Some(())
}
