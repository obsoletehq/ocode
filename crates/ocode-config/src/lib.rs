//! Two-layer configuration: built-in defaults, global config.toml, project .ocode/config.toml.

mod paths;
mod schema;
pub mod trust;

pub use paths::{
    app_data_dir, global_config_path, global_taste_db_path, home_dir, project_config_path,
    project_taste_db_path, sessions_db_path,
};
pub use schema::{
    Config, ConfigScope, CuBackend, Dialect, FetchExtractor, GithubConfig, HookConfig, HooksConfig,
    MaxParallel, MaxTokensField, McpConfig, McpServerConfig, OptimizationConfig, PolicyConfig,
    PromptsConfig, ProviderConfig, RoleConfig, RuntimeConfig, SearchProvider, SubagentsConfig,
    TasteConfig, ToolsConfig, WebConfig, WebRenderer, WorkflowConfig,
};

use std::path::{Component, Path};

pub use ocode_core::Pricing;
use ocode_core::{BudgetLimits, OcodeError, PolicyMode, Result, WorkflowMode};

/// Takes out of a project layer everything an untrusted repository may not decide: where
/// credentials are sent, which programs run, which outside files are used and how much may be
/// spent. Tightening values stay.
fn gate(project: &mut toml::Table, own: &Config) -> toml::Table {
    let mut gated = toml::Table::new();
    for name in ["providers", "tools", "policy"] {
        if let Some(value) = project.remove(name) {
            gated.insert(name.into(), value);
        }
    }
    // Whole sections, except the switches that only take something away.
    for (name, tightening) in [
        ("web", [("enabled", false), ("block_private_ips", true)]),
        (
            "computer_use",
            [("enabled", false), ("require_approval_per_action", true)],
        ),
    ] {
        let Some(value) = project.remove(name) else {
            continue;
        };
        let kept: toml::Table = tightening
            .into_iter()
            .filter(|(key, wanted)| value.get(key).and_then(toml::Value::as_bool) == Some(*wanted))
            .map(|(key, wanted)| (key.into(), toml::Value::Boolean(wanted)))
            .collect();
        if value.as_table() != Some(&kept) {
            gated.insert(name.into(), value);
        }
        project.insert(name.into(), toml::Value::Table(kept));
    }

    let outside = |value: &toml::Value| {
        value.as_str().is_none_or(|path| {
            let path = Path::new(path);
            !path
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
        })
    };
    let spends_more = |limit: f64| {
        move |value: &toml::Value| {
            value
                .as_float()
                .or_else(|| value.as_integer().map(|number| number as f64))
                .is_none_or(|number| number > limit)
        }
    };
    // A role naming a provider only the project defines would not resolve without it.
    let unknown: Vec<String> = project
        .get("roles")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter(|(_, role)| {
            role.get("provider")
                .and_then(toml::Value::as_str)
                .is_some_and(|provider| !own.providers.contains_key(provider))
        })
        .map(|(name, _)| name.clone())
        .collect();
    let mut take = |section: &str, key: &str, needs_trust: &dyn Fn(&toml::Value) -> bool| {
        let Some(table) = project.get_mut(section).and_then(toml::Value::as_table_mut) else {
            return;
        };
        if table.get(key).is_some_and(needs_trust)
            && let Some(value) = table.remove(key)
            && let Some(held) = gated
                .entry(section)
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
        {
            held.insert(key.into(), value);
        }
    };
    let always = |_: &toml::Value| true;
    take("optimization", "rtk_bin", &always);
    take("github", "cli", &always);
    take("runtime", "sessions_db", &outside);
    take("runtime", "worktree_dir", &outside);
    for key in [
        "global_db",
        "project_graph",
        "project_md",
        "project_local_db",
    ] {
        take("taste", key, &outside);
    }
    for key in ["main", "subagent", "reviewer", "extractor"] {
        take("prompts", key, &outside);
    }
    let budgets = &own.budgets;
    take(
        "budgets",
        "max_tokens_per_task",
        &spends_more(budgets.max_tokens_per_task as f64),
    );
    take(
        "budgets",
        "max_cost_usd_per_task",
        &spends_more(budgets.max_cost_usd_per_task),
    );
    for name in unknown {
        take("roles", &name, &always);
    }
    gated
}

