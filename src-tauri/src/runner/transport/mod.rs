//! Unified cross-OS SSH transport layer, machine-identity deduplication,
//! and unidirectional trust boundary for remote runners and Mavi SSH sessions.
//!
//! # Security invariants
//!
//! - **Zero TOFU.** Every OpenSSH invocation forces `StrictHostKeyChecking=yes`,
//!   `ForwardAgent=no`, `ForwardX11=no`, `ClearAllForwardings=yes`,
//!   `PermitLocalCommand=no`, `ConnectTimeout=10`, and places the destination
//!   after `--`.
//! - **Cross-OS discovery without new dependencies.** Unix resolves
//!   `/usr/bin/ssh` first (falling back to `PATH`), while Windows resolves
//!   `C:\Windows\System32\OpenSSH\ssh.exe` first (falling back to `PATH`) and
//!   applies `CREATE_NO_WINDOW` when spawning.
//! - **Host-key fingerprint machine identity.** Machines are keyed by their
//!   canonical `SHA256:<b64>` host-key fingerprint (`herdr-app#1282`), so a
//!   machine reached over both LAN and Tailscale aliases deduplicates cleanly.
//! - **Unidirectional trust boundary.** Remote hosts can never invoke local
//!   RPCs (`herdr-core#121`), clipboard access remains local-only
//!   (`herdr#4833`), and `file://` URIs originating from remote sessions
//!   resolve strictly on the remote target (`herdr-app#1453`).
//! - **Explicit ungated posture.** When verified remote Manvi hooks are absent,
//!   sessions carry [`RemotePosture::Ungated`] (`"Remote · Ungated"`) and
//!   refuse unattended permission modes (`bypass`, `preapproved`, `auto_review`).

pub mod auth_sock;
pub mod config_parse;
pub mod remote_ops;
pub mod supervisor;
pub mod via;

use super::error::{Code, RunnerRefusal};
use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Canonical Unix OpenSSH binary path.
pub const UNIX_SSH_PATH: &str = "/usr/bin/ssh";

/// Canonical Windows OpenSSH Client binary path.
pub const WINDOWS_OPENSSH_PATH: &str = r"C:\Windows\System32\OpenSSH\ssh.exe";

/// Win32 process creation flag suppressing console window flashes on Windows.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Hard security options carried by every OpenSSH transport invocation.
pub const HARD_SSH_OPTIONS: [&str; 6] = [
    "StrictHostKeyChecking=yes",
    "ForwardAgent=no",
    "ForwardX11=no",
    "ClearAllForwardings=yes",
    "PermitLocalCommand=no",
    "ConnectTimeout=10",
];

/// Keepalive options detecting silent network drops within ~60 seconds.
pub const KEEPALIVE_SSH_OPTIONS: [&str; 2] = ["ServerAliveInterval=15", "ServerAliveCountMax=4"];

/// Connection-sharing persist duration (in seconds) for batch calls: capped at
/// ten so a master that lost its link is gone before the next burst reuses it.
pub const DEFAULT_CONTROL_PERSIST_SECS: u32 = 10;

/// Badge text displayed whenever verified remote Manvi hooks are absent.
pub const REMOTE_UNGATED_BADGE: &str = "Remote · Ungated";

/// Badge text displayed when verified remote Manvi hooks are active.
pub const REMOTE_GATED_BADGE: &str = "Remote · Gated";

/// Applies `CREATE_NO_WINDOW` to `cmd` on Windows; no-op on non-Windows targets.
#[cfg(windows)]
pub fn apply_no_window(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Applies `CREATE_NO_WINDOW` to `cmd` on Windows; no-op on non-Windows targets.
#[cfg(not(windows))]
pub fn apply_no_window(_cmd: &mut std::process::Command) {}

/// Discovers the local OpenSSH client binary across Unix and Windows.
///
/// Checks the platform's canonical system location first (`/usr/bin/ssh` on
/// Unix, `C:\Windows\System32\OpenSSH\ssh.exe` on Windows), then falls back to
/// `PATH` lookup via `engine::process::find_external_tool_with`.
pub fn discover_ssh_binary() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let defaults = if cfg!(windows) {
        vec![PathBuf::from(WINDOWS_OPENSSH_PATH)]
    } else {
        vec![PathBuf::from(UNIX_SSH_PATH)]
    };
    discover_ssh_binary_with(path_var.as_deref(), home.as_deref(), &defaults)
}

