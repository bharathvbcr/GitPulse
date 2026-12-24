// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opt-in OS kernel sandboxing for child processes.
//!
//! - **macOS:** Generates a strict Seatbelt SBPL profile executed via
//!   `/usr/bin/sandbox-exec -f <profile>` confining filesystem writes to the
//!   worktree root, shared `.git` directory, designated build target/cache
//!   directories, and `/tmp`, while denying reads and writes to `~/.ssh`,
//!   `~/.aws`, `~/.gnupg`, `~/.kube`, and `~/Library/Keychains`.
//! - **Linux:** Generates `bwrap` (`bubblewrap`) arguments with read-only
//!   system binds, writable worktree / `.git` / target / `/tmp` binds, and
//!   unmapped (plus masked if nested) sensitive credential directories.
//! - **Other platforms:** Fails closed via [`probe_sandbox_support`].

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

#[cfg(target_os = "macos")]
const SEATBELT_EXECUTABLE: &str = "/usr/bin/sandbox-exec";

static PROFILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// OS sandbox backend supported on the current host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxBackend {
    Seatbelt,
    Bubblewrap,
    Unsupported,
}

impl SandboxBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Seatbelt => "seatbelt",
            Self::Bubblewrap => "bubblewrap",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Result of [`probe_sandbox_support`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSupport {
    pub available: bool,
    pub backend: SandboxBackend,
    pub executable: Option<String>,
    pub detail: String,
}

/// Configuration for confining a child process inside a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxConfig {
    pub worktree_root: PathBuf,
    pub git_dir: Option<PathBuf>,
    pub writable_dirs: Vec<PathBuf>,
    pub denied_paths: Vec<PathBuf>,
    pub allow_tmp: bool,
    pub home_dir: Option<PathBuf>,
}

impl SandboxConfig {
    /// Creates a sandbox config rooted at `worktree_root` with `/tmp` allowed
    /// and the current user's sensitive credential directories denied.
    pub fn new(worktree_root: impl Into<PathBuf>) -> Self {
        Self {
            worktree_root: worktree_root.into(),
            git_dir: None,
            writable_dirs: Vec::new(),
            denied_paths: Vec::new(),
            allow_tmp: true,
            home_dir: current_home_dir(),
        }
    }
}

/// Temporary Seatbelt profile file cleaned up on drop.
pub struct SandboxedProfileGuard {
    path: PathBuf,
}

impl SandboxedProfileGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SandboxedProfileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

const LIVE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const LIVE_PROBE_MAX_OUTPUT_BYTES: usize = 4096;
/// The only `PATH` a live launcher probe sees.
const LIVE_PROBE_PATH: &str = "/usr/bin:/bin";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LiveProbeKind {
    Bwrap,
    Pasta,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BinaryMetadataFingerprint {
    len: u64,
    mtime_secs: i64,
    mtime_nanos: u32,
    #[cfg(unix)]
    mode: u32,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    dev: u64,
}

fn binary_metadata_fingerprint(path: &Path) -> Result<BinaryMetadataFingerprint, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("failed to stat sandbox binary '{}': {e}", path.display()))?;
    let (mtime_secs, mtime_nanos) = match meta.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (
                i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                d.subsec_nanos(),
            ),
            Err(_) => (0, 0),
        },
        Err(_) => (0, 0),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Ok(BinaryMetadataFingerprint {
            len: meta.len(),
            mtime_secs,
            mtime_nanos,
            mode: meta.mode(),
            ino: meta.ino(),
            dev: meta.dev(),
        })
    }
    #[cfg(not(unix))]
    {
        Ok(BinaryMetadataFingerprint {
            len: meta.len(),
            mtime_secs,
            mtime_nanos,
        })
    }
}

type ProbeCacheMap =
    HashMap<(LiveProbeKind, PathBuf, BinaryMetadataFingerprint), Result<(), String>>;

static LIVE_PROBE_CACHE: OnceLock<Mutex<ProbeCacheMap>> = OnceLock::new();

fn probe_cache() -> &'static Mutex<ProbeCacheMap> {
    LIVE_PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn format_linux_probe_failure(launcher: &str, path: &Path, detail: &str) -> String {
    let trimmed = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = trimmed.to_ascii_lowercase();
    let needs_apparmor_hint = lower.contains("uid map")
        || lower.contains("permission denied")
        || lower.contains("operation not permitted")
        || lower.contains("creating new namespace failed")
        || lower.contains("no permissions to creating new namespace")
        || lower.contains("apparmor");
    let base = if trimmed.is_empty() {
        format!("Linux {launcher} live probe failed for {}", path.display())
    } else {
        format!(
            "Linux {launcher} live probe failed for {}: {trimmed}",
            path.display()
        )
    };
    if needs_apparmor_hint {
        format!(
            "{base}. Remediation: on Ubuntu 24.04+, AppArmor restricts unprivileged user namespaces; \
             install an AppArmor profile for {launcher}, run `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`, \
             or enable unprivileged user namespaces in your container runtime."
        )
    } else {
        base
    }
}

/// Why a live launcher probe did not pass.
#[derive(Debug)]
struct LauncherProbeError {
    message: String,
    /// The spawn gate deferred the probe (host under load, or no process slot
    /// in time): it says nothing about the launcher, so it must not be cached
    /// as the launcher's verdict.
    transient: bool,
}

