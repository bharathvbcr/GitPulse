//! Non-interactive OpenSSH command builder and cancellable registry for
//! network-bound Git operations (`fetch`, `pull`, `push`, `auto_fetch`).
//!
//! Network commands run under [`super::NETWORK_TIMEOUT`] (30 minutes) so large
//! legitimate transfers are not killed prematurely, but without non-interactive
//! SSH flags and a user cancellation path, an SSH prompt or stalled VPN link
//! could hold `repo_mutation_lock` for the full 30 minutes.
//!
//! This module pairs two defenses:
//! 1. [`build_ssh_command`] / [`ssh_command_for_repo`]: injects
//!    `-o BatchMode=yes -o ConnectTimeout=15` into `GIT_SSH_COMMAND` while
//!    preserving any repository-configured `core.sshCommand` (custom keys,
//!    configs, or wrapper scripts) and strictly preserving OpenSSH host-key
//!    verification (`StrictHostKeyChecking=no` and
//!    `UserKnownHostsFile=/dev/null` are never emitted).
//! 2. [`RemoteRun`] / [`RemoteObserver`] / [`cancel`]: a per-repository
//!    [`ProcessObserver`] registry modeled on [`super::hooks::HookedRun`] so
//!    `cmd_cancel_remote_op` terminates an in-flight network child process
//!    cleanly and releases `repo_mutation_lock`.

use crate::engine::process::{with_spawn_source, ProcessObserver};
use crate::ipc_error::{CommandError, IpcErrorKind};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Non-interactive OpenSSH options enforced on every network Git command.
const BATCH_MODE_FLAG: &str = "-o BatchMode=yes";
const CONNECT_TIMEOUT_FLAG: &str = "-o ConnectTimeout=15";

/// Splits the first shell-like executable token from the remainder of a
/// `core.sshCommand` string, handling single- or double-quoted executable paths
/// (e.g. `"/path/with spaces/ssh" -i ~/.ssh/key`).
fn split_first_token(cmd: &str) -> (&str, &str) {
    let trimmed = cmd.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() {
        return ("", "");
    }
    let quote = match bytes[0] {
        b'"' | b'\'' => Some(bytes[0]),
        _ => None,
    };
    if let Some(q) = quote {
        let mut idx = 1;
        while idx < bytes.len() {
            if bytes[idx] == b'\\' && q == b'"' && idx + 1 < bytes.len() {
                idx += 2;
                continue;
            }
            if bytes[idx] == q {
                let end = idx + 1;
                return (&trimmed[..end], trimmed[end..].trim_start());
            }
            idx += 1;
        }
        return (trimmed, "");
    }
    match trimmed.find(char::is_whitespace) {
        Some(pos) => (&trimmed[..pos], trimmed[pos..].trim_start()),
        None => (trimmed, ""),
    }
}

/// True when `token` names the OpenSSH client binary (`ssh`, `/usr/bin/ssh`,
/// `C:\Windows\System32\OpenSSH\ssh.exe`, optionally quoted).
fn is_openssh_binary(token: &str) -> bool {
    let unquoted = token
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(token);
    let base = unquoted
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(unquoted)
        .to_ascii_lowercase();
    base == "ssh" || base == "ssh.exe"
}

