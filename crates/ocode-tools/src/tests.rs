use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ocode_config::Config;
use ocode_core::{ApprovalCategory, ApprovalDecision, EdgeRelation, NodeType, Result, ToolCall};
use ocode_exec::Executor;
use ocode_policy::PolicyEngine;

use crate::{ApprovalBroker, ApprovalRequest, TasteBridge, TodoStore, ToolContext, ToolRegistry};

struct FakeApproval {
    decision: ApprovalDecision,
    requests: Mutex<Vec<ApprovalRequest>>,
}

impl FakeApproval {
    fn new(decision: ApprovalDecision) -> Self {
        Self {
            decision,
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<ApprovalRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ApprovalBroker for FakeApproval {
    async fn request(&self, request: ApprovalRequest) -> ApprovalDecision {
        self.requests.lock().unwrap().push(request);
        self.decision
    }
}

type QueryRecord = (String, Option<String>, u32);
type RecordRecord = (
    NodeType,
    String,
    String,
    Option<EdgeRelation>,
    Option<String>,
);

struct FakeTaste {
    queries: Mutex<Vec<QueryRecord>>,
    records: Mutex<Vec<RecordRecord>>,
}

impl FakeTaste {
    fn new() -> Self {
        Self {
            queries: Mutex::new(Vec::new()),
            records: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl TasteBridge for FakeTaste {
    async fn query(
        &self,
        query: &str,
        path_scope: Option<&str>,
        max_tokens: u32,
    ) -> Result<String> {
        self.queries.lock().unwrap().push((
            query.to_owned(),
            path_scope.map(str::to_owned),
            max_tokens,
        ));
        Ok(format!("taste:{query}"))
    }

    async fn record(
        &self,
        node_type: NodeType,
        label: &str,
        payload: &str,
        relation: Option<EdgeRelation>,
        target_id: Option<&str>,
    ) -> Result<String> {
        self.records.lock().unwrap().push((
            node_type,
            label.to_owned(),
            payload.to_owned(),
            relation,
            target_id.map(str::to_owned),
        ));
        Ok("node-1".into())
    }
}

fn test_config() -> Config {
    let mut config = Config::default();
    config.optimization.rtk_enabled = false;
    config
}

fn context(
    workspace: &Path,
    config: Config,
    approval: Arc<dyn ApprovalBroker>,
    taste: Option<Arc<dyn TasteBridge>>,
) -> ToolContext {
    let policy = Arc::new(PolicyEngine::new(
        config.policy.clone(),
        workspace.to_path_buf(),
        config.secret_env_keys(),
    ));
    let executor = Arc::new(Executor::new(
        config.optimization.rtk_enabled,
        config.optimization.rtk_bin.clone(),
        config.optimization.rtk_skip_cmds.clone(),
        config.secret_env_keys(),
    ));
    ToolContext {
        workspace_root: workspace.to_path_buf(),
        project_root: workspace.to_path_buf(),
        config: Arc::new(config),
        policy,
        executor,
        approval,
        taste,
        todos: Arc::new(TodoStore::new()),
    }
}

fn default_context(workspace: &Path) -> ToolContext {
    context(
        workspace,
        test_config(),
        Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        None,
    )
}

fn registry() -> ToolRegistry {
    ToolRegistry::with_builtins()
}

fn call(name: &str, input: serde_json::Value) -> ToolCall {
    ToolCall {
        id: "call-1".into(),
        name: name.into(),
        input,
    }
}

#[test]
fn registry_exposes_all_builtin_specs() {
    let names: Vec<String> = registry()
        .specs()
        .into_iter()
        .map(|spec| spec.name)
        .collect();
    for expected in [
        "read_file",
        "write_file",
        "apply_patch",
        "search_text",
        "find_files",
        "search_ast",
        "exec_cmd",
        "config_get",
        "config_set",
        "doctor",
        "taste_query",
        "taste_record",
        "todo_read",
        "todo_write",
        "todo_update",
    ] {
        assert!(names.contains(&expected.to_string()), "missing {expected}");
    }
}

#[tokio::test]
async fn unknown_tool_returns_error_result() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(&call("nope", serde_json::json!({})), &ctx)
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(result.content.contains("unknown tool"));
}

#[tokio::test]
async fn read_file_returns_requested_line_range() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(
            &call(
                "read_file",
                serde_json::json!({"path": "file.txt", "start_line": 2, "end_line": 4}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("2: two"));
    assert!(result.content.contains("3: three"));
    assert!(result.content.contains("4: four"));
    assert!(!result.content.contains("1: one"));
    assert!(!result.content.contains("5: five"));

    let result = registry()
        .execute(
            &call("read_file", serde_json::json!({"path": "file.txt"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("1: one"));
    assert!(result.content.contains("5: five"));
}

#[tokio::test]
async fn read_file_rejects_missing_files_and_bad_ranges() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("file.txt"), "one\ntwo\n").unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(
            &call("read_file", serde_json::json!({"path": "missing.txt"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    let result = registry()
        .execute(
            &call(
                "read_file",
                serde_json::json!({"path": "file.txt", "start_line": 5}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    let result = registry()
        .execute(
            &call(
                "read_file",
                serde_json::json!({"path": "file.txt", "start_line": 2, "end_line": 1}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
}

#[tokio::test]
async fn read_file_outside_workspace_requires_approval() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("data.txt");
    std::fs::write(&target, "topsecretvalue").unwrap();
    let deny = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
    let ctx = context(workspace.path(), test_config(), deny.clone(), None);
    let result = registry()
        .execute(
            &call(
                "read_file",
                serde_json::json!({"path": target.display().to_string()}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(!result.content.contains("topsecretvalue"));
    let requests = deny.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].category, ApprovalCategory::OutsideWorktree);

    let approve = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
    let ctx = context(workspace.path(), test_config(), approve, None);
    let result = registry()
        .execute(
            &call(
                "read_file",
                serde_json::json!({"path": target.display().to_string()}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("topsecretvalue"));
}

#[tokio::test]
async fn write_file_creates_parent_dirs_and_overwrites_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(
            &call(
                "write_file",
                serde_json::json!({"path": "nested/dir/file.txt", "content": "hello"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    let target = dir.path().join("nested/dir/file.txt");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello");
    let result = registry()
        .execute(
            &call(
                "write_file",
                serde_json::json!({"path": "nested/dir/file.txt", "content": "bye"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "bye");
    let entries: Vec<String> = std::fs::read_dir(dir.path().join("nested/dir"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["file.txt".to_string()]);
}

#[tokio::test]
async fn write_file_outside_workspace_requires_approval() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("file.txt");
    let deny = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
    let ctx = context(workspace.path(), test_config(), deny.clone(), None);
    let result = registry()
        .execute(
            &call(
                "write_file",
                serde_json::json!({"path": target.display().to_string(), "content": "x"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(!target.exists());
    let requests = deny.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].category, ApprovalCategory::WriteOutside);

    let approve = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
    let ctx = context(workspace.path(), test_config(), approve, None);
    let result = registry()
        .execute(
            &call(
                "write_file",
                serde_json::json!({"path": target.display().to_string(), "content": "x"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "x");
}

#[tokio::test]
async fn apply_patch_applies_diff_and_reports_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt");
    std::fs::write(&path, "a\nb\nc\n").unwrap();
    let ctx = default_context(dir.path());
    let diff = "--- a/file.txt\n+++ b/file.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";
    let result = registry()
        .execute(
            &call(
                "apply_patch",
                serde_json::json!({"path": "file.txt", "unified_diff": diff}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nB\nc\n");

    let bad = "--- a/file.txt\n+++ b/file.txt\n@@ -1,3 +1,3 @@\n a\n-x\n+X\n c\n";
    let result = registry()
        .execute(
            &call(
                "apply_patch",
                serde_json::json!({"path": "file.txt", "unified_diff": bad}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(result.content.contains("mismatch"), "{}", result.content);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\nB\nc\n");
}

#[tokio::test]
async fn search_text_and_find_files_work_on_temp_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("a.txt"), "hello world\nsecond line\n").unwrap();
    std::fs::write(dir.path().join("b.rs"), "fn main() { hello(); }\n").unwrap();
    std::fs::write(dir.path().join("sub/c.txt"), "nothing here\n").unwrap();
    let mut config = test_config();
    config.tools.search_text = Vec::new();
    let ctx = context(
        dir.path(),
        config,
        Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        None,
    );

    let result = registry()
        .execute(
            &call("search_text", serde_json::json!({"pattern": "hello"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("a.txt:1:hello world"));
    assert!(result.content.contains("b.rs:1:fn main() { hello(); }"));
    assert!(!result.content.contains("c.txt"));

    let result = registry()
        .execute(
            &call(
                "search_text",
                serde_json::json!({"pattern": "hello", "glob": "*.rs"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("b.rs"), "{}", result.content);
    assert!(!result.content.contains("a.txt"), "{}", result.content);

    let result = registry()
        .execute(
            &call("search_text", serde_json::json!({"pattern": "(unclosed"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);

    let result = registry()
        .execute(
            &call("find_files", serde_json::json!({"pattern": "*.txt"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("a.txt"));
    assert!(result.content.contains("sub/c.txt"));
    assert!(!result.content.contains("b.rs"));

    let result = registry()
        .execute(&call("find_files", serde_json::json!({})), &ctx)
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("a.txt"));
    assert!(result.content.contains("b.rs"));
    assert!(result.content.contains("sub/c.txt"));

    let result = registry()
        .execute(
            &call("find_files", serde_json::json!({"pattern": "b."})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.content.contains("b.rs"));
    assert!(!result.content.contains("a.txt"));
}

#[cfg(unix)]
#[tokio::test]
async fn search_text_uses_configured_cli_when_present() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-search");
    std::fs::write(&script, "#!/bin/sh\necho \"fake:$*\"\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut config = test_config();
    config.tools.search_text = vec![script.display().to_string()];
    let ctx = context(
        dir.path(),
        config,
        Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        None,
    );
    let result = registry()
        .execute(
            &call("search_text", serde_json::json!({"pattern": "needle"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.starts_with("fake:"), "{}", result.content);
    assert!(result.content.contains("needle"));
}

#[cfg(unix)]
#[tokio::test]
async fn search_ast_runs_configured_binary_and_errors_when_missing() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-sg");
    std::fs::write(&script, "#!/bin/sh\necho \"sg:$*\"\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut config = test_config();
    config.tools.ast_search = vec![script.display().to_string()];
    let ctx = context(
        dir.path(),
        config,
        Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        None,
    );
    let result = registry()
        .execute(
            &call(
                "search_ast",
                serde_json::json!({"pattern": "fn $A", "lang": "rust"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(
        result.content.contains("sg:--pattern fn $A --lang rust"),
        "{}",
        result.content
    );

    let mut config = test_config();
    config.tools.ast_search = Vec::new();
    let ctx = context(
        dir.path(),
        config,
        Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        None,
    );
    let result = registry()
        .execute(
            &call(
                "search_ast",
                serde_json::json!({"pattern": "fn $A", "lang": "rust"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(
        result.content.contains("not installed"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn exec_cmd_denied_command_does_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker");
    let mut config = test_config();
    config.policy.deny_commands.push("touch marker".into());
    let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
    let ctx = context(dir.path(), config, approval.clone(), None);
    let result = registry()
        .execute(
            &call("exec_cmd", serde_json::json!({"cmd": "touch marker"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(
        result.content.contains("policy denied"),
        "{}",
        result.content
    );
    assert!(!marker.exists());
    assert!(approval.requests().is_empty());
}

#[tokio::test]
async fn exec_cmd_outside_cwd_asks_approval() {
    let workspace = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let marker = outside.path().join("marker");
    let deny = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
    let ctx = context(workspace.path(), test_config(), deny.clone(), None);
    let input = serde_json::json!({
        "cmd": "touch marker",
        "cwd": outside.path().display().to_string()
    });
    let result = registry()
        .execute(&call("exec_cmd", input.clone()), &ctx)
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(
        result.content.contains("approval denied"),
        "{}",
        result.content
    );
    assert!(!marker.exists());
    let requests = deny.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].category, ApprovalCategory::OutsideWorktree);
    assert!(requests[0].command.is_none());

    let approve = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
    let ctx = context(workspace.path(), test_config(), approve.clone(), None);
    let result = registry()
        .execute(&call("exec_cmd", input), &ctx)
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(marker.exists());
    assert_eq!(approve.requests().len(), 1);
}

#[tokio::test]
async fn exec_cmd_risky_command_asks_approval_with_command() {
    let dir = tempfile::tempdir().unwrap();
    let deny = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
    let ctx = context(dir.path(), test_config(), deny.clone(), None);
    let result = registry()
        .execute(
            &call(
                "exec_cmd",
                serde_json::json!({"cmd": "git push origin main"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(
        result.content.contains("approval denied"),
        "{}",
        result.content
    );
    let requests = deny.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].category, ApprovalCategory::GitPush);
    assert_eq!(requests[0].command.as_deref(), Some("git push origin main"));
}

#[tokio::test]
async fn approval_timeout_returns_error_without_running() {
    let dir = tempfile::tempdir().unwrap();
    let timeout = Arc::new(FakeApproval::new(ApprovalDecision::Timeout));
    let ctx = context(dir.path(), test_config(), timeout, None);
    let result = registry()
        .execute(
            &call(
                "exec_cmd",
                serde_json::json!({"cmd": "git push origin main"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(
        result.content.contains("approval timed out"),
        "{}",
        result.content
    );
}

#[tokio::test]
async fn exec_cmd_runs_command_and_reports_output() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(
            &call("exec_cmd", serde_json::json!({"cmd": "echo hello"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("exit_code: 0"));
    assert!(result.content.contains("hello"));
}

#[tokio::test]
async fn config_set_and_get_round_trip_in_project_scope() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(
            &call(
                "config_set",
                serde_json::json!({
                    "key": "runtime.max_steps_per_task",
                    "value": 7,
                    "scope": "project"
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    let layer = std::fs::read_to_string(dir.path().join(".ocode/config.toml")).unwrap();
    assert!(layer.contains("max_steps_per_task = 7"), "{layer}");

    let result = registry()
        .execute(
            &call(
                "config_get",
                serde_json::json!({"key": "runtime.max_steps_per_task", "scope": "project"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content.trim(), "7");

    let result = registry()
        .execute(
            &call(
                "config_get",
                serde_json::json!({"key": "runtime.max_steps_per_task"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content.trim(), "40");

    let result = registry()
        .execute(
            &call(
                "config_get",
                serde_json::json!({"key": "runtime.missing", "scope": "project"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);

    let result = registry()
        .execute(
            &call(
                "config_set",
                serde_json::json!({
                    "key": "workflow.default_mode",
                    "value": "pr",
                    "scope": "project"
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    let result = registry()
        .execute(
            &call(
                "config_get",
                serde_json::json!({"key": "workflow.default_mode", "scope": "project"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(result.content.trim(), "\"pr\"");

    let result = registry()
        .execute(
            &call(
                "config_set",
                serde_json::json!({
                    "key": "optimization.rtk_skip_cmds",
                    "value": ["git diff", "difft"],
                    "scope": "project"
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    let result = registry()
        .execute(
            &call(
                "config_get",
                serde_json::json!({"key": "optimization.rtk_skip_cmds", "scope": "project"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.content.contains("git diff"), "{}", result.content);

    let result = registry()
        .execute(&call("config_get", serde_json::json!({})), &ctx)
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("\"runtime\""));

    let result = registry()
        .execute(
            &call("config_get", serde_json::json!({"scope": "project"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("max_steps_per_task"));
}

#[tokio::test]
async fn config_set_rejects_secret_keys_and_bad_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(
            &call(
                "config_set",
                serde_json::json!({
                    "key": "providers.main.api_key",
                    "value": "sk-live",
                    "scope": "project"
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(!dir.path().join(".ocode/config.toml").exists());

    let result = registry()
        .execute(
            &call(
                "config_set",
                serde_json::json!({
                    "key": "runtime.max_steps_per_task",
                    "value": 7,
                    "scope": "workspace"
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(result.content.contains("unknown config scope"));

    let result = registry()
        .execute(
            &call(
                "config_set",
                serde_json::json!({
                    "key": "runtime.max_steps_per_task",
                    "value": null,
                    "scope": "project"
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
    assert!(result.content.contains("null"), "{}", result.content);
}

#[tokio::test]
async fn doctor_tool_returns_rendered_report() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = default_context(dir.path());
    let result = registry()
        .execute(&call("doctor", serde_json::json!({})), &ctx)
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("tools:"));
    assert!(result.content.contains("config:"));
}

#[tokio::test]
async fn todo_tools_track_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = default_context(dir.path());
    let items = serde_json::json!([
        {"id": "1", "text": "first", "status": "pending"},
        {"id": "2", "text": "second", "status": "pending"}
    ]);
    let result = registry()
        .execute(
            &call("todo_write", serde_json::json!({"items": items})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);

    let result = registry()
        .execute(&call("todo_read", serde_json::json!({})), &ctx)
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("\"first\""));
    assert!(result.content.contains("\"second\""));

    let result = registry()
        .execute(
            &call(
                "todo_update",
                serde_json::json!({"id": "1", "status": "in_progress", "note": "working"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(result.content.contains("\"in_progress\""));
    assert!(result.content.contains("\"working\""));

    let result = registry()
        .execute(
            &call(
                "todo_update",
                serde_json::json!({"id": "missing", "status": "done"}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);

    let duplicate = serde_json::json!([
        {"id": "1", "text": "a", "status": "pending"},
        {"id": "1", "text": "b", "status": "pending"}
    ]);
    let result = registry()
        .execute(
            &call("todo_write", serde_json::json!({"items": duplicate})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
}

#[tokio::test]
async fn taste_tools_call_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let taste = Arc::new(FakeTaste::new());
    let ctx = context(
        dir.path(),
        test_config(),
        Arc::new(FakeApproval::new(ApprovalDecision::Approve)),
        Some(taste.clone()),
    );
    let result = registry()
        .execute(
            &call(
                "taste_query",
                serde_json::json!({"query": "naming", "path_scope": "src/", "max_tokens": 200}),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content, "taste:naming");
    let queries = taste.queries.lock().unwrap().clone();
    assert_eq!(
        queries,
        vec![("naming".to_string(), Some("src/".to_string()), 200)]
    );

    let result = registry()
        .execute(
            &call(
                "taste_record",
                serde_json::json!({
                    "type": "convention",
                    "label": "naming",
                    "payload": "use snake_case",
                    "relation": "refines",
                    "target_id": "node-0"
                }),
            ),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(result.content, "node-1");
    let records = taste.records.lock().unwrap().clone();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0, NodeType::Convention);
    assert_eq!(records[0].1, "naming");
    assert_eq!(records[0].2, "use snake_case");
    assert_eq!(records[0].3, Some(EdgeRelation::Refines));
    assert_eq!(records[0].4.as_deref(), Some("node-0"));

    let ctx = default_context(dir.path());
    let result = registry()
        .execute(
            &call("taste_query", serde_json::json!({"query": "x"})),
            &ctx,
        )
        .await
        .unwrap();
    assert!(result.is_error);
}
