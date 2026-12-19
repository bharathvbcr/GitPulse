// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Peer-credential (`SO_PEERCRED`) and caller-scoping policy enforcement.
//!
//! Every Unix domain socket connection is verified via kernel-supplied peer
//! credentials (`SO_PEERCRED` on Linux, `getpeereid` + `LOCAL_PEERPID` on
//! macOS/BSD) and executable identity before any secret is read or returned.
//!
//! Same-UID agent-lane binaries (`waylode-hook`, `waylode-ptyd`) are
//! unconditionally denied across all secret scopes, even if a role token is
//! supplied.

use crate::protocol::Scope;
use std::path::PathBuf;

/// Verified identity of a connected Unix domain socket peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    pub uid: u32,
    pub gid: u32,
    pub pid: Option<i32>,
    pub exe_path: Option<PathBuf>,
    pub exe_name: Option<String>,
}

/// Hard-denied agent-lane binaries that may NEVER read credentials or trust
/// anchors from the broker, even when running under the same UID.
pub const DENIED_BINARIES: &[&str] = &["waylode-hook", "waylode-ptyd", "gitpulse-hook"];

/// Default binary allowlist per scope.
pub fn allowed_binaries_for_scope(scope: Scope) -> &'static [&'static str] {
    match scope {
        // Opus Board #15 & #31: only wayloded (and desktop waylode) may read
        // trust anchors — never agent lanes, MCP, or Manvi.
        Scope::TrustAnchor => &["wayloded", "waylode"],
        Scope::ClaudeKey => &["wayloded", "waylode-mcp", "waylode"],
        Scope::ForgeToken => &["wayloded", "waylode-mcp", "waylode"],
        Scope::ManviProvider => &["manvi", "wayloded", "waylode"],
    }
}

/// Constant-time byte-slice comparison for role tokens.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Authorization policy evaluated on every broker request.
#[derive(Debug, Clone)]
pub struct PeerPolicy {
    pub expected_uid: u32,
    /// Optional additional allowed binary names per scope (e.g. for custom wrappers).
    pub extra_allowed_binaries: Vec<String>,
}

impl PeerPolicy {
    #[cfg(unix)]
    pub fn for_current_user() -> Self {
        // SAFETY: `geteuid` has no preconditions and always succeeds.
        let uid = unsafe { libc::geteuid() };
        Self {
            expected_uid: uid,
            extra_allowed_binaries: Vec::new(),
        }
    }

    #[cfg(not(unix))]
    pub fn for_current_user() -> Self {
        Self {
            expected_uid: 0,
            extra_allowed_binaries: Vec::new(),
        }
    }

    /// Verifies that the peer's UID matches the broker's UID.
    pub fn check_uid(&self, peer: &PeerIdentity) -> Result<(), String> {
        if peer.uid != self.expected_uid {
            return Err(format!(
                "peer uid {} does not match broker uid {}",
                peer.uid, self.expected_uid
            ));
        }
        Ok(())
    }

    /// Verifies whether `peer` is allowed to access `scope`.
    ///
    /// Rules (fail-closed):
    /// 1. Peer UID must equal `self.expected_uid`.
    /// 2. If the peer's binary name is in [`DENIED_BINARIES`], ALWAYS reject
    ///    (even with a valid role token).
    /// 3. If a `configured_role_token` is set for `scope` and the caller
    ///    supplied a matching `presented_token` (constant-time), allow.
    /// 4. Otherwise, the peer's resolved executable basename must be in
    ///    [`allowed_binaries_for_scope(scope)`] (or `extra_allowed_binaries`).
    pub fn authorize_scope(
        &self,
        peer: &PeerIdentity,
        scope: Scope,
        presented_token: Option<&str>,
        configured_role_token: Option<&str>,
    ) -> Result<(), String> {
        self.check_uid(peer)?;

        if let Some(name) = peer.exe_name.as_deref() {
            if DENIED_BINARIES.contains(&name) {
                return Err(format!(
                    "binary '{name}' is explicitly denied access to scope '{}'",
                    scope.as_str()
                ));
            }
        }

        if let (Some(presented), Some(expected)) = (presented_token, configured_role_token) {
            if !expected.is_empty() && constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
                return Ok(());
            }
            return Err(format!("invalid role token for scope '{}'", scope.as_str()));
        }

