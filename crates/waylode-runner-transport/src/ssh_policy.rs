//! Shared strict OpenSSH hardening rules, environment scrubbing, posture
//! classification, and stderr diagnostics.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Canonical Unix OpenSSH binary path.
pub const UNIX_SSH_PATH: &str = "/usr/bin/ssh";

/// Canonical Windows OpenSSH Client binary path.
pub const WINDOWS_OPENSSH_PATH: &str = r"C:\Windows\System32\OpenSSH\ssh.exe";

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

/// Badge text displayed whenever verified remote Manvi hooks are absent.
pub const REMOTE_UNGATED_BADGE: &str = "Remote · Ungated";

/// Badge text displayed when verified remote Manvi hooks are active.
pub const REMOTE_GATED_BADGE: &str = "Remote · Gated";

/// Maximum bytes retained from SSH stderr tails.
pub const MAX_STDERR_TAIL: usize = 4 * 1024;

/// Maximum bytes read from an SSH child's stderr pipe.
pub const MAX_STDERR_CAPTURE_BYTES: usize = 16 * 1024;

const CONTROL_DIR_NAME: &str = "ssh-control";
const MAX_UNIX_SOCKET_PATH: usize = 100;

/// Environment variables always scrubbed from child SSH processes in addition
/// to any `GITPULSE_*` or `WAYLODE_*` variables.
pub const BASE_SCRUBBED_ENV: [&str; 4] = [
    "SSH_ASKPASS",
    "SSH_ASKPASS_REQUIRE",
    "DISPLAY",
    "GIT_ASKPASS",
];

/// Remote enforcement posture for a runner machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemotePosture {
    #[default]
    Ungated,
    Gated,
}

impl RemotePosture {
    pub const fn from_verified_manvi_hooks(verified: bool) -> Self {
        if verified {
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
}

/// Transport-layer refusal codes aligned with `runner::error::Code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    InvalidConfig,
    HostKeyUnknown,
    HostKeyChanged,
    HostKeyAlgorithm,
    SshAuthFailed,
    RunnerUnreachable,
    RunnerNotReady,
}

impl RefusalCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidConfig => "invalid_config",
            Self::HostKeyUnknown => "host_key_unknown",
            Self::HostKeyChanged => "host_key_changed",
            Self::HostKeyAlgorithm => "host_key_algorithm",
            Self::SshAuthFailed => "ssh_auth_failed",
            Self::RunnerUnreachable => "runner_unreachable",
            Self::RunnerNotReady => "runner_not_ready",
        }
    }
}

/// Coded transport refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportRefusal {
    pub code: RefusalCode,
    pub message: String,
}

