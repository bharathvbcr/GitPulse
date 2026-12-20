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
use crate::isolation::git_signing_broker::{
    parse_and_validate_broker_endpoint, BrokerEndpointKind,
};
use crate::isolation::policy::{
    expand_protected_git_paths, resolve_git_toplevel, valid_bridge_socket_path, EgressMode,
    IsolationSpawnSpec, SandboxOwner,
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

/// Resolves the `waylode-ptyd` executable used to run the in-sandbox
/// `egress-bridge` inside Linux `bwrap --unshare-net`.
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

/// Builds `/usr/bin/bwrap` argv for Linux Contained mode (`--unshare-pid --unshare-ipc`).
///
/// Under `EgressMode::DenyAll` and `EgressMode::Allowlist`, always passes
/// `--unshare-net`. Under `EgressMode::Allowlist`, fails closed unless a host
/// Unix bridge socket and `waylode-ptyd` bridge binary are present, bind-mounts
/// only that socket at [`SANDBOX_EGRESS_BRIDGE_SOCKET`], and wraps the command
/// in `waylode-ptyd egress-bridge`.
pub fn build_linux_bwrap_args(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
) -> Result<Vec<String>, String> {
    build_linux_bwrap_args_with_bridge(program, args, spec, resolve_egress_bridge_binary)
}

pub(crate) fn build_linux_bwrap_args_with_bridge<F>(
    program: &str,
    args: &[String],
    spec: &IsolationSpawnSpec,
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
        }
        EgressMode::Open => {
            bwrap.push("--".to_owned());
            bwrap.push(program.to_owned());
            bwrap.extend(args.iter().cloned());
        }
    }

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
            egress_proxy_bridge_socket: None,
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
                egress_proxy_bridge_socket: None,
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
            // Linux WaylodeBwrap Allowlist fails closed without a Unix bridge socket.
            let err = wrap_command_with_binary_check("/bin/sh", &[], &spec, |_| true).unwrap_err();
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
            assert!(wrapped.env.is_empty());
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
                let exe = std::env::current_exe().ok()?;
                exe.ancestors()
                    .skip(1)
                    .take(5)
                    .map(|dir| dir.join(crate::terminal::host::BINARY))
                    .find(|p| p.is_file())
            })
            .or_else(|| {
                let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("target/debug")
                    .join(crate::terminal::host::BINARY);
                p.is_file().then_some(p)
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
