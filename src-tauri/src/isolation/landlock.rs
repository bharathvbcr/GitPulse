// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Native Linux Landlock + seccomp-bpf containment backend and trusted binary
//! discovery / live user-namespace probes for `bwrap` and `pasta`.
//!
//! Design invariants:
//! - Fail-closed: if Landlock cannot exclude a requested `deny_read` secret path
//!   (e.g. `.env` inside an allowed worktree or `~/.ssh` under an allowed root),
//!   launch is refused rather than silently weakening read protection.
//! - `EgressMode::Allowlist` on Linux requires `pasta` + `bwrap` with working
//!   unprivileged user namespaces (or a Tier 2 OCI container runtime); Landlock
//!   alone cannot isolate TCP egress to a localhost proxy port and fails closed.
//! - Under `EgressMode::DenyAll`, a classic BPF seccomp filter denies all
//!   `socket(2)` calls (`AF_UNIX`, `AF_INET`, `AF_INET6`, etc.) and `io_uring_*`
//!   with `EACCES` on the native architecture.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::time::Duration;

/// Hidden subcommand dispatched early in `waylode-hook` before hook deadlines
/// or signal handlers are installed.
pub const SANDBOX_EXEC_SUBCOMMAND: &str = "sandbox-exec";

/// Error returned when Landlock would have to contain a command running as root
/// (real, effective, or saved UID 0). Matches Manvi's `ErrLandlockAsRoot`:
/// Landlock restricts neither changing a file's mode (`chmod`) nor signalling
/// another process, and root owns the host's system files and processes.
pub const ERR_LANDLOCK_AS_ROOT: &str = "Fail-closed: refusing linux landlock as root: the command could still change the mode of root's files outside the workspace and signal root's processes; run as an ordinary user, or install or allow bubblewrap";

/// Returns `true` when any of the real, effective, or saved UIDs is 0 (root).
pub fn is_root_uids(real: u32, effective: u32, saved: u32) -> bool {
    real == 0 || effective == 0 || saved == 0
}

/// Reports whether a command this process starts would run as root or could
/// regain root (real, effective, or saved UID is 0), matching Manvi's
/// `runsAsRoot` check in `manvi/sandbox/landlock_linux.go`.
pub fn process_runs_as_root() -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut ruid: libc::uid_t = 0;
        let mut euid: libc::uid_t = 0;
        let mut suid: libc::uid_t = 0;
        // SAFETY: `getresuid` writes to three valid local `uid_t` pointers.
        let rc = unsafe { libc::getresuid(&mut ruid, &mut euid, &mut suid) };
        if rc != 0 {
            // Fail closed: if UIDs cannot be queried, treat the process as root.
            return true;
        }
        is_root_uids(ruid, euid, suid)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Refuses Landlock containment when `running_as_root` is `true`.
pub fn check_landlock_not_root(running_as_root: bool) -> Result<(), String> {
    if running_as_root {
        Err(ERR_LANDLOCK_AS_ROOT.to_owned())
    } else {
        Ok(())
    }
}

/// Fixed, system-owned directories searched in order when locating Linux
/// containment binaries (`bwrap`, `pasta`) without trusting mutable `PATH`.
/// Includes `/run/current-system/sw/bin` and `/run/wrappers/bin` for NixOS.
pub const TRUSTED_LINUX_BIN_DIRS: &[&str] = &[
    "/usr/bin",
    "/bin",
    "/usr/local/bin",
    "/run/current-system/sw/bin",
    "/run/wrappers/bin",
];

/// Standard read-only system trees allowed under Landlock so compilers, shells,
/// and dynamic libraries can execute. Neither `/` nor `$HOME` is ever added
/// here, keeping `~/.ssh`, `~/.aws`, `~/.gnupg`, etc. denied by default.
pub const DEFAULT_LANDLOCK_RO_ROOTS: &[&str] = &[
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/etc",
    "/nix",
    "/run/current-system",
    "/opt",
    "/proc",
    "/sys",
    "/dev/null",
    "/dev/zero",
    "/dev/urandom",
    "/dev/random",
    "/dev/tty",
    "/dev/pts",
    "/dev/fd",
];