/// Injectable variant of [`discover_ssh_binary`] for deterministic tests.
pub fn discover_ssh_binary_with(
    path_var: Option<&OsStr>,
    home: Option<&OsStr>,
    default_candidates: &[PathBuf],
) -> Option<PathBuf> {
    for candidate in default_candidates {
        if is_ssh_binary_available(candidate) {
            return Some(candidate.clone());
        }
    }
    crate::engine::process::find_external_tool_with("ssh", path_var, home)
        .map(PathBuf::from)
        .filter(|path| is_ssh_binary_available(path))
}

/// Returns the best available OpenSSH path, or the platform's canonical
/// fallback path when none is currently present on disk.
pub fn default_ssh_path() -> PathBuf {
    discover_ssh_binary().unwrap_or_else(|| {
        if cfg!(windows) {
            PathBuf::from(WINDOWS_OPENSSH_PATH)
        } else {
            PathBuf::from(UNIX_SSH_PATH)
        }
    })
}

/// Whether `path` points to an existing OpenSSH executable file on any OS.
pub fn is_ssh_binary_available(path: &Path) -> bool {
    path.is_file()
}

/// Resolves a sibling OpenSSH tool (`ssh-keyscan`, `ssh-keygen`) next to `ssh`,
/// preserving `.exe` on Windows when `ssh` has an `.exe` extension (handles
/// both `/` and `\` separators cleanly across OSes).
pub fn sibling_ssh_tool(ssh: &Path, tool_name: &str) -> PathBuf {
    let raw = ssh.to_string_lossy();
    let is_exe = raw.to_ascii_lowercase().ends_with(".exe");
    let final_name = if is_exe && !tool_name.to_ascii_lowercase().ends_with(".exe") {
        format!("{tool_name}.exe")
    } else {
        tool_name.to_string()
    };
    if let Some(sep) = raw.rfind(['/', '\\']) {
        PathBuf::from(format!("{}{}", &raw[..=sep], final_name))
    } else {
        ssh.with_file_name(final_name)
    }
}

/// Validates a strict `~/.ssh/config` runner alias: letters, digits, `.`, `_`,
/// `-`, starting with an ASCII alphanumeric, at most 64 bytes, and valid as a
/// Git ref segment.
pub fn validate_host_alias(alias: &str) -> Result<(), RunnerRefusal> {
    let bytes = alias.as_bytes();
    let ok = !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && !alias.contains("..")
        && !alias.ends_with('.')
        && !alias.ends_with(".lock");
    if ok {
        Ok(())
    } else {
        Err(RunnerRefusal::new(
            Code::RunnerNotReady,
            "A runner is named by an ~/.ssh/config host alias: letters, digits, '.', '_' and '-', \
             starting with a letter or digit, at most 64 characters.",
        ))
    }
}

/// Whether `host` is a valid SSH destination (`alias` or `user@host`): no
/// leading `-`, at most one `@`, not starting/ending with `@`, at most 255
/// bytes, drawn only from `[A-Za-z0-9._-@]`.
pub fn valid_ssh_destination(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && !host.starts_with('-')
        && !host.starts_with('@')
        && !host.ends_with('@')
        && host.matches('@').count() <= 1
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
}

/// Whether `dir` is a safe remote POSIX directory (`/`-absolute, `~`, or `~/…`)
/// with no NUL, CR, or LF and at most 4096 bytes.
pub fn valid_remote_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir.len() <= 4096
        && (dir.starts_with('/') || dir == "~" || dir.starts_with("~/"))
        && !dir.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r')
}

/// Whether `text` matches the recorded-path alphabet safe to single-quote
/// directly on a remote command line: `^[A-Za-z0-9 ._/@+:=,-]+$`.
pub fn is_recorded_path(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 4096
        && text.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b' ' | b'.' | b'_' | b'/' | b'@' | b'+' | b':' | b'=' | b',' | b'-'
                )
        })
}

/// Whether `text` can be one word on one remote command line: not empty, at
/// most 4096 bytes, and no NUL, LF or CR. Everything else (spaces, quotes,
/// `$`, backticks, parentheses, non-ASCII) is data that [`sh_quote_posix`]
/// carries intact, so a real folder or `PATH` is never refused for its
/// spelling. [`is_recorded_path`] stays the rule for the paths this machine puts
/// inside a local `ssh -o` option, where no quoting reaches.
pub fn is_remote_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 4096
        && !text.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r')
}

fn refuse_remote_text(text: &str) -> RunnerRefusal {
    let printable: String = text
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(80)
        .collect();
    RunnerRefusal::new(
        Code::RunnerNotReady,
        format!(
            "'{printable}' is empty, too long, or holds a line break, so Waylode will not put it \
             on a command line for a runner."
        ),
    )
}

