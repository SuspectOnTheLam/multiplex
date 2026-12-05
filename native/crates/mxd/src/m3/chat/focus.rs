//! `client.focus` (protocols §5.7 "Unread and focus"): what each connected
//! client shows. A session is focused while some live client reports it
//! with `appActive: true`; turns that end and interactions raised while it
//! isn't focused make it unread.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use mx_proto::m3::chat::ClientFocusParams;
use mx_store::Queries;

use crate::daemon::Daemon;
use crate::error::ApiResult;
use crate::hub::Client;

#[derive(Default)]
pub struct FocusTable {
    /// Client id → (the client, its focus). A client that went away no
    /// longer upgrades and no longer counts.
    by_client: Mutex<HashMap<u64, (Weak<Client>, ClientFocusParams)>>,
}

impl FocusTable {
    /// Records a client's focus (replacing the previous one).
    pub fn set(&self, client: &Arc<Client>, p: ClientFocusParams) {
        let mut m = self.by_client.lock().unwrap_or_else(|e| e.into_inner());
        m.retain(|_, (c, _)| c.strong_count() > 0);
        m.insert(client.id, (Arc::downgrade(client), p));
    }

    /// Whether a live client shows `session_id` in an active app.
    pub fn is_focused(&self, session_id: &str) -> bool {
        let m = self.by_client.lock().unwrap_or_else(|e| e.into_inner());
        m.values().any(|(c, f)| {
            c.strong_count() > 0 && f.app_active && f.session_id.as_deref() == Some(session_id)
        })
    }
}

/// `client.focus`: records the focus and marks the focused session read.
pub async fn set(d: &Arc<Daemon>, client: &Arc<Client>, p: ClientFocusParams) -> ApiResult<()> {
    let focused = p.session_id.clone().filter(|_| p.app_active);
    // M4 foundation: presence (team) follows the focused workspace.
    let (focus_ws, active) = (p.workspace_id.clone(), p.app_active);
    d.m3.chat.focus.set(client, p);
    crate::m4::team::on_focus_changed(d, focus_ws.as_deref(), active).await;
    if let Some(sid) = focused {
        // A session that no longer exists is not an error here: the app may
        // report a tab that was just deleted.
        let s2 = sid.clone();
        if d.store
            .read_async(move |r| r.find_session(&s2))
            .await?
            .is_some_and(|s| s.unread)
        {
            crate::session::tabs::set_unread(d, &sid, false).await?;
        }
    }
    Ok(())
}
