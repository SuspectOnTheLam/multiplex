//! GitHub rate-limit back-off for the PR poller (m3-parity §7.5): the
//! remaining REST (`core`) and GraphQL budgets are read with `gh api
//! rate_limit` at most every 10 minutes; when either is below
//! [`LOW_WATER`] the poller pauses until its reset, and `workspace.prStatus`
//! answers from its cache unless asked to refresh.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::daemon::Daemon;
use crate::error::blocking;

/// How often the budget is read.
pub const CHECK_EVERY: Duration = Duration::from_secs(600);
/// The poller pauses below this many remaining requests.
pub const LOW_WATER: u64 = 100;

#[derive(Default)]
pub struct RateState(Mutex<(Option<Instant>, Option<i64>)>);

/// Whether the poller should pause now, given the remaining budget and the
/// reset time (pure).
pub fn paused(remaining: u64, reset_ms: i64, now_ms: i64) -> Option<i64> {
    (remaining < LOW_WATER && reset_ms > now_ms).then_some(reset_ms)
}

/// Whether a pause is in effect now (no GitHub call).
pub fn paused_now(d: &Daemon) -> bool {
    let g = d.m3.git.rate.0.lock().unwrap_or_else(|e| e.into_inner());
    g.1.is_some_and(|until| until > crate::now_ms())
}

/// Whether GitHub's rate limit is nearly spent (checked every
/// [`CHECK_EVERY`]).
pub async fn limited(d: &Daemon) -> bool {
    let now = crate::now_ms();
    let due = {
        let g = d.m3.git.rate.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = g.1
            && until > now
        {
            return true;
        }
        g.0.is_none_or(|t| t.elapsed() >= CHECK_EVERY)
    };
    if !due {
        return false;
    }
    let gh = crate::m2::gh_config(d).await;
    let dir = std::env::temp_dir();
    let r = blocking(move || mx_git::gh::rate_limit(&dir, &gh)).await;
    let until = match r {
        Ok((remaining, reset)) => paused(remaining, reset, now),
        Err(e) => {
            tracing::debug!("rate limit unknown: {}", e.message());
            None
        }
    };
    if let Some(u) = until {
        tracing::info!("GitHub rate limit nearly spent; PR polling pauses until {u}");
    }
    *d.m3.git.rate.0.lock().unwrap_or_else(|e| e.into_inner()) = (Some(Instant::now()), until);
    until.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing() {
        assert_eq!(paused(5000, 10, 0), None);
        assert_eq!(paused(10, 2000, 1000), Some(2000));
        assert_eq!(paused(10, 500, 1000), None);
    }
}
