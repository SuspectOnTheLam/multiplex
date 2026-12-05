//! `workspace.resources` (protocols §5.4.2): CPU and memory of each
//! workspace's PTY process trees (terminals, scripts, actions). CPU is the
//! share of one core since the previous sample of the same process.
//! Requested ids that name no workspace are left out of the answer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use mx_proto::m3::panel::{
    ProcessUsage, WorkspaceResources, WorkspaceResourcesParams, WorkspaceResourcesResult,
};
use mx_store::Queries;

use super::ports::process_tree;
use crate::daemon::Daemon;
use crate::error::{ApiResult, blocking};

/// (pid, name, total CPU ns, resident bytes) of each process, per workspace.
type Samples = Vec<(String, Vec<(i32, String, u64, u64)>)>;

/// The processes reported per workspace.
const TOP_PROCESSES: usize = 10;

/// Previous CPU samples: pid → (total CPU ns, when).
#[derive(Default)]
pub struct Sampler {
    last: Mutex<HashMap<i32, (u64, Instant)>>,
}

/// The Mach timebase as (numer, denom): ticks × numer / denom = ns.
///
/// `proc_pidinfo(PROC_PIDTASKINFO)` reports `pti_total_user` and
/// `pti_total_system` in Mach absolute-time ticks, not nanoseconds. On
/// Intel the timebase is 1/1; on Apple Silicon it is 125/3 (24 MHz ticks),
/// so reading ticks as nanoseconds undercounts CPU about 41×.
fn timebase() -> (u32, u32) {
    static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
    *TIMEBASE.get_or_init(|| {
        #[repr(C)]
        struct MachTimebaseInfo {
            numer: u32,
            denom: u32,
        }
        unsafe extern "C" {
            fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
        }
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: `info` is a valid, writable `mach_timebase_info_data_t`.
        let rc = unsafe { mach_timebase_info(&mut info) };
        if rc != 0 || info.numer == 0 || info.denom == 0 {
            (1, 1)
        } else {
            (info.numer, info.denom)
        }
    })
}

/// Mach absolute-time ticks to nanoseconds for a (numer, denom) timebase.
fn ticks_to_ns(ticks: u64, (numer, denom): (u32, u32)) -> u64 {
    if numer == denom {
        return ticks;
    }
    let ns = u128::from(ticks) * u128::from(numer) / u128::from(denom.max(1));
    u64::try_from(ns).unwrap_or(u64::MAX)
}

/// Total CPU time (ns) and resident bytes of a process.
fn usage(pid: i32) -> Option<(u64, u64)> {
    use libproc::libproc::proc_pid::pidinfo;
    use libproc::libproc::task_info::TaskInfo;
    let t = pidinfo::<TaskInfo>(pid, 0).ok()?;
    let ticks = t.pti_total_user.saturating_add(t.pti_total_system);
    Some((ticks_to_ns(ticks, timebase()), t.pti_resident_size))
}

/// CPU percent from two samples (100 = one core busy).
pub fn cpu_percent(prev: Option<(u64, Instant)>, now_ns: u64, now: Instant) -> f64 {
    let Some((then_ns, then)) = prev else {
        return 0.0;
    };
    let wall = now.duration_since(then).as_nanos() as f64;
    if wall <= 0.0 || now_ns < then_ns {
        return 0.0;
    }
    ((now_ns - then_ns) as f64 / wall * 100.0 * 10.0).round() / 10.0
}

