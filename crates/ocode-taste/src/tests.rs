use std::fs;
use std::path::{Path, PathBuf};
use std::thread;

use ocode_config::TasteConfig;
use ocode_core::{
    EdgeRelation, NodeStatus, NodeType, OcodeError, TasteEvent, TasteNode, TasteScope, WriteMode,
};
use rusqlite::Connection;

use super::*;

fn config_for(root: &Path) -> TasteConfig {
    TasteConfig {
        global_db: root.join("global/taste.db").to_string_lossy().into_owned(),
        project_graph: ".ocode/taste.graph.jsonl".into(),
        project_md: ".ocode/taste.md".into(),
        project_local_db: ".ocode/local.db".into(),
        project_write_mode: WriteMode::Propose,
        global_write_mode: WriteMode::Auto,
        context_token_budget: 450,
        auto_export_md: true,
    }
}

fn open_store(root: &Path, project_mode: WriteMode, global_mode: WriteMode) -> TasteStore {
    let mut config = config_for(root);
    config.project_write_mode = project_mode;
    config.global_write_mode = global_mode;
    TasteStore::open(&config, root).unwrap()
}

fn project_graph(root: &Path) -> PathBuf {
    root.join(".ocode/taste.graph.jsonl")
}

fn project_md(root: &Path) -> PathBuf {
    root.join(".ocode/taste.md")
}

fn project_db(root: &Path) -> PathBuf {
    root.join(".ocode/local.db")
}

fn global_db(root: &Path) -> PathBuf {
    root.join("global/taste.db")
}

fn jsonl_lines(path: &Path) -> Vec<serde_json::Value> {
    match fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read {}: {error}", path.display()),
    }
}

fn sqlite_count(path: &Path, table: &str) -> i64 {
    let connection = Connection::open(path).unwrap();
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

fn read_events(path: &Path) -> Vec<(String, String, Option<String>, String, i64)> {
    let connection = Connection::open(path).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT event_id, source, diff_ref, raw_note, created_at
             FROM events ORDER BY event_id",
        )
        .unwrap();
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .unwrap();
    rows.map(|row| row.unwrap()).collect()
}

fn written(outcome: RecordOutcome) -> TasteNode {
    match outcome {
        RecordOutcome::Written(node) => node,
        other => panic!("expected Written, got {other:?}"),
    }
}

fn pending(outcome: RecordOutcome) -> TasteNode {
    match outcome {
        RecordOutcome::Pending(node) => node,
        other => panic!("expected Pending, got {other:?}"),
    }
}

fn deduplicated(outcome: RecordOutcome) -> TasteNode {
    match outcome {
        RecordOutcome::Deduplicated(node) => node,
        other => panic!("expected Deduplicated, got {other:?}"),
    }
}

#[test]
fn auto_global_db_path_resolves_to_app_data_dir() {
    let dir = tempfile::tempdir().unwrap();
    let resolved = ocode_config::global_taste_db_path("auto", dir.path());
    assert_eq!(resolved, ocode_config::app_data_dir().join("taste.db"));
}

#[test]
fn node_id_is_deterministic_and_normalizes_label() {
    let first = node_id(TasteScope::Project, NodeType::Convention, "  Use   Tabs  ");
    let second = node_id(TasteScope::Project, NodeType::Convention, "use tabs");
    assert_eq!(first, second);
    assert_eq!(first.len(), 64);
    assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
    let expected = blake3::hash(b"projectconventionuse tabs")
        .to_hex()
        .to_string();
    assert_eq!(first, expected);
    assert_ne!(
        first,
        node_id(TasteScope::Global, NodeType::Convention, "use tabs")
    );
    assert_ne!(
        first,
        node_id(TasteScope::Project, NodeType::Preference, "use tabs")
    );
    assert_ne!(
        first,
        node_id(TasteScope::Project, NodeType::Convention, "use spaces")
    );
}

