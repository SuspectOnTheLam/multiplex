//! M3 tables (protocols.md §5.6), one module per table. Foundation wrote each
//! with its row struct and basic CRUD; afterwards the area that uses a table
//! owns its module (this file stays frozen):
//!
//! | module | owner |
//! |---|---|
//! | [`env_vars`] (+ `env_meta`) | lifecycle |
//! | [`sections`] | shell |
//! | [`review_comments`] | git |
//! | [`snippets`], [`background_tasks`], [`turn_usage`] | chat |
//! | [`mcp_servers`] | agent |
//! | [`paired_devices`] | cloud |
//!
//! Reads are free functions over [`crate::Queries`]; writes take a
//! [`crate::WriteTx`]. Only `sections` bumps the global revision (it is part
//! of `state`); the others are fetched by their own methods.

pub mod background_tasks;
pub mod env_vars;
pub mod mcp_servers;
pub mod paired_devices;
pub mod review_comments;
pub mod sections;
pub mod snippets;
pub mod turn_usage;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{Result, StoreError};

/// The wire spelling of a unit enum.
pub(crate) fn enum_text<T: Serialize>(v: &T) -> String {
    crate::codec::enum_str(v)
}

/// Parses a unit enum stored as its wire spelling.
pub(crate) fn enum_parse<T: DeserializeOwned>(column: &str, s: &str) -> Result<T> {
    crate::codec::parse_enum(column, s)
}

pub(crate) fn json_text<T: Serialize + ?Sized>(column: &str, v: &T) -> Result<String> {
    crate::codec::to_json(column, v)
}

pub(crate) fn json_parse<T: DeserializeOwned>(column: &str, s: &str) -> Result<T> {
    crate::codec::from_json(column, s)
}

pub(crate) fn not_found(entity: &'static str, id: &str) -> StoreError {
    StoreError::not_found(entity, id)
}