        let Some(exe_name) = peer.exe_name.as_deref() else {
            return Err(format!(
                "peer executable identity unavailable for scope '{}'",
                scope.as_str()
            ));
        };

        let allowed = allowed_binaries_for_scope(scope);
        if allowed.contains(&exe_name) || self.extra_allowed_binaries.iter().any(|b| b == exe_name)
        {
            return Ok(());
        }

        Err(format!(
            "binary '{exe_name}' is not authorized for scope '{}'",
            scope.as_str()
        ))
    }

    /// Verifies whether `peer` is allowed to rotate the in-memory bundle.
    pub fn authorize_rotate(
        &self,
        peer: &PeerIdentity,
        presented_token: Option<&str>,
        configured_admin_token: Option<&str>,
    ) -> Result<(), String> {
        self.check_uid(peer)?;
        if let Some(name) = peer.exe_name.as_deref() {
            if DENIED_BINARIES.contains(&name) {
                return Err(format!("binary '{name}' is denied rotation privileges"));
            }
        }
        let Some(expected) = configured_admin_token.filter(|t| !t.is_empty()) else {
            return Err("in-memory rotation is disabled (no admin role_token configured)".into());
        };
        let Some(presented) = presented_token else {
            return Err("missing admin role_token for rotation".into());
        };
        if constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
            Ok(())
        } else {
            Err("invalid admin role_token for rotation".into())
        }
    }
}

/// Extracts kernel-verified peer credentials (`SO_PEERCRED` on Linux;
/// `getpeereid` + `LOCAL_PEERPID` on macOS/BSD) and resolves the peer's
/// executable path.
#[cfg(unix)]
pub fn inspect_peer(stream: &std::os::unix::net::UnixStream) -> Result<PeerIdentity, String> {
    use std::os::unix::io::AsRawFd;
    let fd = stream.as_raw_fd();

    #[cfg(any(target_os = "linux", target_os = "android"))]
    let (uid, gid, pid) = {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `fd` is a valid connected Unix socket and `cred` is properly sized.
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                std::ptr::addr_of_mut!(cred).cast(),
                &mut len,
            )
        };
        if rc != 0 || len as usize != std::mem::size_of::<libc::ucred>() {
            return Err(format!(
                "SO_PEERCRED failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let pid = (cred.pid > 0).then_some(cred.pid);
        (cred.uid, cred.gid, pid)
    };

    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    let (uid, gid, pid) = {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        // SAFETY: `fd` is a valid connected Unix socket.
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err(format!(
                "getpeereid failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let pid = peer_pid_bsd(fd);
        (uid, gid, pid)
    };

    let exe_path = pid.and_then(resolve_exe_path);
    let exe_name = exe_path
        .as_deref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(normalize_exe_name);

    Ok(PeerIdentity {
        uid,
        gid,
        pid,
        exe_path,
        exe_name,
    })
}

/// Strips Linux `" (deleted)"` suffix when a binary was replaced on disk after launch.
fn normalize_exe_name(raw: &str) -> String {
    raw.strip_suffix(" (deleted)").unwrap_or(raw).to_string()
}

#[cfg(target_os = "macos")]
fn peer_pid_bsd(fd: std::os::unix::io::RawFd) -> Option<i32> {
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `LOCAL_PEERPID` reads a `pid_t` from a connected AF_UNIX socket.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            std::ptr::addr_of_mut!(pid).cast(),
            &mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid)
}

#[cfg(any(
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn peer_pid_bsd(_fd: std::os::unix::io::RawFd) -> Option<i32> {
    None
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn resolve_exe_path(pid: i32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

#[cfg(target_os = "macos")]
fn resolve_exe_path(pid: i32) -> Option<PathBuf> {
    extern "C" {
        fn proc_pidpath(
            pid: libc::c_int,
            buffer: *mut libc::c_void,
            buffersize: u32,
        ) -> libc::c_int;
    }
    let mut buf = vec![0u8; 4096];
    // SAFETY: `buf` is a writable 4096-byte buffer.
    let len = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    buf.truncate(len as usize);
    String::from_utf8(buf).ok().map(PathBuf::from)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
fn resolve_exe_path(_pid: i32) -> Option<PathBuf> {
    None
}
