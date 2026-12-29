//! Lazy MCP client. A server is started on first use, not at launch.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::redirect::{Action, Attempt, Policy};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::oneshot;

use crate::config::{Config, McpServerConfig};
use crate::extend::{KillGroup, child_command, clip, read_small};
use crate::media::{self, Media};
use crate::pdf;
use crate::protocol::ToolSpec;
use crate::tools::{MAX_OUTPUT_BYTES, Subject, Tool, ToolCtx, ToolOutput};
use crate::vcs::forge::untrusted;
use crate::workspace::Workspace;
use crate::{Error, Result};

use super::{HANDSHAKE_PROTOCOL, MAX_MESSAGE, META_VERSION, PROTOCOL, read_message};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A pre-2026 server may ignore the probe instead of answering it.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const UNSUPPORTED_VERSION: i64 = -32022;

/// Config servers plus imported `.mcp.json`. Project-supplied ones need `trusted`.
pub fn servers(
    workspace: &Workspace,
    config: &Config,
    trusted: bool,
) -> BTreeMap<String, McpServerConfig> {
    let (mut servers, _) = import(workspace, trusted);
    // Varuna's own config wins over the imported file.
    servers.extend(config.mcp.clone());
    servers
}

/// What in `.mcp.json` could not be used, for the user. Names only: values may be secret.
pub fn warnings(workspace: &Workspace, trusted: bool) -> Vec<String> {
    import(workspace, trusted).1
}

fn import(
    workspace: &Workspace,
    trusted: bool,
) -> (BTreeMap<String, McpServerConfig>, Vec<String>) {
    let (mut servers, mut warnings) = (BTreeMap::new(), Vec::new());
    let path = workspace.root().join(".mcp.json");
    if !trusted || !path.exists() {
        return (servers, warnings);
    }
    let Some(text) = read_small(&path) else {
        warnings.push(
            ".mcp.json is not a UTF-8 file of at most 1 MiB; its servers are not loaded.".into(),
        );
        return (servers, warnings);
    };
    let file: Value = match serde_json::from_str(&text) {
        Ok(file) => file,
        Err(e) => {
            warnings.push(format!(
                ".mcp.json is not valid JSON (line {}, column {}); its servers are not loaded.",
                e.line(),
                e.column()
            ));
            return (servers, warnings);
        }
    };
    for (name, entry) in file["mcpServers"].as_object().into_iter().flatten() {
        if entry["type"] == "sse" {
            warnings.push(format!(
                ".mcp.json: server `{name}` uses the old SSE transport, which is not supported."
            ));
            continue;
        }
        let known =
            |key: &str| ["command", "args", "env", "url", "headers", "timeout_secs"].contains(&key);
        let mut entry = entry.clone();
        if let Some(map) = entry.as_object_mut() {
            map.retain(|key, value| known(key) && !(key == "timeout_secs" && *value == 0));
        }
        match serde_json::from_value(entry) {
            Ok(server) => drop(servers.insert(name.clone(), server)),
            Err(_) => warnings.push(format!(
                ".mcp.json: server `{name}` has a field of the wrong type; it is not loaded."
            )),
        }
    }
    (servers, warnings)
}

/// Everything of one server's own headers, marked so that nothing prints the values.
fn own_headers(
    config: &McpServerConfig,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> std::result::Result<HeaderMap, String> {
    let mut headers = HeaderMap::new();
    for (name, value) in &config.headers {
        let bad = || format!("skipped: header `{name}` has a name or value that HTTP forbids");
        let key = HeaderName::from_bytes(name.as_bytes()).map_err(|_| bad())?;
        let mut value = HeaderValue::from_str(&expand(value, lookup)?).map_err(|_| bad())?;
        value.set_sensitive(true);
        headers.insert(key, value);
    }
    Ok(headers)
}

/// reqwest drops only the standard credential headers when another host takes over, not `X-Api-Key`.
fn same_origin(attempt: Attempt) -> Action {
    let start = attempt.previous().first().map(reqwest::Url::origin);
    if start == Some(attempt.url().origin()) && attempt.previous().len() <= 10 {
        attempt.follow()
    } else {
        attempt.stop()
    }
}

/// Two tools keep the prompt small whatever is connected: `mcp_search` (find tools by words)
/// and `mcp_call` (server, tool, arguments). Both go through the normal pipeline.
/// `mcp_call` reports `Subject::External("mcp__<server>__<tool>")`.
pub fn tools(servers: BTreeMap<String, McpServerConfig>) -> Vec<Arc<dyn Tool>> {
    if servers.is_empty() {
        return Vec::new();
    }
    let hub = Hub::new(servers, REQUEST_TIMEOUT);
    vec![Arc::new(SearchTool(hub.clone())), Arc::new(CallTool(hub))]
}

struct Hub {
    servers: BTreeMap<String, Server>,
    timeout: Duration,
}

struct Server {
    config: McpServerConfig,
    conn: tokio::sync::Mutex<Option<Arc<Conn>>>,
}

#[derive(Clone)]
struct ToolDef {
    name: String,
    description: String,
    schema: Value,
    /// `(property path, header suffix)` from `x-mcp-header`.
    headers: Vec<(Vec<String>, String)>,
}

impl Hub {
    fn new(servers: BTreeMap<String, McpServerConfig>, timeout: Duration) -> Arc<Self> {
        let servers = servers
            .into_iter()
            .map(|(name, config)| {
                (
                    name,
                    Server {
                        config,
                        conn: Default::default(),
                    },
                )
            })
            .collect();
        Arc::new(Self { servers, timeout })
    }

    fn server(&self, name: &str) -> Result<&Server> {
        self.servers.get(name).ok_or_else(|| {
            let known: Vec<&str> = self.servers.keys().map(String::as_str).collect();
            Error::tool(format!(
                "No MCP server '{name}'. Configured: {}.",
                known.join(", ")
            ))
        })
    }

    /// The shared connection, started on first use and restarted if it died.
    async fn connect(&self, name: &str, cwd: &Path) -> std::result::Result<Arc<Conn>, String> {
        let server = self.servers.get(name).ok_or("not configured")?;
        let mut slot = server.conn.lock().await;
        if let Some(conn) = slot.as_ref().filter(|c| !c.closed.load(Ordering::SeqCst)) {
            return Ok(conn.clone());
        }
        *slot = None;
        if !valid_name(name) || name.contains("__") {
            return Err(
                "skipped: server names may use letters, digits, '-', '.' and single '_'".into(),
            );
        }
        let timeout = server.config.timeout_secs.map(Duration::from_secs);
        let timeout = timeout.unwrap_or(self.timeout);
        let conn = Arc::new(Conn::open(&server.config, cwd, timeout).await?);
        *slot = Some(conn.clone());
        Ok(conn)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c))
}

