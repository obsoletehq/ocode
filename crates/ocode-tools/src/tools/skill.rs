use std::fs;
use std::path::PathBuf;

use async_trait::async_trait;
use ocode_core::{Result, ToolCall, ToolResult, ToolSpec};
use serde_json::json;

use super::{arg_str, error_result};
use crate::{Tool, ToolContext};

const MAX_SKILL_FILES: usize = 10;

pub(crate) struct SkillTool;

#[async_trait]
impl Tool for SkillTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill".into(),
            description:
                "Load a reusable skill: its SKILL.md instructions and supporting file paths.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string"}
                },
                "required": ["id"]
            }),
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolContext) -> Result<ToolResult> {
        let id = match arg_str(call, "id") {
            Ok(value) => value,
            Err(error) => return Ok(error_result(call, error)),
        };
        if id.is_empty()
            || !id
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            return Ok(error_result(call, format!("invalid skill id {id:?}")));
        }
        match find_skill(&ctx.project_root, &id) {
            Some((path, directory)) => {
                let content = match fs::read_to_string(&path) {
                    Ok(content) => content,
                    Err(error) => {
                        return Ok(error_result(
                            call,
                            format!("cannot read {}: {error}", path.display()),
                        ));
                    }
                };
                let mut out = format!("Skill: {id}\nPath: {}\n\n{content}\n", path.display());
                let supporting = list_supporting_files(&directory);
                if !supporting.is_empty() {
                    out.push_str("\nSupporting files:\n");
                    for file in supporting {
                        out.push_str(&format!("- {file}\n"));
                    }
                }
                Ok(ToolResult::ok(call.id.clone(), out))
            }
            None => Ok(error_result(call, format!("unknown skill {id:?}"))),
        }
    }
}

fn find_skill(project_root: &std::path::Path, id: &str) -> Option<(PathBuf, PathBuf)> {
    let mut roots = vec![
        project_root.join(".ocode").join("skills"),
        project_root.join(".claude").join("skills"),
        project_root.join(".agents").join("skills"),
    ];
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        roots.push(
            PathBuf::from(home)
                .join(".config")
                .join("ocode")
                .join("skills"),
        );
    }
    for root in roots {
        let directory = root.join(id);
        let path = directory.join("SKILL.md");
        if path.is_file() {
            return Some((path, directory));
        }
    }
    None
}

fn list_supporting_files(directory: &std::path::Path) -> Vec<String> {
    let mut files = Vec::new();
    let Ok(read_dir) = fs::read_dir(directory) else {
        return files;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|name| name == "SKILL.md") {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        files.push(if is_dir { format!("{name}/") } else { name });
    }
    files.sort();
    files.truncate(MAX_SKILL_FILES);
    files
        .into_iter()
        .map(|name| format!("{}: {}", name, directory.join(&name).display()))
        .collect()
}
