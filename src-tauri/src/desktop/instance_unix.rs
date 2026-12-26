// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Unix domain socket transport for [`super`] (`desktop::instance`).
//!
//! Uses `flock` on [`LOCK_FILE`] to elect a single profile owner and a `0600`
//! Unix domain socket inside a `0700` directory (`local_socket::bind_private`)
//! with kernel peer-UID verification on every connection.

use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::io::Write as _;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::local_socket::Wake;

use super::{
    handle, peer_allowed, read_pid, Claim, Ended, HandlerPool, HandlerSlot, Paths, PlatformStream,
    Primary, Reach, Secondary, Shared, HANDLER_TIMEOUT, HELLO_TIMEOUT, LOCK_FILE, RETRY,
    SOCKET_FILE,
};

pub(super) type TransportStream = UnixStream;

impl PlatformStream for UnixStream {
    fn try_clone_stream(&self) -> std::io::Result<Self> {
        self.try_clone()
    }

    fn set_read_timeout_stream(&self, dur: Option<Duration>) -> std::io::Result<()> {
        self.set_read_timeout(dur)
    }

    fn set_write_timeout_stream(&self, dur: Option<Duration>) -> std::io::Result<()> {
        self.set_write_timeout(dur)
    }

    fn peer_hung_up_silently(&self) -> bool {
        crate::local_socket::peer_hung_up_silently(self)
    }

    fn setup_server(&mut self, own_uid: u32) -> Result<(), Ended> {
        // Inherited from the non-blocking listener on the BSDs.
        if let Err(error) = self
            .set_nonblocking(false)
            .and_then(|()| self.set_read_timeout(Some(HANDLER_TIMEOUT)))
            .and_then(|()| self.set_write_timeout(Some(HANDLER_TIMEOUT)))
        {
            return Err(Ended::before_first_frame(
                self,
                format!("socket setup: {error}"),
            ));
        }
        let uid = crate::local_socket::peer_uid(self);
        if !peer_allowed(uid, own_uid) {
            return Err(Ended::Refused(format!("connection from uid {uid:?}")));
        }
        Ok(())
    }
}

pub(super) struct PrimaryTransport {
    _lock: File,
    paths: Paths,
    /// The bound socket's identity, so shutdown removes only our own.
    socket_identity: Option<(u64, u64)>,
    /// What [`Primary::shutdown`] writes to so the accept thread, which waits
    /// with no timeout, looks at `closing`.
    wake: Option<Arc<Wake>>,
}

impl PrimaryTransport {
    pub(super) fn shutdown(&self) {
        if let Some(wake) = &self.wake {
            wake.notify();
        }
        let ours = std::fs::symlink_metadata(&self.paths.socket)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()));
        if ours.is_some() && ours == self.socket_identity {
            let _ = std::fs::remove_file(&self.paths.socket);
        }
    }
}

pub(super) fn socket_fits(paths: &Paths) -> bool {
    paths.socket.as_os_str().len() <= crate::local_socket::max_path_bytes()
}

pub(super) fn write_says_peer_left(reason: &str) -> bool {
    let code = reason
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once("(os error "))
        .and_then(|(_, number)| number.parse::<i32>().ok());
    matches!(code, Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN))
}

pub(super) fn connect_within(socket: &Path, hello: Duration) -> Result<Secondary, Reach> {
    let unreachable = |error: String| Reach::Unreachable(error);
    let stream =
        UnixStream::connect(socket).map_err(|error| unreachable(format!("connect: {error}")))?;
    // SAFETY: `getuid` reads this process's real user id and cannot fail.
    let own_uid = unsafe { libc::getuid() };
    let peer = crate::local_socket::peer_uid(&stream);
    if !peer_allowed(peer, own_uid) {
        return Err(unreachable(format!(
            "the owner is uid {peer:?}, not this user"
        )));
    }
    Secondary::from_stream(stream, hello)
}

pub(super) fn reach_owner(dir: &Path, hello: Duration) -> Option<Secondary> {
    let paths = Paths::in_dir(&dir.canonicalize().ok()?);
    if !paths.socket_fits() {
        return None;
    }
    connect_within(&paths.socket, hello).ok()
}