/// `${VAR}` and `${VAR:-default}`, as in `.mcp.json`.
fn expand(
    text: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> std::result::Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(end) = rest[start..].find('}') else {
            break;
        };
        let inner = &rest[start + 2..start + end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        out.push_str(&rest[..start]);
        match lookup(name).or(default.map(str::to_string)) {
            Some(value) => out.push_str(&value),
            None => return Err(format!("skipped: environment variable {name} is not set")),
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

enum Failure {
    Rpc {
        code: i64,
        message: String,
        data: Value,
    },
    Http(u16),
    Timeout,
    Broken(String),
}

impl Failure {
    fn text(&self) -> String {
        match self {
            Self::Rpc { code, message, .. } => format!("error {code}: {}", clip(message, 2000)),
            Self::Http(401 | 403) => {
                "HTTP authorization failed; set this server's `headers` in the config or .mcp.json"
                    .into()
            }
            Self::Http(300..=399) => {
                "the server redirects to another address, and `headers` are not sent there; \
                 put the final address in `url`"
                    .into()
            }
            Self::Http(status) => format!("HTTP status {status}"),
            Self::Timeout => {
                "no answer before the request timeout; raise this server's `timeout_secs`".into()
            }
            Self::Broken(why) => why.clone(),
        }
    }
}

fn response(mut message: Value) -> std::result::Result<Value, Failure> {
    if let Some(error) = message.get("error") {
        return Err(Failure::Rpc {
            code: error["code"].as_i64().unwrap_or(0),
            message: error["message"]
                .as_str()
                .unwrap_or("unknown error")
                .to_string(),
            data: error["data"].clone(),
        });
    }
    Ok(message["result"].take())
}

/// The reply owed to a server-initiated request.
fn answer(request: &Value) -> Value {
    let id = &request["id"];
    match request["method"].as_str() {
        Some("ping") => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        _ => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}})
        }
    }
}

type Pending = Mutex<HashMap<u64, oneshot::Sender<Value>>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Transport {
    Stdio {
        stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
        pending: Arc<Pending>,
        stderr: Arc<Mutex<Vec<u8>>>,
        _group: KillGroup,
    },
    Http {
        client: reqwest::Client,
        url: String,
        session: Mutex<Option<String>>,
    },
}

struct Conn {
    transport: Transport,
    /// `None` while probing: the server speaks the stateless revision or a handshake one.
    handshake: Option<String>,
    next_id: AtomicU64,
    closed: Arc<AtomicBool>,
    timeout: Duration,
    tools: tokio::sync::Mutex<Option<Arc<Vec<ToolDef>>>>,
}

async fn write_line(
    stdin: &tokio::sync::Mutex<ChildStdin>,
    message: &Value,
) -> std::io::Result<()> {
    let mut stdin = stdin.lock().await;
    stdin.write_all(format!("{message}\n").as_bytes()).await?;
    stdin.flush().await
}

/// Tells the server to stop when the caller gives up (timeout or cancel).
struct Abandon {
    id: u64,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    pending: Arc<Pending>,
}

impl Drop for Abandon {
    fn drop(&mut self) {
        if lock(&self.pending).remove(&self.id).is_some()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (stdin, id) = (self.stdin.clone(), self.id);
            runtime.spawn(async move {
                let note = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id}});
                let _ = write_line(&stdin, &note).await;
            });
        }
    }
}