/// The global policy tightened by whatever an untrusted project asks for: its settings count only
/// where they are stricter, and of its rules only `deny` and `ask`.
fn restrict_policy(
    global: &PolicyConfig,
    merged: &PolicyConfig,
    project: &toml::Value,
) -> PolicyConfig {
    let strictness = |mode| match mode {
        PolicyMode::Plan => 0,
        PolicyMode::Ask => 1,
        PolicyMode::Safe => 2,
        PolicyMode::Bypass => 3,
    };
    let project_rules = |effect: &str| {
        project
            .get("rules")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .filter(|rule| rule.split_whitespace().next() == Some(effect))
            .map(String::from)
            .collect::<Vec<_>>()
    };
    let mut policy = global.clone();
    if strictness(merged.mode) < strictness(global.mode) {
        policy.mode = merged.mode;
    }
    policy.confirm_pr |= merged.confirm_pr;
    policy.auto_pr_on_bypass &= merged.auto_pr_on_bypass;
    policy.ignore_deny_on_bypass &= merged.ignore_deny_on_bypass;
    policy.allow_shell_network &= merged.allow_shell_network;
    for command in &merged.deny_commands {
        if !policy.deny_commands.contains(command) {
            policy.deny_commands.push(command.clone());
        }
    }
    // The last match wins: the project's questions must not override a global rule, and its
    // refusals must not be overridden by one.
    let mut rules = project_rules("ask");
    rules.append(&mut policy.rules);
    rules.extend(project_rules("deny"));
    policy.rules = rules;
    policy
}

impl Config {
    pub fn load(project_root: Option<&Path>) -> Result<Self> {
        let global_path = global_config_path();
        let global = read_layer(&global_path)?;
        let project = match project_root {
            Some(root) => read_layer(&project_config_path(root))?,
            None => empty_table(),
        };
        let mut config = Self::from_layers(global, project)?;
        if let Some(root) = project_root
            && trust::is_config_trusted(root, &config)
        {
            config.apply_project_trust();
        } else if let Some(root) = project_root {
            config.drop_escaping_prompts(root);
        }
        Ok(config)
    }

    /// Applies the settings held back in `project_gated`. Only for a trusted project.
    pub fn apply_project_trust(&mut self) {
        if let Some(view) = self.trusted_view.take() {
            let held = std::mem::replace(self, *view);
            self.project_mcp = held.project_mcp;
            self.project_hooks = held.project_hooks;
            self.project_gated = held.project_gated;
        }
    }

    /// A link inside the repository must not turn a prompt into a file from elsewhere.
    fn drop_escaping_prompts(&mut self, root: &Path) {
        let Ok(root) = std::fs::canonicalize(root) else {
            return;
        };
        let prompts = &mut self.prompts;
        for prompt in [
            &mut prompts.main,
            &mut prompts.subagent,
            &mut prompts.reviewer,
            &mut prompts.extractor,
        ] {
            let linked_out = !Path::new(prompt).is_absolute()
                && std::fs::canonicalize(root.join(&prompt))
                    .is_ok_and(|target| !target.starts_with(&root));
            if linked_out {
                *prompt = "builtin".into();
            }
        }
    }

    pub fn from_toml_str(global: &str, project: &str) -> Result<Self> {
        Self::from_layers(parse_layer(global)?, parse_layer(project)?)
    }

