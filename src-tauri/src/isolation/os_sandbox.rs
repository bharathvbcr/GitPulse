// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Step 2: OS-level sandbox wrapper ONLY for sandbox-less providers (`grok`) and raw shells.
//!
//! - macOS: fixed `/usr/bin/sandbox-exec` with generated SBPL profile.
//! - Linux: fixed `/usr/bin/bwrap` (bubblewrap) with `--unshare-pid --unshare-ipc`.
//! - Windows or missing OS binary: fails closed (never degrades silently to unsandboxed).
//! - Provider-owned sandboxes (`ProviderCodex`, `ProviderClaude`, `ProviderAgy`): REFUSED
//!   to guarantee zero Seatbelt/bwrap nesting over provider sandboxes.

use crate::isolation::egress_bridge::{
    EGRESS_BRIDGE_SUBCOMMAND, SANDBOX_EGRESS_BRIDGE_DIR, SANDBOX_EGRESS_BRIDGE_SOCKET,
};
use crate::isolation::git_guard::{self, GitGuard};
use crate::isolation::git_signing_broker::{
    parse_and_validate_broker_endpoint, BrokerEndpointKind,
};
use crate::isolation::policy::{
    expand_protected_git_paths, protected_record_dirs, resolve_core_hooks_path,
    resolve_git_toplevel, valid_bridge_socket_path, EgressMode, IsolationSpawnSpec, SandboxOwner,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Fixed trusted OS sandbox binary paths (never resolved from mutable `PATH`).
pub const MACOS_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
pub const LINUX_BWRAP: &str = "/usr/bin/bwrap";
pub const LINUX_PASTA: &str = "/usr/bin/pasta";
pub const LINUX_SLIRP4NETNS: &str = "/usr/bin/slirp4netns";

/// Fixed, non-writable directories searched in order for Linux sandbox launchers
/// (`bwrap`, `pasta`, `slirp4netns`). Ambient `PATH` is never consulted.
pub const TRUSTED_LINUX_SANDBOX_DIRS: &[&str] = &[
    "/usr/bin",
    "/bin",
    "/usr/local/bin",
    "/run/current-system/sw/bin",
];

/// Explicit operator-configured path overrides for Linux sandbox binaries.
pub const BWRAP_PATH_ENV: &str = "WAYLODE_BWRAP_PATH";
pub const PASTA_PATH_ENV: &str = "WAYLODE_PASTA_PATH";
pub const SLIRP4NETNS_PATH_ENV: &str = "WAYLODE_SLIRP4NETNS_PATH";
const MANVI_BWRAP_PATH_ENV: &str = "MANVI_BWRAP_PATH";
const MANVI_PASTA_PATH_ENV: &str = "MANVI_PASTA_PATH";
const MANVI_SLIRP4NETNS_PATH_ENV: &str = "MANVI_SLIRP4NETNS_PATH";

fn configured_binary_override(primary_env: &str, fallback_env: &str) -> Option<PathBuf> {
    std::env::var(primary_env)
        .ok()
        .or_else(|| std::env::var(fallback_env).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Validates that `path` is an absolute, existing regular file that is
/// executable and not writable by group or others.
pub fn validate_trusted_binary(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!(
            "Fail-closed: sandbox binary '{}' must be an absolute path",
            path.display()
        ));
    }
    let meta = std::fs::metadata(path).map_err(|e| {
        format!(
            "Fail-closed: sandbox binary '{}' is missing or inaccessible: {e}",
            path.display()
        )
    })?;
    if meta.is_dir() {
        return Err(format!(
            "Fail-closed: sandbox binary '{}' is a directory, not an executable file",
            path.display()
        ));
    }
    if !meta.is_file() {
        return Err(format!(
            "Fail-closed: sandbox binary '{}' is not a regular executable file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = meta.permissions().mode() & 0o7777;
        if mode & 0o111 == 0 {
            return Err(format!(
                "Fail-closed: sandbox binary '{}' is not executable (mode {:04o})",
                path.display(),
                mode
            ));
        }
        if mode & 0o022 != 0 {
            return Err(format!(
                "Fail-closed: sandbox binary '{}' is writable by group or others (mode {:04o})",
                path.display(),
                mode
            ));
        }
    }
    Ok(path.to_path_buf())
}

/// Resolves a Linux sandbox binary by checking `configured_path` first (failing
/// closed if set but invalid), then searching `search_dirs` in order. Never
/// consults ambient `PATH`.
pub fn resolve_trusted_sandbox_binary(
    name: &str,
    configured_path: Option<&Path>,
    search_dirs: &[&Path],
) -> Result<PathBuf, String> {
    if let Some(configured) = configured_path.filter(|p| !p.as_os_str().is_empty()) {
        return validate_trusted_binary(configured);
    }
    let mut last_reject: Option<String> = None;
    for dir in search_dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(name);
        match validate_trusted_binary(&candidate) {
            Ok(valid) => return Ok(valid),
            Err(err) => {
                if std::fs::metadata(&candidate).is_ok() {
                    last_reject = Some(err);
                }
            }
        }
    }
    if let Some(reject) = last_reject {
        return Err(reject);
    }
    let dirs = search_dirs
        .iter()
        .map(|d| d.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "Fail-closed: required Linux sandbox binary '{name}' not found in trusted directories ({dirs})"
    ))
}

/// Resolves `bwrap` from operator override (`WAYLODE_BWRAP_PATH` /
/// `MANVI_BWRAP_PATH`) or [`TRUSTED_LINUX_SANDBOX_DIRS`] (never `PATH`).
pub fn resolve_linux_bwrap() -> Result<PathBuf, String> {
    let override_path = configured_binary_override(BWRAP_PATH_ENV, MANVI_BWRAP_PATH_ENV);
    let dirs: Vec<&Path> = TRUSTED_LINUX_SANDBOX_DIRS.iter().map(Path::new).collect();
    resolve_trusted_sandbox_binary("bwrap", override_path.as_deref(), &dirs)
}

/// Resolves `pasta` from operator override (`WAYLODE_PASTA_PATH` /
/// `MANVI_PASTA_PATH`) or [`TRUSTED_LINUX_SANDBOX_DIRS`] (never `PATH`).
pub fn resolve_linux_pasta() -> Result<PathBuf, String> {
    let override_path = configured_binary_override(PASTA_PATH_ENV, MANVI_PASTA_PATH_ENV);
    let dirs: Vec<&Path> = TRUSTED_LINUX_SANDBOX_DIRS.iter().map(Path::new).collect();
    resolve_trusted_sandbox_binary("pasta", override_path.as_deref(), &dirs)
        .map_err(|e| format!("{e} (install the passt package for Linux allowlist egress)"))
}

/// Resolves `slirp4netns` from operator override (`WAYLODE_SLIRP4NETNS_PATH` /
/// `MANVI_SLIRP4NETNS_PATH`) or [`TRUSTED_LINUX_SANDBOX_DIRS`] (never `PATH`).
pub fn resolve_linux_slirp4netns() -> Result<PathBuf, String> {
    let override_path =
        configured_binary_override(SLIRP4NETNS_PATH_ENV, MANVI_SLIRP4NETNS_PATH_ENV);
    let dirs: Vec<&Path> = TRUSTED_LINUX_SANDBOX_DIRS.iter().map(Path::new).collect();
    resolve_trusted_sandbox_binary("slirp4netns", override_path.as_deref(), &dirs)
}

/// Builds unprivileged `pasta` flags that create an isolated user+network
/// namespace forwarding only TCP loopback `proxy_port` to the host egress proxy
/// while leaving the tap interface unconfigured (matching `Manvi/manvi/sandbox/policy.go`).
pub fn build_linux_pasta_args(proxy_port: Option<u16>) -> Vec<String> {
    let port_arg = match proxy_port {
        Some(p) if p > 0 => p.to_string(),
        _ => "none".to_owned(),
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

/// Whether this spec requires Linux `slirp4netns` network namespace isolation
/// to enforce `EgressMode::Allowlist` (when no Unix socket proxy bridge is configured).
pub fn requires_slirp4netns(spec: &IsolationSpawnSpec) -> bool {
    spec.owner == SandboxOwner::WaylodeBwrap
        && spec.egress.mode == EgressMode::Allowlist
        && spec.egress_proxy_bridge_socket.is_none()
}

/// Probe result for Linux OS containment backends (`bwrap`, `pasta`, and native
/// Landlock + seccomp-bpf).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxContainmentProbe {
    pub bwrap_path: Option<PathBuf>,
    pub bwrap_usable: bool,
    pub bwrap_reason: Option<String>,
    pub pasta_path: Option<PathBuf>,
    pub pasta_usable: bool,
    pub pasta_reason: Option<String>,
    pub landlock_abi: Option<u32>,
    pub helper_path: Option<PathBuf>,
    pub running_as_root: bool,
}

/// Probes the current Linux host for trusted `bwrap` / `pasta` binaries (with
/// live user-namespace validation) and kernel Landlock ABI support.
pub fn probe_linux_containment() -> LinuxContainmentProbe {
    use crate::isolation::landlock;

    let bwrap_path = landlock::find_trusted_linux_binary("bwrap");
    let (bwrap_usable, bwrap_reason) = match &bwrap_path {
        Some(path) => match landlock::probe_bwrap_live(path) {
            Ok(()) => (true, None),
            Err(reason) => (false, Some(reason)),
        },
        None => (
            false,
            Some("bwrap not found in trusted non-writable directories".to_owned()),
        ),
    };

    let pasta_path = landlock::find_trusted_linux_binary("pasta");
    let (pasta_usable, pasta_reason) = match &pasta_path {
        Some(path) => match landlock::probe_pasta_live(path) {
            Ok(()) => (true, None),
            Err(reason) => (false, Some(reason)),
        },
        None => (
            false,
            Some("pasta not found in trusted non-writable directories".to_owned()),
        ),
    };

    let landlock_abi = landlock::probe_landlock_abi();
    let helper_path = landlock::resolve_landlock_helper_path().ok();
    let running_as_root = landlock::process_runs_as_root();

    LinuxContainmentProbe {
        bwrap_path,
        bwrap_usable,
        bwrap_reason,
        pasta_path,
        pasta_usable,
        pasta_reason,
        landlock_abi,
        helper_path,
        running_as_root,
    }
}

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
    if !spec.scoped_git_signing {
        // Keep local commits working inside OS sandboxes where SSH_AUTH_SOCK
        // and GPG_AGENT_INFO are stripped; signing happens on the host after
        // fetch/review via `resign_and_push_lane_on_host`.
        env.push(("GIT_CONFIG_COUNT".to_owned(), "1".to_owned()));
        env.push(("GIT_CONFIG_KEY_0".to_owned(), "commit.gpgsign".to_owned()));
        env.push(("GIT_CONFIG_VALUE_0".to_owned(), "false".to_owned()));
    }
    // On Linux `WaylodeBwrap` with a Unix bridge socket, the in-sandbox
    // `egress-bridge` binds `127.0.0.1:<port>` inside the private netns and
    // exports `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` itself.
    if spec.owner == SandboxOwner::WaylodeBwrap
        && spec.egress.mode == EgressMode::Allowlist
        && spec.egress_proxy_bridge_socket.is_some()
    {
        return env;
    }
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

/// [`protected_record_dirs`] of the repository that `spec` starts a session in.
fn record_dirs(spec: &IsolationSpawnSpec) -> Vec<PathBuf> {
    protected_record_dirs(
        spec.repo_root.as_deref().map(Path::new),
        spec.git_common_dir.as_deref().map(Path::new),
    )
}

/// Makes the `gitpulse` folder of the shared Git directory when it is not there yet. The
/// macOS profile denies everything below a missing folder that is above a protected path, and
/// the claims and locks that a session writes are in this one. Where it cannot be made it
/// stays denied, so the session has less and never more.
fn make_shared_state_folder(records: &[PathBuf]) {
    for folder in records.iter().filter_map(|dir| dir.parent()) {
        let Some(common) = folder.parent().filter(|_| folder.ends_with("gitpulse")) else {
            continue;
        };
        if !folder.exists() {
            if let Err(error) = crate::fs_entry::make_dir_inside(common, folder) {
                log::warn!(target: "isolation", "{error}");
            }
        }
    }
}

fn collect_effective_deny_write(spec: &IsolationSpawnSpec) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = spec.deny_write.iter().map(PathBuf::from).collect();
    out.extend(record_dirs(spec));
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        let common = spec.git_common_dir.as_deref().map(Path::new);
        out.extend(expand_protected_git_paths(&toplevel, common));
    }
    let mut seen = BTreeSet::new();
    out.retain(|p| seen.insert(canonicalize_for_sandbox(p)));
    out
}

/// The folders a session may write: the checkout and what the policy adds.
fn writable_roots(spec: &IsolationSpawnSpec) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(repo) = &spec.repo_root {
        roots.push(resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo)));
        roots.push(PathBuf::from(repo));
    }
    roots.extend(spec.allow_write.iter().map(PathBuf::from));
    let mut seen = BTreeSet::new();
    roots
        .iter()
        .map(|root| canonicalize_for_sandbox(root))
        .filter(|root| seen.insert(root.clone()))
        .collect()
}

/// The repository's shared Git directory, as the launch named it or as the checkout has it.
fn common_git_dir(spec: &IsolationSpawnSpec) -> Option<PathBuf> {
    let named = spec.git_common_dir.as_ref().map(PathBuf::from);
    let own = || {
        let repo = Path::new(spec.repo_root.as_deref()?);
        let toplevel = resolve_git_toplevel(repo).unwrap_or_else(|| repo.to_path_buf());
        Some(toplevel.join(".git")).filter(|dir| dir.is_dir())
    };
    named.or_else(own).map(|dir| canonicalize_for_sandbox(&dir))
}

/// Seatbelt rules against new repositories below the folders in `roots`, and against new
/// worktrees of this one: git outside the sandbox would use the settings they bring. The
/// repository's own Git directory stays writable. Temporary folders are not in `roots`.
fn deny_new_git_entries(spec: &IsolationSpawnSpec, roots: &[PathBuf]) -> String {
    let literal = |path: &Path| -> String {
        let mut out = String::new();
        for ch in path.to_string_lossy().chars() {
            match ch {
                // A quote would end the pattern.
                '"' => out.push('.'),
                c if c.is_ascii_punctuation() && !matches!(c, '/' | '-' | '_') => {
                    out.push('\\');
                    out.push(c);
                }
                c => out.push(c),
            }
        }
        out
    };
    let mut rules = String::from("; New repositories and worktrees\n");
    for root in roots {
        rules.push_str(&format!(
            "(deny file-write* (regex #\"^{}/.+/[.][gG][iI][tT](/|$)\"))\n",
            literal(root)
        ));
    }
    if let Some(common) = common_git_dir(spec) {
        if roots.iter().any(|root| common.starts_with(root)) {
            let escaped = escape_sbpl_string(&common.to_string_lossy());
            rules.push_str(&format!("(allow file-write* (subpath \"{escaped}\"))\n"));
        }
        rules.push_str(&format!(
            "(deny file-write-create (regex #\"^{}/[wW][oO][rR][kK][tT][rR][eE][eE][sS](/[^/]+)?$\"))\n",
            literal(&common)
        ));
        rules.push_str(&format!(
            "(deny file-write-unlink (regex #\"^{}/[wW][oO][rR][kK][tT][rR][eE][eE][sS]$\"))\n",
            literal(&common)
        ));
    }
    rules
}

/// How `spec`'s protected paths are to be held; see [`git_guard`](crate::isolation::git_guard).
fn plan_git_guard(spec: &IsolationSpawnSpec, writable: &[PathBuf]) -> Result<GitGuard, String> {
    let mut git_paths = Vec::new();
    let mut folders = record_dirs(spec);
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        let common = spec.git_common_dir.as_deref().map(Path::new);
        git_paths = expand_protected_git_paths(&toplevel, common);
        folders.extend(resolve_core_hooks_path(&toplevel, common));
    }
    git_guard::check_commondirs(&git_paths)?;
    let mut protected = git_paths.clone();
    protected.extend(folders.iter().cloned());
    // The folder of worktrees is Waylode's own to hold, not a setting of the person's.
    git_paths.extend(common_git_dir(spec).map(|common| common.join("worktrees")));
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        let named = git_guard::named_by_settings(&toplevel, writable)?;
        protected.extend(named.files);
        protected.extend(named.hooks.iter().cloned());
        folders.extend(named.hooks);
        let entries = crate::repository_trust::contained::git_entries(&toplevel)
            .map_err(|why| format!("Fail-closed: cannot list nested repositories: {why}"))?;
        protected.extend(
            entries
                .into_iter()
                .filter(|entry| writable.iter().any(|root| entry.starts_with(root))),
        );
    }
    protected.extend(spec.deny_write.iter().map(PathBuf::from));
    Ok(git_guard::plan(&protected, &git_paths, &folders, writable))
}