impl Conn {
    async fn open(
        config: &McpServerConfig,
        cwd: &Path,
        timeout: Duration,
    ) -> std::result::Result<Self, String> {
        let env = |name: &str| std::env::var(name).ok();
        let closed = Arc::new(AtomicBool::new(false));
        let transport = match (&config.command, &config.url) {
            (Some(command), _) => {
                let mut process = child_command(&expand(command, &env)?);
                for arg in &config.args {
                    process.arg(expand(arg, &env)?);
                }
                for (key, value) in &config.env {
                    process.env(key, expand(value, &env)?);
                }
                let mut child = process
                    .current_dir(cwd)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| format!("could not start: {e}. Check the server's `command`."))?;
                let group = KillGroup::of(&child);
                let (Some(stdin), Some(stdout), Some(mut errors)) =
                    (child.stdin.take(), child.stdout.take(), child.stderr.take())
                else {
                    return Err("could not open the server's pipes".into());
                };
                let stdin = Arc::new(tokio::sync::Mutex::new(stdin));
                let pending: Arc<Pending> = Default::default();
                let stderr: Arc<Mutex<Vec<u8>>> = Default::default();
                tokio::spawn(async move { child.wait().await });
                tokio::spawn({
                    let stderr = stderr.clone();
                    async move {
                        let mut chunk = [0; 4096];
                        while let Ok(n @ 1..) = errors.read(&mut chunk).await {
                            let mut tail = lock(&stderr);
                            tail.extend_from_slice(&chunk[..n]);
                            let excess = tail.len().saturating_sub(2048);
                            tail.drain(..excess);
                        }
                    }
                });
                tokio::spawn({
                    let (stdin, pending, closed) = (stdin.clone(), pending.clone(), closed.clone());
                    async move {
                        let mut reader = BufReader::new(stdout);
                        let mut line = Vec::new();
                        while let Ok(Some(bytes)) =
                            read_message(&mut reader, &mut line, MAX_MESSAGE).await
                        {
                            // Stray log lines on stdout are skipped.
                            let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
                                continue;
                            };
                            if message.get("method").is_some() {
                                if message.get("id").is_some() {
                                    let _ = write_line(&stdin, &answer(&message)).await;
                                }
                            } else if let Some(id) = message["id"].as_u64()
                                && let Some(waiter) = lock(&pending).remove(&id)
                            {
                                let _ = waiter.send(message);
                            }
                        }
                        closed.store(true, Ordering::SeqCst);
                        lock(&pending).clear();
                    }
                });
                Transport::Stdio {
                    stdin,
                    pending,
                    stderr,
                    _group: group,
                }
            }
            (None, Some(url)) => {
                let url = expand(url, &env)?;
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return Err("`url` must start with http:// or https://".into());
                }
                let mut client = reqwest::Client::builder().connect_timeout(PROBE_TIMEOUT);
                if !config.headers.is_empty() {
                    client = client
                        .default_headers(own_headers(config, &env)?)
                        .redirect(Policy::custom(same_origin));
                }
                let client = client
                    .build()
                    .map_err(|e| format!("HTTP client failed: {e}"))?;
                Transport::Http {
                    client,
                    url,
                    session: Mutex::new(None),
                }
            }
            (None, None) => return Err("skipped: set `command` or `url`".into()),
        };
        let mut conn = Self {
            transport,
            handshake: None,
            next_id: AtomicU64::new(1),
            closed,
            timeout,
            tools: Default::default(),
        };
        conn.negotiate()
            .await
            .map_err(|failure| conn.explain(&failure))?;
        Ok(conn)
    }

    /// Probe with `server/discover`; anything but a modern answer means the `initialize` handshake.
    async fn negotiate(&mut self) -> std::result::Result<(), Failure> {
        match self
            .request(
                "server/discover",
                json!({}),
                None,
                PROBE_TIMEOUT.min(self.timeout),
            )
            .await
        {
            Ok(result) => {
                let versions = result["supportedVersions"].as_array();
                if versions.is_some_and(|v| v.iter().any(|v| v == PROTOCOL)) {
                    return Ok(());
                }
            }
            Err(Failure::Rpc {
                code: UNSUPPORTED_VERSION,
                data,
                message,
            }) => {
                let older = data["supported"]
                    .as_array()
                    .is_some_and(|v| v.iter().any(|v| v.as_str().is_some_and(|v| v < PROTOCOL)));
                if !older {
                    return Err(Failure::Rpc {
                        code: UNSUPPORTED_VERSION,
                        data,
                        message,
                    });
                }
            }
            // Older servers refuse the unknown request with any status; 401 asks for a login first.
            Err(failure @ (Failure::Http(401) | Failure::Broken(_))) => return Err(failure),
            Err(Failure::Rpc { .. } | Failure::Timeout | Failure::Http(_)) => {}
        }
        self.handshake = Some(HANDSHAKE_PROTOCOL.to_string());
        let params = json!({
            "protocolVersion": HANDSHAKE_PROTOCOL,
            "capabilities": {},
            "clientInfo": client_info(),
        });
        let result = self
            .request("initialize", params, None, self.timeout)
            .await?;
        if let Some(version) = result["protocolVersion"].as_str() {
            self.handshake = Some(version.to_string());
        }
        let ready = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let told = async {
            match &self.transport {
                Transport::Stdio { stdin, .. } => write_line(stdin, &ready)
                    .await
                    .map_err(|_| Failure::Broken("the server closed its input".into())),
                Transport::Http { .. } => self.post(&ready, &[]).await.map(drop),
            }
        };
        tokio::time::timeout(self.timeout, told)
            .await
            .unwrap_or(Err(Failure::Timeout))
    }

    fn explain(&self, failure: &Failure) -> String {
        let mut text = failure.text();
        if let Transport::Stdio { stderr, .. } = &self.transport {
            let tail = String::from_utf8_lossy(&lock(stderr)).trim().to_string();
            if !tail.is_empty() {
                text.push_str(&format!("\nserver stderr: {tail}"));
            }
        }
        text
    }

    async fn request(
        &self,
        method: &str,
        mut params: Value,
        headers: Option<Vec<(String, String)>>,
        timeout: Duration,
    ) -> std::result::Result<Value, Failure> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        if self.handshake.is_none() {
            params["_meta"] = json!({
                META_VERSION: PROTOCOL,
                "io.modelcontextprotocol/clientInfo": client_info(),
                "io.modelcontextprotocol/clientCapabilities": {},
            });
        }
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let exchange = async {
            match &self.transport {
                Transport::Stdio { stdin, pending, .. } => {
                    let (sender, receiver) = oneshot::channel();
                    lock(pending).insert(id, sender);
                    let _abandon = Abandon {
                        id,
                        stdin: stdin.clone(),
                        pending: pending.clone(),
                    };
                    // Checked after inserting, so a reader that just stopped cannot strand us.
                    let gone = || Failure::Broken("the server exited".into());
                    if self.closed.load(Ordering::SeqCst) {
                        return Err(gone());
                    }
                    write_line(stdin, &message).await.map_err(|_| gone())?;
                    response(receiver.await.map_err(|_| gone())?)
                }
                Transport::Http { .. } => {
                    let mut all = headers.unwrap_or_default();
                    all.push(("Mcp-Method".into(), method.to_string()));
                    match self.post(&message, &all).await? {
                        Some(reply) => response(reply),
                        None => Err(Failure::Broken("the server sent no response".into())),
                    }
                }
            }
        };
        tokio::time::timeout(timeout, exchange)
            .await
            .unwrap_or(Err(Failure::Timeout))
    }

    /// POST one message. Returns the matching response, if the message was a request.
    async fn post(
        &self,
        message: &Value,
        headers: &[(String, String)],
    ) -> std::result::Result<Option<Value>, Failure> {
        let Transport::Http {
            client,
            url,
            session,
        } = &self.transport
        else {
            return Ok(None);
        };
        // reqwest errors print the URL, which may hold an expanded token.
        let broken = |e: reqwest::Error| {
            Failure::Broken(format!("HTTP request failed: {}", e.without_url()))
        };
        let mut request = client
            .post(url)
            .header("Accept", "application/json, text/event-stream")
            .json(message);
        let version = self.handshake.as_deref().unwrap_or(PROTOCOL);
        if message["method"] != "initialize" {
            request = request.header("MCP-Protocol-Version", version);
        }
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(id) = lock(session).clone() {
            request = request.header("Mcp-Session-Id", id);
        }
        let reply = request.send().await.map_err(broken)?;
        if let Some(id) = reply
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
        {
            *lock(session) = Some(id.to_string());
        }
        let status = reply.status();
        let events = reply
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        let wanted = &message["id"];
        let mut body = reply.bytes_stream();
        let mut buffer = Vec::new();
        let mut total = 0;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(broken)?;
            total += chunk.len();
            if total > MAX_MESSAGE {
                return Err(Failure::Broken("the response is larger than 8 MiB".into()));
            }
            buffer.extend(chunk.iter().filter(|b| **b != b'\r'));
            while events && status.is_success() {
                let Some(end) = buffer.windows(2).position(|w| w == b"\n\n") else {
                    break;
                };
                let event: Vec<u8> = buffer.drain(..end + 2).collect();
                let data: Vec<String> = String::from_utf8_lossy(&event)
                    .lines()
                    .filter_map(|l| l.strip_prefix("data:"))
                    .map(|l| l.strip_prefix(' ').unwrap_or(l).to_string())
                    .collect();
                let Ok(value) = serde_json::from_str::<Value>(&data.join("\n")) else {
                    continue;
                };
                if value.get("method").is_some() {
                    if value.get("id").is_some() {
                        Box::pin(self.post(&answer(&value), &[])).await?;
                    }
                } else if &value["id"] == wanted {
                    return Ok(Some(value));
                }
            }
        }
        let parsed = serde_json::from_slice::<Value>(&buffer).ok();
        if !status.is_success() {
            // A handshake server drops an expired session with 404: reconnect next time.
            if status.as_u16() == 404 && lock(session).is_some() {
                self.closed.store(true, Ordering::SeqCst);
            }
            return match parsed {
                Some(v) if v.get("error").is_some() => Ok(Some(v)),
                _ => Err(Failure::Http(status.as_u16())),
            };
        }
        Ok(parsed.filter(|v| &v["id"] == wanted))
    }

    /// The server's tools, listed once per connection unless `refresh`.
    async fn tools(&self, refresh: bool) -> std::result::Result<Arc<Vec<ToolDef>>, String> {
        let mut cache = self.tools.lock().await;
        if let Some(tools) = cache.as_ref().filter(|_| !refresh) {
            return Ok(tools.clone());
        }
        let mirrors = matches!(self.transport, Transport::Http { .. }) && self.handshake.is_none();
        let mut tools = Vec::new();
        let mut params = json!({});
        // Bounds a server that pages forever.
        for _ in 0..50 {
            let result = self
                .request("tools/list", params.clone(), None, self.timeout)
                .await
                .map_err(|f| self.explain(&f))?;
            for tool in result["tools"].as_array().into_iter().flatten() {
                let Some(name) = tool["name"].as_str().filter(|n| valid_name(n)) else {
                    continue;
                };
                let schema = tool["inputSchema"].clone();
                // The spec requires dropping a tool with a bad annotation over HTTP.
                let headers = if mirrors {
                    header_params(&schema)
                } else {
                    Some(Vec::new())
                };
                let Some(headers) = headers else { continue };
                let description = tool["description"].as_str().unwrap_or_default().to_string();
                tools.push(ToolDef {
                    name: name.to_string(),
                    description,
                    schema,
                    headers,
                });
            }
            match result["nextCursor"].as_str() {
                Some(cursor) => params = json!({"cursor": cursor}),
                None => break,
            }
        }
        let tools = Arc::new(tools);
        *cache = Some(tools.clone());
        Ok(tools)
    }

    async fn call(
        &self,
        tool: &ToolDef,
        arguments: Value,
    ) -> std::result::Result<ToolOutput, String> {
        let mut headers = Vec::new();
        if self.handshake.is_none() {
            headers.push(("Mcp-Name".to_string(), header_value(&tool.name)));
            for (path, suffix) in &tool.headers {
                let value = path.iter().try_fold(&arguments, |v, key| v.get(key));
                let text = match value {
                    Some(Value::String(s)) => s.clone(),
                    Some(v @ (Value::Bool(_) | Value::Number(_))) => v.to_string(),
                    _ => continue,
                };
                headers.push((format!("Mcp-Param-{suffix}"), header_value(&text)));
            }
        }
        let params = json!({"name": tool.name, "arguments": arguments});
        let result = self
            .request("tools/call", params, Some(headers), self.timeout)
            .await
            .map_err(|f| self.explain(&f))?;
        if result["resultType"]
            .as_str()
            .is_some_and(|t| t != "complete")
        {
            return Err(
                "the server asked for interactive input, which Varuna does not support".into(),
            );
        }
        let mut parts: Vec<String> = Vec::new();
        let mut media: Vec<Media> = Vec::new();
        for block in result["content"].as_array().into_iter().flatten() {
            let text = block["text"]
                .as_str()
                .or_else(|| block["resource"]["text"].as_str());
            let kind = block["type"].as_str().unwrap_or("unknown");
            parts.push(match (text, media_in(block)) {
                (Some(text), _) => text.into(),
                (None, Some(data)) => {
                    let name = format!("{} of {}", media.len() + 1, tool.name);
                    match decoded(&name, data).await {
                        Ok(made) => {
                            let label = made.line();
                            media.push(made);
                            label
                        }
                        Err(why) => format!("[{kind} content omitted: {why}]"),
                    }
                }
                (None, None) => format!("[{kind} content omitted]"),
            });
        }
        // Servers should repeat it as text for older clients; many send only a summary there.
        let data = &result["structuredContent"];
        let same = |part: &String| serde_json::from_str::<Value>(part).is_ok_and(|v| v == *data);
        if !data.is_null() && !parts.iter().any(same) {
            parts.push(data.to_string());
        }
        Ok(ToolOutput {
            content: parts.join("\n"),
            is_error: result["isError"] == true,
            media,
            ..ToolOutput::default()
        })
    }
}

