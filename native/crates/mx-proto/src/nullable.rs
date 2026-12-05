//! Serde helpers for "absent, null or a value" fields (`Option<Option<T>>`):
//! absent leaves a setting unchanged, `null` clears it, a value sets it.
//!
//! Use with `#[serde(default, skip_serializing_if = "Option::is_none", with = "crate::nullable")]`.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub fn serialize<T, S>(v: &Option<Option<T>>, s: S) -> Result<S::Ok, S::Error>
where
    T: Serialize,
    S: Serializer,
{
    match v {
        // Skipped by `skip_serializing_if`; written as null if not.
        None | Some(None) => s.serialize_none(),
        Some(Some(t)) => t.serialize(s),
    }
}

pub fn deserialize<'de, T, D>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    // Only called when the key is present: `null` becomes `Some(None)`.
    Option::<T>::deserialize(d).map(Some)
}

#[cfg(test)]
mod tests {
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
    struct P {
        #[serde(default, skip_serializing_if = "Option::is_none", with = "super")]
        v: Option<Option<u32>>,
    }

    #[test]
    fn absent_null_and_value() {
        let p: P = serde_json::from_str("{}").unwrap();
        assert_eq!(p.v, None);
        let p: P = serde_json::from_str(r#"{"v":null}"#).unwrap();
        assert_eq!(p.v, Some(None));
        let p: P = serde_json::from_str(r#"{"v":3}"#).unwrap();
        assert_eq!(p.v, Some(Some(3)));
        assert_eq!(serde_json::to_string(&P { v: None }).unwrap(), "{}");
        assert_eq!(
            serde_json::to_string(&P { v: Some(None) }).unwrap(),
            r#"{"v":null}"#
        );
        assert_eq!(
            serde_json::to_string(&P { v: Some(Some(3)) }).unwrap(),
            r#"{"v":3}"#
        );
    }
}