/// The one quoting owner for words on a remote command line: `text` as a single
/// POSIX single-quoted word, or a refusal when it is not [`is_remote_text`].
pub fn sh_quote_recorded(text: &str) -> Result<String, RunnerRefusal> {
    if is_remote_text(text) {
        Ok(sh_quote_posix(text))
    } else {
        Err(refuse_remote_text(text))
    }
}

/// A remote directory as one shell word: [`sh_quote_recorded`], except that a
/// leading `~/` stays outside the quotes so the remote shell expands it (and a
/// bare `~` is left alone). The same rule as Mavi's `quoted_dir`.
pub fn quote_remote_dir(dir: &str) -> Result<String, RunnerRefusal> {
    if !is_remote_text(dir) {
        return Err(refuse_remote_text(dir));
    }
    Ok(if dir == "~" {
        "~".to_string()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        if rest.is_empty() {
            "~/".to_string()
        } else {
            format!("~/{}", sh_quote_posix(rest))
        }
    } else {
        sh_quote_posix(dir)
    })
}

/// POSIX single-quoting for arbitrary non-NUL shell arguments.
pub fn sh_quote_posix(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// Computes the sorted, deduplicated list of environment variables scrubbed
/// from every SSH child (`STRIPPED_ENV` plus every `GITPULSE_*` and
/// `WAYLODE_*` variable present in `vars`).
pub fn scrubbed_env_names_from(vars: impl IntoIterator<Item = std::ffi::OsString>) -> Vec<String> {
    let mut names: BTreeSet<String> = crate::runner::launch::STRIPPED_ENV
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    for name in vars {
        if let Some(text) = name.to_str() {
            if text.starts_with("GITPULSE_") || text.starts_with("WAYLODE_") {
                names.insert(text.to_string());
            }
        }
    }
    names.into_iter().collect()
}

/// Validates and normalizes a local SSH filesystem path (`known_hosts`,
/// `config_file`, `identity_file`) across Unix and Windows.
///
/// Accepts Unix paths and Windows drive-letter paths (including spaces),
/// rejects UNC shares (`\\server\share`), verbatim prefixes (`\\?\...`), bare
/// backslashes, quotes, NUL, CR, LF, control characters, and shell
/// metacharacters, and normalizes Windows `\` separators to `/` for OpenSSH
/// options and `core.sshCommand`.
pub fn normalize_local_ssh_path(text: &str) -> Option<String> {
    if text.is_empty()
        || text.len() > 4096
        || text.starts_with(r"\\")
        || text == r"\"
        || text
            .chars()
            .any(|c| matches!(c, '"' | '\'' | '\n' | '\r' | '\0') || c.is_control())
    {
        return None;
    }
    let normalized = text.replace('\\', "/");
    is_recorded_path(&normalized).then_some(normalized)
}

/// Whether `text` is a valid local SSH filesystem path on Unix or Windows.
pub fn is_valid_local_ssh_path(text: &str) -> bool {
    normalize_local_ssh_path(text).is_some()
}

/// Whether `text` is an absolute local SSH filesystem path on Unix (`/…`) or
/// Windows (`C:\…` / `C:/…`) with no `..` traversal components.
pub fn is_absolute_local_ssh_path(text: &str) -> bool {
    let Some(normalized) = normalize_local_ssh_path(text) else {
        return false;
    };
    if normalized.split('/').any(|part| part == "..") {
        return false;
    }
    let bytes = normalized.as_bytes();
    let is_unix_abs = normalized.starts_with('/') && !normalized.starts_with("//");
    let is_windows_abs =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/';
    is_unix_abs || is_windows_abs
}

/// Validates and quotes a pinned `known_hosts` path for OpenSSH's `-o
/// UserKnownHostsFile="<path>"` option.
pub fn format_known_hosts_option(known_hosts: &Path) -> Result<String, RunnerRefusal> {
    let path_str = known_hosts.to_str().ok_or_else(|| {
        RunnerRefusal::new(
            Code::InvalidConfig,
            "Pinned known_hosts path is not valid UTF-8.",
        )
    })?;
    let normalized = normalize_local_ssh_path(path_str).ok_or_else(|| {
        RunnerRefusal::new(
            Code::InvalidConfig,
            "Pinned known_hosts path contains characters Waylode will not pass to ssh.",
        )
    })?;
    Ok(format!("UserKnownHostsFile=\"{normalized}\""))
}

/// Builds the common hardened OpenSSH option prefix shared across runner and
/// Mavi SSH invocations.
pub fn build_common_options(
    config_file: Option<&Path>,
    known_hosts_file: Option<&Path>,
    control_dir: Option<&Path>,
    control_persist_secs: u32,
) -> Result<Vec<String>, RunnerRefusal> {
    let mut args: Vec<String> = Vec::new();
    if let Some(config) = config_file {
        let raw = config.to_string_lossy();
        let normalized = normalize_local_ssh_path(&raw).unwrap_or_else(|| raw.into_owned());
        args.push("-F".into());
        args.push(normalized);
    }
    if let Some(known_hosts) = known_hosts_file {
        args.push("-o".into());
        args.push(format_known_hosts_option(known_hosts)?);
    }
    for option in HARD_SSH_OPTIONS {
        args.push("-o".into());
        args.push(option.into());
    }
    if let Some(dir) = control_dir {
        for option in [
            "ControlMaster=auto".to_string(),
            format!("ControlPath={}/%C", dir.display()),
            format!("ControlPersist={control_persist_secs}"),
        ] {
            args.push("-o".into());
            args.push(option);
        }
    }
    Ok(args)
}

/// Builds the hardened non-interactive OpenSSH argument vector used by Mavi
/// remote sessions (`-T`, `BatchMode=yes`, `HARD_SSH_OPTIONS`, keepalives,
/// `--`, destination, remote command).
pub fn build_mavi_ssh_args(host: &str, remote: &str) -> Vec<String> {
    let mut args: Vec<String> = Vec::with_capacity(24);
    args.push("-T".into());
    for option in HARD_SSH_OPTIONS {
        args.push("-o".into());
        args.push(option.into());
    }
    args.push("-o".into());
    args.push("BatchMode=yes".into());
    for option in KEEPALIVE_SSH_OPTIONS {
        args.push("-o".into());
        args.push(option.into());
    }
    args.push("--".into());
    args.push(host.to_owned());
    args.push(remote.to_owned());
    args
}

// ---------------------------------------------------------------------------
// Machine identity keyed by SSH host-key fingerprint (herdr-app#1282)
// ---------------------------------------------------------------------------

/// Validates a canonical `SHA256:<unpadded-base64>` SSH host-key fingerprint
/// (must decode to exactly 32 SHA-256 digest bytes).
pub fn validate_host_key_fingerprint(fingerprint: &str) -> Result<String, RunnerRefusal> {
    let trimmed = fingerprint.trim();
    let Some(b64) = trimmed.strip_prefix("SHA256:") else {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            "Host key fingerprint must start with 'SHA256:'.",
        ));
    };
    let unpadded = b64.trim_end_matches('=');
    let decoded = STANDARD_NO_PAD.decode(unpadded).map_err(|_| {
        RunnerRefusal::new(
            Code::HostKeyUnknown,
            "Host key fingerprint is not valid SHA256 base64.",
        )
    })?;
    if decoded.len() != 32 {
        return Err(RunnerRefusal::new(
            Code::HostKeyUnknown,
            "Host key fingerprint does not encode a 32-byte SHA-256 digest.",
        ));
    }
    Ok(format!("SHA256:{unpadded}"))
}

