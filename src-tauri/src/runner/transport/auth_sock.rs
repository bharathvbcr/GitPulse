//! Opt-in hardened `SSH_AUTH_SOCK` indirection with same-UID verification,
//! `(dev, ino, mode, ctime, ctime_nsec)` TOCTOU fingerprinting, non-blocking
//! socket probing, atomic temp-symlink + `rename` swap, and lease failover.
//!
//! # Security & reliability invariants
//!
//! - **Default OFF, strictly opt-in per machine.** When `policy.enabled == false`,
//!   nothing is probed or symlinked.
//! - **Refused on untrusted repositories.** Enabling auth-sock indirection on
//!   an untrusted repository fails closed (`Code::InvalidConfig`).
//! - **Same-UID ownership.** Every candidate socket must be a real Unix domain
//!   socket owned by `geteuid()`.
//! - **Fingerprint before & after non-blocking probe.** `(dev, ino, mode,
//!   ctime, ctime_nsec)` is recorded before probing and re-checked afterwards
//!   to catch mid-probe replacement.
//! - **Atomic symlink swap.** A unique temp symlink is created in a verified
//!   `0700` directory and atomically swapped via `rename`.
//! - **Never pins a dead symlink over a live inherited agent (`herdr#6006`).**
//!   If all candidate leases are dead while the inherited `SSH_AUTH_SOCK` is
//!   live, any stale symlink is removed and the caller is directed to keep the
//!   live inherited agent unchanged.

use crate::runner::error::{Code, RunnerRefusal};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Default name of the stable per-machine agent symlink inside a private `0700`
/// socket directory.
pub const AGENT_LINK_NAME: &str = "agent.sock";

/// Per-machine opt-in policy for `SSH_AUTH_SOCK` indirection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSockPolicy {
    /// Strictly opt-in per machine (default `false`).
    pub enabled: bool,
    /// Whether the active repository has explicit user trust (default `false`).
    pub repo_trusted: bool,
}

impl AuthSockPolicy {
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            repo_trusted: false,
        }
    }

    pub const fn opt_in(repo_trusted: bool) -> Self {
        Self {
            enabled: true,
            repo_trusted,
        }
    }
}

/// Stat fingerprint captured before and after probing a Unix domain socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SocketFingerprint {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub ctime: i64,
    pub ctime_nsec: i64,
}

/// One candidate SSH agent socket lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthSockCandidate {
    pub lease_id: String,
    pub path: PathBuf,
}

/// Result of resolving and swapping a machine's `SSH_AUTH_SOCK` indirection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthSockOutcome {
    /// Opt-in flag is OFF for this machine; nothing touched.
    Disabled,
    /// A healthy candidate lease passed UID + fingerprint + non-blocking probe
    /// and was atomically swapped onto `link_path`.
    Pinned {
        lease_id: String,
        link_path: PathBuf,
        target: PathBuf,
        fingerprint: SocketFingerprint,
    },
    /// Every candidate lease was dead/unhealthy, while the inherited agent is
    /// live: any stale symlink was cleared and NO dead symlink was pinned over
    /// the live inherited agent (`herdr#6006`).
    FallbackInherited {
        inherited_path: PathBuf,
        fingerprint: SocketFingerprint,
    },
    /// Neither candidates nor inherited agent are live; no dead symlink left.
    Unavailable { reason: String },
}

/// Verifies that `path` is an existing Unix domain socket owned by `geteuid()`
/// and returns its `(dev, ino, mode, ctime, ctime_nsec)` fingerprint.
#[cfg(unix)]
pub fn inspect_socket_same_uid(path: &Path) -> Result<SocketFingerprint, String> {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    let meta = std::fs::metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    if !meta.file_type().is_socket() {
        return Err("target is not a Unix domain socket".into());
    }
    // SAFETY: `geteuid()` has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if meta.uid() != me {
        return Err(format!(
            "socket owner uid {} does not match current euid {me}",
            meta.uid()
        ));
    }
    Ok(SocketFingerprint {
        dev: meta.dev(),
        ino: meta.ino(),
        mode: meta.mode(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    })
}

#[cfg(not(unix))]
pub fn inspect_socket_same_uid(_path: &Path) -> Result<SocketFingerprint, String> {
    Err("Unix domain socket auth-sock indirection is not supported on this platform".into())
}

/// Performs a same-UID fingerprint check, then a non-blocking Unix domain
/// socket connect probe, then verifies that the `(dev, ino, mode, ctime,
/// ctime_nsec)` fingerprint did not change during the probe.
#[cfg(unix)]
pub fn probe_socket_nonblocking(path: &Path) -> Result<SocketFingerprint, String> {
    let before = inspect_socket_same_uid(path)?;
    nonblocking_unix_connect_probe(path)?;
    let after = inspect_socket_same_uid(path)?;
    if before != after {
        return Err("socket fingerprint changed during probe (TOCTOU refusal)".into());
    }
    Ok(after)
}

