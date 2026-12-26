//! The model picker: configured roles plus what each provider offers.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ocode_config::{Config, Dialect, ProviderConfig};
use ocode_llm::{LlmClient, ModelInfo};
use serde::Serialize;

use crate::hub::chat_role;
use crate::util::lock;

const CACHE_TTL: Duration = Duration::from_secs(60);
const CLAUDE_ALIASES: [&str; 3] = ["opus", "sonnet", "haiku"];

type Listing = Result<Vec<Model>, String>;

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Model {
    pub id: String,
    pub display_name: String,
    pub context_window: Option<u32>,
}

impl Model {
    fn named(id: String) -> Self {
        Self {
            display_name: id.clone(),
            id,
            context_window: None,
        }
    }
}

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
    pub models: Vec<Model>,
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
    pub async fn list(&self, config: &Arc<Config>) -> Models {
        let providers = config.providers.iter().map(|(name, provider)| async move {
            let configured = config
                .roles
                .values()
                .filter(|role| &role.provider == name)
                .map(|role| role.model.clone());
            let (ready, listing) = if provider.dialect == Dialect::ClaudeCli {
                let aliases = CLAUDE_ALIASES
                    .iter()
                    .map(|&alias| Model::named(alias.to_owned()));
                (true, Ok(aliases.collect()))
            } else {
                match config.api_key(name) {
                    Ok(_) => (true, self.fetch(config, name, provider).await),
                    Err(error) => (false, Err(error.to_string())),
                }
            };
            let (mut models, error) = match listing {
                Ok(models) => (models, None),
                Err(error) => (Vec::new(), Some(error)),
            };
            // A configured model stays pickable even if the listing lacks it.
            for model in configured {
                if !models.iter().any(|known| known.id == model) {
                    models.push(Model::named(model));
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

    async fn fetch(&self, config: &Arc<Config>, name: &str, provider: &ProviderConfig) -> Listing {
        let cache_key = format!(
            "{name} {:?} {} {}",
            provider.dialect, provider.base_url, provider.api_key_env
        );
        if let Some((at, listing)) = lock(&self.entries).get(&cache_key)
            && at.elapsed() < CACHE_TTL
        {
            return listing.clone();
        }
        let listing = request(config, name).await;
        lock(&self.entries).insert(cache_key, (Instant::now(), listing.clone()));
        listing
    }
}

async fn request(config: &Arc<Config>, name: &str) -> Listing {
    let client = LlmClient::new(config.clone()).map_err(|error| error.to_string())?;
    let listed = client
        .list_models(name)
        .await
        .map_err(|error| error.to_string())?;
    let mut models: Vec<Model> = listed.into_iter().map(model).collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    Ok(models)
}

fn model(info: ModelInfo) -> Model {
    Model {
        id: info.id,
        display_name: info.display_name,
        context_window: info.context_window,
    }
}
