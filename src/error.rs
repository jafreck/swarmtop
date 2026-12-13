use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentTopError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Invalid theme '{0}'. Available themes: {1}")]
    InvalidTheme(String, String),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("System error: {0}")]
    Sys(#[from] SysError),

    #[error("Setup error: {0}")]
    Setup(String),
}

#[derive(Debug, Error)]
pub enum SysError {
    #[error("Permission denied killing PID {0}")]
    PermissionDenied(u32),

    #[error("Process PID {0} not found")]
    NotFound(u32),

    #[error("Refusing to kill protected PID {0} ({1})")]
    ProtectedPid(u32, &'static str),

    #[error("PID {0} was reused (expected start {1}ms, actual {2}ms)")]
    PidReused(u32, u64, u64),

    #[error("Process UID mismatch for PID {0}")]
    UidMismatch(u32),

    #[error("Invalid PID {0}")]
    InvalidPid(u32),

    #[error("OS error: {0}")]
    Os(String),
}
