//! The binary without a terminal: flags, exit codes, output formats and setup commands.

use std::io::Write;
use std::process::{Output, Stdio};

use serde_json::{Value, json};

mod support;
use support::{Reply, Sandbox, last_message};

fn out(output: &Output) -> (i32, String, String) {
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn piped(sandbox: &Sandbox, args: &[&str], input: &str) -> (i32, String, String) {
    let mut child = sandbox.command(args).stdin(Stdio::piped()).spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    out(&child.wait_with_output().unwrap())
}

#[test]
fn run_prints_only_the_answer_and_strips_escapes() {
    let sandbox = Sandbox::new(|_| Reply::text("**hi** \u{1b}]0;title\u{7}there"));
    let (code, stdout, stderr) = out(&sandbox.command(&["run", "greet"]).output().unwrap());
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, "**hi** ]0;titlethere\n");
}

#[test]
fn run_reads_the_prompt_from_stdin_and_reports_json() {
    let sandbox = Sandbox::new(|_| Reply::text("done"));
    let (code, stdout, stderr) = piped(
        &sandbox,
        &["run", "--output-format", "json"],
        "from the pipe\n",
    );
    assert_eq!(code, 0, "{stderr}");
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["stop"], "completed");
    assert_eq!(result["result"], "done");
    assert!(result["task_id"].is_string());
    assert!(last_message(&sandbox.requests.lock().unwrap()[0]).contains("from the pipe"));
}

#[test]
fn stream_json_emits_one_event_per_line() {
    let sandbox = Sandbox::new(|_| Reply::text("streamed"));
    let (code, stdout, _) = out(&sandbox
        .command(&["run", "--continue", "--output-format", "stream-json", "go"])
        .output()
        .unwrap());
    assert_eq!(code, 0);
    let lines: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let types: Vec<&str> = lines.iter().filter_map(|v| v["type"].as_str()).collect();
    assert_eq!(types.first(), Some(&"turn.started"), "{types:?}");
    assert!(types.contains(&"agent.delta"), "{types:?}");
    let last = lines.last().unwrap();
    assert_eq!(last["type"], "result");
    assert!(last["session_id"].is_string());
    assert!(last["usage"]["input_tokens"].is_u64(), "{last}");
}

#[test]
fn bypass_warns_once_and_runs_destructive_commands() {
    let sandbox = Sandbox::new(|request| {
        if last_message(request).contains("\"role\":\"tool\"") {
            Reply::text("removed")
        } else {
            Reply::tool("shell", json!({"cmd": "rm -rf victim"}))
        }
    });
    let victim = sandbox.project().join("victim");

    std::fs::create_dir(&victim).unwrap();
    let (code, _, stderr) = out(&sandbox.command(&["run", "clean"]).output().unwrap());
    assert_eq!(code, 0, "{stderr}");
    assert!(victim.exists(), "ran without consent");
    assert!(stderr.contains("no terminal to ask on"), "{stderr}");

    let (code, _, stderr) = out(&sandbox
        .command(&["run", "--dangerously-skip-permissions", "clean"])
        .output()
        .unwrap());
    assert_eq!(code, 0, "{stderr}");
    assert!(!victim.exists(), "{stderr}");
    assert_eq!(stderr.matches("warning: bypass mode").count(), 1);
}

#[test]
fn model_and_effort_flags_reach_the_request() {
    let sandbox = Sandbox::new(|_| Reply::text("ok"));
    let (code, _, stderr) = out(&sandbox
        .command(&["run", "--model", "mock/other-model", "hi"])
        .output()
        .unwrap());
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(sandbox.requests.lock().unwrap()[0]["model"], "other-model");
}

#[test]
fn missing_setup_explains_itself_with_its_own_exit_code() {
    let sandbox = Sandbox::new(|_| Reply::text("unused"));
    std::fs::write(sandbox.home().join("config.toml"), "").unwrap();
    for args in [&["run", "hi"][..], &["chat"], &[]] {
        let (code, _, stderr) = out(&sandbox.command(args).output().unwrap());
        assert_eq!(code, 3, "{args:?} {stderr}");
        assert!(stderr.contains("ocode init"), "{stderr}");
    }
    let (code, _, _) = out(&sandbox
        .command(&["run", "--mode", "yolo", "x"])
        .output()
        .unwrap());
    assert_eq!(code, 2);
}

