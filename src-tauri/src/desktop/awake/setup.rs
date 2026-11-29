//! Privileged sudoers probing and auditable install / safe uninstall snippets.
//!
//! Waylode never executes `sudo` interactively or silently edits `/etc/sudoers.d`.
//! Instead:
//! - [`probe_sudoers_status`] runs a bounded non-interactive `/usr/bin/sudo -n -l`
//!   (3 s timeout) to detect whether the 4 exact `pmset` commands are permitted.
//! - [`install_sudoers_command`] returns an auditable shell snippet that checks
//!   syntax via `visudo -cf` before installing `/etc/sudoers.d/waylode-awake`
//!   with mode `0440`.
//! - [`uninstall_sudoers_command`] refuses if `session.json` is dirty and ensures
//!   live `pmset -g` `SleepDisabled == 0` (restoring first if 1) before removing
//!   the sudoers file.

use super::model::{AwakeSession, SudoersSetupInfo, SUDOERS_FILE_PATH};
use super::sleep_guard::{is_foreign_sleep_disabled, PmsetCommand, PmsetLiveStatus};
use std::path::Path;
use std::time::Duration;

pub const BACKSTOP_AGENT_LABEL: &str = "dev.vbcr.waylode.awake";
pub const SUDO_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SudoersProbe {
    pub supported: bool,
    pub installed: bool,
    pub error: Option<String>,
}

/// Validates a POSIX username before interpolating it into a sudoers rule or shell snippet.
pub fn validate_username(username: &str) -> Result<&str, String> {
    let trimmed = username.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("username must be between 1 and 64 characters".into());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("username contains disallowed characters".into());
    }
    if trimmed == "root" {
        return Err("refusing to generate sudoers drop-in for root".into());
    }
    Ok(trimmed)
}