/// Serializable policy handed to the `waylode-hook sandbox-exec` pre-exec
/// launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandlockSeccompPolicy {
    pub read_only_paths: Vec<String>,
    pub read_write_paths: Vec<String>,
    pub deny_all_sockets: bool,
    pub min_abi: u32,
}

/// Checks whether `path` is an executable regular file that is NOT group- or
/// world-writable (`mode & 0o022 == 0`).
pub fn is_trusted_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        meta.is_file() && (mode & 0o111 != 0) && (mode & 0o022 == 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// Checks whether `dir` is an existing directory that is NOT group- or
/// world-writable (`mode & 0o022 == 0`).
pub fn is_trusted_non_writable_dir(dir: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_dir() && (meta.permissions().mode() & 0o022 == 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_dir()
    }
}

/// Locates `name` inside [`TRUSTED_LINUX_BIN_DIRS`], refusing group/world-writable
/// directories or binaries.
pub fn find_trusted_linux_binary(name: &str) -> Option<PathBuf> {
    find_trusted_linux_binary_in(name, TRUSTED_LINUX_BIN_DIRS)
}

/// Deterministic helper searching `dirs` for a trusted executable named `name`.
pub fn find_trusted_linux_binary_in(name: &str, dirs: &[&str]) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return None;
    }
    for dir in dirs {
        let dir_path = Path::new(dir);
        if !dir_path.is_absolute() || !is_trusted_non_writable_dir(dir_path) {
            continue;
        }
        let candidate = dir_path.join(name);
        if is_trusted_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Probes the Linux kernel's Landlock ABI version (`Some(v)` for `v >= 1`, or
/// `None` when Landlock is disabled or on non-Linux hosts).
pub fn probe_landlock_abi() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let lsm = std::fs::read_to_string("/sys/kernel/security/lsm").ok()?;
        if !lsm.split(',').any(|entry| entry.trim() == "landlock") {
            return None;
        }
        const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;
        // SAFETY: Passing null attr, size 0, and VERSION flag is the documented
        // read-only kernel ABI probe for Landlock and mutates no process state.
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<libc::c_void>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        if abi > 0 {
            u32::try_from(abi).ok()
        } else {
            None
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Builds the unprivileged `pasta` flags that isolate the child's network
/// namespace and forward only loopback TCP `proxy_port` to the host egress proxy.
pub fn build_pasta_args(proxy_port: u16) -> Vec<String> {
    let port_arg = if proxy_port > 0 {
        proxy_port.to_string()
    } else {
        "none".to_owned()
    };
    vec![
        "--quiet".to_owned(),
        "--foreground".to_owned(),
        "-4".to_owned(),
        "--no-udp".to_owned(),
        "--no-icmp".to_owned(),
        "--no-dhcp".to_owned(),
        "--no-ndp".to_owned(),
        "--no-dhcpv6".to_owned(),
        "--no-ra".to_owned(),
        "--no-map-gw".to_owned(),
        "-t".to_owned(),
        "none".to_owned(),
        "-u".to_owned(),
        "none".to_owned(),
        "-U".to_owned(),
        "none".to_owned(),
        "-T".to_owned(),
        port_arg,
    ]
}

/// Runs a bounded live user-namespace probe for `bwrap` so hosts where Ubuntu
/// 24.04 AppArmor or container runtimes block `CLONE_NEWUSER` fail the probe
/// cleanly instead of crashing at agent launch.
#[cfg(target_os = "linux")]
pub fn probe_bwrap_live(bwrap_path: &Path) -> Result<(), String> {
    let program = bwrap_path.to_string_lossy();
    let out = crate::engine::process::capture_command(
        &program,
        &[
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--",
            "true",
        ],
        None,
        Duration::from_secs(10),
        &[("PATH", "/usr/bin:/bin:/run/current-system/sw/bin")],
    )
    .map_err(|e| format!("bwrap live probe failed to spawn: {}", e.message()))?;
    if out.success {
        Ok(())
    } else {
        let detail = out.stderr_text();
        let detail = detail.trim();
        if detail.is_empty() {
            Err(format!(
                "bwrap live probe exited with status {:?}",
                out.status_code
            ))
        } else {
            Err(format!("bwrap live probe failed: {detail}"))
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn probe_bwrap_live(_bwrap_path: &Path) -> Result<(), String> {
    Err("bwrap is only supported on Linux".to_owned())
}

/// Runs a bounded live network-namespace probe for `pasta`.
#[cfg(target_os = "linux")]
pub fn probe_pasta_live(pasta_path: &Path) -> Result<(), String> {
    let program = pasta_path.to_string_lossy();
    let mut args = build_pasta_args(0);
    args.push("--".to_owned());
    args.push("true".to_owned());
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = crate::engine::process::capture_command(
        &program,
        &arg_refs,
        None,
        Duration::from_secs(10),
        &[("PATH", "/usr/bin:/bin:/run/current-system/sw/bin")],
    )
    .map_err(|e| format!("pasta live probe failed to spawn: {}", e.message()))?;
    if out.success {
        Ok(())
    } else {
        let detail = out.stderr_text();
        let detail = detail.trim();
        if detail.is_empty() {
            Err(format!(
                "pasta live probe exited with status {:?}",
                out.status_code
            ))
        } else {
            Err(format!("pasta live probe failed: {detail}"))
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn probe_pasta_live(_pasta_path: &Path) -> Result<(), String> {
    Err("pasta is only supported on Linux".to_owned())
}

/// Resolves the path to the native Landlock pre-exec helper (`waylode-hook`
/// beside the current executable, falling back to `std::env::current_exe()`).
pub fn resolve_landlock_helper_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| {
        format!("Fail-closed: cannot resolve current executable for Landlock helper: {e}")
    })?;
    if let Some(parent) = exe.parent() {
        let hook = parent.join("waylode-hook");
        if hook.is_file() {
            return Ok(hook);
        }
    }
    Ok(exe)
}

fn normalize_for_overlap(path: &Path) -> PathBuf {
    crate::isolation::os_sandbox::canonicalize_for_sandbox(path)
}

/// Strict fail-closed validation (Requirement 6): verifies that no denied read
/// path (such as `.env` inside the worktree or `~/.ssh` under an allowed home
/// directory) is equal to or nested beneath any Landlock-allowed root.
pub fn validate_landlock_no_secret_overlap(
    allowed_roots: &[PathBuf],
    denied_paths: &[PathBuf],
) -> Result<(), String> {
    let norm_allowed: Vec<PathBuf> = allowed_roots
        .iter()
        .map(|p| normalize_for_overlap(p))
        .collect();
    for denied in denied_paths {
        if denied.as_os_str().is_empty() {
            continue;
        }
        let norm_denied = normalize_for_overlap(denied);
        for allowed in &norm_allowed {
            if norm_denied == *allowed || norm_denied.starts_with(allowed) {
                return Err(format!(
                    "Fail-closed: Landlock cannot exclude denied secret path '{}' inside allowed root '{}'; use bwrap or a Tier 2 container for mount-namespace masking",
                    norm_denied.display(),
                    allowed.display()
                ));
            }
        }
    }
    Ok(())
}

/// Builds and validates a [`LandlockSeccompPolicy`] from explicit writable
/// paths, optional extra read-only paths, and mandatory denied-read paths.
pub fn build_landlock_policy_for_paths(
    read_write: &[PathBuf],
    extra_read_only: &[PathBuf],
    denied_read: &[PathBuf],
    deny_all_sockets: bool,
) -> Result<LandlockSeccompPolicy, String> {
    let mut ro_set = BTreeSet::new();
    let mut rw_set = BTreeSet::new();

    for sys in DEFAULT_LANDLOCK_RO_ROOTS {
        let p = Path::new(sys);
        if p.exists() {
            ro_set.insert(normalize_for_overlap(p));
        }
    }
    for extra in extra_read_only {
        if extra.as_os_str().is_empty() {
            continue;
        }
        let norm = normalize_for_overlap(extra);
        if norm == Path::new("/") {
            return Err(
                "Fail-closed: refusing to allow '/' in Landlock read-only roots".to_owned(),
            );
        }
        ro_set.insert(norm);
    }
    for w in read_write {
        if w.as_os_str().is_empty() {
            continue;
        }
        let norm = normalize_for_overlap(w);
        if norm == Path::new("/") {
            return Err("Fail-closed: refusing to allow '/' in Landlock writable roots".to_owned());
        }
        rw_set.insert(norm);
    }
    for dev_rw in ["/dev/null", "/dev/tty"] {
        let p = Path::new(dev_rw);
        if p.exists() {
            rw_set.insert(normalize_for_overlap(p));
        }
    }

    let all_allowed: Vec<PathBuf> = ro_set.iter().chain(rw_set.iter()).cloned().collect();
    validate_landlock_no_secret_overlap(&all_allowed, denied_read)?;

    Ok(LandlockSeccompPolicy {
        read_only_paths: ro_set
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        read_write_paths: rw_set
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        deny_all_sockets,
        min_abi: 1,
    })
}

/// Builds a classic BPF seccomp filter (serialized as little-endian
/// `struct sock_filter` instructions) that denies ALL `socket(2)` calls
/// (`AF_UNIX`, `AF_INET`, `AF_INET6`, etc.) and `io_uring_{setup,enter,register}`
/// with `EACCES`, and rejects non-native audit architectures with `EACCES`.
pub fn build_deny_all_sockets_bpf(arch: &str) -> Result<Vec<u8>, String> {
    const BPF_LD: u16 = 0x00;
    const BPF_JMP: u16 = 0x05;
    const BPF_RET: u16 = 0x06;
    const BPF_W: u16 = 0x00;
    const BPF_ABS: u16 = 0x20;
    const BPF_JEQ: u16 = 0x10;
    const BPF_K: u16 = 0x00;

    const LD_W: u16 = BPF_LD | BPF_W | BPF_ABS;
    const JEQ_K: u16 = BPF_JMP | BPF_JEQ | BPF_K;
    const RET_K: u16 = BPF_RET | BPF_K;

    const SECCOMP_DATA_OFFSET_NR: u32 = 0;
    const SECCOMP_DATA_OFFSET_ARCH: u32 = 4;
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    const LINUX_EACCES: u32 = 13;
    const DENY_OP: u32 = SECCOMP_RET_ERRNO | LINUX_EACCES;

    const AUDIT_ARCH_X86_64: u32 = 0xc000_003e;
    const AUDIT_ARCH_AARCH64: u32 = 0xc000_00b7;
    const SYS_SOCKET_X86_64: u32 = 41;
    const SYS_SOCKET_AARCH64: u32 = 198;
    const SYS_IO_URING_SETUP: u32 = 425;
    const SYS_IO_URING_ENTER: u32 = 426;
    const SYS_IO_URING_REGISTER: u32 = 427;

    let (audit_arch, sys_socket) = match arch {
        "x86_64" => (AUDIT_ARCH_X86_64, SYS_SOCKET_X86_64),
        "aarch64" => (AUDIT_ARCH_AARCH64, SYS_SOCKET_AARCH64),
        other => {
            return Err(format!(
                "Fail-closed: seccomp socket filter is unsupported on architecture '{other}'"
            ));
        }
    };

    let prog: [(u16, u8, u8, u32); 9] = [
        // [0] A = seccomp_data.arch
        (LD_W, 0, 0, SECCOMP_DATA_OFFSET_ARCH),
        // [1] if A == audit_arch -> [2], else -> [8] (deny)
        (JEQ_K, 0, 6, audit_arch),
        // [2] A = seccomp_data.nr
        (LD_W, 0, 0, SECCOMP_DATA_OFFSET_NR),
        // [3] if A == SYS_IO_URING_SETUP -> [8], else -> [4]
        (JEQ_K, 4, 0, SYS_IO_URING_SETUP),
        // [4] if A == SYS_IO_URING_ENTER -> [8], else -> [5]
        (JEQ_K, 3, 0, SYS_IO_URING_ENTER),
        // [5] if A == SYS_IO_URING_REGISTER -> [8], else -> [6]
        (JEQ_K, 2, 0, SYS_IO_URING_REGISTER),
        // [6] if A == SYS_SOCKET -> [8], else -> [7]
        (JEQ_K, 1, 0, sys_socket),
        // [7] ALLOW
        (RET_K, 0, 0, SECCOMP_RET_ALLOW),
        // [8] ERRNO(EACCES)
        (RET_K, 0, 0, DENY_OP),
    ];

    let mut out = Vec::with_capacity(prog.len() * 8);
    for (code, jt, jf, k) in prog {
        out.extend_from_slice(&code.to_le_bytes());
        out.push(jt);
        out.push(jf);
        out.extend_from_slice(&k.to_le_bytes());
    }
    Ok(out)
}

/// Applies the Landlock filesystem ruleset and (when `policy.deny_all_sockets`
/// is true) the seccomp-bpf socket filter to the current process.
#[cfg(target_os = "linux")]
pub fn apply_landlock_and_seccomp(policy: &LandlockSeccompPolicy) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    const LANDLOCK_ACCESS_FS_EXECUTE: u64 = 1 << 0;
    const LANDLOCK_ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
    const LANDLOCK_ACCESS_FS_READ_FILE: u64 = 1 << 2;
    const LANDLOCK_ACCESS_FS_READ_DIR: u64 = 1 << 3;
    const LANDLOCK_ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
    const LANDLOCK_ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
    const LANDLOCK_ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
    const LANDLOCK_ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
    const LANDLOCK_ACCESS_FS_MAKE_REG: u64 = 1 << 8;
    const LANDLOCK_ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
    const LANDLOCK_ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
    const LANDLOCK_ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
    const LANDLOCK_ACCESS_FS_MAKE_SYM: u64 = 1 << 12;
    const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13;
    const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;
    const LANDLOCK_ACCESS_FS_IOCTL_DEV: u64 = 1 << 15;
    const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

    #[repr(C)]
    struct LandlockRulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C)]
    struct LandlockPathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
        _pad: i32,
    }

    check_landlock_not_root(process_runs_as_root())?;

    let required_abi = policy.min_abi.max(1);
    let abi = probe_landlock_abi().ok_or_else(|| {
        format!("Fail-closed: Linux Landlock LSM unavailable (required ABI >= {required_abi})")
    })?;
    if abi < required_abi {
        return Err(format!(
            "Fail-closed: Linux Landlock ABI v{abi} is below required v{required_abi}"
        ));
    }

    // SAFETY: PR_SET_NO_NEW_PRIVS is required before Landlock and seccomp.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(format!(
            "Fail-closed: prctl(PR_SET_NO_NEW_PRIVS) failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    let read_rights =
        LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_READ_DIR;
    let mut write_rights = LANDLOCK_ACCESS_FS_WRITE_FILE
        | LANDLOCK_ACCESS_FS_REMOVE_DIR
        | LANDLOCK_ACCESS_FS_REMOVE_FILE
        | LANDLOCK_ACCESS_FS_MAKE_CHAR
        | LANDLOCK_ACCESS_FS_MAKE_DIR
        | LANDLOCK_ACCESS_FS_MAKE_REG
        | LANDLOCK_ACCESS_FS_MAKE_SOCK
        | LANDLOCK_ACCESS_FS_MAKE_FIFO
        | LANDLOCK_ACCESS_FS_MAKE_BLOCK
        | LANDLOCK_ACCESS_FS_MAKE_SYM;
    let mut file_mask =
        LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_WRITE_FILE | LANDLOCK_ACCESS_FS_READ_FILE;
    if abi >= 2 {
        write_rights |= LANDLOCK_ACCESS_FS_REFER;
    }
    if abi >= 3 {
        write_rights |= LANDLOCK_ACCESS_FS_TRUNCATE;
        file_mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
    }
    if abi >= 5 {
        write_rights |= LANDLOCK_ACCESS_FS_IOCTL_DEV;
        file_mask |= LANDLOCK_ACCESS_FS_IOCTL_DEV;
    }

    let attr = LandlockRulesetAttr {
        handled_access_fs: read_rights | write_rights,
    };
    // SAFETY: attr is a valid repr(C) struct matching the Linux Landlock ABI.
    let ruleset_fd = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const LandlockRulesetAttr,
            std::mem::size_of::<LandlockRulesetAttr>(),
            0u32,
        )
    };
    if ruleset_fd < 0 {
        return Err(format!(
            "Fail-closed: landlock_create_ruleset failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let ruleset_fd = ruleset_fd as i32;

    let add_path = |path_str: &str, access: u64| -> Result<(), String> {
        let c_path = CString::new(Path::new(path_str).as_os_str().as_bytes())
            .map_err(|_| format!("invalid path with interior NUL: {path_str}"))?;
        // SAFETY: O_PATH | O_CLOEXEC opens a path descriptor without dereferencing I/O.
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
        if fd < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENOENT) {
                return Ok(());
            }
            return Err(format!("open '{path_str}' for Landlock failed: {err}"));
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let fstat_rc = unsafe { libc::fstat(fd, &mut st) };
        if fstat_rc != 0 {
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            return Err(format!("fstat '{path_str}' for Landlock failed: {err}"));
        }
        let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let effective = if is_dir { access } else { access & file_mask };
        if effective == 0 {
            unsafe { libc::close(fd) };
            return Ok(());
        }
        let rule = LandlockPathBeneathAttr {
            allowed_access: effective,
            parent_fd: fd,
            _pad: 0,
        };
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_add_rule,
                ruleset_fd,
                LANDLOCK_RULE_PATH_BENEATH,
                &rule as *const LandlockPathBeneathAttr,
                0u32,
            )
        };
        unsafe { libc::close(fd) };
        if rc != 0 {
            return Err(format!(
                "landlock_add_rule('{path_str}') failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        Ok(())
    };

    for p in &policy.read_only_paths {
        if let Err(e) = add_path(p, read_rights) {
            unsafe { libc::close(ruleset_fd) };
            return Err(e);
        }
    }
    for p in &policy.read_write_paths {
        if let Err(e) = add_path(p, read_rights | write_rights) {
            unsafe { libc::close(ruleset_fd) };
            return Err(e);
        }
    }

    let restrict_rc = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) };
    unsafe { libc::close(ruleset_fd) };
    if restrict_rc != 0 {
        return Err(format!(
            "Fail-closed: landlock_restrict_self failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    if policy.deny_all_sockets {
        apply_deny_all_sockets_seccomp()?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn apply_deny_all_sockets_seccomp() -> Result<(), String> {
    let bpf = build_deny_all_sockets_bpf(std::env::consts::ARCH)?;
    if bpf.is_empty() || bpf.len() % 8 != 0 {
        return Err("Fail-closed: invalid seccomp BPF bytecode length".to_owned());
    }
    // SAFETY: PR_SET_NO_NEW_PRIVS is idempotent and required for unprivileged seccomp.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(format!(
            "Fail-closed: prctl(PR_SET_NO_NEW_PRIVS) failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    #[repr(C)]
    struct SockFprog {
        len: u16,
        filter: *const u8,
    }
    let prog = SockFprog {
        len: (bpf.len() / 8) as u16,
        filter: bpf.as_ptr(),
    };
    const SECCOMP_SET_MODE_FILTER: libc::c_uint = 1;
    const SECCOMP_FILTER_FLAG_TSYNC: libc::c_uint = 1;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_TSYNC,
            &prog as *const SockFprog,
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOSYS) {
            let pr_rc = unsafe {
                libc::prctl(
                    libc::PR_SET_SECCOMP,
                    libc::SECCOMP_MODE_FILTER,
                    &prog as *const SockFprog,
                )
            };
            if pr_rc != 0 {
                return Err(format!(
                    "Fail-closed: prctl(PR_SET_SECCOMP) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
        } else {
            return Err(format!(
                "Fail-closed: seccomp(SECCOMP_SET_MODE_FILTER) failed: {err}"
            ));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn apply_landlock_and_seccomp(_policy: &LandlockSeccompPolicy) -> Result<(), String> {
    Err("Fail-closed: Landlock + seccomp containment is only supported on Linux".to_owned())
}

/// Early dispatch hook for `waylode-hook sandbox-exec --policy-json <json> -- <program> [args...]`.
/// Returns `None` when the current invocation is not `sandbox-exec`.
#[cfg(unix)]
pub fn maybe_run_sandbox_exec() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(SANDBOX_EXEC_SUBCOMMAND) {
        return None;
    }
    let rest: Vec<String> = args.collect();
    if rest.len() < 4 || rest[0] != "--policy-json" || rest[2] != "--" {
        eprintln!(
            "waylode sandbox-exec: usage: sandbox-exec --policy-json <json> -- <program> [args...]"
        );
        return Some(2);
    }
    let policy: LandlockSeccompPolicy = match serde_json::from_str(&rest[1]) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("waylode sandbox-exec: invalid policy JSON: {e}");
            return Some(2);
        }
    };
    if let Err(e) = apply_landlock_and_seccomp(&policy) {
        eprintln!("waylode sandbox-exec: {e}");
        return Some(126);
    }
    let target = &rest[3];
    let target_args = &rest[3..];
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        let Ok(c_prog) = CString::new(target.as_str()) else {
            eprintln!("waylode sandbox-exec: target program contains NUL byte");
            return Some(126);
        };
        let mut c_args: Vec<CString> = Vec::with_capacity(target_args.len());
        for a in target_args {
            let Ok(ca) = CString::new(a.as_str()) else {
                eprintln!("waylode sandbox-exec: argument contains NUL byte");
                return Some(126);
            };
            c_args.push(ca);
        }
        let mut ptrs: Vec<*const libc::c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(std::ptr::null());
        // SAFETY: c_prog and ptrs remain valid across execvp; on success execvp does not return.
        unsafe {
            libc::execvp(c_prog.as_ptr(), ptrs.as_ptr());
        }
        eprintln!(
            "waylode sandbox-exec: execvp('{target}') failed: {}",
            std::io::Error::last_os_error()
        );
        Some(127)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (target, target_args);
        eprintln!("waylode sandbox-exec: only supported on Linux");
        Some(126)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn trusted_linux_binary_discovery_prefers_non_writable_dirs_and_rejects_writable() {
        use std::os::unix::fs::PermissionsExt;

        let base = tempfile::tempdir().unwrap();
        let nix_dir = base.path().join("sw-bin");
        std::fs::create_dir_all(&nix_dir).unwrap();
        std::fs::set_permissions(&nix_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let bwrap = nix_dir.join("bwrap");
        std::fs::write(&bwrap, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();

        let missing_dir = base.path().join("missing");
        let found = find_trusted_linux_binary_in(
            "bwrap",
            &[missing_dir.to_str().unwrap(), nix_dir.to_str().unwrap()],
        );
        assert_eq!(found, Some(bwrap));

        // Group/world-writable directory must be rejected.
        let bad_dir = base.path().join("writable-bin");
        std::fs::create_dir_all(&bad_dir).unwrap();
        std::fs::set_permissions(&bad_dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let bad_bin = bad_dir.join("pasta");
        std::fs::write(&bad_bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bad_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            find_trusted_linux_binary_in("pasta", &[bad_dir.to_str().unwrap()]),
            None
        );

        // Group/world-writable binary inside a safe dir must also be rejected.
        let writable_bin = nix_dir.join("pasta");
        std::fs::write(&writable_bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&writable_bin, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(
            find_trusted_linux_binary_in("pasta", &[nix_dir.to_str().unwrap()]),
            None
        );
    }

    #[test]
    fn landlock_policy_fails_closed_when_secret_file_overlaps_allowed_root() {
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("repo");
        let home = base.path().join("home");
        let ssh = home.join(".ssh");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ssh).unwrap();
        let env_file = repo.join(".env");
        std::fs::write(&env_file, "SECRET=1\n").unwrap();

        // Clean worktree with ~/.ssh outside repo succeeds.
        let ok = build_landlock_policy_for_paths(
            std::slice::from_ref(&repo),
            &[],
            std::slice::from_ref(&ssh),
            true,
        )
        .expect("clean worktree should succeed");
        assert!(ok.deny_all_sockets);
        assert!(!ok.read_write_paths.iter().any(|p| p.contains(".ssh")));

        // .env inside worktree cannot be excluded by Landlock -> fail closed.
        let err =
            build_landlock_policy_for_paths(std::slice::from_ref(&repo), &[], &[env_file], true)
                .expect_err(".env inside worktree must fail closed");
        assert!(err.contains("Fail-closed"), "{err}");

        // Home directory as worktree exposes ~/.ssh -> fail closed.
        let err_home = build_landlock_policy_for_paths(&[home], &[], &[ssh], true)
            .expect_err("home dir exposing ~/.ssh must fail closed");
        assert!(err_home.contains("Fail-closed"), "{err_home}");
    }

    #[test]
    fn deny_all_sockets_bpf_blocks_unix_inet_and_io_uring() {
        fn eval(raw: &[u8], arch: u32, nr: u32) -> u32 {
            let mut pc = 0usize;
            let mut acc = 0u32;
            while pc * 8 + 8 <= raw.len() {
                let off = pc * 8;
                let code = u16::from_le_bytes([raw[off], raw[off + 1]]);
                let jt = raw[off + 2];
                let jf = raw[off + 3];
                let k =
                    u32::from_le_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
                match code {
                    0x20 => {
                        acc = if k == 4 { arch } else { nr };
                        pc += 1;
                    }
                    0x15 => {
                        pc += 1 + if acc == k { jt as usize } else { jf as usize };
                    }
                    0x06 => return k,
                    _ => return 0,
                }
            }
            0
        }

        const EACCES_RET: u32 = 0x0005_0000 | 13;
        const ALLOW_RET: u32 = 0x7fff_0000;

        for (arch, audit_arch, sys_socket) in [
            ("x86_64", 0xc000_003eu32, 41u32),
            ("aarch64", 0xc000_00b7u32, 198u32),
        ] {
            let bpf = build_deny_all_sockets_bpf(arch).expect("bpf");
            assert_eq!(eval(&bpf, audit_arch, sys_socket), EACCES_RET);
            assert_eq!(eval(&bpf, audit_arch, 425), EACCES_RET);
            assert_eq!(eval(&bpf, audit_arch, 426), EACCES_RET);
            assert_eq!(eval(&bpf, audit_arch, 427), EACCES_RET);
            assert_eq!(eval(&bpf, 0x4000_0003, 0), EACCES_RET);
            assert_eq!(eval(&bpf, audit_arch, 0), ALLOW_RET);
        }
        assert!(build_deny_all_sockets_bpf("riscv64").is_err());
    }

    #[test]
    fn landlock_refuses_real_effective_or_saved_uid_zero() {
        assert!(is_root_uids(0, 1000, 1000));
        assert!(is_root_uids(1000, 0, 1000));
        assert!(is_root_uids(1000, 1000, 0));
        assert!(is_root_uids(0, 0, 0));
        assert!(!is_root_uids(1000, 1000, 1000));

        let err = check_landlock_not_root(true).expect_err("UID 0 must fail closed under Landlock");
        assert_eq!(err, ERR_LANDLOCK_AS_ROOT);
        assert!(err.contains("refusing linux landlock as root"), "{err}");
        assert!(err.contains("ordinary user"), "{err}");
        assert!(err.contains("bubblewrap"), "{err}");

        check_landlock_not_root(false).expect("non-root UIDs must be permitted under Landlock");
    }
}
