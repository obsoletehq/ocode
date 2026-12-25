use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ocode_config::{TasteConfig, global_taste_db_path, project_taste_db_path};
use ocode_core::{
    EdgeRelation, NodeStatus, NodeType, OcodeError, Result, TasteEdge, TasteEvent, TasteNode,
    TasteScope, WriteMode,
};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::graph::{
    append_graph_event, dedupe_events, edge_event, node_event, parse_jsonl, taste_event,
};
use crate::query;
use crate::schema::{
    EDGE_COLUMNS, NODE_COLUMNS, create_schema, map_sqlite, node_type_str, open_connection,
    relation_str, row_to_edge, row_to_node, scope_str, status_str,
};

const OVERRIDE_CONFIDENCE_FACTOR: f64 = 0.5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum RecordOutcome {
    Written(TasteNode),
    Pending(TasteNode),
    Deduplicated(TasteNode),
}

pub struct TasteStore {
    config: TasteConfig,
    global_db_path: PathBuf,
    project_graph_path: PathBuf,
    project_md_path: PathBuf,
    project_local_db_path: PathBuf,
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn resolve_path(configured: &str, project_root: &Path) -> PathBuf {
    let path = PathBuf::from(configured);
    if path.is_absolute() {
        path
    } else {
        project_root.join(path)
    }
}

fn get_node(connection: &Connection, id: &str) -> Result<Option<TasteNode>> {
    let sql = format!("SELECT {NODE_COLUMNS} FROM nodes WHERE id = ?1");
    let mut statement = connection.prepare(&sql).map_err(map_sqlite)?;
    let mut rows = statement.query(params![id]).map_err(map_sqlite)?;
    match rows.next().map_err(map_sqlite)? {
        Some(row) => Ok(Some(row_to_node(row)?)),
        None => Ok(None),
    }
}

fn query_nodes(connection: &Connection, sql: &str) -> Result<Vec<TasteNode>> {
    let mut statement = connection.prepare(sql).map_err(map_sqlite)?;
    let mut rows = statement.query([]).map_err(map_sqlite)?;
    let mut nodes = Vec::new();
    while let Some(row) = rows.next().map_err(map_sqlite)? {
        nodes.push(row_to_node(row)?);
    }
    Ok(nodes)
}

fn query_nodes_in(connection: &Connection, sql: &str, ids: &[String]) -> Result<Vec<TasteNode>> {
    let mut statement = connection.prepare(sql).map_err(map_sqlite)?;
    let mut rows = statement
        .query(rusqlite::params_from_iter(ids.iter().map(String::as_str)))
        .map_err(map_sqlite)?;
    let mut nodes = Vec::new();
    while let Some(row) = rows.next().map_err(map_sqlite)? {
        nodes.push(row_to_node(row)?);
    }
    Ok(nodes)
}

fn query_edges(connection: &Connection) -> Result<Vec<TasteEdge>> {
    let sql = format!("SELECT {EDGE_COLUMNS} FROM edges");
    let mut statement = connection.prepare(&sql).map_err(map_sqlite)?;
    let mut rows = statement.query([]).map_err(map_sqlite)?;
    let mut edges = Vec::new();
    while let Some(row) = rows.next().map_err(map_sqlite)? {
        edges.push(row_to_edge(row)?);
    }
    Ok(edges)
}

fn upsert_node(connection: &Connection, node: &TasteNode) -> Result<()> {
    connection
        .execute(
            "INSERT INTO nodes (id, scope, status, type, label, payload, confidence, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                 scope = excluded.scope,
                 status = excluded.status,
                 type = excluded.type,
                 label = excluded.label,
                 payload = excluded.payload,
                 confidence = excluded.confidence,
                 updated_at = excluded.updated_at",
            params![
                &node.id,
                scope_str(node.scope),
                status_str(node.status),
                node_type_str(node.node_type),
                &node.label,
                &node.payload,
                node.confidence,
                node.updated_at,
            ],
        )
        .map_err(map_sqlite)?;
    Ok(())
}

fn upsert_edge(connection: &Connection, edge: &TasteEdge) -> Result<()> {
    connection
        .execute(
            "DELETE FROM edges WHERE src = ?1 AND dst = ?2 AND relation = ?3",
            params![&edge.src, &edge.dst, relation_str(edge.relation)],
        )
        .map_err(map_sqlite)?;
    connection
        .execute(
            "INSERT INTO edges (src, dst, relation, weight, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                &edge.src,
                &edge.dst,
                relation_str(edge.relation),
                edge.weight,
                edge.created_at,
            ],
        )
        .map_err(map_sqlite)?;
    Ok(())
}

