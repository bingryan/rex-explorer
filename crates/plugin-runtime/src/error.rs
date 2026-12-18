use thiserror::Error;

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("rpc error: {0}")]
    Rpc(String),
    #[error("request timed out: {0}")]
    Timeout(String),
    #[error("plugin connection closed")]
    Closed,
    #[error("too many protocol violations")]
    TooManyStrikes,
    #[error("spawn failed: {0}")]
    Spawn(String),
    #[error("capability denied: {0}")]
    CapabilityDenied(String),
    #[error("unknown method: {0}")]
    UnknownMethod(String),
    #[error("plugin not available: {0}")]
    PluginUnavailable(String),
}

pub type Result<T, E = RuntimeError> = std::result::Result<T, E>;