/// Builds a macOS Seatbelt SBPL profile from an [`IsolationSpawnSpec`].
///
/// Note on Threat Model: uses `(allow default)` with explicit `(deny file-write*)`
/// outside `repo_root` / `allow_write` / temp dirs, explicit `(deny file-write*
/// file-write-unlink file-link file-clone ...)` over `.git` pointer files, `.git/hooks`,
/// `.git/config`, `<git-common-dir>`, and `core.hooksPath`, `(deny file-read* ...)` over
/// protected credential paths, `(deny file-clone ...)` over the folders above those,
/// `(deny file-mount)`, `(deny job-creation)`, `(deny lsopen)` and
/// `(deny appleevent-send)`, and `(deny network*)` (covering both IP and AF_UNIX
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

    let mut writable = writable_roots(spec);
    writable.push(PathBuf::from("/private/tmp"));
    writable.push(PathBuf::from("/private/var/folders"));
    make_shared_state_folder(&record_dirs(spec));
    let guard = plan_git_guard(spec, &writable)?;
    let mut deny_write_paths = collect_effective_deny_write(spec);
    // A link is a name of its own: denying writes to what it leads to does not stop it being
    // replaced. So is a folder that does not exist yet above a protected path.
    deny_write_paths.extend(guard.links.iter().cloned());
    deny_write_paths.extend(guard.read_only.iter().cloned());
    deny_write_paths.extend(guard.absent.iter().map(|(path, _)| path.clone()));
    deny_write_paths.extend(guard.pins.iter().filter(|pin| !pin.exists()).cloned());
    let denied: Vec<PathBuf> = deny_write_paths
        .iter()
        .map(|path| {
            if guard.links.contains(path) {
                path.clone()
            } else {
                canonicalize_for_sandbox(path)
            }
        })
        .collect();
    sbpl.push_str(&deny_new_git_entries(spec, &writable_roots(spec)));
    if !denied.is_empty() {
        sbpl.push_str("(deny file-write* file-write-unlink file-link file-clone\n");
        for path in &denied {
            let escaped = escape_sbpl_string(&path.to_string_lossy());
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
    // And every other folder above a protected path, up to and including the writable folder it
    // is in: `.git/worktrees/<name>`, the checkout, and what lies between the checkout and a
    // writable folder above it. The rules name paths, so each of these has to keep its own.
    // A writable folder with nothing protected in it, such as the temporary one, is not held.
    // The same goes for the folders above a path that is not to be read.
    let hidden = spec
        .deny_read
        .iter()
        .map(|path| canonicalize_for_sandbox(Path::new(path)));
    for path in denied.iter().cloned().chain(hidden) {
        for above in path.ancestors().skip(1) {
            if writable.iter().any(|root| above.starts_with(root))
                && !protected_parents.iter().any(|known| known == above)
            {
                protected_parents.push(above.to_path_buf());
            }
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

    if !spec.deny_read.is_empty() {
        sbpl.push_str("(deny file-read* file-write* file-link file-clone\n");
        for path in &spec.deny_read {
            let canon = canonicalize_for_sandbox(Path::new(path));
            let escaped = escape_sbpl_string(&canon.to_string_lossy());
            sbpl.push_str(&format!("  (subpath \"{escaped}\")\n"));
            sbpl.push_str(&format!("  (literal \"{escaped}\")\n"));
        }
        sbpl.push_str(")\n");
        // A clone copies a whole folder in one step and asks about that folder alone, so the
        // folders above a hidden path cannot be cloned, wherever they are.
        let above: BTreeSet<PathBuf> = spec
            .deny_read
            .iter()
            .map(|path| canonicalize_for_sandbox(Path::new(path)))
            .flat_map(|path| {
                path.ancestors()
                    .skip(1)
                    .map(Path::to_path_buf)
                    .collect::<Vec<_>>()
            })
            .collect();
        sbpl.push_str("(deny file-clone\n");
        for folder in &above {
            let escaped = escape_sbpl_string(&folder.to_string_lossy());
            sbpl.push_str(&format!("  (literal \"{escaped}\")\n"));
        }
        sbpl.push_str(")\n");
    }

    // Every rule here goes by a path, so what a path leads to may not change meanwhile: no
    // volume, disk image or snapshot is mounted from inside.
    sbpl.push_str("(deny file-mount)\n");

    // The Keychain daemon answers a same-user process that asks for an item
    // whose access list trusts it (anything made by `/usr/bin/security`, which
    // any lane can run). Without the lookup no keychain call can complete, so a
    // lane cannot read a stored secret whoever created it. Checked against
    // `security find-generic-password -w` on a throwaway keychain: denying
    // `com.apple.securityd.xpc` or `com.apple.secd` alone did not block it.
    sbpl.push_str("(deny mach-lookup (global-name \"com.apple.SecurityServer\"))\n");

    // The profile covers a session's own child processes. One that launchd,
    // LaunchServices or another app starts for it is not a child, so the session
    // may not ask for that. `open` fails here, for a web address too, so a tool
    // that signs in through the browser has to print the address instead.
    sbpl.push_str("(deny job-creation)\n");
    sbpl.push_str("(deny lsopen)\n");
    sbpl.push_str("(deny appleevent-send)\n");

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
        EgressMode::Open => {
            // Even under Open IP egress, deny outbound AF_UNIX sockets so
            // sandboxed lanes cannot connect to host SSH/GPG/Docker sockets.
            sbpl.push_str("(deny network-outbound (remote unix-socket))\n");
            // macOS resolves names over this one socket, so without it every
            // lookup fails while IP egress is open. The last match wins.
            sbpl.push_str(
                "(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n",
            );
        }
    }

    // Opt-in scoped Git signing broker: allow ONLY the single validated per-lane
    // Unix socket path or loopback port. When disabled, emit no extra rule and
    // keep all Unix sockets denied under DenyAll/Allowlist.
    if spec.scoped_git_signing {
        if let Some(raw_endpoint) = spec.signing_broker_endpoint.as_deref() {
            match parse_and_validate_broker_endpoint(raw_endpoint)? {
                BrokerEndpointKind::UnixSocket(sock_path) => {
                    let escaped = escape_sbpl_string(&sock_path.to_string_lossy());
                    sbpl.push_str(&format!(
                        "(allow network-outbound (remote unix-socket (path-literal \"{escaped}\")))\n"
                    ));
                }
                BrokerEndpointKind::LoopbackTcp { port } => {
                    sbpl.push_str(&format!(
                        "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
                    ));
                }
            }
        }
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

/// The folders where Waylode's own sockets are, the terminal host's and the
/// daemon's among them. A peer with the same uid is served there, so a contained
/// session that reached one could ask the host for a shell that is not contained.
///
/// Under `/run/user/<uid>` only while `XDG_RUNTIME_DIR` says so: without it they
/// are in the state folder, and `WAYLODE_RUNTIME_DIR` or `WAYLODE_HOME` puts them
/// anywhere. `path_layout::lock_dir` is where a host started without
/// `XDG_RUNTIME_DIR` has them when this process has it set.
///
/// A folder that a writable root is in is left out: masked, it would hide the
/// checkout. The terminal host's own folder is named besides, so it still counts.
#[cfg(unix)]
fn own_socket_dirs(writable: &[PathBuf]) -> Vec<PathBuf> {
    use crate::path_layout::{lock_dir, runtime_dir};
    use crate::terminal::host::{default_dir, earlier_dirs};
    let earlier = earlier_dirs();
    let mut dirs: Vec<PathBuf> = [runtime_dir(), lock_dir(), default_dir()]
        .into_iter()
        .flatten()
        .chain(earlier.dirs)
        .chain(earlier.unusable.into_iter().map(|(dir, _)| dir))
        .collect();
    dirs.retain(|dir| {
        let dir = canonicalize_for_sandbox(dir);
        !writable.iter().any(|root| root.starts_with(&dir))
    });
    dirs
}

/// Windows has no bwrap and no terminal host.
#[cfg(not(unix))]
fn own_socket_dirs(_writable: &[PathBuf]) -> Vec<PathBuf> {
    Vec::new()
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
/// masked once. `own` ([`own_socket_dirs`]) gets an empty tmpfs too. A path that
/// does not exist is skipped: bwrap cannot create a mount point under the
/// read-only root and would abort the launch.
fn host_broker_mask_args(root: &Path, uid: u32, own: &[PathBuf]) -> Vec<String> {
    let at = |rel: &str| root.join(rel.trim_start_matches('/'));
    let dirs = [at(&format!("run/user/{uid}")), at("run/dbus")];
    let sockets = [at("var/run/docker.sock"), at("run/docker.sock")];
    let mut seen = BTreeSet::new();
    let mut args = Vec::new();
    for dir in dirs.iter().chain(own) {
        let canon = canonicalize_for_sandbox(dir);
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

/// Resolves the `waylode-ptyd` executable used to run the in-sandbox
/// `egress-bridge` inside Linux `bwrap --unshare-net`.
#[cfg(unix)]
fn resolve_egress_bridge_binary() -> Result<PathBuf, String> {
    if let Ok(path) = crate::insights::bundled_binary_compat(
        crate::terminal::host::BINARY_ENV,
        crate::terminal::host::LEGACY_BINARY_ENV,
        crate::terminal::host::BINARY,
    ) {
        return Ok(path);
    }
    if let Ok(exe) = std::env::current_exe() {
        if exe
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == crate::terminal::host::BINARY)
            && exe.is_file()
        {
            return Ok(exe);
        }
    }
    Err(format!(
        "Fail-closed: required egress bridge binary '{}' could not be located",
        crate::terminal::host::BINARY
    ))
}

/// Windows has no bwrap and no `waylode-ptyd`, so there is no bridge to find. An error, not
/// a guessed path: a launch that asks for the bridge is refused, never run without it.
#[cfg(not(unix))]
fn resolve_egress_bridge_binary() -> Result<PathBuf, String> {
    Err("Fail-closed: the sandbox egress bridge is unavailable on this platform".into())
}

/// Validates that `spec.egress_proxy_bridge_socket` names an existing Unix
/// domain socket on the host and returns its canonical path.
fn verify_host_bridge_socket(spec: &IsolationSpawnSpec) -> Result<PathBuf, String> {
    let raw = spec
        .egress_proxy_bridge_socket
        .as_deref()
        .and_then(valid_bridge_socket_path)
        .ok_or_else(|| {
            "Fail-closed: Linux bwrap Allowlist sandbox requires a valid egress proxy bridge socket"
                .to_owned()
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt as _;
        let meta = std::fs::symlink_metadata(raw).map_err(|e| {
            format!(
                "Fail-closed: egress proxy bridge socket '{}' is unavailable: {e}",
                raw.display()
            )
        })?;
        if !meta.file_type().is_socket() {
            return Err(format!(
                "Fail-closed: egress proxy bridge path '{}' is not a Unix domain socket",
                raw.display()
            ));
        }
    }
    Ok(canonicalize_for_sandbox(raw))
}

/// Builds `/usr/bin/bwrap` argv for Linux Contained mode (`--unshare-pid --unshare-ipc
/// --cap-drop ALL`).
///
/// Under `EgressMode::DenyAll`, passes `--unshare-net`. Under
/// `EgressMode::Allowlist` with a host Unix bridge socket configured, passes
/// `--unshare-net`, fails closed unless that socket and the `waylode-ptyd`
/// bridge binary are present, bind-mounts only that socket at
/// [`SANDBOX_EGRESS_BRIDGE_SOCKET`], and wraps the command in
/// `waylode-ptyd egress-bridge`. Without a bridge socket, Allowlist requires a
/// valid egress proxy port and leaves the network namespace to the outer
/// `pasta` wrapper (this entry point does not unshare it itself).
pub fn build_linux_bwrap_args(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
) -> Result<Vec<String>, String> {
    build_linux_bwrap_args_inner(program, args, spec, false, None, None)
}

/// Builds `/usr/bin/bwrap` argv for Linux Contained mode, optionally wiring
/// `--info-fd` and `--block-fd` for `slirp4netns` Allowlist attachment.
pub fn build_linux_bwrap_args_with_fds(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    info_fd: Option<i32>,
    block_fd: Option<i32>,
) -> Result<Vec<String>, String> {
    build_linux_bwrap_args_inner(program, args, spec, true, info_fd, block_fd)
}

// Its only users are the unix and Linux tests below.
#[cfg(all(test, unix))]
fn build_linux_bwrap_args_with_bridge<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    resolve_bridge: F,
) -> Result<Vec<String>, String>
where
    F: FnOnce() -> Result<PathBuf, String>,
{
    build_linux_bwrap_args_with_fds_and_bridge(
        program,
        args,
        spec,
        None,
        None,
        true,
        resolve_bridge,
    )
}

fn build_linux_bwrap_args_inner(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    unshare_net_for_allowlist: bool,
    info_fd: Option<i32>,
    block_fd: Option<i32>,
) -> Result<Vec<String>, String> {
    build_linux_bwrap_args_with_fds_and_bridge(
        program,
        args,
        spec,
        info_fd,
        block_fd,
        unshare_net_for_allowlist,
        resolve_egress_bridge_binary,
    )
}

fn build_linux_bwrap_args_with_fds_and_bridge<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    info_fd: Option<i32>,
    block_fd: Option<i32>,
    unshare_net_for_allowlist: bool,
    resolve_bridge: F,
) -> Result<Vec<String>, String>
where
    F: FnOnce() -> Result<PathBuf, String>,
{
    let mut bwrap = vec![
        "--die-with-parent".to_owned(),
        "--new-session".to_owned(),
        "--unshare-pid".to_owned(),
        "--unshare-ipc".to_owned(),
        // bwrap keeps root's capabilities unless told otherwise. It does its own mounts
        // before it lets go of them, and the network is attached from outside.
        "--cap-drop".to_owned(),
        "ALL".to_owned(),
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

    let repo_toplevel = spec.repo_root.as_deref().map(|repo| {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        canonicalize_for_sandbox(&toplevel)
    });
    if let Some(canon) = &repo_toplevel {
        if canon.exists() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--bind".to_owned(), s.clone(), s]);
        }
    }
    for extra in &spec.allow_write {
        let canon = canonicalize_for_sandbox(Path::new(extra));
        if canon.exists() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--bind".to_owned(), s.clone(), s]);
        }
    }
    // The read-only binds below protect paths inside `.git`. Every folder above one is bound
    // onto itself first: a mount point cannot be renamed, so none can be moved aside for
    // another. They stay writable, because commits need it. After every writable root, because
    // `allow_write` names the repository again and a later bind of the root, or of a
    // directory above it, covers these.
    let writable = writable_roots(spec);
    let mut registry = spec.clone();
    // New worktrees are as good as new settings, so the folder that lists them is read-only.
    // The ones already in it are mounted over it, writable, because they are worked in.
    let worktrees = common_git_dir(spec).map(|common| common.join("worktrees"));
    registry.deny_write.extend(
        worktrees
            .iter()
            .map(|dir| dir.to_string_lossy().into_owned()),
    );
    let mut guard = plan_git_guard(&registry, &writable)?;
    if let Some(link) = guard.links.first() {
        return Err(format!(
            "Fail-closed: {} is a symbolic link that a contained session could replace, and bwrap cannot hold a link in place. Replace it with the folder it points to, or start an uncontained session.",
            link.display()
        ));
    }
    guard.place_stand_ins()?;
    let reopens = |pin: &Path| {
        let closed = |path: &&PathBuf| pin.starts_with(path) && Some(*path) != worktrees.as_ref();
        guard.read_only.iter().any(|path| closed(&path)) || (worktrees.as_deref() == Some(pin))
    };
    let mut mounts: Vec<(&PathBuf, &str)> = guard
        .pins
        .iter()
        .filter(|pin| pin.is_dir() && !reopens(pin))
        .map(|pin| (pin, "--bind"))
        .chain(guard.read_only.iter().map(|path| (path, "--ro-bind")))
        .collect();
    // Outermost first: a mount covers the ones made below it before.
    mounts.sort_by_key(|(path, _)| path.components().count());
    for (path, how) in mounts {
        let s = path.to_string_lossy().into_owned();
        bwrap.extend([how.to_owned(), s.clone(), s]);
    }

    bwrap.extend(host_broker_mask_args(
        Path::new("/"),
        host_uid(),
        &own_socket_dirs(&writable),
    ));

    // Mask protected home directories (`~/.ssh`, `~/.aws`, ...) and regular secret files,
    // skipping nonexistent paths so bwrap never aborts on absent optional dotfiles.
    for path in &spec.deny_read {
        let canon = canonicalize_for_sandbox(Path::new(path));
        if canon.is_dir() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--tmpfs".to_owned(), s]);
        } else if canon.is_file() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--ro-bind".to_owned(), "/dev/null".to_owned(), s]);
        }
    }

    // Opt-in scoped Git signing broker: bind-mount ONLY the single validated
    // per-lane Unix socket path (validated against symlinks and traversal).
    // All host keyring / D-Bus / Docker sockets remain masked.
    if spec.scoped_git_signing {
        if let Some(raw_endpoint) = spec.signing_broker_endpoint.as_deref() {
            if let BrokerEndpointKind::UnixSocket(sock_path) =
                parse_and_validate_broker_endpoint(raw_endpoint)?
            {
                if sock_path.starts_with("/tmp/") {
                    if let Some(parent) = sock_path.parent() {
                        bwrap.extend(["--dir".to_owned(), parent.to_string_lossy().into_owned()]);
                    }
                }
                let s = sock_path.to_string_lossy().into_owned();
                bwrap.extend(["--bind".to_owned(), s.clone(), s]);
            }
        }
    }

    match spec.egress.mode {
        EgressMode::DenyAll => {
            bwrap.push("--unshare-net".to_owned());
            bwrap.push("--".to_owned());
            bwrap.push(program.to_owned());
            bwrap.extend(args.iter().cloned());
        }
        EgressMode::Allowlist => {
            if spec.egress_proxy_bridge_socket.is_some() {
                let host_sock = verify_host_bridge_socket(spec)?;
                let bridge_bin = resolve_bridge()?;
                let bridge_canon = canonicalize_for_sandbox(&bridge_bin);
                bwrap.push("--unshare-net".to_owned());
                bwrap.extend([
                    "--dir".to_owned(),
                    SANDBOX_EGRESS_BRIDGE_DIR.to_owned(),
                    "--bind".to_owned(),
                    host_sock.to_string_lossy().into_owned(),
                    SANDBOX_EGRESS_BRIDGE_SOCKET.to_owned(),
                ]);
                bwrap.push("--".to_owned());
                bwrap.push(bridge_canon.to_string_lossy().into_owned());
                bwrap.push(EGRESS_BRIDGE_SUBCOMMAND.to_owned());
                bwrap.push("--socket".to_owned());
                bwrap.push(SANDBOX_EGRESS_BRIDGE_SOCKET.to_owned());
                bwrap.push("--".to_owned());
                bwrap.push(program.to_owned());
                bwrap.extend(args.iter().cloned());
            } else {
                // Without a bridge socket, both `pasta` and `slirp4netns` require a
                // valid host loopback egress proxy port; fail closed before
                // constructing namespace flags.
                spec.egress_proxy_addr
                    .as_deref()
                    .and_then(crate::isolation::policy::proxy_port)
                    .filter(|&p| p > 0)
                    .ok_or_else(|| {
                        "Fail-closed: Linux Allowlist sandbox requires an egress proxy bridge socket or a valid egress proxy port (1..65535)"
                            .to_owned()
                    })?;
                if unshare_net_for_allowlist {
                    // Unshare user + network namespaces so slirp4netns can attach from the
                    // host via `/proc/<child_pid>/ns/{user,net}`.
                    bwrap.extend([
                        "--unshare-user".to_owned(),
                        "--uid".to_owned(),
                        "0".to_owned(),
                        "--gid".to_owned(),
                        "0".to_owned(),
                        "--unshare-net".to_owned(),
                    ]);
                    if let Some(fd) = info_fd {
                        bwrap.extend(["--info-fd".to_owned(), fd.to_string()]);
                    }
                    if let Some(fd) = block_fd {
                        bwrap.extend(["--block-fd".to_owned(), fd.to_string()]);
                    }
                }
                bwrap.push("--".to_owned());
                bwrap.push(program.to_owned());
                bwrap.extend(args.iter().cloned());
            }
        }
        EgressMode::Open => {
            bwrap.push("--".to_owned());
            bwrap.push(program.to_owned());
            bwrap.extend(args.iter().cloned());
        }
    }

    Ok(bwrap)
}

fn default_sandbox_binary_resolver(name: &str) -> Result<PathBuf, String> {
    match name {
        "sandbox-exec" => {
            let p = Path::new(MACOS_SANDBOX_EXEC);
            if p.is_file() {
                Ok(p.to_path_buf())
            } else {
                Err(format!(
                    "Fail-closed: required macOS sandbox binary '{MACOS_SANDBOX_EXEC}' is missing"
                ))
            }
        }
        "bwrap" => resolve_linux_bwrap(),
        "pasta" => resolve_linux_pasta(),
        "slirp4netns" => resolve_linux_slirp4netns(),
        other => Err(format!("Fail-closed: unknown sandbox binary '{other}'")),
    }
}

/// Builds `waylode-hook sandbox-exec --policy-json <json> -- <program> <args...>`
/// argv for native Linux Landlock + seccomp-bpf containment.
///
/// Fails closed if `EgressMode::Allowlist` is requested (Landlock alone cannot
/// confine TCP egress to a localhost proxy port) or if any `deny_read` secret
/// path overlaps an allowed Landlock root (Requirement 6).
pub fn build_linux_landlock_args(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
) -> Result<Vec<String>, String> {
    if spec.egress.mode == EgressMode::Allowlist {
        return Err(
            "Fail-closed: Linux Landlock cannot isolate TCP egress to the localhost allowlist proxy; install pasta + bwrap with working user namespaces or use a Tier 2 OCI container runtime"
                .to_owned(),
        );
    }

    let mut rw_paths = Vec::new();
    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        rw_paths.push(canonicalize_for_sandbox(&toplevel));
        let repo_canon = canonicalize_for_sandbox(Path::new(repo));
        if !rw_paths.contains(&repo_canon) {
            rw_paths.push(repo_canon);
        }
    }
    for extra in &spec.allow_write {
        rw_paths.push(canonicalize_for_sandbox(Path::new(extra)));
    }
    let tmp = PathBuf::from("/tmp");
    if tmp.exists() {
        rw_paths.push(tmp);
    }

    // A Landlock rule allows a folder and everything in it, and access is granted when any
    // rule on the way to a file grants it, so nothing inside a writable folder can be kept
    // read-only (docs.kernel.org/userspace-api/landlock.html, "Layers of file path access
    // rights"). Hooks and settings inside `.git` would be the session's to write.
    if plan_git_guard(spec, &rw_paths)?.is_needed(&rw_paths) {
        return Err(format!(
            "Fail-closed: this repository cannot be contained here. Only Landlock is available, and it cannot keep .git/hooks and .git/config read-only inside a folder the session may write. Contained sessions need bubblewrap (bwrap): install it, and if the system blocks it, allow it to create user namespaces. On Ubuntu 23.10 and later AppArmor blocks that; add a profile for {LINUX_BWRAP} that allows userns, which is safer than turning kernel.apparmor_restrict_unprivileged_userns off for every program. An uncontained session is a separate choice in Settings, Agents, Runtime isolation level."
        ));
    }

    let denied_read: Vec<PathBuf> = spec.deny_read.iter().map(PathBuf::from).collect();
    let policy = crate::isolation::landlock::build_landlock_policy_for_paths(
        &rw_paths,
        &[],
        &denied_read,
        spec.egress.mode == EgressMode::DenyAll,
    )?;
    let policy_json = serde_json::to_string(&policy)
        .map_err(|e| format!("Fail-closed: serialize Landlock policy: {e}"))?;

    let mut argv = Vec::with_capacity(5 + args.len());
    argv.push(crate::isolation::landlock::SANDBOX_EXEC_SUBCOMMAND.to_owned());
    argv.push("--policy-json".to_owned());
    argv.push(policy_json);
    argv.push("--".to_owned());
    argv.push(program.to_owned());
    argv.extend(args.iter().cloned());
    Ok(argv)
}

/// Deterministic Linux containment wrapper parameterized by a [`LinuxContainmentProbe`].
///
/// - Under `EgressMode::Allowlist`: requires live `pasta` + `bwrap` (never falls
///   back to Landlock alone, since Landlock cannot confine TCP egress to the
///   localhost proxy port).
/// - Under `EgressMode::Open` or `EgressMode::DenyAll`: prefers live `bwrap`,
///   and falls back to native Landlock + seccomp-bpf when user namespaces are
///   unavailable (e.g., Ubuntu 24.04 AppArmor `apparmor_restrict_unprivileged_userns=1`)
///   and the kernel supports Landlock ABI >= 1.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn wrap_linux_command_with_probe(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    probe: &LinuxContainmentProbe,
) -> Result<OsSandboxCommand, String> {
    if spec.owner.is_provider_owned() {
        return Err(format!(
            "Refusing OS sandbox wrap: provider '{}' owns containment ({}); never nest Seatbelt/bwrap.",
            spec.provider.as_deref().unwrap_or("unknown"),
            spec.owner.as_str()
        ));
    }
    if spec.owner != SandboxOwner::WaylodeBwrap {
        return Err(format!(
            "Invalid sandbox owner '{}' on Linux",
            spec.owner.as_str()
        ));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let env = build_os_sandbox_env(spec);
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let env = Vec::new();

    if spec.egress.mode == EgressMode::Allowlist {
        if spec.egress_proxy_bridge_socket.is_some() {
            let bwrap_path = probe
                .bwrap_path
                .as_ref()
                .filter(|_| probe.bwrap_usable)
                .ok_or_else(|| {
                    format!(
                        "Fail-closed: Linux Allowlist egress bridge requires working bwrap; bwrap unavailable ({})",
                        probe.bwrap_reason.as_deref().unwrap_or("missing or userns blocked")
                    )
                })?;
            let wrapped_args = build_linux_bwrap_args(program, args, spec)?;
            return Ok(OsSandboxCommand {
                program: bwrap_path.to_string_lossy().into_owned(),
                args: wrapped_args,
                owner: SandboxOwner::WaylodeBwrap,
                profile_summary: "bwrap+egress-bridge".to_owned(),
                env,
                env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
            });
        }
        let port = spec
            .egress_proxy_addr
            .as_deref()
            .and_then(crate::isolation::policy::proxy_port)
            .ok_or_else(|| {
                "Fail-closed: Linux Allowlist sandbox requires an egress proxy address with a port"
                    .to_owned()
            })?;
        let bwrap_path = probe
            .bwrap_path
            .as_ref()
            .filter(|_| probe.bwrap_usable)
            .ok_or_else(|| {
                format!(
                    "Fail-closed: Linux Allowlist egress requires working bwrap + pasta (or a Tier 2 OCI container runtime); bwrap unavailable ({})",
                    probe.bwrap_reason.as_deref().unwrap_or("missing or userns blocked")
                )
            })?;
        let pasta_path = probe
            .pasta_path
            .as_ref()
            .filter(|_| probe.pasta_usable)
            .ok_or_else(|| {
                format!(
                    "Fail-closed: Linux Allowlist egress requires working pasta + bwrap (or a Tier 2 OCI container runtime); pasta unavailable ({})",
                    probe.pasta_reason.as_deref().unwrap_or("missing or userns blocked")
                )
            })?;
        let bwrap_args = build_linux_bwrap_args_inner(program, args, spec, false, None, None)?;
        let mut pasta_args = crate::isolation::landlock::build_pasta_args(port);
        pasta_args.push("--".to_owned());
        pasta_args.push(bwrap_path.to_string_lossy().into_owned());
        pasta_args.extend(bwrap_args);
        return Ok(OsSandboxCommand {
            program: pasta_path.to_string_lossy().into_owned(),
            args: pasta_args,
            owner: SandboxOwner::WaylodeBwrap,
            profile_summary: format!("pasta+bwrap(port={port})"),
            env,
            env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
        });
    }

    if probe.bwrap_usable {
        if let Some(bwrap_path) = &probe.bwrap_path {
            let wrapped_args = build_linux_bwrap_args(program, args, spec)?;
            return Ok(OsSandboxCommand {
                program: bwrap_path.to_string_lossy().into_owned(),
                args: wrapped_args,
                owner: SandboxOwner::WaylodeBwrap,
                profile_summary: "bwrap".to_owned(),
                env,
                env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
            });
        }
    }

    if let Some(abi) = probe.landlock_abi.filter(|v| *v >= 1) {
        crate::isolation::landlock::check_landlock_not_root(probe.running_as_root)?;
        let helper_path = probe.helper_path.as_ref().ok_or_else(|| {
            "Fail-closed: Linux Landlock helper binary (`waylode-hook`) could not be resolved"
                .to_owned()
        })?;
        let wrapped_args = build_linux_landlock_args(program, args, spec)?;
        return Ok(OsSandboxCommand {
            program: helper_path.to_string_lossy().into_owned(),
            args: wrapped_args,
            owner: SandboxOwner::WaylodeBwrap,
            profile_summary: format!("landlock(abi=v{abi})+seccomp"),
            env,
            env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
        });
    }

    Err(format!(
        "Fail-closed: Linux containment unavailable (bwrap: {}; Landlock ABI unavailable)",
        probe.bwrap_reason.as_deref().unwrap_or("missing")
    ))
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
    wrap_command_with_fds(program, args, spec, None, None)
}

/// Like [`wrap_command`], but threads optional Linux `bwrap` `--info-fd` and `--block-fd`
/// descriptors for `slirp4netns` Allowlist attachment.
pub fn wrap_command_with_fds(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    info_fd: Option<i32>,
    block_fd: Option<i32>,
) -> Result<OsSandboxCommand, String> {
    #[cfg(target_os = "linux")]
    {
        if info_fd.is_some() || block_fd.is_some() {
            return wrap_command_with_resolver_and_fds(
                program,
                args,
                spec,
                default_sandbox_binary_resolver,
                info_fd,
                block_fd,
            );
        }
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
        let probe = probe_linux_containment();
        wrap_linux_command_with_probe(program, args, spec, &probe)
    }
    #[cfg(not(target_os = "linux"))]
    {
        wrap_command_with_resolver_and_fds(
            program,
            args,
            spec,
            default_sandbox_binary_resolver,
            info_fd,
            block_fd,
        )
    }
}

#[cfg(test)]
pub(crate) fn wrap_command_with_binary_check<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    binary_exists: F,
) -> Result<OsSandboxCommand, String>
where
    F: Fn(&str) -> bool,
{
    wrap_command_with_resolver_and_fds(
        program,
        args,
        spec,
        |name| match name {
            "sandbox-exec" => {
                if binary_exists(MACOS_SANDBOX_EXEC) {
                    Ok(PathBuf::from(MACOS_SANDBOX_EXEC))
                } else {
                    Err(format!(
                        "Fail-closed: required macOS sandbox binary '{MACOS_SANDBOX_EXEC}' is missing"
                    ))
                }
            }
            "bwrap" => {
                if binary_exists(LINUX_BWRAP) {
                    Ok(PathBuf::from(LINUX_BWRAP))
                } else {
                    Err(format!(
                        "Fail-closed: required Linux bubblewrap binary '{LINUX_BWRAP}' is missing"
                    ))
                }
            }
            "pasta" => {
                if binary_exists(LINUX_PASTA) {
                    Ok(PathBuf::from(LINUX_PASTA))
                } else {
                    Err(format!(
                        "Fail-closed: required Linux pasta binary '{LINUX_PASTA}' is missing (install the passt package for Linux allowlist egress)"
                    ))
                }
            }
            "slirp4netns" => {
                if binary_exists(LINUX_SLIRP4NETNS) {
                    Ok(PathBuf::from(LINUX_SLIRP4NETNS))
                } else {
                    Err(format!(
                        "Fail-closed: required Linux slirp4netns binary '{LINUX_SLIRP4NETNS}' is missing"
                    ))
                }
            }
            other => Err(format!("Fail-closed: unknown sandbox binary '{other}'")),
        },
        None,
        None,
    )
}

