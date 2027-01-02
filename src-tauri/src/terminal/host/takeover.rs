// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A new `waylode-ptyd connect` takes the place of the one before it.
//!
//! The host serves one client and cannot tell a dead SSH link from a quiet one:
//! after a sleep or a change of network the runner's sshd can keep the old
//! `connect` process, and with it the only client slot, for hours. So each
//! `connect` records itself in the host directory, and the next one ends the
//! recorded process before it connects. Only `connect` does this: the app on
//! this machine never does, and is never recorded, so two app windows are still
//! refused as before.
//!
//! A pid on disk proves nothing, so the recorded process is signalled only when
//! it is still the same process (pid and creation identity), this user's, and
//! running this program. Anything less is left alone, and the host's own
//! refusal stands.

/// Set to `1` by an app that only refreshes: this `connect` ends no other. In the
/// environment, because an older `waylode-ptyd` refuses an argument it does not
/// know and ignores this.
pub const RESPECT_ENV: &str = "WAYLODE_CONNECT_NO_TAKEOVER";

/// What a `connect` that may not end the earlier one writes to stderr.
pub const IN_USE: &str = "another connection is using this terminal host";

/// What the displaced `connect` writes to stderr. SSH carries it to the app
/// that lost the runner, which looks for these words.
pub const TAKEN_OVER: &str = "another Waylode took over this terminal host";

#[cfg(unix)]
mod unix_impl {
    use crate::daemon_lock::{Acquire, DaemonLock};
    use crate::sysload::procscan;
    use crate::workbench::process_birth::{self, Liveness};
    use std::io::Read as _;
    use std::path::Path;
    use std::time::{Duration, Instant};

    /// Held from reading the record until the connection is made, so two
    /// `connect`s starting together take turns.
    const LOCK_FILE: &str = "connect.lock";
    /// `<pid>\n<creation identity>\n` of the current `connect`.
    const RECORD_FILE: &str = "connect.owner";
    const MAX_RECORD_BYTES: u64 = 512;
    /// Covers another `connect` that waits out an exit and starts a host.
    const TURN_DEADLINE: Duration = Duration::from_secs(10);
    /// How long the displaced process has to leave. SIGTERM is all it is sent.
    const LEAVE_DEADLINE: Duration = Duration::from_secs(3);
    /// How long a `connect` that may not end the earlier one waits for it to leave.
    const YIELD_DEADLINE: Duration = Duration::from_secs(1);
    const POLL: Duration = Duration::from_millis(25);

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Owner {
        pid: u32,
        identity: String,
    }

    fn read_owner(dir: &Path) -> Option<Owner> {
        let file = std::fs::File::open(dir.join(RECORD_FILE)).ok()?;
        let mut text = String::new();
        file.take(MAX_RECORD_BYTES + 1)
            .read_to_string(&mut text)
            .ok()?;
        if text.len() as u64 > MAX_RECORD_BYTES {
            return None;
        }
        let mut lines = text.lines();
        let pid = lines.next()?.parse().ok()?;
        let identity = lines.next()?.to_owned();
        (!identity.is_empty() && lines.next().is_none()).then_some(Owner { pid, identity })
    }

