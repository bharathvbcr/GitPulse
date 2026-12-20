//! Step 2: OS-level sandbox wrapper ONLY for sandbox-less providers (`grok`) and raw shells.
//!
//! - macOS: fixed `/usr/bin/sandbox-exec` with generated SBPL profile.
//! - Linux: fixed `/usr/bin/bwrap` (bubblewrap) with `--unshare-pid --unshare-ipc`.
//! - Windows or missing OS binary: fails closed (never degrades silently to unsandboxed).
//! - Provider-owned sandboxes (`ProviderCodex`, `ProviderClaude`, `ProviderAgy`): REFUSED
//!   to guarantee zero Seatbelt/bwrap nesting over provider sandboxes.

use crate::isolation::git_signing_broker::{
    parse_and_validate_broker_endpoint, BrokerEndpointKind,
};
use crate::isolation::policy::{
    expand_protected_git_paths, resolve_git_toplevel, EgressMode, IsolationSpawnSpec, SandboxOwner,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Fixed trusted OS sandbox binary paths (never resolved from mutable `PATH`).
pub const MACOS_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
pub const LINUX_BWRAP: &str = "/usr/bin/bwrap";
pub const LINUX_PASTA: &str = "/usr/bin/pasta";

/// Fixed, non-writable directories searched in order for Linux sandbox launchers
/// (`bwrap`, `pasta`). Ambient `PATH` is never consulted.
pub const TRUSTED_LINUX_SANDBOX_DIRS: &[&str] = &[
    "/usr/bin",
    "/bin",
    "/usr/local/bin",
    "/run/current-system/sw/bin",
];

/// Explicit operator-configured path overrides for Linux sandbox binaries.
pub const BWRAP_PATH_ENV: &str = "WAYLODE_BWRAP_PATH";
pub const PASTA_PATH_ENV: &str = "WAYLODE_PASTA_PATH";
const MANVI_BWRAP_PATH_ENV: &str = "MANVI_BWRAP_PATH";
const MANVI_PASTA_PATH_ENV: &str = "MANVI_PASTA_PATH";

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

    if !spec.deny_read.is_empty() {
        sbpl.push_str("(deny file-read* file-write* file-link file-clone\n");
        for path in &spec.deny_read {
            let canon = canonicalize_for_sandbox(Path::new(path));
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
        EgressMode::Open => {
            // Even under Open IP egress, deny outbound AF_UNIX sockets so
            // sandboxed lanes cannot connect to host SSH/GPG/Docker sockets.
            sbpl.push_str("(deny network-outbound (remote unix-socket))\n");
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

    if let Some(repo) = &spec.repo_root {
        let toplevel = resolve_git_toplevel(Path::new(repo)).unwrap_or_else(|| PathBuf::from(repo));
        let canon = canonicalize_for_sandbox(&toplevel);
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

    for path in collect_effective_deny_write(spec) {
        let canon = canonicalize_for_sandbox(&path);
        if canon.exists() {
            let s = canon.to_string_lossy().into_owned();
            bwrap.extend(["--ro-bind".to_owned(), s.clone(), s]);
        }
    }

    bwrap.extend(host_broker_mask_args(Path::new("/"), host_uid()));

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

    match spec.egress.mode {
        EgressMode::DenyAll => {
            bwrap.push("--unshare-net".to_owned());
        }
        EgressMode::Allowlist => {
            // `pasta` provides the isolated network namespace forwarding only
            // the host loopback proxy TCP port; validate the port here so
            // Allowlist never runs without a valid proxy port.
            spec.egress_proxy_addr
                .as_deref()
                .and_then(crate::isolation::policy::proxy_port)
                .filter(|&p| p > 0)
                .ok_or_else(|| {
                    "Fail-closed: Linux Allowlist sandbox requires a valid egress proxy port (1..65535)"
                        .to_owned()
                })?;
        }
        EgressMode::Open => {}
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
    wrap_command_with_resolver(program, args, spec, |name| match name {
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
        other => Err(format!("Fail-closed: unknown sandbox binary '{other}'")),
    })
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
    wrap_command_with_resolver(program, args, spec, |name| match name {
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
        other => Err(format!("Fail-closed: unknown sandbox binary '{other}'")),
    })
}

pub(crate) fn wrap_command_with_resolver<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
    resolve_binary: F,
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
        let bwrap_args = build_linux_bwrap_args(program, args, spec)?;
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
            let pasta_path = resolve_binary("pasta")?;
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
        let _ = (program, args, resolve_binary);
        Err("Fail-closed: OS-level sandbox is unsupported on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::{EgressPolicy, IsolationPosture, ResourceLimits};
    #[cfg(target_os = "macos")]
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
            scoped_git_signing: false,
            signing_broker_endpoint: None,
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
                scoped_git_signing: false,
                signing_broker_endpoint: None,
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

        // Valid port with missing pasta must fail closed.
        spec.egress_proxy_addr = Some("127.0.0.1:41234".into());
        let missing_pasta =
            wrap_command_with_binary_check("/bin/sh", &[], &spec, |bin| bin != LINUX_PASTA)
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
            .output()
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
            sock_path.display()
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
}