fn active_edges_for_node(connection: &Connection, node_id: &str) -> Result<Vec<TasteEdge>> {
    let sql = "SELECT e.src, e.dst, e.relation, e.weight, e.created_at
               FROM edges e
               JOIN nodes s ON s.id = e.src
               JOIN nodes d ON d.id = e.dst
               WHERE (e.src = ?1 OR e.dst = ?1)
                 AND s.status = 'active'
                 AND d.status = 'active'
               ORDER BY e.src, e.dst, e.relation";
    let mut statement = connection.prepare(sql).map_err(map_sqlite)?;
    let mut rows = statement.query(params![node_id]).map_err(map_sqlite)?;
    let mut edges = Vec::new();
    while let Some(row) = rows.next().map_err(map_sqlite)? {
        edges.push(row_to_edge(row)?);
    }
    Ok(edges)
}

fn override_targets(connection: &Connection, node_id: &str) -> Result<Vec<String>> {
    let mut statement = connection
        .prepare("SELECT dst FROM edges WHERE src = ?1 AND relation = 'overrides' ORDER BY dst")
        .map_err(map_sqlite)?;
    let rows = statement
        .query_map(params![node_id], |row| row.get::<_, String>(0))
        .map_err(map_sqlite)?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(map_sqlite)
}

fn render_md(nodes: &[TasteNode]) -> String {
    let mut output = String::from("# Taste\n");
    let mut current_type: Option<NodeType> = None;
    for node in nodes {
        if current_type != Some(node.node_type) {
            current_type = Some(node.node_type);
            output.push_str("\n## ");
            output.push_str(node_type_str(node.node_type));
            output.push_str("\n\n");
        }
        let payload = node.payload.replace('\n', " ");
        output.push_str(&format!(
            "- **{}** (confidence {:.2}): {}\n",
            node.label, node.confidence, payload
        ));
    }
    output
}

impl TasteStore {
    pub fn open(config: &TasteConfig, project_root: &Path) -> Result<Self> {
        let store = Self {
            config: config.clone(),
            global_db_path: global_taste_db_path(&config.global_db, project_root),
            project_graph_path: resolve_path(&config.project_graph, project_root),
            project_md_path: resolve_path(&config.project_md, project_root),
            project_local_db_path: project_taste_db_path(&config.project_local_db, project_root),
        };
        store.init_schema()?;
        if store.project_graph_path.exists() && store.project_local_db_is_empty()? {
            store.materialize_project()?;
        }
        Ok(store)
    }

    fn init_schema(&self) -> Result<()> {
        let global = open_connection(&self.global_db_path)?;
        create_schema(&global)?;
        let project = open_connection(&self.project_local_db_path)?;
        create_schema(&project)?;
        Ok(())
    }

    fn project_local_db_is_empty(&self) -> Result<bool> {
        let connection = open_connection(&self.project_local_db_path)?;
        let count: i64 = connection
            .query_row(
                "SELECT (SELECT COUNT(*) FROM nodes) + (SELECT COUNT(*) FROM edges)",
                [],
                |row| row.get(0),
            )
            .map_err(map_sqlite)?;
        Ok(count == 0)
    }

    fn write_mode(&self, scope: TasteScope) -> WriteMode {
        match scope {
            TasteScope::Global => self.config.global_write_mode,
            TasteScope::Project => self.config.project_write_mode,
        }
    }

    fn layer_db_path(&self, scope: TasteScope) -> &Path {
        match scope {
            TasteScope::Global => &self.global_db_path,
            TasteScope::Project => &self.project_local_db_path,
        }
    }

