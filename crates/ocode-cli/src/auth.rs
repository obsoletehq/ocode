//! `ocode auth` and `ocode init`. Neither ever reads, stores or prints a credential.

use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};

use ocode_claude::{ClaudeAuthStatus, ClaudeCli};
use ocode_config::{Config, ConfigScope, Dialect, ProviderConfig, global_config_path};
use ocode_core::OcodeError;
use ocode_llm::presets;
use serde_json::json;

use crate::Failure;
use crate::args::{AuthAction, InitArgs};
use crate::setup::find_program;
use crate::ui::one_line;

/// The `claude` binary of the configured claude provider. Project files cannot set it.
fn claude_bin(config: &Config) -> String {
    config
        .providers
        .values()
        .find(|provider| provider.dialect == Dialect::ClaudeCli)
        .map_or_else(|| "claude".to_owned(), |provider| provider.cli_bin.clone())
}

pub fn describe_claude(status: &ClaudeAuthStatus) -> String {
    if !status.installed {
        return "not installed (install Claude Code to use your Claude plan)".to_owned();
    }
    let version = status
        .version
        .as_deref()
        .map_or_else(String::new, |v| format!(" {}", one_line(v)));
    if !status.logged_in {
        return format!("installed{version}, not signed in (run `ocode auth login claude`)");
    }
    let detail: Vec<String> = [&status.plan, &status.email]
        .into_iter()
        .flatten()
        .map(|value| one_line(value))
        .collect();
    format!("signed in{version} {}", detail.join(" "))
        .trim_end()
        .to_owned()
}

pub async fn auth(action: AuthAction, config: &Config) -> Result<(), Failure> {
    let cli = ClaudeCli::new(claude_bin(config));
    match action {
        AuthAction::Status { json } => {
            let claude = cli.auth_status().await;
            let keys: BTreeMap<&str, (&str, bool)> = config
                .providers
                .iter()
                .filter(|(_, provider)| !provider.api_key_env.is_empty())
                .map(|(name, provider)| {
                    let set = std::env::var_os(&provider.api_key_env)
                        .is_some_and(|value| !value.is_empty());
                    (name.as_str(), (provider.api_key_env.as_str(), set))
                })
                .collect();
            if json {
                let providers: Vec<_> = keys
                    .iter()
                    .map(|(name, (env, set))| json!({"name": name, "api_key_env": env, "set": set}))
                    .collect();
                let claude = match &claude {
                    Ok(status) => serde_json::to_value(status).map_err(OcodeError::from)?,
                    Err(error) => json!({"error": error.to_string()}),
                };
                println!("{}", json!({"claude": claude, "providers": providers}));
                return Ok(());
            }
            match claude {
                Ok(status) => println!("claude plan  {}", describe_claude(&status)),
                Err(error) => println!("claude plan  unknown: {}", one_line(&error.to_string())),
            }
            for (name, (env, set)) in keys {
                let state = if set { "set" } else { "not set" };
                println!("{name}  API key variable {env} is {state}");
            }
            Ok(())
        }
        AuthAction::Login { .. } => login(&cli).await,
    }
}

/// Hands the terminal to `claude auth login`.
pub async fn login(cli: &ClaudeCli) -> Result<(), Failure> {
    if find_program(cli.bin()).is_none() {
        return Err(Failure::config(format!(
            "`{}` is not installed. Install Claude Code first, then run `ocode auth login claude`.",
            cli.bin()
        )));
    }
    let status = cli.spawn_login()?.wait().await.map_err(OcodeError::from)?;
    if status.success() {
        Ok(())
    } else {
        Err(Failure::general(format!(
            "claude auth login exited with {status}"
        )))
    }
}

/// A provider `init` can set up.
struct Choice {
    name: &'static str,
    label: &'static str,
    model: &'static str,
    config: ProviderConfig,
}

/// The Claude plan, every known service that takes a key, and a free-form endpoint.
fn choices() -> Vec<Choice> {
    let model = |name: &str| match name {
        "claude" => "sonnet",
        "anthropic" => "claude-sonnet-5-6",
        "openai" => "gpt-5",
        "openrouter" => "anthropic/claude-sonnet-5-6",
        _ => "",
    };
    let mut choices = vec![Choice {
        name: "claude",
        label: "Claude plan",
        model: model("claude"),
        config: ProviderConfig {
            dialect: Dialect::ClaudeCli,
            ..ProviderConfig::default()
        },
    }];
    // The config rejects a provider without a key variable, which rules out local servers.
    choices.extend(
        presets()
            .into_iter()
            .filter(|preset| !preset.config.api_key_env.is_empty())
            .map(|preset| Choice {
                name: preset.name,
                label: preset.label,
                model: model(preset.name),
                config: preset.config,
            }),
    );
    choices.push(Choice {
        name: "custom",
        label: "Other OpenAI-compatible endpoint",
        model: "",
        config: ProviderConfig {
            stream_include_usage: true,
            ..ProviderConfig::default()
        },
    });
    choices
}

fn ask(input: &mut dyn BufRead, label: &str, default: &str) -> Result<String, Failure> {
    let hint = if default.is_empty() {
        String::new()
    } else {
        format!(" [{default}]")
    };
    print!("{label}{hint}: ");
    std::io::stdout().flush().map_err(OcodeError::from)?;
    let mut line = String::new();
    if input.read_line(&mut line).map_err(OcodeError::from)? == 0 {
        return Err(Failure::general("setup cancelled"));
    }
    let line = line.trim();
    Ok(if line.is_empty() { default } else { line }.to_owned())
}

