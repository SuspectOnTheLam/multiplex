//! Process cwd discovery (hot path H8).
//!
//! Replaces `listLsofProcessCwds` / `listLinuxProcessCwds` in
//! `packages/process-utils/src/cwd-processes.ts`: on macOS one
//! `proc_listallpids` + one `proc_pidinfo(PROC_PIDVNODEPATHINFO)` per pid
//! instead of an `lsof -a -d cwd` child process over every process; on
//! Linux the same `/proc/<pid>/cwd` readlinks bb does, off the JS loop.
//! Seam: `experimental_killProcessesWithCwdUnder` behavior; the JS side
//! keeps realpath, grace and kill policy.
//!
//! JS API:
//! - `cwdListProcesses(): ProcessCwd[]`
//! - `cwdProcessesUnder(directories: string[]): Promise<ProcessCwd[]>`

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

pub const SUPPORTED: bool = cfg!(any(target_os = "macos", target_os = "linux"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessCwdEntry {
    pub pid: u32,
    pub cwd: PathBuf,
}

/// Every process whose cwd this user may read. Processes that exit during
/// the scan or that we may not inspect are skipped, like bb does.
pub fn list_process_cwds() -> std::io::Result<Vec<ProcessCwdEntry>> {
    imp::list_process_cwds()
}

/// bb's `isPathUnderDirectory`: equal, or below `directory` at a separator
/// boundary; a Linux `" (deleted)"` suffix is ignored.
pub fn is_path_under_directory(candidate: &str, directory: &str) -> bool {
    let normalized = candidate.strip_suffix(" (deleted)").unwrap_or(candidate);
    if normalized == directory {
        return true;
    }
    let directory = directory.strip_suffix(MAIN_SEPARATOR).unwrap_or(directory);
    normalized.len() > directory.len()
        && normalized.starts_with(directory)
        && normalized[directory.len()..].starts_with(MAIN_SEPARATOR)
}

pub fn processes_under(directories: &[String]) -> std::io::Result<Vec<ProcessCwdEntry>> {
    if directories.is_empty() {
        return Ok(Vec::new());
    }
    let own = std::process::id();
    Ok(list_process_cwds()?
        .into_iter()
        .filter(|entry| entry.pid != own)
        .filter(|entry| {
            let cwd = entry.cwd.to_string_lossy();
            directories
                .iter()
                .any(|directory| is_path_under_directory(&cwd, directory))
        })
        .collect())
}

/// One process as the host daemon's workspace-cleanup check sees it:
/// whether its cwd could be read, and whether its cwd or any file mapped
/// into it (the executable, libraries; what `lsof -d cwd,txt` lists) is
/// `directory` or below it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInspection {
    pub pid: u32,
    pub inspected: bool,
    pub matched: bool,
}

pub const INSPECT_SUPPORTED: bool = cfg!(target_os = "macos");

/// `lsof -n -P -w -a -d cwd,txt -p <pids>` for the workspace check in
/// `apps/host-daemon/src/workspace-processes.ts`, in-process. macOS only.
pub fn inspect_processes(pids: &[u32], directory: &str) -> Vec<ProcessInspection> {
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(1);
    let chunk = pids.len().div_ceil(threads).max(16);
    std::thread::scope(|scope| {
        let handles: Vec<_> = pids
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|&pid| imp_inspect::inspect(pid, directory))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_default())
            .collect()
    })
}

#[cfg(target_os = "macos")]
mod imp_inspect {
    use super::{ProcessInspection, is_path_under_directory};

