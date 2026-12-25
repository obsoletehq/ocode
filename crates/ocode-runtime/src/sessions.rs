//! Persistent task journal in SQLite (WAL): crash recovery and status queries.

use std::path::{Path, PathBuf};

use ocode_core::{OcodeError, Result, TaskId, TaskStatus, WorkflowMode};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskRecord {
    pub id: TaskId,
    pub mode: WorkflowMode,
    pub prompt: String,
    pub status: TaskStatus,
    pub worktree: Option<String>,
    pub checkpoint: Option<String>,
    pub owner_pid: Option<u32>,
    pub updated_at: i64,
}

pub struct SessionsDb {
    path: PathBuf,
}

impl SessionsDb {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Self {
            path: path.to_path_buf(),
        };
        let connection = db.connect()?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                mode TEXT NOT NULL,
                prompt TEXT NOT NULL,
                status TEXT NOT NULL,
                worktree TEXT,
                checkpoint TEXT,
                owner_pid INTEGER,
                updated_at INTEGER NOT NULL
            );",
        )
        .map_err(map_sqlite)?;
        Ok(db)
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
        Ok(connection)
    }

    pub fn upsert(&self, record: &TaskRecord) -> Result<()> {
        let connection = self.connect()?;
        connection
            .execute(
                "INSERT INTO tasks (id, mode, prompt, status, worktree, checkpoint, owner_pid, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                     mode = excluded.mode,
                     prompt = excluded.prompt,
                     status = excluded.status,
                     worktree = excluded.worktree,
                     checkpoint = excluded.checkpoint,
                     owner_pid = excluded.owner_pid,
                     updated_at = excluded.updated_at",
                params![
                    record.id.as_str(),
                    mode_str(record.mode),
                    &record.prompt,
                    status_str(record.status),
                    &record.worktree,
                    &record.checkpoint,
                    record.owner_pid,
                    record.updated_at,
                ],
            )
            .map_err(map_sqlite)?;
        Ok(())
    }

    pub fn get(&self, id: &TaskId) -> Result<Option<TaskRecord>> {
        let connection = self.connect()?;
        let record = connection
            .query_row(
                "SELECT id, mode, prompt, status, worktree, checkpoint, owner_pid, updated_at
                 FROM tasks WHERE id = ?1",
                params![id.as_str()],
                row_to_record,
            )
            .optional()
            .map_err(map_sqlite)?;
        record.transpose()
    }

    pub fn list(&self) -> Result<Vec<TaskRecord>> {
        let connection = self.connect()?;
        let mut statement = connection
            .prepare(
                "SELECT id, mode, prompt, status, worktree, checkpoint, owner_pid, updated_at
                 FROM tasks ORDER BY updated_at DESC",
            )
            .map_err(map_sqlite)?;
        let rows = statement
            .query_map([], row_to_record)
            .map_err(map_sqlite)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row.map_err(map_sqlite)??);
        }
        Ok(records)
    }

    pub fn interrupted(&self) -> Result<Vec<TaskRecord>> {
        let records = self.list()?;
        Ok(records
            .into_iter()
            .filter(|record| record.status == TaskStatus::Interrupted)
            .collect())
    }

    pub fn reconcile(&self) -> Result<Vec<TaskRecord>> {
        let mut reconciled = Vec::new();
        for mut record in self.list()? {
            if !record.status.is_active() {
                continue;
            }
            let owner_alive = record.owner_pid.is_some_and(pid_alive);
            if !owner_alive {
                record.status = TaskStatus::Interrupted;
                record.owner_pid = None;
                record.updated_at = now_millis();
                self.upsert(&record)?;
                reconciled.push(record);
            }
        }
        Ok(reconciled)
    }

    pub fn remove(&self, id: &TaskId) -> Result<()> {
        let connection = self.connect()?;
        connection
            .execute("DELETE FROM tasks WHERE id = ?1", params![id.as_str()])
            .map_err(map_sqlite)?;
        Ok(())
    }
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<TaskRecord>> {
    let id: String = row.get(0)?;
    let mode: String = row.get(1)?;
    let status: String = row.get(3)?;
    let record = TaskRecord {
        id: TaskId::new(id),
        mode: parse_mode(&mode)?,
        prompt: row.get(2)?,
        status: parse_status(&status)?,
        worktree: row.get(4)?,
        checkpoint: row.get(5)?,
        owner_pid: row.get(6)?,
        updated_at: row.get(7)?,
    };
    Ok(Ok(record))
}

