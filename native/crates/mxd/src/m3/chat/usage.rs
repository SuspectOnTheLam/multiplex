//! Usage limits and statistics (protocols §5.4.3 "Usage").
//!
//! - Limits: every SDK `rate_limit_event` updates the stored `UsageLimits`
//!   (internal key `cache.usage`) and is published on the `usage` topic.
//! - Statistics: one `turn_usage` row per ended turn (written by the
//!   session actor), backfilled once from stored `result` messages;
//!   `usage.stats` aggregates them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use mx_proto::m3::TokenUsage;
use mx_proto::m3::chat::{
    UsageByModel, UsageByWorkspace, UsageDay, UsageLimits, UsageRange, UsageStats, UsageStatus,
    UsageWindow, UsageWindowStatus,
};
use mx_proto::{EventBody, SessionEvent, Topic};
use mx_store::Queries;
use mx_store::m3::turn_usage::{self, TurnUsageRow};
use serde_json::Value;

use crate::daemon::Daemon;
use crate::error::ApiResult;

/// Internal settings key of the cached limits.
pub const CACHE_KEY: &str = "cache.usage";
/// Internal settings key set once the backfill ran.
pub const BACKFILL_KEY: &str = "migrate.turnUsageBackfilled";

// ---- limits ---------------------------------------------------------------------

/// Milliseconds from an SDK timestamp that may be seconds.
pub fn to_ms(ts: f64) -> i64 {
    if ts < 1e12 {
        (ts * 1000.0) as i64
    } else {
        ts as i64
    }
}

/// Applies one SDK `rate_limit_event` to `limits`. Returns false when the
/// event carries nothing usable.
pub fn apply_rate_limit_event(limits: &mut UsageLimits, msg: &Value, now: i64) -> bool {
    let Some(info) = msg.get("rate_limit_info") else {
        return false;
    };
    let status = match info.get("status").and_then(Value::as_str) {
        Some("allowed") => UsageWindowStatus::Allowed,
        Some("allowed_warning") => UsageWindowStatus::Warning,
        Some("rejected") => UsageWindowStatus::Rejected,
        _ => return false,
    };
    let window = UsageWindow {
        used_percent: info.get("utilization").and_then(Value::as_f64).map(|u| {
            let pct = if u <= 1.0 { u * 100.0 } else { u };
            pct.clamp(0.0, 100.0)
        }),
        resets_at: info.get("resetsAt").and_then(Value::as_f64).map(to_ms),
        status,
    };
    match info
        .get("rateLimitType")
        .and_then(Value::as_str)
        .unwrap_or("five_hour")
    {
        "five_hour" => limits.five_hour = Some(window),
        "seven_day" => limits.seven_day = Some(window),
        "seven_day_opus" => limits.seven_day_opus = Some(window),
        // Other windows (sonnet, overage) only change the overall status.
        _ => {
            if status == UsageWindowStatus::Rejected {
                limits.status = UsageStatus::Limited;
                limits.updated_at = Some(now);
                return true;
            }
        }
    }
    limits.status = overall(limits);
    limits.updated_at = Some(now);
    true
}

/// The overall status from the windows.
pub fn overall(l: &UsageLimits) -> UsageStatus {
    let windows: Vec<&UsageWindow> = [&l.five_hour, &l.seven_day, &l.seven_day_opus]
        .into_iter()
        .flatten()
        .collect();
    if windows.is_empty() {
        return UsageStatus::Unknown;
    }
    if windows
        .iter()
        .any(|w| w.status == UsageWindowStatus::Rejected)
    {
        UsageStatus::Limited
    } else if windows
        .iter()
        .any(|w| w.status == UsageWindowStatus::Warning)
    {
        UsageStatus::Warning
    } else {
        UsageStatus::Ok
    }
}

/// The reset time of the window that is rejecting requests, if any.
pub fn rejected_reset(msg: &Value) -> Option<i64> {
    let info = msg.get("rate_limit_info")?;
    (info.get("status").and_then(Value::as_str) == Some("rejected"))
        .then(|| info.get("resetsAt").and_then(Value::as_f64).map(to_ms))
        .flatten()
}