pub(super) fn start_primary(mut lock: File, paths: Paths) -> Primary {
    // The pid is read by the log of a launch that could not reach us, and
    // by profile migration: `tool_config::check_target_locks` exempts a
    // target lock whose owner pid is this process, so a migration run after
    // this claim relies on the pid being written here first. A failed write
    // leaves the lock held but unnamed, and the migration then refuses (the
    // lock looks foreign) rather than moving a profile another instance owns.
    let _ = lock
        .set_len(0)
        .and_then(|()| write!(lock, "{}", std::process::id()))
        .and_then(|()| lock.flush());
    let shared = Arc::new(Shared::new(
        // SAFETY: `getuid` reads this process's real user id and cannot
        // fail — the same id the hook bridge compares peers against.
        unsafe { libc::getuid() },
    ));
    let mut transport = PrimaryTransport {
        _lock: lock,
        paths,
        socket_identity: None,
        wake: None,
    };
    let mailbox_error = open_mailbox(&mut transport, &shared).err();
    Primary::new(shared, mailbox_error, transport)
}

fn open_mailbox(transport: &mut PrimaryTransport, shared: &Arc<Shared>) -> Result<(), String> {
    // Before the socket, so a mailbox is never bound that cannot be told
    // to stop.
    let wake = Arc::new(
        Wake::new().map_err(|error| format!("cannot create the mailbox wake pipe: {error}"))?,
    );
    // We hold the lock, so a socket at this path is a dead owner's, which
    // this replaces; anything else there is left alone and reported.
    let listener =
        crate::local_socket::bind_private(&transport.paths.socket, "single-instance mailbox")?;
    let meta = std::fs::metadata(&transport.paths.socket)
        .map_err(|error| format!("mailbox vanished: {error}"))?;
    transport.socket_identity = Some((meta.dev(), meta.ino()));
    let shared = shared.clone();
    let accept_wake = wake.clone();
    crate::supervisor::spawn_once("instance-mailbox", "single-instance mailbox", move || {
        accept_loop(listener, shared, &accept_wake)
    })
    .map_err(|error| format!("cannot start the mailbox: {error}"))?;
    transport.wake = Some(wake);
    Ok(())
}

/// The answer when a build that locks in one of [`Paths::earlier`] is running: it owns
/// the profile although the lock of this one was free. Only Unix has such folders
/// (`path_layout::owner_lock_dirs`).
fn earlier_owner(paths: &Paths) -> Option<Claim> {
    paths.earlier.iter().find_map(|dir| {
        let owner = match crate::daemon_lock::running_named(dir, LOCK_FILE) {
            Ok(None) => return None,
            Ok(Some(owner)) => owner,
            Err(reason) => return Some(Claim::Unavailable(reason)),
        };
        let there = Paths {
            lock: dir.join(LOCK_FILE),
            socket: dir.join(SOCKET_FILE),
            earlier: Vec::new(),
        };
        let reason = if there.socket_fits() {
            match connect_within(&there.socket, HELLO_TIMEOUT) {
                Ok(secondary) => return Some(Claim::Secondary(secondary)),
                Err(Reach::Incompatible { reason, .. } | Reach::Unreachable(reason)) => reason,
            }
        } else {
            "its mailbox path is too long to reach".to_string()
        };
        Some(Claim::Blocked {
            pid: owner.pid,
            reason: format!(
                "an earlier version holds {}: {reason}",
                there.lock.display()
            ),
        })
    })
}

