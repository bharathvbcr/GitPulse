// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one place GitPulse sends a signal to a process.
//!
//! A signal aimed at the wrong number is the worst thing this app can do: a
//! `kill(-1, …)`, a `killpg(0, …)` or a `killpg(1, …)` reaches the user's other
//! processes, and a stale pid reaches a stranger. Every kill, hangup and
//! terminate in the app therefore goes through [`signal_group`] or
//! [`signal_process`], and neither will deliver a signal that these rules do
//! not allow:
//!
//! * the id is greater than 1. 0, 1, negative values and `u32` values that wrap
//!   negative as a `pid_t` (`-1` is "every process I may signal") are refused;
//! * it is never this process, its own process group, or a session this process
//!   belongs to (so an app launched from a terminal cannot hang up the shell
//!   that launched it);
//! * a group is signalled only on a [`Basis`] that says why it is ours:
//!   a group leader [`super::spawn`] created, or a group inside a terminal
//!   session this process created with `setsid`. A leader that the OS now
//!   reports in somebody else's session or group is a reused pid and is
//!   refused;
//! * a single process is signalled only while its start time still matches the
//!   one the caller recorded, so a pid that was recycled after the caller last
//!   looked is never signalled.
//!
//! Every delivered signal is logged with the caller's `who`, so the log answers
//! "what ended that process, and why". Signal 0 (an existence probe) delivers
//! nothing and is neither logged nor refused beyond the id rules.
//!
//! The checks that need the OS are separated from the decision
//! ([`vet_group`], [`vet_process`]) so every refusal is tested without
//! signalling anything.

use std::io;

/// What makes a process group this process's to signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    /// The group's id is the pid of a child [`super::spawn`] made a group
    /// leader, and its owner has not reaped it.
    Spawned,
    /// The group has a member in terminal session `sid`, which this process
    /// created and whose leader it still owns.
    Session(i32),
}

/// This process's own ids: the things no signal may ever reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Me {
    pub pid: i32,
    pub ppid: i32,
    pub pgrp: i32,
    pub sid: i32,
}

impl Me {
    pub fn current() -> Me {
        // SAFETY: getpid, getppid, getpgrp and getsid(0) take no pointers and read only
        // this process's own ids.
        unsafe {
            Me {
                pid: libc::getpid(),
                ppid: libc::getppid(),
                pgrp: libc::getpgrp(),
                sid: libc::getsid(0),
            }
        }
    }
}

/// The payload of every error [`refusal`] makes, so a refusal by this module
/// can be told from an `InvalidInput` the system call itself returned (`EINVAL`).
#[derive(Debug)]
struct Refused(String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

pub(crate) fn refusal(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, Refused(why.into()))
}

/// Whether `error` is this module declining to signal, rather than the
/// signalling call failing.
pub fn is_refusal(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.downcast_ref::<Refused>().is_some())
}

/// Whether `id` could be an ordinary process or group id. 0 and negative values
/// address "my group" and "everything"; 1 is `launchd`/`init`.
fn plain_id(id: i32, what: &str) -> Result<(), io::Error> {
    if id <= 1 {
        return Err(refusal(format!("refusing to signal {what} {id}")));
    }
    Ok(())
}

