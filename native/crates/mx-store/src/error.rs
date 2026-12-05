//! Store errors, and their mapping to wire error reasons (§1).

use mx_proto::{ErrorData, ErrorObject, ErrorReason, InteractionResolution, ResolvedBy};

/// Everything a store call can fail with.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The database was written by a newer Multiplex (its `user_version` is
    /// higher than the newest migration this build knows).
    #[error(
        "database schema version {found} is newer than this app supports ({supported}); update Multiplex"
    )]
    DbTooNew { found: u32, supported: u32 },

    /// The bundled SQLite is too old for the features the store relies on.
    #[error("SQLite {found} is too old; {required} or newer is required")]
    SqliteTooOld { found: String, required: String },

    /// A migration failed to apply (or to revert).
    #[error("migration {version} ({name}) failed: {source}")]
    Migration {
        version: u32,
        name: &'static str,
        #[source]
        source: rusqlite::Error,
    },

    /// A migration step left rows that violate a foreign key; the step was
    /// rolled back.
    #[error("migration {version} ({name}) left {count} foreign key violation(s): {sample}")]
    MigrationForeignKeys {
        version: u32,
        name: &'static str,
        count: usize,
        /// The first few violations, `table rowid N -> parent`.
        sample: String,
    },

    /// No such entity.
    #[error("{entity} {id} not found")]
    NotFound { entity: &'static str, id: String },

    /// The operation is not allowed in the entity's current state.
    #[error("{0}")]
    InvalidState(String),

    /// A uniqueness rule was violated (e.g. a repo path or workspace dir name
    /// already in use).
    #[error("{0}")]
    Conflict(String),

    /// The interaction was already resolved; the first resolution wins.
    #[error("already resolved by {} ({})", .by.name, .by.client_kind)]
    AlreadyResolved {
        by: ResolvedBy,
        resolution: Box<InteractionResolution>,
    },

    /// A stored JSON value could not be decoded (or a value could not be
    /// encoded).
    #[error("corrupt or unencodable JSON in {context}: {source}")]
    Json {
        context: String,
        #[source]
        source: serde_json::Error,
    },

    /// A stored value does not match the schema's expectations.
    #[error("corrupt row: {0}")]
    Corrupt(String),

    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    /// The writer thread is gone (the store was closed or it panicked).
    #[error("the store's writer thread is not running")]
    WriterGone,

    /// A closure passed to the store panicked; its transaction was rolled back.
    #[error("store operation panicked: {0}")]
    Panicked(String),

    /// `write` was called from inside another `write` (it would deadlock).
    #[error("nested write: call WriteTx methods directly instead of Store::write")]
    NestedWrite,

    /// A blocking task could not be joined (async wrappers).
    #[error("store task failed: {0}")]
    Join(String),
}

pub type Result<T, E = StoreError> = std::result::Result<T, E>;

impl StoreError {
    pub(crate) fn not_found(entity: &'static str, id: impl Into<String>) -> Self {
        StoreError::NotFound {
            entity,
            id: id.into(),
        }
    }

    pub(crate) fn json(context: impl Into<String>, source: serde_json::Error) -> Self {
        StoreError::Json {
            context: context.into(),
            source,
        }
    }

    /// The wire reason for this error (`error.data.reason`).
    pub fn reason(&self) -> ErrorReason {
        match self {
            StoreError::NotFound { .. } => ErrorReason::NotFound,
            StoreError::InvalidState(_) => ErrorReason::InvalidState,
            StoreError::Conflict(_) => ErrorReason::InvalidState,
            StoreError::AlreadyResolved { .. } => ErrorReason::AlreadyResolved,
            _ => ErrorReason::Internal,
        }
    }

    /// True for `NotFound`.
    pub fn is_not_found(&self) -> bool {
        matches!(self, StoreError::NotFound { .. })
    }

    /// The JSON-RPC error object for this error. `ALREADY_RESOLVED` carries
    /// `data.by`.
    pub fn to_error_object(&self) -> ErrorObject {
        let data = match self {
            StoreError::AlreadyResolved { by, .. } => {
                ErrorData::new(ErrorReason::AlreadyResolved).with("by", by)
            }
            other => ErrorData::new(other.reason()),
        };
        ErrorObject::app_data(data, self.to_string())
    }
}

impl From<StoreError> for ErrorObject {
    fn from(e: StoreError) -> Self {
        e.to_error_object()
    }
}

/// Maps a SQLite UNIQUE violation to [`StoreError::Conflict`] with `what`.
pub(crate) fn map_unique(err: rusqlite::Error, what: impl FnOnce() -> String) -> StoreError {
    match &err {
        rusqlite::Error::SqliteFailure(e, _)
            if e.code == rusqlite::ErrorCode::ConstraintViolation
                && (e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                    || e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY) =>
        {
            StoreError::Conflict(what())
        }
        _ => StoreError::Sqlite(err),
    }
}