    fn other_db_path(&self, scope: TasteScope) -> &Path {
        match scope {
            TasteScope::Global => &self.project_local_db_path,
            TasteScope::Project => &self.global_db_path,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_node(
        &self,
        scope: TasteScope,
        node_type: NodeType,
        label: &str,
        payload: &str,
        confidence: f64,
        relation: Option<EdgeRelation>,
        target_id: Option<&str>,
    ) -> Result<RecordOutcome> {
        let id = crate::node_id(scope, node_type, label);
        let trimmed_label = label.trim().to_owned();
        let now = now_millis();
        let write_mode = self.write_mode(scope);
        let db_path = self.layer_db_path(scope);
        let other_db_path = self.other_db_path(scope);

        let target_in_same_db = match relation {
            Some(_) => {
                let target = target_id
                    .ok_or_else(|| OcodeError::Invalid("relation requires target_id".into()))?;
                let same = get_node(&open_connection(db_path)?, target)?.is_some();
                if !same && get_node(&open_connection(other_db_path)?, target)?.is_none() {
                    return Err(OcodeError::NotFound(format!("taste node {target}")));
                }
                same
            }
            None => false,
        };

        let mut connection = open_connection(db_path)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;
        let existing = get_node(&transaction, &id)?;
        let was_existing = existing.is_some();
        let mut promoted_from_pending = false;
        let mut node = match existing {
            Some(mut node) => {
                node.label = trimmed_label;
                node.payload = payload.to_owned();
                node.confidence = confidence;
                node.updated_at = now;
                if node.status == NodeStatus::Pending && write_mode == WriteMode::Auto {
                    node.status = NodeStatus::Active;
                    promoted_from_pending = true;
                }
                node
            }
            None => {
                let status = if write_mode == WriteMode::Auto {
                    NodeStatus::Active
                } else {
                    NodeStatus::Pending
                };
                TasteNode {
                    id: id.clone(),
                    scope,
                    status,
                    node_type,
                    label: trimmed_label,
                    payload: payload.to_owned(),
                    confidence,
                    updated_at: now,
                }
            }
        };
        upsert_node(&transaction, &node)?;

        let mut project_nodes: BTreeMap<String, TasteNode> = BTreeMap::new();
        let mut project_edges: Vec<TasteEdge> = Vec::new();
        let mut cross_layer_target: Option<String> = None;

        if let Some(relation) = relation {
            let target = target_id
                .ok_or_else(|| OcodeError::Invalid("relation requires target_id".into()))?;
            if target_in_same_db {
                let mut target_node = get_node(&transaction, target)?
                    .ok_or_else(|| OcodeError::NotFound(format!("taste node {target}")))?;
                let target_changed = relation == EdgeRelation::Overrides;
                if target_changed {
                    target_node.confidence *= OVERRIDE_CONFIDENCE_FACTOR;
                    target_node.updated_at = now;
                    upsert_node(&transaction, &target_node)?;
                }
                let edge = TasteEdge {
                    src: node.id.clone(),
                    dst: target_node.id.clone(),
                    relation,
                    weight: 1.0,
                    created_at: now,
                };
                upsert_edge(&transaction, &edge)?;
                if target_node.id == node.id {
                    node = target_node.clone();
                }
                if scope == TasteScope::Project {
                    if node.status != NodeStatus::Pending {
                        project_nodes.insert(node.id.clone(), node.clone());
                    }
                    if target_changed && target_node.status != NodeStatus::Pending {
                        project_nodes.insert(target_node.id.clone(), target_node.clone());
                    }
                    if node.status != NodeStatus::Pending
                        && target_node.status != NodeStatus::Pending
                    {
                        project_edges.push(edge);
                    }
                }
            } else if relation == EdgeRelation::Overrides {
                cross_layer_target = Some(target.to_owned());
            }
        }

        if promoted_from_pending && scope == TasteScope::Project {
            for edge in active_edges_for_node(&transaction, &node.id)? {
                let already_present = project_edges.iter().any(|existing| {
                    existing.src == edge.src
                        && existing.dst == edge.dst
                        && existing.relation == edge.relation
                });
                if !already_present {
                    project_edges.push(edge);
                }
            }
        }

        transaction.commit().map_err(map_sqlite)?;

        let mut other_project_node: Option<TasteNode> = None;
        if let Some(target) = cross_layer_target {
            let other_scope = match scope {
                TasteScope::Global => TasteScope::Project,
                TasteScope::Project => TasteScope::Global,
            };
            let mut other_connection = open_connection(other_db_path)?;
            let other_transaction = other_connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(map_sqlite)?;
            let mut target_node = get_node(&other_transaction, &target)?
                .ok_or_else(|| OcodeError::NotFound(format!("taste node {target}")))?;
            target_node.confidence *= OVERRIDE_CONFIDENCE_FACTOR;
            target_node.updated_at = now;
            upsert_node(&other_transaction, &target_node)?;
            other_transaction.commit().map_err(map_sqlite)?;
            if other_scope == TasteScope::Project && target_node.status != NodeStatus::Pending {
                other_project_node = Some(target_node);
            }
        }

        if scope == TasteScope::Project && node.status != NodeStatus::Pending {
            project_nodes.insert(node.id.clone(), node.clone());
        }
        if let Some(target_node) = other_project_node {
            project_nodes.insert(target_node.id.clone(), target_node);
        }
        for project_node in project_nodes.values() {
            append_graph_event(&self.project_graph_path, &node_event(project_node)?)?;
        }
        for edge in &project_edges {
            append_graph_event(&self.project_graph_path, &edge_event(edge)?)?;
        }
        if !project_nodes.is_empty() || !project_edges.is_empty() {
            self.export_md_if_enabled()?;
        }

        let outcome = if was_existing {
            RecordOutcome::Deduplicated(node)
        } else if node.status == NodeStatus::Active {
            RecordOutcome::Written(node)
        } else {
            RecordOutcome::Pending(node)
        };
        Ok(outcome)
    }

    pub fn record_event(&self, mut event: TasteEvent) -> Result<()> {
        if event.event_id.is_empty() {
            event.event_id = uuid::Uuid::now_v7().to_string();
        }
        let mut connection = open_connection(&self.project_local_db_path)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;
        transaction
            .execute(
                "INSERT INTO events (event_id, source, diff_ref, raw_note, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(event_id) DO UPDATE SET
                     source = excluded.source,
                     diff_ref = excluded.diff_ref,
                     raw_note = excluded.raw_note,
                     created_at = excluded.created_at",
                params![
                    &event.event_id,
                    &event.source,
                    event.diff_ref.as_deref(),
                    &event.raw_note,
                    event.created_at,
                ],
            )
            .map_err(map_sqlite)?;
        transaction.commit().map_err(map_sqlite)?;
        append_graph_event(&self.project_graph_path, &taste_event(&event)?)?;
        Ok(())
    }

    pub fn query(
        &self,
        query: &str,
        path_scope: Option<&str>,
        max_tokens: u32,
    ) -> Result<Vec<TasteNode>> {
        if max_tokens == 0 {
            return Ok(Vec::new());
        }
        let query_tokens = query::query_tokens(query);
        let mut scored = Vec::new();
        for db_path in [&self.project_local_db_path, &self.global_db_path] {
            let connection = open_connection(db_path)?;
            let sql = format!("SELECT {NODE_COLUMNS} FROM nodes WHERE status = 'active'");
            let mut nodes = query_nodes(&connection, &sql)?;
            if let Some(path_scope) = path_scope {
                let edges = query_edges(&connection)?;
                nodes = query::filter_by_path_scope(nodes, &edges, path_scope);
            }
            for node in nodes {
                if let Some(item) = query::score_node(node, &query_tokens) {
                    scored.push(item);
                }
            }
        }
        query::sort_scored(&mut scored);
        let mut selected = Vec::new();
        let mut used = 0u32;
        for item in scored {
            let cost = query::node_tokens(&item.node);
            if used.saturating_add(cost) <= max_tokens {
                used += cost;
                selected.push(item.node);
            }
        }
        Ok(selected)
    }

    pub fn review(&self, node_id: &str, approve: bool) -> Result<()> {
        if self.review_project(node_id, approve)? {
            return Ok(());
        }
        if self.review_global(node_id, approve)? {
            return Ok(());
        }
        Err(OcodeError::NotFound(format!("taste node {node_id}")))
    }

    fn review_project(&self, node_id: &str, approve: bool) -> Result<bool> {
        let mut connection = open_connection(&self.project_local_db_path)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;
        let Some(mut node) = get_node(&transaction, node_id)? else {
            return Ok(false);
        };
        let mut append_node: Option<TasteNode> = None;
        let mut append_edges: Vec<TasteEdge> = Vec::new();
        let mut restored_nodes: Vec<TasteNode> = Vec::new();
        let mut changed_active = false;
        match (approve, node.status) {
            (true, NodeStatus::Pending) | (true, NodeStatus::Superseded) => {
                node.status = NodeStatus::Active;
                node.updated_at = now_millis();
                upsert_node(&transaction, &node)?;
                append_node = Some(node.clone());
                append_edges = active_edges_for_node(&transaction, node_id)?;
                changed_active = true;
            }
            (true, NodeStatus::Active) => {}
            (false, NodeStatus::Pending) => {
                for target_id in override_targets(&transaction, node_id)? {
                    if let Some(mut target) = get_node(&transaction, &target_id)? {
                        target.confidence /= OVERRIDE_CONFIDENCE_FACTOR;
                        target.updated_at = now_millis();
                        upsert_node(&transaction, &target)?;
                        if target.status != NodeStatus::Pending {
                            restored_nodes.push(target);
                        }
                    }
                }
                transaction
                    .execute(
                        "DELETE FROM edges WHERE src = ?1 OR dst = ?1",
                        params![node_id],
                    )
                    .map_err(map_sqlite)?;
                transaction
                    .execute("DELETE FROM nodes WHERE id = ?1", params![node_id])
                    .map_err(map_sqlite)?;
            }
            (false, NodeStatus::Active) => {
                node.status = NodeStatus::Superseded;
                node.updated_at = now_millis();
                upsert_node(&transaction, &node)?;
                append_node = Some(node);
                changed_active = true;
            }
            (false, NodeStatus::Superseded) => {}
        }
        transaction.commit().map_err(map_sqlite)?;
        if let Some(node) = append_node {
            append_graph_event(&self.project_graph_path, &node_event(&node)?)?;
        }
        for edge in &append_edges {
            append_graph_event(&self.project_graph_path, &edge_event(edge)?)?;
        }
        for node in &restored_nodes {
            append_graph_event(&self.project_graph_path, &node_event(node)?)?;
            if node.status == NodeStatus::Active {
                changed_active = true;
            }
        }
        if changed_active {
            self.export_md_if_enabled()?;
        }
        Ok(true)
    }

    fn review_global(&self, node_id: &str, approve: bool) -> Result<bool> {
        let mut connection = open_connection(&self.global_db_path)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;
        let Some(mut node) = get_node(&transaction, node_id)? else {
            return Ok(false);
        };
        match (approve, node.status) {
            (true, NodeStatus::Pending) | (true, NodeStatus::Superseded) => {
                node.status = NodeStatus::Active;
                node.updated_at = now_millis();
                upsert_node(&transaction, &node)?;
            }
            (true, NodeStatus::Active) => {}
            (false, NodeStatus::Pending) => {
                for target_id in override_targets(&transaction, node_id)? {
                    if let Some(mut target) = get_node(&transaction, &target_id)? {
                        target.confidence /= OVERRIDE_CONFIDENCE_FACTOR;
                        target.updated_at = now_millis();
                        upsert_node(&transaction, &target)?;
                    }
                }
                transaction
                    .execute(
                        "DELETE FROM edges WHERE src = ?1 OR dst = ?1",
                        params![node_id],
                    )
                    .map_err(map_sqlite)?;
                transaction
                    .execute("DELETE FROM nodes WHERE id = ?1", params![node_id])
                    .map_err(map_sqlite)?;
            }
            (false, NodeStatus::Active) => {
                node.status = NodeStatus::Superseded;
                node.updated_at = now_millis();
                upsert_node(&transaction, &node)?;
            }
            (false, NodeStatus::Superseded) => {}
        }
        transaction.commit().map_err(map_sqlite)?;
        Ok(true)
    }

    pub fn pending(&self) -> Result<Vec<TasteNode>> {
        let mut nodes = Vec::new();
        for db_path in [&self.project_local_db_path, &self.global_db_path] {
            let connection = open_connection(db_path)?;
            let sql = format!(
                "SELECT {NODE_COLUMNS} FROM nodes WHERE status = 'pending'
                 ORDER BY updated_at DESC, id ASC"
            );
            nodes.extend(query_nodes(&connection, &sql)?);
        }
        Ok(nodes)
    }

    pub fn export_md(&self) -> Result<String> {
        let connection = open_connection(&self.project_local_db_path)?;
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM nodes WHERE status = 'active'
             ORDER BY type, label, id"
        );
        let nodes = query_nodes(&connection, &sql)?;
        Ok(render_md(&nodes))
    }

    fn export_md_if_enabled(&self) -> Result<()> {
        if !self.config.auto_export_md {
            return Ok(());
        }
        let markdown = self.export_md()?;
        if let Some(parent) = self.project_md_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.project_md_path, markdown)?;
        Ok(())
    }

