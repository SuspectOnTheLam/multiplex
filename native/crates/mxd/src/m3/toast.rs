//! In-app toasts (`notifications` topic, type `toast`; feature `toasts`) and
//! `notify` events (§5.5), shared by every area.

use mx_proto::m3::shared::{Toast, ToastAction, ToastLevel};
use mx_proto::{EventBody, NotifyReason, Topic};

use crate::daemon::Daemon;

/// Publishes a toast. An empty `id` gets a fresh one.
pub fn send(d: &Daemon, mut toast: Toast) {
    if toast.id.is_empty() {
        toast.id = crate::new_id();
    }
    tracing::debug!(level = ?toast.level, "toast: {}", toast.title);
    d.hub
        .publish(Topic::Notifications, EventBody::Toast { toast });
}

/// A toast with a level, title and optional body.
pub fn toast(level: ToastLevel, title: impl Into<String>, body: Option<String>) -> Toast {
    Toast {
        id: crate::new_id(),
        level,
        title: title.into(),
        body,
        workspace_id: None,
        action: None,
    }
}

/// Shorthands.
pub fn info(d: &Daemon, title: impl Into<String>) {
    send(d, toast(ToastLevel::Info, title, None));
}

pub fn warning(d: &Daemon, title: impl Into<String>, workspace_id: Option<&str>) {
    let mut t = toast(ToastLevel::Warning, title, None);
    t.workspace_id = workspace_id.map(str::to_owned);
    send(d, t);
}

/// An error toast with an optional action (a `multiplex://` deep link).
pub fn error(
    d: &Daemon,
    title: impl Into<String>,
    body: Option<String>,
    workspace_id: Option<&str>,
    action: Option<ToastAction>,
) {
    let mut t = toast(ToastLevel::Error, title, body);
    t.workspace_id = workspace_id.map(str::to_owned);
    t.action = action;
    send(d, t);
}

/// Emits a `notify` event (desktop notification; the app filters by focus
/// and settings). `session_id` None is sent as `""` (§5.5).
pub fn notify(
    d: &Daemon,
    ws_id: &str,
    session_id: Option<&str>,
    reason: NotifyReason,
    title: String,
    body: Option<String>,
) {
    notify_with(d, ws_id, session_id, reason, title, body, None);
}

/// [`notify`] with the `interaction` kind of a `needsInput` notification.
pub fn notify_with(
    d: &Daemon,
    ws_id: &str,
    session_id: Option<&str>,
    reason: NotifyReason,
    title: String,
    body: Option<String>,
    interaction: Option<mx_proto::InteractionKind>,
) {
    d.hub.publish(
        Topic::Notifications,
        EventBody::Notify {
            workspace_id: ws_id.to_owned(),
            session_id: session_id.unwrap_or_default().to_owned(),
            reason,
            title,
            body: body.unwrap_or_default(),
            interaction,
        },
    );
}

pub(super) fn features(_d: &Daemon) -> Vec<&'static str> {
    vec![mx_proto::features::m3::TOASTS]
}
