//! Thin wrappers over the few POSIX calls we need (signals, waitpid).

use std::io;

/// Sends `sig` to every process in process group `pgid`. Returns false when
/// the group no longer exists. Never signals group 0, 1 or our own group.
pub(crate) fn kill_group(pgid: libc::pid_t, sig: libc::c_int) -> bool {
    if pgid <= 1 {
        return false;
    }
    // SAFETY: getpgrp has no preconditions.
    if pgid == unsafe { libc::getpgrp() } {
        return false;
    }
    // SAFETY: killpg only sends a signal; pgid is a positive group id.
    unsafe { libc::killpg(pgid, sig) == 0 }
}

/// Sends `sig` to a single process.
pub(crate) fn kill_pid(pid: libc::pid_t, sig: libc::c_int) -> bool {
    if pid <= 1 {
        return false;
    }
    // SAFETY: kill only sends a signal; pid is positive.
    unsafe { libc::kill(pid, sig) == 0 }
}

/// Blocks until `pid` exits and reaps it. Returns the exit code, or
/// 128 + signal number when the process was killed by a signal, or -1 when
/// the status could not be read (for example someone else reaped it).
pub(crate) fn wait_exit_code(pid: libc::pid_t) -> i32 {
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: status is a valid out-pointer; pid is our child.
        let r = unsafe { libc::waitpid(pid, &mut status, 0) };
        if r == pid {
            return decode_status(status);
        }
        if r == -1 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return -1;
    }
}

pub(crate) fn decode_status(status: libc::c_int) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        -1
    }
}
