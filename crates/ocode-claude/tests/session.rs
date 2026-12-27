//! `ClaudeSession` and `ClaudeCli` against a scripted stand-in for the `claude` binary.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocode_claude::{
    ClaudeApprovalRequest, ClaudeApprovals, ClaudeCli, ClaudeEvent, ClaudeSession,
    ClaudeSessionOptions, ClaudeTurn,
};
use ocode_core::{
    AgentStop, ApprovalDecision, CompactionTrigger, Effort, OcodeError, PolicyMode, Result, Usage,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn new(scenario: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        // A link, so no test executes a file it has just written.
        std::os::unix::fs::symlink(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-claude.sh"),
            dir.path().join("claude"),
        )
        .unwrap();
        std::fs::write(dir.path().join("scenario"), scenario).unwrap();
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn cli(&self) -> ClaudeCli {
        ClaudeCli::new(self.path("claude").to_str().unwrap())
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    fn options(&self, mode: PolicyMode) -> ClaudeSessionOptions {
        ClaudeSessionOptions {
            cwd: self.dir.path().to_path_buf(),
            model: Some("haiku".into()),
            effort: Some(Effort::Low),
            mode,
            resume: None,
            append_system_prompt: None,
            disable_tools: false,
            trust_project_settings: false,
        }
    }

    async fn session(&self, mode: PolicyMode) -> ClaudeSession {
        ClaudeSession::start(&self.cli(), self.options(mode))
            .await
            .unwrap()
    }

    fn answer(&self) -> Value {
        let line: Value = serde_json::from_str(self.read("answers").trim()).unwrap();
        line["response"]["response"].clone()
    }
}

/// Answers every prompt the same way; `None` never answers.
struct Answers {
    decision: Option<ApprovalDecision>,
    asked: Mutex<Vec<ClaudeApprovalRequest>>,
}

impl Answers {
    fn new(decision: Option<ApprovalDecision>) -> Self {
        Self {
            decision,
            asked: Mutex::default(),
        }
    }

    fn count(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

#[async_trait]
impl ClaudeApprovals for Answers {
    async fn approve(&self, request: ClaudeApprovalRequest) -> ApprovalDecision {
        self.asked.lock().unwrap().push(request);
        match self.decision {
            Some(decision) => decision,
            None => std::future::pending().await,
        }
    }
}

async fn run(
    session: &mut ClaudeSession,
    approvals: &Answers,
) -> (Result<ClaudeTurn>, Vec<ClaudeEvent>) {
    let mut events = Vec::new();
    let cancel = CancellationToken::new();
    let turn = tokio::time::timeout(
        Duration::from_secs(20),
        session.run_turn("hi", &mut |event| events.push(event), approvals, &cancel),
    )
    .await
    .expect("turn hung");
    (turn, events)
}

async fn failure(scenario: &str) -> String {
    let fake = Fake::new(scenario);
    let mut session = fake.session(PolicyMode::Safe).await;
    let (turn, _) = run(&mut session, &Answers::new(None)).await;
    turn.unwrap_err().to_string()
}

#[tokio::test]
async fn stream_becomes_events_and_the_session_is_reused() {
    let fake = Fake::new("text");
    let mut session = fake.session(PolicyMode::Safe).await;
    let approvals = Answers::new(None);
    let (turn, events) = run(&mut session, &approvals).await;
    let turn = turn.unwrap();

    let thinking = events.iter().find_map(|event| match event {
        ClaudeEvent::ThinkingDone { duration_ms } => Some(*duration_ms),
        _ => None,
    });
    assert!(thinking.unwrap() >= 40, "{events:?}");
    let others: Vec<_> = events
        .into_iter()
        .filter(|event| !matches!(event, ClaudeEvent::ThinkingDone { .. }))
        .collect();
    let call = Usage {
        input_tokens: 2,
        output_tokens: 7,
        cache_read_tokens: 100,
        cache_creation_tokens: 50,
    };
    assert_eq!(
        others,
        [
            ClaudeEvent::SessionId("session-1".into()),
            ClaudeEvent::ThinkingDelta("hmm".into()),
            ClaudeEvent::TextDelta("turn 1".into()),
            ClaudeEvent::ToolCall {
                id: "toolu_1".into(),
                name: "Bash".into(),
                input: json!({"command": "ls"}),
            },
            ClaudeEvent::ToolResult {
                id: "toolu_1".into(),
                content: "a.txt".into(),
                is_error: false,
            },
            ClaudeEvent::Compaction {
                trigger: CompactionTrigger::Auto,
                tokens_before: Some(9000),
                tokens_after: Some(1200),
            },
            ClaudeEvent::Usage(call),
        ]
    );
    assert_eq!(turn.text, "turn 1");
    assert_eq!(turn.stop, AgentStop::Completed);
    assert_eq!(turn.session_id.as_deref(), Some("session-1"));
    // The turn total is the CLI's own, not added on top of the per-request events.
    assert_eq!(
        turn.usage,
        Usage {
            input_tokens: 4,
            output_tokens: 20,
            cache_read_tokens: 200,
            cache_creation_tokens: 60,
        }
    );

    let (second, _) = run(&mut session, &approvals).await;
    assert_eq!(second.unwrap().text, "turn 2");
    let args = fake.read("args");
    assert_eq!(args.lines().count(), 1, "one process for both turns");
    for flag in [
        "--output-format stream-json",
        "--include-partial-messages",
        "--model haiku",
        "--effort low",
        "--permission-mode acceptEdits",
        "--setting-sources user",
    ] {
        assert!(args.contains(flag), "{flag} missing in {args}");
    }
    assert!(!fake.read("env").contains("ANTHROPIC_API_KEY="));
}

#[tokio::test]
async fn approvals_answer_the_cli() {
    for (decision, behavior) in [
        (ApprovalDecision::Approve, "allow"),
        (ApprovalDecision::ApproveAlways, "allow"),
        (ApprovalDecision::Deny, "deny"),
        (ApprovalDecision::Timeout, "deny"),
    ] {
        let fake = Fake::new("approval");
        let mut session = fake.session(PolicyMode::Ask).await;
        let approvals = Answers::new(Some(decision));
        run(&mut session, &approvals).await.0.unwrap();
        assert_eq!(
            *approvals.asked.lock().unwrap(),
            [ClaudeApprovalRequest {
                tool: "Bash".into(),
                input: json!({"command": "touch a"}),
                description: Some("Create a".into()),
            }]
        );
        let answer = fake.answer();
        assert_eq!(answer["behavior"], behavior, "{decision:?}");
        assert_eq!(answer["toolUseID"], "toolu_1");
        match decision {
            ApprovalDecision::ApproveAlways => {
                let rules = answer["updatedPermissions"].as_array().unwrap();
                assert_eq!(rules.len(), 1, "a mode change is not a rule");
                assert_eq!(rules[0]["type"], "addRules");
                assert_eq!(rules[0]["destination"], "session", "no settings file");
            }
            _ => assert!(answer.get("updatedPermissions").is_none()),
        }
        if behavior == "allow" {
            assert_eq!(answer["updatedInput"], json!({"command": "touch a"}));
        }
    }
}

#[tokio::test]
async fn bypass_never_asks_and_plan_refuses_changes() {
    for (mode, behavior) in [(PolicyMode::Bypass, "allow"), (PolicyMode::Plan, "deny")] {
        let fake = Fake::new("approval");
        let mut session = fake.session(mode).await;
        let approvals = Answers::new(None);
        run(&mut session, &approvals).await.0.unwrap();
        assert_eq!(approvals.count(), 0, "{mode}");
        assert_eq!(fake.answer()["behavior"], behavior, "{mode}");
    }
}

#[tokio::test]
async fn switching_to_bypass_releases_a_waiting_prompt() {
    let fake = Fake::new("pending_approval");
    let mut session = fake.session(PolicyMode::Ask).await;
    let control = session.control();
    let approvals = Answers::new(None);
    let switch = async {
        while approvals.count() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        control.set_mode(PolicyMode::Bypass).unwrap();
    };
    let ((turn, _), ()) = tokio::join!(run(&mut session, &approvals), switch);
    turn.unwrap();
    assert_eq!(fake.answer()["behavior"], "allow");
    assert_eq!(session.options().mode, PolicyMode::Bypass);
    assert!(fake.read("input").contains("bypassPermissions"));
}

#[tokio::test]
async fn cancelling_interrupts_and_keeps_the_session() {
    let fake = Fake::new("interrupt");
    let mut session = fake.session(PolicyMode::Safe).await;
    let approvals = Answers::new(None);
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    let turn = tokio::time::timeout(
        Duration::from_secs(5),
        session.run_turn(
            "hi",
            &mut |event| {
                if matches!(event, ClaudeEvent::TextDelta(_)) {
                    trigger.cancel();
                }
            },
            &approvals,
            &cancel,
        ),
    )
    .await
    .expect("interrupt hung")
    .unwrap();
    assert_eq!(turn.stop, AgentStop::Cancelled);
    assert_eq!(turn.text, "working");

    let (next, _) = run(&mut session, &approvals).await;
    assert_eq!(next.unwrap().text, "again");
    assert_eq!(fake.read("args").lines().count(), 1);
}

#[tokio::test]
async fn a_steer_the_first_answer_missed_is_part_of_the_turn() {
    let fake = Fake::new("steer");
    let mut session = fake.session(PolicyMode::Safe).await;
    let control = session.control();
    let approvals = Answers::new(None);
    let cancel = CancellationToken::new();
    let turn = tokio::time::timeout(
        Duration::from_secs(10),
        session.run_turn(
            "hi",
            &mut |event| {
                if event == ClaudeEvent::TextDelta("first".into()) {
                    control.steer("and bananas").unwrap();
                }
            },
            &approvals,
            &cancel,
        ),
    )
    .await
    .expect("steer hung")
    .unwrap();
    assert_eq!(turn.text, "first\n\nsecond");
    assert_eq!(turn.usage.output_tokens, 40);
    assert!(fake.read("input").contains("and bananas"));
}

#[tokio::test]
async fn a_crash_reports_stderr_and_the_next_turn_resumes() {
    let fake = Fake::new("crash");
    let mut session = fake.session(PolicyMode::Safe).await;
    let approvals = Answers::new(None);
    let error = run(&mut session, &approvals)
        .await
        .0
        .unwrap_err()
        .to_string();
    assert!(error.contains("something broke"), "{error}");
    assert!(error.contains("exit status: 3"), "{error}");
    assert!(!error.contains("user@example.test"), "{error}");

    let (next, _) = run(&mut session, &approvals).await;
    assert_eq!(next.unwrap().text, "recovered");
    assert_eq!(fake.read("args").lines().count(), 2);
}

#[tokio::test]
async fn sign_in_and_plan_errors_say_what_to_do() {
    let logged_out = failure("logged_out").await;
    assert!(logged_out.contains("not logged in"), "{logged_out}");
    assert!(logged_out.contains("claude auth login"), "{logged_out}");

    let expired = failure("expired").await;
    assert!(expired.contains("expired"), "{expired}");
    assert!(expired.contains("claude auth login"), "{expired}");

    let limit = failure("limit").await;
    assert!(limit.contains("plan limit reached"), "{limit}");
    assert!(limit.contains("resets in 2h"), "{limit}");
}

#[tokio::test]
async fn missing_binary_and_unknown_session_fail_at_start() {
    let fake = Fake::new("unknown_session");
    let error = ClaudeSession::start(&fake.cli(), fake.options(PolicyMode::Safe))
        .await
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("No conversation found"),
        "{error}"
    );

    let missing = ClaudeCli::new(fake.path("absent").to_str().unwrap());
    let error = ClaudeSession::start(&missing, fake.options(PolicyMode::Safe))
        .await
        .err()
        .unwrap();
    assert!(matches!(error, OcodeError::NotFound(_)), "{error}");
    assert!(!missing.auth_status().await.unwrap().installed);
    assert!(missing.spawn_login().is_err());
}

#[tokio::test]
async fn auth_status_reads_the_cli_json() {
    let status = Fake::new("text").cli().auth_status().await.unwrap();
    assert!(status.installed && status.logged_in);
    assert_eq!(status.version.as_deref(), Some("2.1.355"));
    assert_eq!(status.plan.as_deref(), Some("pro"));
    assert_eq!(status.email.as_deref(), Some("user@example.test"));

    let status = Fake::new("logged_out").cli().auth_status().await.unwrap();
    assert!(status.installed && !status.logged_in);
    assert_eq!(status.plan, None);
}

#[tokio::test]
async fn login_runs_the_cli_login() {
    let fake = Fake::new("text");
    let status = fake.cli().spawn_login().unwrap().wait().await.unwrap();
    assert!(status.success());
    assert_eq!(fake.read("args").trim(), "auth login");
}

#[tokio::test]
async fn completion_runs_without_tools_or_saved_session() {
    let fake = Fake::new("text");
    let turn = fake
        .cli()
        .complete("hi", Some("be brief"), Some("haiku"))
        .await
        .unwrap();
    assert_eq!(turn.text, "turn 1");
    let args = fake.read("args");
    for flag in [
        "--tools ",
        "--strict-mcp-config",
        "--safe-mode",
        "--no-session-persistence",
        "--append-system-prompt be brief",
    ] {
        assert!(args.contains(flag), "{flag} missing in {args}");
    }
    assert!(!args.contains("skip-permissions"), "{args}");
}

#[tokio::test]
async fn dropping_the_session_leaves_no_process_behind() {
    let fake = Fake::new("hang");
    let mut session = fake.session(PolicyMode::Safe).await;
    let approvals = Answers::new(None);
    let cancel = CancellationToken::new();
    let mut ignore = |_| {};
    let turn = session.run_turn("hi", &mut ignore, &approvals, &cancel);
    let written = async {
        while fake.read("child").is_empty() || fake.read("grandchild").is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        _ = turn => panic!("the fake never ends the turn"),
        _ = written => {}
    }
    drop(session);

    for name in ["child", "grandchild"] {
        let pid = fake.read(name).trim().to_string();
        let gone = Instant::now() + Duration::from_secs(5);
        // A zombie still answers `kill -0`, so ask for the state.
        loop {
            let state = std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&state.stdout).trim().to_string();
            if state.is_empty() || state.starts_with('Z') {
                break;
            }
            assert!(Instant::now() < gone, "{name} {pid} survived");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
