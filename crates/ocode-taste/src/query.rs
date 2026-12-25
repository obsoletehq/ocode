use std::cmp::Ordering;
use std::collections::HashSet;

use ocode_core::{EdgeRelation, NodeType, TasteEdge, TasteNode, TasteScope};

pub(crate) struct ScoredNode {
    pub node: TasteNode,
    pub matched: usize,
    pub label_matched: usize,
}

fn tokens(text: &str) -> HashSet<String> {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| token.to_lowercase())
        .collect()
}

pub(crate) fn query_tokens(query: &str) -> Vec<String> {
    let mut tokens: Vec<String> = tokens(query).into_iter().collect();
    tokens.sort();
    tokens
}

pub(crate) fn score_node(node: TasteNode, query_tokens: &[String]) -> Option<ScoredNode> {
    if query_tokens.is_empty() {
        return Some(ScoredNode {
            node,
            matched: 0,
            label_matched: 0,
        });
    }
    let label_tokens = tokens(&node.label);
    let payload_tokens = tokens(&node.payload);
    let mut matched = 0;
    let mut label_matched = 0;
    for token in query_tokens {
        let in_label = label_tokens.contains(token);
        if in_label || payload_tokens.contains(token) {
            matched += 1;
        }
        if in_label {
            label_matched += 1;
        }
    }
    if matched == 0 {
        return None;
    }
    Some(ScoredNode {
        node,
        matched,
        label_matched,
    })
}

fn scope_rank(scope: TasteScope) -> u8 {
    match scope {
        TasteScope::Project => 0,
        TasteScope::Global => 1,
    }
}

pub(crate) fn sort_scored(scored: &mut [ScoredNode]) {
    scored.sort_by(|a, b| {
        scope_rank(a.node.scope)
            .cmp(&scope_rank(b.node.scope))
            .then_with(|| b.matched.cmp(&a.matched))
            .then_with(|| b.label_matched.cmp(&a.label_matched))
            .then_with(|| {
                b.node
                    .confidence
                    .partial_cmp(&a.node.confidence)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| b.node.updated_at.cmp(&a.node.updated_at))
            .then_with(|| a.node.id.cmp(&b.node.id))
    });
}

pub(crate) fn node_tokens(node: &TasteNode) -> u32 {
    let chars = node.label.chars().count() + node.payload.chars().count();
    chars.div_ceil(4) as u32
}

fn path_scope_matches(node: &TasteNode, path_scope: &str) -> bool {
    if node.node_type != NodeType::PathScope {
        return false;
    }
    let scope = path_scope.trim().trim_matches('/').to_lowercase();
    if scope.is_empty() {
        return false;
    }
    let label = node.label.trim().trim_matches('/').to_lowercase();
    let payload = node.payload.to_lowercase();
    if label.is_empty() {
        return payload.contains(&scope);
    }
    label == scope
        || label.starts_with(&format!("{scope}/"))
        || scope.starts_with(&format!("{label}/"))
        || payload.contains(&scope)
}

pub(crate) fn filter_by_path_scope(
    nodes: Vec<TasteNode>,
    edges: &[TasteEdge],
    path_scope: &str,
) -> Vec<TasteNode> {
    let matching: HashSet<String> = nodes
        .iter()
        .filter(|node| path_scope_matches(node, path_scope))
        .map(|node| node.id.clone())
        .collect();
    let mut linked = HashSet::new();
    for edge in edges {
        if edge.relation != EdgeRelation::AppliesTo {
            continue;
        }
        if matching.contains(&edge.dst) {
            linked.insert(edge.src.clone());
        }
        if matching.contains(&edge.src) {
            linked.insert(edge.dst.clone());
        }
    }
    nodes
        .into_iter()
        .filter(|node| matching.contains(&node.id) || linked.contains(&node.id))
        .collect()
}