/// One physical or virtual remote machine, canonically identified by its SSH
/// host-key fingerprint rather than by transient alias or IP address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineIdentity {
    /// Canonical `SHA256:<unpadded-b64>` host-key fingerprint.
    pub host_key_fingerprint: String,
    /// First registered alias for display and default dialing.
    pub primary_alias: String,
    /// All aliases known to resolve to this same machine (e.g. LAN + Tailscale).
    pub known_aliases: Vec<String>,
    /// Observed resolved endpoints (`host:port`) that presented this host key.
    pub resolved_endpoints: Vec<String>,
}

/// Outcome of registering or merging a machine observation into
/// [`MachineIdentityIndex`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineMergeOutcome {
    /// First time this host-key fingerprint was observed.
    Registered { fingerprint: String },
    /// Fingerprint matched an existing machine; any new alias/endpoint was
    /// deduplicated onto the existing entry instead of creating a duplicate.
    Deduplicated {
        fingerprint: String,
        existing_primary: String,
        added_alias: bool,
    },
}

/// Deduplicates remote machines across LAN, Tailscale, and multiple SSH
/// aliases by keying every identity on its verified SSH host-key fingerprint
/// (`herdr-app#1282`).
#[derive(Debug, Default, Clone)]
pub struct MachineIdentityIndex {
    by_fingerprint: BTreeMap<String, MachineIdentity>,
    alias_to_fingerprint: BTreeMap<String, String>,
}

