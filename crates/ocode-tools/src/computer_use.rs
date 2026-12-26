use async_trait::async_trait;
use ocode_core::{OcodeError, Result, ToolCall, ToolResult, ToolSpec};
use serde_json::json;

use crate::tools::{approval_failure, arg_str, error_result, opt_str};
use crate::{ApprovalRequest, Tool, ToolContext, ToolRegistry};

pub fn register_computer_use(registry: &mut ToolRegistry) {
    registry.register(Box::new(UiTreeTool));
    registry.register(Box::new(UiActionTool));
    registry.register(Box::new(UiScreenshotTool));
}

struct UiTreeTool;

#[async_trait]
impl Tool for UiTreeTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ui_tree".into(),
            description: "Inspect desktop Accessibility Tree elements for an app or window.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "app_or_window": {"type": "string"}
                }
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let filter = match opt_str(call, "app_or_window") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        if let Some(disabled) = disabled_result(call, ctx) {
            return Ok(disabled);
        }
        match native_ui_tree(filter.as_deref()) {
            Ok(tree) => Ok(ToolResult::ok(call.id.clone(), tree)),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

struct UiActionTool;

#[async_trait]
impl Tool for UiActionTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ui_action".into(),
            description: "Perform a desktop action such as click, type, key, or launch.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string"},
                    "target_or_coords": {"type": "string"},
                    "text": {"type": "string"}
                },
                "required": ["action", "target_or_coords"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let action = match arg_str(call, "action") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let target = match arg_str(call, "target_or_coords") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let text = match opt_str(call, "text") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        if let Some(disabled) = disabled_result(call, ctx) {
            return Ok(disabled);
        }
        let needs_approval =
            ctx.config.computer_use.require_approval_per_action || !ctx.policy.is_bypass();
        if needs_approval {
            let description = format!("computer use action {action} on {target}");
            let decision = ctx
                .approval
                .request(ApprovalRequest {
                    category: ocode_core::ApprovalCategory::ComputerUse,
                    description: description.clone(),
                    command: None,
                    tool: call.name.clone(),
                    subject: format!("{action} {target}"),
                })
                .await;
            if let Some(failure) = approval_failure(call, decision, &description) {
                return Ok(failure);
            }
        }
        match native_ui_action(&action, &target, text.as_deref()) {
            Ok(message) => Ok(ToolResult::ok(call.id.clone(), message)),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

struct UiScreenshotTool;

#[async_trait]
impl Tool for UiScreenshotTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ui_screenshot".into(),
            description: "Capture a desktop window or region as a screenshot fallback.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string"}
                }
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let window = match opt_str(call, "window") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        if let Some(disabled) = disabled_result(call, ctx) {
            return Ok(disabled);
        }
        match native_ui_screenshot(window.as_deref()) {
            Ok(path) => Ok(ToolResult::ok(call.id.clone(), path)),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn disabled_result(call: &ToolCall, ctx: &ToolContext) -> Option<ToolResult> {
    if ctx.config.computer_use.enabled {
        None
    } else {
        Some(error_result(call, "computer use is disabled in config"))
    }
}

#[cfg(not(target_os = "macos"))]
fn unavailable() -> OcodeError {
    OcodeError::Tool("native computer use is not available for this build".into())
}

#[cfg(target_os = "macos")]
fn native_ui_tree(app_or_window: Option<&str>) -> Result<String> {
    macos::ui_tree(app_or_window)
}

#[cfg(not(target_os = "macos"))]
fn native_ui_tree(_app_or_window: Option<&str>) -> Result<String> {
    Err(unavailable())
}

#[cfg(target_os = "macos")]
fn native_ui_action(_action: &str, _target: &str, _text: Option<&str>) -> Result<String> {
    Err(OcodeError::Tool(
        "native ui_action is not implemented for this build".into(),
    ))
}

#[cfg(not(target_os = "macos"))]
fn native_ui_action(_action: &str, _target: &str, _text: Option<&str>) -> Result<String> {
    Err(unavailable())
}

#[cfg(target_os = "macos")]
fn native_ui_screenshot(_window: Option<&str>) -> Result<String> {
    Err(OcodeError::Tool(
        "native ui_screenshot is not implemented for this build".into(),
    ))
}

#[cfg(not(target_os = "macos"))]
fn native_ui_screenshot(_window: Option<&str>) -> Result<String> {
    Err(unavailable())
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{CString, c_char, c_void};

    use ocode_core::{OcodeError, Result};

    type CfTypeRef = *const c_void;
    type CfStringRef = *const c_void;
    type CaxArrayRef = *const c_void;
    type AxElementRef = *const c_void;

    const UTF8_ENCODING: u32 = 0x0800_0100;
    const AX_SUCCESS: i32 = 0;

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXUIElementCreateSystemWide() -> AxElementRef;
        fn AXUIElementCopyAttributeValue(
            element: AxElementRef,
            attribute: CfStringRef,
            value: *mut CfTypeRef,
        ) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(value: CfTypeRef);
        fn CFStringCreateWithCString(
            allocator: CfTypeRef,
            string: *const c_char,
            encoding: u32,
        ) -> CfStringRef;
        fn CFGetTypeID(value: CfTypeRef) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFArrayGetCount(array: CaxArrayRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CaxArrayRef, index: isize) -> *const c_void;
        fn CFStringGetLength(string: CfStringRef) -> isize;
        fn CFStringGetCString(
            string: CfStringRef,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> bool;
    }

    struct CfGuard(CfTypeRef);

    impl CfGuard {
        fn new(value: CfTypeRef) -> Option<Self> {
            if value.is_null() {
                None
            } else {
                Some(Self(value))
            }
        }
    }

    impl Drop for CfGuard {
        fn drop(&mut self) {
            // SAFETY: the guard owns one retained CoreFoundation value and releases it once.
            unsafe { CFRelease(self.0) };
        }
    }

    fn ax_attribute(name: &str) -> Option<CfGuard> {
        let name = CString::new(name).ok()?;
        // SAFETY: the C string is NUL-terminated and outlives the call; a null allocator uses
        // the default CoreFoundation allocator.
        let value =
            unsafe { CFStringCreateWithCString(std::ptr::null(), name.as_ptr(), UTF8_ENCODING) };
        CfGuard::new(value)
    }

    pub fn ui_tree(filter: Option<&str>) -> Result<String> {
        // SAFETY: pointers come from CoreFoundation and Accessibility calls; every non-null
        // value is wrapped in CfGuard or released explicitly before returning.
        unsafe {
            let system = CfGuard::new(AXUIElementCreateSystemWide()).ok_or_else(|| {
                OcodeError::Tool("failed to create accessibility system element".into())
            })?;
            let focused_attr = ax_attribute("AXFocusedApplication").ok_or_else(|| {
                OcodeError::Tool("failed to create accessibility attribute".into())
            })?;
            let mut app: CfTypeRef = std::ptr::null();
            let status = AXUIElementCopyAttributeValue(system.0, focused_attr.0, &mut app);
            if status != AX_SUCCESS {
                return Err(OcodeError::Tool(format!(
                    "accessibility query failed with AXError {status}"
                )));
            }
            let app = CfGuard::new(app)
                .ok_or_else(|| OcodeError::Tool("focused application is unavailable".into()))?;
            let title_attr = ax_attribute("AXTitle").ok_or_else(|| {
                OcodeError::Tool("failed to create accessibility attribute".into())
            })?;
            let app_title =
                read_string(app.0, title_attr.0).unwrap_or_else(|| "unknown app".into());
            let mut lines = vec![format!("focused application: {app_title}")];
            let windows_attr = ax_attribute("AXWindows").ok_or_else(|| {
                OcodeError::Tool("failed to create accessibility attribute".into())
            })?;
            let mut windows: CfTypeRef = std::ptr::null();
            let windows_status = AXUIElementCopyAttributeValue(app.0, windows_attr.0, &mut windows);
            if windows_status == AX_SUCCESS {
                if let Some(windows) = CfGuard::new(windows) {
                    if CFGetTypeID(windows.0) == CFArrayGetTypeID() {
                        let count = CFArrayGetCount(windows.0);
                        for index in 0..count {
                            let element = CFArrayGetValueAtIndex(windows.0, index);
                            if element.is_null() {
                                continue;
                            }
                            let title = read_string(element, title_attr.0)
                                .unwrap_or_else(|| format!("window {index}"));
                            if let Some(filter) = filter {
                                if !title.contains(filter) && !app_title.contains(filter) {
                                    continue;
                                }
                            }
                            lines.push(format!("window[{index}]: {title}"));
                        }
                    }
                }
            }
            Ok(lines.join("\n"))
        }
    }

    fn read_string(element: AxElementRef, attribute: CfStringRef) -> Option<String> {
        // SAFETY: element and attribute are valid pointers; copied values are owned by CfGuard.
        unsafe {
            let mut value: CfTypeRef = std::ptr::null();
            let status = AXUIElementCopyAttributeValue(element, attribute, &mut value);
            if status != AX_SUCCESS {
                return None;
            }
            let value = CfGuard::new(value)?;
            if CFGetTypeID(value.0) != CFStringGetTypeID() {
                return None;
            }
            let length = CFStringGetLength(value.0);
            let capacity = usize::try_from(length)
                .ok()?
                .saturating_mul(4)
                .saturating_add(1)
                .max(1);
            let size = isize::try_from(capacity).ok()?;
            let mut buffer = vec![0u8; capacity];
            let ok = CFStringGetCString(
                value.0,
                buffer.as_mut_ptr().cast::<c_char>(),
                size,
                UTF8_ENCODING,
            );
            if !ok {
                return None;
            }
            let nul = buffer
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(buffer.len());
            String::from_utf8(buffer[..nul].to_vec()).ok()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use ocode_config::Config;
    use ocode_core::{ApprovalCategory, ApprovalDecision};
    use ocode_exec::Executor;
    use ocode_policy::PolicyEngine;

    use super::*;
    use crate::{ApprovalBroker, TodoStore};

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

    fn context(workspace: &Path, config: Config, approval: Arc<dyn ApprovalBroker>) -> ToolContext {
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
            taste: None,
            todos: Arc::new(TodoStore::new()),
            output: None,
        }
    }

    fn call(name: &str, input: serde_json::Value) -> ToolCall {
        ToolCall {
            id: "call-ui".into(),
            name: name.into(),
            input,
        }
    }

    fn registry() -> ToolRegistry {
        ToolRegistry::with_builtins()
    }

    #[tokio::test]
    async fn disabled_config_rejects_every_ui_tool() {
        let dir = tempfile::tempdir().unwrap();
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), Config::default(), approval.clone());
        let registry = registry();
        for (name, input) in [
            ("ui_tree", json!({})),
            (
                "ui_action",
                json!({"action": "click", "target_or_coords": "1,2"}),
            ),
            ("ui_screenshot", json!({})),
        ] {
            let result = registry.execute(&call(name, input), &ctx).await.unwrap();
            assert!(result.is_error, "{name} should be disabled");
            assert!(result.content.contains("computer use is disabled"));
        }
        assert!(approval.requests().is_empty());
    }

    #[tokio::test]
    async fn ui_action_requires_approval_and_honors_denial() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.computer_use.enabled = true;
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
        let ctx = context(dir.path(), config, approval.clone());
        let result = registry()
            .execute(
                &call(
                    "ui_action",
                    json!({"action": "click", "target_or_coords": "ax-7"}),
                ),
                &ctx,
            )
            .await
            .unwrap();
        assert!(result.is_error);
        assert!(result.content.contains("approval denied"));
        let requests = approval.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].category, ApprovalCategory::ComputerUse);
        assert!(requests[0].description.contains("click"));
    }

    #[tokio::test]
    async fn ui_action_approved_calls_native_backend_or_reports_unimplemented() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.computer_use.enabled = true;
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), config, approval.clone());
        let result = registry()
            .execute(
                &call(
                    "ui_action",
                    json!({"action": "type", "target_or_coords": "editor", "text": "hi"}),
                ),
                &ctx,
            )
            .await
            .unwrap();
        assert!(result.is_error);
        assert!(
            result.content.contains("not implemented") || result.content.contains("not available")
        );
        let requests = approval.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].category, ApprovalCategory::ComputerUse);
    }

    #[tokio::test]
    async fn safe_mode_still_asks_for_approval_when_per_action_flag_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.computer_use.enabled = true;
        config.computer_use.require_approval_per_action = false;
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), config, approval.clone());
        let result = registry()
            .execute(
                &call(
                    "ui_action",
                    json!({"action": "click", "target_or_coords": "ax-1"}),
                ),
                &ctx,
            )
            .await
            .unwrap();
        assert!(result.is_error);
        assert_eq!(approval.requests().len(), 1);
    }

    #[tokio::test]
    async fn bypass_mode_skips_approval_when_per_action_flag_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.computer_use.enabled = true;
        config.computer_use.require_approval_per_action = false;
        config.policy.mode = ocode_core::PolicyMode::Bypass;
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Deny));
        let ctx = context(dir.path(), config, approval.clone());
        let result = registry()
            .execute(
                &call(
                    "ui_action",
                    json!({"action": "click", "target_or_coords": "ax-1"}),
                ),
                &ctx,
            )
            .await
            .unwrap();
        assert!(result.is_error);
        assert!(!result.content.contains("approval denied"));
        assert!(approval.requests().is_empty());
    }

    #[tokio::test]
    async fn ui_tree_enabled_uses_native_backend_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.computer_use.enabled = true;
        let approval = Arc::new(FakeApproval::new(ApprovalDecision::Approve));
        let ctx = context(dir.path(), config, approval.clone());
        let result = registry()
            .execute(&call("ui_tree", json!({})), &ctx)
            .await
            .unwrap();
        if result.is_error {
            assert!(
                result.content.contains("not available")
                    || result.content.contains("accessibility")
                    || result.content.contains("AXError")
            );
        } else {
            assert!(!result.content.is_empty());
        }
    }
}
