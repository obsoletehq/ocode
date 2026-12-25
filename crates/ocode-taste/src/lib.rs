//! Two-layer taste graph: global SQLite store and project JSONL event log.

mod compress;
mod graph;
mod query;
mod schema;
mod store;

#[cfg(test)]
mod tests;

pub use compress::compress_payload;
pub use graph::merge_jsonl;
pub use store::{RecordOutcome, TasteStore};

use ocode_core::{NodeType, TasteScope};

use crate::schema::{node_type_str, scope_str};

pub fn node_id(scope: TasteScope, node_type: NodeType, label: &str) -> String {
    let normalized = label
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut hasher = blake3::Hasher::new();
    hasher.update(scope_str(scope).as_bytes());
    hasher.update(node_type_str(node_type).as_bytes());
    hasher.update(normalized.as_bytes());
    hasher.finalize().to_hex().to_string()
}
