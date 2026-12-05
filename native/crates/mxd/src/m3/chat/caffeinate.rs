//! `Settings.caffeinate` (protocols §5.7): while any session works, hold
//! `/usr/bin/caffeinate -i -w <daemon pid>`; release it 30 s after the last
//! session went idle; never on battery below 10%.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::daemon::Daemon;

const CAFFEINATE: &str = "/usr/bin/caffeinate";
/// How long the assertion outlives the last working session.
pub const RELEASE_AFTER: Duration = Duration::from_secs(30);
/// How often the daemon re-checks (besides state changes).
const POLL: Duration = Duration::from_secs(5);
/// Below this battery level the Mac may sleep.
pub const MIN_BATTERY_PERCENT: u32 = 10;

#[derive(Default)]
pub struct Caffeinate {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    child: Option<Child>,
    idle_since: Option<Instant>,
}

impl Caffeinate {
    /// Whether the assertion is held (for tests and diagnostics).
    pub async fn is_held(&self) -> bool {
        self.inner.lock().await.child.is_some()
    }

    pub async fn release(&self) {
        let mut g = self.inner.lock().await;
        if let Some(mut c) = g.child.take() {
            let _ = c.kill().await;
            tracing::info!("caffeinate released");
        }
        g.idle_since = None;
    }

    async fn hold(&self) {
        let mut g = self.inner.lock().await;
        g.idle_since = None;
        if let Some(c) = g.child.as_mut()
            && matches!(c.try_wait(), Ok(None))
        {
            return;
        }
        let pid = std::process::id().to_string();
        match Command::new(CAFFEINATE)
            .args(["-i", "-w", &pid])
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => {
                tracing::info!("caffeinate held while agents work");
                g.child = Some(c);
            }
            Err(e) => tracing::warn!("could not start caffeinate: {e}"),
        }
    }

    async fn idle(&self) {
        let release = {
            let mut g = self.inner.lock().await;
            if g.child.is_none() {
                return;
            }
            let since = *g.idle_since.get_or_insert_with(Instant::now);
            since.elapsed() >= RELEASE_AFTER
        };
        if release {
            self.release().await;
        }
    }
}

/// The battery level when running on battery; `None` on AC power or when
/// unknown. Parses `pmset -g batt`.
pub fn parse_battery(out: &str) -> Option<u32> {
    if out.contains("'AC Power'") {
        return None;
    }
    let pct = out.split('%').next()?;
    let digits: String = pct
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().ok()
}

async fn battery_low() -> bool {
    let Ok(out) = Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .output()
        .await
    else {
        return false;
    };
    parse_battery(&String::from_utf8_lossy(&out.stdout)).is_some_and(|p| p < MIN_BATTERY_PERCENT)
}

pub fn start(d: &Arc<Daemon>) {
    if !std::path::Path::new(CAFFEINATE).exists() {
        return;
    }
    let d = d.clone();
    tokio::spawn(async move {
        let mut shutdown = d.shutdown_signal();
        loop {
            let enabled = d.settings().await.map(|s| s.m3.caffeinate).unwrap_or(false);
            let c = &d.m3.chat.caffeinate;
            if enabled && crate::session::any_working(&d).await && !battery_low().await {
                c.hold().await;
            } else if enabled {
                c.idle().await;
            } else {
                c.release().await;
            }
            tokio::select! {
                _ = tokio::time::sleep(POLL) => {}
                _ = shutdown.changed() => break,
            }
            if d.is_shutting_down() {
                break;
            }
        }
        d.m3.chat.caffeinate.release().await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery() {
        assert_eq!(
            parse_battery(
                "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t8%; discharging; 0:20 remaining"
            ),
            Some(8)
        );
        assert_eq!(
            parse_battery("Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t100%; charged"),
            None
        );
        assert_eq!(parse_battery("Now drawing from 'AC Power'"), None);
    }
}