/// Whether a failed turn's error text is a usage limit, and its reset time
/// when the text carries one (`…|<unix seconds>`).
pub fn usage_limit_error(error: &str) -> Option<Option<i64>> {
    // Only the CLI's plan-limit wording: a transient API 429
    // (`rate_limit_error`) is an ordinary error that the api_retry rows cover.
    let lower = error.to_ascii_lowercase();
    let hit = lower.contains("usage limit reached") || lower.contains("hit your limit");
    if !hit {
        return None;
    }
    let reset = error
        .rsplit('|')
        .next()
        .and_then(|t| t.trim().parse::<f64>().ok())
        .filter(|_| error.contains('|'))
        .map(to_ms);
    Some(reset)
}

/// The current limits (`usage.get`).
pub async fn get(d: &Arc<Daemon>) -> UsageLimits {
    if let Some(l) =
        d.m3.chat
            .usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    {
        return l;
    }
    let stored = d
        .store
        .read_async(|r| r.get_internal(CACHE_KEY))
        .await
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<UsageLimits>(&s).ok())
        .unwrap_or_default();
    *d.m3.chat.usage.lock().unwrap_or_else(|e| e.into_inner()) = Some(stored.clone());
    stored
}

/// Consumes one `rate_limit_event`: updates, stores and publishes.
pub async fn on_rate_limit_event(d: &Arc<Daemon>, msg: &Value) {
    let mut limits = get(d).await;
    if !apply_rate_limit_event(&mut limits, msg, crate::now_ms()) {
        return;
    }
    *d.m3.chat.usage.lock().unwrap_or_else(|e| e.into_inner()) = Some(limits.clone());
    if let Ok(json) = serde_json::to_string(&limits)
        && let Err(e) = d
            .store
            .write_async(move |w| w.put_internal(CACHE_KEY, &json))
            .await
    {
        tracing::warn!("could not store usage limits: {e}");
    }
    d.hub
        .publish(Topic::Usage, EventBody::Usage { usage: limits });
}

// ---- turn usage -------------------------------------------------------------------

