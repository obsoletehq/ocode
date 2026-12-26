//! User hooks around tool calls and session boundaries.

use std::path::{Path, PathBuf};

use ocode_config::{Config, HookConfig, HooksConfig};
use ocode_core::{OcodeError, Result, ToolCall, ToolResult};
use ocode_policy::wildcard_match;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    /// Carry on; `output` is text the hooks want the model to see.
    Continue { output: Option<String> },
    /// Do not run the tool, or do not stop yet; `reason` goes to the model.
    Block { reason: String },
}

#[derive(Debug, Clone, Default)]
pub struct HookRunner {
    hooks: HooksConfig,
    project_root: PathBuf,
}

impl HookRunner {
    /// Project hooks are included only when the project's config was trusted.
    pub fn from_config(config: &Config, project_root: &Path) -> Self {
        let trusted = ocode_config::trust::is_config_trusted(project_root, config);
        Self {
            hooks: config.effective_hooks(trusted),
            project_root: project_root.to_path_buf(),
        }
    }

    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    pub async fn run_pre_tool(
        &self,
        call: &ToolCall,
        _cancel: &CancellationToken,
    ) -> Result<HookOutcome> {
        unimplemented_when_matching(&self.hooks.pre_tool, Some(&call.name))
    }

    pub async fn run_post_tool(
        &self,
        call: &ToolCall,
        _result: &ToolResult,
        _cancel: &CancellationToken,
    ) -> Result<HookOutcome> {
        unimplemented_when_matching(&self.hooks.post_tool, Some(&call.name))
    }

    pub async fn run_session_start(
        &self,
        _session_id: &str,
        _cancel: &CancellationToken,
    ) -> Result<HookOutcome> {
        unimplemented_when_matching(&self.hooks.session_start, None)
    }

    pub async fn run_stop(
        &self,
        _session_id: &str,
        _cancel: &CancellationToken,
    ) -> Result<HookOutcome> {
        unimplemented_when_matching(&self.hooks.stop, None)
    }
}

fn unimplemented_when_matching(hooks: &[HookConfig], tool: Option<&str>) -> Result<HookOutcome> {
    if hooks
        .iter()
        .any(|hook| tool.is_none_or(|tool| wildcard_match(&hook.matcher, tool)))
    {
        return Err(OcodeError::Tool("hooks are not implemented yet".into()));
    }
    Ok(HookOutcome::Continue { output: None })
}