pub(super) fn claim(dir: &Path, deadline: Duration) -> Claim {
    if let Err(error) = std::fs::create_dir_all(dir) {
        return Claim::Unavailable(format!("cannot create {}: {error}", dir.display()));
    }
    // Every launch must name the same socket, and the socket is bound only on
    // a path with no symlink in it (`local_socket`). Resolving the directory
    // once gives both, even when `$HOME` itself passes through a symlink.
    let dir = match dir.canonicalize() {
        Ok(dir) => dir,
        Err(error) => {
            return Claim::Unavailable(format!("cannot resolve {}: {error}", dir.display()))
        }
    };
    let paths = Paths::in_dir(&dir);
    if let Some(Err(error)) = paths.lock.parent().map(std::fs::create_dir_all) {
        return Claim::Unavailable(format!(
            "cannot create the folder of {}: {error}",
            paths.lock.display()
        ));
    }
    let started = Instant::now();
    loop {
        let file = match open_lock(&paths.lock) {
            Ok(file) => file,
            Err(error) => {
                return Claim::Unavailable(format!("cannot open {}: {error}", paths.lock.display()))
            }
        };
        match try_lock(&file) {
            Ok(true) => {
                // The path may have been replaced between our open and our
                // lock; a lock on an inode nobody else can find decides nothing.
                if !same_file(&file, &paths.lock) {
                    if started.elapsed() >= deadline {
                        return Claim::Unavailable(format!(
                            "{} kept being replaced while it was locked",
                            paths.lock.display()
                        ));
                    }
                    continue;
                }
                // Holding the lock is one signal. A live answer on the mailbox
                // is the other, and it wins: it means the owner's lock file was
                // deleted from under it and we locked a fresh one.
                if paths.socket_fits() {
                    match connect_within(&paths.socket, HELLO_TIMEOUT) {
                        Ok(secondary) => return Claim::Secondary(secondary),
                        Err(Reach::Incompatible { pid, reason }) => {
                            return Claim::Blocked {
                                pid: Some(pid),
                                reason,
                            }
                        }
                        Err(Reach::Unreachable(_)) => {}
                    }
                }
                let Some(claim) = earlier_owner(&paths) else {
                    return Claim::Primary(start_primary(file, paths));
                };
                // Not by closing alone: a process forked meanwhile would keep
                // our lock, and the next look would name no owner.
                crate::daemon_lock::unlock(&file);
                // It may be starting or quitting, as below.
                if !matches!(claim, Claim::Blocked { .. }) || started.elapsed() >= deadline {
                    return claim;
                }
            }
            Ok(false) => {
                if !paths.socket_fits() {
                    return Claim::Blocked {
                        pid: read_pid(&paths.lock),
                        reason: format!(
                            "the mailbox path {} is too long to reach",
                            paths.socket.display()
                        ),
                    };
                }
                match connect_within(&paths.socket, HELLO_TIMEOUT) {
                    Ok(secondary) => return Claim::Secondary(secondary),
                    Err(Reach::Incompatible { pid, reason }) => {
                        return Claim::Blocked {
                            pid: Some(pid),
                            reason,
                        }
                    }
                    Err(Reach::Unreachable(reason)) => {
                        if started.elapsed() >= deadline {
                            return Claim::Blocked {
                                pid: read_pid(&paths.lock),
                                reason,
                            };
                        }
                    }
                }
            }
            Err(error) => {
                return Claim::Unavailable(format!("cannot lock {}: {error}", paths.lock.display()))
            }
        }
        std::thread::sleep(RETRY);
    }
}

pub(super) fn open_lock(path: &Path) -> std::io::Result<File> {
    // `std` opens with O_CLOEXEC, so the lock never leaks into a git child
    // that could outlive this process and keep the profile "owned".
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

/// `Ok(true)` locked, `Ok(false)` held elsewhere.
pub(super) fn try_lock(file: &File) -> std::io::Result<bool> {
    loop {
        // SAFETY: a valid descriptor owned by `file` for the whole call.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            ErrorKind::WouldBlock => return Ok(false),
            ErrorKind::Interrupted => continue,
            _ => return Err(error),
        }
    }
}

fn same_file(file: &File, path: &Path) -> bool {
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(held), Ok(named)) => held.dev() == named.dev() && held.ino() == named.ino(),
        _ => false,
    }
}

fn accept_loop(listener: UnixListener, shared: Arc<Shared>, wake: &Wake) {
    let pool = HandlerPool::new(shared.clone());
    let _exited = std::mem::DropGuard::new((shared.clone(), pool.clone()), |(shared, pool)| {
        pool.close();
        shared.accept_exited.store(true, Ordering::Release);
    });
    while !shared.closing.load(Ordering::Acquire) {
        // No timeout: nothing here needs to run unless a connection arrives or
        // `Primary::shutdown` writes to the wake pipe.
        let ready =
            crate::local_socket::wait_readable_or_woken(listener.as_raw_fd(), wake.reader_fd());
        shared.accept_wakes.fetch_add(1, Ordering::Relaxed);
        if ready.woken {
            wake.drain();
        }
        if !ready.listener {
            continue;
        }
        // Accepting creates a descriptor that is made close-on-exec only
        // afterwards; the inheritance lock keeps a concurrent git spawn from
        // copying it in between. The listener is non-blocking, so the lock is
        // held for one syscall, never across a wait.
        let accepted = crate::procguard::with_inheritance_lock(|| listener.accept());
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                continue
            }
            Err(error) => {
                log::warn!(target: "desktop", "instance mailbox accept failed: {error}");
                std::thread::sleep(RETRY);
                continue;
            }
        };
        if shared.active.fetch_add(1, Ordering::AcqRel) >= HandlerPool::MAX_WORKERS {
            shared.active.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        // The slot is released by the guard's drop, so a handler that panics
        // gives it back like one that returns. Eight panics would otherwise
        // fill MAX_HANDLERS and silently drop every later relaunch.
        let slot = HandlerSlot(shared.clone());
        let submitted = pool.submit(Box::new(move || handle(stream, &slot.0)));
        if let Err(error) = submitted {
            // The job, and the slot it owned, were dropped by the failed
            // start, which released the count already.
            log::warn!(target: "desktop", "instance mailbox could not answer a launch: {error}");
        }
    }
}