/// The decision behind [`signal_group`]: `Ok` when `pgid` may be signalled on
/// `basis`. `pgid_of` and `sid_of` answer for a live process id, and `None`
/// for one that no longer exists, which is not a refusal: a group can outlive
/// its leader, and `killpg` itself reports a group that is gone.
pub fn vet_group(
    pgid: i32,
    basis: Basis,
    me: Me,
    pgid_of: &dyn Fn(i32) -> Option<i32>,
    sid_of: &dyn Fn(i32) -> Option<i32>,
) -> io::Result<()> {
    plain_id(pgid, "process group")?;
    if pgid == me.pgrp || pgid == me.pid || pgid == me.ppid || pgid == me.sid {
        return Err(refusal(format!(
            "refusing to signal host process tree group {pgid} (pid={}, ppid={}, pgrp={}, sid={})",
            me.pid, me.ppid, me.pgrp, me.sid
        )));
    }
    match basis {
        Basis::Spawned => {
            if let Some(group) = pgid_of(pgid) {
                if group != pgid {
                    return Err(refusal(format!(
                        "pid {pgid} is in group {group}, not a group leader this process created"
                    )));
                }
            }
            // A group leader cannot `setsid`, so a spawned child's leader is
            // always in our session; anything else is a reused pid.
            if let Some(session) = sid_of(pgid) {
                if session != me.sid {
                    return Err(refusal(format!(
                        "pid {pgid} is in session {session}, not a child of this process"
                    )));
                }
            }
        }
        Basis::Session(sid) => {
            plain_id(sid, "session")?;
            if sid == me.sid || sid == me.pgrp || sid == me.ppid || sid == me.pid {
                return Err(refusal(format!(
                    "refusing to signal inside host process tree session {sid} (pid={}, ppid={}, pgrp={}, sid={})",
                    me.pid, me.ppid, me.pgrp, me.sid
                )));
            }
            if let Some(session) = sid_of(pgid) {
                if session != sid {
                    return Err(refusal(format!(
                        "group {pgid} is in session {session}, not terminal session {sid}"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// The decision behind [`signal_process`].
pub fn vet_process(
    pid: i32,
    started_us: u64,
    me: Me,
    start_of: &dyn Fn(i32) -> Option<u64>,
) -> io::Result<()> {
    plain_id(pid, "process")?;
    if pid == me.pid || pid == me.ppid || pid == me.pgrp || pid == me.sid {
        return Err(refusal(format!(
            "refusing to signal host process {pid} (pid={}, ppid={}, pgrp={}, sid={})",
            me.pid, me.ppid, me.pgrp, me.sid
        )));
    }
    if started_us == 0 {
        return Err(refusal(
            "no start time was recorded, so the pid cannot be told from a reused one",
        ));
    }
    match start_of(pid) {
        Some(now) if now == started_us => Ok(()),
        Some(_) => Err(refusal(format!(
            "pid {pid} now belongs to a different process"
        ))),
        None => Err(refusal(format!("pid {pid} is no longer running"))),
    }
}

/// The decision behind retrying a pid whose earlier kill failed: `Ok` only when
/// the process now holding `pid` started inside `born` (wall-clock µs readings
/// taken just before and just after the child was created), give or take
/// `slack_us` for clock granularity. A pid reused after the child exited starts
/// after the window; an empty window and an unreadable start time refuse too.
pub fn vet_spawn_window(
    pid: i32,
    born: (u64, u64),
    slack_us: u64,
    me: Me,
    start_of: &dyn Fn(i32) -> Option<u64>,
) -> io::Result<()> {
    plain_id(pid, "process")?;
    if pid == me.pid || pid == me.ppid || pid == me.pgrp || pid == me.sid {
        return Err(refusal(format!(
            "refusing to signal host process {pid} (pid={}, ppid={}, pgrp={}, sid={})",
            me.pid, me.ppid, me.pgrp, me.sid
        )));
    }
    let (before, after) = born;
    if before == 0 || after < before {
        return Err(refusal(
            "no spawn window was recorded, so the pid cannot be told from a reused one",
        ));
    }
    match start_of(pid) {
        Some(started)
            if started >= before.saturating_sub(slack_us)
                && started <= after.saturating_add(slack_us) =>
        {
            Ok(())
        }
        Some(_) => Err(refusal(format!(
            "pid {pid} started outside the window its child was spawned in"
        ))),
        None => Err(refusal(format!("pid {pid} start time cannot be read"))),
    }
}

fn os_pgid(pid: i32) -> Option<i32> {
    // SAFETY: getpgid takes a numeric id; a process that is gone answers -1.
    match unsafe { libc::getpgid(pid) } {
        -1 => None,
        group => Some(group),
    }
}

fn os_sid(pid: i32) -> Option<i32> {
    // SAFETY: getsid takes a numeric id; a process that is gone answers -1.
    match unsafe { libc::getsid(pid) } {
        -1 => None,
        session => Some(session),
    }
}

/// Sends `signo` to process group `pgid`, if `basis` says it is ours.
///
/// `Ok(true)` when the signal reached a live member, `Ok(false)` when the group
/// has nothing left to signal, and an `InvalidInput` error, with nothing
/// signalled, when the id or basis is refused.
///
/// `ESRCH` and `EPERM` both mean "nothing left to signal". `EPERM` is what
/// macOS answers for a group whose only member is an unreaped zombie — the
/// normal state between a child exiting and its owner calling `wait` — and
/// reading it as "somebody else's group" would need a recycled pid, which
/// [`vet_group`] refuses before the syscall.
pub fn signal_group(pgid: i32, signo: libc::c_int, basis: Basis, who: &str) -> io::Result<bool> {
    if let Err(error) = vet_group(pgid, basis, Me::current(), &os_pgid, &os_sid) {
        log::warn!(target: "procguard", "signal {signo} to group {pgid} refused for {who}: {error}");
        return Err(error);
    }
    if signo != 0 {
        log::info!(target: "procguard", "signal {signo} to group {pgid} for {who}");
    }
    // SAFETY: `pgid` passed `vet_group`: it is neither 0, 1, negative, nor this
    // process's own group, and is one this process has reason to own.
    if unsafe { libc::killpg(pgid, signo) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH) | Some(libc::EPERM) => Ok(false),
        _ => Err(error),
    }
}

/// Sends `signo` to the single process `pid`, only while `start_of(pid)` still
/// returns `started_us`: the start time the caller recorded when it decided this
/// process was the one to signal.
pub fn signal_process(
    pid: i32,
    started_us: u64,
    start_of: &dyn Fn(i32) -> Option<u64>,
    signo: libc::c_int,
    who: &str,
) -> io::Result<()> {
    if let Err(error) = vet_process(pid, started_us, Me::current(), start_of) {
        log::warn!(target: "procguard", "signal {signo} to pid {pid} refused for {who}: {error}");
        return Err(error);
    }
    if signo != 0 {
        log::info!(target: "procguard", "signal {signo} to pid {pid} for {who}");
    }
    // SAFETY: `pid` passed `vet_process`: greater than 1, not this process, and
    // still the process whose start time the caller recorded.
    if unsafe { libc::kill(pid, signo) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: Me = Me {
        pid: 500,
        ppid: 150,
        pgrp: 400,
        sid: 300,
    };
    const NOBODY: &dyn Fn(i32) -> Option<i32> = &|_| None;

    fn vet(pgid: i32, basis: Basis) -> io::Result<()> {
        vet_group(pgid, basis, ME, NOBODY, NOBODY)
    }

    /// The ids that reach more than one process, or the wrong one, are never
    /// delivered — including the `u32` values that wrap negative as a `pid_t`.
    #[test]
    fn a_pid_that_started_after_the_spawn_window_is_refused() {
        let window = (1_000_000, 1_000_500);
        let slack = 2_000;
        let at = |t: u64| move |_: i32| Some(t);
        assert!(vet_spawn_window(600, window, slack, ME, &at(1_000_200)).is_ok());
        assert!(vet_spawn_window(600, window, slack, ME, &at(1_000_000 - slack)).is_ok());
        assert!(vet_spawn_window(600, window, slack, ME, &at(1_000_500 + slack)).is_ok());
        assert!(vet_spawn_window(600, window, slack, ME, &at(1_000_500 + slack + 1)).is_err());
        assert!(vet_spawn_window(600, window, slack, ME, &at(1_000_000 - slack - 1)).is_err());
        assert!(vet_spawn_window(600, window, slack, ME, &|_| None).is_err());
        assert!(vet_spawn_window(600, (0, 0), slack, ME, &at(1)).is_err());
        assert!(vet_spawn_window(600, (5, 4), slack, ME, &at(5)).is_err());
        assert!(vet_spawn_window(ME.pid, window, slack, ME, &at(1_000_200)).is_err());
        assert!(vet_spawn_window(ME.ppid, window, slack, ME, &at(1_000_200)).is_err());
        assert!(vet_spawn_window(ME.pgrp, window, slack, ME, &at(1_000_200)).is_err());
        assert!(vet_spawn_window(ME.sid, window, slack, ME, &at(1_000_200)).is_err());
        assert!(vet_spawn_window(1, window, slack, ME, &at(1_000_200)).is_err());
    }

    #[test]
    fn ids_that_address_more_than_one_process_are_refused() {
        for id in [0, 1, -1, -2, i32::MIN] {
            for basis in [Basis::Spawned, Basis::Session(77)] {
                let error = vet(id, basis).expect_err(&format!("group {id}"));
                assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            }
            assert!(vet_process(id, 9, ME, &|_| Some(9)).is_err(), "pid {id}");
        }
        for wrapped in [u32::MAX, u32::MAX - 1, 0x8000_0000] {
            let id = wrapped as i32;
            assert!(id < 0);
            assert!(vet(id, Basis::Spawned).is_err(), "u32 {wrapped} as pid_t");
        }
    }

    #[test]
    fn this_process_and_its_group_and_its_session_are_refused() {
        assert!(vet(ME.pid, Basis::Spawned).is_err());
        assert!(vet(ME.ppid, Basis::Spawned).is_err());
        assert!(vet(ME.pgrp, Basis::Spawned).is_err());
        assert!(vet(ME.sid, Basis::Spawned).is_err());
        assert!(vet(ME.pid, Basis::Session(77)).is_err());
        assert!(vet(ME.ppid, Basis::Session(77)).is_err());
        assert!(vet(ME.pgrp, Basis::Session(77)).is_err());
        assert!(vet(ME.sid, Basis::Session(77)).is_err());
        assert!(vet(600, Basis::Session(ME.sid)).is_err(), "own session");
        assert!(
            vet(600, Basis::Session(ME.pgrp)).is_err(),
            "own group session"
        );
        assert!(vet(600, Basis::Session(ME.ppid)).is_err(), "parent session");
        assert!(vet(600, Basis::Session(ME.pid)).is_err(), "own pid session");
        assert!(vet(600, Basis::Session(1)).is_err(), "session 1");
        assert!(vet(600, Basis::Session(0)).is_err(), "session 0");
        assert!(vet_process(ME.pid, 9, ME, &|_| Some(9)).is_err());
        assert!(vet_process(ME.ppid, 9, ME, &|_| Some(9)).is_err());
        assert!(vet_process(ME.pgrp, 9, ME, &|_| Some(9)).is_err());
        assert!(vet_process(ME.sid, 9, ME, &|_| Some(9)).is_err());
    }

    #[test]
    fn vet_group_refuses_host_session_under_spawned_basis() {
        // Even if OS claims pgid ME.sid is in group ME.sid and session ME.sid,
        // it must be refused because ME.sid is the host session leader.
        let group_fn = |pid: i32| (pid == ME.sid).then_some(ME.sid);
        let session_fn = |pid: i32| (pid == ME.sid).then_some(ME.sid);
        let res = vet_group(ME.sid, Basis::Spawned, ME, &group_fn, &session_fn);
        assert!(res.is_err(), "must refuse host session under spawned basis");
        assert!(is_refusal(&res.unwrap_err()));
    }

    #[test]
    fn vet_group_refuses_parent_pid() {
        let group_fn = |pid: i32| (pid == ME.ppid).then_some(ME.ppid);
        let session_fn = |pid: i32| (pid == ME.ppid).then_some(ME.sid);
        let res = vet_group(ME.ppid, Basis::Spawned, ME, &group_fn, &session_fn);
        assert!(res.is_err(), "must refuse parent PID under spawned basis");
        assert!(is_refusal(&res.unwrap_err()));
    }

    #[test]
    fn vet_process_refuses_host_tree() {
        for target in [ME.pid, ME.ppid, ME.pgrp, ME.sid] {
            let res = vet_process(target, 10, ME, &|_| Some(10));
            assert!(res.is_err(), "must refuse host target {target}");
            assert!(is_refusal(&res.unwrap_err()));
        }
    }

    #[test]
    fn vet_spawn_window_refuses_host_tree() {
        let window = (1_000_000, 1_000_500);
        for target in [ME.pid, ME.ppid, ME.pgrp, ME.sid] {
            let res = vet_spawn_window(target, window, 100, ME, &|_| Some(1_000_200));
            assert!(res.is_err(), "must refuse host target {target}");
            assert!(is_refusal(&res.unwrap_err()));
        }
    }

    /// A group the caller did not create is not signalled: a pid that is now a
    /// member of someone else's group, or leads someone else's session.
    #[test]
    fn a_group_this_process_did_not_create_is_refused() {
        // 600 is a process in group 123: not a leader spawn made.
        let in_other_group = |pid: i32| (pid == 600).then_some(123);
        assert!(vet_group(600, Basis::Spawned, ME, &in_other_group, NOBODY).is_err());
        // 600 leads its group but in a session that is not ours.
        let own_group = |pid: i32| (pid == 600).then_some(600);
        let foreign_session = |pid: i32| (pid == 600).then_some(901);
        assert!(vet_group(600, Basis::Spawned, ME, &own_group, &foreign_session).is_err());
        // A terminal group must lie inside the session being closed.
        assert!(vet_group(600, Basis::Session(77), ME, NOBODY, &foreign_session).is_err());
    }

    #[test]
    fn a_group_that_is_ours_passes_and_a_vanished_leader_is_not_a_refusal() {
        let leader = |pid: i32| (pid == 600).then_some(600);
        let ours = |pid: i32| (pid == 600).then_some(ME.sid);
        assert!(vet_group(600, Basis::Spawned, ME, &leader, &ours).is_ok());
        let in_session = |pid: i32| (pid == 600).then_some(77);
        assert!(vet_group(600, Basis::Session(77), ME, NOBODY, &in_session).is_ok());
        // The leader is gone but the group may not be: left to `killpg`.
        assert!(vet_group(600, Basis::Spawned, ME, NOBODY, NOBODY).is_ok());
        assert!(vet_group(600, Basis::Session(77), ME, NOBODY, NOBODY).is_ok());
    }

    /// A pid whose start time moved was recycled after the caller last looked.
    #[test]
    fn a_process_whose_start_time_moved_is_refused() {
        assert!(vet_process(600, 10, ME, &|_| Some(10)).is_ok());
        let reused = vet_process(600, 10, ME, &|_| Some(11)).expect_err("reused pid");
        assert!(reused.to_string().contains("different process"), "{reused}");
        assert!(vet_process(600, 10, ME, &|_| None).is_err(), "gone");
        assert!(vet_process(600, 0, ME, &|_| Some(0)).is_err(), "unrecorded");
    }

    /// The real syscall path refuses without signalling: these would end the
    /// test runner (or its whole group) if the guard let them through, so they
    /// are asserted from the safe side only.
    #[test]
    fn the_syscall_wrappers_refuse_the_ids_that_would_reach_everything() {
        for id in [0, 1, -1, i32::MIN] {
            assert!(signal_group(id, libc::SIGKILL, Basis::Spawned, "test").is_err());
            assert!(signal_group(id, libc::SIGKILL, Basis::Session(2), "test").is_err());
            assert!(signal_process(id, 1, &|_| Some(1), libc::SIGKILL, "test").is_err());
        }
        let me = Me::current();
        for target in [me.pid, me.ppid, me.pgrp, me.sid] {
            assert!(signal_group(target, libc::SIGKILL, Basis::Spawned, "test").is_err());
            assert!(signal_group(target, libc::SIGKILL, Basis::Session(me.sid), "test").is_err());
            assert!(signal_process(target, 1, &|_| Some(1), libc::SIGKILL, "test").is_err());
        }
    }
}