#[test]
fn record_node_deduplicates_by_normalized_label_and_updates_last_write_wins() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let first = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "payload one",
                0.6,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(first.status, NodeStatus::Active);
    assert_eq!(first.label, "Use tabs");

    let second = deduplicated(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "  use   TABS ",
                "payload two",
                0.9,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(second.id, first.id);
    assert_eq!(second.payload, "payload two");
    assert_eq!(second.confidence, 0.9);
    assert_eq!(second.label, "use   TABS");
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 1);
    assert_eq!(jsonl_lines(&project_graph(dir.path())).len(), 2);

    store.materialize_project().unwrap();
    let (nodes, _) = store.subgraph(&first.id, 0).unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].payload, "payload two");
    assert_eq!(nodes[0].confidence, 0.9);
}

#[test]
fn propose_mode_keeps_nodes_out_of_jsonl_until_approved_and_reject_keeps_them_out() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    assert_eq!(store.export_md().unwrap(), "# Taste\n");
    let proposed = pending(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Preference,
                "Use tabs",
                "tabs for indentation",
                0.7,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(proposed.status, NodeStatus::Pending);
    assert!(jsonl_lines(&project_graph(dir.path())).is_empty());
    assert_eq!(store.pending().unwrap().len(), 1);
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 1);

    store.review(&proposed.id, true).unwrap();
    let lines = jsonl_lines(&project_graph(dir.path()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["kind"], "node");
    assert_eq!(lines[0]["payload"]["id"], proposed.id);
    assert_eq!(lines[0]["payload"]["status"], "active");
    assert!(store.pending().unwrap().is_empty());
    let (nodes, _) = store.subgraph(&proposed.id, 0).unwrap();
    assert_eq!(nodes[0].status, NodeStatus::Active);
    assert!(store.export_md().unwrap().contains("Use tabs"));
    store.review(&proposed.id, true).unwrap();
    assert!(matches!(
        store.review("missing-node", true).unwrap_err(),
        OcodeError::NotFound(_)
    ));

    let rejected = pending(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Preference,
                "Use spaces",
                "spaces for indentation",
                0.7,
                None,
                None,
            )
            .unwrap(),
    );
    store.review(&rejected.id, false).unwrap();
    assert!(store.pending().unwrap().is_empty());
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 1);
    assert_eq!(jsonl_lines(&project_graph(dir.path())).len(), 1);
    store.materialize_project().unwrap();
    assert!(store.subgraph(&rejected.id, 0).is_err());
    assert!(store.subgraph(&proposed.id, 0).is_ok());

    let target = pending(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Target rule",
                "target payload",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let source = pending(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Source rule",
                "source payload",
                0.8,
                Some(EdgeRelation::Overrides),
                Some(&target.id),
            )
            .unwrap(),
    );
    assert_eq!(sqlite_count(&project_db(dir.path()), "edges"), 1);
    store.review(&source.id, false).unwrap();
    assert_eq!(sqlite_count(&project_db(dir.path()), "edges"), 0);
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 2);
}

#[test]
fn auto_mode_writes_project_nodes_to_jsonl_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let node = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs for indentation",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let lines = jsonl_lines(&project_graph(dir.path()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["kind"], "node");
    assert_eq!(lines[0]["payload"]["id"], node.id);
    assert_eq!(lines[0]["payload"]["status"], "active");
    assert!(
        lines[0]["event_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(project_md(dir.path()).exists());
    assert!(
        fs::read_to_string(project_md(dir.path()))
            .unwrap()
            .contains("Use tabs")
    );

    let updated = deduplicated(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "use tabs",
                "tabs everywhere",
                0.95,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(updated.id, node.id);
    assert_eq!(jsonl_lines(&project_graph(dir.path())).len(), 2);

    fs::remove_file(project_db(dir.path())).unwrap();
    store.materialize_project().unwrap();
    let (nodes, _) = store.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes[0].payload, "tabs everywhere");
    assert_eq!(nodes[0].confidence, 0.95);
}

#[test]
fn global_layer_writes_directly_to_taste_db() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    let node = written(
        store
            .record_node(
                TasteScope::Global,
                NodeType::Preference,
                "Prefer rg",
                "use rg over grep",
                0.9,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(node.scope, TasteScope::Global);
    assert_eq!(node.status, NodeStatus::Active);
    assert!(global_db(dir.path()).exists());
    assert_eq!(sqlite_count(&global_db(dir.path()), "nodes"), 1);
    assert!(jsonl_lines(&project_graph(dir.path())).is_empty());
    assert!(store.pending().unwrap().is_empty());
    let (nodes, _) = store.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].label, "Prefer rg");

    store.review(&node.id, false).unwrap();
    let (nodes, _) = store.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes[0].status, NodeStatus::Superseded);
    assert!(store.query("rg", None, 450).unwrap().is_empty());
}

