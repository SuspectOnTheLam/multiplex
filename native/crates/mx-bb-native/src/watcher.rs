//! In-process file watching (hot path H5).
//!
//! Target seam: `HostWatcher` (`packages/host-watcher/src/host-watcher-types.ts`)
//! and its lower `ParcelWatcherBackend.subscribe`, with bb's 75/500 ms
//! debounce and rescan/overflow semantics. `notify` replaces the forked
//! `@parcel/watcher` child; [`IgnoreMatcher`] replaces the per-batch
//! `git check-ignore --stdin -z` spawn in `workspace-root-ignores.ts`.
//!
//! JS API today:
//! - `watcherBackend(): string` (the `notify` backend for this platform)
//! - `class WatcherIgnoreMatcher(root)` with `isIgnored(paths): boolean[]`
//!   and `invalidate()`
//!
//! Next (owner): `watcherSubscribe(root, options, callback)` returning a
//! handle with `unsubscribe()`, built on `notify::recommended_watcher` and a
//! napi `ThreadsafeFunction`.

use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// Name of the `notify` backend compiled for this platform, e.g.
/// `FsEventWatcher`, `INotifyWatcher`, `ReadDirectoryChangesWatcher`.
pub fn backend_name() -> &'static str {
    let full = std::any::type_name::<notify::RecommendedWatcher>();
    full.rsplit("::").next().unwrap_or(full)
}

/// Gitignore semantics for one work tree, without spawning git: the
/// `.gitignore` of every directory from the root down, plus
/// `.git/info/exclude` at the root. A path inside an ignored directory is
/// ignored. Matchers are cached per directory until [`invalidate`].
///
/// [`invalidate`]: IgnoreMatcher::invalidate
pub struct IgnoreMatcher {
    root: PathBuf,
    cache: HashMap<PathBuf, Option<Gitignore>>,
}

impl IgnoreMatcher {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        IgnoreMatcher {
            root: root.into(),
            cache: HashMap::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn invalidate(&mut self) {
        self.cache.clear();
    }

    fn matcher(&mut self, dir: &Path) -> Option<&Gitignore> {
        if !self.cache.contains_key(dir) {
            let mut builder = GitignoreBuilder::new(dir);
            let mut any = false;
            let mut sources = vec![dir.join(".gitignore")];
            if dir == self.root {
                sources.push(dir.join(".git").join("info").join("exclude"));
            }
            for source in sources {
                if source.is_file() && builder.add(&source).is_none() {
                    any = true;
                }
            }
            let built = if any { builder.build().ok() } else { None };
            self.cache.insert(dir.to_path_buf(), built);
        }
        self.cache.get(dir).and_then(Option::as_ref)
    }

    fn decide(&mut self, path: &Path, is_dir: bool) -> Option<bool> {
        let mut dirs: Vec<PathBuf> = path
            .ancestors()
            .skip(1)
            .take_while(|d| d.starts_with(&self.root))
            .map(Path::to_path_buf)
            .collect();
        for dir in dirs.drain(..) {
            if let Some(m) = self.matcher(&dir) {
                match m.matched(path, is_dir) {
                    Match::Ignore(_) => return Some(true),
                    Match::Whitelist(_) => return Some(false),
                    Match::None => {}
                }
            }
        }
        None
    }