impl MachineIdentityIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a verified `(fingerprint, alias, endpoint)` observation.
    ///
    /// - Same fingerprint under a second alias (e.g. `mini.local` and
    ///   `mini.ts.net`) merges into one [`MachineIdentity`] (deduplication).
    /// - Same alias presenting a DIFFERENT fingerprint is refused with
    ///   [`Code::HostKeyChanged`] and never silently rebound.
    pub fn register_or_merge(
        &mut self,
        fingerprint: &str,
        alias: &str,
        endpoint: Option<&str>,
    ) -> Result<MachineMergeOutcome, RunnerRefusal> {
        let canonical_fp = validate_host_key_fingerprint(fingerprint)?;
        if !valid_ssh_destination(alias) {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                "Machine alias contains disallowed SSH destination characters.",
            ));
        }

        if let Some(existing_fp) = self.alias_to_fingerprint.get(alias) {
            if existing_fp != &canonical_fp {
                return Err(RunnerRefusal::new(
                    Code::HostKeyChanged,
                    format!(
                        "Alias '{alias}' presented host key {canonical_fp}, which disagrees with \
                         recorded fingerprint {existing_fp}."
                    ),
                ));
            }
        }

        let clean_endpoint = endpoint
            .map(str::trim)
            .filter(|e| !e.is_empty() && e.len() <= 255);

        if let Some(identity) = self.by_fingerprint.get_mut(&canonical_fp) {
            let mut added_alias = false;
            if !identity.known_aliases.iter().any(|a| a == alias) {
                identity.known_aliases.push(alias.to_string());
                added_alias = true;
            }
            if let Some(ep) = clean_endpoint {
                if !identity.resolved_endpoints.iter().any(|e| e == ep) {
                    identity.resolved_endpoints.push(ep.to_string());
                }
            }
            self.alias_to_fingerprint
                .insert(alias.to_string(), canonical_fp.clone());
            return Ok(MachineMergeOutcome::Deduplicated {
                fingerprint: canonical_fp,
                existing_primary: identity.primary_alias.clone(),
                added_alias,
            });
        }

        let mut endpoints = Vec::new();
        if let Some(ep) = clean_endpoint {
            endpoints.push(ep.to_string());
        }
        let identity = MachineIdentity {
            host_key_fingerprint: canonical_fp.clone(),
            primary_alias: alias.to_string(),
            known_aliases: vec![alias.to_string()],
            resolved_endpoints: endpoints,
        };
        self.by_fingerprint.insert(canonical_fp.clone(), identity);
        self.alias_to_fingerprint
            .insert(alias.to_string(), canonical_fp.clone());
        Ok(MachineMergeOutcome::Registered {
            fingerprint: canonical_fp,
        })
    }

    pub fn by_fingerprint(&self, fingerprint: &str) -> Option<&MachineIdentity> {
        let canonical = validate_host_key_fingerprint(fingerprint).ok()?;
        self.by_fingerprint.get(&canonical)
    }

    pub fn by_alias(&self, alias: &str) -> Option<&MachineIdentity> {
        let fp = self.alias_to_fingerprint.get(alias)?;
        self.by_fingerprint.get(fp)
    }

    pub fn len(&self) -> usize {
        self.by_fingerprint.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_fingerprint.is_empty()
    }

    pub fn all(&self) -> Vec<MachineIdentity> {
        self.by_fingerprint.values().cloned().collect()
    }
}

// ---------------------------------------------------------------------------
// Unidirectional trust boundary & RemotePosture
// ---------------------------------------------------------------------------

/// Whether verified remote Manvi policy hooks are enforcing commands on the
/// remote host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemotePosture {
    /// Verified remote Manvi hooks are absent (default): badge is
    /// `"Remote · Ungated"` and unattended modes (`bypass`, `preapproved`,
    /// `auto_review`) are refused fail-closed.
    #[default]
    Ungated,
    /// Verified remote Manvi hooks are active on the remote host.
    Gated,
}

impl RemotePosture {
    pub const fn from_verified_manvi_hooks(verified_remote_hooks_present: bool) -> Self {
        if verified_remote_hooks_present {
            Self::Gated
        } else {
            Self::Ungated
        }
    }

    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Ungated => REMOTE_UNGATED_BADGE,
            Self::Gated => REMOTE_GATED_BADGE,
        }
    }

    pub const fn is_ungated(self) -> bool {
        matches!(self, Self::Ungated)
    }

    /// Refuses unattended permission modes (`bypass`, `preapproved`,
    /// `auto_review`) whenever the remote host is [`RemotePosture::Ungated`].
    pub fn check_permission_mode(self, permission_mode: Option<&str>) -> Result<(), RunnerRefusal> {
        if self.is_ungated() {
            crate::runner::launch::refuse_mode(permission_mode)
        } else {
            Ok(())
        }
    }
}