/// The provider and role tables `init` writes, without the settings left at their default.
fn tables(
    name: &str,
    config: &ProviderConfig,
    model: &str,
) -> Result<(toml::Value, toml::Value), Failure> {
    let failed =
        |error: toml::ser::Error| Failure::general(format!("cannot build config: {error}"));
    let defaults = toml::Table::try_from(ProviderConfig::default()).map_err(failed)?;
    let mut provider = toml::Table::try_from(config).map_err(failed)?;
    provider.retain(|key, value| key == "dialect" || defaults.get(key) != Some(value));
    let mut role = toml::Table::new();
    role.insert("provider".into(), name.into());
    role.insert("model".into(), model.into());
    role.insert("max_tokens".into(), 16384.into());
    Ok((provider.into(), role.into()))
}

pub fn init(args: InitArgs, config: &Config) -> Result<(), Failure> {
    let interactive = std::io::stdin().is_terminal();
    let mut input = std::io::stdin().lock();
    if config.roles.contains_key("worker") && !args.force {
        return Err(Failure::config(format!(
            "a model is already configured in {}. Use --force to replace it.",
            global_config_path().display()
        )));
    }
    let mut choices = choices();
    let names: Vec<&str> = choices.iter().map(|choice| choice.name).collect();
    let index = match &args.provider {
        Some(name) => names
            .iter()
            .position(|known| known == name)
            .ok_or_else(|| {
                Failure::config(format!(
                    "unknown provider {name:?}; choose one of {}",
                    names.join(", ")
                ))
            })?,
        None if interactive => {
            let claude = find_program(&claude_bin(config)).is_some();
            println!("Which model provider?");
            for (number, choice) in choices.iter().enumerate() {
                let note = match (choice.name, claude) {
                    ("claude", true) => " (uses the installed `claude`, no API key)",
                    ("claude", false) => " (needs Claude Code, which is not installed)",
                    _ => "",
                };
                println!("  {}) {}{note}", number + 1, choice.label);
            }
            let default = if claude { "1" } else { "2" };
            let answer = ask(&mut input, "Number", default)?;
            answer
                .parse::<usize>()
                .ok()
                .and_then(|number| number.checked_sub(1))
                .filter(|index| *index < choices.len())
                .ok_or_else(|| Failure::general("no such choice"))?
        }
        None => {
            return Err(Failure::config(format!(
                "no terminal: pass --provider {}",
                names.join("|")
            )));
        }
    };
    let mut choice = choices.swap_remove(index);
    let mut pick = |given: Option<String>, label: &str, default: &str| match given {
        Some(value) => Ok(value),
        None if interactive => ask(&mut input, label, default),
        None => Ok(default.to_owned()),
    };
    let model = pick(args.model, "Model", choice.model)?;
    if choice.config.dialect != Dialect::ClaudeCli {
        if let Some(url) = args.base_url {
            choice.config.base_url = url;
        } else if choice.name == "custom" {
            choice.config.base_url = pick(None, "Base URL", "")?;
        }
        let key_env = pick(
            args.key_env,
            "Environment variable holding the API key (not the key itself)",
            &choice.config.api_key_env,
        )?;
        // Echoing a rejected value could print a key that was pasted by mistake.
        if !ocode_config::is_env_var_name(&key_env) {
            return Err(Failure::config(
                "that is not an environment variable name; ocode never stores a key",
            ));
        }
        choice.config.api_key_env = key_env;
    }
    if model.is_empty() {
        return Err(Failure::config("a model name is required (--model)"));
    }
    let (provider, role) = tables(choice.name, &choice.config, &model)?;
    let mut path = Config::set_value(
        ConfigScope::Global,
        None,
        &format!("providers.{}", choice.name),
        provider,
    )?;
    for name in ["coordinator", "worker", "reviewer", "extractor", "subagent"] {
        path = Config::set_value(
            ConfigScope::Global,
            None,
            &format!("roles.{name}"),
            role.clone(),
        )?;
    }
    println!("wrote {}", path.display());
    let key_env = &choice.config.api_key_env;
    if choice.config.dialect == Dialect::ClaudeCli {
        println!("Sign in with `ocode auth login claude` if you have not yet, then run `ocode`.");
    } else if std::env::var_os(key_env).is_none() {
        println!("Now `export {key_env}=…` in your shell, then run `ocode`.");
    } else {
        println!("Run `ocode` to start.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_choice_writes_a_valid_config() {
        let choices = choices();
        assert!(choices.iter().any(|choice| choice.name == "gemini"));
        for mut choice in choices {
            if choice.name == "custom" {
                choice.config.base_url = "https://example.test/v1".into();
                choice.config.api_key_env = "SOME_KEY".into();
            }
            let (provider, role) = tables(choice.name, &choice.config, "m").unwrap();
            let mut providers = toml::Table::new();
            providers.insert(choice.name.into(), provider);
            let mut roles = toml::Table::new();
            roles.insert("worker".into(), role);
            let mut root = toml::Table::new();
            root.insert("providers".into(), providers.into());
            root.insert("roles".into(), roles.into());
            let config = Config::from_value(root.into())
                .unwrap_or_else(|error| panic!("{}: {error}", choice.name));
            assert_eq!(config.providers[choice.name].dialect, choice.config.dialect);
        }
    }

    #[test]
    fn claude_states_are_described() {
        let mut status = ClaudeAuthStatus::default();
        assert!(describe_claude(&status).starts_with("not installed"));
        status.installed = true;
        assert!(describe_claude(&status).contains("ocode auth login claude"));
        status.logged_in = true;
        status.plan = Some("max\x1b[2J".into());
        assert_eq!(describe_claude(&status), "signed in max[2J");
    }
}
