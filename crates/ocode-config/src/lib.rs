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

use std::path::Path;

pub use ocode_core::Pricing;
use ocode_core::{BudgetLimits, OcodeError, PolicyMode, Result, WorkflowMode};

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
            config.apply_project_policy();
        }
        Ok(config)
    }

    /// Lets the project's `[policy]` relax the global one. Only for a trusted project.
    pub fn apply_project_policy(&mut self) {
        if let Some(policy) = &self.trusted_policy {
            self.policy = policy.clone();
        }
    }

    pub fn from_toml_str(global: &str, project: &str) -> Result<Self> {
        Self::from_layers(parse_layer(global)?, parse_layer(project)?)
    }

    /// Merges the project layer over the global one. MCP servers and hooks of the project stay
    /// apart so they can be gated on trust, and a project cannot choose the `claude` binary.
    fn from_layers(mut global: toml::Value, mut project: toml::Value) -> Result<Self> {
        reject_secret_keys(&project, "")?;
        let (mut mcp, mut hooks, mut policy) = (None, None, None);
        let global_policy = Self::from_value(global.clone())?.policy;
        if let Some(table) = project.as_table_mut() {
            policy = table.get("policy").cloned();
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
        merge_value(&mut global, &project);
        let mut config = Self::from_value(global)?;
        if let Some(policy) = policy {
            let merged = std::mem::take(&mut config.policy);
            config.policy = restrict_policy(&global_policy, &merged, &policy);
            config.trusted_policy = Some(merged);
            config.project_policy = Some(policy);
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
            if !claude_cli && !is_env_var_name(&provider.api_key_env) {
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
            {
                return Err(OcodeError::Config(format!(
                    "providers.{name}.reasoning_field must be null, reasoning_content, or thinking"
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
    fn secret_env_keys_cover_providers_github_and_web() {
        let config = Config::from_toml_str("", PROJECT).unwrap();
        let keys = config.secret_env_keys();
        assert!(keys.contains(&"OPENAI_API_KEY".to_string()));
        assert!(keys.contains(&"GITHUB_TOKEN".to_string()));
        assert!(keys.contains(&"GH_TOKEN".to_string()));
    }

    #[test]
    fn get_value_reads_dotted_paths() {
        let config = Config::from_toml_str("", PROJECT).unwrap();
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
        config.apply_project_policy();
        assert_eq!(config.policy.mode, ocode_core::PolicyMode::Bypass);
        assert!(config.policy.rules.contains(&"allow shell: *".to_string()));

        let stricter = Config::from_toml_str(global, "[policy]\nmode = \"plan\"").unwrap();
        assert_eq!(stricter.policy.mode, ocode_core::PolicyMode::Plan);
    }
}