/// Builds the `GIT_SSH_COMMAND` value for a network Git invocation.
///
/// - When `configured_ssh_command` is `None` or blank, returns
///   `ssh -o BatchMode=yes -o ConnectTimeout=15`.
/// - When `configured_ssh_command` is present (from `core.sshCommand`),
///   retains the user's binary, wrapper, and custom flags (such as `-i` or
///   `-F`) while injecting `-o BatchMode=yes` and `-o ConnectTimeout=15`.
///   For direct `ssh` invocations, the guards are inserted right after the
///   executable so OpenSSH's first-match precedence enforces `BatchMode=yes`
///   even if later config sets `BatchMode=no`.
/// - Never emits `StrictHostKeyChecking=no` or `UserKnownHostsFile=/dev/null`.
pub fn build_ssh_command(configured_ssh_command: Option<&str>) -> String {
    let Some(raw) = configured_ssh_command
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return format!("ssh {BATCH_MODE_FLAG} {CONNECT_TIMEOUT_FLAG}");
    };

    let lower = raw.to_ascii_lowercase();
    let has_batch_yes = lower.contains("batchmode=yes");
    let has_connect_timeout = lower.contains("connecttimeout=");

    let mut guards = Vec::new();
    if !has_batch_yes {
        guards.push(BATCH_MODE_FLAG);
    }
    if !has_connect_timeout {
        guards.push(CONNECT_TIMEOUT_FLAG);
    }
    if guards.is_empty() {
        return raw.to_string();
    }
    let guard_str = guards.join(" ");

    let (first, rest) = split_first_token(raw);
    if is_openssh_binary(first) {
        if rest.is_empty() {
            format!("{first} {guard_str}")
        } else {
            format!("{first} {guard_str} {rest}")
        }
    } else {
        // Custom wrapper script: keep its leading options untouched and append
        // OpenSSH guards before git appends the host and remote command.
        format!("{raw} {guard_str}")
    }
}

/// Resolves the guarded `GIT_SSH_COMMAND` for `repo`, preserving any
/// repository-, global-, or system-configured `core.sshCommand`.
pub fn ssh_command_for_repo(repo: &Path) -> String {
    let configured = with_spawn_source("git_cli.remote_ops.ssh_command", || {
        super::git_captured(repo, &["config", "--get", "core.sshCommand"])
    })
    .ok()
    .filter(|run| run.success)
    .map(|run| String::from_utf8_lossy(&run.stdout).trim().to_string())
    .filter(|value| !value.is_empty());
    build_ssh_command(configured.as_deref())
}

/// Typed cancellation error returned when a user cancels an in-flight remote
/// operation through [`cancel`].
pub(crate) fn cancelled_error(sub: &str) -> CommandError {
    CommandError::typed(
        IpcErrorKind::RemoteCancelled,
        format!("git {sub} was cancelled."),
    )
}

/// Each in-flight remote run's id and its cancel switch.
type RunSwitches = Vec<(u64, Arc<AtomicBool>)>;

#[derive(Default)]
struct Registry {
    next: AtomicU64,
    runs: Mutex<HashMap<PathBuf, RunSwitches>>,
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Registry::default)
}

/// One network-bound git child in `repo`, registered for [`cancel`] while it
/// lives. Each run owns its own switch so cancelling reaches only the runs
/// currently in flight and never a subsequent run.
pub(crate) struct RemoteRun {
    repo: PathBuf,
    id: u64,
    flag: Arc<AtomicBool>,
}

impl RemoteRun {
    pub(crate) fn enter(repo: &Path) -> Self {
        let registry = registry();
        let id = registry.next.fetch_add(1, Ordering::Relaxed);
        let flag = Arc::new(AtomicBool::new(false));
        registry
            .runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(repo.to_path_buf())
            .or_default()
            .push((id, flag.clone()));
        Self {
            repo: repo.to_path_buf(),
            id,
            flag,
        }
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

impl Drop for RemoteRun {
    fn drop(&mut self) {
        let mut runs = registry()
            .runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(list) = runs.get_mut(&self.repo) {
            list.retain(|(id, _)| *id != self.id);
            if list.is_empty() {
                runs.remove(&self.repo);
            }
        }
    }
}

/// [`RemoteRun`] borrowed as the [`ProcessObserver`] of one network command,
/// optionally also observing a [`super::hooks::HookedRun`] when the subcommand
/// can run hooks (`pull`, `push`).
pub(crate) struct RemoteObserver<'a> {
    remote: &'a RemoteRun,
    hooked: Option<&'a super::hooks::HookedRun>,
}

impl<'a> RemoteObserver<'a> {
    pub(crate) fn new(remote: &'a RemoteRun, hooked: Option<&'a super::hooks::HookedRun>) -> Self {
        Self { remote, hooked }
    }
}

impl ProcessObserver for RemoteObserver<'_> {
    fn cancelled(&self) -> bool {
        self.remote.is_cancelled() || self.hooked.is_some_and(super::hooks::HookedRun::cancelled)
    }
}