    /// Whether `path` (absolute, or relative to the root) is ignored.
    pub fn is_ignored(&mut self, path: &Path, is_dir: bool) -> bool {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        let Ok(relative) = absolute.strip_prefix(&self.root).map(Path::to_path_buf) else {
            return false;
        };
        let parts: Vec<Component> = relative.components().collect();
        let mut current = self.root.clone();
        for (index, part) in parts.iter().enumerate() {
            current.push(part.as_os_str());
            let last = index + 1 == parts.len();
            if part.as_os_str() == ".git" {
                return true;
            }
            if self.decide(&current, if last { is_dir } else { true }) == Some(true) {
                return true;
            }
        }
        false
    }
}

/// In-process replacement for the forked `@parcel/watcher` child: one
/// `notify` watcher per subscribed root, events coalesced per path the way
/// parcel's `EventList` does, delivered in batches after 10 ms without new
/// events (500 ms at most). Errors use parcel's messages, so
/// `packages/host-watcher` keeps its rescan/overflow handling unchanged:
/// FSEvents drops become `... File system must be re-scanned.` and a batch
/// over 10,000 events becomes `Watcher event batch was too large to
/// deliver` (what the parcel child reports as `events-dropped`).
pub mod subscription {
    use super::macos_exact_path_exists;
    use notify::event::{EventKind, ModifyKind};
    use notify::{RecursiveMode, Watcher};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    pub const EVENTS_DROPPED_MESSAGE: &str = "Watcher event batch was too large to deliver";
    pub const MAX_EVENTS_PER_BATCH: usize = 10_000;
    const QUIET: Duration = Duration::from_millis(10);
    const MAX_WAIT: Duration = Duration::from_millis(500);

    /// Ignore rules applied before batching. `paths` are absolute prefixes
    /// (parcel's `ignorePaths`); a `(name, min_index)` segment drops a path
    /// whose relative segment at an index `>= min_index` equals `name`,
    /// which is exactly what picomatch does for `**/name/**` (0) and
    /// `*/**/name/**` (1).
    #[derive(Debug, Clone, Default)]
    pub struct IgnoreRules {
        pub paths: Vec<PathBuf>,
        pub segments: Vec<(String, usize)>,
    }

