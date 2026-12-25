use async_trait::async_trait;
use ocode_core::{Result, ToolCall, ToolResult, ToolSpec};
use serde_json::json;

use crate::{Tool, ToolContext};

pub(crate) struct DoctorTool;

#[async_trait]
impl Tool for DoctorTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "doctor".into(),
            description: "Inspect available tools, linkers, providers, and system resources."
                .into(),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let report = crate::doctor::collect(&ctx.config, Some(&ctx.project_root));
        Ok(ToolResult::ok(
            call.id.clone(),
            crate::doctor::render_text(&report),
        ))
    }
}
