//! `varuna mcp serve`: exposes Varuna's own tools over stdio.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{RwLock, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::Result;
use crate::config;
use crate::pdf;
use crate::permissions::{Decision, Policy};
use crate::protocol::LiveSink;
use crate::tools::{Registry, Subject, ToolCtx, ToolOutput};
use crate::workspace::Workspace;

use super::{HANDSHAKE_PROTOCOL, MAX_MESSAGE, META_VERSION, PROTOCOL, local, read_message};

const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// Why a call is refused, or `None` to run it.
pub(crate) type Gate = Arc<dyn Fn(&str, &[Subject]) -> Option<String> + Send + Sync>;

/// Serve until stdin closes. The caller passes a read-only registry unless the user opted into more.
pub async fn serve_stdio(registry: Registry, workspace: Workspace, policy: Policy) -> Result<()> {
    let root = workspace.clone();
    let gate: Gate = Arc::new(
        move |tool, subjects| match policy.decide(tool, subjects, &root) {
            Decision::Allow => None,
            Decision::Deny(why) => Some(format!("Permission denied: {why}")),
            // There is nobody to ask here, so this is a refusal too.
            Decision::Ask(why) => {
                let way_out = match policy.useful_setting(tool, subjects, &root) {
                    Some(rule) => format!(
                        ". The user can allow it with permissions.allow = [\"{rule}\"] in {}; a rule in the project's own settings does not count here",
                        config::user_config_dir().join("config.toml").display()
                    ),
                    None => String::new(),
                };
                Some(format!(
                    "Permission denied: {why}. `varuna mcp serve` cannot ask{way_out}"
                ))
            }
        },
    );
    let input = BufReader::new(tokio::io::stdin());
    let ctx = context(workspace, LiveSink::null(), CancellationToken::new());
    serve(input, tokio::io::stdout(), registry, ctx, gate).await
}

/// What the tools of one connection share. Cancelling `stop` cancels the calls it is working on.
pub(crate) fn context(workspace: Workspace, live: LiveSink, stop: CancellationToken) -> ToolCtx {
    ToolCtx {
        workspace,
        state: Default::default(),
        live,
        // It runs programs of the project, and nobody can say here that it is trusted.
        format: Default::default(),
        cancel: stop,
        call_id: String::new(),
    }
}

/// Join stdin and stdout to a server another Varuna runs at `address`. An agent can only start a
/// program, and the tools must run where the user sees their progress and is asked.
pub async fn connect_stdio(address: &std::path::Path) -> Result<()> {
    let (mut from, mut to) = tokio::io::split(local::connect(address).await?);
    let (mut stdin, mut stdout) = (tokio::io::stdin(), tokio::io::stdout());
    tokio::select! {
        done = tokio::io::copy(&mut from, &mut stdout) => done?,
        done = async {
            let done = tokio::io::copy(&mut stdin, &mut to).await;
            // The agent left. The server sees the end, and stops what it was doing.
            let _ = to.shutdown().await;
            done
        } => done?,
    };
    Ok(())
}

#[derive(Clone)]
struct Shared {
    registry: Registry,
    ctx: ToolCtx,
    gate: Gate,
    /// Read-only calls run together; anything else runs alone.
    writes: Arc<RwLock<()>>,
}