#[test]
fn global_propose_mode_requires_review() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Propose);
    let node = pending(
        store
            .record_node(
                TasteScope::Global,
                NodeType::Preference,
                "Global pending",
                "payload",
                0.5,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(store.pending().unwrap().len(), 1);
    store.review(&node.id, true).unwrap();
    assert!(store.pending().unwrap().is_empty());
    let (nodes, _) = store.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes[0].status, NodeStatus::Active);

    let rejected = pending(
        store
            .record_node(
                TasteScope::Global,
                NodeType::Preference,
                "Global reject",
                "payload",
                0.5,
                None,
                None,
            )
            .unwrap(),
    );
    store.review(&rejected.id, false).unwrap();
    assert!(store.subgraph(&rejected.id, 0).is_err());
}

#[test]
fn overrides_lowers_target_confidence_and_adds_edge_without_deleting_history() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let target = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use unwrap",
                "unwrap everywhere",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let override_node = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::AntiPattern,
                "Never unwrap",
                "propagate errors",
                0.9,
                Some(EdgeRelation::Overrides),
                Some(&target.id),
            )
            .unwrap(),
    );
    let (nodes, edges) = store.subgraph(&target.id, 1).unwrap();
    assert_eq!(nodes.len(), 2);
    let target_after = nodes.iter().find(|node| node.id == target.id).unwrap();
    assert_eq!(target_after.status, NodeStatus::Active);
    assert!((target_after.confidence - 0.4).abs() < 1e-9);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].src, override_node.id);
    assert_eq!(edges[0].dst, target.id);
    assert_eq!(edges[0].relation, EdgeRelation::Overrides);

    let refined = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Preference,
                "Use thiserror",
                "errors via thiserror",
                0.7,
                Some(EdgeRelation::Refines),
                Some(&override_node.id),
            )
            .unwrap(),
    );
    let (_, edges) = store.subgraph(&override_node.id, 1).unwrap();
    assert_eq!(edges.len(), 2);
    assert!(edges.iter().any(|edge| {
        edge.src == refined.id
            && edge.dst == override_node.id
            && edge.relation == EdgeRelation::Refines
    }));
    let (nodes, _) = store.subgraph(&override_node.id, 0).unwrap();
    assert_eq!(nodes[0].confidence, 0.9);

    store.materialize_project().unwrap();
    let (nodes, edges) = store.subgraph(&target.id, 2).unwrap();
    assert_eq!(nodes.len(), 3);
    let target_after = nodes.iter().find(|node| node.id == target.id).unwrap();
    assert!((target_after.confidence - 0.4).abs() < 1e-9);
    assert_eq!(edges.len(), 2);
}

#[test]
fn relation_requires_existing_target_and_leaves_source_unwritten_on_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let error = store
        .record_node(
            TasteScope::Project,
            NodeType::Preference,
            "Orphan",
            "payload",
            0.5,
            Some(EdgeRelation::Overrides),
            None,
        )
        .unwrap_err();
    assert!(matches!(error, OcodeError::Invalid(_)));
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 0);

    let error = store
        .record_node(
            TasteScope::Project,
            NodeType::Preference,
            "Orphan",
            "payload",
            0.5,
            Some(EdgeRelation::Overrides),
            Some("missing-id"),
        )
        .unwrap_err();
    assert!(matches!(error, OcodeError::NotFound(_)));
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 0);
    assert!(jsonl_lines(&project_graph(dir.path())).is_empty());
}

