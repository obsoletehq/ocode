//! The model picker: configured roles plus what each provider offers.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ocode_config::{Config, Dialect, ProviderConfig};
use serde::Serialize;
use serde_json::Value;

use crate::hub::chat_role;
use crate::util::lock;

const CACHE_TTL: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LISTING_BYTES: usize = 2 * 1024 * 1024;
const CLAUDE_ALIASES: [&str; 3] = ["opus", "sonnet", "haiku"];

type Listing = Result<Vec<String>, String>;

#[derive(Debug, Serialize)]
pub(crate) struct RoleModel {
    pub role: String,
    pub provider: String,
    pub model: String,
    pub effort: Option<ocode_core::Effort>,
    pub context_window: u32,
}

#[derive(Debug, Serialize)]
pub(crate) struct ProviderModels {
    pub name: String,
    pub dialect: Dialect,
    /// The key variable is set, or no key is needed.
    pub ready: bool,
    pub models: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Models {
    pub default_role: &'static str,
    pub roles: Vec<RoleModel>,
    pub providers: Vec<ProviderModels>,
}

#[derive(Default)]
pub(crate) struct ModelCache {
    entries: Mutex<HashMap<String, (Instant, Listing)>>,
}

impl ModelCache {
    pub async fn list(&self, config: &Config) -> Models {
        let providers = config.providers.iter().map(|(name, provider)| async move {
            let configured = config
                .roles
                .values()
                .filter(|role| &role.provider == name)
                .map(|role| role.model.clone());
            let (ready, listing) = if provider.dialect == Dialect::ClaudeCli {
                let aliases = CLAUDE_ALIASES.iter().map(|&alias| alias.to_owned());
                (true, Ok(aliases.collect()))
            } else {
                match config.api_key(name) {
                    Ok(key) => (true, self.fetch(provider, &key).await),
                    Err(error) => (false, Err(error.to_string())),
                }
            };
            let (mut models, error) = match listing {
                Ok(models) => (models, None),
                Err(error) => (Vec::new(), Some(error)),
            };
            // A configured model stays pickable even if the listing lacks it.
            for model in configured {
                if !models.contains(&model) {
                    models.push(model);
                }
            }
            ProviderModels {
                name: name.clone(),
                dialect: provider.dialect,
                ready,
                models,
                error,
            }
        });
        Models {
            default_role: chat_role(config),
            roles: config
                .roles
                .iter()
                .map(|(name, role)| RoleModel {
                    role: name.clone(),
                    provider: role.provider.clone(),
                    model: role.model.clone(),
                    effort: role.effort,
                    context_window: role.context_window,
                })
                .collect(),
            providers: futures_util::future::join_all(providers).await,
        }
    }

    async fn fetch(&self, provider: &ProviderConfig, key: &str) -> Listing {
        let base = provider.base_url.trim_end_matches('/');
        let cache_key = format!("{:?} {base} {}", provider.dialect, provider.api_key_env);
        if let Some((at, listing)) = lock(&self.entries).get(&cache_key)
            && at.elapsed() < CACHE_TTL
        {
            return listing.clone();
        }
        let listing = request(provider, base, key).await;
        lock(&self.entries).insert(cache_key, (Instant::now(), listing.clone()));
        listing
    }
}

async fn request(provider: &ProviderConfig, base: &str, key: &str) -> Listing {
    // Errors must not carry the URL: it may hold credentials.
    let failed = |error: reqwest::Error| format!("model listing failed: {}", error.without_url());
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(failed)?;
    let mut request = client.get(format!("{base}/models"));
    request = match provider.dialect {
        Dialect::Anthropic => request.header("x-api-key", key).header(
            "anthropic-version",
            provider.anthropic_version.as_deref().unwrap_or("2023-06-01"),
        ),
        _ => request.bearer_auth(key),
    };
    let mut response = request.send().await.map_err(failed)?;
    if !response.status().is_success() {
        return Err(format!("model listing failed: HTTP {}", response.status()));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_LISTING_BYTES {
            return Err("model listing is too large".into());
        }
    }
    let value: Value =
        serde_json::from_slice(&body).map_err(|_| "model listing is not JSON".to_owned())?;
    let data = value["data"]
        .as_array()
        .ok_or_else(|| "model listing has no data array".to_owned())?;
    let mut models: Vec<String> = data
        .iter()
        .filter_map(|model| model["id"].as_str().map(str::to_owned))
        .collect();
    models.sort();
    models.dedup();
    Ok(models)
}
