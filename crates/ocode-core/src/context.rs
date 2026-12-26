use serde::{Deserialize, Serialize};

/// What occupies the context window of a session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContextUsage {
    pub context_window: u64,
    pub used_tokens: u64,
    pub free_tokens: u64,
    pub auto_compact: bool,
    pub auto_compact_at: u64,
    /// Room kept free above `auto_compact_at`.
    pub buffer_tokens: u64,
    /// False once the numbers are scaled to usage the provider reported.
    pub estimated: bool,
    pub categories: Vec<ContextCategory>,
}

/// One slice of [`ContextUsage`]. Keys: `messages`, `mcp_tools`, `system_tools`,
/// `system_prompt`, `skills`, `mcp_instructions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCategory {
    pub key: String,
    pub label: String,
    pub tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionTrigger {
    Auto,
    Manual,
}