#[test]
fn merge_jsonl_is_deterministic_and_order_independent() {
    let a = concat!(
        r#"{"event_id":"e1","kind":"node","payload":{"v":"a"},"updated_at":100}"#,
        "\n",
        r#"{"event_id":"e2","kind":"node","payload":{"v":"b"},"updated_at":200}"#,
        "\n",
    );
    let b = concat!(
        r#"{"event_id":"e1","kind":"node","payload":{"v":"c"},"updated_at":150}"#,
        "\n",
        r#"{"event_id":"e3","kind":"node","payload":{"v":"d"},"updated_at":50}"#,
        "\n",
        r#"{"event_id":"e2","kind":"node","payload":{"v":"b"},"updated_at":200}"#,
        "\n",
    );
    let ab = merge_jsonl(a, b).unwrap();
    let ba = merge_jsonl(b, a).unwrap();
    assert_eq!(ab, ba);
    let lines: Vec<serde_json::Value> = ab
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["event_id"], "e3");
    assert_eq!(lines[1]["event_id"], "e1");
    assert_eq!(lines[1]["payload"]["v"], "c");
    assert_eq!(lines[2]["event_id"], "e2");
    assert_eq!(merge_jsonl("", "").unwrap(), "");
    assert!(merge_jsonl("not json", "").is_err());

    let x = r#"{"event_id":"tie","kind":"node","payload":{"v":"x"},"updated_at":10}"#;
    let y = r#"{"event_id":"tie","kind":"node","payload":{"v":"y"},"updated_at":10}"#;
    assert_eq!(merge_jsonl(x, y).unwrap(), merge_jsonl(y, x).unwrap());
}

#[test]
fn materialize_rebuilds_local_db_and_taste_md_and_preserves_pending() {
    let dir = tempfile::tempdir().unwrap();
    let auto_store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let target = written(
        auto_store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let override_node = written(
        auto_store
            .record_node(
                TasteScope::Project,
                NodeType::AntiPattern,
                "No spaces",
                "spaces",
                0.9,
                Some(EdgeRelation::Overrides),
                Some(&target.id),
            )
            .unwrap(),
    );
    auto_store
        .record_event(TasteEvent {
            event_id: "evt-1".into(),
            source: "pr_review".into(),
            diff_ref: Some("diff-1".into()),
            raw_note: "review note".into(),
            created_at: 1234,
        })
        .unwrap();
    let md_before = auto_store.export_md().unwrap();
    assert!(md_before.contains("Use tabs"));
    assert!(md_before.contains("No spaces"));

    let propose_store = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    let pending_node = pending(
        propose_store
            .record_node(
                TasteScope::Project,
                NodeType::Preference,
                "Pending rule",
                "pending payload",
                0.5,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(propose_store.pending().unwrap().len(), 1);

    propose_store.materialize_project().unwrap();
    assert!(project_md(dir.path()).exists());
    let md = fs::read_to_string(project_md(dir.path())).unwrap();
    assert!(md.contains("Use tabs"));
    assert!(md.contains("No spaces"));
    assert!(!md.contains("Pending rule"));
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 3);
    assert_eq!(sqlite_count(&project_db(dir.path()), "edges"), 1);
    assert_eq!(sqlite_count(&project_db(dir.path()), "events"), 1);
    assert!(propose_store.subgraph(&pending_node.id, 0).is_ok());

    fs::remove_file(project_db(dir.path())).unwrap();
    fs::remove_file(project_md(dir.path())).unwrap();
    propose_store.materialize_project().unwrap();

    assert!(project_md(dir.path()).exists());
    let md = fs::read_to_string(project_md(dir.path())).unwrap();
    assert!(md.contains("Use tabs"));
    assert!(md.contains("No spaces"));
    assert!(!md.contains("Pending rule"));
    assert_eq!(sqlite_count(&project_db(dir.path()), "nodes"), 2);
    assert_eq!(sqlite_count(&project_db(dir.path()), "edges"), 1);
    assert_eq!(sqlite_count(&project_db(dir.path()), "events"), 1);
    let events = read_events(&project_db(dir.path()));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, "evt-1");
    assert_eq!(events[0].1, "pr_review");
    assert_eq!(events[0].2.as_deref(), Some("diff-1"));
    assert_eq!(events[0].3, "review note");
    assert_eq!(events[0].4, 1234);
    let (nodes, edges) = propose_store.subgraph(&target.id, 2).unwrap();
    assert_eq!(nodes.len(), 2);
    let target_after = nodes.iter().find(|node| node.id == target.id).unwrap();
    assert!((target_after.confidence - 0.4).abs() < 1e-9);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].src, override_node.id);
    assert!(propose_store.subgraph(&pending_node.id, 0).is_err());

    let md_again = propose_store.export_md().unwrap();
    propose_store.materialize_project().unwrap();
    assert_eq!(md_again, propose_store.export_md().unwrap());
}