pub(crate) async fn serve(
    mut input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin + Send + 'static,
    registry: Registry,
    ctx: ToolCtx,
    gate: Gate,
) -> Result<()> {
    let stop = ctx.cancel.child_token();
    let shared = Shared {
        registry,
        ctx,
        gate,
        writes: Default::default(),
    };
    let (send, mut outbox) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        while let Some(message) = outbox.recv().await {
            output.write_all(format!("{message}\n").as_bytes()).await?;
            output.flush().await?;
        }
        Ok::<_, std::io::Error>(())
    });

    let mut calls = JoinSet::new();
    let mut running: HashMap<String, CancellationToken> = HashMap::new();
    let mut line = Vec::new();
    let read_error = loop {
        // Cancel-safe: a partial message stays in `line` when a call finishes first.
        let bytes = tokio::select! {
            read = read_message(&mut input, &mut line, MAX_MESSAGE) => match read {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break None,
                Err(e) => break Some(e),
            },
            Some(done) = calls.join_next() => {
                if let Ok(id) = done {
                    running.remove(&id);
                }
                continue;
            }
        };
        if bytes.trim_ascii().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
            let _ = send.send(failure(&Value::Null, -32700, "Parse error", Value::Null));
            continue;
        };
        let id = message.get("id").cloned();
        let params = &message["params"];
        let Some(method) = message["method"].as_str() else {
            // A response to us would be unexpected; anything else without a method is invalid.
            if message.get("result").is_none() && message.get("error").is_none() {
                let _ = send.send(failure(
                    &Value::Null,
                    -32600,
                    "Invalid request",
                    Value::Null,
                ));
            }
            continue;
        };
        let Some(id) = id else {
            if method == "notifications/cancelled"
                && let Some(token) = running.get(&params["requestId"].to_string())
            {
                token.cancel();
            }
            continue;
        };
        if let Some(version) = params["_meta"][META_VERSION].as_str()
            && version != PROTOCOL
        {
            let data = json!({"supported": [PROTOCOL, HANDSHAKE_PROTOCOL], "requested": version});
            let _ = send.send(failure(&id, -32022, "Unsupported protocol version", data));
            continue;
        }
        let reply = match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or_default();
                let known = ["2024-11-05", "2025-03-26", "2025-06-18", HANDSHAKE_PROTOCOL];
                let version = if known.contains(&asked) {
                    asked
                } else {
                    HANDSHAKE_PROTOCOL
                };
                success(
                    &id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {}},
                        "serverInfo": server_info(),
                    }),
                )
            }
            "server/discover" => success(
                &id,
                json!({
                    "supportedVersions": [PROTOCOL, HANDSHAKE_PROTOCOL],
                    "capabilities": {"tools": {}},
                    "ttlMs": 3_600_000,
                    "cacheScope": "private",
                }),
            ),
            "ping" => success(&id, json!({})),
            "tools/list" => {
                let tools: Vec<Value> = shared
                    .registry
                    .specs()
                    .into_iter()
                    .map(|s| json!({"name": s.name, "description": s.description, "inputSchema": s.input_schema}))
                    .collect();
                success(
                    &id,
                    json!({"tools": tools, "ttlMs": 3_600_000, "cacheScope": "private"}),
                )
            }
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default().to_string();
                if shared.registry.get(&name).is_none() {
                    failure(&id, -32602, &format!("Unknown tool: {name}"), Value::Null)
                } else {
                    let arguments = params
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                    let token = stop.child_token();
                    let key = id.to_string();
                    running.insert(key.clone(), token.clone());
                    let (shared, send) = (shared.clone(), send.clone());
                    calls.spawn(async move {
                        let work = call(shared, name, arguments, key.clone(), token.clone());
                        tokio::pin!(work);
                        let result = tokio::select! {
                            result = &mut work => Some(result),
                            () = token.cancelled() => {
                                // Let the tool kill its own children before it is dropped.
                                let _ = tokio::time::timeout(CANCEL_GRACE, work).await;
                                None
                            }
                        };
                        // A cancelled request gets no response.
                        if let Some(result) = result.filter(|_| !token.is_cancelled()) {
                            let _ = send.send(success(&id, result));
                        }
                        key
                    });
                    continue;
                }
            }
            _ => failure(&id, -32601, "Method not found", Value::Null),
        };
        let _ = send.send(reply);
    };

    stop.cancel();
    while calls.join_next().await.is_some() {}
    drop(send);
    // A client that closed its end is not our failure.
    let _ = writer.await;
    read_error.map_or(Ok(()), |e| Err(e.into()))
}

async fn call(
    shared: Shared,
    name: String,
    arguments: Value,
    call_id: String,
    cancel: CancellationToken,
) -> Value {
    let outcome = async {
        let tool = shared
            .registry
            .get(&name)
            .ok_or_else(|| crate::Error::tool("Unknown tool"))?;
        let subjects = tool.subjects(&arguments, &shared.ctx.workspace)?;
        if let Some(refusal) = (shared.gate)(&name, &subjects) {
            return Err(crate::Error::tool(refusal));
        }
        let ctx = ToolCtx {
            call_id,
            cancel,
            ..shared.ctx.clone()
        };
        if tool.read_only() {
            let _running = shared.writes.read().await;
            tool.run(arguments, &ctx).await
        } else {
            let _running = shared.writes.write().await;
            tool.run(arguments, &ctx).await
        }
    };
    // A panicking tool must still answer the request.
    let outcome = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(outcome)).await;
    let output = match outcome {
        Ok(Ok(output)) => output,
        failed => ToolOutput {
            content: match failed {
                Ok(Err(e)) => e.to_string(),
                _ => "The tool crashed. Try different arguments.".into(),
            },
            is_error: true,
            ..ToolOutput::default()
        },
    };
    let mut content = vec![json!({"type": "text", "text": output.content})];
    content.extend(output.media.iter().map(|one| {
        let data = STANDARD.encode(&one.bytes);
        match one.mime {
            pdf::MIME => json!({"type": "resource", "resource":
                {"uri": format!("file:///{}", one.name.replace(' ', "%20")), "mimeType": one.mime, "blob": data}}),
            _ => json!({"type": "image", "data": data, "mimeType": one.mime}),
        }
    }));
    json!({"content": content, "isError": output.is_error})
}

fn server_info() -> Value {
    json!({"name": "varuna", "version": env!("CARGO_PKG_VERSION")})
}

