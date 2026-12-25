use std::collections::BTreeSet;
use std::sync::Mutex;

use ocode_core::{OcodeError, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Done,
    Blocked,
}

impl TodoStatus {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            other => Err(OcodeError::Invalid(format!(
                "unknown todo status {other:?}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub text: String,
    pub status: TodoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Default)]
pub struct TodoStore {
    items: Mutex<Vec<TodoItem>>,
}

impl TodoStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read(&self) -> Result<Vec<TodoItem>> {
        let items = self.lock()?;
        Ok(items.clone())
    }

    pub fn write(&self, items: Vec<TodoItem>) -> Result<Vec<TodoItem>> {
        let mut seen = BTreeSet::new();
        for item in &items {
            if item.id.trim().is_empty() {
                return Err(OcodeError::Invalid("todo item id must not be empty".into()));
            }
            if item.text.trim().is_empty() {
                return Err(OcodeError::Invalid(format!(
                    "todo item {:?} text must not be empty",
                    item.id
                )));
            }
            if !seen.insert(item.id.as_str()) {
                return Err(OcodeError::Invalid(format!(
                    "duplicate todo id {:?}",
                    item.id
                )));
            }
        }
        let mut guard = self.lock()?;
        *guard = items.clone();
        Ok(items)
    }

    pub fn update(&self, id: &str, status: TodoStatus, note: Option<String>) -> Result<TodoItem> {
        let mut guard = self.lock()?;
        let item = guard
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or_else(|| OcodeError::NotFound(format!("todo item {id:?}")))?;
        item.status = status;
        if note.is_some() {
            item.note = note;
        }
        Ok(item.clone())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Vec<TodoItem>>> {
        self.items
            .lock()
            .map_err(|_| OcodeError::Internal("todo store lock poisoned".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, text: &str) -> TodoItem {
        TodoItem {
            id: id.into(),
            text: text.into(),
            status: TodoStatus::Pending,
            note: None,
        }
    }

    #[test]
    fn write_read_and_update_round_trip() {
        let store = TodoStore::new();
        store
            .write(vec![item("1", "first"), item("2", "second")])
            .unwrap();
        assert_eq!(store.read().unwrap().len(), 2);
        let updated = store
            .update("1", TodoStatus::InProgress, Some("working".into()))
            .unwrap();
        assert_eq!(updated.status, TodoStatus::InProgress);
        assert_eq!(updated.note.as_deref(), Some("working"));
        let updated = store.update("1", TodoStatus::Done, None).unwrap();
        assert_eq!(updated.status, TodoStatus::Done);
        assert_eq!(updated.note.as_deref(), Some("working"));
    }

    #[test]
    fn write_rejects_duplicate_and_empty_items() {
        let store = TodoStore::new();
        assert!(store.write(vec![item("1", "a"), item("1", "b")]).is_err());
        assert!(store.write(vec![item("", "a")]).is_err());
        assert!(store.write(vec![item("1", " ")]).is_err());
        assert!(store.read().unwrap().is_empty());
    }

    #[test]
    fn update_unknown_id_is_not_found() {
        let store = TodoStore::new();
        let error = store.update("missing", TodoStatus::Done, None).unwrap_err();
        assert!(matches!(error, OcodeError::NotFound(_)));
    }

    #[test]
    fn status_parse_accepts_all_variants() {
        assert_eq!(TodoStatus::parse("pending").unwrap(), TodoStatus::Pending);
        assert_eq!(
            TodoStatus::parse("in_progress").unwrap(),
            TodoStatus::InProgress
        );
        assert_eq!(TodoStatus::parse("done").unwrap(), TodoStatus::Done);
        assert_eq!(TodoStatus::parse("blocked").unwrap(), TodoStatus::Blocked);
        assert!(TodoStatus::parse("other").is_err());
    }
}
