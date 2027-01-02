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
use crate::sha256::{parse_hex_sha256, sha256_reader};
use std::io::Read as _;
use std::path::{Path, PathBuf};

/// Maximum pin manifest size loaded from `--pin-manifest` (256 KiB).
const MAX_PIN_MANIFEST_BYTES: usize = 256 * 1024;

/// Explicitly pinned canonical executable path paired with its expected SHA-256 digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedBinaryDigest {
    pub canonical_path: PathBuf,
    pub sha256: [u8; 32],
}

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

/// Default trusted installation directories for tokenless fallback peer matching.
///
/// Each directory is still verified at authorization time to be non-writable by
/// unprivileged users (group/world write bits clear, owned by root or a UID other
/// than the unprivileged peer UID).
pub fn default_trusted_binary_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
            PathBuf::from("/usr/sbin"),
            PathBuf::from("/sbin"),
            PathBuf::from("/Applications/Waylode.app/Contents/MacOS"),
        ]
    }
    #[cfg(not(target_os = "macos"))]
    {
        vec![
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
            PathBuf::from("/usr/sbin"),
            PathBuf::from("/sbin"),
        ]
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
    /// Trusted installation directories from which tokenless fallback peers may execute.
    /// Verified at authorization time to be non-writable by unprivileged users so
    /// same-UID processes cannot drop spoofed binaries into user-writable paths.
    pub trusted_binary_dirs: Vec<PathBuf>,
    /// Explicitly pinned canonical executable paths allowed for tokenless fallback
    /// (still subject to `DENIED_BINARIES` and per-scope binary allowlists).
    pub pinned_binary_paths: Vec<PathBuf>,
    /// Explicitly pinned canonical executable paths with expected SHA-256 digests
    /// loaded from `--pin-manifest <PATH>`. Both canonical path and live file
    /// SHA-256 digest are verified at authorization time (still subject to
    /// `DENIED_BINARIES` and per-scope binary allowlists).
    pub pinned_binary_digests: Vec<PinnedBinaryDigest>,
}

impl PeerPolicy {
    /// Creates a policy pinned to `expected_uid` with default trusted binary directories.
    pub fn for_uid(expected_uid: u32) -> Self {
        Self {
            expected_uid,
            extra_allowed_binaries: Vec::new(),
            trusted_binary_dirs: default_trusted_binary_dirs(),
            pinned_binary_paths: Vec::new(),
            pinned_binary_digests: Vec::new(),
        }
    }

    #[cfg(unix)]
    pub fn for_current_user() -> Self {
        // SAFETY: `geteuid` has no preconditions and always succeeds.
        let uid = unsafe { libc::geteuid() };
        Self::for_uid(uid)
    }

