//! Reads a provider's `/models` listing.

use ocode_config::Dialect;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub context_window: Option<u32>,
}

pub(crate) struct Page {
    pub models: Vec<ModelInfo>,
    /// Cursor for the next page, when there is one.
    pub after: Option<String>,
}

pub(crate) fn parse_page(body: &[u8], dialect: Dialect) -> Result<Page, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| format!("not a JSON model list: {error}"))?;
    let entries = value
        .get("data")
        .or_else(|| value.get("models"))
        .unwrap_or(&value)
        .as_array()
        .ok_or("response has no model list")?;
    let models = entries.iter().filter_map(parse_model).collect();
    let has_more = value.get("has_more").and_then(Value::as_bool) == Some(true);
    let after = (dialect == Dialect::Anthropic && has_more)
        .then(|| value.get("last_id").and_then(Value::as_str))
        .flatten()
        .map(str::to_owned);
    Ok(Page { models, after })
}

fn parse_model(entry: &Value) -> Option<ModelInfo> {
    let raw = entry.get("id").and_then(Value::as_str)?;
    // Gemini prefixes ids with the resource collection.
    let id = raw.strip_prefix("models/").unwrap_or(raw).to_owned();
    let display_name = ["display_name", "name"]
        .iter()
        .find_map(|key| entry.get(*key).and_then(Value::as_str))
        .filter(|name| !name.is_empty())
        .unwrap_or(&id)
        .to_owned();
    let context_window = [
        "max_input_tokens",
        "context_length",
        "context_window",
        "max_context_length",
    ]
    .iter()
    .find_map(|key| entry.get(*key).and_then(Value::as_u64))
    .filter(|tokens| *tokens > 0)
    .and_then(|tokens| u32::try_from(tokens).ok());
    Some(ModelInfo {
        id,
        display_name,
        context_window,
    })
}
