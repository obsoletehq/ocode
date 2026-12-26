//! Saved chat sessions: `ocode session` and the lookups chat shares with it.

use std::path::Path;

use ocode_config::Config;
use ocode_core::{OcodeError, Result};
use ocode_runtime::{ChatStore, ChatSummary};

use crate::args::SessionAction;
use crate::ui::{one_line, sanitize};

pub fn open_store(config: &Config, project_root: &Path) -> Result<ChatStore> {
    let db_path = ocode_config::sessions_db_path(&config.runtime.sessions_db, project_root);
    ChatStore::open(&db_path)
}

pub fn list_lines(list: &[ChatSummary]) -> Vec<String> {
    if list.is_empty() {
        return vec!["no saved sessions".to_owned()];
    }
    list.iter()
        .enumerate()
        .map(|(index, summary)| {
            format!(
                "{:>2}. {}  {}  ({} msgs, {})",
                index + 1,
                summary.id,
                one_line(&summary.title),
                summary.message_count,
                format_age(summary.updated_at)
            )
        })
        .collect()
}

/// An id, a unique id prefix, or a number from the last listing.
pub fn resolve(store: &ChatStore, listing: &[ChatSummary], raw: &str) -> Result<String> {
    if raw.is_empty() {
        return Err(OcodeError::Invalid("session id required".into()));
    }
    if let Ok(index) = raw.parse::<usize>()
        && let Some(summary) = index.checked_sub(1).and_then(|index| listing.get(index))
    {
        return Ok(summary.id.clone());
    }
    if store.load(raw).is_ok() {
        return Ok(raw.to_owned());
    }
    let matches: Vec<String> = store
        .list()?
        .into_iter()
        .filter(|summary| summary.id.starts_with(raw))
        .map(|summary| summary.id)
        .collect();
    match matches.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(OcodeError::NotFound(format!("chat session {raw:?}"))),
        _ => Err(OcodeError::Invalid(format!(
            "session prefix {raw:?} is ambiguous"
        ))),
    }
}

fn format_age(updated_at_ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);
    let seconds = ((now - updated_at_ms).max(0) / 1000) as u64;
    if seconds < 60 {
        format!("{seconds}s ago")
    } else if seconds < 3600 {
        format!("{}m ago", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h ago", seconds / 3600)
    } else {
        format!("{}d ago", seconds / 86_400)
    }
}

pub fn command(action: SessionAction, project_root: &Path) -> Result<()> {
    let config = Config::load(Some(project_root))?;
    let store = open_store(&config, project_root)?;
    match action {
        SessionAction::List { json } => {
            let list = store.list()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                for line in list_lines(&list) {
                    println!("{line}");
                }
            }
        }
        SessionAction::Show { id } => {
            let transcript = store.load(&id)?;
            println!(
                "session {} | {}",
                transcript.id,
                one_line(&transcript.title)
            );
            for message in &transcript.messages {
                let text = message.text();
                if text.trim().is_empty() {
                    continue;
                }
                println!("[{:?}] {}", message.role, sanitize(&text));
            }
        }
        SessionAction::Delete { id } => {
            store.delete(&id)?;
            println!("deleted {id}");
        }
        SessionAction::Rename { id, title } => {
            store.rename(&id, &title)?;
            println!("renamed {id} to {}", one_line(&title));
        }
        SessionAction::Export { id, output } => {
            let json = store.export_json(&id)?;
            match output {
                Some(path) => {
                    std::fs::write(&path, json)?;
                    println!("exported {id} to {}", path.display());
                }
                None => println!("{json}"),
            }
        }
        SessionAction::Import { file } => {
            let json = std::fs::read_to_string(&file)?;
            let id = store.import_json(&json)?;
            println!("imported {id}");
        }
    }
    Ok(())
}