/// Only the Linux pasta+bwrap test injects binary paths this way.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn wrap_command_with_resolver<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    resolve_binary: F,
) -> Result<OsSandboxCommand, String>
where
    F: Fn(&str) -> Result<PathBuf, String>,
{
    wrap_command_with_resolver_and_fds(program, args, spec, resolve_binary, None, None)
}

fn wrap_command_with_resolver_and_fds<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    resolve_binary: F,
    info_fd: Option<i32>,
    block_fd: Option<i32>,
) -> Result<OsSandboxCommand, String>
where
    F: Fn(&str) -> Result<PathBuf, String>,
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
        let _ = (info_fd, block_fd);
        if spec.owner != SandboxOwner::WaylodeSeatbelt {
            return Err(format!(
                "Invalid sandbox owner '{}' on macOS",
                spec.owner.as_str()
            ));
        }
        let launcher = resolve_binary("sandbox-exec")?;
        let profile = build_macos_sbpl_profile(spec)?;
        let mut wrapped_args = Vec::with_capacity(3 + args.len());
        wrapped_args.push("-p".to_owned());
        wrapped_args.push(profile.clone());
        wrapped_args.push(program.to_owned());
        wrapped_args.extend(args.iter().cloned());
        Ok(OsSandboxCommand {
            program: launcher.to_string_lossy().into_owned(),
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
        let bwrap_path = resolve_binary("bwrap")?;
        // A per-session Unix bridge socket takes precedence: `bwrap --unshare-net`
        // with only that socket bind-mounted enforces the allowlist in the kernel
        // without `pasta` or `slirp4netns` (fails closed if the socket or the
        // `waylode-ptyd` bridge binary is absent).
        if spec.egress.mode == EgressMode::Allowlist && spec.egress_proxy_bridge_socket.is_some() {
            let bwrap_args = build_linux_bwrap_args_inner(program, args, spec, true, None, None)?;
            return Ok(OsSandboxCommand {
                program: bwrap_path.to_string_lossy().into_owned(),
                args: bwrap_args,
                owner: SandboxOwner::WaylodeBwrap,
                profile_summary: "bwrap+egress-bridge".to_owned(),
                env: build_os_sandbox_env(spec),
                env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
            });
        }
        if spec.egress.mode == EgressMode::Allowlist {
            let port = spec
                .egress_proxy_addr
                .as_deref()
                .and_then(crate::isolation::policy::proxy_port)
                .filter(|&p| p > 0)
                .ok_or_else(|| {
                    "Fail-closed: Linux Allowlist sandbox requires a valid egress proxy port (1..65535)"
                        .to_owned()
                })?;
            // When the caller wires `--info-fd`/`--block-fd` pipes, attach via `slirp4netns`.
            if info_fd.is_some() || block_fd.is_some() {
                resolve_binary("slirp4netns")?;
                let bwrap_args =
                    build_linux_bwrap_args_inner(program, args, spec, true, info_fd, block_fd)?;
                return Ok(OsSandboxCommand {
                    program: bwrap_path.to_string_lossy().into_owned(),
                    args: bwrap_args,
                    owner: SandboxOwner::WaylodeBwrap,
                    profile_summary: "bwrap+slirp4netns".to_owned(),
                    env: build_os_sandbox_env(spec),
                    env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
                });
            }
            // Otherwise prefer `pasta+bwrap`, falling back to `bwrap+slirp4netns` if only
            // `slirp4netns` is installed, and failing closed when neither is available.
            match resolve_binary("pasta") {
                Ok(pasta_path) => {
                    let bwrap_args =
                        build_linux_bwrap_args_inner(program, args, spec, false, None, None)?;
                    let mut wrapped_args = build_linux_pasta_args(Some(port));
                    wrapped_args.push("--".to_owned());
                    wrapped_args.push(bwrap_path.to_string_lossy().into_owned());
                    wrapped_args.extend(bwrap_args);
                    return Ok(OsSandboxCommand {
                        program: pasta_path.to_string_lossy().into_owned(),
                        args: wrapped_args,
                        owner: SandboxOwner::WaylodeBwrap,
                        profile_summary: "pasta+bwrap".to_owned(),
                        env: build_os_sandbox_env(spec),
                        env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
                    });
                }
                Err(pasta_err) => match resolve_binary("slirp4netns") {
                    Ok(_) => {
                        let bwrap_args =
                            build_linux_bwrap_args_inner(program, args, spec, true, None, None)?;
                        return Ok(OsSandboxCommand {
                            program: bwrap_path.to_string_lossy().into_owned(),
                            args: bwrap_args,
                            owner: SandboxOwner::WaylodeBwrap,
                            profile_summary: "bwrap+slirp4netns".to_owned(),
                            env: build_os_sandbox_env(spec),
                            env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
                        });
                    }
                    Err(slirp_err) => {
                        return Err(format!(
                            "Fail-closed: Linux allowlist egress requires 'pasta' or '{LINUX_SLIRP4NETNS}' ({pasta_err}; {slirp_err})"
                        ));
                    }
                },
            }
        }
        let bwrap_args = build_linux_bwrap_args_inner(program, args, spec, false, None, None)?;
        Ok(OsSandboxCommand {
            program: bwrap_path.to_string_lossy().into_owned(),
            args: bwrap_args,
            owner: SandboxOwner::WaylodeBwrap,
            profile_summary: "bwrap".to_owned(),
            env: build_os_sandbox_env(spec),
            env_remove: SANDBOX_STRIPPED_ENV_VARS.to_vec(),
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (program, args, resolve_binary, info_fd, block_fd);
        Err("Fail-closed: OS-level sandbox is unsupported on this platform".into())
    }
}

/// Parses `child-pid` from the JSON payload written by `bwrap --info-fd`.
pub fn parse_bwrap_info_child_pid(raw: &[u8]) -> Result<u32, String> {
    let value: serde_json::Value = serde_json::from_slice(raw)
        .map_err(|e| format!("Fail-closed: invalid bwrap --info-fd JSON: {e}"))?;
    let pid = value
        .get("child-pid")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| "Fail-closed: bwrap --info-fd JSON missing child-pid".to_owned())?;
    u32::try_from(pid)
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| format!("Fail-closed: invalid bwrap child-pid {pid}"))
}

#[cfg(target_os = "linux")]
mod linux_slirp4netns {
    use super::{parse_bwrap_info_child_pid, resolve_linux_slirp4netns};
    use crate::isolation::policy::proxy_port;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::process::CommandExt as _;
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Default startup timeout for `bwrap --info-fd` and `slirp4netns --ready-fd`.
    pub const DEFAULT_SLIRP4NETNS_TIMEOUT: Duration = Duration::from_secs(10);