    pub fn inspect(pid: u32, directory: &str) -> ProcessInspection {
        let Some(cwd) = super::imp::pid_cwd(pid as i32) else {
            return ProcessInspection {
                pid,
                inspected: false,
                matched: false,
            };
        };
        let under =
            |path: &std::path::Path| is_path_under_directory(&path.to_string_lossy(), directory);
        let matched = under(&cwd) || super::imp::any_mapped_path(pid as i32, under);
        ProcessInspection {
            pid,
            inspected: true,
            matched,
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp_inspect {
    use super::ProcessInspection;

    pub fn inspect(pid: u32, _directory: &str) -> ProcessInspection {
        ProcessInspection {
            pid,
            inspected: false,
            matched: false,
        }
    }
}

#[allow(dead_code)]
fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    if end == 0 {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(Path::new(std::ffi::OsStr::from_bytes(&bytes[..end])).to_path_buf())
    }
    #[cfg(not(unix))]
    {
        Some(Path::new(&*String::from_utf8_lossy(&bytes[..end])).to_path_buf())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{ProcessCwdEntry, path_of};
    use std::ffi::{c_int, c_void};

    const PROC_PIDVNODEPATHINFO: c_int = 9;
    // struct vnode_info (152 bytes) followed by char vip_path[MAXPATHLEN];
    // struct proc_vnodepathinfo holds pvi_cdir then pvi_rdir.
    const VNODE_INFO_SIZE: usize = 152;
    const MAXPATHLEN: usize = 1024;
    const VNODE_INFO_PATH_SIZE: usize = VNODE_INFO_SIZE + MAXPATHLEN;
    const PROC_VNODEPATHINFO_SIZE: usize = 2 * VNODE_INFO_PATH_SIZE;

    unsafe extern "C" {
        fn proc_listallpids(buffer: *mut c_void, buffersize: c_int) -> c_int;
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buffer: *mut c_void,
            buffersize: c_int,
        ) -> c_int;
    }

    fn all_pids() -> std::io::Result<Vec<i32>> {
        // SAFETY: a null buffer asks only for the current count.
        let count = unsafe { proc_listallpids(std::ptr::null_mut(), 0) };
        if count <= 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut pids = vec![0i32; count as usize + 256];
        let bytes = (pids.len() * std::mem::size_of::<i32>()) as c_int;
        // SAFETY: the buffer is valid for `bytes` bytes of pid_t.
        let filled = unsafe { proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        if filled < 0 {
            return Err(std::io::Error::last_os_error());
        }
        pids.truncate(filled as usize);
        pids.retain(|pid| *pid > 0);
        Ok(pids)
    }

    pub fn pid_cwd(pid: i32) -> Option<std::path::PathBuf> {
        let mut buffer = vec![0u8; PROC_VNODEPATHINFO_SIZE];
        // SAFETY: the buffer is exactly sizeof(struct proc_vnodepathinfo).
        let written = unsafe {
            proc_pidinfo(
                pid,
                PROC_PIDVNODEPATHINFO,
                0,
                buffer.as_mut_ptr().cast(),
                PROC_VNODEPATHINFO_SIZE as c_int,
            )
        };
        if written as usize != PROC_VNODEPATHINFO_SIZE {
            return None;
        }
        path_of(&buffer[VNODE_INFO_SIZE..VNODE_INFO_PATH_SIZE])
    }

    const PROC_PIDREGIONPATHINFO2: c_int = 22;
    // struct proc_regioninfo (96 bytes) followed by struct vnode_info_path.
    const REGION_INFO_SIZE: usize = 96;
    const REGION_WITH_PATH_SIZE: usize = REGION_INFO_SIZE + VNODE_INFO_PATH_SIZE;
    const PROC_PIDPATHINFO_MAXSIZE: usize = 4 * MAXPATHLEN;
    const MAX_REGIONS: usize = 1 << 16;

    unsafe extern "C" {
        fn proc_pidpath(pid: c_int, buffer: *mut c_void, buffersize: u32) -> c_int;
    }

    fn read_u64(bytes: &[u8], offset: usize) -> u64 {
        let mut word = [0u8; 8];
        word.copy_from_slice(&bytes[offset..offset + 8]);
        u64::from_ne_bytes(word)
    }

    /// Whether `matches` holds for the executable or a vnode-backed mapped
    /// region of `pid`; stops at the first match.
    pub fn any_mapped_path(pid: i32, mut matches: impl FnMut(&std::path::Path) -> bool) -> bool {
        let mut previous: Option<std::path::PathBuf> = None;
        mapped_paths_until(pid, |path| {
            if previous.as_deref() == Some(path) {
                return false;
            }
            let hit = matches(path);
            previous = Some(path.to_path_buf());
            hit
        })
    }

    fn mapped_paths_until(pid: i32, mut visit: impl FnMut(&std::path::Path) -> bool) -> bool {
        let mut executable = vec![0u8; PROC_PIDPATHINFO_MAXSIZE];
        // SAFETY: the buffer is PROC_PIDPATHINFO_MAXSIZE bytes.
        let written = unsafe {
            proc_pidpath(
                pid,
                executable.as_mut_ptr().cast(),
                PROC_PIDPATHINFO_MAXSIZE as u32,
            )
        };
        if written > 0
            && let Some(path) = path_of(&executable[..written as usize])
            && visit(&path)
        {
            return true;
        }
        let mut buffer = vec![0u8; REGION_WITH_PATH_SIZE];
        let mut address = 0u64;
        for _ in 0..MAX_REGIONS {
            // SAFETY: the buffer is exactly sizeof(struct proc_regionwithpathinfo).
            let written = unsafe {
                proc_pidinfo(
                    pid,
                    PROC_PIDREGIONPATHINFO2,
                    address,
                    buffer.as_mut_ptr().cast(),
                    REGION_WITH_PATH_SIZE as c_int,
                )
            };
            if written as usize != REGION_WITH_PATH_SIZE {
                break;
            }
            let start = read_u64(&buffer, 80);
            let size = read_u64(&buffer, 88);
            let path_start = REGION_INFO_SIZE + VNODE_INFO_SIZE;
            if let Some(path) = path_of(&buffer[path_start..path_start + MAXPATHLEN])
                && visit(&path)
            {
                return true;
            }
            let next = start.saturating_add(size);
            if next <= address {
                break;
            }
            address = next;
        }
        false
    }

    pub fn list_process_cwds() -> std::io::Result<Vec<ProcessCwdEntry>> {
        Ok(all_pids()?
            .into_iter()
            .filter_map(|pid| {
                pid_cwd(pid).map(|cwd| ProcessCwdEntry {
                    pid: pid as u32,
                    cwd,
                })
            })
            .collect())
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::ProcessCwdEntry;

    pub fn list_process_cwds() -> std::io::Result<Vec<ProcessCwdEntry>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir("/proc")? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if let Ok(cwd) = std::fs::read_link(entry.path().join("cwd")) {
                out.push(ProcessCwdEntry { pid, cwd });
            }
        }
        Ok(out)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use super::ProcessCwdEntry;

    pub fn list_process_cwds() -> std::io::Result<Vec<ProcessCwdEntry>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "process cwd scan is not supported on this platform",
        ))
    }
}

