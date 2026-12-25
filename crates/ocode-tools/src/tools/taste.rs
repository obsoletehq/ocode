use async_trait::async_trait;
use ocode_core::{EdgeRelation, NodeType, Result, ToolCall, ToolResult, ToolSpec};
use serde_json::json;

use super::{arg_str, error_result, opt_str, opt_u64};
use crate::{Tool, ToolContext};

pub(crate) struct TasteQueryTool;

#[async_trait]
impl Tool for TasteQueryTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "taste_query".into(),
            description: "Fetch a relevant slice of the taste graph.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "path_scope": {"type": "string"},
                    "max_tokens": {"type": "integer", "minimum": 1}
                },
                "required": ["query"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let query = match arg_str(call, "query") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let path_scope = match opt_str(call, "path_scope") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let max_tokens = match opt_u64(call, "max_tokens") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let Some(taste) = ctx.taste.as_ref() else {
            return Ok(error_result(call, "taste bridge is not configured"));
        };
        let max_tokens = match max_tokens {
            Some(value) => u32::try_from(value).unwrap_or(u32::MAX),
            None => ctx.config.taste.context_token_budget,
        };
        match taste.query(&query, path_scope.as_deref(), max_tokens).await {
            Ok(result) => Ok(ToolResult::ok(call.id.clone(), result)),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

pub(crate) struct TasteRecordTool;

#[async_trait]
impl Tool for TasteRecordTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "taste_record".into(),
            description: "Persist a durable taste node, optionally linked to another node.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "type": {
                        "type": "string",
                        "enum": [
                            "preference",
                            "convention",
                            "anti_pattern",
                            "project",
                            "path_scope"
                        ]
                    },
                    "label": {"type": "string"},
                    "payload": {"type": "string"},
                    "relation": {
                        "type": "string",
                        "enum": ["refines", "overrides", "applies_to", "caused_by"]
                    },
                    "target_id": {"type": "string"}
                },
                "required": ["type", "label", "payload"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let raw_type = match arg_str(call, "type") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let label = match arg_str(call, "label") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let payload = match arg_str(call, "payload") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let raw_relation = match opt_str(call, "relation") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let target_id = match opt_str(call, "target_id") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        let node_type = match parse_node_type(&raw_type) {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error.to_string())),
        };
        let relation = match raw_relation.as_deref() {
            None => None,
            Some(value) => match parse_relation(value) {
                Ok(value) => Some(value),
                Err(error) => return Ok(error_result(call, error.to_string())),
            },
        };
        let Some(taste) = ctx.taste.as_ref() else {
            return Ok(error_result(call, "taste bridge is not configured"));
        };
        match taste
            .record(node_type, &label, &payload, relation, target_id.as_deref())
            .await
        {
            Ok(id) => Ok(ToolResult::ok(call.id.clone(), id)),
            Err(error) => Ok(error_result(call, error.to_string())),
        }
    }
}

fn parse_node_type(value: &str) -> Result<NodeType> {
    match value {
        "preference" => Ok(NodeType::Preference),
        "convention" => Ok(NodeType::Convention),
        "anti_pattern" => Ok(NodeType::AntiPattern),
        "project" => Ok(NodeType::Project),
        "path_scope" => Ok(NodeType::PathScope),
        other => Err(ocode_core::OcodeError::Invalid(format!(
            "unknown taste node type {other:?}"
        ))),
    }
}

fn parse_relation(value: &str) -> Result<EdgeRelation> {
    match value {
        "refines" => Ok(EdgeRelation::Refines),
        "overrides" => Ok(EdgeRelation::Overrides),
        "applies_to" => Ok(EdgeRelation::AppliesTo),
        "caused_by" => Ok(EdgeRelation::CausedBy),
        other => Err(ocode_core::OcodeError::Invalid(format!(
            "unknown taste relation {other:?}"
        ))),
    }
}
