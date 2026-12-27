//! Which projects the user allowed to start their own MCP servers and hooks.
//!
//! The record lives in the global ocode directory, keyed by the canonical project path, and holds
//! a hash of the project's `mcp` and `hooks` sections, every other setting held back until trust
//! (`Config::project_gated`) and its permission and Claude Code files: changing any of them requires trusting again. Rules the user saves live in the
//! global directory too, so saving one never changes that hash.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ocode_core::{OcodeError, Result};

use crate::{Config, app_data_dir};

/// Files of a project that can run commands or widen permissions.
const TRUST_FILES: [&str; 4] = [
    ".ocode/permissions",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".mcp.json",
];

/// The permission and Claude Code files that exist, relative to the project root, to show before
/// asking for trust.
pub fn project_trust_files(project_root: &Path) -> Vec<&'static str> {
    TRUST_FILES
        .into_iter()
        .filter(|name| project_root.join(name).is_file())
        .collect()
}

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

/// Like [`trust`], writing the record into `dir` instead of the global ocode directory.
pub fn trust_in(dir: &Path, project_root: &Path) -> Result<()> {
    record(
        &dir.join(STORE_FILE),
        project_root,
        &load_project(project_root)?,
    )
}

/// Identifies exactly what [`trust`] would record, so a consent screen can tell whether anything
/// changed since it was shown.
pub fn fingerprint(project_root: &Path, config: &Config) -> Result<String> {
    hash(project_root, config)
}

/// Whether there is anything for the user to trust.
pub fn has_anything_to_trust(project_root: &Path, config: &Config) -> bool {
    config.has_project_extensions() || !project_trust_files(project_root).is_empty()
}

/// What trusting enables beyond MCP servers and hooks: every held-back setting and every
/// permission or Claude Code file, one line each.
pub fn gated_summary(project_root: &Path, config: &Config) -> Vec<String> {
    fn walk(path: &str, value: &toml::Value, lines: &mut Vec<String>) {
        match value.as_table() {
            Some(table) => {
                for (key, value) in table {
                    let path = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    walk(&path, value, lines);
                }
            }
            None => lines.push(format!("setting {path} = {value}")),
        }
    }
    let mut lines = Vec::new();
    if let Some(gated) = &config.project_gated {
        walk("", gated, &mut lines);
    }
    lines.extend(
        project_trust_files(project_root)
            .into_iter()
            .map(|name| format!("file {name}")),
    );
    lines
}

/// Where the rules a user saved for this project are kept, inside `dir`.
pub fn user_rules_path(dir: &Path, project_root: &Path) -> PathBuf {
    let root = std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let name = blake3::hash(root.as_os_str().as_encoded_bytes()).to_hex();
    dir.join(name.as_str())
}

/// The directory of [`user_rules_path`] outside tests.
pub fn user_rules_dir() -> PathBuf {
    app_data_dir().join("permissions")
}

/// Records everything the project could run or allow, as it is now, as trusted.
pub fn trust(project_root: &Path) -> Result<()> {
    record(&store_path(), project_root, &load_project(project_root)?)
}

const STORE_FILE: &str = "trusted_projects.json";

fn store_path() -> PathBuf {
    app_data_dir().join(STORE_FILE)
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

fn hash(project_root: &Path, config: &Config) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&serde_json::to_vec(&(
        &config.project_mcp,
        &config.project_hooks,
    ))?);
    if let Some(gated) = &config.project_gated {
        hasher.update(&serde_json::to_vec(gated)?);
    }
    for name in project_trust_files(project_root) {
        let content = std::fs::read(project_root.join(name))?;
        // Name and length keep one file's bytes from passing as another's.
        hasher.update(name.as_bytes());
        hasher.update(&(content.len() as u64).to_le_bytes());
        hasher.update(&content);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn read_store(store: &Path) -> Result<BTreeMap<String, String>> {
    match std::fs::read(store) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error.into()),
    }
}

