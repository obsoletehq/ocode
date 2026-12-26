//! What `ChatStore` cannot hold: per-session settings, thinking durations, compaction markers and
//! checkpoints. Lives next to the chat database.

use std::path::{Path, PathBuf};

use ocode_core::{Effort, OcodeError, PolicyMode, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionMeta {
    pub cwd: String,
    pub provider: String,
    pub model: String,
    pub effort: Option<Effort>,
    pub mode: PolicyMode,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Compaction {
    pub trigger: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Checkpoint {
    pub id: String,
    pub label: String,
    pub created_at: i64,
    #[serde(skip)]
    pub tree: String,
}

pub(crate) struct MetaStore {
    path: PathBuf,
}

impl MetaStore {
    pub fn open(chat_db: &Path) -> Result<Self> {
        let store = Self {
            path: chat_db.with_file_name("ocode-server.db"),
        };
        store
            .connect()?
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS session_meta (
                    id TEXT PRIMARY KEY, cwd TEXT NOT NULL, provider TEXT NOT NULL,
                    model TEXT NOT NULL, effort TEXT, mode TEXT NOT NULL, agent TEXT
                );
                CREATE TABLE IF NOT EXISTS thinking (
                    session_id TEXT NOT NULL, hash TEXT NOT NULL, duration_ms INTEGER NOT NULL,
                    PRIMARY KEY (session_id, hash)
                );
                CREATE TABLE IF NOT EXISTS compactions (
                    session_id TEXT NOT NULL, hash TEXT NOT NULL, trigger TEXT NOT NULL,
                    tokens_before INTEGER NOT NULL, tokens_after INTEGER NOT NULL,
                    PRIMARY KEY (session_id, hash)
                );
                CREATE TABLE IF NOT EXISTS checkpoints (
                    id TEXT PRIMARY KEY, session_id TEXT NOT NULL, tree TEXT NOT NULL,
                    label TEXT NOT NULL, created_at INTEGER NOT NULL
                );",
            )
            .map_err(map_sqlite)?;
        Ok(store)
    }

    fn connect(&self) -> Result<Connection> {
        let connection = Connection::open(&self.path).map_err(map_sqlite)?;
        connection
            .pragma_update(None, "busy_timeout", 5000)
            .map_err(map_sqlite)?;
        connection
            .pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))
            .map_err(map_sqlite)?;
        Ok(connection)
    }

    pub fn save(&self, id: &str, meta: &SessionMeta) -> Result<()> {
        self.connect()?
            .execute(
                "INSERT OR REPLACE INTO session_meta
                 (id, cwd, provider, model, effort, mode, agent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    meta.cwd,
                    meta.provider,
                    meta.model,
                    meta.effort.map(Effort::as_str),
                    meta.mode.as_str(),
                    meta.agent
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    pub fn load(&self, id: &str) -> Result<Option<SessionMeta>> {
        self.connect()?
            .query_row(
                "SELECT cwd, provider, model, effort, mode, agent FROM session_meta WHERE id = ?1",
                params![id],
                |row| {
                    let effort: Option<String> = row.get(3)?;
                    let mode: String = row.get(4)?;
                    Ok(SessionMeta {
                        cwd: row.get(0)?,
                        provider: row.get(1)?,
                        model: row.get(2)?,
                        effort: effort.and_then(|effort| effort.parse().ok()),
                        // An unreadable mode falls back to the one that asks the most.
                        mode: mode.parse().unwrap_or(PolicyMode::Ask),
                        agent: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let connection = self.connect()?;
        for statement in [
            "DELETE FROM session_meta WHERE id = ?1",
            "DELETE FROM thinking WHERE session_id = ?1",
            "DELETE FROM compactions WHERE session_id = ?1",
            "DELETE FROM checkpoints WHERE session_id = ?1",
        ] {
            connection
                .execute(statement, params![id])
                .map_err(map_sqlite)?;
        }
        Ok(())
    }

    pub fn record_thinking(&self, session_id: &str, text: &str, duration_ms: u64) -> Result<()> {
        self.connect()?
            .execute(
                "INSERT OR REPLACE INTO thinking (session_id, hash, duration_ms)
                 VALUES (?1, ?2, ?3)",
                params![session_id, hash(text), duration_ms as i64],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    pub fn thinking_duration(&self, session_id: &str, text: &str) -> Result<Option<u64>> {
        let duration: Option<i64> = self
            .connect()?
            .query_row(
                "SELECT duration_ms FROM thinking WHERE session_id = ?1 AND hash = ?2",
                params![session_id, hash(text)],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite)?;
        Ok(duration.and_then(|value| u64::try_from(value).ok()))
    }

    /// Remembers that the message holding `summary` is a compaction, not something the user said.
    pub fn record_compaction(
        &self,
        session_id: &str,
        summary: &str,
        compaction: &Compaction,
    ) -> Result<()> {
        self.connect()?
            .execute(
                "INSERT OR REPLACE INTO compactions
                 (session_id, hash, trigger, tokens_before, tokens_after)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    session_id,
                    hash(summary),
                    compaction.trigger,
                    compaction.tokens_before as i64,
                    compaction.tokens_after as i64
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    pub fn compaction(&self, session_id: &str, summary: &str) -> Result<Option<Compaction>> {
        self.connect()?
            .query_row(
                "SELECT trigger, tokens_before, tokens_after FROM compactions
                 WHERE session_id = ?1 AND hash = ?2",
                params![session_id, hash(summary)],
                |row| {
                    Ok(Compaction {
                        trigger: row.get(0)?,
                        tokens_before: row.get::<_, i64>(1)?.max(0) as u64,
                        tokens_after: row.get::<_, i64>(2)?.max(0) as u64,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite)
    }

    pub fn add_checkpoint(&self, session_id: &str, checkpoint: &Checkpoint) -> Result<()> {
        self.connect()?
            .execute(
                "INSERT INTO checkpoints (id, session_id, tree, label, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    checkpoint.id,
                    session_id,
                    checkpoint.tree,
                    checkpoint.label,
                    checkpoint.created_at
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    /// Newest first.
    pub fn checkpoints(&self, session_id: &str) -> Result<Vec<Checkpoint>> {
        let connection = self.connect()?;
        let mut statement = connection
            .prepare(
                "SELECT id, label, created_at, tree FROM checkpoints
                 WHERE session_id = ?1 ORDER BY created_at DESC, rowid DESC",
            )
            .map_err(map_sqlite)?;
        let rows = statement
            .query_map(params![session_id], |row| {
                Ok(Checkpoint {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    created_at: row.get(2)?,
                    tree: row.get(3)?,
                })
            })
            .map_err(map_sqlite)?;
        rows.collect::<std::result::Result<_, _>>()
            .map_err(map_sqlite)
    }
}

fn hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

fn map_sqlite(error: rusqlite::Error) -> OcodeError {
    OcodeError::Internal(format!("server store: {error}"))
}