    pub fn materialize_project(&self) -> Result<()> {
        let graph_text = match std::fs::read_to_string(&self.project_graph_path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let events = dedupe_events(parse_jsonl(&graph_text)?);

        let mut connection = open_connection(&self.project_local_db_path)?;
        create_schema(&connection)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(map_sqlite)?;

        let pending_nodes = query_nodes(
            &transaction,
            &format!("SELECT {NODE_COLUMNS} FROM nodes WHERE status = 'pending'"),
        )?;
        let pending_ids: BTreeSet<String> =
            pending_nodes.iter().map(|node| node.id.clone()).collect();
        let pending_edges: Vec<TasteEdge> = query_edges(&transaction)?
            .into_iter()
            .filter(|edge| pending_ids.contains(&edge.src) || pending_ids.contains(&edge.dst))
            .collect();

        transaction
            .execute("DELETE FROM edges", [])
            .map_err(map_sqlite)?;
        transaction
            .execute("DELETE FROM nodes", [])
            .map_err(map_sqlite)?;
        transaction
            .execute("DELETE FROM events", [])
            .map_err(map_sqlite)?;

        let mut nodes: BTreeMap<String, TasteNode> = BTreeMap::new();
        let mut edges: BTreeMap<(String, String, String), TasteEdge> = BTreeMap::new();
        let mut taste_events: BTreeMap<String, TasteEvent> = BTreeMap::new();
        for event in &events {
            match event.kind.as_str() {
                "node" => {
                    let node: TasteNode =
                        serde_json::from_value(event.payload.clone()).map_err(|error| {
                            OcodeError::Taste(format!(
                                "invalid node event {}: {error}",
                                event.event_id
                            ))
                        })?;
                    nodes.insert(node.id.clone(), node);
                }
                "edge" => {
                    let edge: TasteEdge =
                        serde_json::from_value(event.payload.clone()).map_err(|error| {
                            OcodeError::Taste(format!(
                                "invalid edge event {}: {error}",
                                event.event_id
                            ))
                        })?;
                    let key = (
                        edge.src.clone(),
                        edge.dst.clone(),
                        relation_str(edge.relation).to_string(),
                    );
                    edges.insert(key, edge);
                }
                "event" => {
                    let taste_event: TasteEvent = serde_json::from_value(event.payload.clone())
                        .map_err(|error| {
                            OcodeError::Taste(format!(
                                "invalid taste event {}: {error}",
                                event.event_id
                            ))
                        })?;
                    taste_events.insert(taste_event.event_id.clone(), taste_event);
                }
                other => {
                    return Err(OcodeError::Taste(format!(
                        "unknown graph event kind {other:?}"
                    )));
                }
            }
        }

        for node in nodes.values() {
            upsert_node(&transaction, node)?;
        }
        for node in &pending_nodes {
            if !nodes.contains_key(&node.id) {
                upsert_node(&transaction, node)?;
            }
        }
        let mut existing_ids: BTreeSet<String> = nodes.keys().cloned().collect();
        for node in &pending_nodes {
            if !nodes.contains_key(&node.id) {
                existing_ids.insert(node.id.clone());
            }
        }
        let mut edge_keys: BTreeSet<(String, String, String)> = BTreeSet::new();
        for (key, edge) in &edges {
            if !existing_ids.contains(&edge.src) || !existing_ids.contains(&edge.dst) {
                return Err(OcodeError::Taste(format!(
                    "edge {} -> {} references a missing node",
                    edge.src, edge.dst
                )));
            }
            upsert_edge(&transaction, edge)?;
            edge_keys.insert(key.clone());
        }
        for edge in &pending_edges {
            let key = (
                edge.src.clone(),
                edge.dst.clone(),
                relation_str(edge.relation).to_string(),
            );
            if edge_keys.contains(&key)
                || !existing_ids.contains(&edge.src)
                || !existing_ids.contains(&edge.dst)
            {
                continue;
            }
            upsert_edge(&transaction, edge)?;
            edge_keys.insert(key);
        }
        for taste_event in taste_events.values() {
            transaction
                .execute(
                    "INSERT INTO events (event_id, source, diff_ref, raw_note, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(event_id) DO UPDATE SET
                         source = excluded.source,
                         diff_ref = excluded.diff_ref,
                         raw_note = excluded.raw_note,
                         created_at = excluded.created_at",
                    params![
                        &taste_event.event_id,
                        &taste_event.source,
                        taste_event.diff_ref.as_deref(),
                        &taste_event.raw_note,
                        taste_event.created_at,
                    ],
                )
                .map_err(map_sqlite)?;
        }
        transaction.commit().map_err(map_sqlite)?;
        self.export_md_if_enabled()?;
        Ok(())
    }

    pub fn subgraph(&self, root_id: &str, depth: u32) -> Result<(Vec<TasteNode>, Vec<TasteEdge>)> {
        let db_path =
            if get_node(&open_connection(&self.project_local_db_path)?, root_id)?.is_some() {
                &self.project_local_db_path
            } else if get_node(&open_connection(&self.global_db_path)?, root_id)?.is_some() {
                &self.global_db_path
            } else {
                return Err(OcodeError::NotFound(format!("taste node {root_id}")));
            };
        let connection = open_connection(db_path)?;
        let mut statement = connection
            .prepare(
                "WITH RECURSIVE reach(id, depth) AS (
                     SELECT ?1, 0
                     UNION
                     SELECT CASE WHEN e.src = reach.id THEN e.dst ELSE e.src END,
                            reach.depth + 1
                     FROM edges e
                     JOIN reach ON e.src = reach.id OR e.dst = reach.id
                     WHERE reach.depth < ?2
                 )
                 SELECT DISTINCT id FROM reach ORDER BY id",
            )
            .map_err(map_sqlite)?;
        let ids: Vec<String> = statement
            .query_map(params![root_id, depth as i64], |row| row.get(0))
            .map_err(map_sqlite)?
            .collect::<std::result::Result<Vec<String>, _>>()
            .map_err(map_sqlite)?;
        let placeholders = vec!["?"; ids.len()].join(",");
        let node_sql =
            format!("SELECT {NODE_COLUMNS} FROM nodes WHERE id IN ({placeholders}) ORDER BY id");
        let nodes = query_nodes_in(&connection, &node_sql, &ids)?;
        let id_set: HashSet<String> = ids.into_iter().collect();
        let mut edges: Vec<TasteEdge> = query_edges(&connection)?
            .into_iter()
            .filter(|edge| id_set.contains(&edge.src) && id_set.contains(&edge.dst))
            .collect();
        edges.sort_by(|a, b| {
            (a.src.as_str(), a.dst.as_str(), relation_str(a.relation)).cmp(&(
                b.src.as_str(),
                b.dst.as_str(),
                relation_str(b.relation),
            ))
        });
        Ok((nodes, edges))
    }
}
