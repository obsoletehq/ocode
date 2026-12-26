//! Stdio MCP server for the tests. `FAKE_MODE` picks its behaviour, `FAKE_LOG` records what it saw.

use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

fn send(message: Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

fn log(line: &str) {
    if let Ok(path) = std::env::var("FAKE_LOG")
        && let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

fn tool(name: &str) -> Value {
    json!({"name": name, "description": "d".repeat(5000), "inputSchema": {"type": "object"}})
}

fn text(id: &Value, text: impl Into<String>) {
    send(json!({"jsonrpc": "2.0", "id": id, "result":
        {"content": [{"type": "text", "text": text.into()}]}}));
}

fn main() {
    let mode = std::env::var("FAKE_MODE").unwrap_or_default();
    let modern = mode == "modern";
    log(&format!("start {}", std::process::id()));
    if mode == "crash_start" {
        eprintln!(
            "boot failed: token={}",
            std::env::var("FAKE_SECRET").unwrap_or_default()
        );
        std::process::exit(3);
    }
    if mode == "hang" {
        std::thread::sleep(Duration::from_secs(600));
    }
    let names: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(
        [
            "echo", "slow", "hang", "crash", "garbage", "huge", "flood", "env", "spawn", "ask",
            "add_tool", "mixed", "fail", "a.b/c", "cwd",
        ]
        .map(String::from)
        .to_vec(),
    ));
    let mut asked: Option<Value> = None;
    let mut subscription: Option<Value> = None;
    let mut lines = std::io::stdin().lock().lines();
    while let Some(Ok(line)) = lines.next() {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = message["id"].clone();
        let params = &message["params"];
        let Some(method) = message["method"].as_str() else {
            // The answer to our own request.
            if let Some(call) = asked.take() {
                text(&call, message.to_string());
            }
            continue;
        };
        log(&format!("got {method}"));
        match method {
            "server/discover" => match mode.as_str() {
                "modern" => send(json!({"jsonrpc": "2.0", "id": id, "result": {
                    "resultType": "complete", "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {"listChanged": true}},
                    "instructions": "modern instructions"}})),
                "silent" => {}
                "die_on_probe" => std::process::exit(4),
                _ => send(json!({"jsonrpc": "2.0", "id": id,
                    "error": {"code": -32601, "message": "Method not found"}})),
            },
            "initialize" if !modern => {
                println!("a stray log line");
                send(json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {"tools": {"listChanged": true}},
                    "serverInfo": {"name": "fake", "version": "1"},
                    "instructions": "use echo"}}));
            }
            "notifications/cancelled" => log(&format!("cancelled {}", params["requestId"])),
            "subscriptions/listen" => subscription = Some(id),
            "ping" => send(json!({"jsonrpc": "2.0", "id": id, "result": {}})),
            "tools/list" => {
                // Two pages.
                let names = names.lock().unwrap().clone();
                let (first, rest) = names.split_at(2);
                let result = match params["cursor"].as_str() {
                    None => json!({"tools": first.iter().map(|n| tool(n)).collect::<Vec<_>>(),
                        "nextCursor": "page2"}),
                    Some(_) => json!({"tools": rest.iter().map(|n| tool(n)).collect::<Vec<_>>()}),
                };
                send(json!({"jsonrpc": "2.0", "id": id, "result": result}));
            }
            "tools/call" => {
                if modern
                    && params["_meta"]["io.modelcontextprotocol/protocolVersion"] != "2026-07-28"
                {
                    send(json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32602, "message": "missing _meta"}}));
                    continue;
                }
                let arguments = &params["arguments"];
                let millis = arguments["ms"].as_u64().unwrap_or(50);
                match params["name"].as_str().unwrap_or_default() {
                    "echo" => text(&id, arguments["text"].as_str().unwrap_or_default()),
                    "a.b/c" => text(&id, "reached a.b/c"),
                    "slow" => {
                        let token = params["_meta"]["progressToken"].clone();
                        std::thread::spawn(move || {
                            for step in 1..=4 {
                                std::thread::sleep(Duration::from_millis(millis));
                                send(json!({"jsonrpc": "2.0", "method": "notifications/progress",
                                    "params": {"progressToken": token, "progress": step, "total": 4}}));
                            }
                            text(&id, "slow done");
                        });
                    }
                    "hang" => {}
                    "crash" => {
                        eprintln!("fatal: the server blew up");
                        std::process::exit(2);
                    }
                    "garbage" => {
                        println!("!!! not json {{");
                        println!("{{\"jsonrpc\":\"2.0\",\"id\":99999,\"result\":{{}}}}");
                        println!("[1,2,3]");
                        text(&id, "after garbage");
                    }
                    "huge" => text(&id, format!("head{}tail", "x".repeat(300_000))),
                    "flood" => text(&id, "x".repeat(2_000_000)),
                    "env" => {
                        let mut keys: Vec<String> = std::env::vars()
                            .map(|(key, value)| format!("{key}={value}"))
                            .collect();
                        keys.sort();
                        text(&id, keys.join("\n"));
                    }
                    // Left running on purpose: the client has to kill it with the server.
                    #[allow(clippy::zombie_processes)]
                    "spawn" => {
                        let child = std::process::Command::new("sleep")
                            .arg("600")
                            .stdin(std::process::Stdio::null())
                            .stdout(std::process::Stdio::null())
                            .spawn()
                            .unwrap();
                        text(&id, child.id().to_string());
                    }
                    "cwd" => text(&id, std::process::id().to_string()),
                    "ask" => {
                        asked = Some(id);
                        send(json!({"jsonrpc": "2.0", "id": "srv-1",
                            "method": arguments["method"], "params": {}}));
                    }
                    "add_tool" => {
                        names.lock().unwrap().push("added".into());
                        let mut note = json!({"jsonrpc": "2.0",
                            "method": "notifications/tools/list_changed"});
                        if let Some(id) = &subscription {
                            note["params"] =
                                json!({"_meta": {"io.modelcontextprotocol/subscriptionId": id}});
                        }
                        if !modern || subscription.is_some() {
                            send(note);
                        }
                        text(&id, "added");
                    }
                    "mixed" => send(json!({"jsonrpc": "2.0", "id": id, "result": {"content": [
                        {"type": "image", "mimeType": "image/png", "data": "AAAA"}],
                        "structuredContent": {"k": "v"}}})),
                    "fail" => send(json!({"jsonrpc": "2.0", "id": id, "result":
                        {"content": [{"type": "text", "text": "it failed"}], "isError": true}})),
                    other => send(json!({"jsonrpc": "2.0", "id": id,
                        "error": {"code": -32602, "message": format!("Unknown tool: {other}")}})),
                }
            }
            _ if !id.is_null() => send(json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": -32601, "message": "Method not found"}})),
            _ => {}
        }
    }
    log("stdin closed");
}
