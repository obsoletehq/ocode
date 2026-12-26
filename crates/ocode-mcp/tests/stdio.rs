//! The manager against `examples/fake_mcp_server.rs`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ocode_config::McpServerConfig;
use ocode_core::OcodeError;
use ocode_mcp::{CallOptions, McpManager, McpOptions, McpState};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

fn fake_server() -> String {
    let test = std::env::current_exe().unwrap();
    let name = format!("fake_mcp_server{}", std::env::consts::EXE_SUFFIX);
    test.ancestors()
        .map(|dir| dir.join("examples").join(&name))
        .find(|path| path.is_file())
        .expect("cargo builds the example along with the tests")
        .to_string_lossy()
        .into_owned()
}

fn server(env: &[(&str, &str)]) -> McpServerConfig {
    McpServerConfig {
        command: Some(fake_server()),
        env: env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..McpServerConfig::default()
    }
}

fn options() -> McpOptions {
    McpOptions {
        connect_timeout: Duration::from_secs(10),
        probe_timeout: Duration::from_millis(300),
        call_timeout: Duration::from_secs(10),
        reconnect_backoff: Duration::from_millis(50),
        ..McpOptions::default()
    }
}

async fn connect_with(env: &[(&str, &str)], options: McpOptions) -> McpManager {
    let servers = BTreeMap::from([("fake".to_string(), server(env))]);
    McpManager::connect_with(&servers, options).await.unwrap()
}

async fn connect(env: &[(&str, &str)]) -> McpManager {
    connect_with(env, options()).await
}