/// `resultType` and `_meta` are for 2026-07-28 clients; older ones ignore them.
fn success(id: &Value, mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    result["_meta"] = json!({"io.modelcontextprotocol/serverInfo": server_info()});
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn failure(id: &Value, code: i64, message: &str, data: Value) -> Value {
    let mut error = json!({"code": code, "message": message});
    if !data.is_null() {
        error["data"] = data;
    }
    json!({"jsonrpc": "2.0", "id": id, "error": error})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ToolSpec;
    use crate::tools::{Tool, ToolOutput};
    use async_trait::async_trait;
    use tokio::io::{AsyncBufReadExt, DuplexStream, Lines, ReadHalf, WriteHalf};

    struct Echo(Arc<tokio::sync::Notify>, Arc<std::sync::atomic::AtomicBool>);

    #[async_trait]
    impl Tool for Echo {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "echo".into(),
                description: "d".into(),
                input_schema: json!({"type": "object"}),
            }
        }
        fn subjects(&self, args: &Value, _: &Workspace) -> Result<Vec<Subject>> {
            match args["text"].as_str() {
                Some(text) => Ok(vec![Subject::Exec(text.into())]),
                None => Err(crate::Error::tool("echo needs `text`")),
            }
        }
        fn read_only(&self) -> bool {
            true
        }
        async fn run(&self, args: Value, ctx: &ToolCtx) -> Result<ToolOutput> {
            if args["text"] == "hang" {
                self.0.notify_one();
                ctx.cancel.cancelled().await;
                self.1.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(ToolOutput::text(args["text"].as_str().unwrap_or_default()))
        }
    }

    type Client = (
        WriteHalf<DuplexStream>,
        Lines<BufReader<ReadHalf<DuplexStream>>>,
    );

    async fn ask((write, read): &mut Client, line: &str) -> Value {
        write
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        serde_json::from_str(&read.next_line().await.unwrap().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn speaks_both_eras_refuses_and_cancels_on_eof() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path()).unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut registry = Registry::default();
        registry.register(Arc::new(Echo(started.clone(), dropped.clone())));
        let gate: Gate = Arc::new(|_, subjects| {
            (subjects == [Subject::Exec("secret".into())]).then(|| "Permission denied: no".into())
        });
        let (near, far) = tokio::io::duplex(1 << 16);
        let (far_read, far_write) = tokio::io::split(far);
        let ctx = context(workspace, LiveSink::null(), CancellationToken::new());
        let server = tokio::spawn(serve(
            BufReader::new(far_read),
            far_write,
            registry,
            ctx,
            gate,
        ));
        let (near_read, near_write) = tokio::io::split(near);
        let mut client = (near_write, BufReader::new(near_read).lines());

        let init = ask(&mut client, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#).await;
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        client
            .0
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n\n")
            .await
            .unwrap();
        assert_eq!(ask(&mut client, "{oops").await["error"]["code"], -32700);
        assert_eq!(ask(&mut client, "[]").await["error"]["code"], -32600);
        assert_eq!(
            ask(&mut client, r#"{"id":2,"method":"ping"}"#).await["id"],
            2
        );
        assert_eq!(
            ask(&mut client, r#"{"id":3,"method":"nope"}"#).await["error"]["code"],
            -32601
        );
        let listed = ask(&mut client, r#"{"id":4,"method":"tools/list"}"#).await;
        assert_eq!(listed["result"]["tools"][0]["name"], "echo");
        let found = ask(&mut client, r#"{"id":5,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#).await;
        assert_eq!(found["result"]["supportedVersions"][0], PROTOCOL);
        let old = ask(&mut client, r#"{"id":6,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"1900-01-01"}}}"#).await;
        assert_eq!(old["error"]["code"], -32022);

        let tool = |id: u32, args: &str| {
            format!(
                r#"{{"id":{id},"method":"tools/call","params":{{"name":"echo","arguments":{args}}}}}"#
            )
        };
        let ok = ask(&mut client, &tool(7, r#"{"text":"hi"}"#)).await;
        assert_eq!(
            (
                &ok["result"]["content"][0]["text"],
                &ok["result"]["isError"]
            ),
            (&json!("hi"), &json!(false))
        );
        for (id, args, expect) in [
            (8, "{}", "needs `text`"),
            (9, r#"{"text":"secret"}"#, "Permission denied"),
        ] {
            let refused = ask(&mut client, &tool(id, args)).await;
            assert_eq!(refused["result"]["isError"], true);
            assert!(
                refused["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(expect)
            );
        }
        let unknown = ask(
            &mut client,
            r#"{"id":10,"method":"tools/call","params":{"name":"rm"}}"#,
        )
        .await;
        assert_eq!(unknown["error"]["code"], -32602);

        client
            .0
            .write_all(format!("{}\n", tool(11, r#"{"text":"hang"}"#)).as_bytes())
            .await
            .unwrap();
        started.notified().await;
        client.0.shutdown().await.unwrap();
        server.await.unwrap().unwrap();
        assert!(
            dropped.load(std::sync::atomic::Ordering::SeqCst),
            "running call was not cancelled"
        );
        assert_eq!(
            client.1.next_line().await.unwrap(),
            None,
            "cancelled calls get no response"
        );
    }
}
