//! A manager-wide observer of every PTY: spawn, output, title, exit and
//! removal. The daemon uses it for PTY metadata events and for scanning
//! output for localhost URLs, without subscribing (a subscriber would count
//! toward flow control).

use std::sync::{Arc, Mutex};

use crate::pty::lock;

/// Called from the PTY's own threads, never while one of its locks is held,
/// so an observer may call back into the [`PtyManager`](crate::PtyManager).
/// Keep the work small: output callbacks run on the pump thread.
pub trait PtyObserver: Send + Sync + 'static {
    /// A PTY was started and is listed.
    fn spawned(&self, _pty_id: &str, _workspace_id: &str) {}
    /// A chunk of output, in order, after the mirror saw it.
    fn output(&self, _pty_id: &str, _bytes: &[u8]) {}
    /// The effective title changed.
    fn title(&self, _pty_id: &str, _title: &str) {}
    /// The process exited (the exit is reported to subscribers).
    fn exited(&self, _pty_id: &str, _workspace_id: &str, _code: i32) {}
    /// The PTY was closed and is no longer listed.
    fn removed(&self, _pty_id: &str, _workspace_id: &str) {}
}

/// The slot every PTY of a manager reads its observer from.
#[derive(Default, Clone)]
pub(crate) struct ObserverSlot(Arc<Mutex<Option<Arc<dyn PtyObserver>>>>);

impl ObserverSlot {
    pub(crate) fn set(&self, observer: Option<Arc<dyn PtyObserver>>) {
        *lock(&self.0) = observer;
    }

    /// The current observer, cloned out so no lock is held while calling it.
    pub(crate) fn get(&self) -> Option<Arc<dyn PtyObserver>> {
        lock(&self.0).clone()
    }
}

impl std::fmt::Debug for ObserverSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObserverSlot")
            .field("set", &lock(&self.0).is_some())
            .finish()
    }
}