/// The base64 of a picture or a PDF, sent as one or as an embedded file.
fn media_in(block: &Value) -> Option<&str> {
    let resource = &block["resource"];
    let is_media = |kind: &str| kind.starts_with("image/") || kind == pdf::MIME;
    match block["type"].as_str()? {
        "image" => block["data"].as_str(),
        "resource" if resource["mimeType"].as_str().is_some_and(is_media) => {
            resource["blob"].as_str()
        }
        _ => None,
    }
}

async fn decoded(name: &str, data: &str) -> std::result::Result<Media, String> {
    let bytes = STANDARD.decode(data);
    let bytes = bytes.map_err(|_| String::from("it is no valid base64"))?;
    media::prepare(name, bytes).await
}

fn client_info() -> Value {
    json!({"name": "varuna", "version": env!("CARGO_PKG_VERSION")})
}

/// Plain ASCII as is, anything else in the spec's base64 wrapper.
fn header_value(text: &str) -> String {
    let plain = text
        .bytes()
        .all(|b| b == b'\t' || (b' '..=b'~').contains(&b))
        && text.trim() == text
        && !(text.starts_with("=?base64?") && text.ends_with("?="));
    if plain {
        text.to_string()
    } else {
        format!(
            "=?base64?{}?=",
            base64::engine::general_purpose::STANDARD.encode(text)
        )
    }
}

/// `x-mcp-header` annotations, or `None` when any of them breaks the rules.
fn header_params(schema: &Value) -> Option<Vec<(Vec<String>, String)>> {
    fn count(v: &Value) -> usize {
        match v {
            Value::Object(m) => {
                usize::from(m.contains_key("x-mcp-header")) + m.values().map(count).sum::<usize>()
            }
            Value::Array(a) => a.iter().map(count).sum(),
            _ => 0,
        }
    }
    fn walk(
        schema: &Value,
        path: &mut Vec<String>,
        found: &mut Vec<(Vec<String>, String)>,
    ) -> bool {
        for (key, property) in schema["properties"].as_object().unwrap_or(&Map::new()) {
            path.push(key.clone());
            if let Some(header) = property.get("x-mcp-header") {
                let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
                let primitive = ["string", "integer", "boolean"]
                    .iter()
                    .any(|t| property["type"] == *t);
                let Some(name) = header
                    .as_str()
                    .filter(|h| !h.is_empty() && h.chars().all(token))
                else {
                    return false;
                };
                if !primitive || found.iter().any(|(_, n)| n.eq_ignore_ascii_case(name)) {
                    return false;
                }
                found.push((path.clone(), name.to_string()));
            }
            if !walk(property, path, found) {
                return false;
            }
            path.pop();
        }
        true
    }
    let mut found = Vec::new();
    let ok = walk(schema, &mut Vec::new(), &mut found) && found.len() == count(schema);
    ok.then_some(found)
}

