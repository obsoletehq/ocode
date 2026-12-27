//! `ocode trust` and `ocode mcp list`: what a project wants to run.

use std::io::{BufRead, IsTerminal, Write};
use std::path::Path;

use ocode_config::{Config, McpServerConfig, trust};
use ocode_core::OcodeError;
use ocode_mcp::{McpManager, McpServerStatus, McpState};
use serde_json::json;

use crate::Failure;
use crate::ui::one_line;

/// Credentials can hide in the userinfo or query of a URL.
pub fn redact_url(url: &str) -> String {
    let base = url.split(['?', '#']).next().unwrap_or("");
    match base.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = authority.rsplit('@').next().unwrap_or(authority);
            format!("{scheme}://{host}{path}")
        }
        None => base.to_owned(),
    }
}

/// How a server starts, with secret values left out.
fn launch(server: &McpServerConfig) -> String {
    if let Some(url) = &server.url {
        return one_line(&redact_url(url));
    }
    let mut parts: Vec<String> = server.env.keys().map(|key| format!("{key}=…")).collect();
    parts.extend(server.command.clone());
    parts.extend(server.args.iter().cloned());
    one_line(&parts.join(" "))
}

/// Everything the project file would run.
pub fn describe_extensions(config: &Config) -> Vec<String> {
    let mut lines = Vec::new();
    for (name, server) in &config.project_mcp.servers {
        let disabled = if server.enabled { "" } else { " (disabled)" };
        lines.push(format!("MCP server {name}{disabled}: {}", launch(server)));
    }
    let hooks = &config.project_hooks;
    for (event, list) in [
        ("pre_tool", &hooks.pre_tool),
        ("post_tool", &hooks.post_tool),
        ("session_start", &hooks.session_start),
        ("stop", &hooks.stop),
    ] {
        for hook in list {
            lines.push(format!(
                "hook {event} on {}: {}",
                one_line(&hook.matcher),
                one_line(&hook.command)
            ));
        }
    }
    lines
}

pub fn trust_project(root: &Path, yes: bool) -> Result<(), Failure> {
    let config = Config::load(Some(root))?;
    if !trust::has_anything_to_trust(root, &config) {
        println!("this project configures nothing that needs trust");
        return Ok(());
    }
    println!("{} would run or change:", root.display());
    for line in describe_extensions(&config) {
        println!("  {line}");
    }
    for line in trust::gated_summary(root, &config) {
        println!("  {}", one_line(&line));
    }
    if trust::is_config_trusted(root, &config) {
        println!("already trusted");
        return Ok(());
    }
    if !yes {
        if !std::io::stdin().is_terminal() {
            return Err(Failure::general(
                "not trusted: no terminal to confirm, use --yes",
            ));
        }
        print!("These run with your user's permissions. Trust them? [y/N] ");
        std::io::stdout().flush().map_err(OcodeError::from)?;
        let mut line = String::new();
        std::io::stdin()
            .lock()
            .read_line(&mut line)
            .map_err(OcodeError::from)?;
        if !matches!(line.trim(), "y" | "Y" | "yes") {
            return Err(Failure::general("not trusted"));
        }
    }
    trust::trust(root)?;
    if !trust::is_config_trusted(root, &config) {
        return Err(Failure::general(
            "the project config changed while you were reading it; run `ocode trust` again",
        ));
    }
    println!("trusted; changing any of this will ask again");
    Ok(())
}

struct Listed<'a> {
    name: &'a str,
    server: &'a McpServerConfig,
    project: bool,
    state: &'static str,
}