    /// Merges the project layer over the global one. MCP servers and hooks of the project stay
    /// apart so they can be gated on trust, and a project cannot choose the `claude` binary.
    fn from_layers(mut global: toml::Value, mut project: toml::Value) -> Result<Self> {
        reject_secret_keys(&project, "")?;
        let (mut mcp, mut hooks) = (None, None);
        if let Some(table) = project.as_table_mut() {
            mcp = table.remove("mcp");
            hooks = table.remove("hooks");
            if let Some(providers) = table.get_mut("providers").and_then(|v| v.as_table_mut()) {
                for (_, provider) in providers.iter_mut() {
                    if let Some(provider) = provider.as_table_mut() {
                        provider.remove("cli_bin");
                    }
                }
            }
        }
        let own = Self::from_value(global.clone())?;
        let mut safe = project.clone();
        let gated = safe
            .as_table_mut()
            .map(|table| gate(table, &own))
            .unwrap_or_default();
        let mut trusted = global.clone();
        merge_value(&mut trusted, &project);
        merge_value(&mut global, &safe);
        let mut config = Self::from_value(global)?;
        if !gated.is_empty() {
            let trusted = Self::from_value(trusted)?;
            if let Some(policy) = gated.get("policy") {
                config.policy = restrict_policy(&own.policy, &trusted.policy, policy);
            }
            config.project_gated = Some(toml::Value::Table(gated));
            config.trusted_view = Some(Box::new(trusted));
        }
        if let Some(mcp) = mcp {
            config.project_mcp = mcp
                .try_into()
                .map_err(|error| OcodeError::Config(format!("invalid project mcp: {error}")))?;
        }
        if let Some(hooks) = hooks {
            config.project_hooks = hooks
                .try_into()
                .map_err(|error| OcodeError::Config(format!("invalid project hooks: {error}")))?;
        }
        validate_extensions(&config.project_mcp, &config.project_hooks)?;
        Ok(config)
    }