#[test]
fn materialize_skips_taste_md_when_auto_export_is_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config_for(dir.path());
    config.project_write_mode = WriteMode::Auto;
    config.auto_export_md = false;
    let store = TasteStore::open(&config, dir.path()).unwrap();
    written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    assert!(!project_md(dir.path()).exists());
    store.materialize_project().unwrap();
    assert!(!project_md(dir.path()).exists());
}

#[test]
fn open_materializes_existing_jsonl_when_local_db_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let auto_store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let node = written(
        auto_store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    drop(auto_store);
    fs::remove_file(project_db(dir.path())).unwrap();
    let reopened = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    let (nodes, _) = reopened.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].label, "Use tabs");
}

#[test]
fn subgraph_traverses_edges_up_to_depth_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let a = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "A",
                "a",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let b = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "B",
                "b",
                0.8,
                Some(EdgeRelation::Refines),
                Some(&a.id),
            )
            .unwrap(),
    );
    let c = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "C",
                "c",
                0.8,
                Some(EdgeRelation::Refines),
                Some(&b.id),
            )
            .unwrap(),
    );
    let d = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "D",
                "d",
                0.8,
                Some(EdgeRelation::Refines),
                Some(&c.id),
            )
            .unwrap(),
    );

    let (nodes, edges) = store.subgraph(&a.id, 0).unwrap();
    assert_eq!(
        nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        vec![a.id.as_str()]
    );
    assert!(edges.is_empty());

    let (nodes, edges) = store.subgraph(&a.id, 1).unwrap();
    let mut ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    ids.sort();
    let mut expected = vec![a.id.as_str(), b.id.as_str()];
    expected.sort();
    assert_eq!(ids, expected);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].src, b.id);
    assert_eq!(edges[0].dst, a.id);

    let (nodes, edges) = store.subgraph(&a.id, 2).unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(edges.len(), 2);
    assert!(!nodes.iter().any(|n| n.id == d.id));

    let (nodes, edges) = store.subgraph(&a.id, 3).unwrap();
    assert_eq!(nodes.len(), 4);
    assert_eq!(edges.len(), 3);

    let (nodes, _) = store.subgraph(&c.id, 1).unwrap();
    let mut ids: Vec<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    ids.sort();
    let mut expected = vec![b.id.as_str(), c.id.as_str(), d.id.as_str()];
    expected.sort();
    assert_eq!(ids, expected);
    assert!(matches!(
        store.subgraph("missing-node", 1).unwrap_err(),
        OcodeError::NotFound(_)
    ));
}

#[test]
fn subgraph_handles_cycles_without_looping() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let a = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "A",
                "a",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let b = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "B",
                "b",
                0.8,
                Some(EdgeRelation::Refines),
                Some(&a.id),
            )
            .unwrap(),
    );
    deduplicated(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "A",
                "a",
                0.8,
                Some(EdgeRelation::CausedBy),
                Some(&b.id),
            )
            .unwrap(),
    );
    let (nodes, edges) = store.subgraph(&a.id, 10).unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(edges.len(), 2);
}