    #[cfg(not(unix))]
    pub fn for_current_user() -> Self {
        Self::for_uid(0)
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

    /// Verifies that the peer's executable is not in [`DENIED_BINARIES`]
    /// (including Linux `" (deleted)"` variants).
    pub fn check_not_denied(&self, peer: &PeerIdentity) -> Result<(), String> {
        if let Some(denied) = denied_binary_name(peer) {
            return Err(format!("binary '{denied}' is explicitly denied access"));
        }
        Ok(())
    }

    /// Authorizes a request over a pre-connected `socketpair` connection bound
    /// to an immutable set of allowed scopes.
    ///
    /// Rules (fail-closed):
    /// 1. Peer UID must equal `self.expected_uid`.
    /// 2. If the peer's binary name (including unlinked `" (deleted)"` variants)
    ///    is in [`DENIED_BINARIES`], ALWAYS reject.
    /// 3. `scope` MUST be present in `allowed_scopes`.
    pub fn authorize_bound_scope(
        &self,
        peer: &PeerIdentity,
        scope: Scope,
        allowed_scopes: &std::collections::BTreeSet<Scope>,
    ) -> Result<(), String> {
        self.check_uid(peer)?;
        if let Some(denied) = denied_binary_name(peer) {
            return Err(format!(
                "binary '{denied}' is explicitly denied access to scope '{}'",
                scope.as_str()
            ));
        }
        if !allowed_scopes.contains(&scope) {
            return Err(format!(
                "connection is not bound for scope '{}'",
                scope.as_str()
            ));
        }
        Ok(())
    }

    /// Authorizes an in-memory rotation request over a pre-connected `socketpair`
    /// connection bound with `admin` privileges.
    pub fn authorize_bound_rotate(
        &self,
        peer: &PeerIdentity,
        allow_rotate: bool,
    ) -> Result<(), String> {
        self.check_uid(peer)?;
        if let Some(denied) = denied_binary_name(peer) {
            return Err(format!("binary '{denied}' is denied rotation privileges"));
        }
        if !allow_rotate {
            return Err("connection is not bound with admin rotation privileges".into());
        }
        Ok(())
    }

    /// Verifies whether `peer` is allowed to access `scope`.
    ///
    /// Rules (fail-closed):
    /// 1. Peer UID must equal `self.expected_uid`.
    /// 2. If the peer's binary name (including unlinked `" (deleted)"` variants)
    ///    is in [`DENIED_BINARIES`], ALWAYS reject (even with a valid role token).
    /// 3. If a non-empty `configured_role_token` is set for `scope`, the caller
    ///    MUST supply a matching `presented_token` (constant-time). Missing or
    ///    invalid tokens fail closed without falling back to the executable allowlist.
    /// 4. Otherwise (no role token configured for `scope`), the peer's executable
    ///    path must not end with `" (deleted)"`, must be a non-symlink regular file
    ///    that canonicalizes cleanly, must reside in a verified non-user-writable
    ///    trusted directory or match an explicitly pinned canonical path, and its
    ///    canonical basename must be in [`allowed_binaries_for_scope(scope)`]
    ///    (or `extra_allowed_binaries`).
    pub fn authorize_scope(
        &self,
        peer: &PeerIdentity,
        scope: Scope,
        presented_token: Option<&str>,
        configured_role_token: Option<&str>,
    ) -> Result<(), String> {
        self.check_uid(peer)?;

        if let Some(denied) = denied_binary_name(peer) {
            return Err(format!(
                "binary '{denied}' is explicitly denied access to scope '{}'",
                scope.as_str()
            ));
        }

        if let Some(expected) = configured_role_token.filter(|t| !t.is_empty()) {
            let Some(presented) = presented_token else {
                return Err(format!("missing role token for scope '{}'", scope.as_str()));
            };
            if constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
                return Ok(());
            }
            return Err(format!("invalid role token for scope '{}'", scope.as_str()));
        }

        let (canonical_exe, exe_meta) = self.resolve_verified_fallback_exe(peer, scope)?;
        let Some(exe_name) = canonical_exe.file_name().and_then(|n| n.to_str()) else {
            return Err(format!(
                "peer executable identity unavailable for scope '{}'",
                scope.as_str()
            ));
        };

        if DENIED_BINARIES.contains(&exe_name) {
            return Err(format!(
                "binary '{exe_name}' is explicitly denied access to scope '{}'",
                scope.as_str()
            ));
        }

        if !self.is_trusted_or_pinned_path(&canonical_exe, &exe_meta) {
            return Err(format!(
                "binary '{exe_name}' is not in a trusted or pinned path for scope '{}'",
                scope.as_str()
            ));
        }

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
        if let Some(denied) = denied_binary_name(peer) {
            return Err(format!("binary '{denied}' is denied rotation privileges"));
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

    fn resolve_verified_fallback_exe(
        &self,
        peer: &PeerIdentity,
        scope: Scope,
    ) -> Result<(PathBuf, std::fs::Metadata), String> {
        let Some(raw_path) = peer.exe_path.as_deref() else {
            return Err(format!(
                "peer executable path unavailable for scope '{}'",
                scope.as_str()
            ));
        };

        if path_has_deleted_suffix(raw_path)
            || peer
                .exe_name
                .as_deref()
                .is_some_and(|n| n.ends_with(" (deleted)"))
        {
            return Err(format!(
                "deleted peer executable is not authorized for scope '{}'",
                scope.as_str()
            ));
        }

        let link_meta = std::fs::symlink_metadata(raw_path).map_err(|_| {
            format!(
                "peer executable path could not be verified for scope '{}'",
                scope.as_str()
            )
        })?;
        if link_meta.file_type().is_symlink() {
            return Err(format!(
                "symlinked peer executable is not authorized for scope '{}'",
                scope.as_str()
            ));
        }
        if !link_meta.is_file() {
            return Err(format!(
                "peer executable path is not a regular file for scope '{}'",
                scope.as_str()
            ));
        }

        let canonical_exe = std::fs::canonicalize(raw_path).map_err(|_| {
            format!(
                "peer executable path cannot be canonicalized for scope '{}'",
                scope.as_str()
            )
        })?;

        Ok((canonical_exe, link_meta))
    }

    fn is_trusted_or_pinned_path(
        &self,
        canonical_exe: &Path,
        exe_meta: &std::fs::Metadata,
    ) -> bool {
        // A digest pin for this path is decisive: a binary that no longer matches
        // it is refused even when its path or directory would be trusted.
        if let Some(matches) = self.pinned_digest_matches(canonical_exe) {
            return matches;
        }
        if self.is_pinned_path(canonical_exe) {
            return true;
        }
        self.is_in_trusted_dir(canonical_exe, exe_meta)
    }

    /// `None` when no digest is pinned for `canonical_exe`, otherwise whether the
    /// live file matches one of its pinned digests (an unreadable file does not).
    fn pinned_digest_matches(&self, canonical_exe: &Path) -> Option<bool> {
        let mut expected_digests = self
            .pinned_binary_digests
            .iter()
            .filter(|entry| entry.canonical_path == canonical_exe)
            .map(|entry| &entry.sha256)
            .peekable();
        expected_digests.peek()?;
        let Ok(actual) = hash_regular_file_nofollow(canonical_exe) else {
            return Some(false);
        };
        Some(expected_digests.any(|expected| constant_time_eq(&actual, expected)))
    }

    fn is_pinned_path(&self, canonical_exe: &Path) -> bool {
        self.pinned_binary_paths.iter().any(|pinned| {
            let Ok(meta) = std::fs::symlink_metadata(pinned) else {
                return false;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                return false;
            }
            std::fs::canonicalize(pinned)
                .map(|p| p == canonical_exe)
                .unwrap_or(false)
        })
    }

    fn is_in_trusted_dir(&self, canonical_exe: &Path, exe_meta: &std::fs::Metadata) -> bool {
        if !is_non_writable_by_unprivileged(exe_meta, self.expected_uid) {
            return false;
        }
        let Some(exe_parent) = canonical_exe.parent() else {
            return false;
        };
        self.trusted_binary_dirs.iter().any(|dir| {
            let Ok(canonical_dir) = std::fs::canonicalize(dir) else {
                return false;
            };
            if exe_parent != canonical_dir.as_path() {
                return false;
            }
            let Ok(dir_meta) = std::fs::metadata(&canonical_dir) else {
                return false;
            };
            dir_meta.is_dir() && is_non_writable_by_unprivileged(&dir_meta, self.expected_uid)
        })
    }
}

#[cfg(unix)]
fn is_non_writable_by_unprivileged(meta: &std::fs::Metadata, expected_uid: u32) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mode = meta.permissions().mode();
    // Reject group-writable or world-writable directories/files (e.g. /tmp 01777).
    if (mode & 0o022) != 0 {
        return false;
    }
    let owner_uid = meta.uid();
    if owner_uid == 0 {
        return true;
    }
    // A non-root owner is only non-writable by an unprivileged peer if it belongs
    // to a different UID (an unprivileged owner could otherwise chmod u+w it).
    expected_uid != 0 && owner_uid != expected_uid
}

#[cfg(not(unix))]
fn is_non_writable_by_unprivileged(_meta: &std::fs::Metadata, _expected_uid: u32) -> bool {
    false
}

/// Loads a SHA-256 pin manifest (`<64-hex-sha256>  <path>` per line, ignoring
/// blank lines and `#` comments) for tokenless portable installs.
///
/// Symlinked install paths (such as Homebrew shims) are resolved to their real
/// canonical regular-file targets at load time so the broker matches the
/// kernel-resolved executable path reported by `/proc/<pid>/exe` or
/// `proc_pidpath`. Entries naming [`DENIED_BINARIES`] are ignored (and remain
/// unconditionally denied at authorization time).
pub fn load_pin_manifest(manifest_path: &Path) -> Result<Vec<PinnedBinaryDigest>, String> {
    let file = std::fs::File::open(manifest_path).map_err(|e| {
        format!(
            "failed to open pin manifest {}: {e}",
            manifest_path.display()
        )
    })?;
    let mut raw = Vec::new();
    let mut limited = file.take((MAX_PIN_MANIFEST_BYTES + 1) as u64);
    limited.read_to_end(&mut raw).map_err(|e| {
        format!(
            "failed to read pin manifest {}: {e}",
            manifest_path.display()
        )
    })?;
    if raw.len() > MAX_PIN_MANIFEST_BYTES {
        return Err(format!(
            "pin manifest {} exceeds maximum size ({MAX_PIN_MANIFEST_BYTES} bytes)",
            manifest_path.display()
        ));
    }
    let content = String::from_utf8(raw).map_err(|_| {
        format!(
            "pin manifest {} is not valid UTF-8",
            manifest_path.display()
        )
    })?;

    let mut entries = Vec::new();
    let mut parsed_entries = 0usize;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.len() <= 65 || !line.is_char_boundary(64) {
            return Err(format!(
                "pin manifest {} line {line_no}: expected '<64-hex-sha256>  <absolute-path>'",
                manifest_path.display()
            ));
        }
        let digest_hex = &line[..64];
        let sha256 = parse_hex_sha256(digest_hex).map_err(|err| {
            format!(
                "pin manifest {} line {line_no}: {err}",
                manifest_path.display()
            )
        })?;
        let rest = &line[64..];
        if !rest.starts_with(' ') && !rest.starts_with('\t') {
            return Err(format!(
                "pin manifest {} line {line_no}: expected whitespace between digest and path",
                manifest_path.display()
            ));
        }
        let raw_path = rest.trim_start_matches([' ', '\t']);
        let raw_path = raw_path.strip_prefix('*').unwrap_or(raw_path);
        if raw_path.is_empty() || raw_path.contains('\0') || !Path::new(raw_path).is_absolute() {
            return Err(format!(
                "pin manifest {} line {line_no}: path must be an absolute path",
                manifest_path.display()
            ));
        }

        let canonical_path = std::fs::canonicalize(raw_path).map_err(|e| {
            format!(
                "pin manifest {} line {line_no}: cannot canonicalize '{}': {e}",
                manifest_path.display(),
                raw_path
            )
        })?;
        let target_meta = std::fs::symlink_metadata(&canonical_path).map_err(|e| {
            format!(
                "pin manifest {} line {line_no}: cannot stat '{}': {e}",
                manifest_path.display(),
                canonical_path.display()
            )
        })?;
        if target_meta.file_type().is_symlink() || !target_meta.is_file() {
            return Err(format!(
                "pin manifest {} line {line_no}: '{}' is not a regular file",
                manifest_path.display(),
                canonical_path.display()
            ));
        }

        parsed_entries += 1;

        // Defense-in-depth: never trust entries naming DENIED_BINARIES even if
        // listed in the manifest (authorize_scope also rejects them first).
        let is_denied = [
            Path::new(raw_path)
                .file_name()
                .and_then(|n| n.to_str())
                .map(strip_deleted_suffix),
            canonical_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(strip_deleted_suffix),
        ]
        .into_iter()
        .flatten()
        .any(|name| DENIED_BINARIES.contains(&name));
        if is_denied {
            continue;
        }

        entries.push(PinnedBinaryDigest {
            canonical_path,
            sha256,
        });
    }

