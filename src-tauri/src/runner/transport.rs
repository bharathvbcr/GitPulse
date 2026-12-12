//! Cross-OS OpenSSH transport helpers for remote runners.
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

use super::error::{Code, RunnerRefusal};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Canonical Unix OpenSSH binary path.
pub const UNIX_SSH_PATH: &str = "/usr/bin/ssh";

/// Canonical Windows OpenSSH Client binary path.
pub const WINDOWS_OPENSSH_PATH: &str = r"C:\Windows\System32\OpenSSH\ssh.exe";

/// Win32 process creation flag suppressing console window flashes on Windows.
#[cfg(windows)]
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
#[cfg(all(test, unix))]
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

/// Validates and quotes a pinned `known_hosts` path for OpenSSH's `-o
/// UserKnownHostsFile="<path>"` option.
pub fn format_known_hosts_option(known_hosts: &Path) -> Result<String, RunnerRefusal> {
    let path_str = known_hosts.to_str().ok_or_else(|| {
        RunnerRefusal::new(
            Code::InvalidConfig,
            "Pinned known_hosts path is not valid UTF-8.",
        )
    })?;
    if path_str.is_empty()
        || path_str
            .chars()
            .any(|c| matches!(c, '"' | '\'' | '\n' | '\r' | '\0') || c.is_control())
        || !is_recorded_path(path_str)
    {
        return Err(RunnerRefusal::new(
            Code::InvalidConfig,
            "Pinned known_hosts path contains characters Waylode will not pass to ssh.",
        ));
    }
    Ok(format!("UserKnownHostsFile=\"{path_str}\""))
}

/// Builds the common hardened OpenSSH option prefix shared across runner SSH
/// invocations.
pub fn build_common_options(
    config_file: Option<&Path>,
    known_hosts_file: Option<&Path>,
    control_dir: Option<&Path>,
    control_persist_secs: u32,
) -> Result<Vec<String>, RunnerRefusal> {
    let mut args: Vec<String> = Vec::new();
    if let Some(config) = config_file {
        args.push("-F".into());
        args.push(config.to_string_lossy().into_owned());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_ssh_binary_prefers_default_candidate_and_falls_back_to_path() {
        let dir = tempfile::tempdir().unwrap();
        let default_dir = dir.path().join("default");
        let path_dir = dir.path().join("path");
        std::fs::create_dir_all(&default_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();

        let default_ssh = default_dir.join("ssh");
        let path_ssh = path_dir.join("ssh");
        for bin in [&default_ssh, &path_ssh] {
            std::fs::write(bin, "#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }

        // Default candidate is preferred even when PATH also contains an ssh binary.
        let found = discover_ssh_binary_with(
            Some(path_dir.as_os_str()),
            None,
            std::slice::from_ref(&default_ssh),
        );
        assert_eq!(found, Some(default_ssh));

        // Missing default candidate falls back to PATH.
        let missing = dir.path().join("nope-ssh");
        let found_via_path = discover_ssh_binary_with(Some(path_dir.as_os_str()), None, &[missing]);
        assert_eq!(found_via_path, Some(path_ssh));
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
}