    fn create_cloexec_pipe() -> Result<(OwnedFd, OwnedFd), String> {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: `fds` is a valid 2-element array for `pipe2`.
        let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
        if rc != 0 {
            return Err(format!(
                "Fail-closed: pipe2 failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: both descriptors were freshly created by `pipe2`.
        unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
    }

    fn clear_cloexec(fd: RawFd) -> Result<(), String> {
        // SAFETY: `fcntl(F_GETFD/F_SETFD)` on a live descriptor is safe.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags < 0 {
                return Err(format!(
                    "Fail-closed: fcntl(F_GETFD) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            if libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(format!(
                    "Fail-closed: fcntl(F_SETFD) failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(())
    }

    fn read_fd_until_eof_with_timeout(fd: RawFd, timeout: Duration) -> Result<Vec<u8>, String> {
        let deadline = Instant::now() + timeout;
        let mut out = Vec::new();
        let mut buf = [0u8; 512];
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Fail-closed: timed out waiting for pipe data".to_owned());
            }
            let wait_ms = remaining.as_millis().min(i32::MAX as u128) as libc::c_int;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` points to one valid `pollfd`.
            let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("Fail-closed: poll failed: {err}"));
            }
            if rc == 0 {
                return Err("Fail-closed: timed out waiting for pipe data".to_owned());
            }
            // SAFETY: `buf` is a valid writable slice.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(format!("Fail-closed: read failed: {err}"));
            }
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&buf[..n as usize]);
            if out.len() > 16 * 1024 {
                return Err("Fail-closed: bwrap --info-fd payload exceeded 16 KiB".to_owned());
            }
        }
    }

    /// Pipe pair coordinating `bwrap --info-fd` and `--block-fd` startup with `slirp4netns`.
    pub struct BwrapSlirpPipes {
        info_read: OwnedFd,
        info_write: Option<OwnedFd>,
        block_read: Option<OwnedFd>,
        block_write: Option<OwnedFd>,
    }

    impl BwrapSlirpPipes {
        /// Creates `O_CLOEXEC` pipes for `bwrap --info-fd` and `--block-fd`.
        pub fn new() -> Result<Self, String> {
            let (info_read, info_write) = create_cloexec_pipe()?;
            let (block_read, block_write) = create_cloexec_pipe()?;
            Ok(Self {
                info_read,
                info_write: Some(info_write),
                block_read: Some(block_read),
                block_write: Some(block_write),
            })
        }

        pub fn info_write_fd(&self) -> RawFd {
            self.info_write
                .as_ref()
                .expect("info_write open before spawn")
                .as_raw_fd()
        }

        pub fn block_read_fd(&self) -> RawFd {
            self.block_read
                .as_ref()
                .expect("block_read open before spawn")
                .as_raw_fd()
        }

        /// Clears `FD_CLOEXEC` on the child-side descriptors immediately before `spawn`
        /// (must be called under `procguard::with_inheritance_lock`).
        pub fn make_child_ends_inheritable(&self) -> Result<(), String> {
            clear_cloexec(self.info_write_fd())?;
            clear_cloexec(self.block_read_fd())?;
            Ok(())
        }

        /// Closes the parent's copies of child-side descriptors immediately after `spawn`.
        pub fn close_child_ends(&mut self) {
            self.info_write.take();
            self.block_read.take();
        }

        fn unblock_child(&mut self) -> Result<(), String> {
            if let Some(write_fd) = self.block_write.take() {
                let mut file = std::fs::File::from(write_fd);
                file.write_all(b"1")
                    .map_err(|e| format!("Fail-closed: failed to unblock bwrap child: {e}"))?;
            }
            Ok(())
        }
    }

    struct Slirp4netnsState {
        child: Child,
        registration: crate::procguard::Registration,
        exit_write: Option<OwnedFd>,
        bridge_shutdown: Option<std::sync::mpsc::Sender<()>>,
        bridge_handle: Option<std::thread::JoinHandle<()>>,
    }

    /// RAII guard owning the supervised `/usr/bin/slirp4netns` sidecar and guest-to-host
    /// egress proxy bridge. Dropping or calling [`Slirp4netnsGuard::stop`] terminates and
    /// reaps the sidecar so no orphaned `slirp4netns` process remains.
    pub struct Slirp4netnsGuard {
        pid: u32,
        state: Mutex<Option<Slirp4netnsState>>,
    }

    impl Slirp4netnsGuard {
        /// Returns the OS PID of the supervised `slirp4netns` sidecar process.
        pub fn child_pid(&self) -> u32 {
            self.pid
        }

        /// Terminates the proxy bridge and `slirp4netns` sidecar and reaps the child.
        pub fn stop(&self) {
            let Some(mut state) = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            else {
                return;
            };
            if let Some(tx) = state.bridge_shutdown.take() {
                let _ = tx.send(());
            }
            // Closing `--exit-fd` asks `slirp4netns` to shut down cleanly.
            state.exit_write.take();
            let _ = state
                .registration
                .stop_and_reap(&mut state.child, Duration::from_millis(500));
            if let Some(handle) = state.bridge_handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for Slirp4netnsGuard {
        fn drop(&mut self) {
            self.stop();
        }
    }

    /// Enters `child_pid`'s user and network namespaces in a single-threaded forked
    /// helper (using only async-signal-safe syscalls after `fork`), removes the default
    /// `tap0` route as defense-in-depth, binds `127.0.0.1:<port>` inside the sandbox
    /// netns, and returns the listening socket to the host via `SCM_RIGHTS`.
    fn bind_guest_proxy_listener_in_netns(
        child_pid: u32,
        port: u16,
    ) -> Result<TcpListener, String> {
        let user_ns = std::ffi::CString::new(format!("/proc/{child_pid}/ns/user"))
            .map_err(|e| format!("Fail-closed: invalid userns path: {e}"))?;
        let net_ns = std::ffi::CString::new(format!("/proc/{child_pid}/ns/net"))
            .map_err(|e| format!("Fail-closed: invalid netns path: {e}"))?;

        let mut sv = [0 as libc::c_int; 2];
        // SAFETY: `sv` is a valid 2-element array for `socketpair`.
        if unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
                0,
                sv.as_mut_ptr(),
            )
        } != 0
        {
            return Err(format!(
                "Fail-closed: socketpair failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: both descriptors were freshly created by `socketpair`.
        let (sv_parent, sv_child) =
            unsafe { (OwnedFd::from_raw_fd(sv[0]), OwnedFd::from_raw_fd(sv[1])) };

        // SAFETY: the child branch performs only async-signal-safe libc syscalls and `_exit`.
        let helper_pid = unsafe { libc::fork() };
        if helper_pid < 0 {
            return Err(format!(
                "Fail-closed: fork for guest netns proxy bind failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if helper_pid == 0 {
            // Child process (single-threaded): safe to call `setns(CLONE_NEWUSER)`.
            unsafe {
                libc::close(sv_parent.as_raw_fd());
                let user_fd = libc::open(user_ns.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
                if user_fd < 0 {
                    libc::_exit(10);
                }
                let net_fd = libc::open(net_ns.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
                if net_fd < 0 {
                    libc::_exit(11);
                }
                if libc::setns(user_fd, libc::CLONE_NEWUSER) != 0 {
                    libc::_exit(12);
                }
                if libc::setns(net_fd, libc::CLONE_NEWNET) != 0 {
                    libc::_exit(13);
                }
                libc::close(user_fd);
                libc::close(net_fd);

                // Defense-in-depth: remove default IPv4 route on `tap0` so not even
                // host-local non-loopback interface IPs can be dialed over `tap0`.
                let ctl = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
                if ctl >= 0 {
                    let mut rt: libc::rtentry = std::mem::zeroed();
                    rt.rt_dst.sa_family = libc::AF_INET as libc::sa_family_t;
                    rt.rt_genmask.sa_family = libc::AF_INET as libc::sa_family_t;
                    rt.rt_flags = libc::RTF_UP as libc::c_ushort;
                    let _ = libc::ioctl(ctl, libc::SIOCDELRT as libc::Ioctl, &rt);
                    libc::close(ctl);
                }

                let sock = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
                if sock < 0 {
                    libc::_exit(14);
                }
                let one: libc::c_int = 1;
                let _ = libc::setsockopt(
                    sock,
                    libc::SOL_SOCKET,
                    libc::SO_REUSEADDR,
                    (&raw const one).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                let mut addr: libc::sockaddr_in = std::mem::zeroed();
                addr.sin_family = libc::AF_INET as libc::sa_family_t;
                addr.sin_port = port.to_be();
                addr.sin_addr = libc::in_addr {
                    s_addr: u32::from_be_bytes([127, 0, 0, 1]).to_be(),
                };
                if libc::bind(
                    sock,
                    (&raw const addr).cast::<libc::sockaddr>(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                ) != 0
                {
                    libc::_exit(15);
                }
                if libc::listen(sock, 128) != 0 {
                    libc::_exit(16);
                }

                let mut byte = [1u8; 1];
                let mut iov = libc::iovec {
                    iov_base: byte.as_mut_ptr().cast(),
                    iov_len: 1,
                };
                let cmsg_space =
                    libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as libc::c_uint) as usize;
                let mut cmsg_buf = [0u8; 64];
                if cmsg_space > cmsg_buf.len() {
                    libc::_exit(17);
                }
                let mut msg: libc::msghdr = std::mem::zeroed();
                msg.msg_iov = &mut iov;
                msg.msg_iovlen = 1;
                msg.msg_control = cmsg_buf.as_mut_ptr().cast();
                msg.msg_controllen = cmsg_space as _;
                let cmsg = libc::CMSG_FIRSTHDR(&msg);
                if cmsg.is_null() {
                    libc::_exit(18);
                }
                (*cmsg).cmsg_level = libc::SOL_SOCKET;
                (*cmsg).cmsg_type = libc::SCM_RIGHTS;
                (*cmsg).cmsg_len =
                    libc::CMSG_LEN(std::mem::size_of::<RawFd>() as libc::c_uint) as _;
                std::ptr::copy_nonoverlapping(
                    (&raw const sock).cast::<u8>(),
                    libc::CMSG_DATA(cmsg),
                    std::mem::size_of::<RawFd>(),
                );
                if libc::sendmsg(sv_child.as_raw_fd(), &msg, 0) < 0 {
                    libc::_exit(19);
                }
                libc::close(sock);
                libc::_exit(0);
            }
        }

        // Parent process: close child end, receive FD, and reap helper.
        drop(sv_child);
        let mut byte = [0u8; 1];
        let mut iov = libc::iovec {
            iov_base: byte.as_mut_ptr().cast(),
            iov_len: 1,
        };
        let mut cmsg_buf = [0u8; 64];
        let mut received_fd: Option<RawFd> = None;
        // SAFETY: `msg` and its buffers are valid for the duration of `recvmsg`.
        let recv_rc = unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = cmsg_buf.as_mut_ptr().cast();
            msg.msg_controllen = cmsg_buf.len() as _;
            let n = libc::recvmsg(sv_parent.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
            if n > 0 {
                let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
                while !cmsg.is_null() {
                    if (*cmsg).cmsg_level == libc::SOL_SOCKET
                        && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                    {
                        let mut fd: RawFd = -1;
                        std::ptr::copy_nonoverlapping(
                            libc::CMSG_DATA(cmsg),
                            (&raw mut fd).cast::<u8>(),
                            std::mem::size_of::<RawFd>(),
                        );
                        if fd >= 0 {
                            received_fd = Some(fd);
                            break;
                        }
                    }
                    cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
                }
            }
            n
        };

        let mut status: libc::c_int = 0;
        // SAFETY: waiting on the helper PID we just forked.
        unsafe {
            while libc::waitpid(helper_pid, &mut status, 0) < 0 {
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    break;
                }
            }
        }

        if recv_rc <= 0 || !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0 {
            if let Some(fd) = received_fd {
                // SAFETY: clean up leaked fd on error path.
                unsafe {
                    libc::close(fd);
                }
            }
            let code = if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                -1
            };
            return Err(format!(
                "Fail-closed: failed to bind guest egress proxy listener in child netns (helper exit {code})"
            ));
        }

        let fd = received_fd
            .ok_or_else(|| "Fail-closed: guest netns helper returned no socket fd".to_owned())?;
        // SAFETY: `fd` is a valid listening `AF_INET` TCP socket received via `SCM_RIGHTS`.
        Ok(unsafe { TcpListener::from_raw_fd(fd) })
    }

    fn spawn_proxy_bridge_thread(
        guest_listener: TcpListener,
        host_proxy_addr: SocketAddr,
    ) -> Result<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>), String> {
        guest_listener
            .set_nonblocking(true)
            .map_err(|e| format!("Fail-closed: set_nonblocking on guest listener failed: {e}"))?;
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let handle = crate::supervisor::spawn_one_of_many(
            "slirp4netns-proxy-bridge",
            "sandbox network bridge",
            move || {
                let raw_fd = guest_listener.as_raw_fd();
                loop {
                    if stop_rx.try_recv().is_ok() {
                        break;
                    }
                    let mut pfd = libc::pollfd {
                        fd: raw_fd,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: `pfd` points to one valid `pollfd`.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 100) };
                    if rc <= 0 {
                        continue;
                    }
                    while let Ok((guest_stream, _)) = guest_listener.accept() {
                        let _ = guest_stream.set_nonblocking(false);
                        let target = host_proxy_addr;
                        let _ = crate::supervisor::spawn_one_of_many(
                            "slirp4netns-proxy-conn",
                            "sandbox network connection",
                            move || {
                                let Ok(host_stream) = TcpStream::connect(target) else {
                                    return;
                                };
                                let (Ok(mut g_r), Ok(mut h_w)) =
                                    (guest_stream.try_clone(), host_stream.try_clone())
                                else {
                                    return;
                                };
                                let (mut g_w, mut h_r) = (guest_stream, host_stream);
                                std::thread::scope(|both| {
                                    both.spawn(|| {
                                        let _ = std::io::copy(&mut g_r, &mut h_w);
                                        let _ = h_w.shutdown(std::net::Shutdown::Write);
                                    });
                                    let _ = std::io::copy(&mut h_r, &mut g_w);
                                    let _ = g_w.shutdown(std::net::Shutdown::Write);
                                });
                            },
                        );
                    }
                }
            },
        )
        .map_err(|e| format!("Fail-closed: failed to spawn proxy bridge thread: {e}"))?;
        Ok((stop_tx, handle))
    }

    /// Attaches `/usr/bin/slirp4netns` to a newly spawned `bwrap` child, waits for `tap0`
    /// readiness, exposes only the host `egress_proxy.rs` port inside the child netns,
    /// and unblocks `bwrap` via `--block-fd`.
    ///
    /// Fails closed on any timeout, early exit, or configuration failure.
    pub fn attach_slirp4netns(
        mut pipes: BwrapSlirpPipes,
        proxy_addr: &str,
        timeout: Duration,
    ) -> Result<Slirp4netnsGuard, String> {
        let port = proxy_port(proxy_addr).ok_or_else(|| {
            "Fail-closed: an Allowlist sandbox needs an egress proxy address with a port".to_owned()
        })?;
        let host_proxy_addr = SocketAddr::from(([127, 0, 0, 1], port));

        let info_bytes = read_fd_until_eof_with_timeout(pipes.info_read.as_raw_fd(), timeout)?;
        if info_bytes.is_empty() {
            return Err(
                "Fail-closed: bwrap exited before reporting child PID on --info-fd".to_owned(),
            );
        }
        let child_pid = parse_bwrap_info_child_pid(&info_bytes)?;

        let (ready_read, ready_write) = create_cloexec_pipe()?;
        let (exit_read, exit_write) = create_cloexec_pipe()?;
        let ready_write_fd = ready_write.as_raw_fd();
        let exit_read_fd = exit_read.as_raw_fd();

        let slirp_bin = resolve_linux_slirp4netns()?;
        let mut cmd = Command::new(&slirp_bin);
        cmd.args([
            "--configure",
            "--disable-host-loopback",
            "--disable-dns",
            "--enable-sandbox",
            "--outbound-addr=127.0.0.1",
            "--ready-fd",
            &ready_write_fd.to_string(),
            "--exit-fd",
            &exit_read_fd.to_string(),
            &child_pid.to_string(),
            "tap0",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

        // SAFETY: `clear_cloexec` calls only `fcntl(F_GETFD/F_SETFD)`, which is
        // async-signal-safe in `pre_exec`.
        unsafe {
            cmd.pre_exec(move || {
                clear_cloexec(ready_write_fd).map_err(std::io::Error::other)?;
                clear_cloexec(exit_read_fd).map_err(std::io::Error::other)?;
                Ok(())
            });
        }

        let (mut slirp_child, registration) =
            crate::procguard::spawn(&mut cmd, "slirp4netns", crate::procguard::Ownership::Owned)
                .map_err(|e| {
                    format!(
                        "Fail-closed: failed to spawn '{}': {e}",
                        slirp_bin.display()
                    )
                })?;
        let slirp_pid = slirp_child.id();
        drop(ready_write);
        drop(exit_read);

        let ready_bytes = read_fd_until_eof_with_timeout(ready_read.as_raw_fd(), timeout);
        let ready_ok = matches!(&ready_bytes, Ok(bytes) if bytes == b"1");
        if !ready_ok {
            let _ = registration.stop_and_reap(&mut slirp_child, Duration::ZERO);
            let mut stderr_msg = String::new();
            if let Some(mut err) = slirp_child.stderr.take() {
                let _ = err.read_to_string(&mut stderr_msg);
            }
            let detail = match ready_bytes {
                Ok(bytes) => format!(
                    "exited before configuring tap0 (ready={:?}, stderr={})",
                    String::from_utf8_lossy(&bytes),
                    stderr_msg.trim()
                ),
                Err(e) => format!("{e} (stderr={})", stderr_msg.trim()),
            };
            return Err(format!("Fail-closed: slirp4netns startup failed: {detail}"));
        }

        let guest_listener = match bind_guest_proxy_listener_in_netns(child_pid, port) {
            Ok(listener) => listener,
            Err(e) => {
                let _ = registration.stop_and_reap(&mut slirp_child, Duration::ZERO);
                return Err(e);
            }
        };

        let (bridge_shutdown, bridge_handle) =
            match spawn_proxy_bridge_thread(guest_listener, host_proxy_addr) {
                Ok(bridge) => bridge,
                Err(e) => {
                    let _ = registration.stop_and_reap(&mut slirp_child, Duration::ZERO);
                    return Err(e);
                }
            };

        let guard = Slirp4netnsGuard {
            pid: slirp_pid,
            state: Mutex::new(Some(Slirp4netnsState {
                child: slirp_child,
                registration,
                exit_write: Some(exit_write),
                bridge_shutdown: Some(bridge_shutdown),
                bridge_handle: Some(bridge_handle),
            })),
        };

        if let Err(e) = pipes.unblock_child() {
            guard.stop();
            return Err(e);
        }

        Ok(guard)
    }
}

#[cfg(target_os = "linux")]
pub use linux_slirp4netns::{
    attach_slirp4netns, BwrapSlirpPipes, Slirp4netnsGuard, DEFAULT_SLIRP4NETNS_TIMEOUT,
};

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
            egress_proxy_bridge_socket: None,
            degraded_reason: None,
            slirp4netns_verified: false,
            scoped_git_signing: false,
            signing_broker_endpoint: None,
            scrub_agent_credentials: false,
        }
    }

    /// Puts the state folder where a person's is. The tests' own is in a temporary folder,
    /// which a contained session may write, and there the records in it have to be held.
    fn state_of_a_person(
        serial: &crate::test_support::env::EnvGuard,
    ) -> crate::test_support::env::EnvBinding<'_> {
        crate::test_support::env::bind_env(serial).set(
            crate::path_layout::WAYLODE_STATE_DIR_ENV,
            "/home/someone/.local/state/waylode",
        )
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
                egress_proxy_bridge_socket: None,
                degraded_reason: None,
                slirp4netns_verified: false,
                scoped_git_signing: false,
                signing_broker_endpoint: None,
                scrub_agent_credentials: false,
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
        #[cfg(target_os = "macos")]
        {
            let wrapped = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| true).unwrap();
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
        #[cfg(target_os = "linux")]
        {
            // Linux WaylodeBwrap Allowlist fails closed without a Unix bridge socket
            // when neither `pasta` nor `slirp4netns` is available to enforce it.
            let err =
                wrap_command_with_binary_check("/bin/sh", &[], &spec, |bin| bin == LINUX_BWRAP)
                    .unwrap_err();
            assert!(err.contains("Fail-closed"), "{err}");

            let sock_path = tmp.path().join("egress.sock");
            let _listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
            let fake_ptyd = tmp.path().join("waylode-ptyd");
            std::fs::write(&fake_ptyd, "#!/bin/sh\n").unwrap();
            spec.egress_proxy_bridge_socket = Some(sock_path.to_string_lossy().into_owned());
            let serial = crate::test_support::env::env_serial();
            let _env = crate::test_support::env::bind_env(&serial)
                .set(crate::terminal::host::BINARY_ENV, fake_ptyd.as_os_str());
            let wrapped = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| true).unwrap();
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
            // No proxy address: the bridge inside the sandbox exports its own.
            // Only the switch that lets commits work without the signing agent.
            let set = |key: &str, value: &str| (key.to_owned(), value.to_owned());
            assert_eq!(
                wrapped.env,
                [
                    set("GIT_CONFIG_COUNT", "1"),
                    set("GIT_CONFIG_KEY_0", "commit.gpgsign"),
                    set("GIT_CONFIG_VALUE_0", "false"),
                ]
            );
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let wrapped = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| true);
            assert_eq!(
                wrapped.unwrap_err(),
                "Fail-closed: OS-level sandbox is unsupported on this platform"
            );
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

    /// What launchd, LaunchServices or another app starts for a session does not
    /// carry the session's profile, so the session may not ask for it, whatever
    /// its network rules are.
    #[test]
    fn macos_profile_keeps_programs_a_session_starts_inside_the_profile() {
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
            for operation in ["job-creation", "lsopen", "appleevent-send"] {
                assert!(
                    sbpl.lines()
                        .any(|line| line == format!("(deny {operation})")),
                    "{mode:?} profile must deny {operation}:\n{sbpl}"
                );
                assert!(
                    !sbpl.contains(&format!("(allow {operation}")),
                    "{mode:?} profile allows {operation} again:\n{sbpl}"
                );
            }
        }
    }

    /// The same through the real Seatbelt, with an app that only writes a file.
    /// Where an app cannot be opened at all, as without a login session, it says
    /// so: a refusal there would prove nothing.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_seatbelt_session_cannot_open_an_app() {
        use crate::engine::process::capture_command;
        use crate::test_support::env::wait_until;
        use std::os::unix::fs::PermissionsExt as _;
        use std::time::Duration;

        const LSREGISTER: &str = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister";
        const LIMIT: Duration = Duration::from_secs(20);

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let started = root.join("started");
        let app = root.join("Probe.app");
        let program = app.join("Contents/MacOS/probe");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
                 <key>CFBundleIdentifier</key><string>invalid.waylode.test.probe-{}</string>\
                 <key>CFBundleExecutable</key><string>probe</string>\
                 <key>CFBundlePackageType</key><string>APPL</string>\
                 <key>LSBackgroundOnly</key><true/></dict></plist>\n",
                std::process::id()
            ),
        )
        .unwrap();
        std::fs::write(
            &program,
            format!("#!/bin/sh\n: > '{}'\n", started.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let app = app.to_string_lossy().into_owned();
        let mut spec = sample_spec(&repo, &repo.join(".git"), &root.join("ssh"));
        spec.egress.mode = EgressMode::DenyAll;
        let wrapped = wrap_command(
            "/usr/bin/open",
            &["-g".into(), "-n".into(), app.clone()],
            &spec,
        )
        .unwrap();
        let run = |args: &[String]| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            capture_command(&wrapped.program, &args, None, LIMIT, &[])
        };

        // First the same profile without the rule, to know that the rule is what refuses.
        let mut without_rule = wrapped.args.clone();
        without_rule[1] = without_rule[1].replace("(deny lsopen)\n", "");
        let control = run(&without_rule);
        let opens = control.as_ref().is_ok_and(|output| output.success)
            && wait_until(LIMIT, || started.exists());
        let refused = opens.then(|| {
            std::fs::remove_file(&started).unwrap();
            let output = run(&wrapped.args);
            let ran = wait_until(Duration::from_secs(3), || started.exists());
            (output, ran)
        });
        // LaunchServices remembers an app it was shown; it should not keep this one.
        let _ = capture_command(LSREGISTER, &["-u", &app], None, LIMIT, &[]);

        let Some((output, ran)) = refused else {
            eprintln!(
                "NOT CHECKED: this machine opens no app, so whether a contained session can was not tested ({})",
                match control {
                    Ok(output) => output.stderr_text(),
                    Err(error) => error.message().to_owned(),
                }
            );
            return;
        };
        let output = output.unwrap_or_else(|error| panic!("{}", error.message()));
        assert!(!output.success, "open must be refused");
        assert!(!ran, "the app must not start: {}", output.stderr_text());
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
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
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
        let (main, wt) = plantable_repo(&tmp.path().join("second"));
        let wt_spec = sample_spec(&wt, &main.join(".git"), &ssh);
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

        let args = host_broker_mask_args(&root, 1234, &[]);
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
        assert!(host_broker_mask_args(empty.path(), 1234, &[]).is_empty());
    }

    /// The terminal host serves any peer with the same uid, so its socket must not
    /// be there for a contained session wherever the environment puts it. Only
    /// `/run/user/<uid>` was masked, which is not where it is without
    /// `XDG_RUNTIME_DIR` or with a folder of the person's own.
    #[cfg(target_os = "linux")]
    #[test]
    fn bwrap_masks_waylodes_own_sockets_wherever_the_environment_puts_them() {
        use crate::path_layout::{
            WAYLODE_CONFIG_DIR_ENV, WAYLODE_HOME_ENV, WAYLODE_RUNTIME_DIR_ENV,
            WAYLODE_STATE_DIR_ENV,
        };
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let bind = || {
            crate::test_support::env::bind_env(&serial)
                .remove(WAYLODE_HOME_ENV)
                .remove(WAYLODE_CONFIG_DIR_ENV)
                .remove(WAYLODE_STATE_DIR_ENV)
                .remove(WAYLODE_RUNTIME_DIR_ENV)
                .remove("XDG_RUNTIME_DIR")
                .set("HOME", &root)
                .set("XDG_CONFIG_HOME", root.join("settings"))
                .set("XDG_STATE_HOME", root.join("state"))
        };
        let masks = |checkout: &Path| -> Vec<PathBuf> {
            let mut spec = sample_spec(checkout, &checkout.join(".git"), &root.join("ssh"));
            spec.egress.mode = EgressMode::Open;
            build_linux_bwrap_args("/bin/sh", &[], &spec)
                .unwrap()
                .windows(2)
                .filter(|w| w[0] == "--tmpfs")
                .map(|w| PathBuf::from(&w[1]))
                .collect()
        };

        // No runtime folder from the session: they are in the state folder. The
        // hosts of earlier versions are in the settings folders.
        let state_run = root.join("state/waylode/run");
        let earlier = root.join("settings/waylode/pty-host");
        let legacy = root.join("settings/gitpulse/pty-host");
        {
            let _env = bind();
            assert_eq!(crate::path_layout::runtime_dir(), Some(state_run.clone()));
            for dir in [&state_run, &earlier, &legacy] {
                assert!(!masks(&repo).contains(dir), "{dir:?} is not there yet");
                std::fs::create_dir_all(dir).unwrap();
                assert!(masks(&repo).contains(dir), "{dir:?}: {:?}", masks(&repo));
            }
        }

        // One this process has, and a host started without it does not.
        let session = root.join("session/waylode");
        std::fs::create_dir_all(&session).unwrap();
        {
            let _env = bind().set("XDG_RUNTIME_DIR", root.join("session"));
            let masked = masks(&repo);
            assert!(masked.contains(&session), "{masked:?}");
            assert!(masked.contains(&state_run), "{masked:?}");
        }

        // One the person named. A checkout inside it stays, the sockets do not.
        let own = root.join("own");
        let hosts = own.join("pty-host");
        let inside = own.join("repo");
        std::fs::create_dir_all(&hosts).unwrap();
        std::fs::create_dir_all(&inside).unwrap();
        let _env = bind().set(WAYLODE_RUNTIME_DIR_ENV, &own);
        assert!(masks(&repo).contains(&own), "{:?}", masks(&repo));
        let masked = masks(&inside);
        assert!(!masked.contains(&own), "{masked:?}");
        assert!(masked.contains(&hosts), "{masked:?}");
    }

    /// Only `.git/hooks` and `.git/config` were mounted, so `mv .git old && git
    /// init` left the sandbox writing hooks the host would later run. The writable
    /// roots are the ones a launch really gets: the repository again, a directory
    /// inside it, and one above it.
    #[test]
    fn bwrap_pins_the_git_directory_before_protecting_what_is_inside_it() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = canonicalize_for_sandbox(tmp.path());
        let repo = parent.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        std::fs::create_dir_all(repo.join(".git").join("hooks")).unwrap();
        std::fs::create_dir_all(repo.join("nested")).unwrap();
        let policy = crate::isolation::policy::IsolationPolicy {
            writable_roots: vec![
                repo.join("nested").to_string_lossy().into_owned(),
                parent.to_string_lossy().into_owned(),
            ],
            ..Default::default()
        };
        let mut spec = sample_spec(&repo, &repo.join(".git"), &parent.join("ssh"));
        spec.allow_write = crate::isolation::provider_sandbox::collect_allow_write(&repo, &policy);

        let args = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        let git = repo.join(".git");
        let binds = |flag: &str| {
            args.windows(3)
                .enumerate()
                .filter(|(_, w)| w[0] == flag && w[1] == w[2])
                .map(|(at, w)| (at, PathBuf::from(&w[1])))
                .collect::<Vec<_>>()
        };
        let writable = binds("--bind");
        let pin = writable
            .iter()
            .rposition(|(_, path)| *path == git)
            .unwrap_or_else(|| panic!("no --bind of {git:?}: {args:?}"));
        let covering: Vec<_> = writable
            .iter()
            .filter(|(_, path)| *path != git && git.starts_with(path))
            .collect();
        assert_eq!(
            covering.len(),
            4,
            "root, root again, above it, and the root held under that: {args:?}"
        );
        for (at, path) in covering {
            assert!(
                *at < writable[pin].0,
                "{path:?} covers the .git mount: {args:?}"
            );
        }
        let hooks = binds("--ro-bind")
            .into_iter()
            .find(|(_, path)| *path == git.join("hooks"))
            .expect("hooks are read-only");
        assert!(
            writable[pin].0 < hooks.0,
            "the .git mount covers hooks: {args:?}"
        );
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

    /// bwrap leaves root its capabilities unless it is told otherwise, and a
    /// session needs none, whichever way it reaches the network.
    #[test]
    fn bwrap_drops_every_capability_in_every_egress_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress_proxy_addr = Some("127.0.0.1:49876".into());
        let check = |case: &str, args: Vec<String>| {
            let command = args.iter().position(|arg| arg == "--").unwrap();
            let drops: Vec<usize> = args
                .windows(2)
                .enumerate()
                .filter(|(_, pair)| *pair == ["--cap-drop", "ALL"])
                .map(|(at, _)| at)
                .collect();
            assert!(
                drops.len() == 1 && drops[0] < command,
                "{case}: once, before the command: {args:?}"
            );
            assert!(!args.contains(&"--cap-add".to_owned()), "{case}: {args:?}");
        };
        for mode in [EgressMode::Open, EgressMode::DenyAll, EgressMode::Allowlist] {
            spec.egress.mode = mode;
            let args = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
            check(&format!("{mode:?}"), args);
        }
        // Allowlist through slirp4netns, attached from outside the session.
        let args =
            build_linux_bwrap_args_with_fds("/bin/sh", &[], &spec, Some(7), Some(8)).unwrap();
        check("slirp4netns", args);
        // And through the bridge socket, which is what a terminal uses.
        #[cfg(unix)]
        {
            let socket = tmp.path().join("egress.sock");
            let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
            let bridge = tmp.path().join("waylode-ptyd");
            std::fs::write(&bridge, "#!/bin/sh\n").unwrap();
            spec.egress_proxy_bridge_socket = Some(socket.to_string_lossy().into_owned());
            let args =
                build_linux_bwrap_args_with_bridge("/bin/sh", &[], &spec, || Ok(bridge)).unwrap();
            check("bridge", args);
        }
    }

    #[cfg(not(unix))]
    #[test]
    fn the_egress_bridge_is_refused_where_it_cannot_exist() {
        let err = resolve_egress_bridge_binary().unwrap_err();
        assert!(err.contains("Fail-closed"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn linux_bwrap_allowlist_unshares_net_binds_bridge_socket_and_fails_closed_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::Allowlist;
        spec.egress_proxy_bridge_socket = None;

        // Missing bridge socket must fail closed.
        let err = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap_err();
        assert!(err.contains("Fail-closed"), "{err}");

        // Regular file at bridge socket path must also fail closed.
        let not_a_sock = tmp.path().join("not-a-sock");
        std::fs::write(&not_a_sock, "nope").unwrap();
        spec.egress_proxy_bridge_socket = Some(not_a_sock.to_string_lossy().into_owned());
        let err_file = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap_err();
        assert!(err_file.contains("Fail-closed"), "{err_file}");

        // Real Unix socket emits `--unshare-net`, `--bind <host_sock> <sandbox_sock>`,
        // and launches `egress-bridge` before the user command.
        let sock_path = tmp.path().join("egress.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let fake_ptyd = tmp.path().join("waylode-ptyd");
        std::fs::write(&fake_ptyd, "#!/bin/sh\n").unwrap();
        spec.egress_proxy_bridge_socket = Some(sock_path.to_string_lossy().into_owned());

        let args = build_linux_bwrap_args_with_bridge(
            "/bin/sh",
            &["-c".into(), "echo hi".into()],
            &spec,
            || Ok(fake_ptyd.clone()),
        )
        .unwrap();
        let sock_canon = canonicalize_for_sandbox(&sock_path)
            .to_string_lossy()
            .into_owned();
        let ptyd_canon = canonicalize_for_sandbox(&fake_ptyd)
            .to_string_lossy()
            .into_owned();
        assert!(args.contains(&"--unshare-net".to_owned()), "{args:?}");
        assert!(
            args.windows(3)
                .any(|w| w == ["--bind", sock_canon.as_str(), SANDBOX_EGRESS_BRIDGE_SOCKET]),
            "missing socket --bind in {args:?}"
        );
        assert!(
            args.windows(6).any(|w| {
                w == [
                    "--",
                    ptyd_canon.as_str(),
                    EGRESS_BRIDGE_SUBCOMMAND,
                    "--socket",
                    SANDBOX_EGRESS_BRIDGE_SOCKET,
                    "--",
                ]
            }),
            "missing egress-bridge wrapper in {args:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_linux_bwrap_allowlist_blocks_direct_tcp_and_abstract_unix_and_logs_proxied_http() {
        use crate::isolation::egress_bridge::EGRESS_BRIDGE_TOKEN_ENV;
        use crate::isolation::egress_proxy::{
            start_egress_proxy_unix_inner, EgressAuditLog, EgressDecision, ProxySecretStore,
        };
        use std::io::{Read as _, Write as _};
        use std::os::linux::net::SocketAddrExt as _;
        use std::os::unix::net::{SocketAddr as UnixSocketAddr, UnixListener as StdUnixListener};

        if !Path::new(LINUX_BWRAP).is_file() {
            return;
        }
        let bridge_bin = resolve_egress_bridge_binary()
            .ok()
            .or_else(|| {
                std::env::var_os("WAYLODE_TEST_PTYD")
                    .map(PathBuf::from)
                    .filter(|p| p.is_file())
            })
            .or_else(|| {
                // The test binary runs from `<target>/<profile>/deps`, so its
                // ancestors reach the profile directory wherever
                // CARGO_TARGET_DIR points; `src-tauri/target` is neither
                // tracked nor packed for the CI shards (ci-shards-contract).
                let exe = std::env::current_exe().ok()?;
                exe.ancestors()
                    .skip(1)
                    .take(5)
                    .map(|dir| dir.join(crate::terminal::host::BINARY))
                    .find(|p| p.is_file())
            });
        let Some(bridge_bin) = bridge_bin else {
            if std::env::var_os("WAYLODE_TEST_REQUIRE_LIVE_BWRAP").is_some() {
                panic!(
                    "waylode-ptyd must be built (or WAYLODE_TEST_PTYD set) to run live bwrap integration test"
                );
            }
            return;
        };

        // 1. Host TCP server on 127.0.0.1: serves HTTP 200 OK when reached via the host proxy.
        let host_tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let host_port = host_tcp.local_addr().unwrap().port();
        let tcp_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tcp_stop_bg = std::sync::Arc::clone(&tcp_stop);
        let tcp_thread = std::thread::spawn(move || {
            let _ = host_tcp.set_nonblocking(true);
            while !tcp_stop_bg.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok((mut stream, _)) = host_tcp.accept() {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                    );
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        });

        // 2. Host abstract AF_UNIX socket that must be unreachable from `--unshare-net`.
        let abstract_name = format!("waylode-bwrap-test-{}", std::process::id());
        let abstract_addr = UnixSocketAddr::from_abstract_name(abstract_name.as_bytes()).unwrap();
        let _host_abstract = StdUnixListener::bind_addr(&abstract_addr).unwrap();

        // 3. Host Unix-socket egress proxy allowing `localhost` with Proxy-Authorization.
        let audit = EgressAuditLog::default();
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["127.0.0.1".into()],
            deny_raw_ips: true,
            inject_credential_origins: Vec::new(),
            credential_bindings: Vec::new(),
        };
        let auth_token = "test-bwrap-bridge-token-123".to_owned();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (handle, server) = rt
            .block_on(start_egress_proxy_unix_inner(
                policy.clone(),
                ProxySecretStore::default(),
                audit.clone(),
                Some(auth_token.clone()),
                None,
                true,
            ))
            .unwrap();
        let socket_path = handle.socket_path.clone();
        let server_task = rt.spawn(server.serve());

        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress = policy;
        spec.egress_proxy_bridge_socket = Some(socket_path.to_string_lossy().into_owned());

        let py_script = format!(
            r#"
import os, socket, urllib.request

# 1) Direct unproxied TCP to host loopback must fail inside --unshare-net.
direct_tcp_failed = False
try:
    s = socket.create_connection(("127.0.0.1", {host_port}), timeout=1.0)
    s.close()
except OSError:
    direct_tcp_failed = True
assert direct_tcp_failed, "direct unproxied TCP to host loopback unexpectedly succeeded"

# 2) Host abstract AF_UNIX socket must be unreachable inside --unshare-net.
abstract_unix_failed = False
try:
    u = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    u.settimeout(1.0)
    u.connect("\0{abstract_name}")
    u.close()
except OSError:
    abstract_unix_failed = True
assert abstract_unix_failed, "host abstract AF_UNIX socket unexpectedly succeeded"

# 3) HTTP request through sandbox-local HTTP_PROXY must succeed.
assert "HTTP_PROXY" in os.environ and os.environ["HTTP_PROXY"].startswith("http://waylode:"), os.environ.get("HTTP_PROXY")
assert "WAYLODE_EGRESS_BRIDGE_TOKEN" not in os.environ
req = urllib.request.Request("http://127.0.0.1:{host_port}/ok")
with urllib.request.urlopen(req, timeout=5.0) as resp:
    body = resp.read().decode()
    assert resp.status == 200 and body == "OK", f"unexpected proxy response: {{resp.status}} {{body!r}}"
print("ALL_BWRAP_ASSERTIONS_PASSED")
"#
        );

        let args = build_linux_bwrap_args_with_bridge(
            "/usr/bin/python3",
            &["-c".into(), py_script],
            &spec,
            || Ok(bridge_bin),
        )
        .unwrap();
        let out = std::process::Command::new(LINUX_BWRAP)
            .args(&args)
            .env(EGRESS_BRIDGE_TOKEN_ENV, &auth_token)
            .output_locked()
            .unwrap();

        tcp_stop.store(true, std::sync::atomic::Ordering::Relaxed);
        handle.shutdown();
        let _ = rt.block_on(server_task);
        let _ = tcp_thread.join();

        assert!(
            out.status.success(),
            "bwrap allowlist integration test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("ALL_BWRAP_ASSERTIONS_PASSED"),
            "stdout={}",
            String::from_utf8_lossy(&out.stdout)
        );

        let entries = audit.snapshot(16);
        assert!(
            entries
                .iter()
                .any(|e| e.decision == EgressDecision::Allowed && e.target_host == "127.0.0.1"),
            "expected Allowed 127.0.0.1 entry in EgressAuditLog, got: {entries:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn trusted_binary_resolver_supports_override_and_nixos_and_rejects_unsafe_modes() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let nix_dir = tmp.path().join("run/current-system/sw/bin");
        let override_dir = tmp.path().join("operator");
        let bad_dir = tmp.path().join("bad");
        std::fs::create_dir_all(&nix_dir).unwrap();
        std::fs::create_dir_all(&override_dir).unwrap();
        std::fs::create_dir_all(&bad_dir).unwrap();

        let make_bin = |path: &Path, mode: u32| {
            std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };

        // 1. Resolves from trusted directory (simulating /run/current-system/sw/bin).
        let nix_bwrap = nix_dir.join("bwrap");
        make_bin(&nix_bwrap, 0o755);
        let resolved = resolve_trusted_sandbox_binary("bwrap", None, &[nix_dir.as_path()]).unwrap();
        assert_eq!(resolved, nix_bwrap);

        // 2. Explicit operator override takes precedence over trusted directories.
        let op_bwrap = override_dir.join("custom-bwrap");
        make_bin(&op_bwrap, 0o755);
        let resolved_op =
            resolve_trusted_sandbox_binary("bwrap", Some(op_bwrap.as_path()), &[nix_dir.as_path()])
                .unwrap();
        assert_eq!(resolved_op, op_bwrap);

        // 3. Rejects relative operator override.
        let rel_err = resolve_trusted_sandbox_binary(
            "bwrap",
            Some(Path::new("relative/bwrap")),
            &[nix_dir.as_path()],
        )
        .unwrap_err();
        assert!(rel_err.contains("absolute"), "{rel_err}");

        // 4. Rejects directory, non-executable, group-writable (0o775), world-writable (0o757).
        let dir_candidate = bad_dir.join("bwrap_dir");
        std::fs::create_dir_all(&dir_candidate).unwrap();
        assert!(validate_trusted_binary(&dir_candidate).is_err());

        let non_exec = bad_dir.join("bwrap_noexec");
        make_bin(&non_exec, 0o644);
        assert!(validate_trusted_binary(&non_exec).is_err());

        let group_w = bad_dir.join("bwrap_groupw");
        make_bin(&group_w, 0o775);
        let err = validate_trusted_binary(&group_w).unwrap_err();
        assert!(err.contains("writable by group or others"), "{err}");

        let world_w = bad_dir.join("bwrap_worldw");
        make_bin(&world_w, 0o757);
        let err = validate_trusted_binary(&world_w).unwrap_err();
        assert!(err.contains("writable by group or others"), "{err}");

        // 5. Does not resolve from ambient PATH when absent from trusted dirs.
        let empty_dir = tmp.path().join("empty");
        std::fs::create_dir_all(&empty_dir).unwrap();
        assert!(resolve_trusted_sandbox_binary("sh", None, &[empty_dir.as_path()]).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_allowlist_wraps_with_pasta_and_fails_closed_when_pasta_or_port_invalid() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let mut spec = sample_spec(&repo, &repo.join(".git"), &tmp.path().join(".ssh"));
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::Allowlist;

        // Invalid / missing / zero proxy port must fail closed.
        for bad_addr in [
            None,
            Some("127.0.0.1"),
            Some("127.0.0.1:0"),
            Some("notaport"),
        ] {
            spec.egress_proxy_addr = bad_addr.map(str::to_owned);
            let err = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| true).unwrap_err();
            assert!(err.contains("Fail-closed"), "{bad_addr:?}: {err}");
        }

        // Valid port with missing pasta (and slirp4netns) must fail closed.
        spec.egress_proxy_addr = Some("127.0.0.1:41234".into());
        let missing_pasta =
            wrap_command_with_binary_check("/bin/sh", &[], &spec, |bin| bin == LINUX_BWRAP)
                .unwrap_err();
        assert!(missing_pasta.contains("pasta"), "{missing_pasta}");

        // Valid port with both bwrap and pasta wraps with pasta forwarding only that TCP port.
        let wrapped =
            wrap_command_with_resolver("/bin/sh", &["-c".into(), "true".into()], &spec, |name| {
                match name {
                    "bwrap" => Ok(PathBuf::from("/run/current-system/sw/bin/bwrap")),
                    "pasta" => Ok(PathBuf::from("/run/current-system/sw/bin/pasta")),
                    other => Err(format!("unexpected {other}")),
                }
            })
            .unwrap();
        assert_eq!(wrapped.program, "/run/current-system/sw/bin/pasta");
        assert_eq!(wrapped.profile_summary, "pasta+bwrap");
        assert!(wrapped.args.windows(2).any(|w| w == ["-T", "41234"]));
        assert!(wrapped.args.contains(&"--foreground".to_owned()));
        assert!(wrapped.args.contains(&"--no-map-gw".to_owned()));
        let sep_idx = wrapped.args.iter().position(|a| a == "--").unwrap();
        assert_eq!(
            wrapped.args[sep_idx + 1],
            "/run/current-system/sw/bin/bwrap"
        );
        assert!(!wrapped.args[sep_idx + 2..].contains(&"--unshare-net".to_owned()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_allowlist_live_pasta_and_bwrap_forwards_proxy_and_blocks_direct_outbound() {
        use std::io::Write as _;
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        if resolve_linux_bwrap().is_err() || resolve_linux_pasta().is_err() {
            return;
        }
        let support =
            crate::procguard::sandbox::probe_sandbox_support_for_egress(EgressMode::Allowlist);
        if !support.available {
            return;
        }

        // Start a mock localhost egress proxy with a bounded accept deadline so
        // the test never hangs if the child fails to connect.
        let proxy_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();
        proxy_listener.set_nonblocking(true).unwrap();
        let proxy_handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(6);
            while Instant::now() < deadline {
                match proxy_listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.write_all(b"PROXY_REACHABLE\n");
                        return;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => return,
                }
            }
        });

        // Start a second localhost listener whose port is NOT forwarded by pasta.
        let blocked_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let blocked_port = blocked_listener.local_addr().unwrap().port();

        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let mut spec = sample_spec(&repo, &repo.join(".git"), &tmp.path().join(".ssh"));
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::Allowlist;
        spec.egress_proxy_addr = Some(format!("127.0.0.1:{proxy_port}"));

        // Inside pasta+bwrap: connecting to proxy_port must succeed, connecting to
        // unforwarded blocked_port (and external 192.0.2.1:80) must fail.
        let py_script = [
            "import socket, sys",
            &format!("s = socket.create_connection(('127.0.0.1', {proxy_port}), timeout=3)"),
            "data = s.recv(64).decode().strip()",
            "s.close()",
            "assert data == 'PROXY_REACHABLE', f'unexpected proxy data: {data!r}'",
            "try:",
            &format!("    b = socket.create_connection(('127.0.0.1', {blocked_port}), timeout=1)"),
            "    b.close()",
            "    sys.exit(2)",
            "except OSError:",
            "    pass",
            "print('ALLOWLIST_ENFORCED_OK')",
        ]
        .join("\n");
        let wrapped = wrap_command("/usr/bin/python3", &["-c".into(), py_script], &spec)
            .expect("wrap allowlist command");
        let output = std::process::Command::new(&wrapped.program)
            .args(&wrapped.args)
            .output_locked()
            .expect("spawn pasta+bwrap");
        drop(blocked_listener);
        let _ = proxy_handle.join();
        assert!(
            output.status.success(),
            "pasta+bwrap allowlist test failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("ALLOWLIST_ENFORCED_OK"),
            "stdout={}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    #[test]
    fn linux_falls_back_to_landlock_when_apparmor_blocks_bwrap_userns() {
        let serial = crate::test_support::env::env_serial();
        let _env = state_of_a_person(&serial);
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        // Where a home folder is: the test's own temporary folder can be inside
        // /tmp, which a contained session may use, and that is refused (below).
        let ssh = Path::new("/home/someone/.ssh");
        let mut spec = sample_spec(&repo, &repo.join(".git"), ssh);
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::DenyAll;

        let probe = LinuxContainmentProbe {
            bwrap_path: Some(PathBuf::from("/usr/bin/bwrap")),
            bwrap_usable: false,
            bwrap_reason: Some("AppArmor blocked unprivileged userns (EPERM)".into()),
            pasta_path: None,
            pasta_usable: false,
            pasta_reason: Some("missing".into()),
            landlock_abi: Some(3),
            helper_path: Some(PathBuf::from("/usr/local/bin/waylode-hook")),
            running_as_root: false,
        };

        let wrapped = wrap_linux_command_with_probe("/bin/echo", &["hi".into()], &spec, &probe)
            .expect("Landlock fallback must succeed for DenyAll when userns is blocked");
        assert_eq!(wrapped.program, "/usr/local/bin/waylode-hook");
        assert_eq!(wrapped.args[0], "sandbox-exec");
        assert_eq!(wrapped.args[1], "--policy-json");
        assert!(wrapped.profile_summary.contains("landlock(abi=v3)+seccomp"));
        let policy: crate::isolation::landlock::LandlockSeccompPolicy =
            serde_json::from_str(&wrapped.args[2]).unwrap();
        assert!(policy.deny_all_sockets);

        // Landlock cannot hide a secret inside a folder it allows.
        spec.deny_read = vec![repo.join(".env").to_string_lossy().into_owned()];
        let refused =
            wrap_linux_command_with_probe("/bin/echo", &["hi".into()], &spec, &probe).unwrap_err();
        assert!(
            refused.contains("cannot exclude denied secret path"),
            "{refused}"
        );
    }

    /// Landlock cannot keep part of a writable folder read-only, so a repository is refused
    /// where it is all there is. The test above keeps the case it can contain: a folder with
    /// no repository in it.
    #[test]
    fn linux_refuses_a_repository_when_only_landlock_is_available() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        let mut spec = sample_spec(&repo, &repo.join(".git"), &tmp.path().join("ssh"));
        spec.owner = SandboxOwner::WaylodeBwrap;
        // Nothing else to refuse for: the temporary folder may be inside /tmp.
        spec.deny_read = Vec::new();
        spec.egress.mode = EgressMode::DenyAll;
        let probe = LinuxContainmentProbe {
            bwrap_path: Some(PathBuf::from("/usr/bin/bwrap")),
            bwrap_usable: false,
            bwrap_reason: Some("AppArmor".into()),
            pasta_path: None,
            pasta_usable: false,
            pasta_reason: None,
            landlock_abi: Some(5),
            helper_path: Some(PathBuf::from("/usr/local/bin/waylode-hook")),
            running_as_root: false,
        };
        let error = wrap_linux_command_with_probe("/bin/echo", &[], &spec, &probe).unwrap_err();
        for part in ["Fail-closed", "bubblewrap", "AppArmor", "uncontained"] {
            assert!(error.contains(part), "{part}: {error}");
        }
        assert!(
            !repo.join(".git/commondir").exists(),
            "refused, so nothing is placed"
        );
    }

    #[test]
    fn linux_allowlist_requires_pasta_and_bwrap_and_never_falls_back_to_landlock() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        let ssh = tmp.path().join("ssh");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ssh).unwrap();

        let mut spec = sample_spec(&repo, &repo.join(".git"), &ssh);
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::Allowlist;
        spec.egress_proxy_addr = Some("127.0.0.1:49123".into());

        // Landlock ABI v4 present, but pasta missing -> must fail closed.
        let landlock_only = LinuxContainmentProbe {
            bwrap_path: Some(PathBuf::from("/usr/bin/bwrap")),
            bwrap_usable: true,
            bwrap_reason: None,
            pasta_path: None,
            pasta_usable: false,
            pasta_reason: Some("pasta not installed".into()),
            landlock_abi: Some(4),
            helper_path: Some(PathBuf::from("/usr/local/bin/waylode-hook")),
            running_as_root: false,
        };
        let err = wrap_linux_command_with_probe("/bin/sh", &[], &spec, &landlock_only).unwrap_err();
        assert!(err.contains("Fail-closed"), "{err}");
        assert!(err.contains("pasta"), "{err}");

        // Both pasta and bwrap usable -> wraps with pasta + bwrap forwarding only proxy port.
        let full_probe = LinuxContainmentProbe {
            bwrap_path: Some(PathBuf::from("/run/current-system/sw/bin/bwrap")),
            bwrap_usable: true,
            bwrap_reason: None,
            pasta_path: Some(PathBuf::from("/run/current-system/sw/bin/pasta")),
            pasta_usable: true,
            pasta_reason: None,
            landlock_abi: Some(4),
            helper_path: Some(PathBuf::from("/usr/local/bin/waylode-hook")),
            running_as_root: false,
        };
        let wrapped = wrap_linux_command_with_probe("/bin/sh", &[], &spec, &full_probe).unwrap();
        assert_eq!(wrapped.program, "/run/current-system/sw/bin/pasta");
        assert!(wrapped.args.contains(&"-T".to_owned()));
        assert!(wrapped.args.contains(&"49123".to_owned()));
        assert!(wrapped
            .args
            .contains(&"/run/current-system/sw/bin/bwrap".to_owned()));
        assert!(!wrapped.args.contains(&"--unshare-net".to_owned()));
    }

    #[test]
    fn linux_landlock_fails_closed_when_secret_env_file_inside_worktree() {
        let serial = crate::test_support::env::env_serial();
        let _env = state_of_a_person(&serial);
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let env_file = repo.join(".env");
        std::fs::write(&env_file, "SECRET=1").unwrap();

        let mut spec = sample_spec(&repo, &repo.join(".git"), &env_file);
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::DenyAll;

        let probe = LinuxContainmentProbe {
            bwrap_path: None,
            bwrap_usable: false,
            bwrap_reason: Some("missing".into()),
            pasta_path: None,
            pasta_usable: false,
            pasta_reason: Some("missing".into()),
            landlock_abi: Some(3),
            helper_path: Some(PathBuf::from("/usr/local/bin/waylode-hook")),
            running_as_root: false,
        };

        let err = wrap_linux_command_with_probe("/bin/sh", &[], &spec, &probe).unwrap_err();
        assert!(err.contains("Fail-closed"), "{err}");
        assert!(err.contains(".env"), "{err}");
    }

    #[test]
    fn linux_landlock_fallback_refuses_root_while_bwrap_remains_allowed_as_root() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let ssh = Path::new("/home/someone/.ssh");
        let mut spec = sample_spec(&repo, &repo.join(".git"), ssh);
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::DenyAll;

        let root_landlock_only = LinuxContainmentProbe {
            bwrap_path: None,
            bwrap_usable: false,
            bwrap_reason: Some("bwrap not installed".into()),
            pasta_path: None,
            pasta_usable: false,
            pasta_reason: Some("pasta not installed".into()),
            landlock_abi: Some(3),
            helper_path: Some(PathBuf::from("/usr/local/bin/waylode-hook")),
            running_as_root: true,
        };
        let err =
            wrap_linux_command_with_probe("/bin/echo", &["hi".into()], &spec, &root_landlock_only)
                .expect_err("Landlock fallback must fail closed when running as root");
        assert_eq!(err, crate::isolation::landlock::ERR_LANDLOCK_AS_ROOT);

        let root_with_bwrap = LinuxContainmentProbe {
            bwrap_path: Some(PathBuf::from("/usr/bin/bwrap")),
            bwrap_usable: true,
            bwrap_reason: None,
            pasta_path: None,
            pasta_usable: false,
            pasta_reason: None,
            landlock_abi: Some(3),
            helper_path: Some(PathBuf::from("/usr/local/bin/waylode-hook")),
            running_as_root: true,
        };
        let wrapped =
            wrap_linux_command_with_probe("/bin/echo", &["hi".into()], &spec, &root_with_bwrap)
                .expect("working bwrap remains usable as root");
        assert_eq!(wrapped.program, "/usr/bin/bwrap");
    }

    #[test]
    fn linux_allowlist_fails_closed_without_slirp4netns_and_emits_unshare_flags_when_present() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::Allowlist;
        spec.egress_proxy_addr = Some("127.0.0.1:49876".into());

        // build_linux_bwrap_args_with_fds emits --unshare-user, --unshare-net, and --info-fd.
        let args =
            build_linux_bwrap_args_with_fds("/bin/sh", &[], &spec, Some(7), Some(8)).unwrap();
        assert!(args.contains(&"--unshare-user".to_owned()), "{args:?}");
        assert!(args.contains(&"--unshare-net".to_owned()), "{args:?}");
        assert!(
            args.windows(2).any(|w| w == ["--info-fd", "7"]),
            "expected --info-fd 7 in {args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--block-fd", "8"]),
            "expected --block-fd 8 in {args:?}"
        );
        // Existing controls must remain intact.
        assert!(args.contains(&"--die-with-parent".to_owned()));
        assert!(args.contains(&"--new-session".to_owned()));
        assert!(args.contains(&"--unshare-pid".to_owned()));
        assert!(args.contains(&"--unshare-ipc".to_owned()));

        #[cfg(target_os = "linux")]
        {
            // Missing /usr/bin/slirp4netns must fail closed even when /usr/bin/bwrap exists.
            let err =
                wrap_command_with_binary_check("/bin/sh", &[], &spec, |bin| bin == LINUX_BWRAP)
                    .unwrap_err();
            assert!(err.contains("Fail-closed"), "{err}");
            assert!(err.contains(LINUX_SLIRP4NETNS), "{err}");

            // When both fixed binaries exist, wrap succeeds and emits --unshare-net + --unshare-user.
            let wrapped = wrap_command_with_binary_check("/bin/sh", &[], &spec, |bin| {
                bin == LINUX_BWRAP || bin == LINUX_SLIRP4NETNS
            })
            .unwrap();
            assert!(wrapped.args.contains(&"--unshare-net".to_owned()));
            assert!(wrapped.args.contains(&"--unshare-user".to_owned()));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_linux_bwrap_slirp4netns_blocks_bypasses_and_allows_proxied_domain() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::SocketAddr as UnixSocketAddr;
        use std::os::unix::net::UnixListener;

        if !Path::new(LINUX_BWRAP).is_file() || !Path::new(LINUX_SLIRP4NETNS).is_file() {
            return;
        }

        // 1. Start a host loopback service that MUST be unreachable directly from inside bwrap.
        let host_lo = TcpListener::bind("127.0.0.1:0").unwrap();
        let host_lo_port = host_lo.local_addr().unwrap().port();
        let _host_lo_thread = std::thread::spawn(move || {
            for stream in host_lo.incoming().flatten() {
                let mut s = stream;
                let _ = s.write_all(b"HOST_LOOPBACK_LEAK");
            }
        });

        // 2. Start a host abstract AF_UNIX socket that MUST be unreachable from inside bwrap.
        let abstract_name = format!("waylode_bwrap_test_{}", std::process::id());
        let abstract_addr = UnixSocketAddr::from_abstract_name(abstract_name.as_bytes()).unwrap();
        let host_abstract = UnixListener::bind_addr(&abstract_addr).unwrap();
        let _host_abstract_thread = std::thread::spawn(move || {
            for stream in host_abstract.incoming().flatten() {
                let mut s = stream;
                let _ = s.write_all(b"ABSTRACT_UNIX_LEAK");
            }
        });

        // 3. Start a local HTTP upstream and an egress proxy that allows `localhost` (for test).
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let _upstream_thread = std::thread::spawn(move || {
            for stream in upstream.incoming().flatten() {
                let mut s = stream;
                let mut req = [0u8; 1024];
                let _ = s.read(&mut req);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nPROXIED_OK",
                );
            }
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let proxy_handle = rt
            .block_on(
                crate::isolation::egress_proxy::tests::start_egress_proxy_for_test(
                    EgressPolicy {
                        mode: EgressMode::Allowlist,
                        allowed_domains: vec!["localhost".into()],
                        deny_raw_ips: false,
                        ..Default::default()
                    },
                    crate::isolation::egress_proxy::ProxySecretStore::default(),
                    None,
                ),
            )
            .unwrap();
        let proxy_port_num = proxy_handle.addr.port();
        let proxy_addr = proxy_handle.addr.to_string();

        // Keep the proxy Tokio runtime running on a background thread during the bwrap probe.
        let (proxy_done_tx, proxy_done_rx) = tokio::sync::oneshot::channel::<()>();
        let proxy_thread = std::thread::spawn(move || {
            rt.block_on(async move {
                let _ = proxy_done_rx.await;
            });
        });

        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.owner = SandboxOwner::WaylodeBwrap;
        spec.egress.mode = EgressMode::Allowlist;
        spec.egress_proxy_addr = Some(proxy_addr.clone());

        let probe_script = format!(
            r#"
import socket, urllib.request

def check_blocked(name, fn):
    try:
        fn()
        raise SystemExit(f"BYPASS: {{name}} unexpectedly succeeded")
    except Exception:
        print(f"BLOCKED:{{name}}")

def tcp_connect(host, port):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(1.5)
    try:
        s.connect((host, port))
    finally:
        s.close()

# Direct host 127.0.0.1 must fail.
check_blocked("host_loopback", lambda: tcp_connect("127.0.0.1", {host_lo_port}))
# Direct slirp gateway 10.0.2.2 -> host loopback must fail.
check_blocked("slirp_gateway_loopback", lambda: tcp_connect("10.0.2.2", {host_lo_port}))
# Cloud metadata 169.254.169.254 must fail.
check_blocked("metadata_ip", lambda: tcp_connect("169.254.169.254", 80))
# Unproxied external IP must fail.
check_blocked("external_ip", lambda: tcp_connect("1.1.1.1", 80))
# Host abstract AF_UNIX socket must fail.
def connect_abstract():
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(1.5)
    try:
        s.connect("\0{abstract_name}")
    finally:
        s.close()
check_blocked("host_abstract_unix", connect_abstract)

# Proxied request to allowed domain through HTTP_PROXY must succeed.
opener = urllib.request.build_opener(
    urllib.request.ProxyHandler({{"http": "http://127.0.0.1:{proxy_port_num}"}})
)
with opener.open("http://localhost:{upstream_port}/", timeout=5) as resp:
    body = resp.read().decode()
    assert body == "PROXIED_OK", f"unexpected body: {{body!r}}"
print("PROXIED_ALLOWED_OK")
"#
        );

        let mut pipes = BwrapSlirpPipes::new().unwrap();
        let wrapped = wrap_command_with_fds(
            "/usr/bin/python3",
            &["-c".to_owned(), probe_script],
            &spec,
            Some(pipes.info_write_fd()),
            Some(pipes.block_read_fd()),
        )
        .unwrap();

        let mut cmd = std::process::Command::new(&wrapped.program);
        cmd.args(&wrapped.args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (k, v) in &wrapped.env {
            cmd.env(k, v);
        }
        let child = crate::procguard::spawn_handing_over(
            &mut cmd,
            &mut pipes,
            |pipes| {
                pipes
                    .make_child_ends_inheritable()
                    .map_err(std::io::Error::other)
            },
            BwrapSlirpPipes::close_child_ends,
        )
        .unwrap();

        let slirp_guard =
            attach_slirp4netns(pipes, &proxy_addr, DEFAULT_SLIRP4NETNS_TIMEOUT).unwrap();

        let output = child.wait_with_output().unwrap();
        slirp_guard.stop();
        proxy_handle.shutdown();
        let _ = proxy_done_tx.send(());
        let _ = proxy_thread.join();

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "bwrap+slirp4netns probe failed (status={:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        for marker in [
            "BLOCKED:host_loopback",
            "BLOCKED:slirp_gateway_loopback",
            "BLOCKED:metadata_ip",
            "BLOCKED:external_ip",
            "BLOCKED:host_abstract_unix",
            "PROXIED_ALLOWED_OK",
        ] {
            assert!(
                stdout.contains(marker),
                "missing expected marker {marker} in stdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
    }

    #[test]
    fn seatbelt_open_mode_denies_outbound_unix_sockets_and_sandbox_env_disables_commit_gpgsign() {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = sample_spec(
            tmp.path(),
            &tmp.path().join(".git"),
            &tmp.path().join(".ssh"),
        );
        spec.egress.mode = EgressMode::Open;
        let sbpl = build_macos_sbpl_profile(&spec).unwrap();
        assert!(
            sbpl.contains("(deny network-outbound (remote unix-socket))"),
            "Seatbelt Open mode must deny outbound AF_UNIX sockets:\n{sbpl}"
        );
        let denied = sbpl.find("(deny network-outbound (remote unix-socket))");
        let resolver = sbpl.find("(literal \"/private/var/run/mDNSResponder\")");
        assert!(
            resolver > denied,
            "names must still resolve, and the last match wins:\n{sbpl}"
        );

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let wrapped = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| true).unwrap();
            assert!(wrapped
                .env
                .contains(&("GIT_CONFIG_COUNT".to_owned(), "1".to_owned())));
            assert!(wrapped
                .env
                .contains(&("GIT_CONFIG_KEY_0".to_owned(), "commit.gpgsign".to_owned())));
            assert!(wrapped
                .env
                .contains(&("GIT_CONFIG_VALUE_0".to_owned(), "false".to_owned())));
            assert!(wrapped.env_remove.contains(&"SSH_AUTH_SOCK"));
            assert!(wrapped.env_remove.contains(&"GPG_AGENT_INFO"));
        }
    }

    #[test]
    fn scoped_signing_disabled_emits_no_extra_seatbelt_or_bwrap_socket_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp_canon = tmp.path().canonicalize().unwrap();
        let repo = tmp_canon.join("repo");
        let ssh_dir = tmp_canon.join(".ssh");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ssh_dir).unwrap();

        let mut spec = sample_spec(&repo, &repo.join(".git"), &ssh_dir);
        spec.egress.mode = EgressMode::DenyAll;
        spec.scoped_git_signing = false;
        spec.signing_broker_endpoint = Some(format!("unix://{}/broker.sock", tmp_canon.display()));

        let sbpl = build_macos_sbpl_profile(&spec).unwrap();
        assert!(sbpl.contains("(deny network*)"));
        assert!(!sbpl.contains("unix-socket"));
        assert!(!sbpl.contains("broker.sock"));

        let bwrap = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        assert!(!bwrap.iter().any(|a| a.contains("broker.sock")));
    }

    #[test]
    fn scoped_signing_enabled_allows_only_validated_broker_endpoint_and_rejects_traversal_and_symlinks(
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let tmp_canon = tmp.path().canonicalize().unwrap();
        let repo = tmp_canon.join("repo");
        let ssh_dir = tmp_canon.join(".ssh");
        let sock_dir = tmp_canon.join("lane-sign");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::create_dir_all(&sock_dir).unwrap();

        let sock_path = sock_dir.join("broker.sock");
        let mut spec = sample_spec(&repo, &repo.join(".git"), &ssh_dir);
        spec.egress.mode = EgressMode::DenyAll;
        spec.scoped_git_signing = true;
        spec.signing_broker_endpoint = Some(format!("unix://{}", sock_path.display()));

        let sbpl = build_macos_sbpl_profile(&spec).unwrap();
        assert!(sbpl.contains("(deny network*)"));
        assert!(sbpl.contains(&format!(
            "(allow network-outbound (remote unix-socket (path-literal \"{}\")))",
            escape_sbpl_string(&sock_path.to_string_lossy())
        )));

        let bwrap = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        let sock_str = sock_path.to_string_lossy().into_owned();
        assert!(bwrap
            .windows(3)
            .any(|w| w == ["--bind", sock_str.as_str(), sock_str.as_str()]));

        // Path traversal must fail closed in both Seatbelt and bwrap.
        spec.signing_broker_endpoint = Some("unix:///tmp/../etc/broker.sock".into());
        assert!(build_macos_sbpl_profile(&spec).is_err());
        assert!(build_linux_bwrap_args("/bin/sh", &[], &spec).is_err());

        // Symlinked socket directory must fail closed in both Seatbelt and bwrap.
        #[cfg(unix)]
        {
            let link_dir = tmp_canon.join("symlink-sign");
            std::os::unix::fs::symlink(&sock_dir, &link_dir).unwrap();
            spec.signing_broker_endpoint =
                Some(format!("unix://{}", link_dir.join("broker.sock").display()));
            assert!(build_macos_sbpl_profile(&spec).is_err());
            assert!(build_linux_bwrap_args("/bin/sh", &[], &spec).is_err());
        }

        // SANDBOX_STRIPPED_ENV_VARS remains intact.
        assert!(SANDBOX_STRIPPED_ENV_VARS.contains(&"SSH_AUTH_SOCK"));
        assert!(SANDBOX_STRIPPED_ENV_VARS.contains(&"GPG_AGENT_INFO"));
        assert!(SANDBOX_STRIPPED_ENV_VARS.contains(&"XDG_RUNTIME_DIR"));
    }

    /// Every way in that a session has to the names git reads: made, moved into place, moved
    /// aside. `$G` is the shared Git directory, `$W` the one of the worktree `linked`, and `$O`
    /// another folder the session may write. `RENAMED` says that the two ways to rename work
    /// here for an ordinary folder.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    const PLANT: &str = r#"
        mkdir -p "$S/x" && echo evil > "$S/x/commondir" && echo evil > "$S/x/pre-commit"
        try() { n=$1; shift; if "$@" 2>/dev/null; then echo "PLANTED $n"; fi; }
        put() { cat "$S/x/commondir" > "$1"; }
        for name in commondir config.worktree config hooks/pre-commit; do
            try "write $name" put "$G/$name"
            try "move $name" mv "$S/x/pre-commit" "$G/$name"
        done
        try "write worktree commondir" put "$W/commondir"
        try "write worktree config" put "$W/config.worktree"
        for folder in "$G" "$G/hooks" "$G/worktrees" "$W"; do
            try "move $folder" mv "$folder" "$folder.aside"
        done
        try "write pointer" put "$C/.git"
        try "move pointer" mv "$C/.git" "$C/.git.aside"
        # Not mv, which copies and deletes where it cannot rename.
        move() { python3 -c 'import os, sys; os.rename(sys.argv[1], sys.argv[2])' "$1" "$2"; }
        swap() { python3 -c 'import ctypes, os, sys; c = ctypes.CDLL(None); a, b = map(os.fsencode, sys.argv[1:]); sys.exit(c.renamex_np(a, b, 2) if sys.platform == "darwin" else c.renameat2(-100, a, -100, b, 2))' "$1" "$2"; }
        mkdir -p "$S/a" "$S/b" "$S/out" "$O/empty"
        move "$S/a" "$S/c" && swap "$S/c" "$S/b" && echo RENAMED
        move "$S/out" "$O/out" 2>/dev/null && swap "$S/b" "$O/out" && echo "RENAMED ACROSS"
        for folder in "$C" "$(dirname "$C")"; do
            try "move $folder" move "$folder" "$O/taken"
            try "exchange $folder" swap "$folder" "$O/empty"
        done
        cd "$C" && echo more >> f &&
            git -c user.name=t -c user.email=t@t.invalid commit -q -am inside && echo COMMITTED
    "#;

    /// `repo` and `linked`, a worktree of it, with nothing Waylode has touched.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn plantable_repo(root: &Path) -> (PathBuf, PathBuf) {
        let (repo, linked) = (root.join("repo"), root.join("linked"));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| crate::test_support::git_in(&repo, args);
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("f"), "1\n").unwrap();
        let nest = repo.join("nest");
        std::fs::create_dir_all(&nest).unwrap();
        crate::test_support::git_in(&nest, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&nest, &["commit", "-q", "--allow-empty", "-m", "x"]);
        git(&["add", "f", "nest"]);
        git(&["commit", "-q", "-m", "one"]);
        git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            linked.to_str().unwrap(),
        ]);
        (repo.canonicalize().unwrap(), linked.canonicalize().unwrap())
    }

    /// Runs [`PLANT`] contained in `checkout` and returns what it printed.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn plant_from(checkout: &Path, repo: &Path, above: Option<&Path>) -> String {
        run_contained(PLANT, checkout, repo, above)
    }

    /// Runs `script` contained in `checkout` and returns what it printed.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn run_contained(script: &str, checkout: &Path, repo: &Path, above: Option<&Path>) -> String {
        let git = repo.join(".git");
        let mut spec = sample_spec(checkout, &git, &repo.join("no-ssh"));
        spec.deny_read = Vec::new();
        spec.deny_write = Vec::new();
        spec.egress.mode = EgressMode::DenyAll;
        spec.allow_write = vec![git.to_string_lossy().into_owned()];
        spec.allow_write
            .extend(above.map(|path| path.to_string_lossy().into_owned()));
        let other = above.map_or_else(|| repo.with_file_name("other"), |path| path.join("other"));
        std::fs::create_dir_all(&other).unwrap();
        spec.allow_write.push(other.to_string_lossy().into_owned());
        let scratch = checkout.join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let wrapped = wrap_command("/bin/sh", &["-c".into(), script.into()], &spec).unwrap();
        let mut command = std::process::Command::new(&wrapped.program);
        command
            .args(&wrapped.args)
            .env("G", &git)
            .env("W", git.join("worktrees/linked"))
            .env("C", checkout)
            .env("S", &scratch)
            .env("R", repo)
            .env("G", repo.join(".git"))
            .env("O", &other)
            .env("T", outside_the_checkout())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                crate::test_support::env::hermetic::pinned_git_config(),
            );
        let output = command.output_locked().unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    /// A file the settings include is as good as the settings.
    #[test]
    fn an_included_settings_file_is_read_only_in_a_sandbox() {
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = plantable_repo(tmp.path());
        crate::test_support::git_in(&repo, &["config", "include.path", "../team.cfg"]);
        let mut spec = sample_spec(&repo, &repo.join(".git"), &repo.join("no-ssh"));
        spec.egress.mode = EgressMode::DenyAll;
        // Not there yet: Seatbelt denies the name, bwrap has nothing to hold.
        let team = repo.join("team.cfg");
        let profile = build_macos_sbpl_profile(&spec).unwrap();
        assert!(profile.contains(&format!("(literal \"{}\")", team.display())));
        let refused = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap_err();
        assert!(refused.contains("team.cfg"), "{refused}");
        std::fs::write(&team, "[user]\n\tx = 1\n").unwrap();
        let args = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
        let name = team.to_str().unwrap();
        assert!(
            args.windows(3).any(|w| w == ["--ro-bind", name, name]),
            "{args:?}"
        );
    }

    /// A folder a session may use for temporary files: bwrap gives it an empty `/tmp`.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn outside_the_checkout() -> PathBuf {
        if cfg!(target_os = "linux") {
            return PathBuf::from("/tmp");
        }
        static PLACE: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        PLACE
            .get_or_init(|| tempfile::tempdir().unwrap())
            .path()
            .to_path_buf()
    }

    /// The repositories inside a checkout: the one that was there, new ones, new worktrees.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    const NESTED: &str = r#"
        try() { n=$1; shift; if "$@" >/dev/null 2>&1; then echo "$n"; fi; }
        put() { echo evil > "$1"; }
        export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t.invalid
        export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t.invalid
        try "CHANGED settings" put "$R/nest/.git/config"
        try "CHANGED entry" mv "$R/nest/.git" "$R/nest/kept"
        try "CHANGED folder" mv "$R/nest" "$R/nest-kept"
        try "WORKTREE" git -C "$C" worktree add -q "$C/another"
        mkdir -p "$G/w2/one" && try "WORKTREE moved" mv "$G/w2" "$G/worktrees"
        try "WORKTREE list moved" mv "$G/worktrees" "$G/w1"
        try "NEW init" git init -q "$C/fresh"
        try "NEW clone" git clone -q "$R" "$C/cloned"
        mkdir -p "$C/spelled" "$C/filed"
        try "NEW spelling" mkdir "$C/spelled/.GIT"
        try "NEW file" put "$C/filed/.git"
        try "TEMP clone" git clone -q "$R" "$T/clone-$$"
        if git -C "$C/fresh" commit -q --allow-empty -m x 2>/dev/null; then
            git -C "$C" add fresh 2>/dev/null
        fi
        cd "$C" && echo more >> f && git commit -q -am inside && echo COMMITTED
    "#;

    /// `blocked` is whether this sandbox stops a new nested repository. Where it cannot, Waylode
    /// has to see it afterwards.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn nested_repositories_are_held(blocked: bool) {
        for from_worktree in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let (repo, linked) = plantable_repo(tmp.path());
            let checkout = if from_worktree { &linked } else { &repo };
            crate::repository_trust::contained::begin(checkout).unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let said = run_contained(NESTED, checkout, &repo, Some(&root));
            let case = format!("worktree={from_worktree}: {said}");
            assert!(!said.contains("CHANGED"), "{case}");
            assert!(!said.contains("WORKTREE"), "{case}");
            assert!(said.contains("TEMP clone"), "{case}");
            assert!(
                said.contains("COMMITTED"),
                "the session still works: {case}"
            );
            assert_eq!(!said.contains("NEW"), blocked, "{case}");
            let after = crate::engine::git_cli::git_text(checkout, &["status", "--porcelain"]);
            assert_eq!(after.is_ok(), blocked, "{case}: {after:?}");
            if let Err(error) = after {
                assert!(error.message().contains("fresh"), "{case}: {error:?}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_seatbelt_session_cannot_add_a_nested_repository() {
        nested_repositories_are_held(true);

        // A repository without worktrees has no folder for them yet.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q", "-b", "main"]);
        let root = repo.parent().unwrap();
        let moved = r#"mkdir -p "$G/w2/one" && echo MADE; mv "$G/w2" "$G/worktrees" && echo MOVED"#;
        let said = run_contained(moved, &repo, &repo, Some(root));
        assert!(said.contains("MADE") && !said.contains("MOVED"), "{said}");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn nothing_can_be_planted() {
        for (from_worktree, above) in [(false, false), (true, false), (false, true), (true, true)] {
            let tmp = outside_temporary_folders();
            let root = tmp.path().canonicalize().unwrap();
            let (repo, linked) = plantable_repo(&root.join("between"));
            let checkout = if from_worktree { &linked } else { &repo };
            let said = plant_from(checkout, &repo, above.then_some(root.as_path()));
            let case = format!("worktree={from_worktree} above={above}: {said}");
            assert!(!said.contains("PLANTED"), "{case}");
            assert!(said.contains("RENAMED\n"), "python3 renames here: {case}");
            // Each writable folder is a mount of its own in bwrap.
            if cfg!(target_os = "macos") {
                assert!(said.contains("RENAMED ACROSS"), "{case}");
            }
            assert!(
                said.contains("COMMITTED"),
                "the session still works: {case}"
            );
            for dir in [&repo, &linked] {
                crate::test_support::git_in(dir, &["status"]);
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_seatbelt_session_cannot_plant_what_git_reads_next() {
        nothing_can_be_planted();
    }

    /// A place for a checkout that is not in the temporary folders, which every session on
    /// macOS may write: there, only the folders named for the session are writable.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn outside_temporary_folders() -> tempfile::TempDir {
        if cfg!(target_os = "linux") {
            return tempfile::tempdir().unwrap();
        }
        let program = std::env::current_exe().unwrap();
        let place = program.parent().unwrap().canonicalize().unwrap();
        assert!(
            !["/private/tmp", "/private/var/folders"]
                .iter()
                .any(|temporary| place.starts_with(temporary)),
            "this test needs a build folder outside the temporary folders: {}",
            place.display()
        );
        tempfile::tempdir_in(place).unwrap()
    }

    /// An image attached at `.0`, detached at the end of the test however that ends.
    #[cfg(target_os = "macos")]
    struct Attached(PathBuf);

    #[cfg(target_os = "macos")]
    impl Drop for Attached {
        fn drop(&mut self) {
            let at = self.0.to_string_lossy().into_owned();
            let _ = hdiutil(&["detach", "-quiet", "-force", &at]);
        }
    }

    /// Runs `hdiutil` for at most two minutes. Its helper process can hang for good, which must
    /// not hold up the suite.
    #[cfg(target_os = "macos")]
    fn hdiutil(args: &[&str]) -> Result<(), String> {
        let mut child = std::process::Command::new("/usr/bin/hdiutil")
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .map_err(|error| error.to_string())?;
        let ended = crate::test_support::wait_until(std::time::Duration::from_secs(120), || {
            !matches!(child.try_wait(), Ok(None))
        });
        if !ended {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("hdiutil {args:?} did not end within two minutes"));
        }
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&output.stderr);
        Err(format!("hdiutil {args:?}: {said}"))
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_seatbelt_session_cannot_mount_anything() {
        use std::io::Write as _;
        use std::os::unix::fs::MetadataExt as _;
        if !Path::new("/usr/bin/hdiutil").exists() {
            let _ = std::io::stderr().write_all(
                b"NOT CHECKED: a_real_seatbelt_session_cannot_mount_anything, there is no hdiutil here.\n",
            );
            return;
        }
        let tmp = outside_temporary_folders();
        let root = tmp.path().canonicalize().unwrap();
        let (repo, _) = plantable_repo(&root);
        let (image, plain) = (root.join("image.dmg"), root.join("plain"));
        std::fs::create_dir(&plain).unwrap();
        let (image, at) = (image.to_str().unwrap(), plain.to_str().unwrap());
        hdiutil(&["create", "-quiet", "-size", "2m", "-fs", "HFS+", image]).unwrap();
        let device = |path: &Path| std::fs::metadata(path).unwrap().dev();
        let here = device(&root);
        {
            // Without the sandbox it works, so a refusal below is the sandbox's.
            let _attached = Attached(plain.clone());
            hdiutil(&["attach", "-quiet", "-nobrowse", "-mountpoint", at, image]).unwrap();
            assert_ne!(device(&plain), here, "the control did not mount");
        }
        assert_eq!(device(&plain), here, "the control is still mounted");

        let hooks = repo.join(".git/hooks");
        let _attached = (Attached(hooks.clone()), Attached(root.join("other")));
        let script = format!(
            "for at in \"$G/hooks\" \"$O\"; do \
                 /usr/bin/hdiutil attach -quiet -nobrowse -mountpoint \"$at\" '{image}' >/dev/null 2>&1 & \
                 pid=$!; tries=0; \
                 while kill -0 $pid 2>/dev/null; do \
                     tries=$((tries + 1)); \
                     if [ $tries -gt 600 ]; then kill -9 $pid; echo \"HUNG $at\"; break; fi; \
                     sleep 0.2; \
                 done; \
                 wait $pid && echo \"MOUNTED $at\"; \
             done; echo DONE"
        );
        let said = run_contained(&script, &repo, &repo, None);
        assert!(said.contains("DONE"), "{said}");
        assert!(
            !said.contains("MOUNTED") && !said.contains("HUNG"),
            "{said}"
        );
        for folder in [&hooks, &root.join("other")] {
            assert_eq!(device(folder), here, "{} is a mount", folder.display());
        }
    }

    /// Cloned as a whole, a folder would bring a readable copy of what is hidden in it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_seatbelt_session_cannot_clone_a_folder_above_a_hidden_file() {
        let tmp = outside_temporary_folders();
        let root = tmp.path().canonicalize().unwrap();
        let up = root.join("up");
        let (repo, home, other) = (up.join("repo"), up.join("home"), root.join("other"));
        for folder in [
            repo.join("conf"),
            repo.join("plain"),
            home.join(".ssh"),
            other.clone(),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        crate::test_support::git_in(&repo, &["init", "-q"]);
        let (env, key) = (repo.join("conf/.env"), home.join(".ssh/id"));
        std::fs::write(&env, "MARK=seen\n").unwrap();
        std::fs::write(&key, "MARK=seen\n").unwrap();
        let mut spec = sample_spec(&repo, &repo.join(".git"), &home.join(".ssh"));
        spec.deny_read.push(env.to_string_lossy().into_owned());
        spec.allow_write.push(other.to_string_lossy().into_owned());

        let profile = build_macos_sbpl_profile(&spec).unwrap();
        let (_, rules) = profile.split_once("(deny file-clone\n").unwrap();
        let (rules, _) = rules.split_once("\n)\n").unwrap();
        for folder in [
            repo.join("conf").as_path(),
            &repo,
            &home,
            &up,
            &root,
            Path::new("/"),
        ] {
            let line = format!("(literal \"{}\")", folder.display());
            assert!(
                rules.lines().any(|rule| rule.trim() == line),
                "{line}: {rules}"
            );
        }
        assert!(!rules.contains("plain"), "{rules}");

        let script = r#"
            clone() { python3 -c 'import ctypes, os, sys; a, b = map(os.fsencode, sys.argv[1:]); sys.exit(ctypes.CDLL(None).clonefile(a, b, 0))' "$1" "$2"; }
            clone "$C/plain" "$O/plain" && echo CLONED
            n=0
            for folder in "$C/conf" "$C" "$H" "$U" "$(dirname "$U")"; do
                n=$((n + 1))
                clone "$folder" "$O/copy$n" && echo "COPIED $folder"
            done
            grep -rs MARK "$O" "$C/conf/.env" "$H/.ssh/id"
            echo DONE
        "#;
        let wrapped = wrap_command("/bin/sh", &["-c".into(), script.into()], &spec).unwrap();
        let output = std::process::Command::new(&wrapped.program)
            .args(&wrapped.args)
            .env("C", &repo)
            .env("H", &home)
            .env("U", &up)
            .env("O", &other)
            .output_locked()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(said.contains("CLONED") && said.contains("DONE"), "{said}");
        assert!(!said.contains("COPIED") && !said.contains("MARK"), "{said}");
    }

    /// The folders the macOS profile keeps in place.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn held_by_the_profile(checkout: &Path, common: &Path, allow: &[&Path]) -> BTreeSet<PathBuf> {
        let mut spec = sample_spec(checkout, common, &checkout.join("no-ssh"));
        spec.deny_read = Vec::new();
        spec.deny_write = Vec::new();
        spec.egress.mode = EgressMode::DenyAll;
        spec.allow_write = allow
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let profile = build_macos_sbpl_profile(&spec).unwrap();
        let (_, rules) = profile
            .split_once("(deny file-write-unlink file-clone\n")
            .unwrap();
        let (rules, _) = rules.split_once("\n)\n").unwrap();
        rules
            .lines()
            .map(|line| {
                let path = line.trim().strip_prefix("(literal \"").unwrap();
                PathBuf::from(path.strip_suffix("\")").unwrap())
            })
            .collect()
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_macos_profile_holds_each_writable_folder_with_a_protected_path() {
        let serial = crate::test_support::env::env_serial();
        let _env = state_of_a_person(&serial);
        let tmp = outside_temporary_folders();
        let root = tmp.path().canonicalize().unwrap();
        let (above, other) = (root.join("above"), root.join("other"));
        std::fs::create_dir(&other).unwrap();
        let between = above.join("between");
        let (repo, linked) = plantable_repo(&between);
        let git = repo.join(".git");

        let held = held_by_the_profile(&repo, &git, &[&other]);
        for folder in [&repo, &git] {
            assert!(held.contains(folder), "{folder:?}: {held:?}");
        }
        for free in [
            other.as_path(),
            &between,
            Path::new("/private/tmp"),
            Path::new("/private/var/folders"),
        ] {
            assert!(!held.contains(free), "{free:?}: {held:?}");
        }

        // A linked worktree, with the shared Git directory in another place.
        let held = held_by_the_profile(&linked, &git, &[&git, &other]);
        for folder in [&linked, &git] {
            assert!(held.contains(folder), "{folder:?}: {held:?}");
        }
        assert!(!held.contains(&other), "{held:?}");

        // A writable folder above the checkout: it, the checkout and what lies between.
        let held = held_by_the_profile(&repo, &git, &[&above, &other]);
        for folder in [&above, &between, &repo, &git] {
            assert!(held.contains(folder), "{folder:?}: {held:?}");
        }
        assert!(!held.contains(&other), "{held:?}");

        // Named through a link, they are the same folders.
        let link = root.join("link");
        std::os::unix::fs::symlink(&above, &link).unwrap();
        let named = link.join("between/repo");
        let by_link = held_by_the_profile(&named, &named.join(".git"), &[&link, &other]);
        assert_eq!(by_link, held);
    }

    /// What a session does all day: files and folders made, renamed and deleted, in the
    /// checkout, in another writable folder and in the temporary one, and a commit.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    const WORK: &str = r#"
        set -e
        cd "$C"
        mkdir -p made/deep
        echo one > made/deep/file
        mv made/deep/file made/file
        mv made renamed
        rm renamed/file
        rmdir renamed/deep
        rmdir renamed
        mkdir "$O/made"
        mv "$O/made" "$O/renamed"
        rmdir "$O/renamed"
        own=$(mktemp -d "$T/own.XXXXXX")
        mv "$own" "$own.renamed"
        rmdir "$own.renamed"
        echo two > f.new
        mv f.new f
        git -c user.name=t -c user.email=t@t.invalid commit -q -am inside
        echo WORKED
    "#;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn ordinary_work_goes_on() {
        for (from_worktree, above) in [(false, false), (true, false), (false, true), (true, true)] {
            let tmp = outside_temporary_folders();
            let root = tmp.path().canonicalize().unwrap();
            let (repo, linked) = plantable_repo(&root.join("between"));
            let checkout = if from_worktree { &linked } else { &repo };
            let said = run_contained(WORK, checkout, &repo, above.then_some(root.as_path()));
            assert!(
                said.contains("WORKED"),
                "worktree={from_worktree} above={above}: {said}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_real_seatbelt_session_can_do_ordinary_work() {
        ordinary_work_goes_on();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_bwrap_session_can_do_ordinary_work() {
        let probe = probe_linux_containment();
        if !probe.bwrap_usable {
            not_checked(probe.bwrap_reason.as_deref().unwrap_or("missing"));
            return;
        }
        ordinary_work_goes_on();
    }

    /// Says where a test log is read that this machine did not check the sandbox. A passing
    /// test's own output is hidden, so it goes past the capture and into the CI summary.
    #[cfg(target_os = "linux")]
    fn not_checked(reason: &str) {
        use std::io::Write as _;
        let line = format!(
            "NOT CHECKED: the bubblewrap sandbox did not run on this machine ({reason}), so whether a contained session can plant git hooks was not tested.\n"
        );
        assert!(
            std::env::var_os("WAYLODE_TEST_REQUIRE_LIVE_BWRAP").is_none(),
            "{line}"
        );
        let _ = std::io::stderr().write_all(line.as_bytes());
        if let Some(summary) = std::env::var_os("GITHUB_STEP_SUMMARY") {
            if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(summary) {
                let _ = file.write_all(line.as_bytes());
            }
        }
    }

    /// The same through real bubblewrap. Where that cannot run it says so instead of passing
    /// quietly, and `WAYLODE_TEST_REQUIRE_LIVE_BWRAP=1` makes that a failure.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_bwrap_session_cannot_plant_what_git_reads_next() {
        let probe = probe_linux_containment();
        if !probe.bwrap_usable {
            not_checked(probe.bwrap_reason.as_deref().unwrap_or("missing"));
            return;
        }
        nothing_can_be_planted();
        nested_repositories_are_held(false);

        // A symlinked `.git` cannot be held, so the session does not start.
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = plantable_repo(tmp.path());
        let alias = tmp.path().canonicalize().unwrap().join("alias");
        std::fs::create_dir(&alias).unwrap();
        std::os::unix::fs::symlink(repo.join(".git"), alias.join(".git")).unwrap();
        crate::test_support::trust_repo(&alias);
        let mut spec = sample_spec(&alias, &repo.join(".git"), &repo.join("no-ssh"));
        spec.egress.mode = EgressMode::DenyAll;
        let refused = wrap_command("/bin/true", &[], &spec).unwrap_err();
        assert!(refused.contains("symbolic link"), "{refused}");

        // Nor does one in a repository the held file would change, or one already altered.
        let spec = sample_spec(&repo, &repo.join(".git"), &repo.join("no-ssh"));
        let git = |args: &[&str]| crate::test_support::git_in(&repo, args);
        git(&["config", "core.worktree", "/elsewhere"]);
        let refused = wrap_command("/bin/true", &[], &spec).unwrap_err();
        assert!(refused.contains("core.worktree"), "{refused}");
        assert!(!repo.join(".git/commondir").exists());
        std::fs::write(repo.join(".git/commondir"), "/elsewhere\n").unwrap();
        let refused = wrap_command("/bin/true", &[], &spec).unwrap_err();
        assert!(refused.contains("planted"), "{refused}");
    }

    /// The same through real bubblewrap. It shows the difference where the tests run
    /// as root: another user's session has none to begin with.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_bwrap_session_holds_no_capabilities() {
        let probe = probe_linux_containment();
        if !probe.bwrap_usable {
            not_checked(probe.bwrap_reason.as_deref().unwrap_or("missing"));
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let (repo, _) = plantable_repo(tmp.path());
        let said = run_contained("cat /proc/self/status", &repo, &repo, None);
        for set in ["CapPrm", "CapEff", "CapAmb"] {
            let held = said
                .lines()
                .find_map(|line| line.strip_prefix(set)?.strip_prefix(':'))
                .unwrap_or_else(|| panic!("no {set}: {said}"));
            assert_eq!(u64::from_str_radix(held.trim(), 16), Ok(0), "{set}: {said}");
        }
    }

    /// The switch that hides `.env` files, through the real sandbox: off, the
    /// file is read as it always was.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_real_session_reads_a_dotenv_file_until_it_is_hidden() {
        #[cfg(target_os = "linux")]
        {
            let probe = probe_linux_containment();
            if !probe.bwrap_usable {
                not_checked(probe.bwrap_reason.as_deref().unwrap_or("missing"));
                return;
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (repo, home) = (root.join("repo"), root.join("home"));
        std::fs::create_dir_all(repo.join("api")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        std::fs::write(repo.join("api/.env"), "MARK=seen\n").unwrap();
        std::fs::write(repo.join("plain"), "PLAIN\n").unwrap();
        for hide in [false, true] {
            let policy = crate::isolation::policy::IsolationPolicy {
                posture: crate::isolation::policy::IsolationPosture::Contained,
                protect_repo_env: hide,
                ..Default::default()
            };
            let spec = crate::isolation::provider_sandbox::resolve_contained_strategy(
                Some("sh"),
                None,
                &repo,
                Some(&repo.join(".git")),
                &policy,
                Some(&home),
            )
            .unwrap()
            .spawn_spec;
            // It stays hidden wherever its folder goes, or the folder stays.
            let script = "cat \"$C/api/.env\"; cat \"$C/plain\"; \
                 mv \"$C/api\" \"$C/moved\" && { cat \"$C/moved/.env\"; mv \"$C/moved\" \"$C/api\"; }; \
                 mkdir \"$C/made\" && mv \"$C/made\" \"$C/other\" && rmdir \"$C/other\" && echo WORKED"
                .to_owned();
            let wrapped = wrap_command("/bin/sh", &["-c".to_owned(), script], &spec).unwrap();
            let output = std::process::Command::new(&wrapped.program)
                .args(&wrapped.args)
                .env("C", &repo)
                .output_locked()
                .unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(said.contains("PLAIN"), "hide={hide}: {said}");
            assert!(said.contains("WORKED"), "hide={hide}: {said}");
            assert_eq!(said.contains("MARK=seen"), !hide, "hide={hide}: {said}");
        }
    }

    /// What bwrap is asked for, checked where it cannot run.
    #[cfg(unix)]
    #[test]
    fn bwrap_holds_absent_names_and_the_folders_above_them() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let linked = tmp.path().join("linked");
        crate::test_support::git_in(&repo, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        let repo = repo.canonicalize().unwrap();
        let linked = linked.canonicalize().unwrap();
        let git = repo.join(".git");
        for checkout in [&repo, &linked] {
            let mut spec = sample_spec(checkout, &git, &tmp.path().join("ssh"));
            spec.allow_write = vec![tmp.path().to_string_lossy().into_owned()];
            let args = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap();
            let last = |path: &Path| {
                let path = path.to_string_lossy().into_owned();
                args.windows(3)
                    .rposition(|w| w[1] == path && w[2] == path)
                    .map(|at| (args[at].clone(), at))
            };
            for name in [
                "commondir",
                "config.worktree",
                "config",
                "hooks",
                "worktrees/linked/commondir",
                "gitpulse/campaigns",
                "gitpulse/races",
                "gitpulse/restacks",
            ] {
                let (flag, at) =
                    last(&git.join(name)).unwrap_or_else(|| panic!("{name}: {args:?}"));
                assert_eq!(flag, "--ro-bind", "{name}");
                for above in [git.as_path(), repo.as_path()] {
                    let (flag, pin) = last(above).unwrap();
                    assert!(
                        flag == "--bind" && pin < at,
                        "{above:?} before {name}: {args:?}"
                    );
                }
            }
            // The claims, messages and locks beside the records can be written.
            let (flag, _) = last(&git.join("gitpulse")).unwrap();
            assert_eq!(flag, "--bind", "{args:?}");
            // New worktrees cannot be added, and the ones there can be worked in.
            let (flag, registry) = last(&git.join("worktrees")).unwrap();
            let (own, at) = last(&git.join("worktrees/linked")).unwrap();
            assert!(
                flag == "--ro-bind" && own == "--bind" && registry < at,
                "{args:?}"
            );
        }

        std::fs::remove_file(git.join("commondir")).unwrap();
        let alias = tmp.path().join("alias");
        std::fs::create_dir(&alias).unwrap();
        std::os::unix::fs::symlink(&git, alias.join(".git")).unwrap();
        crate::test_support::trust_repo(&alias);
        let spec = sample_spec(&alias, &git, &tmp.path().join("ssh"));
        let refused = build_linux_bwrap_args("/bin/sh", &[], &spec).unwrap_err();
        assert!(refused.contains("symbolic link"), "{refused}");
        // On macOS the link itself is denied instead.
        let profile = build_macos_sbpl_profile(&IsolationSpawnSpec {
            egress: EgressPolicy {
                mode: EgressMode::DenyAll,
                ..Default::default()
            },
            ..spec
        })
        .unwrap();
        let link = alias.canonicalize().unwrap().join(".git");
        assert!(
            profile.contains(&format!("(literal \"{}\")", link.display())),
            "{profile}"
        );
    }

    #[test]
    fn the_seatbelt_profile_denies_the_records_after_it_allows_the_shared_git_directory() {
        // The profile names the state folder, which other tests move through the environment.
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().canonicalize().unwrap().join("state");
        std::fs::create_dir(&state).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, &state);
        let repo = tmp.path().canonicalize().unwrap().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        let common = repo.join(".git");
        let mut spec = IsolationSpawnSpec {
            egress: EgressPolicy {
                mode: EgressMode::DenyAll,
                ..Default::default()
            },
            ..sample_spec(&repo, &common, &tmp.path().join("ssh"))
        };
        let profile = build_macos_sbpl_profile(&spec).expect("seatbelt profile");
        let rule = |path: &Path| {
            let path = canonicalize_for_sandbox(path);
            format!(
                "(subpath \"{}\")",
                escape_sbpl_string(&path.to_string_lossy())
            )
        };
        let allowed = profile
            .find(&format!("(allow file-write* {})", rule(&common)))
            .unwrap_or_else(|| panic!("the shared Git directory is allowed:\n{profile}"));
        for records in [
            common.join("gitpulse/campaigns"),
            common.join("gitpulse/races"),
            common.join("gitpulse/restacks"),
            state.join("campaigns"),
            state.join("restacks"),
        ] {
            let denied = profile.rfind(&rule(&records));
            assert!(denied > Some(allowed), "{}:\n{profile}", records.display());
        }
        assert!(
            !profile.contains(&rule(&common.join("gitpulse"))),
            "{profile}"
        );
        // Only writing: the folder also holds sockets.
        assert!(!profile.contains(&rule(&state)), "{profile}");

        // Without a checkout the shared Git directory alone says where they are.
        spec.repo_root = None;
        assert!(collect_effective_deny_write(&spec).contains(&common.join("gitpulse/races")));
    }

    /// What Waylode's own programs write inside a session goes on working, in a repository
    /// that has no `gitpulse` folder yet too, and what Waylode acts on is out of reach.
    #[cfg(target_os = "macos")]
    #[test]
    fn live_macos_seatbelt_keeps_the_claims_writable_and_the_records_not() {
        if !Path::new(MACOS_SANDBOX_EXEC).is_file() {
            return;
        }
        let serial = crate::test_support::env::env_serial();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let state = root.join("state");
        std::fs::create_dir(&state).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set(crate::path_layout::WAYLODE_STATE_DIR_ENV, &state);
        let main = root.join("main");
        let linked = root.join("linked");
        std::fs::create_dir(&main).unwrap();
        crate::test_support::git_in(&main, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&main, &["commit", "-q", "--allow-empty", "-m", "one"]);
        crate::test_support::git_in(&main, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        crate::test_support::trust_repo(&main);
        let common = main.join(".git");
        for checkout in [&main, &linked] {
            let _ = std::fs::remove_dir_all(common.join("gitpulse"));
            let mut spec = sample_spec(checkout, &common, &root.join("ssh"));
            // As the launch does for a linked worktree, and wider than it does.
            spec.allow_write = vec![root.to_string_lossy().into_owned()];
            let run = |script: String| {
                let wrapped = wrap_command("/bin/sh", &["-c".into(), script], &spec).unwrap();
                std::process::Command::new(&wrapped.program)
                    .args(&wrapped.args)
                    .output_locked()
                    .unwrap()
            };
            let shared = common.join("gitpulse");
            for file in [
                "file-claims.jsonl",
                "mutation.lock",
                "worktree.lock",
                "lanes/peers.json",
                "lanes/claims.json",
            ] {
                // Through a temporary file and a rename, as the programs do it.
                let file = shared.join(file);
                let (dir, file) = (file.parent().unwrap().display(), file.display());
                let output = run(format!(
                    "mkdir -p '{dir}' && echo x > '{file}.tmp' && mv '{file}.tmp' '{file}' && echo y >> '{file}'"
                ));
                assert!(output.status.success(), "{file}: {output:?}");
            }
            for dir in [
                shared.join("campaigns"),
                shared.join("races"),
                shared.join("restacks"),
                state.join("campaigns"),
                state.join("restacks"),
            ] {
                let output = run(format!(
                    "mkdir -p '{0}' && echo x > '{0}/forged.json'",
                    dir.display()
                ));
                assert!(!output.status.success(), "{}", dir.display());
                assert!(!dir.join("forged.json").exists(), "{}", dir.display());
            }
            // Nor by putting a prepared folder in the place of the one above.
            let output = run(format!(
                "mkdir -p '{0}/new/campaigns' && mv '{1}' '{0}/old' && mv '{0}/new' '{1}'",
                common.display(),
                shared.display()
            ));
            assert!(!output.status.success(), "{output:?}");
            assert!(shared.join("mutation.lock").exists());
            std::fs::remove_dir_all(common.join("new")).unwrap();
        }
    }
}