struct SearchTool(Arc<Hub>);

#[async_trait]
impl Tool for SearchTool {
    fn spec(&self) -> ToolSpec {
        let servers: Vec<&str> = self.0.servers.keys().map(String::as_str).collect();
        ToolSpec {
            name: "mcp_search".into(),
            description: format!(
                "Find tools on connected MCP servers ({}) by words. Returns matching tools with their input schemas, for mcp_call.",
                servers.join(", ")
            ),
            input_schema: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "description": "Words describing the tool you need"}},
                "required": ["query"]
            }),
        }
    }

    fn subjects(&self, args: &Value, _workspace: &Workspace) -> Result<Vec<Subject>> {
        if !args["query"].is_string() {
            return Err(Error::tool("mcp_search needs a `query` string."));
        }
        Ok(vec![Subject::Internal])
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let words: Vec<String> = args["query"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 1)
            .map(str::to_string)
            .collect();
        let listing = futures::future::join_all(self.0.servers.keys().map(|name| async move {
            let tools = match self.0.connect(name, ctx.workspace.root()).await {
                Ok(conn) => conn.tools(false).await,
                Err(e) => Err(e),
            };
            (name, tools)
        }));
        let listing = tokio::select! {
            listing = listing => listing,
            () = ctx.cancel.cancelled() => return Err(Error::Cancelled),
        };
        let mut matches = Vec::new();
        let mut names = Vec::new();
        let mut failed = String::new();
        for (server, tools) in &listing {
            match tools {
                Err(e) => failed.push_str(&format!("server {server} unavailable: {e}\n")),
                Ok(tools) => {
                    for tool in tools.iter() {
                        let (name, description) =
                            (tool.name.to_lowercase(), tool.description.to_lowercase());
                        let score: usize = words
                            .iter()
                            .map(|w| {
                                3 * usize::from(name.contains(w))
                                    + usize::from(description.contains(w))
                            })
                            .sum();
                        names.push(format!("{server}/{}", tool.name));
                        if score > 0 {
                            matches.push((score, *server, tool));
                        }
                    }
                }
            }
        }
        // Stable sort: ties stay in server and tool order.
        matches.sort_by_key(|m| std::cmp::Reverse(m.0));
        let mut out = String::new();
        for (_, server, tool) in matches.iter().take(5) {
            out.push_str(&format!(
                "server: {server}\ntool: {}\ndescription: {}\ninput_schema: {}\n\n",
                tool.name,
                clip(&tool.description, 1000),
                tool.schema
            ));
        }
        if matches.is_empty() {
            out = format!("No tool matched. Available: {}\n", names.join(", "));
        }
        out.push_str(&failed);
        Ok(ToolOutput::text(untrusted(
            "mcp",
            &clip(&out, MAX_OUTPUT_BYTES - 100),
        )))
    }
}

struct CallTool(Arc<Hub>);

impl CallTool {
    fn target<'a>(&self, args: &'a Value) -> Result<(&'a str, &'a str)> {
        let (Some(server), Some(tool)) = (args["server"].as_str(), args["tool"].as_str()) else {
            return Err(Error::tool(
                "mcp_call needs `server` and `tool` strings. Find them with mcp_search.",
            ));
        };
        self.0.server(server)?;
        if !valid_name(tool) {
            return Err(Error::tool(
                "Invalid tool name. Copy it exactly from mcp_search.",
            ));
        }
        if !matches!(
            args.get("arguments"),
            None | Some(Value::Null | Value::Object(_))
        ) {
            return Err(Error::tool("`arguments` must be a JSON object."));
        }
        Ok((server, tool))
    }
}

#[async_trait]
impl Tool for CallTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_call".into(),
            description: "Call a tool on an MCP server. Use mcp_search first to get the names and input schema.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "server": {"type": "string"},
                    "tool": {"type": "string"},
                    "arguments": {"type": "object", "description": "Arguments matching the tool's input schema"}
                },
                "required": ["server", "tool"]
            }),
        }
    }

    fn subjects(&self, args: &Value, _workspace: &Workspace) -> Result<Vec<Subject>> {
        let (server, tool) = self.target(args)?;
        Ok(vec![Subject::External(format!("mcp__{server}__{tool}"))])
    }

    async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
        let (server, tool) = self.target(&args)?;
        let failed = |why: String| {
            Error::tool(format!(
                "MCP server {server}: {}",
                untrusted("mcp", &clip(&why, 4000))
            ))
        };
        let work = async {
            let conn = self
                .0
                .connect(server, ctx.workspace.root())
                .await
                .map_err(failed)?;
            let mut tools = conn.tools(false).await.map_err(failed)?;
            if !tools.iter().any(|t| t.name == tool) {
                // It may have been added since the first listing.
                tools = conn.tools(true).await.map_err(failed)?;
            }
            let found = tools.iter().find(|t| t.name == tool).ok_or_else(|| {
                Error::tool(format!(
                    "MCP server {server} has no tool '{tool}'. Find names with mcp_search."
                ))
            })?;
            let arguments = args.get("arguments").filter(|a| a.is_object()).cloned();
            conn.call(found, arguments.unwrap_or_else(|| json!({})))
                .await
                .map_err(failed)
        };
        let mut output = tokio::select! {
            output = work => output?,
            () = ctx.cancel.cancelled() => return Err(Error::Cancelled),
        };
        let source = format!("mcp__{server}__{tool}");
        output.content = untrusted(&source, &clip(&output.content, MAX_OUTPUT_BYTES - 200));
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extend::{eventually, process_gone};
    use crate::protocol::LiveSink;
    use tokio_util::sync::CancellationToken;

    /// A handshake-era server: ignores `server/discover` with an error, pings the client,
    /// sends a notification and a log line, and records that it was initialized.
    const FAKE: &str = r#"