/// Clipboard isolation rule for remote sessions (`herdr#4833`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardPolicy {
    /// Clipboard remains strictly local; remote sessions cannot read or write
    /// the local desktop clipboard implicitly.
    LocalOnly,
}

/// Resolution rule for `file://` URIs emitted from a remote session
/// (`herdr-app#1453`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileUriResolution {
    /// Remote `file://` links resolve on the remote machine, never against the
    /// local laptop filesystem.
    RemoteTarget,
}

/// A `file://` reference resolved safely onto a remote host rather than local
/// disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFileRef {
    pub remote_host: String,
    pub remote_path: String,
    /// Always `false`: callers must never pass `remote_path` to local `std::fs`.
    pub is_local: bool,
}

/// Explicit unidirectional trust boundary between the local desktop host and
/// every remote machine (`herdr-core#121`, `herdr#4833`, `herdr-app#1453`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnidirectionalTrustBoundary {
    /// Always `false`: remote processes can never invoke local RPCs.
    pub remote_can_invoke_local_rpc: bool,
    /// Always [`ClipboardPolicy::LocalOnly`]: clipboard stays local.
    pub clipboard: ClipboardPolicy,
    /// Always [`FileUriResolution::RemoteTarget`]: remote `file://` stays remote.
    pub file_uri: FileUriResolution,
    /// Current remote hook enforcement posture.
    pub posture: RemotePosture,
}

impl UnidirectionalTrustBoundary {
    /// Constructs the enforced trust boundary for a remote machine.
    pub const fn enforced(posture: RemotePosture) -> Self {
        Self {
            remote_can_invoke_local_rpc: false,
            clipboard: ClipboardPolicy::LocalOnly,
            file_uri: FileUriResolution::RemoteTarget,
            posture,
        }
    }

    /// Always refuses an inbound RPC initiated by a remote peer
    /// (`herdr-core#121`).
    pub fn evaluate_inbound_rpc(&self, method: &str) -> Result<(), RunnerRefusal> {
        let safe_method: String = method
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect();
        Err(RunnerRefusal::new(
            Code::InvalidConfig,
            format!(
                "Remote peer attempted local RPC '{safe_method}', which is refused by the \
                 unidirectional trust boundary."
            ),
        ))
    }

    /// Always refuses remote-initiated clipboard read/write (`herdr#4833`).
    pub fn evaluate_remote_clipboard_request(&self) -> Result<(), RunnerRefusal> {
        Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Remote clipboard access is refused: clipboard stays strictly local.",
        ))
    }

    /// Resolves a `file://` URI emitted by a remote session onto `remote_host`
    /// (`herdr-app#1453`), never mapping it onto the local filesystem.
    pub fn resolve_remote_file_uri(
        &self,
        uri: &str,
        remote_host: &str,
    ) -> Result<RemoteFileRef, RunnerRefusal> {
        if !valid_ssh_destination(remote_host) {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                "Invalid remote host for file:// URI resolution.",
            ));
        }
        let trimmed = uri.trim();
        let parsed = url::Url::parse(trimmed).map_err(|_| {
            RunnerRefusal::new(Code::InvalidConfig, "Malformed file:// URI from remote.")
        })?;
        if parsed.scheme() != "file" {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                "Expected a file:// URI for remote file resolution.",
            ));
        }
        let decoded_path = percent_decode_utf8(parsed.path())?;
        if !valid_remote_dir(&decoded_path) || !decoded_path.starts_with('/') {
            return Err(RunnerRefusal::new(
                Code::InvalidConfig,
                "Remote file:// URI must resolve to a valid absolute remote path.",
            ));
        }
        Ok(RemoteFileRef {
            remote_host: remote_host.to_string(),
            remote_path: decoded_path,
            is_local: false,
        })
    }
}

fn percent_decode_utf8(input: &str) -> Result<String, RunnerRefusal> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(RunnerRefusal::new(
                    Code::InvalidConfig,
                    "Incomplete percent-encoding in remote file:// URI.",
                ));
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| {
        RunnerRefusal::new(
            Code::InvalidConfig,
            "Remote file:// URI path is not valid UTF-8.",
        )
    })
}

