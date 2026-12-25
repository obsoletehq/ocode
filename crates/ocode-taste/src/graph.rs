use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use ocode_core::{OcodeError, Result, TasteEdge, TasteEvent, TasteNode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct GraphEvent {
    pub event_id: String,
    pub kind: String,
    pub payload: serde_json::Value,
    pub updated_at: i64,
}

pub(crate) fn parse_jsonl(text: &str) -> Result<Vec<GraphEvent>> {
    let mut events = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let event: GraphEvent = serde_json::from_str(trimmed).map_err(|error| {
            OcodeError::Taste(format!("invalid jsonl line {}: {error}", index + 1))
        })?;
        events.push(event);
    }
    Ok(events)
}

fn event_rank(event: &GraphEvent) -> (i64, String) {
    let canonical = serde_json::to_string(event).unwrap_or_default();
    (event.updated_at, canonical)
}

pub(crate) fn dedupe_events(events: Vec<GraphEvent>) -> Vec<GraphEvent> {
    let mut by_id: BTreeMap<String, GraphEvent> = BTreeMap::new();
    for event in events {
        let replace = match by_id.get(&event.event_id) {
            Some(existing) => event_rank(&event) > event_rank(existing),
            None => true,
        };
        if replace {
            by_id.insert(event.event_id.clone(), event);
        }
    }
    let mut merged: Vec<GraphEvent> = by_id.into_values().collect();
    merged.sort_by(|a, b| (a.updated_at, &a.event_id).cmp(&(b.updated_at, &b.event_id)));
    merged
}

pub fn merge_jsonl(a: &str, b: &str) -> Result<String> {
    let mut events = parse_jsonl(a)?;
    events.extend(parse_jsonl(b)?);
    let merged = dedupe_events(events);
    let mut output = String::new();
    for event in merged {
        output.push_str(&serde_json::to_string(&event)?);
        output.push('\n');
    }
    Ok(output)
}

pub(crate) fn append_graph_event(path: &Path, event: &GraphEvent) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(event)?;
    line.push('\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    Ok(())
}

pub(crate) fn node_event(node: &TasteNode) -> Result<GraphEvent> {
    Ok(GraphEvent {
        event_id: uuid::Uuid::now_v7().to_string(),
        kind: "node".into(),
        payload: serde_json::to_value(node)?,
        updated_at: node.updated_at,
    })
}

pub(crate) fn edge_event(edge: &TasteEdge) -> Result<GraphEvent> {
    Ok(GraphEvent {
        event_id: uuid::Uuid::now_v7().to_string(),
        kind: "edge".into(),
        payload: serde_json::to_value(edge)?,
        updated_at: edge.created_at,
    })
}

pub(crate) fn taste_event(event: &TasteEvent) -> Result<GraphEvent> {
    Ok(GraphEvent {
        event_id: event.event_id.clone(),
        kind: "event".into(),
        payload: serde_json::to_value(event)?,
        updated_at: event.created_at,
    })
}
