use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeType {
    Preference,
    Convention,
    AntiPattern,
    Project,
    PathScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeRelation {
    Refines,
    Overrides,
    AppliesTo,
    CausedBy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Active,
    Pending,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TasteScope {
    Global,
    Project,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TasteNode {
    pub id: String,
    pub scope: TasteScope,
    pub status: NodeStatus,
    #[serde(rename = "type")]
    pub node_type: NodeType,
    pub label: String,
    pub payload: String,
    pub confidence: f64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TasteEdge {
    pub src: String,
    pub dst: String,
    pub relation: EdgeRelation,
    pub weight: f64,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TasteEvent {
    pub event_id: String,
    pub source: String,
    pub diff_ref: Option<String>,
    pub raw_note: String,
    pub created_at: i64,
}
