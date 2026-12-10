//! Step 2: OS-level sandbox wrapper ONLY for sandbox-less providers (`grok`) and raw shells.
//!
//! - macOS: fixed `/usr/bin/sandbox-exec` with generated SBPL profile.
//! - Linux: fixed `/usr/bin/bwrap` (bubblewrap) with `--unshare-pid --unshare-ipc`.
//! - Windows or missing OS binary: fails closed (never degrades silently to unsandboxed).
//! - Provider-owned sandboxes (`ProviderCodex`, `ProviderClaude`, `ProviderAgy`): REFUSED
//!   to guarantee zero Seatbelt/bwrap nesting over provider sandboxes.

use crate::isolation::policy::{
    expand_protected_git_paths, expand_protected_repo_dotenv_paths, resolve_git_toplevel,
    EgressMode, IsolationSpawnSpec, SandboxOwner,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Fixed trusted OS sandbox binary paths (never resolved from mutable `PATH`).
pub const MACOS_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
pub const LINUX_BWRAP: &str = "/usr/bin/bwrap";

/// Environment variables that MUST be stripped in OS sandboxes: the ones that
/// point at a host socket or credential broker (ssh-agent, Docker, the D-Bus
/// session and system buses that front Secret Service / gnome-keyring / KWallet,
/// the gnome-keyring and gpg-agent control channels, the Kerberos ticket cache,
/// the desktop session manager) and `XDG_RUNTIME_DIR`, which names where those
/// sockets live. Stripping them on macOS is harmless: none is set there by
/// default, and a launcher that sets one explicitly loses only a Linux-only hint.
pub const SANDBOX_STRIPPED_ENV_VARS: &[&str] = &[
    "SSH_AUTH_SOCK",
    "DOCKER_HOST",
    "DBUS_SESSION_BUS_ADDRESS",
    "DBUS_SYSTEM_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "GNOME_KEYRING_CONTROL",
    "GPG_AGENT_INFO",
    "KRB5CCNAME",
    "SESSION_MANAGER",
];

/// Strips the ambient socket and credential-broker variables
/// ([`SANDBOX_STRIPPED_ENV_VARS`]) for OS-sandboxed launches regardless of egress mode (`Open`, `Allowlist`, `DenyAll`).
pub fn sanitized_os_sandbox_env(
    env: &[(String, String)],
    _egress_mode: EgressMode,
) -> Vec<(String, String)> {
    env.iter()
        .filter(|(k, _)| !SANDBOX_STRIPPED_ENV_VARS.contains(&k.as_str()))
        .cloned()
        .collect()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn build_os_sandbox_env(spec: &IsolationSpawnSpec) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if spec.egress.mode == EgressMode::Allowlist {
        if let Some(proxy_addr) = &spec.egress_proxy_addr {
            let proxy_url =
                if proxy_addr.starts_with("http://") || proxy_addr.starts_with("https://") {
                    proxy_addr.clone()
                } else {
                    format!("http://{proxy_addr}")
                };
            for key in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                env.push((key.to_owned(), proxy_url.clone()));
            }
        }
    }
    env
}

/// Wrapped command ready to hand to `portable_pty::CommandBuilder` or `std::process::Command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsSandboxCommand {
    pub program: String,
    pub args: Vec<String>,
    pub owner: SandboxOwner,
    /// Generated profile or diagnostic summary (never secrets).
    pub profile_summary: String,
    /// Environment variables to inject into the sandboxed child (e.g., `HTTP_PROXY`/`ALL_PROXY`).
    pub env: Vec<(String, String)>,
    /// Host socket environment variables to strip from the sandboxed child (`SSH_AUTH_SOCK`, `DOCKER_HOST`).
    pub env_remove: Vec<&'static str>,
}

/// Canonicalizes a path for OS sandbox rules even if the leaf does not exist yet
/// (by canonicalizing the deepest existing ancestor and re-appending remaining components).
pub fn canonicalize_for_sandbox(path: &Path) -> PathBuf {
    if let Ok(c) = path.canonicalize() {
        return c;
    }
    let mut existing = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        match existing.file_name() {
            Some(name) => {
                tail.push(name.to_os_string());
                if !existing.pop() {
                    break;
                }
            }
            None => break,
        }
    }
    let mut base = existing.canonicalize().unwrap_or(existing);
    for comp in tail.into_iter().rev() {
        base.push(comp);
    }
    base
}

fn escape_sbpl_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\0' => {}
            other => out.push(other),
        }
    }
    out
}

fn collect_effective_deny_write(spec: &IsolationSpawnSpec) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = spec.deny_write.iter().map(PathBuf::from).collect();
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        let common = spec.git_common_dir.as_deref().map(Path::new);
        out.extend(expand_protected_git_paths(&toplevel, common));
    }
    let mut seen = BTreeSet::new();
    out.retain(|p| seen.insert(canonicalize_for_sandbox(p)));
    out
}

fn collect_effective_deny_read(spec: &IsolationSpawnSpec) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = spec.deny_read.iter().map(PathBuf::from).collect();
    if let Some(repo) = &spec.repo_root {
        out.extend(expand_protected_repo_dotenv_paths(Path::new(repo)));
    }
    let mut seen = BTreeSet::new();
    out.retain(|p| seen.insert(canonicalize_for_sandbox(p)));
    out
}

