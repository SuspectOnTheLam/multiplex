//! `models.list` (protocols.md §2.5 M2). Sources, in order: the agent's own
//! list (sidecar `catalog.models`, cached 6 h in memory and in the
//! `cache.models` settings key), the cloud catalog when signed in, and a
//! catalog bundled here. Never fails.

use std::sync::Arc;
use std::time::{Duration, Instant};

use mx_proto::Effort;
use mx_proto::local::{ModelInfo, ModelSource, ModelsListResult};
use mx_proto::sidecar::CatalogModelsResult;
use mx_store::Queries;
use serde_json::Value;

use crate::daemon::Daemon;

/// How long the agent's list is reused.
pub const AGENT_TTL: Duration = Duration::from_secs(6 * 3600);
/// How long a fallback list is reused before the agent is asked again.
pub const FALLBACK_TTL: Duration = Duration::from_secs(5 * 60);
/// The internal settings key the agent's list is persisted under.
pub const CACHE_KEY: &str = "cache.models";
/// How long the sidecar may take (it may have to open a probe query).
pub const SIDECAR_TIMEOUT: Duration = Duration::from_secs(25);
/// The id of the agent's own choice.
pub const DEFAULT_ID: &str = "default";

fn all_efforts() -> Vec<Effort> {
    Effort::ALL.to_vec()
}

/// The first row of every list.
pub fn default_entry() -> ModelInfo {
    ModelInfo {
        id: DEFAULT_ID.to_owned(),
        label: "Default".to_owned(),
        description: Some("Claude Code's own choice for your account".to_owned()),
        resolved_model: None,
        context_window: None,
        efforts: all_efforts(),
        default_effort: None,
        supports_fast_mode: false,
    }
}

/// The catalog bundled in multiplexd: the agent's model aliases.
pub fn bundled() -> Vec<ModelInfo> {
    let row = |id: &str, label: &str, description: &str, efforts: Vec<Effort>| ModelInfo {
        id: id.to_owned(),
        label: label.to_owned(),
        description: Some(description.to_owned()),
        resolved_model: None,
        context_window: None,
        efforts,
        default_effort: None,
        supports_fast_mode: id == "opus",
    };
    vec![
        default_entry(),
        row(
            "opus",
            "Opus",
            "The most capable model, for complex work",
            all_efforts(),
        ),
        row(
            "sonnet",
            "Sonnet",
            "Fast and capable, for everyday tasks",
            all_efforts(),
        ),
        row(
            "haiku",
            "Haiku",
            "The fastest model, for quick answers",
            Vec::new(),
        ),
    ]
}

/// The cloud catalog (`{models: [{id, label, contextWindow, efforts?, status}]}`)
/// as model rows; legacy models after current ones.
pub fn from_cloud(v: &Value) -> Vec<ModelInfo> {
    let Some(rows) = v.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out: Vec<(bool, ModelInfo)> = rows
        .iter()
        .filter_map(|m| {
            let id = m.get("id")?.as_str()?.to_owned();
            let label = m
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let efforts = m
                .get("efforts")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.as_str().and_then(Effort::parse))
                        .collect()
                })
                .unwrap_or_default();
            let legacy = m.get("status").and_then(Value::as_str) == Some("legacy");
            Some((
                legacy,
                ModelInfo {
                    resolved_model: Some(id.clone()),
                    id,
                    label,
                    description: None,
                    context_window: m.get("contextWindow").and_then(Value::as_u64),
                    efforts,
                    default_effort: None,
                    supports_fast_mode: false,
                },
            ))
        })
        .collect();
    out.sort_by_key(|(legacy, _)| *legacy);
    out.into_iter().map(|(_, m)| m).collect()
}

/// Puts the `default` row first (adding it when the source has none).
pub fn with_default_first(mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    match models.iter().position(|m| m.id == DEFAULT_ID) {
        Some(0) => {}
        Some(i) => {
            let d = models.remove(i);
            models.insert(0, d);
        }
        None => models.insert(0, default_entry()),
    }
    models
}

/// `Settings.defaultModel` if it is listed, else `"default"`.
pub fn default_model_id(models: &[ModelInfo], setting: &str) -> String {
    if !setting.is_empty() && models.iter().any(|m| m.id == setting) {
        setting.to_owned()
    } else {
        DEFAULT_ID.to_owned()
    }
}

async fn from_agent(d: &Arc<Daemon>) -> Option<Vec<ModelInfo>> {
    let v = d
        .sidecar
        .request("catalog.models", &serde_json::json!({}), SIDECAR_TIMEOUT)
        .await;
    match v.and_then(|v| Ok(serde_json::from_value::<CatalogModelsResult>(v)?)) {
        Ok(r) if !r.models.is_empty() => Some(r.models),
        Ok(_) => None,
        Err(e) => {
            tracing::info!("the agent did not list its models: {}", e.message());
            None
        }
    }
}