fn hex_nibble(b: u8) -> Result<u8, RunnerRefusal> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Invalid hex escape in remote file:// URI.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP_A: &str = "SHA256:1du51XbS2iM93jG0GybHe/gSsXwq0auILyUfZ0dzeSg";
    const FP_B: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    #[test]
    fn machine_identity_deduplicates_lan_and_tailscale_aliases_by_fingerprint() {
        let mut index = MachineIdentityIndex::new();
        assert_eq!(
            index
                .register_or_merge(FP_A, "mac-mini.local", Some("192.168.1.40:22"))
                .unwrap(),
            MachineMergeOutcome::Registered {
                fingerprint: FP_A.to_string()
            }
        );
        assert_eq!(
            index
                .register_or_merge(FP_A, "mac-mini.ts.net", Some("100.64.0.12:22"))
                .unwrap(),
            MachineMergeOutcome::Deduplicated {
                fingerprint: FP_A.to_string(),
                existing_primary: "mac-mini.local".to_string(),
                added_alias: true,
            }
        );
        assert_eq!(index.len(), 1);
        let entry = index.by_alias("mac-mini.ts.net").unwrap();
        assert_eq!(entry.primary_alias, "mac-mini.local");
        assert_eq!(
            entry.known_aliases,
            vec!["mac-mini.local", "mac-mini.ts.net"]
        );
        assert_eq!(
            entry.resolved_endpoints,
            vec!["192.168.1.40:22", "100.64.0.12:22"]
        );

        // Same alias presenting a different host key is refused with HostKeyChanged.
        let err = index
            .register_or_merge(FP_B, "mac-mini.local", None)
            .unwrap_err();
        assert_eq!(err.code, Code::HostKeyChanged);
    }

    #[test]
    fn unidirectional_trust_boundary_enforces_rpc_clipboard_file_uri_and_ungated_posture() {
        let boundary = UnidirectionalTrustBoundary::enforced(RemotePosture::Ungated);
        assert!(!boundary.remote_can_invoke_local_rpc);
        assert_eq!(boundary.clipboard, ClipboardPolicy::LocalOnly);
        assert_eq!(boundary.file_uri, FileUriResolution::RemoteTarget);
        assert_eq!(boundary.posture.badge_label(), "Remote · Ungated");

        assert!(boundary.evaluate_inbound_rpc("terminal.write").is_err());
        assert!(boundary.evaluate_remote_clipboard_request().is_err());

        for mode in ["bypass", "preapproved", "auto_review"] {
            let err = boundary
                .posture
                .check_permission_mode(Some(mode))
                .unwrap_err();
            assert_eq!(err.code, Code::ModeNotAllowedRemotely, "{mode}");
        }
        assert!(boundary.posture.check_permission_mode(Some("ask")).is_ok());
        assert!(boundary.posture.check_permission_mode(Some("edit")).is_ok());

        let gated = RemotePosture::from_verified_manvi_hooks(true);
        assert_eq!(gated.badge_label(), "Remote · Gated");
        assert!(!gated.is_ungated());

        let file_ref = boundary
            .resolve_remote_file_uri("file:///srv/repo/my%20file.rs", "devbox")
            .unwrap();
        assert_eq!(file_ref.remote_host, "devbox");
        assert_eq!(file_ref.remote_path, "/srv/repo/my file.rs");
        assert!(!file_ref.is_local);

        assert!(boundary
            .resolve_remote_file_uri("https://example.com/a", "devbox")
            .is_err());
        assert!(boundary
            .resolve_remote_file_uri("file:///srv/a%00b", "devbox")
            .is_err());
    }

    #[test]
    fn discover_ssh_binary_prefers_default_candidate_and_falls_back_to_path() {
        let dir = tempfile::tempdir().unwrap();
        let fake_ssh = dir.path().join("ssh");
        std::fs::write(&fake_ssh, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Default candidate hit first.
        let found = discover_ssh_binary_with(None, None, std::slice::from_ref(&fake_ssh));
        assert_eq!(found, Some(fake_ssh.clone()));

        // Missing default candidate falls back to PATH.
        let missing = dir.path().join("nope-ssh");
        let found_via_path =
            discover_ssh_binary_with(Some(dir.path().as_os_str()), None, &[missing]);
        assert_eq!(found_via_path, Some(fake_ssh));
    }

    #[test]
    fn sibling_ssh_tool_preserves_windows_exe_suffix() {
        assert_eq!(
            sibling_ssh_tool(Path::new("/usr/bin/ssh"), "ssh-keyscan"),
            PathBuf::from("/usr/bin/ssh-keyscan")
        );
        assert_eq!(
            sibling_ssh_tool(
                Path::new(r"C:\Windows\System32\OpenSSH\ssh.exe"),
                "ssh-keyscan"
            ),
            PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh-keyscan.exe")
        );
    }

    #[test]
    fn host_key_fingerprint_validation_requires_32_byte_sha256() {
        assert_eq!(validate_host_key_fingerprint(FP_A).unwrap(), FP_A);
        assert!(validate_host_key_fingerprint("MD5:aa:bb").is_err());
        assert!(validate_host_key_fingerprint("SHA256:short").is_err());
        assert!(validate_host_key_fingerprint("SHA256:%%%").is_err());
    }

    // Not `#[cfg(unix)]`: the alphabet is the contract on every platform. A
    // Windows path (backslash separators, a verbatim `\\?\` prefix, a UNC
    // share) is outside it by design, which is one reason remote runners are
    // declared unsupported off Unix (`service::platform_supported`). This runs
    // on the Windows CI legs so that refusal stays pinned there too.
    #[test]
    fn a_recorded_path_never_holds_a_backslash() {
        for good in [
            "/Users/a/.ssh/id_ed25519",
            "/home/a/.config/waylode/runner-known-hosts/r-0123456789ab.known_hosts",
            "C:/Users/a/known_hosts",
            "/srv/a b/c@d+e:f=g,h-i_j.k",
        ] {
            assert!(is_recorded_path(good), "{good:?}");
            assert!(crate::runner::ssh::is_recorded_path(good), "{good:?}");
        }
        for bad in [
            r"C:\Users\a\AppData\Roaming\waylode\runner-known-hosts\r-1.known_hosts",
            r"\\?\C:\Users\a\AppData\Roaming\waylode\runners.json",
            r"\\server\share\known_hosts",
            r"/tmp/mixed\separator",
            "\\",
        ] {
            assert!(!is_recorded_path(bad), "{bad:?}");
            assert!(!crate::runner::ssh::is_recorded_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn local_ssh_path_helpers_accept_and_normalize_windows_paths_while_rejecting_unsafe_chars() {
        assert_eq!(
            normalize_local_ssh_path(r"C:\Users\Jane Doe\.ssh\known_hosts").as_deref(),
            Some("C:/Users/Jane Doe/.ssh/known_hosts")
        );
        assert_eq!(
            format_known_hosts_option(Path::new(r"C:\Users\Jane Doe\.ssh\known_hosts")).unwrap(),
            "UserKnownHostsFile=\"C:/Users/Jane Doe/.ssh/known_hosts\""
        );
        assert!(is_absolute_local_ssh_path(
            r"C:\Users\Jane Doe\.ssh\id_ed25519"
        ));
        assert!(is_absolute_local_ssh_path("D:/keys/id_ed25519"));
        assert!(is_absolute_local_ssh_path("/Users/a/.ssh/id_ed25519"));

        for bad in [
            "",
            r"\",
            r"\\?\C:\Users\a\known_hosts",
            r"\\server\share\known_hosts",
            r#"C:\Users\a"b\known_hosts"#,
            r"C:\Users\a'b\known_hosts",
            "C:\\Users\\a\nb\\known_hosts",
            "C:\\Users\\a\rb\\known_hosts",
            "C:\\Users\\a\0b\\known_hosts",
            r"C:\Users\a;b\known_hosts",
            r"C:\Users\a$b\known_hosts",
        ] {
            assert!(!is_valid_local_ssh_path(bad), "{bad:?}");
            assert!(!is_absolute_local_ssh_path(bad), "{bad:?}");
            assert!(
                format_known_hosts_option(Path::new(bad)).is_err(),
                "{bad:?}"
            );
        }

        // Relative paths and `..` traversal are rejected by is_absolute_local_ssh_path.
        for non_abs in [
            "relative/path",
            r"C:relative\path",
            r"C:\Users\..\secret\id_ed25519",
            "/Users/../secret/id_ed25519",
            "//server/share/id_ed25519",
        ] {
            assert!(!is_absolute_local_ssh_path(non_abs), "{non_abs:?}");
        }

        // build_common_options normalizes both -F and UserKnownHostsFile on Windows paths.
        let opts = build_common_options(
            Some(Path::new(r"C:\Users\Jane Doe\waylode\r-1.ssh_config")),
            Some(Path::new(r"C:\Users\Jane Doe\waylode\r-1.known_hosts")),
            None,
            DEFAULT_CONTROL_PERSIST_SECS,
        )
        .unwrap();
        assert!(
            opts.windows(2)
                .any(|w| w[0] == "-F" && w[1] == "C:/Users/Jane Doe/waylode/r-1.ssh_config"),
            "{opts:?}"
        );
        assert!(
            opts.windows(2).any(|w| {
                w[0] == "-o"
                    && w[1] == "UserKnownHostsFile=\"C:/Users/Jane Doe/waylode/r-1.known_hosts\""
            }),
            "{opts:?}"
        );
    }
}