/// Rounds to one decimal, never answering negative zero.
fn round_tenth(v: f64) -> f64 {
    let r = (v * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

/// `workspace.resources`.
pub async fn get(
    d: &Arc<Daemon>,
    p: WorkspaceResourcesParams,
) -> ApiResult<WorkspaceResourcesResult> {
    // The requested ids that name a workspace (unknown ones are left out).
    let wanted: Option<Vec<String>> = match p.ids.clone() {
        Some(ids) => Some(
            d.store
                .read_async(move |r| {
                    let mut known = Vec::new();
                    for id in ids {
                        if !known.contains(&id) && r.find_workspace(&id)?.is_some() {
                            known.push(id);
                        }
                    }
                    Ok(known)
                })
                .await?,
        ),
        None => None,
    };
    // Owner key → shell pids of its running PTYs.
    let mut roots: HashMap<String, Vec<i32>> = HashMap::new();
    for info in d.ptys.list_all() {
        // M4 panel (L8): the agent-login PTY counts toward no workspace.
        if !info.running
            || info.workspace_id.starts_with("repo:")
            || crate::m4::panel::is_login_owner(&info.workspace_id)
        {
            continue;
        }
        if let Some(ids) = &wanted
            && !ids.contains(&info.workspace_id)
        {
            continue;
        }
        roots.entry(info.workspace_id).or_default().push(info.pid);
    }
    // A known workspace without running processes still answers (zeros).
    for id in wanted.iter().flatten() {
        roots.entry(id.clone()).or_default();
    }
    let samples = blocking(move || -> ApiResult<Samples> {
        Ok(roots
            .into_iter()
            .map(|(id, pids)| {
                let mut procs = Vec::new();
                for root in pids {
                    for proc in process_tree(root) {
                        if let Some((cpu, mem)) = usage(proc.pid) {
                            procs.push((proc.pid, proc.name, cpu, mem));
                        }
                    }
                }
                (id, procs)
            })
            .collect())
    })
    .await?;
    let now = Instant::now();
    let mut last =
        d.m3.panel
            .resources
            .last
            .lock()
            .unwrap_or_else(|e| e.into_inner());
    let mut seen = Vec::new();
    let mut workspaces: Vec<WorkspaceResources> = samples
        .into_iter()
        .map(|(id, procs)| {
            let mut processes: Vec<ProcessUsage> = procs
                .into_iter()
                .map(|(pid, name, cpu_ns, mem)| {
                    let pct = cpu_percent(last.get(&pid).copied(), cpu_ns, now);
                    last.insert(pid, (cpu_ns, now));
                    seen.push(pid);
                    ProcessUsage {
                        pid: pid as u32,
                        name,
                        cpu_percent: pct,
                        memory_bytes: mem,
                    }
                })
                .collect();
            // Folded from +0.0: `Sum` for floats starts at -0.0, which an
            // empty workspace would report as `-0.0`.
            let cpu = processes.iter().fold(0.0_f64, |acc, p| acc + p.cpu_percent);
            let mem = processes.iter().map(|p| p.memory_bytes).sum::<u64>();
            processes.sort_by(|a, b| {
                b.cpu_percent
                    .total_cmp(&a.cpu_percent)
                    .then(b.memory_bytes.cmp(&a.memory_bytes))
            });
            processes.truncate(TOP_PROCESSES);
            WorkspaceResources {
                id,
                cpu_percent: round_tenth(cpu),
                memory_bytes: mem,
                processes,
            }
        })
        .collect();
    // Forget processes that are gone (only when sampling everything).
    if p.ids.is_none() {
        last.retain(|pid, _| seen.contains(pid));
    }
    workspaces.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(WorkspaceResourcesResult { workspaces })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn cpu_from_samples() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(cpu_percent(None, 5, t1), 0.0);
        assert_eq!(cpu_percent(Some((0, t0)), 500_000_000, t1), 50.0);
        assert_eq!(cpu_percent(Some((0, t0)), 2_000_000_000, t1), 200.0);
        assert_eq!(cpu_percent(Some((10, t0)), 5, t1), 0.0);
    }

    #[test]
    fn rounding_never_answers_negative_zero() {
        assert!(round_tenth(-0.0).is_sign_positive());
        assert!(round_tenth(-0.01).is_sign_positive());
        assert_eq!(round_tenth(12.34), 12.3);
        let empty: [f64; 0] = [];
        assert!(round_tenth(empty.iter().fold(0.0, |a, b| a + b)).is_sign_positive());
    }

    #[test]
    fn ticks_convert_with_the_timebase() {
        // Intel: identity.
        assert_eq!(ticks_to_ns(1_000, (1, 1)), 1_000);
        // Apple Silicon: 24 MHz ticks, 125/3 ns each.
        assert_eq!(ticks_to_ns(24_000_000, (125, 3)), 1_000_000_000);
        // No overflow on huge tick counts.
        assert_eq!(ticks_to_ns(u64::MAX, (125, 3)), u64::MAX);
        let (n, d) = timebase();
        assert!(n > 0 && d > 0);
    }

    #[test]
    fn samples_this_process() {
        let (_, mem) = usage(std::process::id() as i32).unwrap();
        assert!(mem > 0);
    }

    /// This process's CPU time (ns) as the kernel's rusage reports it.
    fn rusage_ns() -> u64 {
        let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: `ru` is a valid, writable `rusage`.
        assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) }, 0);
        let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
        (us(ru.ru_utime) + us(ru.ru_stime)) * 1_000
    }

    /// The CPU time `usage` reports must agree with getrusage (both in ns),
    /// whatever the machine's load. Read as raw ticks it would be ~41× too
    /// small on Apple Silicon.
    #[test]
    fn cpu_time_agrees_with_rusage() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pid = std::process::id() as i32;
        let stop = Arc::new(AtomicBool::new(false));
        let spin = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_add(1));
                }
            })
        };
        let (cpu0, _) = usage(pid).unwrap();
        let ru0 = rusage_ns();
        std::thread::sleep(Duration::from_millis(300));
        let (cpu1, _) = usage(pid).unwrap();
        let ru1 = rusage_ns();
        stop.store(true, Ordering::Relaxed);
        spin.join().unwrap();
        let ours = (cpu1 - cpu0) as f64;
        let kernel = (ru1 - ru0) as f64;
        assert!(
            kernel > 1_000_000.0,
            "the spinning thread got no CPU ({kernel} ns)"
        );
        let ratio = ours / kernel;
        assert!(
            (0.5..2.0).contains(&ratio),
            "usage {ours} ns vs rusage {kernel} ns"
        );
    }
}