/// Builds a macOS Seatbelt SBPL profile from an [`IsolationSpawnSpec`].
///
/// Note on Threat Model: uses `(allow default)` with explicit `(deny file-write*)`
/// outside `repo_root` / `allow_write` / temp dirs, explicit `(deny file-write*
/// file-write-unlink file-link file-clone ...)` over `.git` pointer files, `.git/hooks`,
/// `.git/config`, `<git-common-dir>`, and `core.hooksPath`, `(deny file-read* ...)` over
/// protected credential paths, and `(deny network*)` (covering both IP and AF_UNIX
/// sockets) under `DenyAll`.
pub fn build_macos_sbpl_profile(spec: &IsolationSpawnSpec) -> Result<String, String> {
    let mut sbpl = String::new();
    sbpl.push_str("(version 1)\n");
    sbpl.push_str("(allow default)\n");
    sbpl.push_str("(deny file-write*)\n");
    sbpl.push_str("(allow file-write*\n");
    sbpl.push_str("  (literal \"/dev/null\")\n");
    sbpl.push_str("  (literal \"/dev/zero\")\n");
    sbpl.push_str("  (literal \"/dev/tty\")\n");
    sbpl.push_str("  (literal \"/dev/dtracehelper\")\n");
    sbpl.push_str("  (subpath \"/dev/fd\")\n");
    sbpl.push_str("  (subpath \"/private/tmp\")\n");
    sbpl.push_str("  (subpath \"/private/var/folders\")\n");

    let mut allow_paths = Vec::new();
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        allow_paths.push(canonicalize_for_sandbox(&toplevel));
        let repo_p = canonicalize_for_sandbox(Path::new(repo));
        if !allow_paths.contains(&repo_p) {
            allow_paths.push(repo_p);
        }
    }
    for extra in &spec.allow_write {
        allow_paths.push(canonicalize_for_sandbox(Path::new(extra)));
    }
    for path in &allow_paths {
        let escaped = escape_sbpl_string(&path.to_string_lossy());
        sbpl.push_str(&format!("  (subpath \"{escaped}\")\n"));
    }
    sbpl.push_str(")\n");

    let deny_write_paths = collect_effective_deny_write(spec);
    if !deny_write_paths.is_empty() {
        sbpl.push_str("(deny file-write* file-write-unlink file-link file-clone\n");
        for path in &deny_write_paths {
            let canon = canonicalize_for_sandbox(path);
            let escaped = escape_sbpl_string(&canon.to_string_lossy());
            sbpl.push_str(&format!("  (subpath \"{escaped}\")\n"));
            sbpl.push_str(&format!("  (literal \"{escaped}\")\n"));
        }
        sbpl.push_str(")\n");
    }

    // Protect parent `.git` (when a dir) and `<git-common-dir>` from rename/unlink/clone
    // so `mv .git .git.bak` cannot bypass git-admin write protection.
    let mut protected_parents: Vec<PathBuf> = Vec::new();
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        let dot_git = canonicalize_for_sandbox(&toplevel.join(".git"));
        protected_parents.push(dot_git);
    }
    if let Some(common) = &spec.git_common_dir {
        let common_canon = canonicalize_for_sandbox(Path::new(common));
        if !protected_parents.contains(&common_canon) {
            protected_parents.push(common_canon);
        }
    }
    if !protected_parents.is_empty() {
        sbpl.push_str("(deny file-write-unlink file-clone\n");
        for parent in &protected_parents {
            let escaped = escape_sbpl_string(&parent.to_string_lossy());
            sbpl.push_str(&format!("  (literal \"{escaped}\")\n"));
        }
        sbpl.push_str(")\n");
    }

    let deny_read_paths = collect_effective_deny_read(spec);
    if !deny_read_paths.is_empty() {
        sbpl.push_str("(deny file-read* file-write* file-link file-clone\n");
        for path in &deny_read_paths {
            let canon = canonicalize_for_sandbox(path);
            let escaped = escape_sbpl_string(&canon.to_string_lossy());
            sbpl.push_str(&format!("  (subpath \"{escaped}\")\n"));
            sbpl.push_str(&format!("  (literal \"{escaped}\")\n"));
        }
        sbpl.push_str(")\n");
    }

    // The Keychain daemon answers a same-user process that asks for an item
    // whose access list trusts it (anything made by `/usr/bin/security`, which
    // any lane can run). Without the lookup no keychain call can complete, so a
    // lane cannot read a stored secret whoever created it. Checked against
    // `security find-generic-password -w` on a throwaway keychain: denying
    // `com.apple.securityd.xpc` or `com.apple.secd` alone did not block it.
    sbpl.push_str("(deny mach-lookup (global-name \"com.apple.SecurityServer\"))\n");

    match spec.egress.mode {
        EgressMode::DenyAll => {
            // Blocks both remote IP traffic and Unix domain sockets (`docker.sock`, `SSH_AUTH_SOCK`).
            sbpl.push_str("(deny network*)\n");
        }
        EgressMode::Allowlist => {
            // Without a proxy port there is nothing to confine connections to,
            // and a profile with no network rules is an open one: refuse it,
            // so an Allowlist session never runs unconfined while reported as
            // filtered.
            let port = spec
                .egress_proxy_addr
                .as_deref()
                .and_then(crate::isolation::policy::proxy_port)
                .ok_or_else(|| {
                    "Fail-closed: an Allowlist sandbox needs an egress proxy address with a port"
                        .to_owned()
                })?;
            // Deny both remote IP and AF_UNIX sockets (`docker.sock`, `SSH_AUTH_SOCK`)
            // under Allowlist, permitting only the localhost proxy port.
            sbpl.push_str("(deny network*)\n");
            sbpl.push_str(&format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
            ));
        }
        EgressMode::Open => {}
    }

    Ok(sbpl)
}

/// Real uid of this process, for `/run/user/<uid>`.
#[cfg(unix)]
fn host_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn host_uid() -> u32 {
    0
}

/// bwrap arguments hiding the host's credential-broker sockets under `root`
/// (`/` in production; a fixture tree in tests).
///
/// `--ro-bind / /` makes the mount read-only, but connecting to an AF_UNIX
/// socket needs only write permission on the socket inode, so the session bus
/// (`/run/user/<uid>/bus`, the way to Secret Service, gnome-keyring and KWallet),
/// `gcr/ssh`, the keyring and gpg sockets, `/run/dbus` and the Docker socket all
/// stay connectable. So: an empty tmpfs over `/run/user/<uid>` and `/run/dbus`
/// (`/run/user` itself stays), and `/dev/null` over each Docker socket path,
/// resolved through symlinks first (`/var/run` is `../run`) so one socket is
/// masked once. A path that does not exist is skipped: bwrap cannot create a
/// mount point under the read-only root and would abort the launch.
fn host_broker_mask_args(root: &Path, uid: u32) -> Vec<String> {
    let at = |rel: &str| root.join(rel.trim_start_matches('/'));
    let dirs = [at(&format!("run/user/{uid}")), at("run/dbus")];
    let sockets = [at("var/run/docker.sock"), at("run/docker.sock")];
    let mut seen = BTreeSet::new();
    let mut args = Vec::new();
    for dir in dirs {
        let canon = canonicalize_for_sandbox(&dir);
        if canon.is_dir() && seen.insert(canon.clone()) {
            args.extend(["--tmpfs".to_owned(), canon.to_string_lossy().into_owned()]);
        }
    }
    for socket in sockets {
        let canon = canonicalize_for_sandbox(&socket);
        if canon.exists() && !canon.is_dir() && seen.insert(canon.clone()) {
            args.extend([
                "--ro-bind".to_owned(),
                "/dev/null".to_owned(),
                canon.to_string_lossy().into_owned(),
            ]);
        }
    }
    args
}

fn is_under_any_root(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

/// Returns the shallowest missing ancestor of `path` that sits inside a writable root
/// (i.e. the first nonexistent path component whose parent already exists on disk).
/// Returns `None` if `path` already exists or no existing ancestor is found.
fn shallowest_missing_ancestor(path: &Path) -> Option<PathBuf> {
    if path.exists() {
        return None;
    }
    let mut cur = path.to_path_buf();
    while let Some(parent) = cur.parent() {
        if parent.exists() {
            return Some(cur);
        }
        if parent == cur {
            break;
        }
        cur = parent.to_path_buf();
    }
    None
}

/// Known Git administrative regular files that may be listed in `deny_write`
/// even when absent on disk.
fn is_known_git_admin_file(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|n| n.to_str()),
        Some("config" | "config.worktree" | "commondir")
    )
}

