use std::path::Path;

use ocode_core::{
    EdgeRelation, NodeStatus, NodeType, OcodeError, Result, TasteEdge, TasteNode, TasteScope,
};
use rusqlite::{Connection, Row};

pub(crate) const NODE_COLUMNS: &str =
    "id, scope, status, type, label, payload, confidence, updated_at";
pub(crate) const EDGE_COLUMNS: &str = "src, dst, relation, weight, created_at";

pub(crate) fn map_sqlite(error: rusqlite::Error) -> OcodeError {
    OcodeError::Taste(format!("sqlite: {error}"))
}

pub(crate) fn open_connection(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let connection = Connection::open(path).map_err(map_sqlite)?;
    connection
        .execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(map_sqlite)?;
    Ok(connection)
}

pub(crate) fn create_schema(connection: &Connection) -> Result<()> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS nodes (
                id         TEXT PRIMARY KEY,
                scope      TEXT NOT NULL,
                status     TEXT NOT NULL,
                type       TEXT NOT NULL,
                label      TEXT NOT NULL,
                payload    TEXT NOT NULL,
                confidence REAL NOT NULL DEFAULT 0.6,
                updated_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS edges (
                src        TEXT NOT NULL REFERENCES nodes(id),
                dst        TEXT NOT NULL REFERENCES nodes(id),
                relation   TEXT NOT NULL,
                weight     REAL NOT NULL DEFAULT 1.0,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS events (
                event_id   TEXT PRIMARY KEY,
                source     TEXT NOT NULL,
                diff_ref   TEXT,
                raw_note   TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );",
        )
        .map_err(map_sqlite)?;
    Ok(())
}

pub(crate) fn row_to_node(row: &Row<'_>) -> Result<TasteNode> {
    let scope: String = row.get(1).map_err(map_sqlite)?;
    let status: String = row.get(2).map_err(map_sqlite)?;
    let node_type: String = row.get(3).map_err(map_sqlite)?;
    Ok(TasteNode {
        id: row.get(0).map_err(map_sqlite)?,
        scope: parse_scope(&scope)?,
        status: parse_status(&status)?,
        node_type: parse_node_type(&node_type)?,
        label: row.get(4).map_err(map_sqlite)?,
        payload: row.get(5).map_err(map_sqlite)?,
        confidence: row.get(6).map_err(map_sqlite)?,
        updated_at: row.get(7).map_err(map_sqlite)?,
    })
}

pub(crate) fn row_to_edge(row: &Row<'_>) -> Result<TasteEdge> {
    let relation: String = row.get(2).map_err(map_sqlite)?;
    Ok(TasteEdge {
        src: row.get(0).map_err(map_sqlite)?,
        dst: row.get(1).map_err(map_sqlite)?,
        relation: parse_relation(&relation)?,
        weight: row.get(3).map_err(map_sqlite)?,
        created_at: row.get(4).map_err(map_sqlite)?,
    })
}

pub(crate) fn scope_str(scope: TasteScope) -> &'static str {
    match scope {
        TasteScope::Global => "global",
        TasteScope::Project => "project",
    }
}

pub(crate) fn parse_scope(value: &str) -> Result<TasteScope> {
    match value {
        "global" => Ok(TasteScope::Global),
        "project" => Ok(TasteScope::Project),
        other => Err(OcodeError::Taste(format!("unknown taste scope {other:?}"))),
    }
}

pub(crate) fn node_type_str(node_type: NodeType) -> &'static str {
    match node_type {
        NodeType::Preference => "preference",
        NodeType::Convention => "convention",
        NodeType::AntiPattern => "anti_pattern",
        NodeType::Project => "project",
        NodeType::PathScope => "path_scope",
    }
}

pub(crate) fn parse_node_type(value: &str) -> Result<NodeType> {
    match value {
        "preference" => Ok(NodeType::Preference),
        "convention" => Ok(NodeType::Convention),
        "anti_pattern" => Ok(NodeType::AntiPattern),
        "project" => Ok(NodeType::Project),
        "path_scope" => Ok(NodeType::PathScope),
        other => Err(OcodeError::Taste(format!("unknown node type {other:?}"))),
    }
}

pub(crate) fn status_str(status: NodeStatus) -> &'static str {
    match status {
        NodeStatus::Active => "active",
        NodeStatus::Pending => "pending",
        NodeStatus::Superseded => "superseded",
    }
}

pub(crate) fn parse_status(value: &str) -> Result<NodeStatus> {
    match value {
        "active" => Ok(NodeStatus::Active),
        "pending" => Ok(NodeStatus::Pending),
        "superseded" => Ok(NodeStatus::Superseded),
        other => Err(OcodeError::Taste(format!("unknown node status {other:?}"))),
    }
}

pub(crate) fn relation_str(relation: EdgeRelation) -> &'static str {
    match relation {
        EdgeRelation::Refines => "refines",
        EdgeRelation::Overrides => "overrides",
        EdgeRelation::AppliesTo => "applies_to",
        EdgeRelation::CausedBy => "caused_by",
    }
}

pub(crate) fn parse_relation(value: &str) -> Result<EdgeRelation> {
    match value {
        "refines" => Ok(EdgeRelation::Refines),
        "overrides" => Ok(EdgeRelation::Overrides),
        "applies_to" => Ok(EdgeRelation::AppliesTo),
        "caused_by" => Ok(EdgeRelation::CausedBy),
        other => Err(OcodeError::Taste(format!(
            "unknown edge relation {other:?}"
        ))),
    }
}