#[test]
fn compress_payload_strips_filler_and_preserves_code_paths_identifiers_and_negations() {
    let compressed = compress_payload("Please always use tabs for indentation");
    assert_eq!(compressed, "always use tabs indentation");
    assert!(!compressed.contains("Please"));
    assert!(!compressed.contains(" for "));

    let compressed = compress_payload("Never use unwrap() in src/main.rs");
    assert_eq!(compressed, "Never use unwrap() src/main.rs");
    assert!(compressed.contains("Never"));
    assert!(compressed.contains("unwrap()"));
    assert!(compressed.contains("src/main.rs"));

    let compressed = compress_payload("Do not use `let x = 1;` in production");
    assert_eq!(compressed, "not use `let x = 1;` production");
    assert!(compressed.contains("not"));
    assert!(compressed.contains("`let x = 1;`"));

    let compressed = compress_payload("Use snake_case for identifiers");
    assert_eq!(compressed, "Use snake_case identifiers");

    let compressed = compress_payload("Avoid raw SQL in `src/db.rs`");
    assert_eq!(compressed, "Avoid raw SQL `src/db.rs`");

    let compressed = compress_payload("The API returns JSON");
    assert_eq!(compressed, "API returns JSON");

    let compressed = compress_payload("Don't use var");
    assert_eq!(compressed, "Don't use var");

    let compressed = compress_payload("Make sure to keep tests passing");
    assert_eq!(compressed, "keep tests passing");

    let code = "Use this:\n```rust\nlet x = 1;\n```";
    let compressed = compress_payload(code);
    assert!(compressed.contains("```rust\nlet x = 1;\n```"));

    let compressed = compress_payload("The `is_valid` check is in src/the/main.rs");
    assert_eq!(compressed, "`is_valid` check src/the/main.rs");

    let compressed = compress_payload("let a = 1;");
    assert_eq!(compressed, "let a = 1;");

    assert_eq!(compress_payload(""), "");
    assert_eq!(compress_payload("the a an is are"), "");
}

#[test]
fn query_ranks_project_nodes_before_global_and_respects_budget() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let project_label = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs indentation",
                0.6,
                None,
                None,
            )
            .unwrap(),
    );
    let project_payload = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Spaces",
                "spaces instead of tabs",
                0.9,
                None,
                None,
            )
            .unwrap(),
    );
    let global = written(
        store
            .record_node(
                TasteScope::Global,
                NodeType::Preference,
                "Tabs global",
                "tabs global",
                0.9,
                None,
                None,
            )
            .unwrap(),
    );
    let unrelated = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Line length",
                "100 columns",
                0.9,
                None,
                None,
            )
            .unwrap(),
    );

    let results = store.query("tabs", None, 450).unwrap();
    let ids: Vec<&str> = results.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            project_label.id.as_str(),
            project_payload.id.as_str(),
            global.id.as_str(),
        ]
    );
    assert!(!ids.contains(&unrelated.id.as_str()));

    let results = store.query("tabs", None, 13).unwrap();
    let ids: Vec<&str> = results.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![project_label.id.as_str(), project_payload.id.as_str()]
    );

    let results = store.query("tabs", None, 7).unwrap();
    let ids: Vec<&str> = results.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, vec![project_label.id.as_str()]);

    assert!(store.query("tabs", None, 0).unwrap().is_empty());
    assert!(store.query("nonexistent", None, 450).unwrap().is_empty());
    let all = store.query("", None, 450).unwrap();
    assert!(all.iter().any(|node| node.id == unrelated.id));
}

#[test]
fn query_filters_by_path_scope_node_and_applies_to_edge() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let path_node = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::PathScope,
                "src/api",
                "API handlers",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let rule = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "API errors",
                "return structured errors",
                0.8,
                Some(EdgeRelation::AppliesTo),
                Some(&path_node.id),
            )
            .unwrap(),
    );
    let other = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "UI errors",
                "show toast",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );

    let results = store
        .query("errors", Some("src/api/handler.rs"), 450)
        .unwrap();
    let ids: Vec<&str> = results.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids, vec![rule.id.as_str()]);

    let results = store.query("errors", Some("src/web"), 450).unwrap();
    assert!(results.is_empty());

    let results = store.query("api", Some("src/api/handler.rs"), 450).unwrap();
    let ids: Vec<&str> = results.iter().map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&path_node.id.as_str()));
    assert!(ids.contains(&rule.id.as_str()));
    assert!(!ids.contains(&other.id.as_str()));
}