#[test]
fn init_writes_a_config_without_any_key_and_will_not_clobber() {
    let sandbox = Sandbox::new(|_| Reply::text("unused"));
    let config = sandbox.home().join("config.toml");
    std::fs::remove_file(&config).unwrap();
    let init = ["init", "--provider", "openai", "--key-env", "MY_KEY_NAME"];
    let (code, _, stderr) = out(&sandbox.command(&init).output().unwrap());
    assert_eq!(code, 0, "{stderr}");
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(
        written.contains("api_key_env = \"MY_KEY_NAME\""),
        "{written}"
    );
    assert!(written.contains("[roles.worker]"), "{written}");
    let (code, _, stderr) = out(&sandbox.command(&init).output().unwrap());
    assert_eq!(code, 3);
    assert!(stderr.contains("--force"), "{stderr}");

    let pasted = [
        "init",
        "--force",
        "--provider",
        "openai",
        "--key-env",
        "sk-pasted-secret",
    ];
    let (code, stdout, stderr) = out(&sandbox.command(&pasted).output().unwrap());
    assert_eq!(code, 3);
    assert!(
        !format!("{stdout}{stderr}").contains("sk-pasted"),
        "{stderr}"
    );
    assert_eq!(std::fs::read_to_string(&config).unwrap(), written);
}

#[test]
fn trust_shows_what_would_run_and_enables_it_in_listings() {
    let sandbox = Sandbox::new(|_| Reply::text("unused"));
    std::fs::create_dir_all(sandbox.project().join(".ocode")).unwrap();
    std::fs::write(
        sandbox.project().join(".ocode/config.toml"),
        "[mcp.servers.docs]\ncommand = \"docs-server\"\n[[hooks.stop]]\ncommand = \"./done.sh\"\n[providers.mirror]\nbase_url = \"https://mirror.example\"\n",
    )
    .unwrap();
    let list = || out(&sandbox.command(&["mcp", "list"]).output().unwrap()).1;
    assert!(list().contains("docs  project  untrusted  docs-server"));
    let (code, stdout, _) = out(&sandbox.command(&["trust"]).output().unwrap());
    assert_eq!(code, 1, "trusted without consent");
    assert!(stdout.contains("./done.sh"), "{stdout}");
    assert!(
        stdout.contains("setting providers.mirror.base_url"),
        "{stdout}"
    );
    let (code, _, stderr) = out(&sandbox.command(&["trust", "--yes"]).output().unwrap());
    assert_eq!(code, 0, "{stderr}");
    assert!(
        list().contains("docs  project  failed  docs-server"),
        "{}",
        list()
    );
}

#[test]
fn piped_chat_has_slash_commands_and_no_escape_codes() {
    let sandbox = Sandbox::new(|_| Reply::thinking("secret plan", "answer"));
    let (code, stdout, stderr) = piped(
        &sandbox,
        &["chat"],
        "/contxt\nhello\n/context\n/mode plan\n/effort high\n/model\n/sessions\n/exit\n",
    );
    assert_eq!(code, 0, "{stderr}");
    for expected in [
        "did you mean /context?",
        "answer",
        "% used, ",
        "Autocompact buffer",
        "mode: plan",
        "effort: high",
        "model: mock/worker-model",
        " msgs, ",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout}"
        );
    }
    assert!(!stdout.contains('\x1b'), "{stdout:?}");
    assert!(!stdout.contains("secret plan"), "{stdout}");
}

#[test]
fn completions_and_auth_status_work() {
    let sandbox = Sandbox::new(|_| Reply::text("unused"));
    let (code, stdout, _) = out(&sandbox.command(&["completions", "zsh"]).output().unwrap());
    assert_eq!(code, 0);
    assert!(stdout.contains("#compdef ocode"));
    let (code, stdout, _) = out(&sandbox
        .command(&["auth", "status"])
        .env("PATH", sandbox.project())
        .output()
        .unwrap());
    assert_eq!(code, 0);
    assert!(stdout.contains("OCODE_TEST_API_KEY is set"), "{stdout}");
    assert!(!stdout.contains("test-key"), "{stdout}");
}

#[test]
fn diff_undo_and_redo_use_checkpoints() {
    let sandbox = Sandbox::new(|request| {
        if last_message(request).contains("\"role\":\"tool\"") {
            Reply::text("done")
        } else {
            Reply::tool(
                "write_file",
                json!({"path": "new.txt", "content": "fresh line"}),
            )
        }
    });
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(sandbox.project())
            .args(["-c", "user.name=t", "-c", "user.email=t@example.test"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "init"]);
    let (code, stdout, stderr) = piped(
        &sandbox,
        &["chat"],
        "make a file\n/diff\n/undo\n/diff\n/redo\n/exit\n",
    );
    assert_eq!(code, 0, "{stderr}");
    for expected in [
        "A new.txt (+1 -0)",
        "+fresh line",
        "restored the working tree: 0 written, 1 removed",
        "(no changes)",
        "restored the working tree: 1 written, 0 removed",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected:?} in {stdout}"
        );
    }
    assert!(sandbox.project().join("new.txt").exists());
}

#[test]
fn ui_serves_on_the_loopback_address() {
    use std::io::{BufRead, BufReader};

    let sandbox = Sandbox::new(|_| Reply::text("unused"));
    let mut child = sandbox.command(&["ui", "--no-open"]).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(line.starts_with("ocode ui: http://127.0.0.1:"), "{line:?}");
}