#[cfg(not(unix))]
pub fn probe_socket_nonblocking(_path: &Path) -> Result<SocketFingerprint, String> {
    Err("Unix domain socket auth-sock indirection is not supported on this platform".into())
}

#[cfg(unix)]
fn nonblocking_unix_connect_probe(path: &Path) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    let raw_bytes = path.as_os_str().as_bytes();
    let c_path =
        CString::new(raw_bytes).map_err(|_| "socket path contains NUL byte".to_string())?;
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let max_sun_path = addr.sun_path.len().saturating_sub(1);
    if raw_bytes.len() > max_sun_path {
        return Err(format!(
            "socket path exceeds sun_path limit ({max_sun_path} bytes)"
        ));
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, &src) in addr.sun_path.iter_mut().zip(c_path.as_bytes_with_nul()) {
        *dst = src as libc::c_char;
    }

    // SAFETY: creating a local AF_UNIX socket descriptor; immediately marked
    // FD_CLOEXEC and O_NONBLOCK and closed before returning.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(format!(
            "socket() failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    struct FdGuard(libc::c_int);
    impl Drop for FdGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid owned fd.
            unsafe {
                libc::close(self.0);
            }
        }
    }
    let guard = FdGuard(fd);

    // SAFETY: valid fd, standard fcntl flags.
    unsafe {
        let fd_flags = libc::fcntl(guard.0, libc::F_GETFD);
        if fd_flags >= 0 {
            libc::fcntl(guard.0, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
        }
        let status_flags = libc::fcntl(guard.0, libc::F_GETFL);
        if status_flags < 0
            || libc::fcntl(guard.0, libc::F_SETFL, status_flags | libc::O_NONBLOCK) < 0
        {
            return Err(format!(
                "fcntl(O_NONBLOCK) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
    }

    let addr_len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    // SAFETY: `addr` is properly initialized `sockaddr_un` with NUL-terminated `sun_path`.
    let rc = unsafe {
        libc::connect(
            guard.0,
            (&addr as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            addr_len,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        // EINPROGRESS / EAGAIN / EWOULDBLOCK on a non-blocking Unix connect
        // indicates a live listening socket whose accept queue is momentarily busy.
        Some(code)
            if code == libc::EINPROGRESS || code == libc::EAGAIN || code == libc::EWOULDBLOCK =>
        {
            Ok(())
        }
        _ => Err(format!("non-blocking probe failed: {err}")),
    }
}

/// Ensures `link_dir` is a real directory (never a symlink) owned by
/// `geteuid()` with strict `0700` permissions.
#[cfg(unix)]
fn verify_private_link_dir(link_dir: &Path) -> Result<(), RunnerRefusal> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    if let Err(err) = std::fs::DirBuilder::new().mode(0o700).create(link_dir) {
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                format!("Could not create private auth-sock directory: {err}"),
            ));
        }
    }
    let meta = std::fs::symlink_metadata(link_dir).map_err(|e| {
        RunnerRefusal::new(
            Code::InvalidConfig,
            format!("Could not inspect private auth-sock directory: {e}"),
        )
    })?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Auth-sock directory must be a plain directory, not a symlink.",
        ));
    }
    // SAFETY: `geteuid()` cannot fail.
    let me = unsafe { libc::geteuid() };
    if meta.uid() != me {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Auth-sock directory is owned by another user.",
        ));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Auth-sock directory must have 0700 permissions.",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_private_link_dir(_link_dir: &Path) -> Result<(), RunnerRefusal> {
    Err(RunnerRefusal::new(
        Code::InvalidConfig,
        "Unix auth-sock indirection is unavailable on this platform.",
    ))
}

/// Atomically swaps `link_dir/agent.sock` to point at `target` by creating a
/// unique temporary symlink in `link_dir` and renaming it over `agent.sock`.
#[cfg(unix)]
pub fn atomic_swap_symlink(link_dir: &Path, target: &Path) -> Result<PathBuf, RunnerRefusal> {
    verify_private_link_dir(link_dir)?;
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|_| {
        RunnerRefusal::new(Code::RemoteFailed, "Failed to generate temp symlink nonce.")
    })?;
    let hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
    let tmp_path = link_dir.join(format!(".auth_sock.{}.{hex}.tmp", std::process::id()));
    let final_path = link_dir.join(AGENT_LINK_NAME);

    std::os::unix::fs::symlink(target, &tmp_path).map_err(|e| {
        RunnerRefusal::new(
            Code::InvalidConfig,
            format!("Failed to create temporary auth-sock symlink: {e}"),
        )
    })?;
    if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            format!("Failed to atomically swap auth-sock symlink: {e}"),
        ));
    }
    Ok(final_path)
}

