//! `Settings.remoteKeepAwake` (protocols §5.4.7): while remote control is on
//! (and signed in) and the Mac is on AC power, hold `caffeinate -s` so the
//! Mac stays reachable. Released on battery, when either setting goes off,
//! and at shutdown.

use std::sync::Arc;
use std::time::Duration;

use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::daemon::Daemon;

const CAFFEINATE: &str = "/usr/bin/caffeinate";
/// How often power and settings are re-checked.
const POLL: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct KeepAwake {
    child: Mutex<Option<Child>>,
}

impl KeepAwake {
    pub async fn is_held(&self) -> bool {
        self.child.lock().await.is_some()
    }

    async fn hold(&self) {
        let mut g = self.child.lock().await;
        if let Some(c) = g.as_mut()
            && matches!(c.try_wait(), Ok(None))
        {
            return;
        }
        let pid = std::process::id().to_string();
        match Command::new(CAFFEINATE)
            .args(["-s", "-w", &pid])
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => {
                tracing::info!("keeping this Mac awake for remote control");
                *g = Some(c);
            }
            Err(e) => tracing::warn!("could not start caffeinate: {e}"),
        }
    }

    pub async fn release(&self) {
        if let Some(mut c) = self.child.lock().await.take() {
            let _ = c.kill().await;
            tracing::info!("no longer keeping this Mac awake");
        }
    }
}

/// Whether `pmset -g batt` says the Mac draws from AC power.
pub fn on_ac_power(pmset: &str) -> bool {
    pmset.contains("'AC Power'")
}

async fn ac_power() -> bool {
    match Command::new("/usr/bin/pmset")
        .args(["-g", "batt"])
        .output()
        .await
    {
        Ok(out) => on_ac_power(&String::from_utf8_lossy(&out.stdout)),
        // Unknown: don't keep a laptop awake on a guess.
        Err(_) => false,
    }
}

/// Whether the settings ask for the assertion.
pub fn wanted(s: &mx_proto::Settings) -> bool {
    s.remote_control_enabled && s.m3.remote_keep_awake && s.account.is_some()
}

pub fn start(d: &Arc<Daemon>) {
    if !std::path::Path::new(CAFFEINATE).exists() {
        return;
    }
    let d = d.clone();
    tokio::spawn(async move {
        let mut shutdown = d.shutdown_signal();
        loop {
            let want = d.settings().await.map(|s| wanted(&s)).unwrap_or(false);
            let k = &d.m3.cloud.keep_awake;
            if want && ac_power().await {
                k.hold().await;
            } else {
                k.release().await;
            }
            tokio::select! {
                _ = tokio::time::sleep(POLL) => {}
                _ = shutdown.changed() => break,
            }
            if d.is_shutting_down() {
                break;
            }
        }
        d.m3.cloud.keep_awake.release().await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_and_settings() {
        assert!(on_ac_power(
            "Now drawing from 'AC Power'\n -InternalBattery-0\t100%; charged"
        ));
        assert!(!on_ac_power(
            "Now drawing from 'Battery Power'\n -InternalBattery-0\t80%"
        ));
        let mut s = mx_store::default_settings("/tmp");
        assert!(!wanted(&s));
        s.remote_control_enabled = true;
        s.m3.remote_keep_awake = true;
        assert!(!wanted(&s), "signed out");
        s.account = Some(mx_proto::Account {
            user_id: "u".into(),
            login: "l".into(),
            avatar_url: None,
        });
        assert!(wanted(&s));
        s.remote_control_enabled = false;
        assert!(!wanted(&s));
    }
}
