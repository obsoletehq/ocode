//! What a project's own config would run, and the user's decision to allow it.

use std::path::Path;

use ocode_config::{Config, trust};
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult};

pub(crate) fn describe(cwd: &Path) -> ApiResult<Value> {
    let config = Config::load(Some(cwd))?;
    let servers: Vec<Value> = config
        .project_mcp
        .servers
        .iter()
        .map(|(name, server)| {
            json!({
                "name": name,
                "command": server.command,
                "args": server.args,
                "env": server.env,
                "url": server.url,
                "header_names": server.headers.keys().collect::<Vec<_>>(),
                "enabled": server.enabled,
            })
        })
        .collect();
    let hooks = &config.project_hooks;
    let hooks: Vec<Value> = [
        ("pre_tool", &hooks.pre_tool),
        ("post_tool", &hooks.post_tool),
        ("session_start", &hooks.session_start),
        ("stop", &hooks.stop),
    ]
    .into_iter()
    .flat_map(|(event, list)| {
        list.iter().map(move |hook| {
            json!({
                "event": event,
                "matcher": hook.matcher,
                "command": hook.command,
                "timeout_ms": hook.timeout_ms,
            })
        })
    })
    .collect();
    Ok(json!({
        "cwd": cwd.display().to_string(),
        "has_extensions": trust::has_anything_to_trust(cwd, &config),
        "settings": trust::gated_summary(cwd, &config),
        "trusted": trust::is_config_trusted(cwd, &config),
        "fingerprint": trust::fingerprint(cwd, &config)?,
        "mcp_servers": servers,
        "hooks": hooks,
    }))
}

pub(crate) fn grant(cwd: &Path, seen: &str) -> ApiResult<Value> {
    if trust::fingerprint(cwd, &Config::load(Some(cwd))?)? != seen {
        return Err(ApiError::conflict(
            "the project config changed; review it again",
        ));
    }
    trust::trust(cwd)?;
    describe(cwd)
}
