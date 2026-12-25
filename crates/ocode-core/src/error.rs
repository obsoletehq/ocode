use thiserror::Error;

#[derive(Debug, Error)]
pub enum OcodeError {
    #[error("config error: {0}")]
    Config(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("policy denied: {0}")]
    PolicyDenied(String),
    #[error("approval denied: {0}")]
    ApprovalDenied(String),
    #[error("approval timed out")]
    ApprovalTimeout,
    #[error("budget exceeded")]
    BudgetExceeded,
    #[error("cancelled")]
    Cancelled,
    #[error("llm error: {0}")]
    Llm(String),
    #[error("tool error: {0}")]
    Tool(String),
    #[error("git error: {0}")]
    Git(String),
    #[error("taste error: {0}")]
    Taste(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("timeout after {0} ms")]
    Timeout(u64),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("internal error: {0}")]
    Internal(String),
}

pub type Result<T> = std::result::Result<T, OcodeError>;
