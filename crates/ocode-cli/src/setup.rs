//! Loading the configuration of a session and explaining what is missing.

use std::path::{Path, PathBuf};

use ocode_config::{Config, Dialect, ProviderConfig};
use ocode_core::PolicyMode;

use crate::Failure;
use crate::args::SessionFlags;

pub const NO_PROVIDER: &str = "no model is configured yet.

  Run `ocode init` to choose a provider:
    Claude plan  install Claude Code, run `claude auth login`, then `ocode init --provider claude`
    API key      `export ANTHROPIC_API_KEY=…` (or OPENAI_API_KEY, …), then `ocode init`

  `ocode auth status` shows what is already available.";

pub const BYPASS_WARNING: &str =
    "warning: bypass mode, ocode will run every command and edit without asking";

/// The role a chat turn uses.
pub fn active_role(config: &Config) -> &'static str {
    if config.roles.contains_key("worker") || !config.roles.contains_key("coordinator") {
        "worker"
    } else {
        "coordinator"
    }
}

/// Splits `provider/model`; a bare model keeps the current provider.
pub fn split_model<'a>(config: &'a Config, value: &'a str) -> Option<(&'a str, &'a str)> {
    let current = config
        .roles
        .get(active_role(config))
        .map(|role| role.provider.as_str());
    match value.split_once('/') {
        Some((provider, model))
            if config.providers.contains_key(provider) || provider == "claude" =>
        {
            Some((provider, model))
        }
        // Model ids such as `vendor/name` belong to the current provider.
        _ => current.map(|provider| (provider, value)),
    }
}

pub fn apply_flags(config: &mut Config, flags: &SessionFlags) -> Result<(), Failure> {
    if flags.bypass {
        config.policy.mode = PolicyMode::Bypass;
    } else if let Some(mode) = flags.mode {
        config.policy.mode = mode;
    }
    let name = active_role(config);
    if let Some(value) = &flags.model {
        let (provider, model) = split_model(config, value)
            .ok_or_else(|| Failure::config(format!("--model {value}: expected provider/model")))?;
        let (provider, model) = (provider.to_owned(), model.to_owned());
        if provider == "claude" && !config.providers.contains_key("claude") {
            config.providers.insert(
                provider.clone(),
                ProviderConfig {
                    dialect: Dialect::ClaudeCli,
                    ..ProviderConfig::default()
                },
            );
        }
        let mut role = config.roles.get(name).cloned().unwrap_or_default();
        role.provider = provider;
        role.model = model;
        config.roles.insert(name.to_owned(), role);
    }
    if let Some(effort) = flags.effort
        && let Some(role) = config.roles.get_mut(name)
    {
        role.effort = Some(effort);
    }
    config.validate()?;
    Ok(())
}

/// Fails with instructions when the session's model could not be reached anyway.
pub fn require_provider(config: &Config) -> Result<(), Failure> {
    let Some(role) = config.roles.get(active_role(config)) else {
        return Err(Failure::config(NO_PROVIDER));
    };
    let provider = config
        .providers
        .get(&role.provider)
        .ok_or_else(|| Failure::config(NO_PROVIDER))?;
    if provider.dialect == Dialect::ClaudeCli {
        if find_program(&provider.cli_bin).is_none() {
            return Err(Failure::config(format!(
                "provider {:?} uses your Claude plan through `{}`, which is not installed.\n  \
                 Install Claude Code, run `claude auth login`, or pick another provider with `ocode init`.",
                role.provider, provider.cli_bin
            )));
        }
    } else if !provider.api_key_env.is_empty()
        && std::env::var_os(&provider.api_key_env).is_none_or(|value| value.is_empty())
    {
        return Err(Failure::config(format!(
            "provider {:?} needs the environment variable {}, which is not set.\n  \
             Export it in your shell, or run `ocode init` to choose another provider.",
            role.provider, provider.api_key_env
        )));
    }
    Ok(())
}

pub fn load(project_root: &Path, flags: &SessionFlags) -> Result<Config, Failure> {
    let mut config = Config::load(Some(project_root))?;
    apply_flags(&mut config, flags)?;
    require_provider(&config)?;
    if config.policy.mode == PolicyMode::Bypass {
        eprintln!("{BYPASS_WARNING}");
    }
    Ok(config)
}

pub fn find_program(name: &str) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.components().count() > 1 {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
[providers.router]
base_url = "https://example.test/v1"
api_key_env = "OCODE_UNSET_KEY_FOR_TEST"
[roles.worker]
provider = "router"
model = "a"
"#;

    fn flags(model: &str) -> SessionFlags {
        SessionFlags {
            model: Some(model.to_owned()),
            ..SessionFlags::default()
        }
    }

    #[test]
    fn model_flag_accepts_slashes_and_claude_without_setup() {
        let mut config = Config::from_toml_str(CONFIG, "").unwrap();
        apply_flags(&mut config, &flags("vendor/model-x")).unwrap();
        assert_eq!(config.roles["worker"].provider, "router");
        assert_eq!(config.roles["worker"].model, "vendor/model-x");
        apply_flags(&mut config, &flags("claude/opus")).unwrap();
        assert_eq!(config.roles["worker"].model, "opus");
        assert_eq!(config.providers["claude"].dialect, Dialect::ClaudeCli);
    }

    #[test]
    fn missing_setup_is_explained() {
        let empty = Config::default();
        assert!(
            require_provider(&empty)
                .unwrap_err()
                .message
                .contains("ocode init")
        );
        let config = Config::from_toml_str(CONFIG, "").unwrap();
        let failure = require_provider(&config).unwrap_err();
        assert_eq!(failure.code, crate::EXIT_CONFIG);
        assert!(failure.message.contains("OCODE_UNSET_KEY_FOR_TEST"));
    }
}
