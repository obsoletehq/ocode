//! Reading and writing the few settings the UI may change. Writes go to the global config only.

use std::path::Path;

use ocode_config::{Config, global_config_path};
use ocode_core::OcodeError;
use serde_json::{Map, Value, json};

use crate::error::{ApiError, ApiResult};

const KEYS: [&str; 7] = [
    "policy.mode",
    "runtime.auto_compact",
    "runtime.auto_compact_tokens",
    "runtime.compaction_trigger_ratio",
    "runtime.max_steps_per_task",
    "budgets.max_tokens_per_task",
    "budgets.max_cost_usd_per_task",
];
const ROLE_FIELDS: [&str; 6] = [
    "provider",
    "model",
    "effort",
    "show_thinking",
    "context_window",
    "max_tokens",
];

fn is_allowed(key: &str) -> bool {
    if KEYS.contains(&key) {
        return true;
    }
    let mut parts = key.split('.');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("roles"), Some(role), Some(field), None)
            if !role.is_empty()
                && role.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
                && ROLE_FIELDS.contains(&field)
    )
}

fn values(config: &Config) -> ApiResult<Map<String, Value>> {
    let mut keys: Vec<String> = KEYS.iter().map(|&key| key.to_owned()).collect();
    for role in config.roles.keys() {
        keys.extend(
            ROLE_FIELDS
                .iter()
                .map(|field| format!("roles.{role}.{field}")),
        );
    }
    let mut result = Map::new();
    for key in keys {
        let value = match config.get_value(Some(&key)) {
            Ok(value) => serde_json::to_value(value)
                .map_err(|error| ApiError::internal(error.to_string()))?,
            Err(OcodeError::NotFound(_)) => Value::Null,
            Err(error) => return Err(error.into()),
        };
        result.insert(key, value);
    }
    Ok(result)
}

/// Removes `user:password@` from a URL.
fn without_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    format!("{scheme}://{host}{tail}")
}

pub(crate) fn read(root: &Path) -> ApiResult<Value> {
    let effective = Config::load(Some(root))?;
    let global = Config::load(None)?;
    let current = values(&effective)?;
    let global_values = values(&global)?;
    let overridden: Vec<&String> = current
        .iter()
        .filter(|(key, value)| global_values.get(*key).unwrap_or(&Value::Null) != *value)
        .map(|(key, _)| key)
        .collect();
    let providers: Vec<Value> = effective
        .providers
        .iter()
        .map(|(name, provider)| {
            json!({
                "name": name,
                "dialect": provider.dialect,
                "base_url": without_credentials(&provider.base_url),
                "api_key_env": provider.api_key_env,
                // Only whether it is set: the value never leaves the process.
                "key_set": effective.api_key(name).is_ok(),
            })
        })
        .collect();
    Ok(json!({
        "settings": current,
        "overridden_by_project": overridden,
        "providers": providers,
        "path": global_config_path().display().to_string(),
    }))
}

/// Applies `changes` to the global config; `null` removes a key.
pub(crate) fn write(path: &Path, changes: &Map<String, Value>) -> ApiResult<()> {
    if let Some(key) = changes.keys().find(|key| !is_allowed(key)) {
        return Err(ApiError::invalid(format!(
            "setting {key:?} cannot be changed"
        )));
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(OcodeError::from(error).into()),
    };
    let mut table: toml::Table = toml::from_str(&text)
        .map_err(|_| ApiError::conflict("the global config file is not valid TOML"))?;
    for (key, value) in changes {
        set(&mut table, key, value)?;
    }
    let rendered = toml::to_string(&table)
        .map_err(|error| ApiError::internal(format!("cannot serialize config: {error}")))?;
    Config::from_toml_str(&rendered, "")?;
    replace_file(path, &rendered).map_err(|error| OcodeError::from(error).into())
}

fn set(table: &mut toml::Table, key: &str, value: &Value) -> ApiResult<()> {
    let mut parts: Vec<&str> = key.split('.').collect();
    let Some(last) = parts.pop() else {
        return Err(ApiError::invalid("empty setting name"));
    };
    let mut current = table;
    for part in parts {
        current = current
            .entry(part)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| ApiError::conflict(format!("{key} crosses a value that is no table")))?;
    }
    let value = match value {
        Value::Null => {
            current.remove(last);
            return Ok(());
        }
        Value::Bool(flag) => toml::Value::Boolean(*flag),
        Value::String(text) => toml::Value::String(text.clone()),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(integer), _) => toml::Value::Integer(integer),
            (None, Some(float)) => toml::Value::Float(float),
            (None, None) => return Err(ApiError::invalid(format!("{key}: number too large"))),
        },
        Value::Array(_) | Value::Object(_) => {
            return Err(ApiError::invalid(format!("{key} takes a single value")));
        }
    };
    current.insert(last.to_owned(), value);
    Ok(())
}

/// Writes through a temporary file, so a crash cannot leave half a config behind.
fn replace_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Follow a symlinked config to the real file.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let temporary = target.with_extension("toml.tmp");
    std::fs::write(&temporary, content)?;
    if let Ok(existing) = std::fs::metadata(&target) {
        std::fs::set_permissions(&temporary, existing.permissions())?;
    }
    std::fs::rename(&temporary, &target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn only_listed_keys_change_and_the_rest_of_the_file_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[runtime]\nshell_timeout_ms = 5\n").unwrap();
        write(&path, &changes(json!({"runtime.auto_compact": false}))).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("shell_timeout_ms = 5") && text.contains("auto_compact = false"));

        for bad in [
            json!({"providers.x.base_url": "http://evil"}),
            json!({"runtime.sessions_db": "x"}),
            json!({"policy.mode": "yolo"}),
            json!({"roles.worker.provider": "missing"}),
        ] {
            assert!(write(&path, &changes(bad.clone())).is_err(), "{bad}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn credentials_are_cut_from_urls() {
        assert_eq!(
            without_credentials("https://u:p@host/v1?a=@"),
            "https://host/v1?a=@"
        );
        assert_eq!(without_credentials("http://host/v1"), "http://host/v1");
    }
}