    if parsed_entries == 0 {
        return Err(format!(
            "pin manifest {} contains no entries",
            manifest_path.display()
        ));
    }

    Ok(entries)
}

fn hash_regular_file_nofollow(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target is not a regular file",
        ));
    }
    sha256_reader(&mut file)
}

/// Strips Linux `" (deleted)"` suffix ONLY when evaluating [`DENIED_BINARIES`]
/// so a denied binary cannot evade the denylist by unlinking itself after launch.
fn strip_deleted_suffix(raw: &str) -> &str {
    raw.strip_suffix(" (deleted)").unwrap_or(raw)
}

fn path_has_deleted_suffix(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().ends_with(b" (deleted)")
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().ends_with(" (deleted)")
    }
}

fn denied_binary_name(peer: &PeerIdentity) -> Option<&'static str> {
    let candidates = [
        peer.exe_name.as_deref(),
        peer.exe_path
            .as_deref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str()),
    ];
    for raw in candidates.into_iter().flatten() {
        let normalized = strip_deleted_suffix(raw);
        if let Some(&denied) = DENIED_BINARIES.iter().find(|&&b| b == normalized) {
            return Some(denied);
        }
    }
    None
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
        .map(ToOwned::to_owned);

    Ok(PeerIdentity {
        uid,
        gid,
        pid,
        exe_path,
        exe_name,
    })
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