/// A launcher probe that could not run, or ran out of time. The gate's
/// deferral is recognised by the kind it is typed with, not by its words:
/// the label in that text is the launcher's absolute path, which the
/// text matcher `is_deferred_under_load` deliberately refuses as a label.
fn launcher_spawn_failure(
    launcher: &str,
    path: &Path,
    err: &crate::ipc_error::CommandError,
) -> LauncherProbeError {
    let message = err.message();
    LauncherProbeError {
        transient: err.origin() == Some(crate::ipc_error::IpcErrorKind::DeferredUnderLoad)
            || crate::engine::process::is_slot_wait_timeout(message),
        message: format_linux_probe_failure(launcher, path, message),
    }
}

/// Runs `path args...` once through the gated seam
/// ([`crate::engine::process::capture_command_scrubbed`]): a hard timeout, both
/// pipes drained while the child runs (a launcher that floods stdout cannot
/// wedge on a full pipe), and the spawn budget and inheritance lock every
/// production child takes. The child gets the scrubbed allowlist environment
/// (home, user, temp, locale, proxy and CA variables, plus the git pins every
/// capture sets) with `PATH` pinned to the system directories, so the user's
/// shell profile and credential variables never reach the probe.
fn run_bounded_launcher_probe(
    launcher: &str,
    path: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<(), LauncherProbeError> {
    let program = path.to_string_lossy();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = crate::engine::process::capture_command_scrubbed(
        &program,
        &arg_refs,
        None,
        timeout,
        &[],
        Some(std::ffi::OsStr::new(LIVE_PROBE_PATH)),
        None,
        crate::engine::process::PathSource::Explicit,
        &[],
    )
    .map_err(|e| launcher_spawn_failure(launcher, path, &e))?;
    if out.success {
        return Ok(());
    }
    let mut combined = out.stderr;
    combined.truncate(LIVE_PROBE_MAX_OUTPUT_BYTES);
    let rem = LIVE_PROBE_MAX_OUTPUT_BYTES - combined.len();
    combined.extend_from_slice(&out.stdout[..out.stdout.len().min(rem)]);
    let detail = String::from_utf8_lossy(&combined);
    let fallback = format!("exit status {}", out.status_code);
    let msg = if detail.trim().is_empty() {
        fallback.as_str()
    } else {
        detail.as_ref()
    };
    Err(LauncherProbeError {
        message: format_linux_probe_failure(launcher, path, msg),
        transient: false,
    })
}

/// Runs `probe_fn` once per binary (path plus metadata fingerprint) and
/// remembers its verdict, except a transient failure, which the next caller
/// retries.
fn cached_live_probe<F>(kind: LiveProbeKind, path: &Path, probe_fn: F) -> Result<(), String>
where
    F: FnOnce(&Path) -> Result<(), LauncherProbeError>,
{
    let fp = binary_metadata_fingerprint(path)?;
    let key = (kind, path.to_path_buf(), fp);
    if let Ok(guard) = probe_cache().lock() {
        if let Some(cached) = guard.get(&key) {
            return cached.clone();
        }
    }
    let (result, cacheable) = match probe_fn(path) {
        Ok(()) => (Ok(()), true),
        Err(err) => (Err(err.message), !err.transient),
    };
    if cacheable {
        if let Ok(mut guard) = probe_cache().lock() {
            guard.insert(key, result.clone());
        }
    }
    result
}

/// Runs a bounded live `bwrap` user-namespace probe matching
/// `Manvi/manvi/sandbox/bwrap_linux.go:L24-L42`, caching the result keyed by
/// binary path and metadata fingerprint.
pub fn probe_linux_bwrap_live(path: &Path) -> Result<(), String> {
    cached_live_probe(LiveProbeKind::Bwrap, path, |p| {
        let args = vec![
            "--ro-bind".to_owned(),
            "/".to_owned(),
            "/".to_owned(),
            "--dev".to_owned(),
            "/dev".to_owned(),
            "--proc".to_owned(),
            "/proc".to_owned(),
            "--".to_owned(),
            "true".to_owned(),
        ];
        run_bounded_launcher_probe("bwrap", p, &args, LIVE_PROBE_TIMEOUT)
    })
}

/// Runs a bounded live `pasta` network-namespace probe matching
/// `Manvi/manvi/sandbox/bwrap_linux.go:L35-L42`, caching the result keyed by
/// binary path and metadata fingerprint.
pub fn probe_linux_pasta_live(path: &Path) -> Result<(), String> {
    cached_live_probe(LiveProbeKind::Pasta, path, |p| {
        let mut args = crate::isolation::os_sandbox::build_linux_pasta_args(None);
        args.push("--".to_owned());
        args.push("true".to_owned());
        run_bounded_launcher_probe("pasta", p, &args, LIVE_PROBE_TIMEOUT)
    })
}

/// Probes whether OS kernel sandboxing is available on the current platform.
/// Always fails closed when the platform backend or binary is missing or fails
/// its live user-namespace probe.
pub fn probe_sandbox_support() -> SandboxSupport {
    #[cfg(target_os = "macos")]
    {
        probe_sandbox_support_with("macos", Some(Path::new(SEATBELT_EXECUTABLE)), None)
    }
    #[cfg(target_os = "linux")]
    {
        match crate::isolation::os_sandbox::resolve_linux_bwrap() {
            Ok(bwrap) => probe_sandbox_support_with("linux", None, Some(&bwrap)),
            Err(err) => SandboxSupport {
                available: false,
                backend: SandboxBackend::Bubblewrap,
                executable: None,
                detail: err,
            },
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        probe_sandbox_support_with(std::env::consts::OS, None, None)
    }
}

/// Probes OS sandbox readiness for `egress_mode`, additionally running a live
/// `pasta` network-namespace probe on Linux when `EgressMode::Allowlist` is active.
pub fn probe_sandbox_support_for_egress(
    egress_mode: crate::isolation::policy::EgressMode,
) -> SandboxSupport {
    let base = probe_sandbox_support();
    if !base.available {
        return base;
    }
    #[cfg(target_os = "linux")]
    {
        if egress_mode == crate::isolation::policy::EgressMode::Allowlist {
            return match crate::isolation::os_sandbox::resolve_linux_pasta() {
                Ok(pasta) => match probe_linux_pasta_live(&pasta) {
                    Ok(()) => SandboxSupport {
                        available: true,
                        backend: base.backend,
                        executable: base.executable,
                        detail: format!(
                            "{}; pasta allowlist transport ready via {}",
                            base.detail,
                            pasta.display()
                        ),
                    },
                    Err(err) => SandboxSupport {
                        available: false,
                        backend: SandboxBackend::Bubblewrap,
                        executable: None,
                        detail: err,
                    },
                },
                Err(err) => SandboxSupport {
                    available: false,
                    backend: SandboxBackend::Bubblewrap,
                    executable: None,
                    detail: err,
                },
            };
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = egress_mode;
    base
}

/// Deterministic probe helper parameterized by OS and resolved binary paths.
pub fn probe_sandbox_support_with(
    os: &str,
    seatbelt_path: Option<&Path>,
    bwrap_path: Option<&Path>,
) -> SandboxSupport {
    probe_sandbox_support_with_runner(os, seatbelt_path, bwrap_path, probe_linux_bwrap_live)
}

pub(crate) fn probe_sandbox_support_with_runner<F>(
    os: &str,
    seatbelt_path: Option<&Path>,
    bwrap_path: Option<&Path>,
    live_bwrap_probe: F,
) -> SandboxSupport
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    match os {
        "macos" => match seatbelt_path {
            Some(path) if is_executable_file(path) => SandboxSupport {
                available: true,
                backend: SandboxBackend::Seatbelt,
                executable: Some(path.to_string_lossy().into_owned()),
                detail: format!("macOS Seatbelt available via {}", path.display()),
            },
            Some(path) => SandboxSupport {
                available: false,
                backend: SandboxBackend::Seatbelt,
                executable: None,
                detail: format!(
                    "macOS Seatbelt unavailable: {} is missing or not executable",
                    path.display()
                ),
            },
            None => SandboxSupport {
                available: false,
                backend: SandboxBackend::Seatbelt,
                executable: None,
                detail: "macOS Seatbelt unavailable: sandbox-exec path not configured".into(),
            },
        },
        "linux" => match bwrap_path {
            Some(path) => match crate::isolation::os_sandbox::validate_trusted_binary(path) {
                Ok(_) => match live_bwrap_probe(path) {
                    Ok(()) => SandboxSupport {
                        available: true,
                        backend: SandboxBackend::Bubblewrap,
                        executable: Some(path.to_string_lossy().into_owned()),
                        detail: format!("Linux bubblewrap available via {}", path.display()),
                    },
                    Err(err) => SandboxSupport {
                        available: false,
                        backend: SandboxBackend::Bubblewrap,
                        executable: None,
                        detail: err,
                    },
                },
                Err(err) => SandboxSupport {
                    available: false,
                    backend: SandboxBackend::Bubblewrap,
                    executable: None,
                    detail: format!("Linux bubblewrap unavailable: {err}"),
                },
            },
            None => SandboxSupport {
                available: false,
                backend: SandboxBackend::Bubblewrap,
                executable: None,
                detail:
                    "Linux bubblewrap unavailable: `bwrap` binary not found in trusted directories"
                        .into(),
            },
        },
        other => SandboxSupport {
            available: false,
            backend: SandboxBackend::Unsupported,
            executable: None,
            detail: format!("OS sandbox is unsupported on platform `{other}`"),
        },
    }
}

/// Default sensitive credential directories denied across sandbox profiles.
pub fn default_sensitive_paths(home_dir: Option<&Path>) -> Vec<PathBuf> {
    let Some(home) = home_dir else {
        return Vec::new();
    };
    vec![
        home.join(".ssh"),
        home.join(".aws"),
        home.join(".gnupg"),
        home.join(".kube"),
        home.join("Library").join("Keychains"),
    ]
}

fn validate_path_str(path: &Path) -> Result<String, String> {
    let s = path
        .to_str()
        .ok_or_else(|| format!("non-UTF-8 path cannot be sandboxed: {}", path.display()))?;
    if s.is_empty() {
        return Err("empty path cannot be sandboxed".into());
    }
    if s.contains('\0') || s.contains('\n') || s.contains('\r') {
        return Err(format!(
            "unsafe control characters in sandbox path: {}",
            path.display()
        ));
    }
    if !path.is_absolute() {
        return Err(format!("sandbox path must be absolute: {}", path.display()));
    }
    Ok(s.to_string())
}

fn validate_non_root_writable(path: &Path) -> Result<(), String> {
    let raw = validate_path_str(path)?;
    if raw == "/" {
        return Err("refusing to grant writable sandbox access to filesystem root `/`".into());
    }
    if let Ok(canon) = path.canonicalize() {
        if canon == Path::new("/") {
            return Err("refusing to grant writable sandbox access to filesystem root `/`".into());
        }
    }
    Ok(())
}

fn expand_path_variants(path: &Path) -> Result<Vec<String>, String> {
    let raw = validate_path_str(path)?;
    let mut variants = vec![raw.clone()];
    if let Ok(canon) = path.canonicalize() {
        let canon_str = validate_path_str(&canon)?;
        if canon_str != raw {
            variants.push(canon_str);
        }
    } else {
        // Resolve an existing ancestor so macOS `/var` -> `/private/var` or
        // `/tmp` -> `/private/tmp` works even before the leaf exists.
        let mut tail = Vec::new();
        let mut probe = path.to_path_buf();
        while let Some(name) = probe.file_name().map(std::ffi::OsStr::to_os_string) {
            tail.push(name);
            if !probe.pop() {
                break;
            }
            if let Ok(mut resolved) = probe.canonicalize() {
                for seg in tail.into_iter().rev() {
                    resolved.push(seg);
                }
                let resolved_str = validate_path_str(&resolved)?;
                if resolved_str != raw {
                    variants.push(resolved_str);
                }
                break;
            }
        }
    }
    Ok(variants)
}

/// Escapes a string for use inside an SBPL double-quoted string literal.
pub fn escape_sbpl_string(raw: &str) -> Result<String, String> {
    if raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err("SBPL string cannot contain NUL or newline characters".into());
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Generates a deterministic macOS Seatbelt (`.sb`) profile for `config`.
pub fn build_seatbelt_profile(config: &SandboxConfig) -> Result<String, String> {
    validate_non_root_writable(&config.worktree_root)?;
    if let Some(git_dir) = &config.git_dir {
        validate_non_root_writable(git_dir)?;
    }
    for dir in &config.writable_dirs {
        validate_non_root_writable(dir)?;
    }

    let mut writable = BTreeSet::new();
    for p in expand_path_variants(&config.worktree_root)? {
        writable.insert(p);
    }
    if let Some(git_dir) = &config.git_dir {
        for p in expand_path_variants(git_dir)? {
            writable.insert(p);
        }
    }
    for dir in &config.writable_dirs {
        for p in expand_path_variants(dir)? {
            writable.insert(p);
        }
    }
    if config.allow_tmp {
        writable.insert("/tmp".to_string());
        writable.insert("/private/tmp".to_string());
    }

    let mut denied = BTreeSet::new();
    for p in default_sensitive_paths(config.home_dir.as_deref()) {
        for variant in expand_path_variants(&p)? {
            denied.insert(variant);
        }
    }
    for p in &config.denied_paths {
        for variant in expand_path_variants(p)? {
            denied.insert(variant);
        }
    }

    let mut sbpl =
        String::from("(version 1)\n(allow default)\n(deny file-write*)\n(allow file-write*\n");
    for path in &writable {
        let escaped = escape_sbpl_string(path)?;
        sbpl.push_str(&format!("  (subpath \"{escaped}\")\n"));
    }
    sbpl.push_str("  (literal \"/dev/null\")\n");
    sbpl.push_str("  (literal \"/dev/zero\")\n");
    sbpl.push_str("  (literal \"/dev/tty\")\n");
    sbpl.push_str("  (literal \"/dev/dtracehelper\"))\n");

    if !denied.is_empty() {
        sbpl.push_str("(deny file-read* file-write*\n");
        for path in &denied {
            let escaped = escape_sbpl_string(path)?;
            sbpl.push_str(&format!("  (subpath \"{escaped}\")\n"));
        }
        sbpl.push_str(")\n");
    }

    Ok(sbpl)
}

/// Generates deterministic `bwrap` (`bubblewrap`) CLI arguments for Linux.
///
/// Read-only binds cover system directories (`/usr`, `/bin`, `/sbin`, `/lib`,
/// `/lib64`, `/etc`, `/opt`, `/nix`), leaving `$HOME` and sensitive credential
/// directories (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.kube`) unmapped. Any
/// explicitly denied paths that fall inside a writable bind are masked with
/// `--tmpfs` / `/dev/null`.
pub fn build_bwrap_args(
    config: &SandboxConfig,
    program: &str,
    args: &[String],
) -> Result<Vec<String>, String> {
    if program.trim().is_empty() || program.contains('\0') {
        return Err("invalid program for bwrap sandbox".into());
    }
    validate_non_root_writable(&config.worktree_root)?;
    if let Some(git_dir) = &config.git_dir {
        validate_non_root_writable(git_dir)?;
    }
    for dir in &config.writable_dirs {
        validate_non_root_writable(dir)?;
    }

    let mut bwrap = Vec::new();
    for sys_dir in [
        "/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/opt", "/nix",
    ] {
        bwrap.push("--ro-bind-try".to_string());
        bwrap.push(sys_dir.to_string());
        bwrap.push(sys_dir.to_string());
    }
    bwrap.extend([
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
    ]);
    if config.allow_tmp {
        bwrap.extend(["--tmpfs".to_string(), "/tmp".to_string()]);
    }

    let mut writable = BTreeSet::new();
    writable.insert(validate_path_str(&config.worktree_root)?);
    if let Some(git_dir) = &config.git_dir {
        writable.insert(validate_path_str(git_dir)?);
    }
    for dir in &config.writable_dirs {
        writable.insert(validate_path_str(dir)?);
    }
    for dir in &writable {
        bwrap.push("--bind".to_string());
        bwrap.push(dir.clone());
        bwrap.push(dir.clone());
    }

    // Sensitive credential dirs are normally outside `writable` and therefore
    // completely unmapped; if any denied path sits inside a bound writable
    // directory, mask it explicitly after the binds.
    let mut all_denied = default_sensitive_paths(config.home_dir.as_deref());
    all_denied.extend(config.denied_paths.iter().cloned());
    let mut masked = BTreeSet::new();
    for denied in all_denied {
        let denied_str = validate_path_str(&denied)?;
        let inside_writable = writable
            .iter()
            .any(|w| Path::new(&denied_str).starts_with(Path::new(w)));
        if inside_writable && masked.insert(denied_str.clone()) {
            if denied.is_file() {
                bwrap.extend(["--ro-bind".to_string(), "/dev/null".to_string(), denied_str]);
            } else {
                bwrap.extend(["--tmpfs".to_string(), denied_str]);
            }
        }
    }

    let worktree_str = validate_path_str(&config.worktree_root)?;
    bwrap.extend([
        "--unshare-ipc".to_string(),
        "--unshare-pid".to_string(),
        "--die-with-parent".to_string(),
        "--chdir".to_string(),
        worktree_str,
        "--".to_string(),
        program.to_string(),
    ]);
    bwrap.extend(args.iter().cloned());
    Ok(bwrap)
}

fn write_seatbelt_profile_file(sbpl: &str) -> Result<SandboxedProfileGuard, String> {
    let seq = PROFILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = format!("waylode-sandbox-{}-{seq}.sb", std::process::id());
    let path = std::env::temp_dir().join(file_name);
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("failed to create sandbox profile {}: {e}", path.display()))?;
        file.write_all(sbpl.as_bytes())
            .map_err(|e| format!("failed to write sandbox profile {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, sbpl.as_bytes())
            .map_err(|e| format!("failed to write sandbox profile {}: {e}", path.display()))?;
    }
    Ok(SandboxedProfileGuard { path })
}

/// Wraps `program` + `args` in the host's OS kernel sandbox.
///
/// Fails closed if sandboxing is unsupported or unavailable on the host.
pub fn wrap_command(
    config: &SandboxConfig,
    program: &str,
    args: &[String],
) -> Result<(Command, Option<SandboxedProfileGuard>), String> {
    let support = probe_sandbox_support();
    if !support.available {
        return Err(support.detail);
    }
    match support.backend {
        SandboxBackend::Seatbelt => {
            let exe = support
                .executable
                .ok_or_else(|| "sandbox-exec executable missing".to_string())?;
            let sbpl = build_seatbelt_profile(config)?;
            let guard = write_seatbelt_profile_file(&sbpl)?;
            let profile_arg = guard.path().to_string_lossy().into_owned();
            let mut full_args: Vec<&str> = Vec::with_capacity(args.len() + 3);
            full_args.push("-f");
            full_args.push(&profile_arg);
            full_args.push(program);
            for a in args {
                full_args.push(a.as_str());
            }
            let cmd = crate::engine::process::build_capture_command(
                &exe,
                &full_args,
                Some(&config.worktree_root),
                &[],
                std::env::var_os("PATH").as_deref(),
                config.home_dir.as_deref().map(|p| p.as_os_str()),
            );
            Ok((cmd, Some(guard)))
        }
        SandboxBackend::Bubblewrap => {
            let exe = support
                .executable
                .ok_or_else(|| "bwrap executable missing".to_string())?;
            let bwrap_args = build_bwrap_args(config, program, args)?;
            let arg_refs: Vec<&str> = bwrap_args.iter().map(String::as_str).collect();
            let cmd = crate::engine::process::build_capture_command(
                &exe,
                &arg_refs,
                Some(&config.worktree_root),
                &[],
                std::env::var_os("PATH").as_deref(),
                config.home_dir.as_deref().map(|p| p.as_os_str()),
            );
            Ok((cmd, None))
        }
        SandboxBackend::Unsupported => Err(support.detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The three tests marked `#[cfg(unix)]` build seatbelt and bwrap profiles for
    // POSIX fixture paths (`/workspace/repo`). Both backends are Unix-only:
    // `probe_sandbox_support_with` reports `SandboxBackend::Unsupported` for
    // every other OS (see the `not(any(macos, linux))` arm of
    // `probe_sandbox_support`), so no profile is ever built on Windows, and the
    // builders' `Path::is_absolute` check rightly refuses `/workspace/repo`
    // there.

    /// Writes an executable stand-in for a sandbox launcher.
    #[cfg(unix)]
    fn fake_launcher(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A launcher that fills its stdout pipe before failing is reported at
    /// once, with what it said, instead of wedging on the full pipe until the
    /// probe's timeout (the probe used to read the pipes only after exit), and a
    /// user-namespace refusal still carries the AppArmor remediation.
    #[cfg(unix)]
    #[test]
    fn live_probe_drains_a_flooding_launcher_and_reports_its_failure() {
        let dir = tempfile::tempdir().unwrap();
        // 256 KiB on stdout, several times any pipe buffer, then a failure.
        let flood = fake_launcher(
            dir.path(),
            "bwrap-flood",
            "i=0; while [ $i -lt 4096 ]; do printf '%064d\\n' 0; i=$((i+1)); done; exit 3",
        );
        // One reading of the host's load for both, so the limit stays below the
        // timeout it is told apart from.
        let second = crate::test_support::coverage_relaxed(Duration::from_secs(1));
        let started = std::time::Instant::now();
        let err = run_bounded_launcher_probe("bwrap", &flood, &[], second * 5)
            .expect_err("a launcher that exits 3 fails the probe");
        assert!(!err.transient, "a launcher's own failure is its verdict");
        let err = err.message;
        assert!(
            started.elapsed() < second * 4,
            "the probe waited for its timeout instead of draining: {err}"
        );
        assert!(!err.contains("timed out"), "{err}");
        assert!(err.contains("live probe failed"), "{err}");

        let refused = fake_launcher(
            dir.path(),
            "bwrap-userns",
            "echo 'bwrap: setting up uid map: Permission denied' >&2; exit 1",
        );
        let err = run_bounded_launcher_probe("bwrap", &refused, &[], Duration::from_secs(5))
            .expect_err("a refused user namespace fails the probe")
            .message;
        assert!(err.contains("setting up uid map"), "{err}");
        assert!(err.contains("AppArmor"), "{err}");

        let ok = fake_launcher(dir.path(), "bwrap-ok", "exit 0");
        run_bounded_launcher_probe("bwrap", &ok, &[], Duration::from_secs(5))
            .expect("a launcher that exits 0 passes the probe");
    }

    /// The probe child sees the scrubbed allowlist environment with the
    /// pinned system PATH, not the process's own variables.
    #[cfg(unix)]
    #[test]
    fn live_probe_runs_the_launcher_in_the_scrubbed_environment() {
        assert!(
            std::env::var_os("CARGO_PKG_NAME").is_some(),
            "cargo sets CARGO_PKG_NAME for the test process; the check below needs it"
        );
        let dir = tempfile::tempdir().unwrap();
        let dump = fake_launcher(dir.path(), "bwrap-env", "env >&2; exit 1");
        let err = run_bounded_launcher_probe("bwrap", &dump, &[], Duration::from_secs(5))
            .expect_err("the dumping launcher exits 1")
            .message;
        assert!(err.contains("PATH=/usr/bin:/bin"), "{err}");
        assert!(!err.contains("CARGO_PKG_NAME="), "{err}");
    }

    /// A launcher's verdict is remembered per binary, but a failure the spawn
    /// gate caused (deferred under load) is retried by the next caller rather
    /// than reported as the launcher's verdict until restart.
    #[test]
    fn live_probe_cache_keeps_verdicts_and_retries_transient_failures() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bwrap");
        std::fs::write(&bin, b"stand-in").unwrap();

        let deferred = cached_live_probe(LiveProbeKind::Bwrap, &bin, |_| {
            Err(LauncherProbeError {
                message: "deferred".into(),
                transient: true,
            })
        });
        assert_eq!(deferred, Err("deferred".into()));
        assert_eq!(
            cached_live_probe(LiveProbeKind::Bwrap, &bin, |_| Ok(())),
            Ok(()),
            "a transient failure must not be cached"
        );

        let pasta = dir.path().join("pasta");
        std::fs::write(&pasta, b"stand-in").unwrap();
        let refused = cached_live_probe(LiveProbeKind::Pasta, &pasta, |_| {
            Err(LauncherProbeError {
                message: "refused".into(),
                transient: false,
            })
        });
        assert_eq!(refused, Err("refused".into()));
        assert_eq!(
            cached_live_probe(LiveProbeKind::Pasta, &pasta, |_| Ok(())),
            Err("refused".into()),
            "a launcher's own failure is its cached verdict"
        );
    }

    /// The spawn gate's deferral of a probe is labelled with the launcher's
    /// absolute path, so it must be recognised by its type: matched as text,
    /// the path label would make it look like the launcher's own verdict.
    #[test]
    fn a_gate_deferral_of_a_launcher_probe_is_transient() {
        let bwrap = Path::new("/usr/bin/bwrap");
        let deferred = crate::engine::process::deferred_under_load_error(
            "/usr/bin/bwrap",
            Duration::from_millis(250),
            "background work is shed while memory is under pressure",
        );
        let err = launcher_spawn_failure("bwrap", bwrap, &deferred);
        assert!(err.transient, "{}", err.message);
        assert!(
            err.message.contains("deferred under load"),
            "{}",
            err.message
        );

        let missing = crate::ipc_error::CommandError::plain("No such file or directory");
        assert!(!launcher_spawn_failure("bwrap", bwrap, &missing).transient);
    }

    #[cfg(unix)]
    #[test]
    fn seatbelt_profile_escapes_special_chars_and_denies_sensitive_dirs() {
        let mut cfg = SandboxConfig::new(r#"/tmp/work"tree\dir"#);
        cfg.git_dir = Some(PathBuf::from("/tmp/shared/.git"));
        cfg.writable_dirs = vec![PathBuf::from("/tmp/cargo-target")];
        cfg.home_dir = Some(PathBuf::from("/Users/alice"));

        let sbpl = build_seatbelt_profile(&cfg).expect("valid seatbelt profile");
        assert!(sbpl.contains("(version 1)"));
        assert!(sbpl.contains("(deny file-write*)"));
        assert!(sbpl.contains(r#"(subpath "/tmp/work\"tree\\dir")"#));
        assert!(sbpl.contains(r#"(subpath "/tmp/shared/.git")"#));
        assert!(sbpl.contains(r#"(subpath "/tmp/cargo-target")"#));
        assert!(sbpl.contains(r#"(subpath "/tmp")"#));
        assert!(sbpl.contains(r#"(subpath "/private/tmp")"#));
        for sensitive in [
            "/Users/alice/.ssh",
            "/Users/alice/.aws",
            "/Users/alice/.gnupg",
            "/Users/alice/.kube",
            "/Users/alice/Library/Keychains",
        ] {
            assert!(
                sbpl.contains(&format!("(subpath \"{sensitive}\")")),
                "missing sensitive deny for {sensitive}: {sbpl}"
            );
        }
    }

    #[test]
    fn seatbelt_profile_rejects_root_worktree_and_control_chars() {
        let root_cfg = SandboxConfig::new("/");
        assert!(build_seatbelt_profile(&root_cfg).is_err());

        let nl_cfg = SandboxConfig::new("/tmp/bad\npath");
        assert!(build_seatbelt_profile(&nl_cfg).is_err());

        let rel_cfg = SandboxConfig::new("relative/worktree");
        assert!(build_seatbelt_profile(&rel_cfg).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn bwrap_args_bind_worktree_git_target_and_leave_sensitive_dirs_unmapped() {
        let mut cfg = SandboxConfig::new("/workspace/repo/wt-1");
        cfg.git_dir = Some(PathBuf::from("/workspace/repo/.git"));
        cfg.writable_dirs = vec![PathBuf::from("/workspace/target")];
        cfg.home_dir = Some(PathBuf::from("/home/alice"));

        let args = build_bwrap_args(&cfg, "cargo", &["test".into()]).expect("bwrap args");
        assert!(args
            .windows(3)
            .any(|w| w == ["--ro-bind-try", "/usr", "/usr"]));
        assert!(args.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));
        assert!(args
            .windows(3)
            .any(|w| w == ["--bind", "/workspace/repo/wt-1", "/workspace/repo/wt-1"]));
        assert!(args
            .windows(3)
            .any(|w| w == ["--bind", "/workspace/repo/.git", "/workspace/repo/.git"]));
        assert!(args
            .windows(3)
            .any(|w| w == ["--bind", "/workspace/target", "/workspace/target"]));
        // Home & sensitive dirs must never appear as writable or read-only binds.
        assert!(!args.iter().any(|a| a.contains("/home/alice/.ssh")));
        assert!(!args.iter().any(|a| a.contains("/home/alice/.aws")));
        assert!(!args.iter().any(|a| a.contains("/home/alice/.gnupg")));
        assert!(!args.iter().any(|a| a.contains("/home/alice/.kube")));

        let tail_idx = args.iter().position(|a| a == "--").expect("separator");
        assert_eq!(&args[tail_idx + 1..], ["cargo", "test"]);
    }

    #[cfg(unix)]
    #[test]
    fn bwrap_masks_denied_path_when_nested_inside_writable_bind() {
        let mut cfg = SandboxConfig::new("/workspace/repo");
        cfg.denied_paths = vec![PathBuf::from("/workspace/repo/.secret-dir")];
        let args = build_bwrap_args(&cfg, "sh", &["-c".into(), "true".into()]).expect("bwrap");
        assert!(args
            .windows(2)
            .any(|w| w == ["--tmpfs", "/workspace/repo/.secret-dir"]));
    }

    #[test]
    fn probe_sandbox_support_reports_platform_capability_and_fails_closed_when_missing() {
        let missing_mac =
            probe_sandbox_support_with("macos", Some(Path::new("/nonexistent/sandbox-exec")), None);
        assert!(!missing_mac.available);
        assert_eq!(missing_mac.backend, SandboxBackend::Seatbelt);

        let missing_linux =
            probe_sandbox_support_with("linux", None, Some(Path::new("/nonexistent/bwrap")));
        assert!(!missing_linux.available);
        assert_eq!(missing_linux.backend, SandboxBackend::Bubblewrap);

        let win = probe_sandbox_support_with("windows", None, None);
        assert!(!win.available);
        assert_eq!(win.backend, SandboxBackend::Unsupported);

        #[cfg(target_os = "macos")]
        {
            let current = probe_sandbox_support();
            assert_eq!(current.backend, SandboxBackend::Seatbelt);
            assert!(current.available, "{}", current.detail);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_sandbox_exec_smoke_test_allows_worktree_write_and_denies_forbidden_read() {
        use crate::procguard::LockedSpawn;

        let root = tempfile::tempdir().expect("tempdir");
        let canon_root = root.path().canonicalize().expect("canon tempdir");
        let wt = canon_root.join("worktree");
        let outside = canon_root.join("outside");
        let forbidden_dir = canon_root.join("forbidden-ssh");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&forbidden_dir).unwrap();
        let forbidden_file = forbidden_dir.join("id_test");
        std::fs::write(&forbidden_file, "SECRET_KEY_MATERIAL\n").unwrap();

        let mut cfg = SandboxConfig::new(&wt);
        cfg.allow_tmp = false;
        cfg.denied_paths = vec![forbidden_dir.clone()];

        // 1. Writing inside the worktree succeeds.
        let wt_out = wt.join("allowed.txt");
        let (mut cmd_ok, _guard_ok) = wrap_command(
            &cfg,
            "/bin/sh",
            &[
                "-c".into(),
                format!("printf 'ok\\n' > '{}'", wt_out.display()),
            ],
        )
        .expect("wrap write ok");
        let out_ok = cmd_ok.output_locked().expect("run sandbox write ok");
        assert!(
            out_ok.status.success(),
            "expected worktree write to succeed, stderr={}",
            String::from_utf8_lossy(&out_ok.stderr)
        );
        assert_eq!(std::fs::read_to_string(&wt_out).unwrap(), "ok\n");

        // 2. Writing outside the worktree fails.
        let outside_out = outside.join("blocked.txt");
        let (mut cmd_deny_write, _guard_dw) = wrap_command(
            &cfg,
            "/bin/sh",
            &[
                "-c".into(),
                format!("printf 'nope\\n' > '{}'", outside_out.display()),
            ],
        )
        .expect("wrap write deny");
        let out_dw = cmd_deny_write
            .output_locked()
            .expect("run sandbox write deny");
        assert!(
            !out_dw.status.success(),
            "outside write unexpectedly succeeded"
        );
        assert!(!outside_out.exists());

        // 3. Reading a dummy forbidden file fails.
        let (mut cmd_deny_read, _guard_dr) = wrap_command(
            &cfg,
            "/bin/cat",
            &[forbidden_file.to_string_lossy().into_owned()],
        )
        .expect("wrap read deny");
        let out_dr = cmd_deny_read
            .output_locked()
            .expect("run sandbox read deny");
        assert!(
            !out_dr.status.success(),
            "reading forbidden file unexpectedly succeeded: {}",
            String::from_utf8_lossy(&out_dr.stdout)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_live_probe_failure_surfaces_apparmor_remediation_and_cache_invalidates_on_change() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let fake_bwrap = tmp.path().join("fake-bwrap");
        std::fs::write(
            &fake_bwrap,
            "#!/bin/sh\necho 'bwrap: setting up uid map: Permission denied' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();

        let err = probe_linux_bwrap_live(&fake_bwrap).unwrap_err();
        assert!(err.contains("Ubuntu 24.04"), "{err}");
        assert!(err.contains("AppArmor"), "{err}");
        assert!(
            err.contains("apparmor_restrict_unprivileged_userns"),
            "{err}"
        );

        let support = probe_sandbox_support_with_runner(
            "linux",
            None,
            Some(&fake_bwrap),
            probe_linux_bwrap_live,
        );
        assert!(!support.available);
        assert!(support.detail.contains("AppArmor"), "{}", support.detail);

        // Rewrite the stub with different content/length so metadata fingerprint changes.
        std::fs::write(&fake_bwrap, "#!/bin/sh\n# fixed launcher\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_bwrap, std::fs::Permissions::from_mode(0o755)).unwrap();
        probe_linux_bwrap_live(&fake_bwrap)
            .expect("cache must invalidate when binary metadata changes");

        // Live pasta probe also fails closed and invalidates cache on metadata change.
        let fake_pasta = tmp.path().join("fake-pasta");
        std::fs::write(&fake_pasta, "#!/bin/sh\necho 'pasta failed' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&fake_pasta, std::fs::Permissions::from_mode(0o755)).unwrap();
        let pasta_err = probe_linux_pasta_live(&fake_pasta).unwrap_err();
        assert!(pasta_err.contains("pasta"), "{pasta_err}");

        std::fs::write(&fake_pasta, "#!/bin/sh\n# fixed pasta\nexit 0\n").unwrap();
        std::fs::set_permissions(&fake_pasta, std::fs::Permissions::from_mode(0o755)).unwrap();
        probe_linux_pasta_live(&fake_pasta)
            .expect("pasta cache must invalidate when binary metadata changes");

        let support_ok = probe_sandbox_support_with_runner(
            "linux",
            None,
            Some(&fake_bwrap),
            probe_linux_bwrap_live,
        );
        assert!(support_ok.available, "{}", support_ok.detail);
    }
}