fn listed<'a>(config: &'a Config, trusted: bool) -> Vec<Listed<'a>> {
    let state = |server: &McpServerConfig, blocked: bool| {
        if !server.enabled {
            "disabled"
        } else if blocked {
            "untrusted"
        } else {
            "enabled"
        }
    };
    let global = config
        .mcp
        .servers
        .iter()
        .filter(|(name, _)| !(trusted && config.project_mcp.servers.contains_key(*name)))
        .map(|(name, server)| Listed {
            name,
            server,
            project: false,
            state: state(server, false),
        });
    let project = config
        .project_mcp
        .servers
        .iter()
        .map(|(name, server)| Listed {
            name,
            server,
            project: true,
            state: state(server, !trusted),
        });
    global.chain(project).collect()
}

/// Connects what is allowed to run and reports how each server answered.
async fn connect(config: &Config, trusted: bool) -> Result<Vec<McpServerStatus>, Failure> {
    let manager = McpManager::connect(&config.mcp_servers(trusted)).await?;
    let status = manager.status();
    manager.shutdown().await;
    Ok(status)
}

/// The state of a listed server, as connecting found it.
fn state_of(entry: &Listed<'_>, status: &[McpServerStatus]) -> (String, Option<String>) {
    let found = status
        .iter()
        .find(|status| status.name == entry.name && entry.state == "enabled");
    match found {
        Some(found) => match found.state {
            McpState::Connected => (format!("connected, {} tools", found.tools), None),
            McpState::Failed => ("failed".to_owned(), found.error.as_deref().map(one_line)),
            McpState::Disabled => ("disabled".to_owned(), None),
        },
        None => (entry.state.to_owned(), None),
    }
}

pub async fn mcp_lines(root: &Path, config: &Config) -> Result<Vec<String>, Failure> {
    let trusted = trust::is_config_trusted(root, config);
    let servers = listed(config, trusted);
    if servers.is_empty() {
        return Ok(vec![
            "no MCP servers configured (add [mcp.servers.<name>] to the config)".into(),
        ]);
    }
    let status = connect(config, trusted).await?;
    let mut lines = Vec::new();
    for entry in &servers {
        let scope = if entry.project { "project" } else { "global" };
        let (state, error) = state_of(entry, &status);
        lines.push(format!(
            "{}  {scope}  {state}  {}",
            entry.name,
            launch(entry.server)
        ));
        lines.extend(error.map(|error| format!("    {error}")));
    }
    if servers.iter().any(|entry| entry.state == "untrusted") {
        lines.push("untrusted servers stay off until you run `ocode trust`".into());
    }
    Ok(lines)
}

pub async fn mcp_list(root: &Path, json: bool) -> Result<(), Failure> {
    let config = Config::load(Some(root))?;
    if json {
        let trusted = trust::is_config_trusted(root, &config);
        let status = connect(&config, trusted).await?;
        let servers: Vec<_> = listed(&config, trusted)
            .iter()
            .map(|entry| {
                let (state, error) = state_of(entry, &status);
                json!({
                    "name": entry.name,
                    "scope": if entry.project { "project" } else { "global" },
                    "state": state,
                    "error": error,
                    "launch": launch(entry.server),
                })
            })
            .collect();
        println!("{}", serde_json::Value::from(servers));
    } else {
        for line in mcp_lines(root, &config).await? {
            println!("{line}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_show_commands_but_no_secrets() {
        let project = "[mcp.servers.a]\ncommand = \"npx\"\nargs = [\"pkg\"]\nenv = { TOKEN_A = \"s3cret\" }\n\
                       [mcp.servers.b]\nurl = \"https://u:pw@host.test/mcp?key=s3cret\"\n\
                       [[hooks.pre_tool]]\nmatcher = \"shell\"\ncommand = \"./check.sh\\u001b[2K\"";
        let config = Config::from_toml_str("", project).unwrap();
        let text = describe_extensions(&config).join("\n");
        assert_eq!(
            text,
            "MCP server a: TOKEN_A=… npx pkg\nMCP server b: https://host.test/mcp\n\
             hook pre_tool on shell: ./check.sh[2K"
        );
        let states: Vec<_> = listed(&config, false).iter().map(|e| e.state).collect();
        assert_eq!(states, ["untrusted", "untrusted"]);
    }
}
