//! Which projects the user allowed to start their own MCP servers and hooks.
//!
//! The record lives in the global ocode directory, keyed by the canonical project path, and holds
//! a hash of the project's `mcp` and `hooks` sections: changing them requires trusting again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ocode_core::{OcodeError, Result};

use crate::{Config, app_data_dir};

/// True when the project file, as it is on disk now, was trusted.
pub fn is_trusted(project_root: &Path) -> bool {
    load_project(project_root)
        .map(|config| is_config_trusted(project_root, &config))
        .unwrap_or(false)
}

/// Like [`is_trusted`], for the content of an already loaded config. Prefer this before running
/// anything, so what is checked is what runs.
pub fn is_config_trusted(project_root: &Path, config: &Config) -> bool {
    check(&store_path(), project_root, config)
}

/// Records the project's current MCP servers and hooks as trusted.
pub fn trust(project_root: &Path) -> Result<()> {
    record(&store_path(), project_root, &load_project(project_root)?)
}

fn store_path() -> PathBuf {
    app_data_dir().join("trusted_projects.json")
}

fn load_project(project_root: &Path) -> Result<Config> {
    let path = crate::project_config_path(project_root);
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    Config::from_toml_str("", &text)
}

fn key(project_root: &Path) -> Result<String> {
    Ok(std::fs::canonicalize(project_root)?
        .to_string_lossy()
        .into_owned())
}

fn hash(config: &Config) -> Result<String> {
    let bytes = serde_json::to_vec(&(&config.project_mcp, &config.project_hooks))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

fn read_store(store: &Path) -> Result<BTreeMap<String, String>> {
    match std::fs::read(store) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn check(store: &Path, project_root: &Path, config: &Config) -> bool {
    let (Ok(entries), Ok(key), Ok(hash)) = (read_store(store), key(project_root), hash(config))
    else {
        return false;
    };
    entries.get(&key) == Some(&hash)
}

fn record(store: &Path, project_root: &Path, config: &Config) -> Result<()> {
    let mut entries = read_store(store)?;
    entries.insert(key(project_root)?, hash(config)?);
    let parent = store
        .parent()
        .ok_or_else(|| OcodeError::Config("trust store has no parent directory".into()))?;
    std::fs::create_dir_all(parent)?;
    std::fs::write(store, serde_json::to_vec_pretty(&entries)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_project_config_needs_new_trust() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("trust.json");
        let first = Config::from_toml_str("", "[[hooks.stop]]\ncommand = \"a\"").unwrap();
        let second = Config::from_toml_str("", "[[hooks.stop]]\ncommand = \"b\"").unwrap();
        assert!(!check(&store, dir.path(), &first));
        record(&store, dir.path(), &first).unwrap();
        assert!(check(&store, dir.path(), &first));
        assert!(!check(&store, dir.path(), &second));
    }
}