#[test]
fn four_threads_write_concurrently_to_global_taste_db_without_busy() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|thread_index| {
                let store = &store;
                scope.spawn(move || {
                    for item in 0..20 {
                        let label = format!("Thread {thread_index} rule {item}");
                        let outcome = store
                            .record_node(
                                TasteScope::Global,
                                NodeType::Preference,
                                &label,
                                "concurrent payload",
                                0.6,
                                None,
                                None,
                            )
                            .unwrap();
                        assert!(matches!(outcome, RecordOutcome::Written(_)));
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
    });
    assert_eq!(sqlite_count(&global_db(dir.path()), "nodes"), 80);
}

#[test]
fn record_event_persists_to_jsonl_and_local_db_and_generates_uuid_v7_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    store
        .record_event(TasteEvent {
            event_id: "evt-fixed".into(),
            source: "user_edit".into(),
            diff_ref: None,
            raw_note: "fixed note".into(),
            created_at: 100,
        })
        .unwrap();
    let lines = jsonl_lines(&project_graph(dir.path()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["event_id"], "evt-fixed");
    assert_eq!(lines[0]["kind"], "event");
    assert_eq!(lines[0]["updated_at"], 100);
    assert_eq!(lines[0]["payload"]["raw_note"], "fixed note");
    assert_eq!(sqlite_count(&project_db(dir.path()), "events"), 1);

    store
        .record_event(TasteEvent {
            event_id: String::new(),
            source: "pr_review".into(),
            diff_ref: Some("abc".into()),
            raw_note: "generated id".into(),
            created_at: 200,
        })
        .unwrap();
    let lines = jsonl_lines(&project_graph(dir.path()));
    assert_eq!(lines.len(), 2);
    let generated = lines[1]["event_id"].as_str().unwrap();
    let parsed = uuid::Uuid::parse_str(generated).unwrap();
    assert_eq!(parsed.get_version_num(), 7);
    assert_eq!(sqlite_count(&project_db(dir.path()), "events"), 2);

    fs::remove_file(project_db(dir.path())).unwrap();
    store.materialize_project().unwrap();
    let events = read_events(&project_db(dir.path()));
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .any(|event| event.0 == "evt-fixed" && event.3 == "fixed note")
    );
}

#[test]
fn rejecting_an_active_project_node_marks_it_superseded_and_removes_it_from_md() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let node = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    assert!(store.export_md().unwrap().contains("Use tabs"));
    store.review(&node.id, false).unwrap();
    let (nodes, _) = store.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes[0].status, NodeStatus::Superseded);
    assert!(!store.export_md().unwrap().contains("Use tabs"));
    let lines = jsonl_lines(&project_graph(dir.path()));
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[1]["payload"]["status"], "superseded");
    store.materialize_project().unwrap();
    let (nodes, _) = store.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes[0].status, NodeStatus::Superseded);
    assert!(store.query("tabs", None, 450).unwrap().is_empty());
    store.review(&node.id, false).unwrap();
}

#[test]
fn rejecting_a_pending_override_restores_target_confidence_and_removes_edge() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    let target = pending(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Target",
                "target",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let source = pending(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Source",
                "source",
                0.8,
                Some(EdgeRelation::Overrides),
                Some(&target.id),
            )
            .unwrap(),
    );
    let (nodes, _) = store.subgraph(&target.id, 0).unwrap();
    assert!((nodes[0].confidence - 0.4).abs() < 1e-9);
    store.review(&source.id, false).unwrap();
    let (nodes, _) = store.subgraph(&target.id, 0).unwrap();
    assert!((nodes[0].confidence - 0.8).abs() < 1e-9);
    assert_eq!(sqlite_count(&project_db(dir.path()), "edges"), 0);
    assert!(store.subgraph(&source.id, 0).is_err());
}