    impl IgnoreRules {
        pub fn is_ignored(&self, root: &Path, path: &Path) -> bool {
            if self.paths.iter().any(|p| path == p || path.starts_with(p)) {
                return true;
            }
            let Ok(relative) = path.strip_prefix(root) else {
                return false;
            };
            if self.segments.is_empty() {
                return false;
            }
            relative.components().enumerate().any(|(index, part)| {
                let part = part.as_os_str();
                self.segments
                    .iter()
                    .any(|(name, min_index)| index >= *min_index && part == name.as_str())
            })
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ChangeType {
        Create,
        Update,
        Delete,
    }

    impl ChangeType {
        pub fn as_str(self) -> &'static str {
            match self {
                ChangeType::Create => "create",
                ChangeType::Update => "update",
                ChangeType::Delete => "delete",
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Batch {
        Events(Vec<(String, ChangeType)>),
        Error(String),
    }

    #[derive(Debug, Default, Clone, Copy)]
    struct PathFlags {
        created: bool,
        removed: bool,
        modified: bool,
        renamed: bool,
    }

    fn decide(path: &Path, flags: PathFlags) -> Option<ChangeType> {
        let PathFlags {
            created,
            removed,
            modified,
            renamed,
        } = flags;
        if created && !(removed || modified || renamed) {
            return Some(ChangeType::Create);
        }
        if removed && !(created || modified || renamed) {
            return Some(ChangeType::Delete);
        }
        if modified && !(created || removed || renamed) {
            return std::fs::symlink_metadata(path)
                .is_ok()
                .then_some(ChangeType::Update);
        }
        if !macos_exact_path_exists(path) {
            return Some(ChangeType::Delete);
        }
        Some(if created || renamed {
            ChangeType::Create
        } else {
            ChangeType::Update
        })
    }

    #[derive(Default)]
    struct State {
        pending: BTreeMap<PathBuf, PathFlags>,
        error: Option<String>,
        first: Option<Instant>,
        last: Option<Instant>,
        closed: bool,
    }

    type Shared = Arc<(Mutex<State>, Condvar)>;

    fn rescan_message(info: Option<&str>) -> String {
        match info {
            Some("rescan: user dropped") => {
                "Events were dropped by the FSEvents client. File system must be re-scanned."
            }
            Some("rescan: kernel dropped") => {
                "Events were dropped by the kernel. File system must be re-scanned."
            }
            _ => "Too many events. File system must be re-scanned.",
        }
        .to_string()
    }

    fn record(
        shared: &Shared,
        root: &Path,
        canonical: &Path,
        rules: &IgnoreRules,
        event: notify::Result<notify::Event>,
    ) {
        let (lock, ready) = &**shared;
        let mut state = lock.lock().unwrap();
        if state.closed {
            return;
        }
        match event {
            Err(error) => {
                if state.error.is_none() {
                    state.error = Some(error.to_string());
                }
            }
            Ok(event) if event.need_rescan() => {
                if state.error.is_none() {
                    state.error = Some(rescan_message(event.info()));
                }
            }
            Ok(event) => {
                let flag: fn(&mut PathFlags) = match event.kind {
                    EventKind::Create(_) => |f| f.created = true,
                    EventKind::Remove(_) => |f| f.removed = true,
                    EventKind::Modify(ModifyKind::Name(_)) => |f| f.renamed = true,
                    EventKind::Modify(_) => |f| f.modified = true,
                    _ => return,
                };
                let mut any = false;
                for path in &event.paths {
                    let mapped = match path.strip_prefix(canonical) {
                        Ok(relative) if canonical != root => root.join(relative),
                        _ => path.clone(),
                    };
                    if rules.is_ignored(root, &mapped) {
                        continue;
                    }
                    flag(state.pending.entry(mapped).or_default());
                    any = true;
                }
                if !any {
                    return;
                }
            }
        }
        let now = Instant::now();
        state.first.get_or_insert(now);
        state.last = Some(now);
        ready.notify_all();
    }

    fn flush_loop(shared: Shared, deliver: impl Fn(Batch)) {
        let (lock, ready) = &*shared;
        let mut last_delivery: Option<Instant> = None;
        loop {
            let (pending, error) = {
                let mut state = lock.lock().unwrap();
                loop {
                    if state.closed {
                        return;
                    }
                    match (state.first, state.last) {
                        (Some(first), Some(last)) => {
                            let now = Instant::now();
                            // Like parcel's Debounce: the first change after a quiet
                            // spell (no delivery for MAX_WAIT) goes out at once; changes
                            // that follow are batched until QUIET passes.
                            let leading =
                                last_delivery.is_none_or(|at| now - at > MAX_WAIT);
                            let quiet_left = QUIET.saturating_sub(now - last);
                            let max_left = MAX_WAIT.saturating_sub(now - first);
                            if leading || quiet_left.is_zero() || max_left.is_zero() {
                                break;
                            }
                            state = ready
                                .wait_timeout(state, quiet_left.min(max_left))
                                .unwrap()
                                .0;
                        }
                        _ => state = ready.wait(state).unwrap(),
                    }
                }
                state.first = None;
                state.last = None;
                last_delivery = Some(Instant::now());
                (std::mem::take(&mut state.pending), state.error.take())
            };
            if let Some(error) = error {
                deliver(Batch::Error(error));
                continue;
            }
            let events: Vec<(String, ChangeType)> = pending
                .into_iter()
                .filter_map(|(path, flags)| {
                    decide(&path, flags).map(|t| (path.to_string_lossy().into_owned(), t))
                })
                .collect();
            if events.len() > MAX_EVENTS_PER_BATCH {
                deliver(Batch::Error(EVENTS_DROPPED_MESSAGE.to_string()));
            } else if !events.is_empty() {
                deliver(Batch::Events(events));
            }
        }
    }

    pub struct Subscription {
        shared: Shared,
        watcher: Option<notify::RecommendedWatcher>,
    }

    impl Subscription {
        /// Stop watching. No batch is delivered after this returns.
        pub fn close(&mut self) {
            let (lock, ready) = &*self.shared;
            lock.lock().unwrap().closed = true;
            ready.notify_all();
            if let Some(watcher) = self.watcher.take() {
                std::thread::spawn(move || drop(watcher));
            }
        }
    }

    impl Drop for Subscription {
        fn drop(&mut self) {
            self.close();
        }
    }

    pub fn subscribe(
        root: &Path,
        rules: IgnoreRules,
        deliver: impl Fn(Batch) + Send + 'static,
    ) -> Result<Subscription, String> {
        let metadata = std::fs::metadata(root).map_err(|e| e.to_string())?;
        if !metadata.is_dir() {
            return Err(format!("Not a directory: {}", root.display()));
        }
        let canonical = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
        let shared: Shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let handler_shared = shared.clone();
        let handler_root = root.to_path_buf();
        let mut watcher = notify::recommended_watcher(move |event| {
            record(&handler_shared, &handler_root, &canonical, &rules, event)
        })
        .map_err(|e| e.to_string())?;
        watcher
            .watch(root, RecursiveMode::Recursive)
            .map_err(|e| e.to_string())?;
        let flusher_shared = shared.clone();
        std::thread::Builder::new()
            .name("mx-watcher-flush".to_string())
            .spawn(move || flush_loop(flusher_shared, deliver))
            .map_err(|e| e.to_string())?;
        Ok(Subscription {
            shared,
            watcher: Some(watcher),
        })
    }
}

/// parcel's `pathExists` on macOS: the path exists with exactly this
/// spelling (a case-only rename on a case-insensitive volume reports the
/// old spelling as gone). Elsewhere: `lstat` succeeds.
#[cfg(target_os = "macos")]
pub fn macos_exact_path_exists(path: &Path) -> bool {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStrExt;
    const O_RDONLY: c_int = 0;
    const O_SYMLINK: c_int = 0x0020_0000;
    const F_GETPATH: c_int = 50;
    const MAXPATHLEN: usize = 1024;
    unsafe extern "C" {
        fn open(path: *const c_char, flags: c_int, ...) -> c_int;
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
        fn close(fd: c_int) -> c_int;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path is NUL-terminated; the fd is closed below.
    let fd = unsafe { open(c_path.as_ptr(), O_RDONLY | O_SYMLINK) };
    if fd < 0 {
        return false;
    }
    let mut buffer = [0u8; MAXPATHLEN];
    // SAFETY: F_GETPATH writes at most MAXPATHLEN bytes into buffer.
    let ok = unsafe { fcntl(fd, F_GETPATH, buffer.as_mut_ptr()) } != -1;
    // SAFETY: fd came from open above.
    unsafe { close(fd) };
    if !ok {
        return false;
    }
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    &buffer[..end] == path.as_os_str().as_bytes()
}

#[cfg(not(target_os = "macos"))]
pub fn macos_exact_path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

#[cfg(feature = "napi-bindings")]
mod bindings {
    use napi::bindgen_prelude::*;
    use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
    use napi_derive::napi;
    use std::path::{Path, PathBuf};

    #[napi]
    pub fn watcher_backend() -> String {
        super::backend_name().to_string()
    }

    #[napi]
    pub struct WatcherIgnoreMatcher {
        inner: super::IgnoreMatcher,
    }

    #[napi]
    impl WatcherIgnoreMatcher {
        #[napi(constructor)]
        pub fn new(root: String) -> Self {
            WatcherIgnoreMatcher {
                inner: super::IgnoreMatcher::new(root),
            }
        }

        /// A trailing `/` marks a directory.
        #[napi]
        pub fn is_ignored(&mut self, paths: Vec<String>) -> Vec<bool> {
            paths
                .iter()
                .map(|p| {
                    let is_dir = p.ends_with('/');
                    self.inner
                        .is_ignored(Path::new(p.trim_end_matches('/')), is_dir)
                })
                .collect()
        }

        #[napi]
        pub fn invalidate(&mut self) {
            self.inner.invalidate();
        }
    }

    #[napi(object)]
    pub struct WatcherEvent {
        pub path: String,
        #[napi(js_name = "type")]
        pub kind: String,
    }

    #[napi(object)]
    pub struct WatcherBatch {
        pub events: Vec<WatcherEvent>,
        pub error: Option<String>,
    }

    #[napi(object)]
    pub struct WatcherIgnoreSegment {
        pub name: String,
        pub min_index: u32,
    }

    #[napi(object)]
    pub struct WatcherSubscribeOptions {
        pub ignore_paths: Vec<String>,
        pub ignore_segments: Vec<WatcherIgnoreSegment>,
    }

    /// One `notify` subscription (`watcherSubscribe`).
    #[napi]
    pub struct WatcherSubscription {
        inner: Option<super::subscription::Subscription>,
    }

    #[napi]
    impl WatcherSubscription {
        /// Stop watching; no callback runs for this subscription afterwards
        /// except batches already queued to the JS thread.
        #[napi]
        pub fn unsubscribe(&mut self) {
            if let Some(mut inner) = self.inner.take() {
                inner.close();
            }
        }
    }

    type BatchCallback =
        ThreadsafeFunction<WatcherBatch, Unknown<'static>, WatcherBatch, Status, false, true>;

    /// Watch `dir` recursively in-process; `callback` receives
    /// `{ events, error }` batches with parcel's event and error shapes.
    #[napi(
        ts_args_type = "dir: string, options: WatcherSubscribeOptions, callback: (batch: WatcherBatch) => void"
    )]
    pub fn watcher_subscribe(
        dir: String,
        options: WatcherSubscribeOptions,
        callback: BatchCallback,
    ) -> Result<WatcherSubscription> {
        let rules = super::subscription::IgnoreRules {
            paths: options
                .ignore_paths
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            segments: options
                .ignore_segments
                .into_iter()
                .map(|s| (s.name, s.min_index as usize))
                .collect(),
        };
        let inner = super::subscription::subscribe(Path::new(&dir), rules, move |batch| {
            let value = match batch {
                super::subscription::Batch::Events(events) => WatcherBatch {
                    events: events
                        .into_iter()
                        .map(|(path, kind)| WatcherEvent {
                            path,
                            kind: kind.as_str().to_string(),
                        })
                        .collect(),
                    error: None,
                },
                super::subscription::Batch::Error(error) => WatcherBatch {
                    events: Vec::new(),
                    error: Some(error),
                },
            };
            callback.call(value, ThreadsafeFunctionCallMode::NonBlocking);
        })
        .map_err(Error::from_reason)?;
        Ok(WatcherSubscription { inner: Some(inner) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn backend_is_named() {
        assert!(backend_name().ends_with("Watcher"), "{}", backend_name());
    }

    #[test]
    fn gitignore_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join(".git/info")).unwrap();
        fs::create_dir_all(root.join("sub/deep")).unwrap();
        fs::write(root.join(".gitignore"), "*.log\nbuild/\n!keep.log\n").unwrap();
        fs::write(root.join(".git/info/exclude"), "secret.txt\n").unwrap();
        fs::write(root.join("sub/.gitignore"), "local.txt\n").unwrap();

        let mut m = IgnoreMatcher::new(root);
        assert!(m.is_ignored(Path::new("a.log"), false));
        assert!(!m.is_ignored(Path::new("keep.log"), false));
        assert!(m.is_ignored(Path::new("build"), true));
        assert!(m.is_ignored(Path::new("build/out/x.js"), false));
        assert!(m.is_ignored(Path::new("secret.txt"), false));
        assert!(m.is_ignored(Path::new("sub/local.txt"), false));
        assert!(!m.is_ignored(Path::new("local.txt"), false));
        assert!(m.is_ignored(Path::new("sub/deep/z.log"), false));
        assert!(m.is_ignored(Path::new(".git/HEAD"), false));
        assert!(!m.is_ignored(Path::new("src/main.rs"), false));
        assert!(!m.is_ignored(&root.join("src/lib.rs"), false));

        fs::write(root.join(".gitignore"), "").unwrap();
        assert!(m.is_ignored(Path::new("a.log"), false));
        m.invalidate();
        assert!(!m.is_ignored(Path::new("a.log"), false));
    }
}