/// Builds `/usr/bin/bwrap` argv for Linux Contained mode (`--unshare-pid --unshare-ipc`).
pub fn build_linux_bwrap_args(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
) -> Result<Vec<String>, String> {
    let mut bwrap = vec![
        "--die-with-parent".to_owned(),
        "--new-session".to_owned(),
        "--unshare-pid".to_owned(),
        "--unshare-ipc".to_owned(),
        "--ro-bind".to_owned(),
        "/".to_owned(),
        "/".to_owned(),
        "--dev".to_owned(),
        "/dev".to_owned(),
        "--proc".to_owned(),
        "/proc".to_owned(),
        "--tmpfs".to_owned(),
        "/tmp".to_owned(),
    ];

    let mut writable_roots: Vec<PathBuf> = Vec::new();
    let mut resolved_toplevel: Option<PathBuf> = None;
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        let canon = canonicalize_for_sandbox(&toplevel);
        if canon.exists() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--bind".to_owned(), s.clone(), s]);
            writable_roots.push(canon.clone());
            resolved_toplevel = Some(canon);
        }
    }
    for extra in &spec.allow_write {
        let canon = canonicalize_for_sandbox(Path::new(extra));
        if canon.exists() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--bind".to_owned(), s.clone(), s]);
            if !writable_roots.contains(&canon) {
                writable_roots.push(canon);
            }
        }
    }

    let mut effective_deny_write: Vec<PathBuf> = collect_effective_deny_write(spec)
        .into_iter()
        .map(|p| canonicalize_for_sandbox(&p))
        .collect();
    effective_deny_write.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    effective_deny_write.dedup();

    // Pin `.git` (when a directory), writable `git_common_dir`, and any existing
    // intermediate ancestor directories between a writable bind root and a protected
    // `deny_write` path as mountpoints (`--bind <dir> <dir>`). Linux `vfs_rename`
    // returns `EBUSY` on mountpoints, blocking `mv .git .git.bak` (and parent-dir
    // rename bypasses) while keeping `.git/index`, `.git/HEAD`, `.git/objects`, and
    // `.git/refs` writable for normal Git operations.
    let mut pinned_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut record_pin = |dir: PathBuf| {
        if dir.is_dir()
            && is_under_any_root(&dir, &writable_roots)
            && !writable_roots.contains(&dir)
        {
            pinned_dirs.insert(dir);
        }
    };
    if let Some(toplevel) = &resolved_toplevel {
        record_pin(canonicalize_for_sandbox(&toplevel.join(".git")));
    }
    if let Some(common) = &spec.git_common_dir {
        record_pin(canonicalize_for_sandbox(Path::new(common)));
    }
    for canon in &effective_deny_write {
        if !is_under_any_root(canon, &writable_roots) {
            continue;
        }
        // Walk existing ancestors strictly between the writable root and `canon`.
        let mut cur = canon.parent();
        while let Some(ancestor) = cur {
            if !is_under_any_root(ancestor, &writable_roots)
                || writable_roots.iter().any(|r| r == ancestor)
            {
                break;
            }
            if ancestor.is_dir() {
                pinned_dirs.insert(ancestor.to_path_buf());
            }
            cur = ancestor.parent();
        }
    }
    let mut ordered_pins: Vec<PathBuf> = pinned_dirs.into_iter().collect();
    ordered_pins.sort_by(|a, b| {
        a.components()
            .count()
            .cmp(&b.components().count())
            .then_with(|| a.cmp(b))
    });
    for dir in ordered_pins {
        let s = dir.to_string_lossy().into_owned();
        bwrap.extend(["--bind".to_owned(), s.clone(), s]);
    }

    // Apply read-only overlays for existing `deny_write` paths AND protect absent
    // `deny_write` paths that sit under a writable bind root so the sandboxed process
    // cannot create `.git/hooks`, `.git/modules`, `config.worktree`, or a missing
    // `core.hooksPath` after launch.
    let mut ro_protected_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut emitted_ro_targets: BTreeSet<PathBuf> = BTreeSet::new();
    for canon in effective_deny_write {
        if ro_protected_dirs.iter().any(|dir| canon.starts_with(dir)) {
            continue;
        }
        if canon.exists() {
            if emitted_ro_targets.insert(canon.clone()) {
                let s = canon.to_string_lossy().into_owned();
                bwrap.extend(["--ro-bind".to_owned(), s.clone(), s]);
                if canon.is_dir() {
                    ro_protected_dirs.insert(canon);
                }
            }
            continue;
        }
        if !is_under_any_root(&canon, &writable_roots) {
            continue;
        }
        let Some(target) = shallowest_missing_ancestor(&canon) else {
            continue;
        };
        if !is_under_any_root(&target, &writable_roots)
            || ro_protected_dirs.iter().any(|dir| target.starts_with(dir))
        {
            continue;
        }
        if target == canon && is_known_git_admin_file(&canon) {
            // In a primary (non-worktree) repository `.git/commondir` does not exist;
            // binding `/dev/null` onto it breaks normal `git` commands inside the
            // sandbox (`EACCES` on `MS_NODEV`) and leaves a 0-byte `commondir` file on
            // the host that also breaks host `git`. In linked worktrees `commondir`
            // already exists and is covered by the `canon.exists()` branch above.
            if canon.file_name().and_then(|n| n.to_str()) == Some("commondir") {
                continue;
            }
            if emitted_ro_targets.insert(canon.clone()) {
                let s = canon.to_string_lossy().into_owned();
                bwrap.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), s]);
            }
        } else if emitted_ro_targets.insert(target.clone()) {
            // Mount a fresh empty tmpfs and immediately remount it read-only so the
            // sandboxed process cannot mkdir, write hooks, or rename the missing
            // ancestor to bypass protection.
            let s = target.to_string_lossy().into_owned();
            bwrap.extend([
                "--tmpfs".to_owned(),
                s.clone(),
                "--remount-ro".to_owned(),
                s,
            ]);
            ro_protected_dirs.insert(target);
        }
    }

    bwrap.extend(host_broker_mask_args(Path::new("/"), host_uid()));

    // Mask protected home directories (`~/.ssh`, `~/.aws`, ...), repository `.env` files,
    // and regular secret files, skipping nonexistent paths so bwrap never aborts on absent
    // optional dotfiles.
    for path in collect_effective_deny_read(spec) {
        let canon = canonicalize_for_sandbox(&path);
        if canon.is_dir() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--tmpfs".to_owned(), s]);
        } else if canon.is_file() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), s]);
        }
    }

    if spec.egress.mode == EgressMode::DenyAll {
        bwrap.push("--unshare-net".to_owned());
    }

    bwrap.push("--".to_owned());
    bwrap.push(program.to_owned());
    bwrap.extend(args.iter().cloned());
    Ok(bwrap)
}