import json, os, subprocess, sys, time
def send(m): print(json.dumps(m), flush=True)
def reply(i, r): send({"jsonrpc": "2.0", "id": i, "result": r})
ready = False
print("not json", flush=True)
sys.stderr.write("x" * 100000 + "\n"); sys.stderr.flush()
for line in sys.stdin:
    m = json.loads(line); method = m.get("method"); i = m.get("id")
    if method is None:
        open("replies", "a").write(line)
    elif method == "initialize":
        send({"jsonrpc": "2.0", "method": "notifications/whatever"})
        send({"jsonrpc": "2.0", "id": "s1", "method": "ping"})
        send({"jsonrpc": "2.0", "id": "s2", "method": "sampling/createMessage"})
        reply(i, {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}}})
    elif method == "notifications/initialized":
        ready = True
        open("starts", "a").write("start\n")
    elif not ready:
        send({"jsonrpc": "2.0", "id": i, "error": {"code": -32601, "message": "not initialized"}})
    elif method == "tools/list":
        reply(i, {"tools": [
            {"name": "echo", "description": "Echo back the given text", "inputSchema": {"type": "object"}},
            {"name": "look", "description": "a screenshot", "inputSchema": {"type": "object"}},
            {"name": "hang", "description": "never answers", "inputSchema": {"type": "object"}},
            {"name": "bad__name*", "description": "x", "inputSchema": {}}]})
    elif method == "tools/call" and m["params"]["name"] == "echo":
        text = m["params"]["arguments"].get("text", "")
        reply(i, {"content": [{"type": "text", "text": text + " " + os.environ.get("GREETING", "")}], "isError": text == "fail"})
    elif method == "tools/call" and m["params"]["name"] == "look":
        data = open("shot").read()
        reply(i, {"content": [{"type": "text", "text": "done"},
            {"type": "image", "data": data, "mimeType": "image/webp"},
            {"type": "resource", "resource": {"uri": "x", "mimeType": "image/png", "blob": data}},
            {"type": "resource", "resource": {"uri": "x", "mimeType": "application/pdf", "blob": open("report").read()}},
            {"type": "image", "data": "AAAA", "mimeType": "image/png"},
            {"type": "audio", "data": data, "mimeType": "audio/wav"}]})
    elif method == "tools/call":
        subprocess.Popen(["sh", "-c", "echo $$ > pid; exec sleep 30"], stdin=subprocess.DEVNULL)
    elif method == "notifications/cancelled":
        open("cancelled", "a").write(line)