#[cfg(feature = "napi-bindings")]
mod bindings {
    use napi::bindgen_prelude::*;
    use napi_derive::napi;

    #[napi(object)]
    pub struct ProcessCwd {
        pub pid: u32,
        pub cwd: String,
    }

    fn to_js(entries: Vec<super::ProcessCwdEntry>) -> Vec<ProcessCwd> {
        entries
            .into_iter()
            .map(|e| ProcessCwd {
                pid: e.pid,
                cwd: e.cwd.to_string_lossy().into_owned(),
            })
            .collect()
    }

    #[napi]
    pub fn cwd_list_processes() -> Result<Vec<ProcessCwd>> {
        super::list_process_cwds()
            .map(to_js)
            .map_err(|e| Error::from_reason(e.to_string()))
    }

    pub struct ProcessesUnderTask {
        directories: Vec<String>,
    }

    impl Task for ProcessesUnderTask {
        type Output = Vec<super::ProcessCwdEntry>;
        type JsValue = Vec<ProcessCwd>;

        fn compute(&mut self) -> Result<Self::Output> {
            super::processes_under(&self.directories).map_err(|e| Error::from_reason(e.to_string()))
        }

        fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
            Ok(to_js(output))
        }
    }

    #[napi(ts_return_type = "Promise<ProcessCwd[]>")]
    pub fn cwd_processes_under(directories: Vec<String>) -> AsyncTask<ProcessesUnderTask> {
        AsyncTask::new(ProcessesUnderTask { directories })
    }

    #[napi(object)]
    pub struct ProcessInspection {
        pub pid: u32,
        pub inspected: bool,
        pub matched: bool,
    }

    pub struct InspectTask {
        pids: Vec<u32>,
        directory: String,
    }

    impl Task for InspectTask {
        type Output = Vec<super::ProcessInspection>;
        type JsValue = Vec<ProcessInspection>;

        fn compute(&mut self) -> Result<Self::Output> {
            Ok(super::inspect_processes(&self.pids, &self.directory))
        }

        fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
            Ok(output
                .into_iter()
                .map(|i| ProcessInspection {
                    pid: i.pid,
                    inspected: i.inspected,
                    matched: i.matched,
                })
                .collect())
        }
    }

    /// Whether each pid's cwd was readable and whether its cwd or a mapped
    /// file is `directory` or below it (macOS; elsewhere nothing is
    /// inspected).
    #[napi(ts_return_type = "Promise<ProcessInspection[]>")]
    pub fn cwd_inspect_processes(pids: Vec<u32>, directory: String) -> AsyncTask<InspectTask> {
        AsyncTask::new(InspectTask { pids, directory })
    }

    #[napi]
    pub fn cwd_inspect_supported() -> bool {
        super::INSPECT_SUPPORTED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_under_directory_matches_bb() {
        let sep = MAIN_SEPARATOR;
        let dir = format!("{sep}a{sep}b");
        assert!(is_path_under_directory(&dir, &dir));
        assert!(is_path_under_directory(&format!("{dir}{sep}c"), &dir));
        assert!(is_path_under_directory(
            &format!("{dir}{sep}c (deleted)"),
            &dir
        ));
        assert!(!is_path_under_directory(&format!("{dir}c"), &dir));
        assert!(!is_path_under_directory(&format!("{sep}a"), &dir));
    }

    #[test]
    #[ignore = "helper process for inspects_cwd_and_mapped_executable"]
    fn sleep_helper() {
        std::thread::sleep(std::time::Duration::from_secs(5));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn inspects_cwd_and_mapped_executable() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        let workspace = canonical.to_string_lossy().into_owned();
        let tool = canonical.join("helper-copy");
        std::fs::copy(std::env::current_exe().unwrap(), &tool).unwrap();
        let mut by_cwd = std::process::Command::new("/bin/sleep")
            .arg("5")
            .current_dir(&canonical)
            .spawn()
            .unwrap();
        let mut by_mapping = std::process::Command::new(&tool)
            .args(["--ignored", "--exact", "cwd::tests::sleep_helper"])
            .stdout(std::process::Stdio::null())
            .current_dir("/")
            .spawn()
            .unwrap();
        let mut outside = std::process::Command::new("/bin/sleep")
            .arg("5")
            .current_dir("/")
            .spawn()
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let found = inspect_processes(&[by_cwd.id(), by_mapping.id(), outside.id(), 0], &workspace);
        for child in [&mut by_cwd, &mut by_mapping, &mut outside] {
            let _ = child.kill();
            let _ = child.wait();
        }
        let summary: Vec<(bool, bool)> = found.iter().map(|i| (i.inspected, i.matched)).collect();
        assert_eq!(
            summary,
            vec![(true, true), (true, true), (true, false), (false, false)]
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn finds_a_child_process_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let canonical = std::fs::canonicalize(dir.path()).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .current_dir(&canonical)
            .spawn()
            .unwrap();
        let all = list_process_cwds().unwrap();
        assert!(!all.is_empty());
        let found = processes_under(&[canonical.to_string_lossy().into_owned()]).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            found.iter().any(|e| e.pid == child.id()),
            "child {} not found in {found:?}",
            child.id()
        );
    }
}
