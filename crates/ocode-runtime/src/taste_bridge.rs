//! TasteBridge implementation backed by the taste store.

use std::sync::Arc;

use async_trait::async_trait;
use ocode_core::{EdgeRelation, NodeType, Result, TasteScope};
use ocode_taste::{RecordOutcome, TasteStore};
use ocode_tools::TasteBridge;

pub struct StoreTasteBridge {
    store: Arc<TasteStore>,
}

impl StoreTasteBridge {
    pub fn new(store: Arc<TasteStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl TasteBridge for StoreTasteBridge {
    async fn query(
        &self,
        query: &str,
        path_scope: Option<&str>,
        max_tokens: u32,
    ) -> Result<String> {
        let nodes = self.store.query(query, path_scope, max_tokens)?;
        if nodes.is_empty() {
            return Ok(String::new());
        }
        let rendered = nodes
            .iter()
            .map(|node| {
                format!(
                    "- [{}] {}: {}",
                    node_name(node.node_type),
                    node.label,
                    node.payload
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(rendered)
    }

    async fn record(
        &self,
        node_type: NodeType,
        label: &str,
        payload: &str,
        relation: Option<EdgeRelation>,
        target_id: Option<&str>,
    ) -> Result<String> {
        let outcome = self.store.record_node(
            TasteScope::Project,
            node_type,
            label,
            payload,
            0.6,
            relation,
            target_id,
        )?;
        Ok(match outcome {
            RecordOutcome::Written(node) => format!("written {}", node.id),
            RecordOutcome::Pending(node) => format!("pending review {}", node.id),
            RecordOutcome::Deduplicated(node) => format!("deduplicated {}", node.id),
        })
    }
}

fn node_name(node_type: NodeType) -> &'static str {
    match node_type {
        NodeType::Preference => "preference",
        NodeType::Convention => "convention",
        NodeType::AntiPattern => "anti_pattern",
        NodeType::Project => "project",
        NodeType::PathScope => "path_scope",
    }
}