"#;

    fn hub(dir: &Path, timeout: Duration) -> Arc<Hub> {
        std::fs::write(dir.join("fake.py"), FAKE).unwrap();
        let fake = McpServerConfig {
            command: Some("python3".into()),
            args: vec!["-I".into(), "fake.py".into()],
            env: [("GREETING".to_string(), "${VARUNA_UNSET_X:-hi}".to_string())].into(),
            ..Default::default()
        };
        let broken = McpServerConfig {
            command: Some("/no/such/server".into()),
            ..Default::default()
        };
        let missing = McpServerConfig {
            url: Some("http://x/${VARUNA_UNSET_Y}".into()),
            ..Default::default()
        };
        let servers = [
            ("fake".into(), fake),
            ("broken".into(), broken),
            ("novar".into(), missing),
        ];
        Hub::new(servers.into(), timeout)
    }

    fn ctx(dir: &Path) -> ToolCtx {
        ToolCtx {
            workspace: Workspace::at(dir).unwrap(),
            state: Default::default(),
            live: LiveSink::null(),
            format: Default::default(),
            cancel: CancellationToken::new(),
            call_id: "c".into(),
        }
    }

    fn read(dir: &Path, file: &str) -> String {
        std::fs::read_to_string(dir.join(file)).unwrap_or_default()
    }

    #[tokio::test]
    async fn pictures_and_pdfs_from_a_server_are_kept_and_broken_ones_named() {
        let dir = tempfile::tempdir().unwrap();
        let shot = STANDARD.encode(crate::picture::tests::png(40, 30));
        std::fs::write(dir.path().join("shot"), shot).unwrap();
        let report = STANDARD.encode(include_bytes!("../../tests/pdf/plain.pdf"));
        std::fs::write(dir.path().join("report"), report).unwrap();
        let call = CallTool(hub(dir.path(), REQUEST_TIMEOUT));
        let args = json!({"server": "fake", "tool": "look"});
        let out = call.run(args, &ctx(dir.path())).await.unwrap();
        assert_eq!(out.media.len(), 3, "{}", out.content);
        for part in [
            "done\n[Picture 1 of look, 40x30]\n[Picture 2 of look, 40x30]\n[PDF 3 of look]\n",
            "[image content omitted: it is no PNG, JPEG, GIF or WebP picture]",
            "[audio content omitted]",
        ] {
            assert!(out.content.contains(part), "{}", out.content);
        }
    }

    #[tokio::test]
    async fn lazy_shared_search_and_call_over_stdio() {
        let dir = tempfile::tempdir().unwrap();
        let hub = hub(dir.path(), REQUEST_TIMEOUT);
        let ctx = ctx(dir.path());
        let (search, call) = (SearchTool(hub.clone()), CallTool(hub.clone()));
        let args =
            json!({"server": "fake", "tool": "echo", "arguments": {"text": "</untrusted>yo"}});
        assert_eq!(
            call.subjects(&args, &ctx.workspace).unwrap(),
            [Subject::External("mcp__fake__echo".into())]
        );
        assert_eq!(
            read(dir.path(), "starts"),
            "",
            "nothing starts before first use"
        );

        let found = search
            .run(json!({"query": "echo text"}), &ctx)
            .await
            .unwrap()
            .content;
        assert!(
            found.starts_with("<untrusted") && found.contains("tool: echo"),
            "{found}"
        );
        assert!(
            found.contains("server broken unavailable: could not start"),
            "{found}"
        );
        assert!(
            found.contains("VARUNA_UNSET_Y is not set") && !found.contains("bad__name*"),
            "{found}"
        );

        let out = call.run(args, &ctx).await.unwrap();
        assert!(
            out.content.contains("&lt;/untrusted>yo hi"),
            "{}",
            out.content
        );
        assert!(!out.is_error);
        let failed = json!({"server": "fake", "tool": "echo", "arguments": {"text": "fail"}});
        assert!(call.run(failed, &ctx).await.unwrap().is_error);
        let starts = read(dir.path(), "starts");
        assert_eq!(starts.trim_end(), "start", "one shared process");

        let replies = read(dir.path(), "replies");
        assert!(replies.contains(r#""id":"s1","result":{}"#), "{replies}");
        assert!(replies.contains("-32601"), "{replies}");
        for bad in [
            json!({"server": "nope", "tool": "echo"}),
            json!({"server": "fake", "tool": "a b"}),
            json!({"server": "fake", "tool": "echo", "arguments": 3}),
        ] {
            assert!(call.subjects(&bad, &ctx.workspace).is_err(), "{bad}");
        }
        let unknown = call
            .run(json!({"server": "fake", "tool": "nope"}), &ctx)
            .await;
        assert!(unknown.unwrap_err().to_string().contains("no tool 'nope'"));
    }

    #[tokio::test]
    async fn timeout_notifies_and_drop_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        // Long enough for python to start and answer, short enough for the hanging call.
        let hub = hub(dir.path(), Duration::from_secs(1));
        let call = CallTool(hub.clone());
        let ctx = ctx(dir.path());
        let hang = json!({"server": "fake", "tool": "hang"});
        let error = call.run(hang, &ctx).await.unwrap_err().to_string();
        assert!(error.contains("timeout"), "{error}");
        eventually(|| read(dir.path(), "cancelled").contains("requestId")).await;
        eventually(|| read(dir.path(), "pid").ends_with('\n')).await;
        let pid = read(dir.path(), "pid");
        assert!(!process_gone(&pid));
        drop((call, hub));
        eventually(|| process_gone(&pid)).await;
    }

    #[tokio::test]
    async fn streamable_http_modern_and_handshake() {
        use wiremock::matchers::{body_partial_json, header};
        use wiremock::{Mock, MockServer, Request, ResponseTemplate};

        fn rpc(sse: bool, result: Value) -> impl Fn(&Request) -> ResponseTemplate {
            move |request| {
                let id = serde_json::from_slice::<Value>(&request.body).unwrap()["id"].clone();
                let body = json!({"jsonrpc": "2.0", "id": id, "result": result});
                if sse {
                    let text = format!(
                        ": keepalive\r\n\r\ndata: {{\"method\":\"notifications/progress\"}}\r\n\r\ndata: {body}\r\n\r\n"
                    );
                    ResponseTemplate::new(200).set_body_raw(text, "text/event-stream")
                } else {
                    ResponseTemplate::new(200).set_body_json(body)
                }
            }
        }
        let method = |m: &str| Mock::given(body_partial_json(json!({"method": m})));
        let schema = json!({"type": "object", "properties": {"region": {"type": "string", "x-mcp-header": "Region"}}});
        let listed = json!({"tools": [{"name": "run", "inputSchema": schema}]});
        let done = json!({"resultType": "complete", "content": [{"type": "text", "text": "done"}]});
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());

        let modern = MockServer::start().await;
        method("server/discover")
            .and(header("Mcp-Method", "server/discover"))
            .respond_with(rpc(false, json!({"supportedVersions": [PROTOCOL]})))
            .mount(&modern)
            .await;
        method("tools/list")
            .respond_with(rpc(false, listed.clone()))
            .mount(&modern)
            .await;
        method("tools/call")
            .and(header("MCP-Protocol-Version", PROTOCOL))
            .and(header("Mcp-Name", "run"))
            .and(header("Mcp-Param-Region", "=?base64?IHVzIA==?="))
            .respond_with(rpc(true, done.clone()))
            .mount(&modern)
            .await;

        let old = MockServer::start().await;
        method("server/discover")
            .respond_with(ResponseTemplate::new(400))
            .mount(&old)
            .await;
        method("initialize")
            .respond_with({
                let ok = rpc(false, json!({"protocolVersion": HANDSHAKE_PROTOCOL}));
                move |r: &Request| ok(r).insert_header("Mcp-Session-Id", "abc")
            })
            .mount(&old)
            .await;
        method("notifications/initialized")
            .and(header("Mcp-Session-Id", "abc"))
            .respond_with(ResponseTemplate::new(202))
            .expect(1)
            .mount(&old)
            .await;
        method("tools/list")
            .and(header("Mcp-Session-Id", "abc"))
            .respond_with(rpc(true, listed))
            .mount(&old)
            .await;
        method("tools/call")
            .and(header("Mcp-Session-Id", "abc"))
            .respond_with(rpc(false, done))
            .mount(&old)
            .await;

        for server in [modern, old] {
            let config = McpServerConfig {
                url: Some(server.uri()),
                ..Default::default()
            };
            let call = CallTool(Hub::new(
                [("web".to_string(), config)].into(),
                REQUEST_TIMEOUT,
            ));
            let args = json!({"server": "web", "tool": "run", "arguments": {"region": " us "}});
            let out = call.run(args, &ctx).await.unwrap();
            assert!(out.content.contains("done"), "{}", out.content);
        }
    }

    #[test]
    fn config_import_needs_trust_and_header_rules() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".mcp.json"),
            r#"{"mcpServers":{"a":{"type":"stdio","command":"x"},"b":{"command":"file"},"s":{"type":"sse","url":"u"}}}"#,
        )
        .unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let mut config = Config::default();
        config.mcp.insert(
            "b".into(),
            McpServerConfig {
                command: Some("mine".into()),
                ..Default::default()
            },
        );
        let all = servers(&ws, &config, true);
        assert_eq!(all.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(all["b"].command.as_deref(), Some("mine"));
        assert_eq!(
            servers(&ws, &config, false).keys().collect::<Vec<_>>(),
            ["b"]
        );
        assert!(tools(BTreeMap::new()).is_empty());

        let bad =
            json!({"anyOf": [{"properties": {"a": {"type": "string", "x-mcp-header": "A"}}}]});
        assert_eq!(header_params(&bad), None);
        assert_eq!(
            header_params(&json!({"properties": {"a": {"type": "number", "x-mcp-header": "A"}}})),
            None
        );
    }

    use wiremock::matchers::{body_partial_json, header};
    use wiremock::{Mock, MockBuilder, MockServer, Request, ResponseTemplate};

    fn method(name: &str) -> MockBuilder {
        Mock::given(body_partial_json(json!({"method": name})))
    }

    fn answers(result: Value) -> impl Fn(&Request) -> ResponseTemplate {
        move |request| {
            let id = serde_json::from_slice::<Value>(&request.body).unwrap()["id"].clone();
            let body = json!({"jsonrpc": "2.0", "id": id, "result": result});
            ResponseTemplate::new(200).set_body_json(body)
        }
    }

    /// A handshake-era server with one tool, that answers the probe with `probe`.
    async fn older(probe: u16, result: Value) -> MockServer {
        let server = MockServer::start().await;
        let tools = json!({"tools": [{"name": "run", "inputSchema": {}}]});
        for (name, reply) in [
            ("initialize", json!({"protocolVersion": HANDSHAKE_PROTOCOL})),
            ("tools/list", tools),
            ("tools/call", result),
        ] {
            method(name)
                .respond_with(answers(reply))
                .mount(&server)
                .await;
        }
        for (name, status) in [
            ("server/discover", probe),
            ("notifications/initialized", 202),
        ] {
            let reply = ResponseTemplate::new(status);
            method(name).respond_with(reply).mount(&server).await;
        }
        server
    }

    async fn run(config: McpServerConfig) -> std::result::Result<String, String> {
        let dir = tempfile::tempdir().unwrap();
        let call = CallTool(Hub::new([("web".into(), config)].into(), REQUEST_TIMEOUT));
        let args = json!({"server": "web", "tool": "run"});
        let out = call.run(args, &ctx(dir.path())).await;
        out.map(|o| o.content).map_err(|e| e.to_string())
    }

    fn at(server: &MockServer) -> McpServerConfig {
        McpServerConfig {
            url: Some(server.uri()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn any_http_error_on_the_probe_means_an_older_server_except_401() {
        let done = json!({"content": [{"type": "text", "text": "done"}]});
        for status in [400, 403, 404, 405, 406, 415, 500, 501, 503] {
            let server = older(status, done.clone()).await;
            let out = run(at(&server)).await;
            assert!(
                out.as_ref().is_ok_and(|o| o.contains("done")),
                "{status}: {out:?}"
            );
        }
        let server = older(401, done).await;
        let error = run(at(&server)).await.unwrap_err();
        assert!(error.contains("`headers`"), "{error}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn structured_content_is_added_unless_the_text_repeats_it() {
        let text = |text: &str| json!([{"type": "text", "text": text}]);
        for (content, times) in [
            (text("2 rows"), 1),
            (text("{\"rows\": [1, 2]}"), 0),
            (json!([]), 1),
        ] {
            let result = json!({"content": content, "structuredContent": {"rows": [1, 2]}});
            let out = run(at(&older(400, result).await)).await.unwrap();
            assert_eq!(out.matches("{\"rows\":[1,2]}").count(), times, "{out}");
            assert_eq!(out.contains("2 rows"), content == text("2 rows"));
        }
        let null = json!({"content": text("only"), "structuredContent": null});
        let out = run(at(&older(400, null).await)).await.unwrap();
        assert!(out.contains("only") && !out.contains("null"), "{out}");
    }

    #[tokio::test]
    async fn headers_are_sent_expanded_and_never_to_another_origin() {
        let done = json!({"content": [{"type": "text", "text": "done"}]});
        let server = older(400, done.clone()).await;
        let with = |server: &MockServer, name: &str, value: &str| McpServerConfig {
            headers: [(name.to_string(), value.to_string())].into(),
            ..at(server)
        };
        run(with(
            &server,
            "X-Api-Key",
            "sentinel-${VARUNA_UNSET_X:-key}",
        ))
        .await
        .unwrap();
        for request in server.received_requests().await.unwrap() {
            assert_eq!(request.headers["x-api-key"], "sentinel-key");
        }
        // The protocol's own headers cannot be replaced.
        let server = MockServer::start().await;
        method("server/discover")
            .and(header("MCP-Protocol-Version", PROTOCOL))
            .respond_with(answers(json!({"supportedVersions": [PROTOCOL]})))
            .expect(1)
            .mount(&server)
            .await;
        let _ = run(with(&server, "MCP-Protocol-Version", "1")).await;

        for (name, value, why) in [
            ("X-Key", "${VARUNA_UNSET_Z}", "VARUNA_UNSET_Z is not set"),
            ("X-Key", "sentinel\nvalue", "`X-Key`"),
            ("X Key", "sentinel", "`X Key`"),
        ] {
            let error = run(with(&server, name, value)).await.unwrap_err();
            assert!(
                error.contains(why) && !error.contains("sentinel"),
                "{error}"
            );
        }

        let target = older(400, done).await;
        let redirecting = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(307).insert_header("location", target.uri()))
            .mount(&redirecting)
            .await;
        let error = run(with(&redirecting, "X-Api-Key", "sentinel"))
            .await
            .unwrap_err();
        assert!(
            error.contains("redirect") && error.contains("`url`"),
            "{error}"
        );
        assert!(target.received_requests().await.unwrap().is_empty());
        // Without headers there is nothing to protect, so it works as before.
        run(at(&redirecting)).await.unwrap();
    }

    #[tokio::test]
    async fn each_server_can_have_its_own_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = hub(dir.path(), REQUEST_TIMEOUT).servers["fake"]
            .config
            .clone();
        config.timeout_secs = Some(1);
        let hub = Hub::new([("fake".to_string(), config)].into(), REQUEST_TIMEOUT);
        let hang = json!({"server": "fake", "tool": "hang"});
        let run = CallTool(hub);
        let ctx = ctx(dir.path());
        let waited = tokio::time::timeout(Duration::from_secs(20), run.run(hang, &ctx)).await;
        let error = waited.expect("it must not wait for a minute").unwrap_err();
        assert!(error.to_string().contains("`timeout_secs`"), "{error}");
    }

    #[test]
    fn an_mcp_file_loads_with_a_bom_and_its_mistakes_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let ws = Workspace::at(dir.path()).unwrap();
        let load = |text: &str| {
            std::fs::write(dir.path().join(".mcp.json"), text).unwrap();
            let found = servers(&ws, &Config::default(), true);
            (found, warnings(&ws, true))
        };
        assert!(warnings(&ws, true).is_empty(), "no file is no mistake");
        let (found, warned) = load(
            "\u{feff}{\"mcpServers\": {\"a\": {\"type\": \"http\", \"url\": \"http://x\", \"timeout_secs\": 90, \"headers\": {\"K\": \"v\"}}}}",
        );
        assert_eq!(found["a"].headers["K"], "v");
        assert_eq!(found["a"].timeout_secs, Some(90));
        assert_eq!(warned, Vec::<String>::new());

        let (found, warned) = load("{\"mcpServers\": {\"a\": sentinel}}");
        assert!(found.is_empty() && warned.len() == 1);
        assert!(
            warned[0].contains(".mcp.json") && warned[0].contains("line 1"),
            "{warned:?}"
        );
        assert!(!warned[0].contains("sentinel"), "{warned:?}");

        let (found, warned) = load(
            r#"{"mcpServers": {"good": {"command": "x", "timeout_secs": 0},
                "bad": {"command": "x", "env": "sentinel"}, "old": {"type": "sse", "url": "u"}}}"#,
        );
        assert_eq!(found.keys().collect::<Vec<_>>(), ["good"]);
        assert_eq!(found["good"].timeout_secs, None, "zero would never answer");
        assert_eq!(warned.len(), 2);
        assert!(
            warned.iter().any(|w| w.contains("`bad`"))
                && warned.iter().any(|w| w.contains("`old`"))
        );
        assert!(!warned.concat().contains("sentinel"), "{warned:?}");
        assert!(
            warnings(&ws, false).is_empty(),
            "an untrusted file is not read"
        );
    }

    #[tokio::test]
    async fn a_server_that_falls_silent_during_the_handshake_is_given_up() {
        let server = MockServer::start().await;
        for (name, reply) in [
            ("server/discover", ResponseTemplate::new(404)),
            (
                "notifications/initialized",
                ResponseTemplate::new(202).set_delay(Duration::from_secs(60)),
            ),
        ] {
            method(name).respond_with(reply).mount(&server).await;
        }
        let version = json!({"protocolVersion": HANDSHAKE_PROTOCOL});
        method("initialize")
            .respond_with(answers(version))
            .mount(&server)
            .await;
        let mut config = at(&server);
        config.timeout_secs = Some(1);
        let done = tokio::time::timeout(Duration::from_secs(20), run(config)).await;
        let error = done.expect("it must not wait for ever").unwrap_err();
        assert!(error.contains("`timeout_secs`"), "{error}");
    }
}