/// Wraps `program` + `args` in Waylode's OS sandbox if and only if `spec.owner` is
/// Waylode OS-owned (`WaylodeSeatbelt` or `WaylodeBwrap`).
///
/// Refuses provider-owned specs (`ProviderCodex`, `ProviderClaude`, `ProviderAgy`) and
/// fails closed when the OS sandbox binary is missing or the host OS is unsupported.
pub fn wrap_command(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
) -> Result<OsSandboxCommand, String> {
    wrap_command_with_binary_check(program, args, spec, |bin| Path::new(bin).is_file())
}

pub(crate) fn wrap_command_with_binary_check<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    binary_exists: F,
) -> Result<OsSandboxCommand, String>
where
    F: Fn(&str) -> bool,
{
    if spec.owner.is_provider_owned() {
        return Err(format!(
            "Refusing OS sandbox wrap: provider '{}' owns containment ({}); never nest Seatbelt/bwrap.",
            spec.provider.as_deref().unwrap_or("unknown"),
            spec.owner.as_str()
        ));
    }
    if !spec.owner.is_waylode_os_sandbox() {
        return Err(format!(
            "OS sandbox wrapper called with non-OS owner '{}'",
            spec.owner.as_str()
        ));
    }

    #[cfg(target_os = "macos")]
    {
        if spec.owner != SandboxOwner::WaylodeSeatbelt {
            return Err(format!(
                "Invalid sandbox owner '{}' on macOS",
                spec.owner.as_str()
            ));
        }
        if !binary_exists(MACOS_SANDBOX_EXEC) {
            return Err(format!(
                "Fail-closed: required macOS sandbox binary '{MACOS_SANDBOX_EXEC}' is missing"
            ));
        }
        let profile = build_macos_sbpl_profile(spec)?;
        let mut wrapped_args = Vec::with_capacity(3 + args.len());
        wrapped_args.push("-p".to_owned());
        wrapped_args.push(profile.clone());
        wrapped_args.push(program.to_owned());
        wrapped_args.extend(args.iter().cloned());
        Ok(OsSandboxCommand {
            program: MACOS_SANDBOX_EXEC.to_owned(),
            args: wrapped_args,
            owner: SandboxOwner::WaylodeSeatbelt,
            profile_summary: profile,
            env: build_os_sandbox_env(spec),
            env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
        })
    }

    #[cfg(target_os = "linux")]
    {
        if spec.owner != SandboxOwner::WaylodeBwrap {
            return Err(format!(
                "Invalid sandbox owner '{}' on Linux",
                spec.owner.as_str()
            ));
        }
        if !binary_exists(LINUX_BWRAP) {
            return Err(format!(
                "Fail-closed: required Linux bubblewrap binary '{LINUX_BWRAP}' is missing"
            ));
        }
        let wrapped_args = build_linux_bwrap_args(program, args, spec)?;
        Ok(OsSandboxCommand {
            program: LINUX_BWRAP.to_owned(),
            args: wrapped_args,
            owner: SandboxOwner::WaylodeBwrap,
            profile_summary: "bwrap".to_owned(),
            env: build_os_sandbox_env(spec),
            env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (program, args, binary_exists);
        Err("Fail-closed: OS-level sandbox is unsupported on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::{EgressPolicy, IsolationPosture, ResourceLimits};
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use crate::procguard::LockedSpawn as _;

    fn sample_spec(repo: &Path, common: &Path, ssh_dir: &Path) -> IsolationSpawnSpec {
        IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner: if cfg!(target_os = "macos") {
                SandboxOwner::WaylodeSeatbelt
            } else {
                SandboxOwner::WaylodeBwrap
            },
            runtime: Default::default(),
            egress: EgressPolicy::default(),
            limits: ResourceLimits::default(),
            repo_root: Some(repo.to_string_lossy().into_owned()),
            git_common_dir: Some(common.to_string_lossy().into_owned()),
            deny_read: vec![ssh_dir.to_string_lossy().into_owned()],
            deny_write: vec![
                repo.join(".git/hooks").to_string_lossy().into_owned(),
                repo.join(".git/config").to_string_lossy().into_owned(),
                common.join("hooks").to_string_lossy().into_owned(),
                common.join("config").to_string_lossy().into_owned(),
            ],
            allow_write: Vec::new(),
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: Some("grok".into()),
            egress_proxy_addr: None,
            degraded_reason: None,
            reject_degraded_isolation: false,
        }
    }

    /// O1: a Seatbelt profile with no proxy port to confine connections to
    /// would carry no network rules at all, which is open egress reported as
    /// an allowlist. It is refused instead.
    #[test]
    fn an_allowlist_profile_without_a_proxy_port_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.owner = SandboxOwner::WaylodeSeatbelt;
        spec.egress.mode = EgressMode::Allowlist;
        for addr in [None, Some("127.0.0.1"), Some("127.0.0.1:notaport")] {
            spec.egress_proxy_addr = addr.map(str::to_owned);
            let refused = build_macos_sbpl_profile(&spec).expect_err("no port must refuse");
            assert!(refused.contains("Fail-closed"), "{addr:?}: {refused}");
        }
        spec.egress_proxy_addr = Some("127.0.0.1:49876".into());
        let profile = build_macos_sbpl_profile(&spec).unwrap();
        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(remote ip \"localhost:49876\")"));
    }

    #[test]
    fn refuses_nesting_over_provider_owned_sandboxes() {
        for owner in [
            SandboxOwner::ProviderCodex,
            SandboxOwner::ProviderClaude,
            SandboxOwner::ProviderAgy,
        ] {
            let spec = IsolationSpawnSpec {
                posture: IsolationPosture::Contained,
                owner,
                runtime: Default::default(),
                egress: EgressPolicy::default(),
                limits: ResourceLimits::default(),
                repo_root: Some("/tmp/repo".into()),
                git_common_dir: None,
                deny_read: vec![],
                deny_write: vec![],
                allow_write: vec![],
                claude_settings_json: None,
                devcontainer_path: None,
                lane_id: None,
                provider: Some("claude".into()),
                egress_proxy_addr: None,
                degraded_reason: None,
                reject_degraded_isolation: false,
            };
            let err = wrap_command("/bin/sh", &[], &spec).unwrap_err();
            assert!(err.contains("never nest"));
        }
    }

    #[test]
    fn fails_closed_when_sandbox_binary_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let spec = sample_spec(
            dir.path(),
            &dir.path().join(".git"),
            &dir.path().join(".ssh"),
        );
        let err = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| false).unwrap_err();
        assert!(err.contains("Fail-closed"));
    }

    #[test]
    fn os_sandbox_strips_socket_env_vars_across_all_egress_modes_and_propagates_proxy_env() {
        let env = vec![
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("SSH_AUTH_SOCK".to_owned(), "/tmp/agent.sock".to_owned()),
            (
                "DOCKER_HOST".to_owned(),
                "unix:///var/run/docker.sock".to_owned(),
            ),
        ];
        for mode in [EgressMode::Open, EgressMode::Allowlist, EgressMode::DenyAll] {
            let stripped = sanitized_os_sandbox_env(&env, mode);
            assert_eq!(stripped, vec![("PATH".to_owned(), "/usr/bin".to_owned())]);
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.egress.mode = EgressMode::Allowlist;
        spec.egress_proxy_addr = Some("127.0.0.1:49876".into());
        let wrapped = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| true);
        // Seatbelt and bubblewrap are the only OS sandboxes Waylode drives; on
        // any other host the wrap fails closed rather than running the child
        // unconfined, and there is no wrapped environment to inspect.
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        assert_eq!(
            wrapped.unwrap_err(),
            "Fail-closed: OS-level sandbox is unsupported on this platform"
        );
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let wrapped = wrapped.unwrap();
            assert_eq!(
                wrapped.env_remove,
                [
                    "SSH_AUTH_SOCK",
                    "DOCKER_HOST",
                    "DBUS_SESSION_BUS_ADDRESS",
                    "DBUS_SYSTEM_BUS_ADDRESS",
                    "XDG_RUNTIME_DIR",
                    "GNOME_KEYRING_CONTROL",
                    "GPG_AGENT_INFO",
                    "KRB5CCNAME",
                    "SESSION_MANAGER",
                ]
            );
            assert!(wrapped
                .env
                .contains(&("ALL_PROXY".to_owned(), "http://127.0.0.1:49876".to_owned())));
        }
    }

    /// K1 defence in depth: a Contained lane must not be able to ask the
    /// Keychain daemon for anything, whichever program it runs and whoever made
    /// the item. Verified by hand against a throwaway keychain file:
    /// `security find-generic-password -w <keychain>` prints the secret
    /// unsandboxed and exits 44 under `(deny mach-lookup (global-name
    /// "com.apple.SecurityServer"))`; denying `com.apple.securityd.xpc` or
    /// `com.apple.secd` alone did not block it. No live test: reaching a
    /// keychain from a lib test under the hermetic `HOME` raises a modal dialog.
    #[test]
    fn macos_profile_denies_the_keychain_daemon_in_every_egress_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.egress_proxy_addr = Some("127.0.0.1:49876".into());
        for mode in [EgressMode::Open, EgressMode::Allowlist, EgressMode::DenyAll] {
            spec.egress.mode = mode;
            let sbpl = build_macos_sbpl_profile(&spec).unwrap();
            assert!(
                sbpl.contains("(deny mach-lookup (global-name \"com.apple.SecurityServer\"))"),
                "{mode:?} profile must deny the Keychain daemon:\n{sbpl}"
            );
        }
    }

    #[test]
    fn macos_seatbelt_and_linux_bwrap_deny_repo_dotenv_files_and_allow_templates() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ssh = tmp.path().join("fake-ssh");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&ssh).unwrap();
        for name in [
            ".env",
            ".env.local",
            ".env.example",
            ".env.sample",
            ".env.template",
        ] {
            std::fs::write(repo.join(name), "KEY=val\n").unwrap();
        }

        let spec = sample_spec(&repo, &repo.join(".git"), &ssh);
        let env_canon = canonicalize_for_sandbox(&repo.join(".env"))
            .to_string_lossy()
            .into_owned();
        let env_local_canon = canonicalize_for_sandbox(&repo.join(".env.local"))
            .to_string_lossy()
            .into_owned();

        let sbpl = build_macos_sbpl_profile(&spec).unwrap();
        assert!(
            sbpl.contains(&format!("(literal \"{env_canon}\")")),
            "SBPL must deny .env:\n{sbpl}"
        );
        assert!(
            sbpl.contains(&format!("(literal \"{env_local_canon}\")")),
            "SBPL must deny .env.local:\n{sbpl}"
        );
        for excluded in [".env.example", ".env.sample", ".env.template"] {
            assert!(
                !sbpl.contains(excluded),
                "SBPL must not deny {excluded}:\n{sbpl}"
            );
        }

        let bwrap = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        let has_devnull_mask = |target: &str| {
            bwrap
                .windows(3)
                .any(|w| w[0] == "--ro-bind" && w[1] == "/dev/null" && w[2] == target)
        };
        assert!(
            has_devnull_mask(&env_canon),
            "bwrap must mask .env with /dev/null: {bwrap:?}"
        );
        assert!(
            has_devnull_mask(&env_local_canon),
            "bwrap must mask .env.local with /dev/null: {bwrap:?}"
        );
        for excluded in [".env.example", ".env.sample", ".env.template"] {
            assert!(
                !bwrap.iter().any(|arg| arg.contains(excluded)),
                "bwrap must not mask {excluded}: {bwrap:?}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_macos_seatbelt_blocks_hooks_rename_pointer_overwrite_core_hookspath_and_network() {
        if !Path::new(MACOS_SANDBOX_EXEC).is_file() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let subdir = repo.join("packages/app");
        let common = tmp.path().join("common-git");
        let ssh = tmp.path().join("fake-ssh");
        let custom_hooks = repo.join(".git/gitpulse/hooks");
        std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(&custom_hooks).unwrap();
        std::fs::create_dir_all(&subdir).unwrap();
        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\thooksPath = .git/gitpulse/hooks\n",
        )
        .unwrap();
        std::fs::create_dir_all(common.join("hooks")).unwrap();
        std::fs::write(common.join("config"), "[core]\n").unwrap();
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("id_ed25519"), "SECRET_KEY").unwrap();

        // Start from a subdirectory to prove toplevel resolution still protects repo/.git.
        let spec = sample_spec(&subdir, &common, &ssh);

        let allowed_file = subdir.join("hello.txt");
        let cmd_allow = wrap_command(
            "/bin/sh",
            &["-c".into(), format!("echo ok > {}", allowed_file.display())],
            &spec,
        )
        .unwrap();
        let out_allow = std::process::Command::new(&cmd_allow.program)
            .args(&cmd_allow.args)
            .output_locked()
            .unwrap();
        assert!(
            out_allow.status.success(),
            "repo subdir write should succeed: stderr={}",
            String::from_utf8_lossy(&out_allow.stderr)
        );

        for forbidden in [
            repo.join(".git/hooks/pre-commit"),
            repo.join(".git/config"),
            custom_hooks.join("pre-commit"),
            common.join("hooks/post-checkout"),
            common.join("config"),
        ] {
            let cmd_deny = wrap_command(
                "/bin/sh",
                &["-c".into(), format!("echo pwn >> {}", forbidden.display())],
                &spec,
            )
            .unwrap();
            let out_deny = std::process::Command::new(&cmd_deny.program)
                .args(&cmd_deny.args)
                .output_locked()
                .unwrap();
            assert!(
                !out_deny.status.success(),
                "write to {} must be denied by Seatbelt",
                forbidden.display()
            );
        }

        // In-place `.git` pointer-file overwrite must fail when `.git` is a regular file.
        let wt = tmp.path().join("linked-wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", common.join("worktrees/wt1").display()),
        )
        .unwrap();
        let wt_spec = sample_spec(&wt, &common, &ssh);
        let cmd_ptr = wrap_command(
            "/bin/sh",
            &[
                "-c".into(),
                format!("echo 'gitdir: /tmp/evil' > {}", wt.join(".git").display()),
            ],
            &wt_spec,
        )
        .unwrap();
        let out_ptr = std::process::Command::new(&cmd_ptr.program)
            .args(&cmd_ptr.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_ptr.status.success(),
            "in-place .git pointer overwrite must be denied by Seatbelt"
        );

        // Attempting to rename `.git` or `.git/hooks` to bypass denyWrite must fail.
        for mv_cmd in [
            format!(
                "mv {} {}",
                repo.join(".git/hooks").display(),
                repo.join("hooks.bak").display()
            ),
            format!(
                "mv {} {}",
                repo.join(".git").display(),
                repo.join(".git.bak").display()
            ),
        ] {
            let cmd_mv = wrap_command("/bin/sh", &["-c".into(), mv_cmd.clone()], &spec).unwrap();
            let out_mv = std::process::Command::new(&cmd_mv.program)
                .args(&cmd_mv.args)
                .output_locked()
                .unwrap();
            assert!(
                !out_mv.status.success(),
                "rename bypass `{mv_cmd}` must be denied by Seatbelt"
            );
        }

        // Read of protected ~/.ssh path fails.
        let cmd_read_deny = wrap_command(
            "/bin/cat",
            &[ssh.join("id_ed25519").to_string_lossy().into_owned()],
            &spec,
        )
        .unwrap();
        let out_read = std::process::Command::new(&cmd_read_deny.program)
            .args(&cmd_read_deny.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_read.status.success(),
            "read of protected ssh key must be denied by Seatbelt"
        );

        // Allowlist proxy rule `(deny network*)` + `(allow network-outbound (remote ip "localhost:<PORT>"))`
        // must parse cleanly AND block Unix domain sockets under Allowlist too.
        let mut proxy_spec = spec.clone();
        proxy_spec.egress.mode = EgressMode::Allowlist;
        proxy_spec.egress_proxy_addr = Some("127.0.0.1:49876".into());
        let cmd_proxy = wrap_command("/bin/echo", &["ok".into()], &proxy_spec).unwrap();
        let out_proxy = std::process::Command::new(&cmd_proxy.program)
            .args(&cmd_proxy.args)
            .output_locked()
            .unwrap();
        assert!(
            out_proxy.status.success(),
            "SBPL with localhost:<port> must parse cleanly: {}",
            String::from_utf8_lossy(&out_proxy.stderr)
        );
        let cmd_allowlist_unix = wrap_command(
            "/usr/bin/python3",
            &[
                "-c".into(),
                "import socket; s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); s.bind('/tmp/allowlist_unix_fail.sock')".into(),
            ],
            &proxy_spec,
        )
        .unwrap();
        let out_allowlist_unix = std::process::Command::new(&cmd_allowlist_unix.program)
            .args(&cmd_allowlist_unix.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_allowlist_unix.status.success(),
            "Allowlist `(deny network*)` must block Unix domain sockets too"
        );

        // DenyAll `(deny network*)` blocks creating/connecting Unix sockets too.
        let mut deny_net_spec = spec;
        deny_net_spec.egress.mode = EgressMode::DenyAll;
        let cmd_net = wrap_command(
            "/usr/bin/python3",
            &[
                "-c".into(),
                "import socket; s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); s.bind('/tmp/should_fail.sock')".into(),
            ],
            &deny_net_spec,
        )
        .unwrap();
        let out_net = std::process::Command::new(&cmd_net.program)
            .args(&cmd_net.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_net.status.success(),
            "DenyAll `(deny network*)` must block Unix domain sockets"
        );
    }

    /// Every broker variable is stripped from the environment a sandbox
    /// inherits, whatever the egress mode (the host-side bus and keyring
    /// sockets are masked in the mount namespace, but a client library finds
    /// them through these names first).
    #[test]
    fn os_sandbox_strips_broker_env_vars_but_keeps_ordinary_ones() {
        let broker = [
            "DBUS_SESSION_BUS_ADDRESS",
            "DBUS_SYSTEM_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
            "GNOME_KEYRING_CONTROL",
            "GPG_AGENT_INFO",
            "KRB5CCNAME",
            "SESSION_MANAGER",
        ];
        let mut env: Vec<(String, String)> = broker
            .iter()
            .map(|k| ((*k).to_owned(), "x".to_owned()))
            .collect();
        env.push(("XDG_CONFIG_HOME".to_owned(), "/h/.config".to_owned()));
        for mode in [EgressMode::Open, EgressMode::Allowlist, EgressMode::DenyAll] {
            assert_eq!(
                sanitized_os_sandbox_env(&env, mode),
                vec![("XDG_CONFIG_HOME".to_owned(), "/h/.config".to_owned())]
            );
        }
    }

    /// A `--ro-bind / /` root leaves host sockets connectable, so the session
    /// bus directory, `/run/dbus` and the Docker socket are masked; `/run/user`
    /// itself and other users' directories are not, and an absent path adds
    /// nothing (bwrap cannot make a mount point under the read-only root).
    #[cfg(unix)]
    #[test]
    fn host_broker_masks_cover_session_bus_dbus_and_docker_socket_through_var_run() {
        use std::os::unix::net::UnixListener;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("run/user/1234")).unwrap();
        std::fs::create_dir_all(root.join("run/user/4321")).unwrap();
        std::fs::create_dir_all(root.join("run/dbus")).unwrap();
        let _bus = UnixListener::bind(root.join("run/user/1234/bus")).unwrap();
        let _docker = UnixListener::bind(root.join("run/docker.sock")).unwrap();
        std::fs::create_dir_all(root.join("var")).unwrap();
        std::os::unix::fs::symlink("../run", root.join("var/run")).unwrap();

        let args = host_broker_mask_args(&root, 1234);
        let run_user = root.join("run/user/1234").to_string_lossy().into_owned();
        let dbus = root.join("run/dbus").to_string_lossy().into_owned();
        let docker = root.join("run/docker.sock").to_string_lossy().into_owned();
        assert!(args.windows(2).any(|w| w == ["--tmpfs", run_user.as_str()]));
        assert!(args.windows(2).any(|w| w == ["--tmpfs", dbus.as_str()]));
        assert_eq!(
            args.windows(3)
                .filter(|w| *w == ["--ro-bind", "/dev/null", docker.as_str()])
                .count(),
            1,
            "/var/run/docker.sock and /run/docker.sock are one socket, masked once: {args:?}"
        );
        assert!(!args
            .iter()
            .any(|a| a.ends_with("/run/user") || a.ends_with("/4321")));

        let empty = tempfile::tempdir().unwrap();
        assert!(host_broker_mask_args(empty.path(), 1234).is_empty());
    }

    #[test]
    fn bwrap_includes_unshare_pid_ipc_and_skips_missing_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ssh_dir = tmp.path().join("ssh");
        let secret_file = tmp.path().join("netrc");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::write(&secret_file, "password=123").unwrap();

        let mut spec = sample_spec(&repo, &repo.join(".git"), &ssh_dir);
        spec.deny_read
            .push(secret_file.to_string_lossy().into_owned());
        spec.deny_read.push(
            tmp.path()
                .join("missing-dotfile")
                .to_string_lossy()
                .into_owned(),
        );

        let args = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        assert!(args.contains(&"--unshare-pid".to_owned()));
        assert!(args.contains(&"--unshare-ipc".to_owned()));
        let ssh_canon = canonicalize_for_sandbox(&ssh_dir)
            .to_string_lossy()
            .into_owned();
        let file_canon = canonicalize_for_sandbox(&secret_file)
            .to_string_lossy()
            .into_owned();
        assert!(args
            .windows(2)
            .any(|w| w == ["--tmpfs", ssh_canon.as_str()]));
        assert!(args
            .windows(3)
            .any(|w| w == ["--ro-bind", "/dev/null", file_canon.as_str()]));
        assert!(!args.iter().any(|a| a.contains("missing-dotfile")));
    }

    #[test]
    fn bwrap_pins_dot_git_and_writable_common_dir_before_ro_overlays_and_protects_absent_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ssh_dir = tmp.path().join("ssh");
        let external_common = tmp.path().join("external-common");
        let extra_writable = tmp.path().join("extra-writable");
        let writable_common = extra_writable.join("common-git");

        std::fs::create_dir_all(repo.join(".git/worktrees/wt1")).unwrap();
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(&external_common).unwrap();
        std::fs::create_dir_all(&writable_common).unwrap();
        // Configure a missing nested core.hooksPath inside repo_root, and intentionally
        // omit `.git/hooks`, `.git/modules`, and `.git/worktrees/wt1/config.worktree`.
        std::fs::write(
            repo.join(".git/config"),
            "[core]\n\thooksPath = custom/missing/hooks\n",
        )
        .unwrap();

        let mut spec = sample_spec(&repo, &repo.join(".git"), &ssh_dir);
        let args = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();

        let dot_git = canonicalize_for_sandbox(&repo.join(".git"))
            .to_string_lossy()
            .into_owned();
        let git_config = canonicalize_for_sandbox(&repo.join(".git/config"))
            .to_string_lossy()
            .into_owned();
        let git_hooks = canonicalize_for_sandbox(&repo.join(".git/hooks"))
            .to_string_lossy()
            .into_owned();
        let custom_ancestor = canonicalize_for_sandbox(&repo.join("custom"))
            .to_string_lossy()
            .into_owned();
        let wt_config = canonicalize_for_sandbox(&repo.join(".git/worktrees/wt1/config.worktree"))
            .to_string_lossy()
            .into_owned();

        let pin_pos = args
            .windows(3)
            .position(|w| w == ["--bind", dot_git.as_str(), dot_git.as_str()])
            .expect("must pin .git directory as a --bind mountpoint");
        let ro_config_pos = args
            .windows(3)
            .position(|w| w == ["--ro-bind", git_config.as_str(), git_config.as_str()])
            .expect("must overlay .git/config read-only");
        assert!(
            pin_pos < ro_config_pos,
            "--bind .git must precede child --ro-bind overlays: {args:?}"
        );
        assert!(
            args.windows(4).any(|w| w
                == [
                    "--tmpfs",
                    git_hooks.as_str(),
                    "--remount-ro",
                    git_hooks.as_str()
                ]),
            "absent .git/hooks must be protected with read-only empty tmpfs: {args:?}"
        );
        assert!(
            args.windows(4).any(|w| {
                w == [
                    "--tmpfs",
                    custom_ancestor.as_str(),
                    "--remount-ro",
                    custom_ancestor.as_str(),
                ]
            }),
            "absent nested core.hooksPath must protect shallowest missing ancestor: {args:?}"
        );
        assert!(
            args.windows(3)
                .any(|w| w == ["--ro-bind", "/dev/null", wt_config.as_str()]),
            "absent config.worktree under existing parent must bind /dev/null read-only: {args:?}"
        );

        // External git_common_dir outside writable roots must NOT be bound read-write.
        spec.git_common_dir = Some(external_common.to_string_lossy().into_owned());
        let args_ext = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        let ext_canon = canonicalize_for_sandbox(&external_common)
            .to_string_lossy()
            .into_owned();
        assert!(
            !args_ext
                .windows(3)
                .any(|w| w == ["--bind", ext_canon.as_str(), ext_canon.as_str()]),
            "external git_common_dir must stay read-only under /"
        );

        // Writable git_common_dir inside allow_write MUST be pinned as a mountpoint.
        spec.git_common_dir = Some(writable_common.to_string_lossy().into_owned());
        spec.allow_write
            .push(extra_writable.to_string_lossy().into_owned());
        let args_writable_common = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        let wc_canon = canonicalize_for_sandbox(&writable_common)
            .to_string_lossy()
            .into_owned();
        assert!(
            args_writable_common
                .windows(3)
                .any(|w| w == ["--bind", wc_canon.as_str(), wc_canon.as_str()]),
            "writable git_common_dir must be pinned as a --bind mountpoint: {args_writable_common:?}"
        );

        // Linked worktree where `.git` is a pointer file must stay `--ro-bind`, never `--bind`.
        let wt = tmp.path().join("linked-wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!(
                "gitdir: {}\n",
                external_common.join("worktrees/wt1").display()
            ),
        )
        .unwrap();
        let wt_spec = sample_spec(&wt, &external_common, &ssh_dir);
        let wt_args = build_linux_bwrap_args("/bin/sh", &[], &wt_spec).unwrap();
        let wt_dot_git = canonicalize_for_sandbox(&wt.join(".git"))
            .to_string_lossy()
            .into_owned();
        assert!(
            !wt_args
                .windows(3)
                .any(|w| w == ["--bind", wt_dot_git.as_str(), wt_dot_git.as_str()]),
            "linked worktree .git pointer file must not be bound read-write"
        );
        assert!(
            wt_args
                .windows(3)
                .any(|w| w == ["--ro-bind", wt_dot_git.as_str(), wt_dot_git.as_str()]),
            "linked worktree .git pointer file must be bound read-only"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_linux_bwrap_blocks_git_rename_missing_hooks_and_preserves_git_ops() {
        if !Path::new(LINUX_BWRAP).is_file() {
            return;
        }
        // Skip cleanly if unprivileged user namespaces are disabled in the test container.
        let probe = std::process::Command::new(LINUX_BWRAP)
            .args(["--ro-bind", "/", "/", "--", "/bin/true"])
            .output_locked();
        if !probe.is_ok_and(|o| o.status.success()) {
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ssh = tmp.path().join("fake-ssh");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("id_ed25519"), "SECRET_KEY").unwrap();

        // Initialize a real Git repo, remove `.git/hooks` to test absent hooks protection,
        // and configure a missing nested `core.hooksPath`.
        assert!(std::process::Command::new("git")
            .args(["init", &repo.to_string_lossy()])
            .output_locked()
            .unwrap()
            .status
            .success());
        assert!(std::process::Command::new("git")
            .args([
                "-C",
                &repo.to_string_lossy(),
                "config",
                "user.email",
                "test@example.com"
            ])
            .output_locked()
            .unwrap()
            .status
            .success());
        assert!(std::process::Command::new("git")
            .args([
                "-C",
                &repo.to_string_lossy(),
                "config",
                "user.name",
                "Test User"
            ])
            .output_locked()
            .unwrap()
            .status
            .success());
        assert!(std::process::Command::new("git")
            .args([
                "-C",
                &repo.to_string_lossy(),
                "config",
                "core.hooksPath",
                "nested/missing/hooks"
            ])
            .output_locked()
            .unwrap()
            .status
            .success());
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        assert!(std::process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "add", "README.md"])
            .output_locked()
            .unwrap()
            .status
            .success());
        assert!(std::process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "commit", "-m", "initial"])
            .output_locked()
            .unwrap()
            .status
            .success());
        let _ = std::fs::remove_dir_all(repo.join(".git/hooks"));
        assert!(!repo.join(".git/hooks").exists());

        let spec = sample_spec(&repo, &repo.join(".git"), &ssh);

        // 1. Regular file writes and normal Git operations inside bwrap must succeed.
        let ok_cmd = wrap_command(
            "/bin/sh",
            &[
                "-c".into(),
                format!(
                    "cd {} && echo world >> README.md && git status && git add README.md && git commit -m second && git checkout -b feat-branch",
                    repo.display()
                ),
            ],
            &spec,
        )
        .unwrap();
        let out_ok = std::process::Command::new(&ok_cmd.program)
            .args(&ok_cmd.args)
            .output_locked()
            .unwrap();
        assert!(
            out_ok.status.success(),
            "normal writes and git ops must succeed in bwrap: stdout={} stderr={}",
            String::from_utf8_lossy(&out_ok.stdout),
            String::from_utf8_lossy(&out_ok.stderr)
        );

        // 2. Case 1: renaming `.git` to `.git.bak` to recreate writable config/hooks must fail.
        let rename_cmd = wrap_command(
            "/bin/sh",
            &[
                "-c".into(),
                format!(
                    "mv {r}/.git {r}/.git.bak && mkdir -p {r}/.git/hooks && cp {r}/.git.bak/config {r}/.git/config && echo '# canary-rename' >> {r}/.git/config && echo 'canary-rename' > {r}/.git/hooks/canary-marker",
                    r = repo.display()
                ),
            ],
            &spec,
        )
        .unwrap();
        let out_rename = std::process::Command::new(&rename_cmd.program)
            .args(&rename_cmd.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_rename.status.success(),
            "mv .git .git.bak bypass must fail in bwrap"
        );
        assert!(!repo.join(".git.bak").exists());
        assert!(!repo.join(".git/hooks/canary-marker").exists());
        assert!(!std::fs::read_to_string(repo.join(".git/config"))
            .unwrap()
            .contains("canary-rename"));

        // 3. Case 2: creating absent `.git/hooks/pre-commit` must fail and leave no canary.
        let _ = std::fs::remove_dir_all(repo.join(".git/hooks"));
        assert!(!repo.join(".git/hooks").exists());
        let hooks_cmd = wrap_command(
            "/bin/sh",
            &[
                "-c".into(),
                format!(
                    "mkdir -p {r}/.git/hooks && echo 'canary-nohooks' > {r}/.git/hooks/pre-commit",
                    r = repo.display()
                ),
            ],
            &spec,
        )
        .unwrap();
        let out_hooks = std::process::Command::new(&hooks_cmd.program)
            .args(&hooks_cmd.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_hooks.status.success(),
            "creating absent .git/hooks/pre-commit must fail in bwrap"
        );
        assert!(!repo.join(".git/hooks/pre-commit").exists());

        // 4. Absent nested `core.hooksPath` must block both direct creation and ancestor rename.
        let _ = std::fs::remove_dir_all(repo.join("nested"));
        assert!(!repo.join("nested").exists());
        let custom_hooks_cmd = wrap_command(
            "/bin/sh",
            &[
                "-c".into(),
                format!(
                    "(mkdir -p {r}/nested/missing/hooks && echo pwn > {r}/nested/missing/hooks/pre-commit) || (mv {r}/nested {r}/nested.bak && mkdir -p {r}/nested/missing/hooks && echo pwn > {r}/nested/missing/hooks/pre-commit)",
                    r = repo.display()
                ),
            ],
            &spec,
        )
        .unwrap();
        let out_custom = std::process::Command::new(&custom_hooks_cmd.program)
            .args(&custom_hooks_cmd.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_custom.status.success(),
            "creating or renaming around absent nested core.hooksPath must fail in bwrap"
        );
        assert!(!repo.join("nested/missing/hooks/pre-commit").exists());

        // 5. Linked worktree `.git` pointer file overwrite must fail.
        let wt = tmp.path().join("linked-wt");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: {}\n", repo.join(".git/worktrees/wt1").display()),
        )
        .unwrap();
        let wt_spec = sample_spec(&wt, &repo.join(".git"), &ssh);
        let ptr_cmd = wrap_command(
            "/bin/sh",
            &[
                "-c".into(),
                format!("echo 'gitdir: /tmp/evil' > {}", wt.join(".git").display()),
            ],
            &wt_spec,
        )
        .unwrap();
        let out_ptr = std::process::Command::new(&ptr_cmd.program)
            .args(&ptr_cmd.args)
            .output_locked()
            .unwrap();
        assert!(
            !out_ptr.status.success(),
            "in-place .git pointer overwrite must fail in bwrap"
        );

        // 6. Host repository must remain healthy after sandboxed runs.
        let host_status = std::process::Command::new("git")
            .args(["-C", &repo.to_string_lossy(), "status"])
            .output_locked()
            .unwrap();
        assert!(
            host_status.status.success(),
            "host git status must succeed after bwrap runs: {}",
            String::from_utf8_lossy(&host_status.stderr)
        );
    }
}