#[test]
fn updating_a_superseded_project_node_appends_to_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let node = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    store.review(&node.id, false).unwrap();
    let updated = deduplicated(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs updated",
                0.7,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(updated.status, NodeStatus::Superseded);
    let lines = jsonl_lines(&project_graph(dir.path()));
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[2]["payload"]["status"], "superseded");
    assert_eq!(lines[2]["payload"]["payload"], "tabs updated");
    store.materialize_project().unwrap();
    let (nodes, _) = store.subgraph(&node.id, 0).unwrap();
    assert_eq!(nodes[0].payload, "tabs updated");
    assert_eq!(nodes[0].status, NodeStatus::Superseded);
}

#[test]
fn cross_layer_override_lowers_target_confidence_in_its_own_layer() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let global = written(
        store
            .record_node(
                TasteScope::Global,
                NodeType::Preference,
                "Global rule",
                "global",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let project = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Project rule",
                "project",
                0.9,
                Some(EdgeRelation::Overrides),
                Some(&global.id),
            )
            .unwrap(),
    );
    let (nodes, _) = store.subgraph(&global.id, 0).unwrap();
    assert_eq!(nodes[0].id, global.id);
    assert!((nodes[0].confidence - 0.4).abs() < 1e-9);
    assert_eq!(project.status, NodeStatus::Active);
}

#[test]
fn cross_layer_non_override_relation_writes_source_without_edge() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let global = written(
        store
            .record_node(
                TasteScope::Global,
                NodeType::Preference,
                "Global rule",
                "global",
                0.8,
                None,
                None,
            )
            .unwrap(),
    );
    let project = written(
        store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Project rule",
                "project",
                0.9,
                Some(EdgeRelation::Refines),
                Some(&global.id),
            )
            .unwrap(),
    );
    assert_eq!(project.status, NodeStatus::Active);
    let (_, edges) = store.subgraph(&global.id, 1).unwrap();
    assert!(edges.is_empty());
}

#[test]
fn materialize_rejects_invalid_jsonl_and_unknown_event_kind_and_missing_edge_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    fs::create_dir_all(dir.path().join(".ocode")).unwrap();
    fs::write(project_graph(dir.path()), "not json\n").unwrap();
    assert!(store.materialize_project().is_err());

    let unknown = serde_json::json!({
        "event_id": "e1",
        "kind": "mystery",
        "payload": {},
        "updated_at": 1
    });
    fs::write(project_graph(dir.path()), format!("{unknown}\n")).unwrap();
    assert!(store.materialize_project().is_err());

    let missing_edge = serde_json::json!({
        "event_id": "e2",
        "kind": "edge",
        "payload": {
            "src": "a",
            "dst": "b",
            "relation": "refines",
            "weight": 1.0,
            "created_at": 1
        },
        "updated_at": 1
    });
    fs::write(project_graph(dir.path()), format!("{missing_edge}\n")).unwrap();
    assert!(store.materialize_project().is_err());
}

#[test]
fn recording_a_pending_node_in_auto_mode_promotes_it_and_writes_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let propose_store = open_store(dir.path(), WriteMode::Propose, WriteMode::Auto);
    let node = pending(
        propose_store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs",
                0.6,
                None,
                None,
            )
            .unwrap(),
    );
    assert!(jsonl_lines(&project_graph(dir.path())).is_empty());
    drop(propose_store);
    let auto_store = open_store(dir.path(), WriteMode::Auto, WriteMode::Auto);
    let updated = deduplicated(
        auto_store
            .record_node(
                TasteScope::Project,
                NodeType::Convention,
                "Use tabs",
                "tabs updated",
                0.9,
                None,
                None,
            )
            .unwrap(),
    );
    assert_eq!(updated.id, node.id);
    assert_eq!(updated.status, NodeStatus::Active);
    let lines = jsonl_lines(&project_graph(dir.path()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["payload"]["status"], "active");
}
