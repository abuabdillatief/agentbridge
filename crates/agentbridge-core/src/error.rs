use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentBridgeError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("cryptography error: {0}")]
    Crypto(String),

    #[error("secret store error: {0}")]
    SecretStore(String),

    #[error("discovery error: {0}")]
    Discovery(String),

    #[error("authentication failed: {0}")]
    Auth(String),

    #[error("permission denied: {0}")]
    PermissionDenied(String),

    #[error("path outside permitted workspace: {0}")]
    PathEscape(String),

    #[error("read-only workspace: {0}")]
    ReadOnly(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("mount error: {0}")]
    Mount(String),

    #[error("remote execution error: {0}")]
    RemoteExec(String),

    #[error("configuration error: {0}")]
    Config(String),
}

pub type Result<T> = std::result::Result<T, AgentBridgeError>;
