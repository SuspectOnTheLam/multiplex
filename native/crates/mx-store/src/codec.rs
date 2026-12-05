//! Small conversions between wire types and SQLite column values.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{Result, StoreError};

/// The wire spelling of a unit enum (`"settingUp"`, `"acceptEdits"` ...).
pub(crate) fn enum_str<T: Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(Value::String(s)) => s,
        other => panic!("not a unit enum: {other:?}"),
    }
}

/// Parses a unit enum from its wire spelling.
pub(crate) fn parse_enum<T: DeserializeOwned>(column: &str, s: &str) -> Result<T> {
    serde_json::from_value(Value::String(s.to_owned()))
        .map_err(|e| StoreError::Corrupt(format!("{column} = {s:?}: {e}")))
}

/// Serializes to a JSON string.
pub(crate) fn to_json<T: Serialize + ?Sized>(context: &str, v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| StoreError::json(context, e))
}

/// Parses a JSON string.
pub(crate) fn from_json<T: DeserializeOwned>(context: &str, s: &str) -> Result<T> {
    serde_json::from_str(s).map_err(|e| StoreError::json(context, e))
}

/// Builds a `T` from `base` with stored `(key, json)` entries laid over it.
/// Entries that are not valid JSON, or that would make `T` fail to decode,
/// are skipped so one bad value never hides the others.
pub(crate) fn overlay<T: Serialize + DeserializeOwned>(
    base: &T,
    entries: Vec<(String, String)>,
) -> T {
    let mut obj: Map<String, Value> = match serde_json::to_value(base) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    };
    for (key, raw) in entries {
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let previous = obj.insert(key.clone(), value);
        if serde_json::from_value::<T>(Value::Object(obj.clone())).is_err() {
            match previous {
                Some(p) => obj.insert(key, p),
                None => obj.remove(&key),
            };
        }
    }
    serde_json::from_value(Value::Object(obj)).unwrap_or_else(|_| {
        serde_json::from_value(serde_json::to_value(base).expect("base serializes"))
            .expect("base round-trips")
    })
}

/// The `(key, json)` pairs of a struct serialized as an object.
pub(crate) fn object_entries<T: Serialize>(context: &str, v: &T) -> Result<Vec<(String, String)>> {
    match serde_json::to_value(v).map_err(|e| StoreError::json(context, e))? {
        Value::Object(m) => m
            .into_iter()
            .map(|(k, v)| Ok((k, to_json(context, &v)?)))
            .collect(),
        other => Err(StoreError::Corrupt(format!(
            "{context}: expected an object, got {other}"
        ))),
    }
}

pub(crate) fn opt_u64(v: Option<i64>) -> Option<u64> {
    v.and_then(|x| u64::try_from(x).ok())
}

pub(crate) fn opt_i64(v: Option<u64>) -> Option<i64> {
    v.map(|x| i64::try_from(x).unwrap_or(i64::MAX))
}

pub(crate) fn u32_col(column: &str, v: i64) -> Result<u32> {
    u32::try_from(v).map_err(|_| StoreError::Corrupt(format!("{column} = {v} out of range")))
}
