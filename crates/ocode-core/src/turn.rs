use serde::{Deserialize, Serialize};

/// Why a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStop {
    Completed,
    MaxSteps,
    PausedBudget,
    Cancelled,
    AwaitingInput,
    Failed,
}
