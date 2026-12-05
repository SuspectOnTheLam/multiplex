//! Incremental timeline fold (hot paths H1/H2).
//!
//! Target seam: the `thread-timeline` WS messages and REST pages, which
//! must stay identical. Oracle: `computeThreadTimelineDelta`
//! (`packages/server-contract/src/thread-timeline-delta.ts`) and the
//! `test:timeline-history` corpus. The end state folds stored events into
//! rows incrementally (mx-store `ItemsBuilder` pattern) instead of
//! rebuilding a window and JSON-diffing every row.
//!
//! JS API today:
//! - `class TimelineFold`: `apply(rowsJson)` takes the current window's rows
//!   (JSON array of objects with a string `id`) and returns which ids are
//!   new (`upsertIds`), changed (`changedIds`), gone (`removedIds`) and
//!   whether the order of kept rows changed. Rows are compared by a hash of
//!   their JSON, so the JS side only builds patches for `changedIds`.
//!   `rowCount`, `reset()`.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FoldDelta {
    pub upsert_ids: Vec<String>,
    pub changed_ids: Vec<String>,
    pub removed_ids: Vec<String>,
    pub order_changed: bool,
}

#[derive(Debug, Default)]
pub struct Fold {
    order: Vec<String>,
    hashes: HashMap<String, u64>,
}

fn row_hash(row: &serde_json::Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    row.to_string().hash(&mut hasher);
    hasher.finish()
}

impl Fold {
    pub fn new() -> Self {
        Fold::default()
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn reset(&mut self) {
        self.order.clear();
        self.hashes.clear();
    }

    pub fn apply(&mut self, rows: &[serde_json::Value]) -> Result<FoldDelta, String> {
        let mut delta = FoldDelta::default();
        let mut order = Vec::with_capacity(rows.len());
        let mut hashes = HashMap::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            let id = row
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("row {index} has no string id"))?
                .to_string();
            let hash = row_hash(row);
            match self.hashes.get(&id) {
                None => delta.upsert_ids.push(id.clone()),
                Some(previous) if *previous != hash => delta.changed_ids.push(id.clone()),
                Some(_) => {}
            }
            if hashes.insert(id.clone(), hash).is_some() {
                return Err(format!("duplicate row id {id}"));
            }
            order.push(id);
        }
        delta.removed_ids = self
            .order
            .iter()
            .filter(|id| !hashes.contains_key(*id))
            .cloned()
            .collect();
        let kept_before = self.order.iter().filter(|id| hashes.contains_key(*id));
        let kept_now = order.iter().filter(|id| self.hashes.contains_key(*id));
        delta.order_changed = !kept_before.eq(kept_now);
        self.order = order;
        self.hashes = hashes;
        Ok(delta)
    }

    pub fn apply_json(&mut self, rows_json: &str) -> Result<FoldDelta, String> {
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(rows_json).map_err(|e| e.to_string())?;
        self.apply(&rows)
    }
}

#[cfg(feature = "napi-bindings")]
mod bindings {
    use napi::bindgen_prelude::*;
    use napi_derive::napi;

    #[napi(object)]
    pub struct TimelineFoldDelta {
        pub upsert_ids: Vec<String>,
        pub changed_ids: Vec<String>,
        pub removed_ids: Vec<String>,
        pub order_changed: bool,
    }

    #[napi]
    pub struct TimelineFold {
        inner: super::Fold,
    }

    #[napi]
    impl TimelineFold {
        #[napi(constructor)]
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            TimelineFold {
                inner: super::Fold::new(),
            }
        }

        #[napi]
        pub fn apply(&mut self, rows_json: String) -> Result<TimelineFoldDelta> {
            let d = self
                .inner
                .apply_json(&rows_json)
                .map_err(Error::from_reason)?;
            Ok(TimelineFoldDelta {
                upsert_ids: d.upsert_ids,
                changed_ids: d.changed_ids,
                removed_ids: d.removed_ids,
                order_changed: d.order_changed,
            })
        }

        #[napi(getter)]
        pub fn row_count(&self) -> u32 {
            self.inner.len() as u32
        }

        #[napi]
        pub fn reset(&mut self) {
            self.inner.reset();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn folds_rows_incrementally() {
        let mut fold = Fold::new();
        let first = fold
            .apply(&[
                json!({"id": "a", "text": "hi"}),
                json!({"id": "b", "text": "yo"}),
            ])
            .unwrap();
        assert_eq!(first.upsert_ids, vec!["a", "b"]);
        assert!(first.changed_ids.is_empty() && first.removed_ids.is_empty());
        assert!(!first.order_changed);

        let same = fold
            .apply_json(r#"[{"id":"a","text":"hi"},{"id":"b","text":"yo"}]"#)
            .unwrap();
        assert_eq!(same, FoldDelta::default());

        let streamed = fold
            .apply(&[
                json!({"id": "a", "text": "hi"}),
                json!({"id": "b", "text": "yo!"}),
                json!({"id": "c", "text": "new"}),
            ])
            .unwrap();
        assert_eq!(streamed.upsert_ids, vec!["c"]);
        assert_eq!(streamed.changed_ids, vec!["b"]);
        assert!(!streamed.order_changed);

        let reordered = fold
            .apply(&[
                json!({"id": "c", "text": "new"}),
                json!({"id": "a", "text": "hi"}),
            ])
            .unwrap();
        assert_eq!(reordered.removed_ids, vec!["b"]);
        assert!(reordered.order_changed);
        assert_eq!(fold.len(), 2);

        assert!(fold.apply(&[json!({"text": "no id"})]).is_err());
        assert!(
            fold.apply(&[json!({"id": "x"}), json!({"id": "x"})])
                .is_err()
        );
        fold.reset();
        assert!(fold.is_empty());
    }
}
