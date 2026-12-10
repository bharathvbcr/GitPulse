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
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Probes whether OS kernel sandboxing is available on the current platform.
/// Always fails closed when the platform backend or binary is missing.
pub fn probe_sandbox_support() -> SandboxSupport {
    #[cfg(target_os = "macos")]
    {
        probe_sandbox_support_with("macos", Some(Path::new(SEATBELT_EXECUTABLE)), None)
    }
    #[cfg(target_os = "linux")]
    {
        let bwrap = crate::engine::process::find_external_tool("bwrap")
            .map(PathBuf::from)
            .or_else(|| {
                let fallback = PathBuf::from("/usr/bin/bwrap");
                fallback.is_file().then_some(fallback)
            });
        probe_sandbox_support_with("linux", None, bwrap.as_deref())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        probe_sandbox_support_with(std::env::consts::OS, None, None)
    }
}

/// Deterministic probe helper parameterized by OS and resolved binary paths.
pub fn probe_sandbox_support_with(
    os: &str,
    seatbelt_path: Option<&Path>,
    bwrap_path: Option<&Path>,
) -> SandboxSupport {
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
            Some(path) if is_executable_file(path) => SandboxSupport {
                available: true,
                backend: SandboxBackend::Bubblewrap,
                executable: Some(path.to_string_lossy().into_owned()),
                detail: format!("Linux bubblewrap available via {}", path.display()),
            },
            Some(path) => SandboxSupport {
                available: false,
                backend: SandboxBackend::Bubblewrap,
                executable: None,
                detail: format!(
                    "Linux bubblewrap unavailable: {} is missing or not executable",
                    path.display()
                ),
            },
            None => SandboxSupport {
                available: false,
                backend: SandboxBackend::Bubblewrap,
                executable: None,
                detail: "Linux bubblewrap unavailable: `bwrap` binary not found on PATH".into(),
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

    // Protect existing Git administrative roots inside writable binds by
    // overlaying them read-only (`--ro-bind`) immediately after the `--bind`
    // mounts. Mounting `.git` (and any `git_dir` / resolved `commondir` that
    // falls inside a writable bind) as a read-only mountpoint blocks both
    // `mv .git .git.bak` (`EBUSY`) and creating absent `.git/hooks` (`EROFS`).
    let mut ro_bound: BTreeSet<String> = BTreeSet::new();
    let is_inside_writable = |candidate: &Path| -> bool {
        let canon = crate::isolation::os_sandbox::canonicalize_for_sandbox(candidate);
        writable.iter().any(|w| {
            let w_path = Path::new(w);
            let w_canon = crate::isolation::os_sandbox::canonicalize_for_sandbox(w_path);
            candidate.starts_with(w_path) || canon.starts_with(&w_canon)
        })
    };
    let mut push_ro_bind = |candidate: &Path| -> Result<(), String> {
        if !candidate.exists() || !is_inside_writable(candidate) {
            return Ok(());
        }
        let s = validate_path_str(candidate)?;
        if ro_bound.insert(s.clone()) {
            bwrap.extend(["--ro-bind".to_string(), s.clone(), s]);
        }
        Ok(())
    };

    let dot_git = config.worktree_root.join(".git");
    if dot_git.exists() {
        push_ro_bind(&dot_git)?;
        let (wt_gitdir, detected_common) =
            crate::isolation::policy::resolve_gitdir_and_common_from_dot_git(&config.worktree_root);
        if let Some(gd) = wt_gitdir {
            push_ro_bind(&gd)?;
        }
        if let Some(common) = detected_common {
            push_ro_bind(&common)?;
        }
    }
    if let Some(git_dir) = &config.git_dir {
        push_ro_bind(git_dir)?;
    }
    if let Some(hooks_path) = crate::isolation::policy::resolve_core_hooks_path(
        &config.worktree_root,
        config.git_dir.as_deref(),
    ) {
        if hooks_path.exists() {
            push_ro_bind(&hooks_path)?;
        } else if is_inside_writable(&hooks_path) {
            let hooks_canon = crate::isolation::os_sandbox::canonicalize_for_sandbox(&hooks_path);
            let already_protected = ro_bound.iter().any(|ro| {
                let ro_p = Path::new(ro);
                let ro_canon = crate::isolation::os_sandbox::canonicalize_for_sandbox(ro_p);
                hooks_canon == ro_canon || (ro_canon.is_dir() && hooks_canon.starts_with(&ro_canon))
            });
            if !already_protected {
                return Err(format!(
                    "Fail-closed: configured core.hooksPath '{}' lies inside a writable bind \
                     but does not exist on disk and cannot be mounted read-only by bwrap",
                    hooks_path.display()
                ));
            }
        }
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

    #[cfg(unix)]
    #[test]
    fn bwrap_mounts_existing_dot_git_and_git_dir_readonly_and_fails_closed_on_absent_hookspath() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git/config"), "[core]\n").unwrap();

        let cfg = SandboxConfig::new(&repo);
        let args = build_bwrap_args(&cfg, "sh", &["-c".into(), "true".into()]).expect("bwrap");
        let repo_str = repo.to_string_lossy().into_owned();
        let git_str = repo.join(".git").to_string_lossy().into_owned();
        let bind_idx = args
            .windows(3)
            .position(|w| w == ["--bind", repo_str.as_str(), repo_str.as_str()])
            .expect("worktree_root must be bound");
        let ro_git_idx = args
            .windows(3)
            .position(|w| w == ["--ro-bind", git_str.as_str(), git_str.as_str()])
            .expect("existing .git must be ro-bound");
        assert!(ro_git_idx > bind_idx);

        // Absent core.hooksPath inside writable worktree fails closed.
        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\thooksPath = .githooks\n",
        )
        .unwrap();
        let err = build_bwrap_args(&cfg, "sh", &["-c".into(), "true".into()])
            .expect_err("absent core.hooksPath must fail closed");
        assert!(err.contains("Fail-closed"), "unexpected err: {err}");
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
}