impl TransportRefusal {
    pub fn new(code: RefusalCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for TransportRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for TransportRefusal {}

/// Concrete validated argv specification ready to be executed through a
/// `procguard`-backed spawner over clean stdin/stdout pipes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Always `true`: stdin/stdout are clean non-TTY streams.
    pub stdio_clean: bool,
    /// Environment names that must be removed from the child process.
    pub scrubbed_env: Vec<String>,
    /// Suppress console window flashes on Windows (`CREATE_NO_WINDOW`).
    pub windows_no_window: bool,
}

/// Whether `host` is a valid SSH destination (`alias` or `user@host`).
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

/// POSIX single-quote escaping for remote command tokens.
pub fn sh_quote_posix(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Formats `UserKnownHostsFile=<path>` after rejecting unsafe characters.
pub fn format_known_hosts_option(path: &Path) -> Result<String, TransportRefusal> {
    let raw = path.to_string_lossy();
    if raw.is_empty()
        || raw.len() > 4096
        || raw.contains('\0')
        || raw.contains('\n')
        || raw.contains('\r')
        || raw.contains('"')
    {
        return Err(TransportRefusal::new(
            RefusalCode::InvalidConfig,
            "Invalid known_hosts path for OpenSSH option.",
        ));
    }
    if raw.contains(' ') {
        Ok(format!("UserKnownHostsFile=\"{raw}\""))
    } else {
        Ok(format!("UserKnownHostsFile={raw}"))
    }
}

/// Validates an optional local SSH config path (`-F`).
pub fn validate_local_config_path(path: &Path) -> Result<(), TransportRefusal> {
    let raw = path.to_string_lossy();
    if raw.is_empty()
        || raw.len() > 4096
        || raw.contains('\0')
        || raw.contains('\n')
        || raw.contains('\r')
    {
        return Err(TransportRefusal::new(
            RefusalCode::InvalidConfig,
            "Invalid SSH config file path.",
        ));
    }
    Ok(())
}

/// Returns all environment variable names to scrub from an SSH child process.
pub fn scrubbed_env_names_from(vars: impl IntoIterator<Item = OsString>) -> Vec<String> {
    let mut names: Vec<String> = BASE_SCRUBBED_ENV.iter().map(|s| (*s).to_string()).collect();
    for var in vars {
        let lossy = var.to_string_lossy();
        if lossy.starts_with("GITPULSE_") || lossy.starts_with("WAYLODE_") {
            let owned = lossy.into_owned();
            if !names.contains(&owned) {
                names.push(owned);
            }
        }
    }
    names
}

/// Creates and verifies a private `0700` control socket directory under `base`
/// short enough for Unix `sun_path`.
pub fn control_dir_in(base: &Path) -> Result<PathBuf, String> {
    let dir = base.join(CONTROL_DIR_NAME);
    // OpenSSH expands `%C` to a 40-char SHA-1 hex digest plus `/`.
    let projected_len = dir.to_string_lossy().len() + 1 + 40;
    if projected_len >= MAX_UNIX_SOCKET_PATH {
        return Err(format!(
            "the control socket path is too long ({projected_len} bytes >= {MAX_UNIX_SOCKET_PATH})"
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let made = std::fs::DirBuilder::new().mode(0o700).create(&dir);
        if let Err(error) = made {
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err("the socket directory could not be created".to_string());
            }
        }
        let meta = std::fs::symlink_metadata(&dir)
            .map_err(|_| "the socket directory could not be inspected".to_string())?;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err("the socket directory is not a plain directory".to_string());
        }
        if meta.uid() != me {
            return Err("the socket directory is owned by someone else".to_string());
        }
        if meta.mode() & 0o077 != 0 {
            return Err("the socket directory is accessible to other users".to_string());
        }
        Ok(dir)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Err("connection sharing is not available on this platform".to_string())
    }
}

/// Sanitizes and truncates an SSH stderr byte buffer to its trailing window.
pub fn stderr_tail(stderr: &[u8]) -> String {
    let start = stderr.len().saturating_sub(MAX_STDERR_TAIL);
    let text = String::from_utf8_lossy(&stderr[start..]);
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    clean.trim().to_string()
}

/// Classifies OpenSSH stderr into a typed [`TransportRefusal`] (auth, host-key,
/// or unreachable).
pub fn classify_ssh_stderr(stderr: &str) -> TransportRefusal {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("remote host identification has changed")
        || lower.contains("offending") && lower.contains("key")
    {
        return TransportRefusal::new(
            RefusalCode::HostKeyChanged,
            "The runner's SSH host key changed; connection refused (zero TOFU).",
        );
    }
    if lower.contains("no matching host key") {
        return TransportRefusal::new(
            RefusalCode::HostKeyAlgorithm,
            "No matching SSH host key algorithm negotiated with runner.",
        );
    }
    if lower.contains("host key verification failed")
        || lower.contains("are you sure you want to continue connecting")
    {
        return TransportRefusal::new(
            RefusalCode::HostKeyUnknown,
            "The runner's SSH host key is not pinned in known_hosts.",
        );
    }
    if lower.contains("too many authentication failures") {
        return TransportRefusal::new(
            RefusalCode::SshAuthFailed,
            "SSH authentication failed: too many authentication failures.",
        );
    }
    if lower.contains("permission denied") || lower.contains("authentication failed") {
        return TransportRefusal::new(
            RefusalCode::SshAuthFailed,
            "SSH authentication failed (permission denied). Sign in interactively or verify SSH keys.",
        );
    }
    let detail = stderr_tail(stderr.as_bytes());
    let msg = if detail.is_empty() {
        "The runner could not be reached over SSH.".to_string()
    } else {
        format!("The runner could not be reached over SSH: {detail}")
    };
    TransportRefusal::new(RefusalCode::RunnerUnreachable, msg)
}