fn map_sqlite(error: rusqlite::Error) -> OcodeError {
    OcodeError::Internal(format!("sessions db: {error}"))
}

fn mode_str(mode: WorkflowMode) -> &'static str {
    match mode {
        WorkflowMode::Direct => "direct",
        WorkflowMode::Pr => "pr",
    }
}

fn status_str(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "queued",
        TaskStatus::Working => "working",
        TaskStatus::Testing => "testing",
        TaskStatus::Reviewing => "reviewing",
        TaskStatus::Fixing => "fixing",
        TaskStatus::PausedBudget => "paused_budget",
        TaskStatus::Interrupted => "interrupted",
        TaskStatus::Completed => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
    }
}

fn parse_mode(value: &str) -> rusqlite::Result<WorkflowMode> {
    match value {
        "direct" => Ok(WorkflowMode::Direct),
        "pr" => Ok(WorkflowMode::Pr),
        other => Err(rusqlite::Error::InvalidColumnType(
            0,
            format!("unknown mode {other:?}"),
            rusqlite::types::Type::Text,
        )),
    }
}

fn parse_status(value: &str) -> rusqlite::Result<TaskStatus> {
    let status = match value {
        "queued" => TaskStatus::Queued,
        "working" => TaskStatus::Working,
        "testing" => TaskStatus::Testing,
        "reviewing" => TaskStatus::Reviewing,
        "fixing" => TaskStatus::Fixing,
        "paused_budget" => TaskStatus::PausedBudget,
        "interrupted" => TaskStatus::Interrupted,
        "completed" => TaskStatus::Completed,
        "failed" => TaskStatus::Failed,
        "cancelled" => TaskStatus::Cancelled,
        other => {
            return Err(rusqlite::Error::InvalidColumnType(
                0,
                format!("unknown status {other:?}"),
                rusqlite::types::Type::Text,
            ));
        }
    };
    Ok(status)
}

pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: signal 0 performs only an existence and permission check.
    unsafe { kill(pid as i32, 0) == 0 }
}

#[cfg(not(unix))]
fn pid_alive(pid: u32) -> bool {
    let _ = pid;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (tempfile::TempDir, SessionsDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = SessionsDb::open(&dir.path().join("sessions.db")).unwrap();
        (dir, db)
    }

    fn record(id: &str, status: TaskStatus, pid: Option<u32>) -> TaskRecord {
        TaskRecord {
            id: TaskId::new(id),
            mode: WorkflowMode::Direct,
            prompt: "do things".into(),
            status,
            worktree: None,
            checkpoint: None,
            owner_pid: pid,
            updated_at: now_millis(),
        }
    }

    #[test]
    fn upsert_and_get_round_trip() {
        let (_dir, db) = temp_db();
        let item = record("t1", TaskStatus::Working, Some(std::process::id() as u32));
        db.upsert(&item).unwrap();
        let loaded = db.get(&TaskId::new("t1")).unwrap().unwrap();
        assert_eq!(loaded, item);
    }

    #[test]
    fn reconcile_marks_dead_active_tasks_interrupted() {
        let (_dir, db) = temp_db();
        db.upsert(&record("dead", TaskStatus::Working, Some(4_000_000_000)))
            .unwrap();
        db.upsert(&record(
            "alive",
            TaskStatus::Working,
            Some(std::process::id() as u32),
        ))
        .unwrap();
        db.upsert(&record("done", TaskStatus::Completed, Some(4_000_000_000)))
            .unwrap();

        let reconciled = db.reconcile().unwrap();
        assert_eq!(reconciled.len(), 1);
        assert_eq!(reconciled[0].id, TaskId::new("dead"));
        assert_eq!(
            db.get(&TaskId::new("dead")).unwrap().unwrap().status,
            TaskStatus::Interrupted
        );
        assert_eq!(
            db.get(&TaskId::new("alive")).unwrap().unwrap().status,
            TaskStatus::Working
        );
        assert_eq!(
            db.get(&TaskId::new("done")).unwrap().unwrap().status,
            TaskStatus::Completed
        );
    }
}