/// Token usage of an SDK `result` message.
pub fn result_tokens(result: &Value) -> TokenUsage {
    let u = result.get("usage");
    let n = |k: &str| {
        u.and_then(|u| u.get(k))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    TokenUsage {
        input: n("input_tokens"),
        output: n("output_tokens"),
        cache_read: n("cache_read_input_tokens"),
        cache_write: n("cache_creation_input_tokens"),
    }
}

/// The model that cost the most in a result's `modelUsage`.
pub fn result_model(result: &Value) -> Option<String> {
    let models = result.get("modelUsage")?.as_object()?;
    models
        .iter()
        .max_by(|a, b| {
            let c = |v: &Value| v.get("costUSD").and_then(Value::as_f64).unwrap_or(0.0);
            c(a.1)
                .partial_cmp(&c(b.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(k, _)| k.clone())
}

fn tokens_total(t: &TokenUsage) -> u64 {
    t.input + t.output + t.cache_read + t.cache_write
}

/// Backfills `turn_usage` once from the stored events.
pub async fn backfill(d: &Arc<Daemon>) -> ApiResult<usize> {
    if d.store
        .read_async(|r| r.get_internal(BACKFILL_KEY))
        .await?
        .is_some()
    {
        return Ok(0);
    }
    let n = d
        .store
        .write_async(|w| {
            let mut rows = Vec::new();
            for s in w.list_sessions(None)? {
                let events = w.list_events(&s.id, false)?;
                let mut last_result: Option<Value> = None;
                for row in events {
                    match row.event {
                        SessionEvent::TurnStarted { .. } => last_result = None,
                        SessionEvent::Sdk { message }
                            if message.get("type").and_then(Value::as_str) == Some("result") =>
                        {
                            last_result = Some(message);
                        }
                        SessionEvent::TurnEnded {
                            turn_id, cost_usd, ..
                        } => {
                            let r = last_result.take();
                            rows.push(TurnUsageRow {
                                session_id: s.id.clone(),
                                turn_id,
                                workspace_id: s.workspace_id.clone(),
                                ts: row.ts,
                                model: r
                                    .as_ref()
                                    .and_then(result_model)
                                    .or_else(|| s.model.clone()),
                                tokens: r.as_ref().map(result_tokens).unwrap_or_default(),
                                cost_usd: cost_usd.unwrap_or(0.0),
                            });
                        }
                        _ => {}
                    }
                }
            }
            for r in &rows {
                if turn_usage::find(w, &r.session_id, &r.turn_id)?.is_none() {
                    turn_usage::upsert(w, r)?;
                }
            }
            w.put_internal(BACKFILL_KEY, "true")?;
            Ok(rows.len())
        })
        .await?;
    Ok(n)
}

pub fn start(d: &Arc<Daemon>) {
    let d = d.clone();
    tokio::spawn(async move {
        match backfill(&d).await {
            Ok(0) => {}
            Ok(n) => tracing::info!("backfilled usage of {n} turn(s)"),
            Err(e) => tracing::warn!("usage backfill failed: {}", e.message()),
        }
    });
}

// ---- stats ---------------------------------------------------------------------------

/// The local calendar day (`YYYY-MM-DD`) of a timestamp in ms.
pub fn local_day(ms: i64) -> String {
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r writes into `tm`, which we own.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    if !ok {
        return "1970-01-01".to_owned();
    }
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

/// Aggregates usage rows into `UsageStats`. `titles` maps workspace ids to
/// their titles (missing = deleted). `days` are the range's local days,
/// oldest first (every day appears, with zeros when idle).
pub fn aggregate(
    range: UsageRange,
    rows: &[TurnUsageRow],
    titles: &HashMap<String, String>,
    days: &[String],
) -> UsageStats {
    let mut tokens = TokenUsage::default();
    let mut cost = 0.0;
    let mut chats: HashSet<&str> = HashSet::new();
    let mut by_day: BTreeMap<String, (f64, u64, HashSet<&str>)> = days
        .iter()
        .map(|d| (d.clone(), (0.0, 0, HashSet::new())))
        .collect();
    let mut by_model: HashMap<String, (f64, u64)> = HashMap::new();
    let mut by_ws: HashMap<&str, (f64, u64)> = HashMap::new();
    for r in rows {
        let t = tokens_total(&r.tokens);
        tokens.input += r.tokens.input;
        tokens.output += r.tokens.output;
        tokens.cache_read += r.tokens.cache_read;
        tokens.cache_write += r.tokens.cache_write;
        cost += r.cost_usd;
        chats.insert(&r.session_id);
        let day = by_day.entry(local_day(r.ts)).or_default();
        day.0 += r.cost_usd;
        day.1 += t;
        day.2.insert(&r.session_id);
        let m = by_model
            .entry(r.model.clone().unwrap_or_else(|| "unknown".to_owned()))
            .or_default();
        m.0 += r.cost_usd;
        m.1 += t;
        let w = by_ws.entry(&r.workspace_id).or_default();
        w.0 += r.cost_usd;
        w.1 += t;
    }
    let total_tokens = tokens_total(&tokens);
    let mut models: Vec<UsageByModel> = by_model
        .into_iter()
        .map(|(model, (c, t))| UsageByModel {
            model,
            cost_usd: c,
            tokens: t,
            share: if cost > 0.0 {
                c / cost
            } else if total_tokens > 0 {
                t as f64 / total_tokens as f64
            } else {
                0.0
            },
        })
        .collect();
    models.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.tokens.cmp(&a.tokens))
    });
    let mut workspaces: Vec<UsageByWorkspace> = by_ws
        .into_iter()
        .map(|(id, (c, t))| UsageByWorkspace {
            workspace_id: id.to_owned(),
            title: titles.get(id).cloned().unwrap_or_default(),
            deleted: !titles.contains_key(id),
            cost_usd: c,
            tokens: t,
        })
        .collect();
    workspaces.sort_by(|a, b| {
        b.cost_usd
            .partial_cmp(&a.cost_usd)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.tokens.cmp(&a.tokens))
    });
    UsageStats {
        range,
        chats: chats.len() as u32,
        turns: rows.len() as u32,
        cost_usd: cost,
        tokens,
        by_day: by_day
            .into_iter()
            .map(|(day, (c, t, s))| UsageDay {
                day,
                cost_usd: c,
                tokens: t,
                chats: s.len() as u32,
            })
            .collect(),
        by_model: models,
        by_workspace: workspaces,
    }
}

/// `usage.stats`.
pub async fn stats(d: &Arc<Daemon>, range: UsageRange) -> ApiResult<UsageStats> {
    // The backfill runs at start; make sure it finished before reading.
    backfill(d).await?;
    let now = crate::now_ms();
    let day_ms = 86_400_000;
    let since = now - range.days() * day_ms;
    let (rows, titles) = d
        .store
        .read_async(move |r| {
            let rows = turn_usage::list_since(r, since)?;
            let titles: HashMap<String, String> = r
                .list_workspaces(None)?
                .into_iter()
                .map(|w| (w.id, w.title))
                .collect();
            Ok((rows, titles))
        })
        .await?;
    let mut days: Vec<String> = (0..range.days())
        .rev()
        .map(|i| local_day(now - i * day_ms))
        .collect();
    days.dedup();
    Ok(aggregate(range, &rows, &titles, &days))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rate_limit_events_fill_windows() {
        let mut l = UsageLimits::default();
        assert!(apply_rate_limit_event(
            &mut l,
            &json!({"type": "rate_limit_event", "rate_limit_info": {
                "status": "allowed_warning", "rateLimitType": "five_hour",
                "utilization": 0.82, "resetsAt": 1_800_000_000}}),
            5
        ));
        let w = l.five_hour.clone().unwrap();
        assert_eq!(w.status, UsageWindowStatus::Warning);
        assert_eq!(w.resets_at, Some(1_800_000_000_000));
        assert!((w.used_percent.unwrap() - 82.0).abs() < 1e-9);
        assert_eq!(l.status, UsageStatus::Warning);
        assert_eq!(l.updated_at, Some(5));
        apply_rate_limit_event(
            &mut l,
            &json!({"rate_limit_info": {"status": "rejected", "rateLimitType": "seven_day"}}),
            6,
        );
        assert_eq!(l.status, UsageStatus::Limited);
        assert!(!apply_rate_limit_event(&mut l, &json!({"type": "x"}), 7));
    }

    #[test]
    fn usage_limit_errors() {
        assert_eq!(
            usage_limit_error("Claude AI usage limit reached|1800000000"),
            Some(Some(1_800_000_000_000))
        );
        assert_eq!(
            usage_limit_error("You've hit your limit · resets 3pm"),
            Some(None)
        );
        assert_eq!(usage_limit_error("Reached the turn limit"), None);
        assert_eq!(
            usage_limit_error("API Error: 429 {\"type\":\"rate_limit_error\"}"),
            None
        );
        assert_eq!(usage_limit_error("Rate limit reached for requests"), None);
    }

    #[test]
    fn aggregation() {
        let row = |s: &str, ws: &str, ts: i64, model: &str, cost: f64, input: u64| TurnUsageRow {
            session_id: s.into(),
            turn_id: format!("{s}-{ts}"),
            workspace_id: ws.into(),
            ts,
            model: Some(model.into()),
            tokens: TokenUsage {
                input,
                output: 10,
                cache_read: 0,
                cache_write: 0,
            },
            cost_usd: cost,
        };
        let now = 1_764_700_000_000;
        let rows = vec![
            row("a", "w1", now, "opus", 1.0, 90),
            row("a", "w1", now + 1, "opus", 0.5, 40),
            row("b", "w2", now + 2, "haiku", 0.5, 0),
        ];
        let titles: HashMap<String, String> = [("w1".to_owned(), "Tacoma".to_owned())].into();
        let days = vec![local_day(now)];
        let s = aggregate(UsageRange::Days7, &rows, &titles, &days);
        assert_eq!(s.chats, 2);
        assert_eq!(s.turns, 3);
        assert!((s.cost_usd - 2.0).abs() < 1e-9);
        assert_eq!(s.tokens.input, 130);
        assert_eq!(s.by_day.len(), 1);
        assert_eq!(s.by_day[0].chats, 2);
        assert_eq!(s.by_model[0].model, "opus");
        assert!((s.by_model[0].share - 0.75).abs() < 1e-9);
        assert_eq!(s.by_workspace[0].title, "Tacoma");
        assert!(s.by_workspace[1].deleted);
    }
}