async fn text(manager: &McpManager, tool: &str, args: Value) -> String {
    manager.call("fake", tool, args).await.unwrap().content
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(unix)]
fn alive(pid: &str) -> bool {
    // A zombie still answers `kill -0`, so ask ps for the state.
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let state = String::from_utf8_lossy(&output.stdout);
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

fn log_of(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[tokio::test]
async fn legacy_handshake_lists_all_pages_and_calls() {
    let manager = connect(&[]).await;
    let status = &manager.status()[0];
    assert_eq!(
        (status.state, status.tools, &status.error),
        (McpState::Connected, 15, &None)
    );
    assert_eq!(
        manager.instructions(),
        vec![("fake".into(), "use echo".into())]
    );
    assert_eq!(text(&manager, "echo", json!({"text": "hi"})).await, "hi");
    let tools = manager.tools();
    assert!(tools.iter().all(|tool| tool.description.len() < 2100));
    let odd = tools.iter().find(|tool| tool.name == "a.b/c").unwrap();
    let qualified = odd.qualified_name();
    assert!(qualified.starts_with("mcp__fake__a_b_c_"), "{qualified}");
    assert_eq!(
        text(&manager, &odd.name, Value::Null).await,
        "reached a.b/c"
    );
    manager.ping("fake").await.unwrap();
    manager.shutdown().await;
}

#[tokio::test]
async fn modern_servers_are_discovered_without_initialize() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let manager = connect(&[("FAKE_MODE", "modern"), ("FAKE_LOG", log.to_str().unwrap())]).await;
    assert_eq!(manager.instructions()[0].1, "modern instructions");
    assert_eq!(text(&manager, "echo", json!({"text": "hi"})).await, "hi");
    let seen = log_of(&log);
    assert!(!seen.contains("got initialize"), "{seen}");
    assert!(seen.contains("got subscriptions/listen"), "{seen}");

    text(&manager, "add_tool", json!({})).await;
    until("the new tool", || {
        manager.tools().iter().any(|tool| tool.name == "added")
    })
    .await;
}

#[tokio::test]
async fn a_server_that_ignores_or_dies_on_the_probe_still_connects() {
    for mode in ["silent", "die_on_probe"] {
        let manager = connect(&[("FAKE_MODE", mode)]).await;
        assert_eq!(manager.status()[0].state, McpState::Connected, "{mode}");
        assert_eq!(text(&manager, "echo", json!({"text": "ok"})).await, "ok");
    }
}

#[tokio::test]
async fn list_changed_refreshes_the_tools() {
    let manager = connect(&[]).await;
    let mut changes = manager.changes();
    changes.borrow_and_update();
    text(&manager, "add_tool", json!({})).await;
    tokio::time::timeout(Duration::from_secs(10), changes.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(manager.tools().iter().any(|tool| tool.name == "added"));
}

#[tokio::test]
async fn one_bad_server_does_not_block_or_fail_the_others() {
    let servers = BTreeMap::from([
        ("good".to_string(), server(&[])),
        ("hangs".to_string(), server(&[("FAKE_MODE", "hang")])),
        ("also_hangs".to_string(), server(&[("FAKE_MODE", "hang")])),
        (
            "crashes".to_string(),
            server(&[
                ("FAKE_MODE", "crash_start"),
                ("FAKE_SECRET", "hunter2hunter2"),
            ]),
        ),
        (
            "missing".to_string(),
            McpServerConfig {
                command: Some("/nonexistent/mcp".into()),
                ..McpServerConfig::default()
            },
        ),
        ("empty".to_string(), McpServerConfig::default()),
        (
            "off".to_string(),
            McpServerConfig {
                enabled: false,
                ..server(&[])
            },
        ),
    ]);
    let started = Instant::now();
    let manager = McpManager::connect_with(
        &servers,
        McpOptions {
            connect_timeout: Duration::from_secs(3),
            ..options()
        },
    )
    .await
    .unwrap();
    // Two hanging servers side by side cost one timeout, not two.
    assert!(
        started.elapsed() < Duration::from_millis(5500),
        "{:?}",
        started.elapsed()
    );
    let status: BTreeMap<_, _> = manager
        .status()
        .into_iter()
        .map(|status| (status.name.clone(), status))
        .collect();
    assert_eq!(status["good"].state, McpState::Connected);
    assert_eq!(status["off"].state, McpState::Disabled);
    let error = |name: &str| status[name].error.clone().unwrap();
    assert!(error("hangs").contains("did not connect within"));
    assert!(
        error("crashes").contains("boot failed: token=***"),
        "{}",
        error("crashes")
    );
    assert!(!format!("{manager:?}").contains("hunter2"));
    assert!(error("missing").contains("cannot start"));
    assert!(error("empty").contains("exactly one"));
    let failed = manager
        .call("crashes", "echo", json!({}))
        .await
        .unwrap_err();
    assert!(failed.to_string().contains("not connected"), "{failed}");
    assert!(matches!(
        manager.call("nobody", "echo", json!({})).await,
        Err(OcodeError::NotFound(_))
    ));
    assert!(matches!(
        manager.call("good", "nothing", json!({})).await,
        Err(OcodeError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_crash_is_reported_and_reconnected_once() {
    let manager = connect(&[]).await;
    let error = manager.call("fake", "crash", json!({})).await.unwrap_err();
    assert!(error.to_string().contains("the server blew up"), "{error}");
    assert_eq!(
        text(&manager, "echo", json!({"text": "back"})).await,
        "back"
    );
    assert_eq!(manager.status()[0].state, McpState::Connected);

    manager.call("fake", "crash", json!({})).await.unwrap_err();
    until("the failure", || {
        let status = &manager.status()[0];
        status.state == McpState::Failed
            && !status.error.as_deref().unwrap().contains("reconnecting")
    })
    .await;
    assert!(manager.tools().is_empty());
    manager.call("fake", "echo", json!({})).await.unwrap_err();
}

#[tokio::test]
async fn progress_keeps_a_slow_call_alive() {
    let manager = connect_with(
        &[],
        McpOptions {
            call_timeout: Duration::from_millis(600),
            ..options()
        },
    )
    .await;
    let (sender, mut updates) = tokio::sync::mpsc::unbounded_channel();
    let result = manager
        .call_with(
            "fake",
            "slow",
            json!({"ms": 250}),
            CallOptions {
                progress: Some(sender),
                ..CallOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(result.content, "slow done");
    let first = updates.recv().await.unwrap();
    assert_eq!((first.progress, first.total), (1.0, Some(4.0)));
}

#[tokio::test]
async fn timeouts_cancellation_and_dropping_all_tell_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let manager = connect(&[("FAKE_LOG", log.to_str().unwrap())]).await;
    let cancellations = || log_of(&log).matches("\ncancelled ").count();

    let timed_out = manager
        .call_with(
            "fake",
            "hang",
            json!({}),
            CallOptions {
                timeout: Some(Duration::from_millis(200)),
                ..CallOptions::default()
            },
        )
        .await;
    assert!(
        matches!(timed_out, Err(OcodeError::Timeout(200))),
        "{timed_out:?}"
    );
    until("the first cancellation", || cancellations() == 1).await;

    let cancel = CancellationToken::new();
    let token = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        token.cancel();
    });
    let cancelled = manager
        .call_with(
            "fake",
            "hang",
            json!({}),
            CallOptions {
                cancel: Some(cancel),
                ..CallOptions::default()
            },
        )
        .await;
    assert!(matches!(cancelled, Err(OcodeError::Cancelled)));
    until("the second cancellation", || cancellations() == 2).await;

    let dropped = tokio::time::timeout(
        Duration::from_millis(200),
        manager.call("fake", "hang", json!({})),
    )
    .await;
    assert!(dropped.is_err());
    until("the third cancellation", || cancellations() == 3).await;

    assert_eq!(text(&manager, "echo", json!({"text": "on"})).await, "on");
}

#[tokio::test]
async fn garbage_is_skipped_and_huge_output_is_bounded() {
    let manager = connect_with(
        &[],
        McpOptions {
            max_message_bytes: 1_000_000,
            max_output_bytes: 1000,
            ..options()
        },
    )
    .await;
    assert_eq!(text(&manager, "garbage", json!({})).await, "after garbage");
    let huge = text(&manager, "huge", json!({})).await;
    assert!(huge.starts_with("head") && huge.ends_with("tail"));
    assert!(huge.len() < 1100, "{}", huge.len());
    let error = manager.call("fake", "flood", json!({})).await.unwrap_err();
    assert!(error.to_string().contains("larger than"), "{error}");
    assert_eq!(text(&manager, "echo", json!({"text": "on"})).await, "on");
}

#[tokio::test]
async fn content_kinds_and_tool_errors() {
    let manager = connect(&[]).await;
    assert_eq!(
        text(&manager, "mixed", json!({})).await,
        "[image: image/png, 3 bytes]\n{\"k\":\"v\"}"
    );
    let failed = manager.call("fake", "fail", json!({})).await.unwrap();
    assert!(failed.is_error);
    assert!(manager.call("fake", "echo", json!(1)).await.is_err());
}

#[tokio::test]
async fn server_requests_are_refused_instead_of_left_hanging() {
    let manager = connect(&[]).await;
    for method in ["sampling/createMessage", "elicitation/create", "roots/list"] {
        let answer = text(&manager, "ask", json!({"method": method})).await;
        assert!(answer.contains("-32601"), "{method}: {answer}");
    }
    let pong = text(&manager, "ask", json!({"method": "ping"})).await;
    assert!(pong.contains("\"result\":{}"), "{pong}");
}

#[tokio::test]
async fn the_child_sees_only_a_minimal_environment() {
    // Cargo sets this for test binaries; it stands for any variable of the parent.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let manager = connect(&[("CONFIGURED", "yes"), ("COPIED", "${CARGO_PKG_NAME}")]).await;
    let env = text(&manager, "env", json!({})).await;
    assert!(env.contains("CONFIGURED=yes"));
    assert!(env.contains("COPIED=ocode-mcp"));
    assert!(env.contains("PATH="));
    assert!(!env.contains("CARGO_"), "{env}");
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_and_drop_leave_no_processes() {
    for drop_only in [false, true] {
        let manager = connect(&[]).await;
        let server_pid = text(&manager, "cwd", json!({})).await;
        let grandchild = text(&manager, "spawn", json!({})).await;
        assert!(alive(&server_pid) && alive(&grandchild));
        if drop_only {
            drop(manager);
        } else {
            manager.shutdown().await;
            assert!(!alive(&server_pid));
            assert_eq!(manager.status()[0].state, McpState::Disabled);
        }
        until("the processes to exit", || {
            !alive(&server_pid) && !alive(&grandchild)
        })
        .await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_crashed_server_takes_its_children_with_it() {
    let manager = connect(&[]).await;
    let grandchild = text(&manager, "spawn", json!({})).await;
    manager.call("fake", "crash", json!({})).await.unwrap_err();
    until("the grandchild to exit", || !alive(&grandchild)).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_server_that_never_connects_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("log");
    let manager = connect_with(
        &[("FAKE_MODE", "hang"), ("FAKE_LOG", log.to_str().unwrap())],
        McpOptions {
            connect_timeout: Duration::from_millis(1500),
            ..options()
        },
    )
    .await;
    assert_eq!(manager.status()[0].state, McpState::Failed);
    let pid = log_of(&log)
        .strip_prefix("start ")
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .to_string();
    until("the hung server to die", || !alive(&pid)).await;
}
