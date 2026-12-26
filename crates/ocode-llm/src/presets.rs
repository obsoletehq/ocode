//! Ready-made provider settings for common services.

use ocode_config::{Dialect, MaxTokensField, ProviderConfig};

#[derive(Debug, Clone)]
pub struct ProviderPreset {
    /// Suggested key under `[providers]`.
    pub name: &'static str,
    pub label: &'static str,
    pub config: ProviderConfig,
}

fn openai_compatible(base_url: &str, api_key_env: &str) -> ProviderConfig {
    ProviderConfig {
        dialect: Dialect::Openai,
        base_url: base_url.into(),
        api_key_env: api_key_env.into(),
        stream_include_usage: true,
        ..ProviderConfig::default()
    }
}

/// Local servers have an empty `api_key_env`: no authorization header is sent.
pub fn presets() -> Vec<ProviderPreset> {
    let preset = |name, label, config| ProviderPreset {
        name,
        label,
        config,
    };
    vec![
        preset(
            "anthropic",
            "Anthropic API",
            ProviderConfig {
                dialect: Dialect::Anthropic,
                base_url: "https://api.anthropic.com/v1".into(),
                api_key_env: "ANTHROPIC_API_KEY".into(),
                supports_prompt_cache: true,
                ..ProviderConfig::default()
            },
        ),
        preset(
            "openai",
            "OpenAI",
            // The API OpenAI recommends; compatible services mostly lack it.
            ProviderConfig {
                dialect: Dialect::OpenaiResponses,
                base_url: "https://api.openai.com/v1".into(),
                api_key_env: "OPENAI_API_KEY".into(),
                supports_temperature: false,
                ..ProviderConfig::default()
            },
        ),
        preset(
            "openrouter",
            "OpenRouter",
            ProviderConfig {
                // Sent back so tool loops keep their reasoning.
                reasoning_field: Some("reasoning".into()),
                ..openai_compatible("https://openrouter.ai/api/v1", "OPENROUTER_API_KEY")
            },
        ),
        preset(
            "gemini",
            "Google Gemini",
            openai_compatible(
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "GEMINI_API_KEY",
            ),
        ),
        preset(
            "deepseek",
            "DeepSeek",
            ProviderConfig {
                reasoning_field: Some("reasoning_content".into()),
                ..openai_compatible("https://api.deepseek.com", "DEEPSEEK_API_KEY")
            },
        ),
        preset(
            "groq",
            "Groq",
            ProviderConfig {
                max_tokens_field: MaxTokensField::MaxCompletionTokens,
                ..openai_compatible("https://api.groq.com/openai/v1", "GROQ_API_KEY")
            },
        ),
        preset(
            "ollama",
            "Ollama (local)",
            openai_compatible("http://localhost:11434/v1", ""),
        ),
        preset(
            "lmstudio",
            "LM Studio (local)",
            openai_compatible("http://localhost:1234/v1", ""),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_cover_the_services_and_only_local_ones_skip_the_key() {
        let presets = presets();
        let names: Vec<_> = presets.iter().map(|preset| preset.name).collect();
        assert_eq!(
            names,
            [
                "anthropic",
                "openai",
                "openrouter",
                "gemini",
                "deepseek",
                "groq",
                "ollama",
                "lmstudio"
            ]
        );
        for preset in presets {
            let responses = preset.config.dialect == Dialect::OpenaiResponses;
            assert_eq!(responses, preset.name == "openai");
            let local = preset.config.base_url.starts_with("http://localhost");
            assert_eq!(
                preset.config.api_key_env.is_empty(),
                local,
                "{}",
                preset.name
            );
            assert!(local || preset.config.base_url.starts_with("https://"));
            assert!(!preset.label.is_empty());
        }
    }
}