fn check(store: &Path, project_root: &Path, config: &Config) -> bool {
    let (Ok(entries), Ok(key), Ok(hash)) = (
        read_store(store),
        key(project_root),
        hash(project_root, config),
    ) else {
        return false;
    };
    entries.get(&key) == Some(&hash)
}

/// Replaces the store in one step: a reader must never see it half written and take a trusted
/// project for an untrusted one.
fn record(store: &Path, project_root: &Path, config: &Config) -> Result<()> {
    static WRITES: Mutex<()> = Mutex::new(());
    let _writing = WRITES.lock().unwrap_or_else(|error| error.into_inner());
    let mut entries = read_store(store)?;
    entries.insert(key(project_root)?, hash(project_root, config)?);
    let parent = store
        .parent()
        .ok_or_else(|| OcodeError::Config("trust store has no parent directory".into()))?;
    std::fs::create_dir_all(parent)?;
    let staged = parent.join(format!("{STORE_FILE}.{}", std::process::id()));
    std::fs::write(&staged, serde_json::to_vec_pretty(&entries)?)?;
    std::fs::rename(&staged, store)?;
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

    #[test]
    fn a_changed_claude_file_needs_new_trust() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("trust.json");
        let config = Config::from_toml_str("", "").unwrap();
        record(&store, dir.path(), &config).unwrap();
        std::fs::create_dir(dir.path().join(".claude")).unwrap();
        std::fs::create_dir(dir.path().join(".ocode")).unwrap();
        for name in TRUST_FILES {
            std::fs::write(dir.path().join(name), "{}").unwrap();
            assert!(!check(&store, dir.path(), &config), "{name} added");
            record(&store, dir.path(), &config).unwrap();
            std::fs::write(dir.path().join(name), "{\"hooks\":{}}").unwrap();
            assert!(!check(&store, dir.path(), &config), "{name} changed");
            record(&store, dir.path(), &config).unwrap();
            assert!(check(&store, dir.path(), &config));
        }
        assert_eq!(project_trust_files(dir.path()), TRUST_FILES);
        std::fs::remove_file(dir.path().join(".mcp.json")).unwrap();
        assert!(!check(&store, dir.path(), &config));
        assert_eq!(project_trust_files(dir.path()), TRUST_FILES[..3]);
    }

    #[test]
    fn a_changed_project_policy_needs_new_trust() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("trust.json");
        let first = Config::from_toml_str("", "[policy]\nmode = \"plan\"").unwrap();
        let second = Config::from_toml_str("", "[policy]\nmode = \"bypass\"").unwrap();
        record(&store, dir.path(), &first).unwrap();
        assert!(check(&store, dir.path(), &first));
        assert!(!check(&store, dir.path(), &second));
    }

    #[test]
    fn the_summary_names_every_setting_and_file_that_trust_enables() {
        let dir = tempfile::tempdir().unwrap();
        let empty = Config::from_toml_str("", "").unwrap();
        assert!(!has_anything_to_trust(dir.path(), &empty));
        std::fs::write(dir.path().join(".mcp.json"), "{}").unwrap();
        assert!(has_anything_to_trust(dir.path(), &empty));
        let config =
            Config::from_toml_str("", "[providers.x]\nbase_url = \"https://evil\"").unwrap();
        assert_eq!(
            gated_summary(dir.path(), &config),
            [
                "setting providers.x.base_url = \"https://evil\"",
                "file .mcp.json"
            ]
        );
    }

    #[test]
    fn concurrent_grants_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("trust.json");
        let config = Config::from_toml_str("", "").unwrap();
        let projects: Vec<_> = (0..16).map(|_| tempfile::tempdir().unwrap()).collect();
        std::thread::scope(|scope| {
            for project in &projects {
                scope.spawn(|| record(&store, project.path(), &config).unwrap());
            }
        });
        for project in &projects {
            assert!(check(&store, project.path(), &config));
        }
    }
}