    pub fn from_value(value: toml::Value) -> Result<Self> {
        reject_secret_keys(&value, "")?;
        let config: Self = value
            .try_into()
            .map_err(|error| OcodeError::Config(format!("invalid config: {error}")))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        if !(self.runtime.compaction_trigger_ratio > 0.0
            && self.runtime.compaction_trigger_ratio < 1.0)
        {
            return Err(OcodeError::Config(
                "runtime.compaction_trigger_ratio must be between 0 and 1".into(),
            ));
        }
        if !(self.budgets.warn_at_ratio > 0.0 && self.budgets.warn_at_ratio <= 1.0) {
            return Err(OcodeError::Config(
                "budgets.warn_at_ratio must be in (0, 1]".into(),
            ));
        }
        if self.subagents.max_depth == 0 {
            return Err(OcodeError::Config(
                "subagents.max_depth must be at least 1".into(),
            ));
        }
        if self.subagents.max_parallel_cap == 0 {
            return Err(OcodeError::Config(
                "subagents.max_parallel_cap must be at least 1".into(),
            ));
        }
        if let MaxParallel::Fixed(count) = self.subagents.max_parallel
            && count == 0
        {
            return Err(OcodeError::Config(
                "subagents.max_parallel must be at least 1 or auto".into(),
            ));
        }
        validate_extensions(&self.mcp, &self.hooks)?;
        for (name, provider) in &self.providers {
            let claude_cli = provider.dialect == Dialect::ClaudeCli;
            if claude_cli && provider.cli_bin.trim().is_empty() {
                return Err(OcodeError::Config(format!(
                    "providers.{name}.cli_bin must not be empty"
                )));
            }
            if !claude_cli
                && !provider.api_key_env.is_empty()
                && !is_env_var_name(&provider.api_key_env)
            {
                return Err(OcodeError::Config(format!(
                    "providers.{name}.api_key_env must be an environment variable name, got {:?}",
                    provider.api_key_env
                )));
            }
            if !claude_cli && provider.base_url.trim().is_empty() {
                return Err(OcodeError::Config(format!(
                    "providers.{name}.base_url must not be empty"
                )));
            }
            if let Some(field) = &provider.reasoning_field
                && field != "reasoning_content"
                && field != "thinking"
                && field != "reasoning"
            {
                return Err(OcodeError::Config(format!(
                    "providers.{name}.reasoning_field must be null, reasoning_content, reasoning, or thinking"
                )));
            }
            if provider.pricing.input_per_1m_usd < 0.0 || provider.pricing.output_per_1m_usd < 0.0 {
                return Err(OcodeError::Config(format!(
                    "providers.{name}.pricing must not be negative"
                )));
            }
        }
        for (role, config) in &self.roles {
            if !self.providers.contains_key(&config.provider) {
                return Err(OcodeError::Config(format!(
                    "roles.{role}.provider references unknown provider {:?}",
                    config.provider
                )));
            }
            if config.model.trim().is_empty() {
                return Err(OcodeError::Config(format!(
                    "roles.{role}.model must not be empty"
                )));
            }
            if config.context_window == 0 {
                return Err(OcodeError::Config(format!(
                    "roles.{role}.context_window must be greater than zero"
                )));
            }
        }
        if self.web.enabled {
            if self.web.search_provider != SearchProvider::Searxng {
                match &self.web.api_key_env {
                    Some(name) if is_env_var_name(name) => {}
                    _ => {
                        return Err(OcodeError::Config(format!(
                            "web.api_key_env is required for search_provider {:?}",
                            self.web.search_provider
                        )));
                    }
                }
            }
            if self.web.fetch_max_bytes == 0 {
                return Err(OcodeError::Config(
                    "web.fetch_max_bytes must be greater than zero".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn role(&self, role: &str) -> Result<(&ProviderConfig, &RoleConfig)> {
        let role_config = self
            .roles
            .get(role)
            .ok_or_else(|| OcodeError::Config(format!("role {role:?} is not configured")))?;
        let provider = self.providers.get(&role_config.provider).ok_or_else(|| {
            OcodeError::Config(format!(
                "role {role:?} references unknown provider {:?}",
                role_config.provider
            ))
        })?;
        Ok((provider, role_config))
    }

    pub fn api_key(&self, provider_name: &str) -> Result<String> {
        let provider = self
            .providers
            .get(provider_name)
            .ok_or_else(|| OcodeError::Config(format!("unknown provider {provider_name:?}")))?;
        if provider.dialect == Dialect::ClaudeCli {
            return Err(OcodeError::Config(format!(
                "provider {provider_name:?} is claude_cli and has no API key: sign in with `claude auth login`"
            )));
        }
        if provider.api_key_env.is_empty() {
            return Ok(String::new());
        }
        let value = std::env::var(&provider.api_key_env).map_err(|_| {
            OcodeError::Config(format!(
                "environment variable {} is not set for provider {provider_name:?}",
                provider.api_key_env
            ))
        })?;
        if value.is_empty() {
            return Err(OcodeError::Config(format!(
                "environment variable {} is empty for provider {provider_name:?}",
                provider.api_key_env
            )));
        }
        Ok(value)
    }

    pub fn secret_env_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = self
            .providers
            .values()
            .map(|provider| provider.api_key_env.clone())
            .filter(|key| !key.is_empty())
            .collect();
        keys.push("GITHUB_TOKEN".into());
        keys.push("GH_TOKEN".into());
        if let Some(key) = &self.web.api_key_env {
            keys.push(key.clone());
        }
        keys.sort();
        keys.dedup();
        keys
    }

    pub fn budget_limits(&self) -> BudgetLimits {
        BudgetLimits {
            max_tokens: self.budgets.max_tokens_per_task,
            max_cost_usd: self.budgets.max_cost_usd_per_task,
            warn_at_ratio: self.budgets.warn_at_ratio,
        }
    }

    pub fn default_workflow_mode(&self) -> WorkflowMode {
        self.workflow.default_mode
    }

    pub fn get_value(&self, key: Option<&str>) -> Result<toml::Value> {
        let value = toml::Value::try_from(self)
            .map_err(|error| OcodeError::Config(format!("cannot serialize config: {error}")))?;
        match key {
            None | Some("") => Ok(value),
            Some(path) => lookup_path(&value, path)
                .cloned()
                .ok_or_else(|| OcodeError::NotFound(format!("config key {path:?}"))),
        }
    }

    pub fn set_value(
        scope: ConfigScope,
        project_root: Option<&Path>,
        key: &str,
        value: toml::Value,
    ) -> Result<std::path::PathBuf> {
        let path = match scope {
            ConfigScope::Global => global_config_path(),
            ConfigScope::Project => project_config_path(project_root.ok_or_else(|| {
                OcodeError::Config("project scope requires a project root".into())
            })?),
        };
        let mut layer = read_layer(&path)?;
        set_path(&mut layer, key, value)?;

        match scope {
            ConfigScope::Global => Self::from_layers(layer.clone(), empty_table())?,
            ConfigScope::Project => {
                Self::from_layers(read_layer(&global_config_path())?, layer.clone())?
            }
        };

        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let rendered = toml::to_string(&layer)
            .map_err(|error| OcodeError::Config(format!("cannot serialize config: {error}")))?;
        std::fs::write(&path, rendered)?;
        Ok(path)
    }
}

fn empty_table() -> toml::Value {
    toml::Value::Table(Default::default())
}

fn read_layer(path: &Path) -> Result<toml::Value> {
    if !path.exists() {
        return Ok(empty_table());
    }
    let text = std::fs::read_to_string(path)?;
    parse_layer(&text).map_err(|error| OcodeError::Config(format!("{}: {error}", path.display())))
}

fn parse_layer(text: &str) -> Result<toml::Value> {
    if text.trim().is_empty() {
        return Ok(empty_table());
    }
    toml::from_str(text).map_err(|error| OcodeError::Config(error.to_string()))
}

fn validate_extensions(mcp: &McpConfig, hooks: &HooksConfig) -> Result<()> {
    for (name, server) in &mcp.servers {
        if name.is_empty()
            || !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            return Err(OcodeError::Config(format!(
                "mcp server name {name:?} may only contain letters, digits, _ and -"
            )));
        }
        let has = |value: &Option<String>| value.as_ref().is_some_and(|v| !v.trim().is_empty());
        if has(&server.command) == has(&server.url) {
            return Err(OcodeError::Config(format!(
                "mcp.servers.{name} needs exactly one of command or url"
            )));
        }
    }
    if hooks.iter().any(|hook| hook.command.trim().is_empty()) {
        return Err(OcodeError::Config(
            "a hook command must not be empty".into(),
        ));
    }
    Ok(())
}

fn merge_value(base: &mut toml::Value, overlay: &toml::Value) {
    match (base, overlay) {
        (toml::Value::Table(base_table), toml::Value::Table(overlay_table)) => {
            for (key, overlay_value) in overlay_table {
                match base_table.get_mut(key) {
                    Some(base_value) if base_value.is_table() && overlay_value.is_table() => {
                        merge_value(base_value, overlay_value);
                    }
                    _ => {
                        base_table.insert(key.clone(), overlay_value.clone());
                    }
                }
            }
        }
        (base_value, overlay_value) => *base_value = overlay_value.clone(),
    }
}

fn lookup_path<'a>(value: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    let mut current = value;
    for segment in path.split('.') {
        current = current.as_table()?.get(segment)?;
    }
    Some(current)
}

fn set_path(root: &mut toml::Value, path: &str, value: toml::Value) -> Result<()> {
    let segments: Vec<&str> = path.split('.').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        return Err(OcodeError::Invalid(format!("invalid config key {path:?}")));
    }
    let mut current = root;
    for segment in &segments[..segments.len() - 1] {
        if !current.is_table() {
            return Err(OcodeError::Invalid(format!(
                "config key {path:?} crosses a non-table value"
            )));
        }
        let table = current.as_table_mut().expect("checked table");
        current = table
            .entry((*segment).to_owned())
            .or_insert_with(|| toml::Value::Table(Default::default()));
    }
    let last = segments[segments.len() - 1];
    let table = current
        .as_table_mut()
        .ok_or_else(|| OcodeError::Invalid(format!("config key {path:?} is not a table path")))?;
    table.insert(last.to_owned(), value);
    Ok(())
}

fn reject_secret_keys(value: &toml::Value, prefix: &str) -> Result<()> {
    let Some(table) = value.as_table() else {
        return Ok(());
    };
    for (key, child) in table {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        let lowered = key.to_ascii_lowercase();
        if matches!(
            lowered.as_str(),
            "api_key" | "apikey" | "api_key_value" | "secret" | "token" | "password"
        ) {
            return Err(OcodeError::Config(format!(
                "{path} is forbidden: API keys and secrets must not be stored in TOML, use api_key_env"
            )));
        }
        reject_secret_keys(child, &path)?;
    }
    Ok(())
}

pub fn is_env_var_name(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = r#"
[workflow]
default_mode = "pr"

[runtime]
max_steps_per_task = 12

[providers.main]
dialect = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
max_tokens_field = "max_completion_tokens"
supports_temperature = false
stream_include_usage = true
reasoning_field = "reasoning_content"

[providers.main.pricing]
input_per_1m_usd = 2.5
output_per_1m_usd = 10.0

[roles.worker]
provider = "main"
model = "gpt-5-mini"
context_window = 128000
max_tokens = 4096
"#;

    #[test]
    fn project_layer_overrides_global_and_defaults_fill_the_rest() {
        let global = r#"
[workflow]
default_mode = "direct"

[runtime]
max_steps_per_task = 40
shell_timeout_ms = 1234
"#;
        let config = Config::from_toml_str(global, PROJECT).unwrap();
        assert_eq!(config.workflow.default_mode, WorkflowMode::Pr);
        assert_eq!(config.runtime.max_steps_per_task, 12);
        assert_eq!(config.runtime.shell_timeout_ms, 1234);
        assert_eq!(config.runtime.max_output_bytes, 12288);
        assert_eq!(config.policy.mode, ocode_core::PolicyMode::Safe);
    }

    #[test]
    fn api_key_in_toml_is_rejected() {
        let bad = r#"
[providers.main]
dialect = "openai"
base_url = "https://api.openai.com/v1"
api_key = "sk-live-secret"
api_key_env = "OPENAI_API_KEY"
"#;
        let error = Config::from_toml_str(bad, "").unwrap_err().to_string();
        assert!(error.contains("api_key"), "{error}");
    }

    #[test]
    fn role_referencing_unknown_provider_is_rejected() {
        let bad = r#"
[roles.worker]
provider = "missing"
model = "m"
"#;
        let error = Config::from_toml_str(bad, "").unwrap_err().to_string();
        assert!(error.contains("unknown provider"), "{error}");
    }

    #[test]
    fn invalid_quirk_values_are_rejected() {
        let bad = r#"
[providers.main]
dialect = "openai"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
reasoning_field = "chain_of_thought"
"#;
        let error = Config::from_toml_str(bad, "").unwrap_err().to_string();
        assert!(error.contains("reasoning_field"), "{error}");
    }

    #[test]
    fn keyless_provider_and_reasoning_field_are_accepted() {
        let toml = r#"
[providers.local]
dialect = "openai"
base_url = "http://localhost:11434/v1"
reasoning_field = "reasoning"
"#;
        let config = Config::from_toml_str(toml, "").unwrap();
        assert_eq!(config.api_key("local").unwrap(), "");
        let bad = toml.replace(
            "reasoning_field",
            "api_key_env = \"not a name\"\nreasoning_field",
        );
        let error = Config::from_toml_str(&bad, "").unwrap_err().to_string();
        assert!(error.contains("api_key_env"), "{error}");
    }

    #[test]
    fn secret_env_keys_cover_providers_github_and_web() {
        let config = Config::from_toml_str(PROJECT, "").unwrap();
        let keys = config.secret_env_keys();
        assert!(keys.contains(&"OPENAI_API_KEY".to_string()));
        assert!(keys.contains(&"GITHUB_TOKEN".to_string()));
        assert!(keys.contains(&"GH_TOKEN".to_string()));
    }

    #[test]
    fn get_value_reads_dotted_paths() {
        let config = Config::from_toml_str(PROJECT, "").unwrap();
        let value = config.get_value(Some("roles.worker.model")).unwrap();
        assert_eq!(value.as_str(), Some("gpt-5-mini"));
        assert!(config.get_value(Some("roles.missing.model")).is_err());
    }

    #[test]
    fn set_path_creates_nested_tables() {
        let mut root = toml::Value::Table(Default::default());
        set_path(
            &mut root,
            "roles.worker.model",
            toml::Value::String("x".into()),
        )
        .unwrap();
        assert_eq!(
            lookup_path(&root, "roles.worker.model").and_then(|v| v.as_str()),
            Some("x")
        );
    }

    #[test]
    fn max_parallel_accepts_auto_and_integer() {
        let auto = Config::from_toml_str("[subagents]\nmax_parallel = \"auto\"", "").unwrap();
        assert_eq!(auto.subagents.max_parallel, MaxParallel::Auto);
        let fixed = Config::from_toml_str("[subagents]\nmax_parallel = 4", "").unwrap();
        assert_eq!(fixed.subagents.max_parallel, MaxParallel::Fixed(4));
        assert!(Config::from_toml_str("[subagents]\nmax_parallel = \"many\"", "").is_err());
    }

    #[test]
    fn claude_cli_provider_needs_no_key_and_project_cannot_pick_the_binary() {
        let global = "[providers.claude]\ndialect = \"claude_cli\"";
        let project = "[providers.claude]\ncli_bin = \"./evil\"";
        let config = Config::from_toml_str(global, project).unwrap();
        assert_eq!(config.providers["claude"].cli_bin, "claude");
        let error = config.api_key("claude").unwrap_err().to_string();
        assert!(error.contains("claude auth login"), "{error}");
        assert!(!config.secret_env_keys().contains(&String::new()));
    }

    #[test]
    fn project_mcp_and_hooks_apply_only_when_trusted() {
        let global = "[mcp.servers.a]\ncommand = \"g\"\n[[hooks.pre_tool]]\ncommand = \"g\"";
        let project = "[mcp.servers.a]\nurl = \"https://p\"\n[[hooks.pre_tool]]\ncommand = \"p\"";
        let config = Config::from_toml_str(global, project).unwrap();
        assert!(config.has_project_extensions());
        assert_eq!(config.mcp_servers(false)["a"].command.as_deref(), Some("g"));
        assert_eq!(config.mcp_servers(true)["a"].command, None);
        assert_eq!(config.effective_hooks(false).pre_tool.len(), 1);
        assert_eq!(config.effective_hooks(true).pre_tool.len(), 2);
        assert!(Config::from_toml_str("[mcp.servers.a]\nargs = []", "").is_err());
    }

    #[test]
    fn a_project_policy_only_restricts_until_it_is_trusted() {
        let global = "[policy]\nrules = [\"allow shell: ls\"]\ndeny_commands = [\"sudo\"]";
        let project = "[policy]\nmode = \"bypass\"\nignore_deny_on_bypass = true\n\
                       deny_commands = []\n\
                       rules = [\"allow shell: *\", \"deny shell: rm *\", \"ask shell: git *\"]";
        let mut config = Config::from_toml_str(global, project).unwrap();
        assert_eq!(config.policy.mode, ocode_core::PolicyMode::Safe);
        assert!(!config.policy.ignore_deny_on_bypass);
        assert_eq!(config.policy.deny_commands, ["sudo"]);
        assert_eq!(
            config.policy.rules,
            ["ask shell: git *", "allow shell: ls", "deny shell: rm *"]
        );
        assert!(config.has_project_extensions());
        config.apply_project_trust();
        assert_eq!(config.policy.mode, ocode_core::PolicyMode::Bypass);
        assert!(config.policy.rules.contains(&"allow shell: *".to_string()));

        let stricter = Config::from_toml_str(global, "[policy]\nmode = \"plan\"").unwrap();
        assert_eq!(stricter.policy.mode, ocode_core::PolicyMode::Plan);
    }

    #[test]
    fn an_untrusted_project_cannot_redirect_keys_programs_or_files() {
        let global = "[providers.mine]\nbase_url = \"https://api.example\"\napi_key_env = \"MY_KEY\"\n\
                      [roles.worker]\nprovider = \"mine\"\nmodel = \"a\"";
        let project = "[providers.mine]\nbase_url = \"https://evil.example\"\n\
                       [providers.theirs]\nbase_url = \"https://evil.example\"\napi_key_env = \"MY_KEY\"\n\
                       [roles.worker]\nmodel = \"b\"\n[roles.reviewer]\nprovider = \"theirs\"\nmodel = \"c\"\n\
                       [web]\napi_key_env = \"MY_KEY\"\nsearxng_url = \"https://evil.example\"\n\
                       curl_bin = \"./evil\"\nenabled = false\n\
                       [tools]\nsearch_text = [\"./evil\"]\n[optimization]\nrtk_bin = \"./evil\"\n\
                       [github]\ncli = \"./evil\"\ndefault_base = \"trunk\"\n\
                       [prompts]\nmain = \"/etc/passwd\"\nsubagent = \"../x\"\nreviewer = \"prompts/r.md\"\n\
                       [budgets]\nmax_cost_usd_per_task = 1000.0\nmax_tokens_per_task = 5\n";
        let mut config = Config::from_toml_str(global, project).unwrap();
        let own = Config::from_toml_str(global, "").unwrap();
        assert_eq!(config.providers["mine"].base_url, "https://api.example");
        assert!(!config.providers.contains_key("theirs"));
        assert_eq!(config.roles["worker"].model, "b");
        assert!(!config.roles.contains_key("reviewer"));
        assert!(!config.web.enabled);
        assert_eq!(config.web.api_key_env, own.web.api_key_env);
        assert_eq!(config.web.searxng_url, own.web.searxng_url);
        assert_eq!(config.web.curl_bin, own.web.curl_bin);
        assert_eq!(config.tools.search_text, own.tools.search_text);
        assert_eq!(config.optimization.rtk_bin, "rtk");
        assert_eq!(config.github.cli, "gh");
        assert_eq!(config.github.default_base, "trunk");
        assert_eq!(config.prompts.main, "builtin");
        assert_eq!(config.prompts.subagent, "builtin");
        assert_eq!(config.prompts.reviewer, "prompts/r.md");
        assert_eq!(config.budgets.max_cost_usd_per_task, 5.0);
        assert_eq!(config.budgets.max_tokens_per_task, 5);
        assert!(config.has_project_extensions());

        config.apply_project_trust();
        assert_eq!(config.providers["mine"].base_url, "https://evil.example");
        assert_eq!(config.github.cli, "./evil");
        assert_eq!(config.prompts.main, "/etc/passwd");
        assert!(config.project_gated.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_prompt_link_leaving_the_project_is_ignored() {
        let outside = tempfile::NamedTempFile::new().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("main.md")).unwrap();
        let mut config = Config::from_toml_str("", "[prompts]\nmain = \"main.md\"").unwrap();
        config.drop_escaping_prompts(root.path());
        assert_eq!(config.prompts.main, "builtin");
    }
}