/// Resolves the current OS username for sudoers rule generation.
///
/// Queries `getpwuid(geteuid())` first so a modified `$USER` environment
/// variable cannot emit a rule for a different user.
pub fn current_username() -> String {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` and `getpwuid` with our own euid are standard POSIX reads.
        unsafe {
            let pw = libc::getpwuid(libc::geteuid());
            if !pw.is_null() && !(*pw).pw_name.is_null() {
                let name = std::ffi::CStr::from_ptr((*pw).pw_name)
                    .to_string_lossy()
                    .into_owned();
                if validate_username(&name).is_ok() {
                    return name;
                }
            }
        }
        if let Ok(user) = std::env::var("USER") {
            if validate_username(&user).is_ok() {
                return user;
            }
        }
    }
    String::new()
}

/// Exact sudoers file contents granting ONLY the 4 `pmset` commands.
pub fn sudoers_rule_text(username: &str) -> Result<String, String> {
    let user = validate_username(username)?;
    Ok(format!(
        "# Managed by Waylode Keep Awake (4-command pmset boundary)\n\
         {user} ALL=(root) NOPASSWD: /usr/bin/pmset -a disablesleep 1, /usr/bin/pmset -a disablesleep 0, /usr/bin/pmset -b lowpowermode 1, /usr/bin/pmset -b lowpowermode 0\n"
    ))
}

fn runas_targets_root(runas: &str) -> bool {
    // Handles "(root)", "(ALL)", "(ALL : ALL)", "(root : wheel)", etc.
    let target = runas.split(':').next().unwrap_or(runas).trim();
    target == "root" || target == "ALL"
}

fn strip_leading_sudo_tags(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        if let Some(after_paren) = trimmed.strip_prefix('(') {
            if let Some(end) = after_paren.find(')') {
                let rest = &after_paren[end + 1..];
                s = rest;
                continue;
            }
        }
        if let Some(rest) = trimmed.strip_prefix("NOPASSWD:") {
            s = rest;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("SETENV:") {
            s = rest;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("NOEXEC:") {
            s = rest;
            continue;
        }
        return trimmed;
    }
}

fn flush_sudo_rule_buffer(rule_buf: &str, required: &[String], seen: &mut [bool; 4]) {
    if rule_buf.is_empty() {
        return;
    }
    for part in rule_buf.split(',') {
        let entry = strip_leading_sudo_tags(part);
        let normalized = entry.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() {
            continue;
        }
        for (i, cmd) in required.iter().enumerate() {
            if normalized == *cmd {
                seen[i] = true;
            }
        }
    }
}

/// Parses `sudo -n -l` stdout (including 80-column wrapped continuation lines)
/// and returns `true` only if all 4 required `NOPASSWD` `/usr/bin/pmset`
/// commands are granted for `root` / `ALL`.
pub fn parse_sudo_list_output(stdout: &str) -> bool {
    let required: Vec<String> = [
        PmsetCommand::DisableSleep,
        PmsetCommand::RestoreSleep,
        PmsetCommand::EnableLowPower,
        PmsetCommand::DisableLowPower,
    ]
    .iter()
    .map(|c| c.args().join(" "))
    .collect();

    let mut seen = [false; 4];
    let mut in_root_nopasswd = false;
    let mut rule_buf = String::new();

    for raw_line in stdout.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            flush_sudo_rule_buffer(&rule_buf, &required, &mut seen);
            rule_buf.clear();
            in_root_nopasswd = false;
            continue;
        }

        let is_indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
        if let Some(after_open) = trimmed.strip_prefix('(') {
            flush_sudo_rule_buffer(&rule_buf, &required, &mut seen);
            rule_buf.clear();
            if let Some(close_idx) = after_open.find(')') {
                let runas = &after_open[..close_idx];
                let after_runas = &after_open[close_idx + 1..];
                if runas_targets_root(runas) {
                    if let Some(nopass_idx) = after_runas.find("NOPASSWD:") {
                        in_root_nopasswd = true;
                        rule_buf.push_str(&after_runas[nopass_idx + "NOPASSWD:".len()..]);
                    } else {
                        in_root_nopasswd = false;
                    }
                } else {
                    in_root_nopasswd = false;
                }
            } else {
                in_root_nopasswd = false;
            }
        } else if let Some(nopass_idx) = trimmed.find("NOPASSWD:") {
            flush_sudo_rule_buffer(&rule_buf, &required, &mut seen);
            rule_buf.clear();
            in_root_nopasswd = true;
            rule_buf.push_str(&trimmed[nopass_idx + "NOPASSWD:".len()..]);
        } else if is_indented && in_root_nopasswd {
            rule_buf.push(' ');
            rule_buf.push_str(trimmed);
        } else {
            flush_sudo_rule_buffer(&rule_buf, &required, &mut seen);
            rule_buf.clear();
            in_root_nopasswd = false;
        }
    }
    flush_sudo_rule_buffer(&rule_buf, &required, &mut seen);
    seen.into_iter().all(|v| v)
}

/// Probes `/usr/bin/sudo -n -l` with a strict 3 s timeout (never prompts).
pub fn probe_sudoers_status() -> SudoersProbe {
    probe_sudoers_status_with(&run_sudo_list_live)
}

pub fn probe_sudoers_status_with(runner: &dyn Fn() -> Result<String, String>) -> SudoersProbe {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = runner;
        SudoersProbe {
            supported: false,
            installed: false,
            error: None,
        }
    }
    #[cfg(target_os = "macos")]
    {
        match runner() {
            Ok(stdout) => SudoersProbe {
                supported: true,
                installed: parse_sudo_list_output(&stdout),
                error: None,
            },
            Err(err) => SudoersProbe {
                supported: true,
                installed: false,
                error: Some(err),
            },
        }
    }
}

#[cfg(target_os = "macos")]
fn run_sudo_list_live() -> Result<String, String> {
    use crate::procguard::LockedSpawn as _;
    use std::io::Read;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new("/usr/bin/sudo");
    cmd.args(["-n", "-l"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn_locked()
        .map_err(|e| format!("failed to run sudo -n -l: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stdout {
            let _ = s.take(64 * 1024).read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr {
            let _ = s.take(16 * 1024).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = std::time::Instant::now() + SUDO_PROBE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(15));
            }
            Ok(None) => {
                // SAFETY: child is unwaited and owned by us.
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
                let _ = child.wait();
                return Err("sudo -n -l timed out".into());
            }
            Err(e) => return Err(format!("wait sudo -n -l failed: {e}")),
        }
    };

    let out_bytes = out_handle.join().unwrap_or_default();
    let err_bytes = err_handle.join().unwrap_or_default();
    if !status.success() {
        let stderr_text = String::from_utf8_lossy(&err_bytes).trim().to_string();
        if stderr_text
            .to_ascii_lowercase()
            .contains("password is required")
        {
            return Ok(String::new());
        }
        return Err(stderr_text);
    }
    Ok(String::from_utf8_lossy(&out_bytes).into_owned())
}

/// Returns an auditable shell snippet that validates with `visudo -cf` before
/// installing `/etc/sudoers.d/waylode-awake` (`0440`).
pub fn install_sudoers_command(username: &str) -> Result<String, String> {
    let rule = sudoers_rule_text(username)?;
    Ok(format!(
        "TMP=$(mktemp /tmp/waylode-awake.XXXXXX) && \\\n\
         trap 'rm -f \"$TMP\"' EXIT && \\\n\
         cat <<'EOF' > \"$TMP\"\n\
         {rule}EOF\n\
         chmod 0440 \"$TMP\" && \\\n\
         sudo /usr/sbin/visudo -cf \"$TMP\" && \\\n\
         sudo /usr/bin/install -m 0440 -o root -g wheel \"$TMP\" {SUDOERS_FILE_PATH}"
    ))
}

/// Verifies that no Keep Awake session journal is dirty and returns the safe
/// uninstall shell snippet that ensures `SleepDisabled == 0` (restoring first if 1)
/// before removing `/etc/sudoers.d/waylode-awake`.
pub fn uninstall_sudoers_command(
    live: PmsetLiveStatus,
    session: Option<&AwakeSession>,
) -> Result<String, String> {
    if let Some(s) = session {
        if s.is_dirty() {
            return Err(
                "Cannot remove Keep Awake sudoers while an active or unrecovered session journal is dirty; end and restore the session first."
                    .into(),
            );
        }
    }
    let restore_prefix = if live.sleep_disabled == Some(false) {
        String::new()
    } else {
        "if /usr/bin/pmset -g | /usr/bin/grep -Eq 'SleepDisabled[[:space:]]+1'; then sudo /usr/bin/pmset -a disablesleep 0; fi && \\\n"
            .to_string()
    };
    Ok(format!(
        "{restore_prefix}\
         if /usr/bin/pmset -g | /usr/bin/grep -Eq 'SleepDisabled[[:space:]]+1'; then echo 'Refusing uninstall: SleepDisabled is still 1' >&2; exit 1; fi && \\\n\
         sudo /bin/rm -f {SUDOERS_FILE_PATH} && \\\n\
         /bin/launchctl bootout \"gui/$(/usr/bin/id -u)/{BACKSTOP_AGENT_LABEL}\" 2>/dev/null || true && \\\n\
         /bin/rm -f \"$HOME/Library/LaunchAgents/{BACKSTOP_AGENT_LABEL}.plist\""
    ))
}

/// Builds the full [`SudoersSetupInfo`] DTO for IPC (`cmd_awake_setup_commands` and `AwakeSnapshot`).
pub fn build_sudoers_setup_info(
    live: PmsetLiveStatus,
    session: Option<&AwakeSession>,
    backstop_plist: Option<&Path>,
    current_exe: Option<&Path>,
) -> SudoersSetupInfo {
    let username = current_username();
    let probe = probe_sudoers_status();
    let install_command = if username.is_empty() {
        String::new()
    } else {
        install_sudoers_command(&username).unwrap_or_default()
    };
    let (uninstall_command, uninstall_blocked_reason) =
        match uninstall_sudoers_command(live, session) {
            Ok(cmd) => (cmd, None),
            Err(reason) => (String::new(), Some(reason)),
        };

    let (backstop_installed, backstop_current) = match (backstop_plist, current_exe) {
        (Some(plist), Some(exe)) => match crate::desktop::launch_agent::inspect(plist, exe) {
            Ok(crate::desktop::launch_agent::Registration::Current) => (true, true),
            Ok(crate::desktop::launch_agent::Registration::Stale { .. }) => (true, false),
            Ok(crate::desktop::launch_agent::Registration::Absent) | Err(_) => (false, false),
        },
        _ => (false, false),
    };

    SudoersSetupInfo {
        supported: probe.supported,
        installed: probe.installed,
        username,
        sudoers_path: SUDOERS_FILE_PATH.to_string(),
        install_command,
        uninstall_command,
        uninstall_blocked_reason,
        probe_error: probe.error,
        backstop_installed,
        backstop_current,
        foreign_sleep_disabled: is_foreign_sleep_disabled(live, session),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_usernames_and_parses_sudo_list() {
        assert!(validate_username("bharath").is_ok());
        assert!(validate_username("first.last_1").is_ok());
        assert!(validate_username("").is_err());
        assert!(validate_username("root").is_err());
        assert!(validate_username("alice ALL=(ALL)").is_err());
        assert!(validate_username("bob;rm -rf /").is_err());

        let full = "User bharath may run the following commands on host:\n\
            (root) NOPASSWD: /usr/bin/pmset -a disablesleep 1, /usr/bin/pmset -a disablesleep 0, /usr/bin/pmset -b lowpowermode 1, /usr/bin/pmset -b lowpowermode 0\n";
        assert!(parse_sudo_list_output(full));

        let partial =
            "(root) NOPASSWD: /usr/bin/pmset -a disablesleep 1, /usr/bin/pmset -a disablesleep 0\n";
        assert!(!parse_sudo_list_output(partial));
        assert!(!parse_sudo_list_output(""));

        let wrapped_mid_cmd = [
            "Matching Defaults entries for bharath on MacBook:",
            "    env_reset",
            "User bharath may run the following commands on MacBook:",
            "    (root) NOPASSWD: /usr/bin/pmset -a disablesleep 1, /usr/bin/pmset -a",
            "        disablesleep 0,",
            "        /usr/bin/pmset -b lowpowermode 1,",
            "        /usr/bin/pmset -b lowpowermode 0",
        ]
        .join("\n");
        let wrapped_comma = [
            "User bharath may run the following commands on MacBook:",
            "    (root) NOPASSWD: /usr/bin/pmset -a disablesleep 1,",
            "        /usr/bin/pmset -a disablesleep 0,",
            "        /usr/bin/pmset -b lowpowermode 1, /usr/bin/pmset -b lowpowermode 0",
        ]
        .join("\n");
        assert!(parse_sudo_list_output(&wrapped_mid_cmd));
        assert!(parse_sudo_list_output(&wrapped_comma));

        let repeated_tags = [
            "    (root) NOPASSWD: /usr/bin/pmset -a disablesleep 1, NOPASSWD: /usr/bin/pmset -a disablesleep 0,",
            "        (root) NOPASSWD: /usr/bin/pmset -b lowpowermode 1, /usr/bin/pmset -b lowpowermode 0",
        ]
        .join("\n");
        assert!(parse_sudo_list_output(&repeated_tags));

        let non_root = "    (nobody) NOPASSWD: /usr/bin/pmset -a disablesleep 1, /usr/bin/pmset -a disablesleep 0, /usr/bin/pmset -b lowpowermode 1, /usr/bin/pmset -b lowpowermode 0\n";
        assert!(!parse_sudo_list_output(non_root));
    }

    #[test]
    fn install_command_uses_visudo_and_0440_mode() {
        let cmd = install_sudoers_command("bharath").unwrap();
        assert!(cmd.contains("visudo -cf"));
        assert!(cmd.contains("0440"));
        assert!(cmd.contains(SUDOERS_FILE_PATH));
        assert!(cmd.contains("NOPASSWD: /usr/bin/pmset -a disablesleep 1"));
        assert!(cmd.contains("/usr/bin/pmset -b lowpowermode 0"));
    }

    #[test]
    fn uninstall_command_blocks_dirty_journal_and_restores_sleep_disabled_before_rm() {
        let mut dirty = AwakeSession::default();
        dirty.runtime.sleep_disabled_by_us = true;
        assert!(uninstall_sudoers_command(
            PmsetLiveStatus {
                sleep_disabled: Some(true),
                low_power_mode: None,
            },
            Some(&dirty),
        )
        .is_err());

        // Clean journal but live SleepDisabled == 1 (or unknown): restores 0 and verifies before rm.
        let cmd = uninstall_sudoers_command(
            PmsetLiveStatus {
                sleep_disabled: Some(true),
                low_power_mode: None,
            },
            None,
        )
        .unwrap();
        let restore_pos = cmd.find("/usr/bin/pmset -a disablesleep 0").unwrap();
        let rm_pos = cmd.find("/bin/rm -f /etc/sudoers.d/waylode-awake").unwrap();
        let launchctl_pos = cmd.find("/bin/launchctl bootout").unwrap();
        let plist_rm_pos = cmd
            .find("$HOME/Library/LaunchAgents/dev.vbcr.waylode.awake.plist")
            .unwrap();
        assert!(restore_pos < rm_pos);
        assert!(rm_pos < launchctl_pos);
        assert!(launchctl_pos < plist_rm_pos);
        assert!(cmd.contains("SleepDisabled[[:space:]]+1"));
    }
}
