//! The daemon's error type: always a JSON-RPC error object (§1).

use mx_proto::{ErrorData, ErrorObject, ErrorReason};

/// An error answered to a client (or to the sidecar).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{}", .0.message)]
pub struct ApiError(pub ErrorObject);

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    /// An application error (-32000) with a typed reason.
    pub fn new(reason: ErrorReason, message: impl Into<String>) -> Self {
        ApiError(ErrorObject::app(reason, message))
    }

    pub fn not_found(what: impl Into<String>) -> Self {
        Self::new(ErrorReason::NotFound, what)
    }

    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::InvalidState, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::Internal, message)
    }

    pub fn agent_unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::AgentUnavailable, message)
    }

    pub fn unauthenticated(message: impl Into<String>) -> Self {
        Self::new(ErrorReason::Unauthenticated, message)
    }

    /// An application error with a `data.kind` sub-code (M2).
    pub fn kinded(reason: ErrorReason, kind: &str, message: impl Into<String>) -> Self {
        Self::with_data(ErrorData::new(reason).with("kind", kind), message)
    }

    /// The `data.kind` sub-code, if any.
    pub fn kind(&self) -> Option<&str> {
        self.0
            .data
            .as_ref()
            .and_then(|d| d.get("kind"))
            .and_then(|k| k.as_str())
    }

    /// -32602.
    pub fn invalid_params(message: impl Into<String>) -> Self {
        ApiError(ErrorObject::invalid_params(message))
    }

    /// An application error with extra `data` fields.
    pub fn with_data(data: ErrorData, message: impl Into<String>) -> Self {
        ApiError(ErrorObject::app_data(data, message))
    }

    pub fn reason(&self) -> Option<ErrorReason> {
        self.0.reason()
    }

    pub fn is(&self, reason: ErrorReason) -> bool {
        self.0.is_reason(reason)
    }

    pub fn message(&self) -> &str {
        &self.0.message
    }
}

impl From<ErrorObject> for ApiError {
    fn from(e: ErrorObject) -> Self {
        ApiError(e)
    }
}

impl From<mx_store::StoreError> for ApiError {
    fn from(e: mx_store::StoreError) -> Self {
        ApiError(e.to_error_object())
    }
}

impl From<mx_git::Error> for ApiError {
    fn from(e: mx_git::Error) -> Self {
        let mut data = ErrorData::new(e.reason());
        if let Some(kind) = e.kind() {
            data = data.with("kind", kind);
        }
        if let Some(output) = e.output() {
            data = data.with("output", output);
        }
        ApiError::with_data(data, e.to_string())
    }
}

impl From<mx_pty::PtyError> for ApiError {
    fn from(e: mx_pty::PtyError) -> Self {
        ApiError(e.to_error_object())
    }
}

impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        ApiError::internal(e.to_string())
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(e: serde_json::Error) -> Self {
        ApiError::internal(format!("JSON error: {e}"))
    }
}

impl From<tokio::task::JoinError> for ApiError {
    fn from(e: tokio::task::JoinError) -> Self {
        ApiError::internal(format!("task failed: {e}"))
    }
}

/// Runs blocking work (git, file system) on tokio's blocking pool.
pub async fn blocking<T, E, F>(f: F) -> ApiResult<T>
where
    F: FnOnce() -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: Into<ApiError> + Send + 'static,
{
    tokio::task::spawn_blocking(f).await?.map_err(Into::into)
}