/// The cached list if still fresh.
fn cached(d: &Daemon) -> Option<ModelsListResult> {
    let c = d.m2.models.lock().unwrap_or_else(|e| e.into_inner());
    let (r, at) = c.as_ref()?;
    let ttl = if r.source == ModelSource::Agent {
        AGENT_TTL
    } else {
        FALLBACK_TTL
    };
    (at.elapsed() < ttl).then(|| r.clone())
}

/// The models the composer offers (`models.list`).
pub async fn list(d: &Arc<Daemon>, refresh: bool) -> ModelsListResult {
    let setting = d
        .settings()
        .await
        .map(|s| s.default_model)
        .unwrap_or_default();
    let finish = |mut r: ModelsListResult| {
        r.default_model_id = default_model_id(&r.models, &setting);
        r
    };
    if !refresh {
        if let Some(r) = cached(d) {
            return finish(r);
        }
        // The agent's list persisted by an earlier run.
        let persisted = d
            .store
            .read_async(|r| r.get_internal(CACHE_KEY))
            .await
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<ModelsListResult>(&s).ok())
            .filter(|r| {
                let age = crate::now_ms() - r.fetched_at;
                age >= 0 && (age as u128) < AGENT_TTL.as_millis()
            });
        if let Some(r) = persisted {
            let age = Duration::from_millis((crate::now_ms() - r.fetched_at).max(0) as u64);
            let at = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
            *d.m2.models.lock().unwrap_or_else(|e| e.into_inner()) = Some((r.clone(), at));
            return finish(r);
        }
    }
    let now = crate::now_ms();
    let r = if let Some(models) = from_agent(d).await {
        let r = ModelsListResult {
            models: with_default_first(models),
            default_model_id: String::new(),
            source: ModelSource::Agent,
            fetched_at: now,
        };
        if let Ok(json) = serde_json::to_string(&r) {
            let _ = d
                .store
                .write_async(move |w| w.put_internal(CACHE_KEY, &json))
                .await;
        }
        r
    } else if let Some(models) = d
        .cloud
        .models_catalog()
        .await
        .map(|v| from_cloud(&v))
        .filter(|m| !m.is_empty())
    {
        ModelsListResult {
            models: with_default_first(models),
            default_model_id: String::new(),
            source: ModelSource::Cloud,
            fetched_at: now,
        }
    } else {
        ModelsListResult {
            models: bundled(),
            default_model_id: String::new(),
            source: ModelSource::Bundled,
            fetched_at: now,
        }
    };
    *d.m2.models.lock().unwrap_or_else(|e| e.into_inner()) = Some((r.clone(), Instant::now()));
    finish(r)
}

/// The cached row of a model id, if any list is cached (no fetching).
pub fn cached_info(d: &Daemon, id: &str) -> Option<ModelInfo> {
    let c = d.m2.models.lock().unwrap_or_else(|e| e.into_inner());
    c.as_ref()?
        .0
        .models
        .iter()
        .find(|m| m.id == id || m.resolved_model.as_deref() == Some(id))
        .cloned()
}

/// Whether `effort` survives a switch to `model`: kept when the model is
/// unknown, or lists it among its efforts.
pub fn effort_survives(info: Option<&ModelInfo>, effort: Effort) -> bool {
    info.is_none_or(|m| m.efforts.contains(&effort))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bundled_starts_with_default() {
        let b = bundled();
        assert_eq!(b[0].id, "default");
        assert!(b.iter().any(|m| m.id == "opus"));
    }

    #[test]
    fn cloud_rows_and_default_first() {
        let v = json!({"schemaVersion": 1, "models": [
            {"id": "claude-old", "label": "Old", "contextWindow": 200000, "status": "legacy"},
            {"id": "claude-new", "label": "New", "contextWindow": 1000000,
             "efforts": ["low", "high", "bogus"], "status": "current"}
        ]});
        let m = with_default_first(from_cloud(&v));
        assert_eq!(
            m.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["default", "claude-new", "claude-old"]
        );
        assert_eq!(m[1].efforts, vec![Effort::Low, Effort::High]);
        assert_eq!(m[1].context_window, Some(1_000_000));
        assert!(m[2].efforts.is_empty());
        // A source's own default row moves to the front.
        let m = with_default_first(vec![bundled()[1].clone(), default_entry()]);
        assert_eq!(m[0].id, "default");
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn default_model_and_effort_rules() {
        let b = bundled();
        assert_eq!(default_model_id(&b, "opus"), "opus");
        assert_eq!(default_model_id(&b, "gone"), "default");
        assert_eq!(default_model_id(&b, ""), "default");
        let haiku = b.iter().find(|m| m.id == "haiku");
        assert!(!effort_survives(haiku, Effort::High));
        assert!(effort_survives(
            b.iter().find(|m| m.id == "opus"),
            Effort::Max
        ));
        assert!(effort_survives(None, Effort::Low));
    }
}
