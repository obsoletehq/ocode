//! Persistent chat sessions: transcripts stored in the same SQLite journal as the task records.

use std::path::{Path, PathBuf};

use ocode_core::{Message, OcodeError, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::sessions::now_millis;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub updated_at: i64,
    pub message_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatTranscript {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub messages: Vec<Message>,
}

pub const DEFAULT_TITLE: &str = "New chat";

pub struct ChatStore {
    path: PathBuf,
}

impl ChatStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let store = Self {
            path: path.to_path_buf(),
        };
        let connection = store.connect()?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS chats (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    cwd TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS chat_messages (
                    session_id TEXT NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
                    seq INTEGER NOT NULL,
                    message_json TEXT NOT NULL,
                    created_at INTEGER NOT NULL,
                    PRIMARY KEY (session_id, seq)
                );",
            )
            .map_err(map_sqlite)?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn connect(&self) -> Result<Connection> {
        let connection = Connection::open(&self.path).map_err(map_sqlite)?;
        connection
            .pragma_update(None, "busy_timeout", 5000)
            .map_err(map_sqlite)?;
        let _ = connection.pragma_update(None, "journal_mode", "WAL");
        let _ = connection.pragma_update(None, "foreign_keys", "ON");
        Ok(connection)
    }

    pub fn create(&self, cwd: &str) -> Result<ChatTranscript> {
        let id = new_chat_id();
        let now = now_millis();
        let connection = self.connect()?;
        connection
            .execute(
                "INSERT INTO chats (id, title, cwd, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, DEFAULT_TITLE, cwd, now, now],
            )
            .map_err(map_sqlite)?;
        Ok(ChatTranscript {
            id,
            title: DEFAULT_TITLE.to_owned(),
            cwd: cwd.to_owned(),
            messages: Vec::new(),
        })
    }

    pub fn list(&self) -> Result<Vec<ChatSummary>> {
        let connection = self.connect()?;
        let mut statement = connection
            .prepare(
                "SELECT c.id, c.title, c.updated_at,
                        (SELECT COUNT(*) FROM chat_messages m WHERE m.session_id = c.id)
                 FROM chats c
                 ORDER BY c.updated_at DESC",
            )
            .map_err(map_sqlite)?;
        let rows = statement
            .query_map([], |row| {
                let message_count: i64 = row.get(3)?;
                Ok(ChatSummary {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    updated_at: row.get(2)?,
                    message_count: message_count.max(0) as usize,
                })
            })
            .map_err(map_sqlite)?;
        let mut summaries = Vec::new();
        for row in rows {
            summaries.push(row.map_err(map_sqlite)?);
        }
        Ok(summaries)
    }

    pub fn load(&self, id: &str) -> Result<ChatTranscript> {
        let connection = self.connect()?;
        let chat: Option<(String, String, String)> = connection
            .query_row(
                "SELECT id, title, cwd FROM chats WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(map_sqlite)?;
        let Some((id, title, cwd)) = chat else {
            return Err(OcodeError::NotFound(format!("chat session {id:?}")));
        };
        let mut statement = connection
            .prepare("SELECT message_json FROM chat_messages WHERE session_id = ?1 ORDER BY seq")
            .map_err(map_sqlite)?;
        let rows = statement
            .query_map(params![id], |row| {
                let raw: String = row.get(0)?;
                Ok(raw)
            })
            .map_err(map_sqlite)?;
        let mut messages = Vec::new();
        for row in rows {
            let raw = row.map_err(map_sqlite)?;
            let message: Message = serde_json::from_str(&raw).map_err(|error| {
                OcodeError::Taste(format!("invalid saved chat message: {error}"))
            })?;
            messages.push(message);
        }
        Ok(ChatTranscript {
            id,
            title,
            cwd,
            messages,
        })
    }

    pub fn append_messages(&self, id: &str, messages: &[Message]) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        let mut connection = self.connect()?;
        let next_seq: i64 = connection
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM chat_messages WHERE session_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(map_sqlite)?;
        let now = now_millis();
        let transaction = connection.transaction().map_err(map_sqlite)?;
        for (offset, message) in messages.iter().enumerate() {
            let json = serde_json::to_string(message).map_err(|error| {
                OcodeError::Internal(format!("cannot serialize chat message: {error}"))
            })?;
            transaction
                .execute(
                    "INSERT INTO chat_messages (session_id, seq, message_json, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![id, next_seq + offset as i64 + 1, json, now],
                )
                .map_err(map_sqlite)?;
        }
        transaction
            .execute(
                "UPDATE chats SET updated_at = ?1 WHERE id = ?2",
                params![now, id],
            )
            .map_err(map_sqlite)?;
        transaction.commit().map_err(map_sqlite)?;
        Ok(())
    }

    pub fn rename(&self, id: &str, title: &str) -> Result<()> {
        let connection = self.connect()?;
        connection
            .execute(
                "UPDATE chats SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![title, now_millis(), id],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut connection = self.connect()?;
        let transaction = connection.transaction().map_err(map_sqlite)?;
        transaction
            .execute(
                "DELETE FROM chat_messages WHERE session_id = ?1",
                params![id],
            )
            .map_err(map_sqlite)?;
        transaction
            .execute("DELETE FROM chats WHERE id = ?1", params![id])
            .map_err(map_sqlite)?;
        transaction.commit().map_err(map_sqlite)?;
        Ok(())
    }

    pub fn clear_messages(&self, id: &str) -> Result<()> {
        let connection = self.connect()?;
        connection
            .execute(
                "DELETE FROM chat_messages WHERE session_id = ?1",
                params![id],
            )
            .map_err(map_sqlite)?;
        connection
            .execute(
                "UPDATE chats SET updated_at = ?1 WHERE id = ?2",
                params![now_millis(), id],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    pub fn export_json(&self, id: &str) -> Result<String> {
        let transcript = self.load(id)?;
        serde_json::to_string_pretty(&transcript)
            .map_err(|error| OcodeError::Internal(format!("cannot export chat: {error}")))
    }

    pub fn import_json(&self, json: &str) -> Result<String> {
        let transcript: ChatTranscript = serde_json::from_str(json)
            .map_err(|error| OcodeError::Invalid(format!("invalid chat export: {error}")))?;
        let now = now_millis();
        let id = if transcript.id.trim().is_empty() {
            new_chat_id()
        } else {
            transcript.id.clone()
        };
        let connection = self.connect()?;
        connection
            .execute(
                "INSERT OR REPLACE INTO chats (id, title, cwd, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, transcript.title, transcript.cwd, now, now],
            )
            .map_err(map_sqlite)?;
        self.clear_messages(&id)?;
        self.append_messages(&id, &transcript.messages)?;
        Ok(id)
    }
}

fn new_chat_id() -> String {
    let compact = uuid::Uuid::now_v7().to_string().replace('-', "");
    format!("c-{}", &compact[compact.len().saturating_sub(10)..])
}

fn map_sqlite(error: rusqlite::Error) -> OcodeError {
    OcodeError::Internal(format!("chat store: {error}"))
}

pub fn derive_title(input: &str) -> String {
    let line = input
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 60 {
        let mut clipped: String = collapsed.chars().take(60).collect();
        clipped.push_str("...");
        clipped
    } else {
        collapsed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocode_core::{ContentBlock, Role};

    fn store() -> (tempfile::TempDir, ChatStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ChatStore::open(&dir.path().join("sessions.db")).unwrap();
        (dir, store)
    }

    fn user(text: &str) -> Message {
        Message::user(text)
    }

    #[test]
    fn create_list_load_and_append_round_trip() {
        let (_dir, store) = store();
        let chat = store.create("/tmp/project").unwrap();
        assert_eq!(chat.title, DEFAULT_TITLE);
        store.rename(&chat.id, "license work").unwrap();
        store
            .append_messages(
                &chat.id,
                &[
                    user("hello"),
                    Message::new(Role::Assistant, vec![ContentBlock::text("hi there")]),
                ],
            )
            .unwrap();
        let transcript = store.load(&chat.id).unwrap();
        assert_eq!(transcript.title, "license work");
        assert_eq!(transcript.messages.len(), 2);
        assert_eq!(transcript.messages[0].text(), "hello");
        assert_eq!(transcript.messages[1].text(), "hi there");

        store.append_messages(&chat.id, &[user("again")]).unwrap();
        let transcript = store.load(&chat.id).unwrap();
        assert_eq!(transcript.messages.len(), 3);
        let list = store.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].message_count, 3);
    }

    #[test]
    fn list_orders_by_recent_activity() {
        let (_dir, store) = store();
        let first = store.create("/tmp/a").unwrap();
        let second = store.create("/tmp/b").unwrap();
        store.append_messages(&first.id, &[user("newer")]).unwrap();
        let list = store.list().unwrap();
        assert_eq!(list[0].id, first.id);
        assert_eq!(list[1].id, second.id);
    }

    #[test]
    fn delete_and_clear_remove_messages() {
        let (_dir, store) = store();
        let chat = store.create("/tmp/a").unwrap();
        store.append_messages(&chat.id, &[user("x")]).unwrap();
        store.clear_messages(&chat.id).unwrap();
        assert!(store.load(&chat.id).unwrap().messages.is_empty());
        store.append_messages(&chat.id, &[user("y")]).unwrap();
        store.delete(&chat.id).unwrap();
        assert!(store.load(&chat.id).is_err());
        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn export_import_round_trip() {
        let (_dir, store) = store();
        let chat = store.create("/tmp/a").unwrap();
        store.rename(&chat.id, "exported").unwrap();
        store.append_messages(&chat.id, &[user("hi")]).unwrap();
        let json = store.export_json(&chat.id).unwrap();
        store.delete(&chat.id).unwrap();
        let imported = store.import_json(&json).unwrap();
        assert_eq!(imported, chat.id);
        let transcript = store.load(&imported).unwrap();
        assert_eq!(transcript.title, "exported");
        assert_eq!(transcript.messages.len(), 1);
    }

    #[test]
    fn derive_title_truncates_long_first_line() {
        assert_eq!(derive_title("   hello   world  "), "hello world");
        let long = "a".repeat(80);
        let title = derive_title(&long);
        assert!(title.ends_with("..."));
        assert_eq!(title.chars().count(), 63);
    }
}