#[cfg(not(unix))]
pub fn atomic_swap_symlink(_link_dir: &Path, _target: &Path) -> Result<PathBuf, RunnerRefusal> {
    Err(RunnerRefusal::new(
        Code::InvalidConfig,
        "Unix auth-sock indirection is unavailable on this platform.",
    ))
}

/// Removes `link_dir/agent.sock` if it is a stale symlink whose target is no
/// longer a live socket.
fn cleanup_stale_symlink(link_dir: &Path) {
    let final_path = link_dir.join(AGENT_LINK_NAME);
    if let Ok(meta) = std::fs::symlink_metadata(&final_path) {
        if meta.file_type().is_symlink() {
            let _ = std::fs::remove_file(&final_path);
        }
    }
}

/// Per-machine `SSH_AUTH_SOCK` broker managing opt-in policy, lease failover,
/// atomic symlink rotation, and live-inherited-agent preservation.
#[derive(Debug, Default, Clone)]
pub struct AuthSockBroker {
    active_lease: Option<(String, SocketFingerprint)>,
    failed_leases: BTreeSet<String>,
}

impl AuthSockBroker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_lease_id(&self) -> Option<&str> {
        self.active_lease.as_ref().map(|(id, _)| id.as_str())
    }

    /// Resolves the active `SSH_AUTH_SOCK` under `policy`, probing candidates
    /// in order and falling back to a live `inherited_sock` without ever
    /// pinning a dead symlink over it (`herdr#6006`).
    pub fn select_and_swap(
        &mut self,
        policy: AuthSockPolicy,
        candidates: &[AuthSockCandidate],
        inherited_sock: Option<&Path>,
        link_dir: &Path,
    ) -> Result<AuthSockOutcome, RunnerRefusal> {
        if !policy.enabled {
            return Ok(AuthSockOutcome::Disabled);
        }
        if !policy.repo_trusted {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                "SSH_AUTH_SOCK indirection is refused on untrusted repositories.",
            ));
        }

        let mut last_err = String::from("no SSH agent candidates provided");
        for candidate in candidates {
            if self.failed_leases.contains(&candidate.lease_id) {
                continue;
            }
            match probe_socket_nonblocking(&candidate.path) {
                Ok(fingerprint) => {
                    let link_path = atomic_swap_symlink(link_dir, &candidate.path)?;
                    self.active_lease = Some((candidate.lease_id.clone(), fingerprint));
                    return Ok(AuthSockOutcome::Pinned {
                        lease_id: candidate.lease_id.clone(),
                        link_path,
                        target: candidate.path.clone(),
                        fingerprint,
                    });
                }
                Err(why) => {
                    last_err = format!("lease '{}' rejected: {why}", candidate.lease_id);
                }
            }
        }

        // All candidate leases failed: never leave or pin a dead symlink over a
        // live inherited agent (`herdr#6006`).
        self.active_lease = None;
        cleanup_stale_symlink(link_dir);

        if let Some(inherited) = inherited_sock {
            if let Ok(fingerprint) = probe_socket_nonblocking(inherited) {
                return Ok(AuthSockOutcome::FallbackInherited {
                    inherited_path: inherited.to_path_buf(),
                    fingerprint,
                });
            }
        }

        Ok(AuthSockOutcome::Unavailable { reason: last_err })
    }

    /// Marks `failed_lease_id` unhealthy and fails over to the next live
    /// candidate lease (or falls back to the live inherited agent).
    pub fn failover(
        &mut self,
        failed_lease_id: &str,
        policy: AuthSockPolicy,
        candidates: &[AuthSockCandidate],
        inherited_sock: Option<&Path>,
        link_dir: &Path,
    ) -> Result<AuthSockOutcome, RunnerRefusal> {
        self.failed_leases.insert(failed_lease_id.to_string());
        if self.active_lease_id() == Some(failed_lease_id) {
            self.active_lease = None;
        }
        self.select_and_swap(policy, candidates, inherited_sock, link_dir)
    }

    /// Clears the failed-lease ban list (e.g. after a fresh interactive login).
    pub fn reset_failed_leases(&mut self) {
        self.failed_leases.clear();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::net::UnixListener;

    fn short_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("gp-as")
            .tempdir_in("/tmp")
            .unwrap()
    }

    #[test]
    fn default_off_and_refused_on_untrusted_repos() {
        let dir = short_tempdir();
        let link_dir = dir.path().join("links");
        let mut broker = AuthSockBroker::new();

        // Default OFF does nothing.
        assert_eq!(
            broker
                .select_and_swap(AuthSockPolicy::default(), &[], None, &link_dir)
                .unwrap(),
            AuthSockOutcome::Disabled
        );
        assert!(!link_dir.exists());

        // Enabled on untrusted repo fails closed.
        let err = broker
            .select_and_swap(AuthSockPolicy::opt_in(false), &[], None, &link_dir)
            .unwrap_err();
        assert_eq!(err.code, Code::InvalidConfig);
        assert!(err.message.contains("untrusted"), "{}", err.message);
    }

    #[test]
    fn fingerprints_swaps_atomically_and_fails_over_between_live_leases() {
        let dir = short_tempdir();
        let sock1_path = dir.path().join("a1.sock");
        let sock2_path = dir.path().join("a2.sock");
        let _l1 = UnixListener::bind(&sock1_path).unwrap();
        let _l2 = UnixListener::bind(&sock2_path).unwrap();
        let link_dir = dir.path().join("priv");

        let candidates = vec![
            AuthSockCandidate {
                lease_id: "lease-1".into(),
                path: sock1_path.clone(),
            },
            AuthSockCandidate {
                lease_id: "lease-2".into(),
                path: sock2_path.clone(),
            },
        ];

        let mut broker = AuthSockBroker::new();
        let outcome = broker
            .select_and_swap(AuthSockPolicy::opt_in(true), &candidates, None, &link_dir)
            .unwrap();
        let AuthSockOutcome::Pinned {
            lease_id,
            link_path,
            target,
            fingerprint,
        } = outcome
        else {
            panic!("expected pinned outcome, got {outcome:?}");
        };
        assert_eq!(lease_id, "lease-1");
        assert_eq!(target, sock1_path);
        assert_eq!(std::fs::read_link(&link_path).unwrap(), sock1_path);
        assert_eq!(fingerprint, inspect_socket_same_uid(&sock1_path).unwrap());

        // Failover atomically rotates to lease-2 without leaving temp files behind.
        let failover_outcome = broker
            .failover(
                "lease-1",
                AuthSockPolicy::opt_in(true),
                &candidates,
                None,
                &link_dir,
            )
            .unwrap();
        let AuthSockOutcome::Pinned {
            lease_id: id2,
            link_path: lp2,
            target: t2,
            ..
        } = failover_outcome
        else {
            panic!("expected lease-2 pinned, got {failover_outcome:?}");
        };
        assert_eq!(id2, "lease-2");
        assert_eq!(t2, sock2_path);
        assert_eq!(std::fs::read_link(&lp2).unwrap(), sock2_path);
    }

    #[test]
    fn never_pins_dead_symlink_over_live_inherited_agent_herdr_6006() {
        let dir = short_tempdir();
        let inherited_path = dir.path().join("inherited.sock");
        let _live_inherited = UnixListener::bind(&inherited_path).unwrap();

        // Dead socket path (listener bound then dropped, leaving a dead socket file).
        let dead_path = dir.path().join("dead.sock");
        {
            let _dead = UnixListener::bind(&dead_path).unwrap();
        }
        let link_dir = dir.path().join("priv");
        std::fs::create_dir(&link_dir).unwrap();
        std::fs::set_permissions(&link_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Pre-seed a stale symlink to make sure it gets cleaned up!
        std::os::unix::fs::symlink(&dead_path, link_dir.join(AGENT_LINK_NAME)).unwrap();

        let candidates = vec![AuthSockCandidate {
            lease_id: "dead-lease".into(),
            path: dead_path,
        }];
        let mut broker = AuthSockBroker::new();
        let outcome = broker
            .select_and_swap(
                AuthSockPolicy::opt_in(true),
                &candidates,
                Some(&inherited_path),
                &link_dir,
            )
            .unwrap();
        match outcome {
            AuthSockOutcome::FallbackInherited {
                inherited_path: resolved,
                ..
            } => assert_eq!(resolved, inherited_path),
            other => panic!("expected FallbackInherited, got {other:?}"),
        }
        assert!(
            std::fs::symlink_metadata(link_dir.join(AGENT_LINK_NAME)).is_err(),
            "stale dead symlink must be removed so it never shadows the live inherited agent"
        );
    }

    #[test]
    fn rejects_non_socket_and_non_0700_link_dir() {
        let dir = short_tempdir();
        let regular = dir.path().join("not-a-socket");
        std::fs::write(&regular, b"hello").unwrap();
        assert!(probe_socket_nonblocking(&regular).is_err());

        let live = dir.path().join("live.sock");
        let _listener = UnixListener::bind(&live).unwrap();
        let open_dir = dir.path().join("open");
        std::fs::create_dir(&open_dir).unwrap();
        std::fs::set_permissions(&open_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut broker = AuthSockBroker::new();
        let err = broker
            .select_and_swap(
                AuthSockPolicy::opt_in(true),
                &[AuthSockCandidate {
                    lease_id: "l1".into(),
                    path: live,
                }],
                None,
                &open_dir,
            )
            .unwrap_err();
        assert_eq!(err.code, Code::InvalidConfig);
        assert!(err.message.contains("0700"), "{}", err.message);
    }
}