/// Signals every in-flight remote git operation (`fetch`, `pull`, `push`,
/// `auto_fetch`) in `repo` (canonical path) to terminate cleanly.
/// Returns the number of active runs signalled; zero if none are running.
pub fn cancel(repo: &Path) -> usize {
    let runs = registry()
        .runs
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    runs.get(repo).map_or(0, |list| {
        for (_, flag) in list {
            flag.store(true, Ordering::Relaxed);
        }
        list.len()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ssh_command_enforces_batch_mode_and_preserves_host_key_checks() {
        let cmd = build_ssh_command(None);
        assert_eq!(cmd, "ssh -o BatchMode=yes -o ConnectTimeout=15");
        assert!(!cmd.contains("StrictHostKeyChecking=no"));
        assert!(!cmd.contains("UserKnownHostsFile=/dev/null"));

        let blank = build_ssh_command(Some("   "));
        assert_eq!(blank, cmd);
    }

    #[test]
    fn custom_core_ssh_command_preserves_identity_and_injects_batch_mode() {
        let cmd = build_ssh_command(Some("ssh -i ~/.ssh/corp_ed25519 -F ~/.ssh/corp_config"));
        assert_eq!(
            cmd,
            "ssh -o BatchMode=yes -o ConnectTimeout=15 -i ~/.ssh/corp_ed25519 -F ~/.ssh/corp_config"
        );
        assert!(!cmd.contains("StrictHostKeyChecking=no"));
        assert!(!cmd.contains("UserKnownHostsFile=/dev/null"));
    }

    #[test]
    fn custom_quoted_ssh_path_and_wrapper_script_preserve_flags() {
        let quoted = build_ssh_command(Some("\"/usr/local/bin/ssh\" -i '/tmp/my key'"));
        assert_eq!(
            quoted,
            "\"/usr/local/bin/ssh\" -o BatchMode=yes -o ConnectTimeout=15 -i '/tmp/my key'"
        );

        let wrapper = build_ssh_command(Some("/usr/local/bin/corp-ssh-wrapper --profile prod"));
        assert_eq!(
            wrapper,
            "/usr/local/bin/corp-ssh-wrapper --profile prod -o BatchMode=yes -o ConnectTimeout=15"
        );
        assert!(!wrapper.contains("StrictHostKeyChecking=no"));
    }

    #[test]
    fn custom_ssh_command_with_existing_timeout_does_not_duplicate_it() {
        let cmd = build_ssh_command(Some("ssh -o ConnectTimeout=5 -i ~/.ssh/id_ed25519"));
        assert_eq!(
            cmd,
            "ssh -o BatchMode=yes -o ConnectTimeout=5 -i ~/.ssh/id_ed25519"
        );
    }

    #[test]
    fn cancel_reaches_only_remote_runs_in_flight_for_target_repo() {
        let a = Path::new("/remote-ops-test/repo-a");
        let b = Path::new("/remote-ops-test/repo-b");
        assert_eq!(cancel(a), 0);
        let run_a = RemoteRun::enter(a);
        let run_b = RemoteRun::enter(b);
        assert_eq!(cancel(a), 1);
        assert!(run_a.is_cancelled());
        assert!(!run_b.is_cancelled());
        let later_a = RemoteRun::enter(a);
        assert!(!later_a.is_cancelled());
        drop((run_a, run_b, later_a));
        assert_eq!(cancel(a), 0);
    }
}