    /// What a `connect` does about a verified earlier one.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(in crate::terminal::host) enum Earlier {
        /// Ends it: a person asked for this runner.
        End,
        /// Leaves it the runner: only a refresh asked.
        Respect,
    }

    /// The earlier `connect` still serves someone, and this one may not end it.
    #[derive(Debug, PartialEq, Eq)]
    pub(in crate::terminal::host) struct InUse;

    /// Records this process as the current `connect`, after ending the one recorded
    /// before it when that one can be verified. With [`Earlier::Respect`] a verified
    /// one keeps the runner and its record, and this is refused. The returned lock
    /// is held until the caller has its connection. `None`: nothing was done, and
    /// the connection is tried without a take-over.
    pub(in crate::terminal::host) fn take_turn(
        dir: &Path,
        earlier: Earlier,
    ) -> Result<Option<DaemonLock>, InUse> {
        let Some(lock) = lock_turn(dir) else {
            return Ok(None);
        };
        let previous = read_owner(dir);
        if earlier == Earlier::Respect {
            // One that is just leaving (this app's own, after a drop) is waited for.
            let deadline = Instant::now() + YIELD_DEADLINE;
            while previous
                .as_ref()
                .is_some_and(|owner| verified_start(owner, crate::terminal::host::BINARY).is_ok())
            {
                if Instant::now() >= deadline {
                    return Err(InUse);
                }
                std::thread::sleep(POLL);
            }
        }
        // Written before the signal: the displaced process reads it to say why it
        // ended. Without a record of our own nothing is taken over.
        let recorded = process_birth::read(std::process::id()).and_then(|identity| {
            crate::hooks::advisory_once::write_private_atomic(
                dir,
                RECORD_FILE,
                format!("{}\n{identity}\n", std::process::id()).as_bytes(),
            )
        });
        match (recorded, previous) {
            (Ok(()), Some(previous)) if earlier == Earlier::End => {
                displace(&previous, crate::terminal::host::BINARY)
            }
            (Ok(()), _) => {}
            (Err(error), _) => {
                log::warn!(target: "terminal_host", "connect could not record itself: {error}");
            }
        }
        Ok(Some(lock))
    }

    fn lock_turn(dir: &Path) -> Option<DaemonLock> {
        if let Err(error) = crate::local_socket::private_dir(dir) {
            log::warn!(target: "terminal_host", "connect takes nothing over: {error}");
            return None;
        }
        let deadline = Instant::now() + TURN_DEADLINE;
        loop {
            match crate::daemon_lock::acquire_named(dir, LOCK_FILE, crate::updates::CURRENT_VERSION)
            {
                Acquire::Held(lock) => return Some(lock),
                Acquire::Occupied(_) if Instant::now() < deadline => std::thread::sleep(POLL),
                Acquire::Occupied(_) => return None,
                Acquire::Unavailable(error) => {
                    log::warn!(target: "terminal_host", "connect takes nothing over: {error}");
                    return None;
                }
            }
        }
    }

    /// Whether `path` names `program`. An upgraded binary reads as deleted on Linux.
    fn runs(path: &str, program: &str) -> bool {
        let path = path.strip_suffix(" (deleted)").unwrap_or(path);
        Path::new(path)
            .file_name()
            .is_some_and(|name| name == program)
    }

    /// The start time of `owner` when every check says it is the process that wrote
    /// the record; the reason it is left alone otherwise.
    fn verified_start(owner: &Owner, program: &str) -> Result<(i32, u64), &'static str> {
        let pid = i32::try_from(owner.pid).map_err(|_| "its pid is not one")?;
        if owner.pid == std::process::id() {
            return Err("it is this process");
        }
        let facts = procscan::probe_one(pid).ok_or("it is not running, or cannot be read")?;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        if facts.uid != unsafe { libc::geteuid() } {
            return Err("it is another user's");
        }
        if !procscan::exec_path_of(pid).is_some_and(|path| runs(&path, program)) {
            return Err("it does not run this program");
        }
        // Last, so the facts above are this process's and not an earlier holder's.
        if process_birth::probe(owner.pid, &owner.identity) != Liveness::Alive {
            return Err("its pid is another process's now");
        }
        Ok((pid, facts.start_us))
    }

    fn displace(previous: &Owner, program: &str) {
        let (pid, start_us) = match verified_start(previous, program) {
            Ok(found) => found,
            Err(why) => {
                log::info!(target: "terminal_host", "the recorded connect was left alone: {why}");
                return;
            }
        };
        let start_of = |pid| procscan::probe_one(pid).map(|facts| facts.start_us);
        if let Err(error) = crate::procguard::signal::signal_process(
            pid,
            start_us,
            &start_of,
            libc::SIGTERM,
            "a newer waylode-ptyd connect",
        ) {
            log::warn!(target: "terminal_host", "the previous connect could not be ended: {error}");
            return;
        }
        let deadline = Instant::now() + LEAVE_DEADLINE;
        while process_birth::probe(previous.pid, &previous.identity) == Liveness::Alive
            && Instant::now() < deadline
        {
            std::thread::sleep(POLL);
        }
    }

    /// Whether the record names a process other than this one.
    pub(in crate::terminal::host) fn displaced(dir: &Path) -> bool {
        read_owner(dir).is_some_and(|owner| owner.pid != std::process::id())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn private_tempdir() -> tempfile::TempDir {
            tempfile::Builder::new()
                .prefix("gp-turn")
                .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
                .unwrap()
        }

        fn record(dir: &Path, owner: &Owner) {
            std::fs::write(
                dir.join(RECORD_FILE),
                format!("{}\n{}\n", owner.pid, owner.identity),
            )
            .unwrap();
        }

        #[test]
        fn a_connect_records_itself_and_only_a_later_one_displaces_it() {
            let dir = private_tempdir();
            assert!(!displaced(dir.path()), "no record is no take-over");
            assert!(take_turn(dir.path(), Earlier::End).unwrap().is_some());
            let owner = read_owner(dir.path()).unwrap();
            assert_eq!(owner.pid, std::process::id());
            assert!(!displaced(dir.path()));
            // Nobody else's: a refresh has the turn as well.
            assert!(take_turn(dir.path(), Earlier::Respect).unwrap().is_some());
            record(
                dir.path(),
                &Owner {
                    pid: std::process::id() + 1,
                    identity: "later".into(),
                },
            );
            assert!(displaced(dir.path()));
        }

        #[test]
        fn a_record_that_cannot_be_read_names_nobody() {
            let dir = private_tempdir();
            for bad in [
                "",
                "12",
                "12\n",
                "x\nlinux:a\n",
                "-1\nlinux:a\n",
                "12\nlinux:a\nmore\n",
            ] {
                std::fs::write(dir.path().join(RECORD_FILE), bad).unwrap();
                assert_eq!(read_owner(dir.path()), None, "{bad:?}");
            }
            std::fs::write(
                dir.path().join(RECORD_FILE),
                format!("12\n{}\n", "a".repeat(600)),
            )
            .unwrap();
            assert_eq!(read_owner(dir.path()), None);
        }

        #[test]
        fn an_upgraded_binary_is_still_this_program_and_another_is_not() {
            assert!(runs("/opt/w/waylode-ptyd", "waylode-ptyd"));
            assert!(runs("/opt/w/waylode-ptyd (deleted)", "waylode-ptyd"));
            for other in ["/bin/sh", "/opt/waylode-ptyd/sh", "/opt/waylode-ptyd-2", ""] {
                assert!(!runs(other, "waylode-ptyd"), "{other}");
            }
        }

        /// The tests that need a second process running "this program": a copy of
        /// the shell under that name, which only Linux is known to allow.
        #[cfg(target_os = "linux")]
        mod with_a_process {
            use super::*;
            use crate::procguard::LockedSpawn as _;
            use crate::terminal::host::proto::{self, Envelope, HostFrame, Request, PROTOCOL};
            use crate::terminal::host::server;
            use std::os::unix::net::UnixStream;
            use std::os::unix::process::ExitStatusExt as _;
            use std::process::{Child, Command, Stdio};

            /// Waits on `stdin` for input that never comes, running as
            /// `waylode-ptyd`.
            fn silent_process(bin: &Path, stdin: Stdio) -> (Child, Owner) {
                let exe = bin.join(crate::terminal::host::BINARY);
                if !exe.exists() {
                    std::fs::copy(std::fs::canonicalize("/bin/sh").unwrap(), &exe).unwrap();
                }
                let child = Command::new(&exe)
                    .args(["-c", "read -r line"])
                    .stdin(stdin)
                    .spawn_locked()
                    .unwrap();
                let owner = Owner {
                    pid: child.id(),
                    identity: process_birth::read(child.id()).unwrap(),
                };
                (child, owner)
            }

            fn hello(stream: &mut UnixStream) -> Result<(), String> {
                proto::write_frame(
                    stream,
                    &Envelope {
                        id: 1,
                        request: Request::Hello {
                            protocol: PROTOCOL,
                            build: "test".into(),
                        },
                    },
                    b"",
                )
                .unwrap();
                let (header, _) = proto::read_frame(stream).unwrap().unwrap();
                match proto::decode(&header).unwrap() {
                    HostFrame::Reply { error: None, .. } => Ok(()),
                    HostFrame::Reply {
                        error: Some(error), ..
                    } => Err(error),
                    other => panic!("unexpected frame {other:?}"),
                }
            }

            #[test]
            fn an_unverified_record_is_never_signalled() {
                let bin = private_tempdir();
                let (mut child, owner) = silent_process(bin.path(), Stdio::piped());
                // Right process, wrong program.
                displace(&owner, "something-else");
                // Right pid and program, another creation identity (a reused pid).
                displace(
                    &Owner {
                        identity: format!("{}0", owner.identity),
                        ..owner.clone()
                    },
                    crate::terminal::host::BINARY,
                );
                // This process, and pids that are never a `connect`.
                for pid in [std::process::id(), 0, 1, u32::MAX] {
                    displace(
                        &Owner {
                            pid,
                            identity: process_birth::read(pid).unwrap_or_default(),
                        },
                        crate::terminal::host::BINARY,
                    );
                }
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "nothing was verified, so nothing was ended"
                );
                displace(&owner, crate::terminal::host::BINARY);
                assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
            }

            /// After a sleep the runner still holds the old bridge: its socket is
            /// open and it says nothing. The next `connect` must get the slot.
            #[test]
            fn a_new_connect_gets_the_slot_a_silent_open_client_holds() {
                let dir = private_tempdir();
                let bin = private_tempdir();
                let serve_dir = dir.path().to_path_buf();
                let host = std::thread::spawn(move || {
                    server::serve_default_for_unit_test(server::ServeConfig {
                        dir: serve_dir,
                        idle_exit: Duration::from_secs(1),
                        wakeups: None,
                    })
                });
                let socket = dir
                    .path()
                    .join(crate::terminal::host::socket_name(PROTOCOL));
                assert!(crate::test_support::wait_until(
                    Duration::from_secs(10),
                    || { UnixStream::connect(&socket).is_ok() }
                ));

                let mut first = UnixStream::connect(&socket).unwrap();
                hello(&mut first).unwrap();
                // The old bridge owns the only descriptor of its connection.
                let (mut old, owner) =
                    silent_process(bin.path(), Stdio::from(std::os::fd::OwnedFd::from(first)));

                let refused = hello(&mut UnixStream::connect(&socket).unwrap()).unwrap_err();
                assert!(refused.contains("Another Waylode window"), "{refused}");

                record(dir.path(), &owner);
                // Reaped on another thread: a child of this test stays a zombie
                // until it is waited for.
                let reaper = std::thread::spawn(move || old.wait().unwrap());
                // A refresh leaves it the slot and its record; a person's request does not.
                assert_eq!(
                    take_turn(dir.path(), Earlier::Respect).err(),
                    Some(InUse),
                    "a refresh ended another connection"
                );
                assert_eq!(read_owner(dir.path()), Some(owner));
                let turn = take_turn(dir.path(), Earlier::End)
                    .unwrap()
                    .expect("the turn is taken");
                let mut second = UnixStream::connect(&socket).unwrap();
                hello(&mut second).expect("the new connect holds the slot");
                drop(turn);
                assert_eq!(reaper.join().unwrap().signal(), Some(libc::SIGTERM));

                drop(second);
                assert_eq!(host.join().unwrap(), 0);
            }
        }
    }
}

#[cfg(unix)]
pub(super) use unix_impl::{displaced, take_turn, Earlier};
