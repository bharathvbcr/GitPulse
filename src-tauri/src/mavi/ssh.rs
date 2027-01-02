// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Running a Mavi agent on another machine through the system `ssh`.
//!
//! The agent's NDJSON channel is plain stdio, so SSH needs no daemon, port or
//! token: `ssh HOST -- 'cd DIR && exec claude …'` *is* the transport. The
//! system binary is used on purpose. It reads the person's `~/.ssh/config`
//! (aliases, users, ports, jump hosts), their agent and their `known_hosts`, and
//! GitPulse does not keep a second copy of any of them. A connection they share
//! through `ControlMaster` is not joined: Waylode shares its own, which signing
//! in under Runners opens for a host that asks for a password or a second factor.
//!
//! **Safety.**
//! - `BatchMode=yes`: ssh never prompts. A password or passphrase prompt would
//!   hang on a pipe nobody reads, so a host that needs one is reported as an
//!   authentication failure with a way forward.
//! - `StrictHostKeyChecking=yes`: an unknown or changed host key is refused,
//!   never accepted on the person's behalf. They confirm a new host once from
//!   a terminal.
//! - The destination is validated ([`valid_host`]) and placed after `--`, so a
//!   value such as `-oProxyCommand=…` can never be read as an option.
//! - The remote directory and every argument are single-quoted for the remote
//!   shell ([`quote`]). Nothing the page sends is pasted into a command line
//!   unquoted.

use crate::runner::service::{platform_supported, RunnerService};
pub(crate) use crate::runner::ssh::confine_env;
#[cfg(test)]
pub(crate) use crate::runner::ssh::kept_env_names;
use crate::runner::ssh::{self as runner_ssh, SshEnv};
use std::io::Read as _;
use std::path::Path;
use std::time::{Duration, Instant};

const PROBE_DEADLINE: Duration = Duration::from_secs(20);
const MAX_PROBE_OUTPUT: usize = 64 * 1024;
pub(crate) const MAX_REMOTE_LIST_BYTES: usize = 512 * 1024;
pub(crate) const MAX_REMOTE_LIST_FILES: usize = 5000;
pub(crate) const MAX_REMOTE_PREVIEW_BYTES: usize = 256 * 1024;

/// Resolves the [`SshEnv`] for a Mavi SSH target through [`RunnerService`],
/// inheriting its `ControlMaster` socket directory and any pinned runner
/// `config_file` / `known_hosts_file`.
pub(crate) fn resolve_ssh_env(
    runner_id: Option<&str>,
    host: &str,
) -> Result<(SshEnv, Option<String>), String> {
    RunnerService::global()
        .ssh_env_for_mavi(runner_id, host)
        .map_err(|r| r.message)
}

/// Builds a multiplexed batch ssh argv via [`runner_ssh::batch_argv`].
pub(crate) fn batch_ssh_args(
    env: &SshEnv,
    host: &str,
    remote: &str,
) -> Result<Vec<String>, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    runner_ssh::batch_argv(env, host, remote).map_err(|r| r.message)
}

/// The ssh argv an agent runs over, on its own connection or on the one the
/// person's sign-in left open ([`runner_ssh::agent_stream_argv`]).
pub(crate) fn agent_ssh_args(
    env: &SshEnv,
    host: &str,
    remote: &str,
) -> Result<Vec<String>, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    runner_ssh::agent_stream_argv(env, host, remote).map_err(|r| r.message)
}

/// Bounded exponential backoff delays before auto-reconnecting a Mavi SSH
/// transport after a transient network or VPN flap (~17.5s total).
pub(crate) const SSH_RECONNECT_DELAYS: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// Minimum time a reconnected SSH child must stay alive before consecutive
/// reconnect attempts reset to zero. Kept well above `ConnectTimeout=10` so
/// failed connection attempts and rapid crash loops still exhaust retries.
pub(crate) const SSH_RECONNECT_STABLE_AFTER: Duration = Duration::from_secs(30);

/// Returns `true` when an SSH process exit looks like a transient transport,
/// network, or VPN drop rather than a remote agent exit or permanent auth/host-key
/// refusal. `stderr` is what the ssh that just exited printed, no earlier one:
/// a refusal is recognised only in ssh's own line forms, because the remote
/// program's stderr shares the pipe and says "Permission denied" for itself.
pub(crate) fn is_transient_ssh_disconnect(exit_code: Option<i32>, stderr: &[String]) -> bool {
    if exit_code != Some(255) {
        return false;
    }
    !stderr.iter().any(|line| is_ssh_refusal(line))
}

/// Whether `line` is OpenSSH saying it will not sign in or does not trust the
/// host key: something a retry cannot change.
fn is_ssh_refusal(line: &str) -> bool {
    let line = line.trim();
    // "Permission denied (publickey)." or "me@host: Permission denied (…).".
    let denied = line
        .split_once("Permission denied (")
        .is_some_and(|(before, methods)| {
            let who = before.strip_suffix(": ");
            methods.ends_with(").")
                && (before.is_empty()
                    || who.is_some_and(|w| w.contains('@') && !w.contains(char::is_whitespace)))
        });
    denied
        || line == "Host key verification failed."
        || line.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || line.ends_with("Too many authentication failures")
}

/// A non-interactive ssh command does not read the person's login profile,
/// so `claude` installed under `~/.local/bin`, nvm or npm-global is often not
/// on its PATH. The script reads `~/.profile` quietly, then adds the usual
/// user-local install directories. Every remote script runs it after its own
/// `cd`, so it returns to that directory and drops any EXIT trap afterwards:
/// a profile that changes directory or prints on exit cannot move a script or
/// add to what it prints.
const REMOTE_PATH_PREFIX: &str = r#"mavi_cwd=$(pwd) || exit 97; [ -r "$HOME/.profile" ] && . "$HOME/.profile" >/dev/null 2>&1; cd "$mavi_cwd" || exit 97; trap - EXIT; PATH="$HOME/.local/bin:$HOME/.claude/local:$HOME/.npm-global/bin:$HOME/.bun/bin:/usr/local/bin:/opt/homebrew/bin:$PATH"; export PATH"#;

/// Whether `id` is a canonical UUID (any case).
pub(crate) fn is_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Whether `host` may be passed to ssh as a destination: an alias or
/// `user@host` made of letters, digits, `.`, `_`, `-` and one `@`, not starting
/// with `-`, at most 255 bytes. Ports and options belong in `~/.ssh/config`.
pub(crate) fn valid_host(host: &str) -> bool {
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

/// Whether `dir` is a remote directory Mavi will `cd` into: absolute or
/// `~`-relative, no NUL or newline, at most 4096 bytes.
pub(crate) fn valid_remote_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir.len() <= 4096
        && (dir.starts_with('/') || dir == "~" || dir.starts_with("~/"))
        && !dir.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r')
}

/// One argument, single-quoted for a POSIX shell.
pub(crate) fn quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// The `cd` target: a leading `~/` stays outside the quotes so the remote
/// shell expands it.
fn quoted_dir(dir: &str) -> String {
    if dir == "~" {
        "~".to_owned()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        format!("~/{}", quote(rest))
    } else {
        quote(dir)
    }
}

/// Wraps a POSIX script so the remote login shell (which may be fish or
/// csh, whose quoting differs) only ever sees `exec sh -c '<script>'`.
///
/// Single quotes do not hold everything in those two: fish reads `\\` and `\'`
/// inside them, and csh a `!` that is not before a space or `=`. Either would let
/// a file name end the quote and run as a command of the login shell, so both
/// stand outside the quotes, behind a backslash, which every shell reads alike.
pub(crate) fn in_sh(script: &str) -> String {
    let mut word = String::with_capacity(script.len() + script.len() / 8);
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        let plain = match c {
            '\'' | '\\' => false,
            '!' => matches!(chars.peek(), Some(' ' | '=')),
            _ => true,
        };
        if plain {
            word.push(c);
        } else {
            word.extend(['\'', '\\', c, '\'']);
        }
    }
    format!("exec sh -c '{word}'")
}

/// The POSIX script that runs `program args…` in `dir`. `before` is a complete
/// piece of script run just before the program, or empty.
pub(crate) fn remote_script(dir: &str, before: &str, program: &str, args: &[String]) -> String {
    let mut script = format!(
        "cd {} || exit 97; {REMOTE_PATH_PREFIX}; {before}exec {}",
        quoted_dir(dir),
        quote(program)
    );
    for arg in args {
        script.push(' ');
        script.push_str(&quote(arg));
    }
    script
}

/// The line a reconnected agent's script prints just before it starts the
/// agent. Until it arrives ssh may still be connecting, and the agent itself
/// prints nothing before its first message, so this is the only sign that a
/// message sent now would be read.
pub(crate) const REMOTE_UP_MARK: &str = "MAVI_UP";

/// Handshake line printed by the detachable remote session relay when a client
/// bridge attaches: `MAVI_RELAY_ATTACHED started`, `MAVI_RELAY_ATTACHED live <input lines received>`,
/// `MAVI_RELAY_ATTACHED respawned`, or `MAVI_RELAY_ATTACHED exited <code>`.
pub(crate) const RELAY_ATTACHED_PREFIX: &str = "MAVI_RELAY_ATTACHED ";

/// Prefix on every sequence-numbered NDJSON stdout line emitted by the remote
/// relay: `MAVI_RELAY_SEQ:<seq>:<ndjson>`.
pub(crate) const RELAY_SEQ_PREFIX: &str = "MAVI_RELAY_SEQ:";

/// Probe marker printed when the remote host supports the POSIX FIFO + log-file
/// session relay primitives.
const RELAY_PROBE_OK: &str = "MAVI_RELAY_OK";

/// Default idle detach grace timeout for orphaned remote relays (3 hours,
/// inspired by VS Code Remote-SSH `reconnectionGraceTime`).
pub(crate) const DEFAULT_RELAY_GRACE_SECS: u64 = 3 * 60 * 60;

/// Strict disk cap (bytes) on buffered NDJSON output per remote relay session
/// across its two rotating log segments (`out.0.log` and `out.1.log`).
pub const DEFAULT_RELAY_MAX_LOG_BYTES: usize = 16 * 1024 * 1024;

/// Configuration for attaching to or starting a detachable remote session relay.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RelayConfig {
    /// Highest remote sequence number already processed by this client. The
    /// bridge replays only lines with `seq > after_seq`.
    pub after_seq: u64,
    /// Seconds an unattached remote relay stays alive before terminating the
    /// agent and cleaning up its session directory.
    pub grace_secs: u64,
    /// Strict byte cap on buffered NDJSON output across the two rotating log
    /// segments.
    pub max_log_bytes: usize,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            after_seq: 0,
            grace_secs: DEFAULT_RELAY_GRACE_SECS,
            max_log_bytes: DEFAULT_RELAY_MAX_LOG_BYTES,
        }
    }
}

/// Parses a `MAVI_RELAY_SEQ:<seq>:<payload>` wire line.
pub(crate) fn parse_relay_seq_line(line: &str) -> Option<(u64, &str)> {
    let rest = line.strip_prefix(RELAY_SEQ_PREFIX)?;
    let (seq_str, payload) = rest.split_once(':')?;
    let seq = seq_str.parse::<u64>().ok()?;
    Some((seq, payload))
}

/// Outcome reported by the remote relay's `MAVI_RELAY_ATTACHED ...` handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayAttachState {
    /// A brand-new relay was created on initial start.
    Started,
    /// Reattached to an existing live relay without killing the agent. With how
    /// many lines of input that relay passed to it so far, when it says so.
    Live(Option<u64>),
    /// Previous relay was gone; a fresh relay was spawned with `--resume`.
    Respawned,
    /// Remote agent had already exited; remaining lines will replay then exit.
    Exited(i32),
}

/// Parses a `MAVI_RELAY_ATTACHED <state>` handshake line.
pub(crate) fn parse_relay_attached(line: &str) -> Option<RelayAttachState> {
    let rest = line.strip_prefix(RELAY_ATTACHED_PREFIX)?.trim();
    if rest == "started" {
        Some(RelayAttachState::Started)
    } else if rest == "live" {
        Some(RelayAttachState::Live(None))
    } else if let Some(received) = rest.strip_prefix("live ") {
        Some(RelayAttachState::Live(received.trim().parse().ok()))
    } else if rest == "respawned" {
        Some(RelayAttachState::Respawned)
    } else if let Some(code_str) = rest.strip_prefix("exited ") {
        let code = code_str.trim().parse::<i32>().unwrap_or(1);
        Some(RelayAttachState::Exited(code))
    } else {
        None
    }
}

/// Probes whether `host` supports the POSIX primitives required for the
/// detachable Mavi session relay (`mkfifo`, `0700` session dir under
/// `$HOME/.waylode-mavi/sessions`). Returns `false` on any failure so callers
/// fall back cleanly to raw SSH stdio plus wake-aware reconnect.
pub fn probe_relay_in_env(env: &SshEnv, host: &str) -> bool {
    let script = in_sh(&format!(
        r#"command -v mkfifo >/dev/null 2>&1 || exit 1; ( umask 077; d="$HOME/.waylode-mavi/sessions"; mkdir -p "$d" && chmod 700 "$d" && p="$d/.probe.$$"; rm -f "$p"; mkfifo "$p" && rm -f "$p" ) 2>/dev/null && echo {RELAY_PROBE_OK}"#
    ));
    match run_remote_in_env(env, host, &script, Duration::from_secs(10), 4096) {
        Ok((true, stdout, _)) => String::from_utf8_lossy(&stdout)
            .lines()
            .any(|line| line.trim() == RELAY_PROBE_OK),
        _ => false,
    }
}

/// Names one agent Mavi starts on a host, so a later connection can find it.
pub(crate) struct RemoteAgent<'a> {
    /// What its record is filed under (a UUID): the Claude Code conversation it
    /// holds, or the thread of a Codex or custom agent. A later start under the
    /// same name ends this agent first, whoever started it.
    pub conversation: &'a str,
    /// The conversation it continues (a UUID), when that is not what its record is
    /// filed under. An older Waylode filed the agent holding it under this, and that
    /// one is ended first too.
    pub continues: Option<&'a str>,
    /// The Mavi thread that starts it (a UUID). Every agent of the thread
    /// carries it, and a stop ends only those.
    pub owner: &'a str,
}

/// What the agent records on a host are read and acted on with. A record is
/// `~/.waylode-mavi/<conversation>.agent` (0600, in a 0700 directory), one
/// line: pid, owner, host name, start identity. One line of script, like every
/// other here, because csh takes no newline inside quotes, and expands a `!` there
/// unless a space or `=` follows it.
///
/// A pid alone proves nothing (it may have been reused), so an agent is
/// signalled only while the process's start identity is the recorded one,
/// checked again right before each signal:
/// - `mavi_id PID` prints that identity: the boot and start tick from `/proc`,
///   which also tells one boot from another, or `ps -o lstart=` where there is
///   no `/proc` (macOS). `gone` for an unreaped process, nothing when it
///   cannot be read.
/// - `mavi_end` ends the agent of the record just read: TERM, a bounded wait,
///   KILL, a bounded wait. 0: not running any more. 1: still running. 2: it may
///   be running, but could not be confirmed, so nothing was signalled.
/// - `mavi_sweep` does so for each record of `mavi_conv` or `mavi_owner`, and
///   removes the records whose process is gone. Sets `mavi_left` or
///   `mavi_unsure` for the answers 1 and 2.
const AGENT_RECORDS: &str = concat!(
    r#"unset IFS; mavi_d="$HOME/.waylode-mavi"; mavi_node=$(uname -n 2>/dev/null); mavi_left=; mavi_unsure=; "#,
    r#"mavi_id() { if [ -r "/proc/self/stat" ]; then mavi_s=$(cat "/proc/$1/stat" 2>/dev/null); set -- ${mavi_s##*) }; case "${1:-}" in "") ;; Z|X) echo gone ;; *) echo "${20:-}-$(cat /proc/sys/kernel/random/boot_id 2>/dev/null)" ;; esac; else case "$(ps -o stat= -p "$1" 2>/dev/null)" in *Z*) echo gone ;; *) LC_ALL=C TZ=UTC0 ps -o lstart= -p "$1" 2>/dev/null | tr -s " " _ ;; esac; fi; }; "#,
    // A record replaced meanwhile is another agent's: it stays.
    r#"mavi_drop() { read -r mavi_a mavi_b mavi_b mavi_c 2>/dev/null <"$mavi_f" && [ "$mavi_a $mavi_c" = "$mavi_p $mavi_i" ] && rm -f "$mavi_f"; return 0; }; "#,
    r#"mavi_wait() { mavi_k=0; while [ "$mavi_k" -lt "$1" ]; do [ "$(mavi_id "$mavi_p")" = "$mavi_i" ] || return 0; sleep 0.2 2>/dev/null || sleep 1; mavi_k=$((mavi_k+1)); done; [ "$(mavi_id "$mavi_p")" != "$mavi_i" ]; }; "#,
    r#"mavi_end() { [ "$mavi_h" = "$mavi_node" ] || return 2; kill -0 "$mavi_p" 2>/dev/null || { mavi_drop; return 0; }; mavi_now=$(mavi_id "$mavi_p"); if [ -z "$mavi_now" ] || [ -z "$mavi_i" ] || [ "$mavi_i" = unknown ]; then kill -0 "$mavi_p" 2>/dev/null && return 2; mavi_drop; return 0; fi; [ "$mavi_now" = "$mavi_i" ] || { mavi_drop; return 0; }; kill -TERM "$mavi_p" 2>/dev/null; if ! mavi_wait 15; then kill -KILL "$mavi_p" 2>/dev/null; mavi_wait 10 || return 1; fi; mavi_drop; return 0; }; "#,
    r#"mavi_sweep() { for mavi_f in "$mavi_d"/*.agent; do [ -f "$mavi_f" ] || continue; mavi_p=; mavi_t=; mavi_h=; mavi_i=; read -r mavi_p mavi_t mavi_h mavi_i 2>/dev/null <"$mavi_f"; case "$mavi_p" in ""|0*|+*|-*) mavi_p=1 ;; esac; [ "$mavi_p" -gt 1 ] 2>/dev/null || { rm -f "$mavi_f"; continue; }; if [ "$mavi_f" != "$mavi_d/$mavi_conv.agent" ] && [ "$mavi_f" != "$mavi_d/$mavi_conv.relay.agent" ] && [ "$mavi_t" != "$mavi_owner" ]; then [ "$mavi_h" = "$mavi_node" ] && { kill -0 "$mavi_p" 2>/dev/null || mavi_drop; }; continue; fi; mavi_end; case $? in 1) mavi_left=1 ;; 2) mavi_unsure=1 ;; esac; done; }; "#
);

/// The exit code of a start refused because the conversation's earlier agent
/// is still running and could not be stopped.
pub(crate) const EXIT_AGENT_LEFT: i32 = 93;

/// The exit code of a reconnect that found the relay of another thread in its
/// place. Not 255, so that the thread ends instead of trying again.
pub(crate) const EXIT_TAKEN_OVER: i32 = 92;

/// How much of an ended agent's stderr a relay hands to the client.
const ERR_TAIL_BYTES: u32 = 16 * 1024;

/// The remote command that starts `agent`. A dropped connection does not end
/// the agent it carried (there is no terminal to hang up, and the host may not
/// notice for hours), so an earlier agent of the same conversation is ended
/// first: two would edit one tree and append to one transcript. Then this
/// one's pid, which `exec` keeps, is recorded. With `signin_pipe` the script
/// then waits for the Mac's Claude sign-in there ([`signin_script`]).
/// `announce` prints [`REMOTE_UP_MARK`] last, on a line of its own.
#[cfg(test)]
pub(crate) fn remote_agent_command(
    dir: &str,
    program: &str,
    args: &[String],
    agent: &RemoteAgent<'_>,
    signin_pipe: Option<&str>,
    announce: bool,
) -> String {
    remote_agent_command_with_hook(dir, program, args, agent, signin_pipe, announce, None)
}

/// [`remote_agent_command`] with optional remote per-process `pre-push`
/// collision gating when `remote_hook_binary` is confirmed available on the
/// remote host. Never mutates remote `.git/config`.
pub(crate) fn remote_agent_command_with_hook(
    dir: &str,
    program: &str,
    args: &[String],
    agent: &RemoteAgent<'_>,
    signin_pipe: Option<&str>,
    announce: bool,
    remote_hook_binary: Option<&str>,
) -> String {
    let signin = signin_pipe.map_or_else(String::new, |pipe| signin_script(pipe, program));
    let push_gate = remote_hook_binary.map_or_else(String::new, remote_pre_push_gate_script);
    let up = if announce {
        format!(r"printf '\n%s\n' {REMOTE_UP_MARK}; ")
    } else {
        String::new()
    };
    // One sweep a name, its own last: that is what the record is then filed under.
    let earlier = agent
        .continues
        .filter(|id| *id != agent.conversation)
        .map_or_else(String::new, |id| {
            format!("mavi_conv={}; mavi_sweep; ", quote(id))
        });
    let before = format!(
        r#"{AGENT_RECORDS}mavi_owner={}; {earlier}mavi_conv={}; mavi_sweep; [ -z "$mavi_left" ] || {{ echo "The agent that was working in this conversation is still running on this host and could not be stopped, so no second one was started." >&2; exit {EXIT_AGENT_LEFT}; }}; [ -z "$mavi_unsure" ] || echo "Waylode could not tell whether an earlier agent of this conversation is still running on this host." >&2; ( umask 077; mkdir -p "$mavi_d" && chmod 700 "$mavi_d" && mavi_i=$(mavi_id "$$"); printf '%s %s %s %s\n' "$$" "$mavi_owner" "$mavi_node" "${{mavi_i:-unknown}}" >"$mavi_d/.$$" && mv -f "$mavi_d/.$$" "$mavi_d/$mavi_conv.agent" ) 2>/dev/null || echo "Waylode could not record this agent on the host, so it cannot end it if the connection drops." >&2; {push_gate}{signin}{up}"#,
        quote(agent.owner),
        quote(agent.conversation),
    );
    in_sh(&remote_script(dir, &before, program, args))
}

/// The remote command that starts or reattaches to a detachable POSIX FIFO and
/// bounded sequence-numbered log relay under
/// `$HOME/.waylode-mavi/sessions/<conversation_id>/`.
///
/// - On a first start (`announce` unset) a relay that an earlier thread left for
///   `agent.conversation` is ended, and a fresh one started.
/// - A reconnect that finds the relay of another thread there leaves it alone and
///   ends with [`EXIT_TAKEN_OVER`].
/// - If a live relay already exists for a reconnect, this atomically takes over the client bridge without calling `mavi_sweep`, preserving the
///   running `program` process, and replays buffered NDJSON lines with
///   `seq > relay.after_seq`.
/// - If the relay already exited, remaining lines after `relay.after_seq` are
///   replayed, then the end of its stderr, the session directory is cleaned up,
///   and the bridge exits with
///   the agent's exit code.
/// - Otherwise a fresh detached relay supervisor is started with `umask 077`
///   (`0700` dirs, `0600` files/FIFOs), holding `in.fifo` open read-write so an
///   SSH drop never sends EOF/SIGHUP/SIGPIPE to `program`, rotating `out.1.log`
///   to `out.0.log` at `max_log_bytes / 2`, and enforcing `relay.grace_secs`
///   idle detach cleanup.
#[allow(clippy::too_many_arguments)]
pub(crate) fn remote_relay_command(
    dir: &str,
    program: &str,
    args: &[String],
    agent: &RemoteAgent<'_>,
    signin_pipe: Option<&str>,
    announce: bool,
    relay: RelayConfig,
    remote_hook_binary: Option<&str>,
) -> String {
    let push_gate = remote_hook_binary.map_or_else(String::new, remote_pre_push_gate_script);
    let half_cap = (relay.max_log_bytes / 2).max(4096);
    let grace = relay.grace_secs.max(1);
    let poll = if grace <= 10 { "0.2" } else { "1" };
    let after_seq = relay.after_seq;

    let mut cmd_words = quote(program);
    for arg in args {
        cmd_words.push(' ');
        cmd_words.push_str(&quote(arg));
    }

    let drain_signin = signin_pipe.map_or_else(String::new, |pipe| {
        format!(
            r#"( mavi_sp={}; [ -p "$mavi_sp" ] && cat "$mavi_sp" >/dev/null 2>&1; rm -f "$mavi_sp" ) 2>/dev/null; "#,
            quote(pipe)
        )
    });
    let wait_signin = signin_pipe.map_or_else(String::new, |pipe| signin_script(pipe, program));
    let up = if announce {
        format!(r#"printf '%s\n' {REMOTE_UP_MARK}; "#)
    } else {
        String::new()
    };
    let respawn_state = if announce { "respawned" } else { "started" };
    // A first start never takes up a relay an earlier thread left: that agent
    // keeps the mode, model and arguments it was started with, whatever this
    // start asked for. A reconnect takes up only its own thread's: with another
    // thread's, the agent would run in that one's mode, and its lines would be
    // numbered from that one's start.
    let earlier_relay = if announce {
        format!(
            r#"if {{ [ "$mavi_state" != none ] || [ -n "$mavi_sup" ]; }} && [ "$mavi_mo" != "$mavi_owner" ]; then mavi_unlock; {drain_signin}echo "Another Waylode thread took this conversation over on this host, so this one was not connected to it again." >&2; exit {EXIT_TAKEN_OVER}; fi; "#
        )
    } else {
        "mavi_state=none; ".to_owned()
    };

    // Single-line POSIX sh script (safe under in_sh for csh/fish login shells).
    let script = format!(
        concat!(
            r#"cd {dir} || exit 97; {path_prefix}; {records}"#,
            r#"umask 077; mavi_conv={conv}; mavi_owner={owner}; mavi_after={after}; mavi_grace={grace}; mavi_half={half}; mavi_poll={poll}; mavi_tab=$(printf '\t'); "#,
            r#"mavi_sroot="$mavi_d/sessions"; mkdir -p "$mavi_d" "$mavi_sroot" && chmod 700 "$mavi_d" "$mavi_sroot" || exit 98; "#,
            r#"mavi_sdir="$mavi_sroot/$mavi_conv"; mkdir -p "$mavi_sdir" && chmod 700 "$mavi_sdir" || exit 98; "#,
            // Atomic attach lock with stale-holder recovery.
            r#"mavi_lock="$mavi_sdir/attach.lock"; mavi_lk=0; while ! mkdir "$mavi_lock" 2>/dev/null; do if [ -f "$mavi_lock/pid" ]; then read -r mavi_lp mavi_li 2>/dev/null <"$mavi_lock/pid"; if [ -n "$mavi_lp" ] && [ "$(mavi_id "$mavi_lp")" != "$mavi_li" ]; then rm -rf "$mavi_lock" 2>/dev/null; continue; fi; fi; mavi_lk=$((mavi_lk+1)); [ "$mavi_lk" -lt 100 ] || exit 94; sleep 0.05 2>/dev/null || sleep 1; done; "#,
            r#"printf '%s %s\n' "$$" "$(mavi_id "$$")" >"$mavi_lock/pid"; "#,
            r#"mavi_unlock() {{ rm -rf "$mavi_lock" 2>/dev/null; }}; "#,
            // Helper to atomically terminate any previous client bridge without touching claude.
            r#"mavi_takeover() {{ if [ -f "$mavi_sdir/bridge.pid" ]; then read -r mavi_obp mavi_obi mavi_oip mavi_oii 2>/dev/null <"$mavi_sdir/bridge.pid"; if [ -n "$mavi_oip" ] && [ "$(mavi_id "$mavi_oip")" = "$mavi_oii" ]; then kill -TERM "$mavi_oip" 2>/dev/null; fi; if [ -n "$mavi_obp" ] && [ "$mavi_obp" != "$$" ] && [ "$(mavi_id "$mavi_obp")" = "$mavi_obi" ]; then kill -TERM "$mavi_obp" 2>/dev/null; fi; fi; }}; "#,
            // Helper to emit buffered lines with seq > mavi_last from a log file.
            r#"mavi_replay_file() {{ [ -f "$1" ] || return 0; while IFS= read -r mavi_rl; do mavi_rs=${{mavi_rl%%"$mavi_tab"*}}; if [ "$mavi_rs" -gt "$mavi_last" ] 2>/dev/null; then mavi_last=$mavi_rs; printf '{seq_pfx}%s:%s\n' "$mavi_rs" "${{mavi_rl#*"$mavi_tab"}}"; fi; done <"$1"; }}; "#,
            // Helper to hand the end of what the agent said on stderr to the client, before it is deleted.
            r#"mavi_errors() {{ tail -c {err_tail} "$mavi_sdir/err.log" >&2 2>/dev/null; }}; "#,
            // Check whether an existing relay for this conversation is live or exited.
            r#"mavi_state=none; mavi_exit_code=; mavi_sup=; "#,
            r#"if [ -f "$mavi_sdir/meta" ]; then read -r mavi_ap mavi_ai mavi_rp mavi_ri mavi_mo mavi_mn 2>/dev/null <"$mavi_sdir/meta"; if [ "$mavi_mn" = "$mavi_node" ] && [ -n "$mavi_ap" ] && [ "$(mavi_id "$mavi_ap")" = "$mavi_ai" ] && [ -n "$mavi_rp" ] && [ "$(mavi_id "$mavi_rp")" = "$mavi_ri" ]; then mavi_state=live; elif [ -f "$mavi_sdir/exit.code" ]; then read -r mavi_exit_code 2>/dev/null <"$mavi_sdir/exit.code"; mavi_state=exited; fi; if [ "$mavi_mn" = "$mavi_node" ] && [ -n "$mavi_rp" ] && [ "$(mavi_id "$mavi_rp")" = "$mavi_ri" ]; then mavi_sup=1; fi; fi; "#,
            r#"{earlier_relay}"#,
            // A supervisor whose relay is not taken up ends before the directory is made
            // anew, since it removes the directory as it goes. It can outlive its agent:
            // until it has written exit.code, the state is none.
            r#"if [ "$mavi_state" = none ] && [ -n "$mavi_sup" ]; then mavi_takeover; mavi_p=$mavi_rp; mavi_i=$mavi_ri; kill -TERM "$mavi_p" 2>/dev/null; mavi_wait 15 || {{ kill -KILL "$mavi_p" 2>/dev/null; mavi_wait 10; }}; "#,
            r#"mkdir -p "$mavi_lock" && chmod 700 "$mavi_sdir" || exit 98; printf '%s %s\n' "$$" "$(mavi_id "$$")" >"$mavi_lock/pid"; fi; "#,
            // Case B: relay already exited -> drain remaining output, clean up, exit with code.
            r#"if [ "$mavi_state" = exited ]; then mavi_unlock; {drain_signin}printf '{att_pfx}exited %s\n' "${{mavi_exit_code:-1}}"; {up}mavi_last=$mavi_after; mavi_replay_file "$mavi_sdir/out.0.log"; mavi_replay_file "$mavi_sdir/out.1.log"; mavi_errors; rm -rf "$mavi_sdir" 2>/dev/null; exit "${{mavi_exit_code:-1}}"; fi; "#,
            // Case C: no live relay -> sweep stale records, wait for signin if any, start detached relay supervisor.
            r#"if [ "$mavi_state" = none ]; then mavi_takeover; rm -f "$mavi_sdir/in.fifo" "$mavi_sdir/out.fifo" "$mavi_sdir/out.0.log" "$mavi_sdir/out.1.log" "$mavi_sdir/err.log" "$mavi_sdir/meta" "$mavi_sdir/exit.code" "$mavi_sdir/bridge.pid" "$mavi_sdir/gen" "$mavi_sdir/in.count"; "#,
            r#"mavi_sweep; [ -z "$mavi_left" ] || {{ mavi_unlock; echo "The agent that was working in this conversation is still running on this host and could not be stopped, so no second one was started." >&2; exit {exit_left}; }}; "#,
            // Exported here, so that the detached agent below inherits it.
            r#"{push_gate}{wait_signin}"#,
            r#"mkfifo "$mavi_sdir/in.fifo" "$mavi_sdir/out.fifo" || {{ mavi_unlock; exit 98; }}; : >"$mavi_sdir/out.1.log"; : >"$mavi_sdir/err.log"; : >"$mavi_sdir/in.count"; printf '0\n' >"$mavi_sdir/gen"; "#,
            // Start detached relay supervisor (no SSH FDs inherited; ignores HUP/PIPE).
            r#"( trap '' HUP PIPE; exec </dev/null >/dev/null 2>/dev/null; exec 3<>"$mavi_sdir/in.fifo"; "#,
            // Bounded sequence-numbered log writer reading out.fifo. A relay that replaces a
            // lost one counts on from what the client has: lower numbers would be skipped.
            r#"( trap '' HUP PIPE; exec 3<&-; mavi_seq=$mavi_after; mavi_bytes=0; mavi_gen=0; while IFS= read -r mavi_line; do mavi_seq=$((mavi_seq+1)); printf '%s\t%s\n' "$mavi_seq" "$mavi_line" >>"$mavi_sdir/out.1.log"; mavi_bytes=$((mavi_bytes+${{#mavi_line}}+16)); if [ "$mavi_bytes" -ge "$mavi_half" ]; then mv -f "$mavi_sdir/out.1.log" "$mavi_sdir/out.0.log"; : >"$mavi_sdir/out.1.log"; mavi_gen=$((mavi_gen+1)); printf '%s\n' "$mavi_gen" >"$mavi_sdir/gen.tmp" && mv -f "$mavi_sdir/gen.tmp" "$mavi_sdir/gen"; mavi_bytes=0; fi; done <"$mavi_sdir/out.fifo" ) & mavi_lpid=$!; "#,
            // Start the agent reading in.fifo and writing out.fifo.
            r#"( trap '' HUP; exec 3<&-; exec {cmd} <"$mavi_sdir/in.fifo" >"$mavi_sdir/out.fifo" 2>>"$mavi_sdir/err.log" ) & mavi_apid=$!; "#,
            r#"mavi_aid=$(mavi_id "$mavi_apid"); [ "$mavi_aid" != gone ] || mavi_aid=; mavi_rpid=$(sh -c 'echo $PPID'); mavi_rid=$(mavi_id "$mavi_rpid"); "#,
            r#"printf '%s %s %s %s\n' "$mavi_apid" "$mavi_owner" "$mavi_node" "${{mavi_aid:-unknown}}" >"$mavi_d/.a.$$" && mv -f "$mavi_d/.a.$$" "$mavi_d/$mavi_conv.agent"; "#,
            r#"printf '%s %s %s %s\n' "$mavi_rpid" "$mavi_owner" "$mavi_node" "${{mavi_rid:-unknown}}" >"$mavi_d/.r.$$" && mv -f "$mavi_d/.r.$$" "$mavi_d/$mavi_conv.relay.agent"; "#,
            r#"printf '%s %s %s %s %s %s\n' "$mavi_apid" "${{mavi_aid:-unknown}}" "$mavi_rpid" "${{mavi_rid:-unknown}}" "$mavi_owner" "$mavi_node" >"$mavi_sdir/meta.tmp" && mv -f "$mavi_sdir/meta.tmp" "$mavi_sdir/meta"; "#,
            r#"trap 'kill -TERM "$mavi_apid" "$mavi_lpid" 2>/dev/null; sleep 0.2 2>/dev/null || sleep 1; kill -KILL "$mavi_apid" "$mavi_lpid" 2>/dev/null; rm -f "$mavi_d/$mavi_conv.agent" "$mavi_d/$mavi_conv.relay.agent"; rm -rf "$mavi_sdir" 2>/dev/null; exit 0' TERM INT; "#,
            // Supervisor loop: watch agent liveness and idle detach grace timeout.
            // An agent that ended at once has no identity left to compare.
            r#"mavi_det=; while [ -n "$mavi_aid" ] && [ "$(mavi_id "$mavi_apid")" = "$mavi_aid" ]; do mavi_att=0; if [ -f "$mavi_sdir/bridge.pid" ]; then read -r mavi_bp mavi_bi mavi_ip mavi_ii 2>/dev/null <"$mavi_sdir/bridge.pid"; [ -n "$mavi_bp" ] && [ "$(mavi_id "$mavi_bp")" = "$mavi_bi" ] && mavi_att=1; fi; if [ "$mavi_att" = 1 ]; then mavi_det=; else mavi_now=$(date +%s 2>/dev/null || echo 0); [ -n "$mavi_det" ] || mavi_det=$mavi_now; if [ $((mavi_now - mavi_det)) -ge "$mavi_grace" ]; then kill -TERM "$mavi_apid" 2>/dev/null; sleep 0.5 2>/dev/null || sleep 1; kill -KILL "$mavi_apid" "$mavi_lpid" 2>/dev/null; rm -f "$mavi_d/$mavi_conv.agent" "$mavi_d/$mavi_conv.relay.agent"; rm -rf "$mavi_sdir" 2>/dev/null; exit 0; fi; fi; sleep "$mavi_poll" 2>/dev/null || sleep 1; done; "#,
            r#"wait "$mavi_apid"; mavi_ec=$?; wait "$mavi_lpid" 2>/dev/null; printf '%s\n' "$mavi_ec" >"$mavi_sdir/exit.code.tmp" && mv -f "$mavi_sdir/exit.code.tmp" "$mavi_sdir/exit.code"; rm -f "$mavi_d/$mavi_conv.agent" "$mavi_d/$mavi_conv.relay.agent"; "#,
            // Keep exited session dir around up to grace_secs so a reattaching client can drain output and exit.code.
            r#"mavi_det=$(date +%s 2>/dev/null || echo 0); while [ -d "$mavi_sdir" ]; do mavi_now=$(date +%s 2>/dev/null || echo 0); [ $((mavi_now - mavi_det)) -ge "$mavi_grace" ] && {{ rm -rf "$mavi_sdir" 2>/dev/null; break; }}; sleep "$mavi_poll" 2>/dev/null || sleep 1; done ) & "#,
            // Wait for supervisor to write meta before releasing attach.lock.
            r#"mavi_mw=0; while [ ! -f "$mavi_sdir/meta" ] && [ "$mavi_mw" -lt 100 ]; do sleep 0.05 2>/dev/null || sleep 1; mavi_mw=$((mavi_mw+1)); done; "#,
            r#"mavi_state={respawn_state}; else mavi_takeover; {drain_signin}fi; "#,
            // Register this bridge atomically, release attach.lock, announce attach.
            r#"mavi_bp=$$; mavi_bi=$(mavi_id "$mavi_bp"); mavi_ipid=; "#,
            r#"printf '%s %s\n' "$mavi_bp" "$mavi_bi" >"$mavi_sdir/bridge.pid.tmp" && mv -f "$mavi_sdir/bridge.pid.tmp" "$mavi_sdir/bridge.pid"; "#,
            r#"mavi_unlock; "#,
            r#"mavi_bye() {{ [ -n "$mavi_ipid" ] && kill -TERM "$mavi_ipid" 2>/dev/null; if [ -f "$mavi_sdir/bridge.pid" ]; then read -r mavi_cb mavi_cbi mavi_ci mavi_cii 2>/dev/null <"$mavi_sdir/bridge.pid"; [ "$mavi_cb" = "$mavi_bp" ] && rm -f "$mavi_sdir/bridge.pid"; fi; }}; "#,
            r#"trap 'mavi_bye; exit 0' TERM INT HUP PIPE; "#,
            // A live relay says how many input lines reached the agent, so that the client
            // sends the rest again.
            r#"mavi_got=; [ "$mavi_state" != live ] || mavi_got=" $(wc -c <"$mavi_sdir/in.count" | tr -d " ")"; printf '{att_pfx}%s%s\n' "$mavi_state" "$mavi_got"; {up}"#,
            // Background stdin forwarder: dup SSH stdin to FD 5 (POSIX & redirects FD 0 to /dev/null), copy to in.fifo (one byte in in.count for each line), signal bridge on EOF.
            r#"exec 5<&0; ( while IFS= read -r mavi_il <&5; do printf '%s\n' "$mavi_il" >>"$mavi_sdir/in.fifo" && printf . >>"$mavi_sdir/in.count"; done; kill -TERM "$mavi_bp" 2>/dev/null ) & mavi_ipid=$!; exec 5<&-; "#,
            r#"mavi_ii=$(mavi_id "$mavi_ipid"); printf '%s %s %s %s\n' "$mavi_bp" "$mavi_bi" "$mavi_ipid" "$mavi_ii" >"$mavi_sdir/bridge.pid.tmp" && mv -f "$mavi_sdir/bridge.pid.tmp" "$mavi_sdir/bridge.pid"; "#,
            // Foreground output tailer: replay out.0.log then tail out.1.log via FD 4 with rotation + exit detection.
            r#"mavi_last=$mavi_after; read -r mavi_cgen 2>/dev/null <"$mavi_sdir/gen"; exec 4<"$mavi_sdir/out.1.log"; mavi_replay_file "$mavi_sdir/out.0.log"; mavi_part=; "#,
            r#"while :; do while IFS= read -r mavi_rl <&4; do if [ -n "$mavi_part" ]; then mavi_rl="$mavi_part$mavi_rl"; mavi_part=; fi; mavi_rs=${{mavi_rl%%"$mavi_tab"*}}; if [ "$mavi_rs" -gt "$mavi_last" ] 2>/dev/null; then mavi_last=$mavi_rs; printf '{seq_pfx}%s:%s\n' "$mavi_rs" "${{mavi_rl#*"$mavi_tab"}}"; fi; done; [ -n "$mavi_rl" ] && mavi_part="$mavi_part$mavi_rl"; "#,
            r#"read -r mavi_ngen 2>/dev/null <"$mavi_sdir/gen"; if [ "$mavi_ngen" != "$mavi_cgen" ]; then while IFS= read -r mavi_rl <&4; do if [ -n "$mavi_part" ]; then mavi_rl="$mavi_part$mavi_rl"; mavi_part=; fi; mavi_rs=${{mavi_rl%%"$mavi_tab"*}}; if [ "$mavi_rs" -gt "$mavi_last" ] 2>/dev/null; then mavi_last=$mavi_rs; printf '{seq_pfx}%s:%s\n' "$mavi_rs" "${{mavi_rl#*"$mavi_tab"}}"; fi; done; exec 4<"$mavi_sdir/out.1.log"; mavi_cgen=$mavi_ngen; continue; fi; "#,
            r#"if [ -f "$mavi_sdir/exit.code" ]; then while IFS= read -r mavi_rl <&4; do if [ -n "$mavi_part" ]; then mavi_rl="$mavi_part$mavi_rl"; mavi_part=; fi; mavi_rs=${{mavi_rl%%"$mavi_tab"*}}; if [ "$mavi_rs" -gt "$mavi_last" ] 2>/dev/null; then mavi_last=$mavi_rs; printf '{seq_pfx}%s:%s\n' "$mavi_rs" "${{mavi_rl#*"$mavi_tab"}}"; fi; done; read -r mavi_ec 2>/dev/null <"$mavi_sdir/exit.code"; mavi_bye; mavi_errors; rm -rf "$mavi_sdir" 2>/dev/null; exit "${{mavi_ec:-0}}"; fi; "#,
            r#"if [ -f "$mavi_sdir/bridge.pid" ]; then read -r mavi_cb mavi_cbi mavi_ci mavi_cii 2>/dev/null <"$mavi_sdir/bridge.pid"; [ "$mavi_cb" = "$mavi_bp" ] || {{ kill -TERM "$mavi_ipid" 2>/dev/null; exit 0; }}; fi; "#,
            r#"sleep 0.03 2>/dev/null || sleep 1; done"#
        ),
        dir = quoted_dir(dir),
        path_prefix = REMOTE_PATH_PREFIX,
        records = AGENT_RECORDS,
        conv = quote(agent.conversation),
        owner = quote(agent.owner),
        after = after_seq,
        grace = grace,
        half = half_cap,
        poll = poll,
        seq_pfx = RELAY_SEQ_PREFIX,
        att_pfx = RELAY_ATTACHED_PREFIX,
        earlier_relay = earlier_relay,
        drain_signin = drain_signin,
        push_gate = push_gate,
        wait_signin = wait_signin,
        up = up,
        exit_left = EXIT_AGENT_LEFT,
        err_tail = ERR_TAIL_BYTES,
        cmd = cmd_words,
        respawn_state = respawn_state,
    );
    in_sh(&script)
}

/// POSIX shell snippet that attaches a per-process `core.hooksPath` `pre-push`
/// shim on the remote host via `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_*`/
/// `GIT_CONFIG_VALUE_*` without touching repository `.git/config`.
///
/// Git runs one hooks folder only, so a repository that has hooks of its own
/// keeps them, and the gate is left out with a line that says so.
pub(crate) fn remote_pre_push_gate_script(hook_binary: &str) -> String {
    let q_hook = quote(hook_binary);
    format!(
        r#"mavi_own=; for mavi_f in "$(git rev-parse --git-path hooks 2>/dev/null)"/*; do case "$mavi_f" in *.sample) ;; *) [ -f "$mavi_f" ] && [ -x "$mavi_f" ] && mavi_own=1 ;; esac; done; if [ -n "$mavi_own" ]; then echo "Waylode did not attach its push check: this repository has Git hooks of its own." >&2; else mavi_hooks="$HOME/.waylode-mavi/hooks"; ( umask 077; mkdir -p "$mavi_hooks" && chmod 700 "$mavi_hooks" && printf '#!/bin/sh\nexec "$WAYLODE_HOOK_PATH" pre-push "$@"\n' >"$mavi_hooks/pre-push.$$" && chmod 700 "$mavi_hooks/pre-push.$$" && mv -f "$mavi_hooks/pre-push.$$" "$mavi_hooks/pre-push" ) 2>/dev/null && {{ mavi_gc="${{GIT_CONFIG_COUNT:-0}}"; export "GIT_CONFIG_KEY_$mavi_gc=core.hooksPath" "GIT_CONFIG_VALUE_$mavi_gc=$mavi_hooks" "GIT_CONFIG_COUNT=$((mavi_gc + 1))" WAYLODE_HOOK_PATH={q_hook} "WAYLODE_COLLISION_GUARD_MODE=pre-push"; }}; fi; "#
    )
}

/// Lightweight snapshot of a remote directory's Git metadata and whether
/// `waylode-hook` is installed on the host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteCollisionProbe {
    pub branch: Option<String>,
    pub origin_url: Option<String>,
    pub hook_binary: Option<String>,
    pub dirty_files: Vec<String>,
}

const REMOTE_COLLISION_PROBE_DEADLINE: Duration = Duration::from_secs(5);

/// Single-round-trip POSIX probe for remote Git branch, origin URL,
/// `waylode-hook` availability, and bounded dirty file list.
pub(crate) fn remote_collision_probe_command(dir: &str) -> String {
    in_sh(&format!(
        r#"cd {} 2>/dev/null || true; {REMOTE_PATH_PREFIX}; LC_ALL=C; export LC_ALL; b=$(git rev-parse --abbrev-ref HEAD 2>/dev/null) && [ -n "$b" ] && printf 'BRANCH=%s\n' "$b"; o=$(git config --get remote.origin.url 2>/dev/null) && [ -n "$o" ] && printf 'ORIGIN=%s\n' "$o"; h=$(command -v waylode-hook 2>/dev/null || command -v gitpulse-hook 2>/dev/null) && [ -n "$h" ] && printf 'HOOK=%s\n' "$h"; git --no-optional-locks status --porcelain 2>/dev/null | head -n 64 | while IFS= read -r line; do p=${{line#???}}; [ -n "$p" ] && printf 'DIRTY=%s\n' "$p"; done"#,
        quoted_dir(dir)
    ))
}

/// Parses stdout from [`remote_collision_probe_command`].
pub(crate) fn parse_remote_collision_probe(bytes: &[u8]) -> RemoteCollisionProbe {
    let mut probe = RemoteCollisionProbe::default();
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(branch) = line.strip_prefix("BRANCH=") {
            let branch = branch.trim();
            if !branch.is_empty() && branch != "HEAD" {
                probe.branch = Some(branch.to_owned());
            }
        } else if let Some(origin) = line.strip_prefix("ORIGIN=") {
            let origin = origin.trim();
            if !origin.is_empty() {
                probe.origin_url = Some(origin.to_owned());
            }
        } else if let Some(hook) = line.strip_prefix("HOOK=") {
            let hook = hook.trim();
            if !hook.is_empty() && !hook.contains(['\0', '\n', '\r']) {
                probe.hook_binary = Some(hook.to_owned());
            }
        } else if let Some(dirty) = line.strip_prefix("DIRTY=") {
            let path = dirty.trim();
            let path = path.rsplit(" -> ").next().unwrap_or(path).trim();
            if !path.is_empty() && !probe.dirty_files.contains(&path.to_owned()) {
                probe.dirty_files.push(path.to_owned());
            }
        }
    }
    probe
}

/// Probes `host:dir` over the multiplexed [`SshEnv`] for branch, origin URL,
/// `waylode-hook` presence, and dirty files.
pub(crate) fn probe_remote_collision_in_env(
    env: &SshEnv,
    host: &str,
    dir: &str,
) -> Result<RemoteCollisionProbe, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    let (_, bytes, _) = run_remote_in_env(
        env,
        host,
        &remote_collision_probe_command(dir),
        REMOTE_COLLISION_PROBE_DEADLINE,
        MAX_PROBE_OUTPUT,
    )?;
    Ok(parse_remote_collision_probe(&bytes))
}

/// Printed by [`remote_end_command`] when the attachments could not be removed.
const UPLOADS_LEFT_MARK: &str = "MAVI_UPLOADS_LEFT";

/// The remote command that ends every agent `owner` started and left running.
/// Exit 1 when one is, or may be, still running. Once none is, any relay
/// session directories belonging to `owner` and the attachment directory
/// `uploads` are removed too.
fn remote_end_command(owner: &str, uploads: Option<&str>) -> String {
    let remove = uploads
        .filter(|dir| valid_upload_dir(dir))
        // In a shell of its own: attachments that stay say nothing of the agent.
        .map_or_else(String::new, |dir| {
            format!(
                " || exit 1; ( {} ) || echo {UPLOADS_LEFT_MARK}",
                remove_uploads_script(dir)
            )
        });
    let sweep_sessions = r#"for mavi_sd in "$mavi_d/sessions"/*; do [ -d "$mavi_sd" ] || continue; if [ -f "$mavi_sd/meta" ]; then read -r mavi_sa mavi_sai mavi_sr mavi_sri mavi_so mavi_sn 2>/dev/null <"$mavi_sd/meta"; [ "$mavi_so" = "$mavi_owner" ] || continue; if [ -f "$mavi_sd/bridge.pid" ]; then read -r mavi_sbp mavi_sbi mavi_sip mavi_sii 2>/dev/null <"$mavi_sd/bridge.pid"; [ -n "$mavi_sip" ] && [ "$(mavi_id "$mavi_sip")" = "$mavi_sii" ] && kill -TERM "$mavi_sip" 2>/dev/null; [ -n "$mavi_sbp" ] && [ "$(mavi_id "$mavi_sbp")" = "$mavi_sbi" ] && kill -TERM "$mavi_sbp" 2>/dev/null; fi; rm -rf "$mavi_sd" 2>/dev/null; fi; done; "#;
    in_sh(&format!(
        r#"{AGENT_RECORDS}mavi_conv=; mavi_owner={}; mavi_sweep; {sweep_sessions}[ -z "$mavi_left$mavi_unsure" ]{remove}"#,
        quote(owner)
    ))
}

/// How long ending a stopped thread's agents may take: a connection, then the
/// waits of `mavi_end`.
const REMOTE_END_DEADLINE: Duration = Duration::from_secs(18);

/// Ends the agents `owner` left running on `host`. `Err` when the host could
/// not be asked, or could not say that none is left.
pub(crate) fn end_remote_agents_in_env(
    env: &SshEnv,
    host: &str,
    owner: &str,
    uploads: Option<&str>,
) -> Result<(), String> {
    let (ended, printed, _) = run_remote_in_env(
        env,
        host,
        &remote_end_command(owner, uploads),
        REMOTE_END_DEADLINE,
        MAX_PROBE_OUTPUT,
    )?;
    if String::from_utf8_lossy(&printed).contains(UPLOADS_LEFT_MARK) {
        log::warn!(target: "mavi", "attachments copied to an ssh host were not removed");
    }
    if ended {
        Ok(())
    } else {
        Err("The host could not confirm that the agent ended.".into())
    }
}

/// [`end_remote_agents_in_env`] with `program` as ssh (used by existing unit tests).
#[cfg(all(test, unix))]
pub(crate) fn end_remote_agents_with(
    program: &str,
    host: &str,
    owner: &str,
    uploads: Option<&str>,
) -> Result<(), String> {
    let env = SshEnv {
        ssh: std::path::PathBuf::from(program),
        config_file: None,
        known_hosts_file: None,
        control_dir: None,
    };
    end_remote_agents_in_env(&env, host, owner, uploads)
}

/// A random UUID (version 4), for a conversation or a thread on a host.
pub fn new_uuid() -> Result<String, String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| format!("the system's random source failed: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// The remote command that prints one path's patch against `HEAD` in the
/// repository holding `dir` (or the whole content of an untracked file as
/// added lines; in a directory outside Git, every file reads as untracked).
/// `path` is relative to the repository's top level (`dir` itself outside
/// Git), as a fingerprint names it, or absolute inside it, as the agent's own
/// edit tools name it. A path outside it is refused (exit 95), and so is one
/// whose directory resolves outside it through a symbolic link; a symbolic
/// link to a file reads as its target's name, as Git stores it. Paths are
/// literal, never pathspec magic (`:/`, globs). So a diff request reads only
/// the one file it names under that directory.
pub(crate) fn remote_diff_command(dir: &str, path: &str) -> String {
    let flags = "--no-ext-diff --no-textconv --no-color --no-renames";
    in_sh(&format!(
        r#"cd {} || exit 97; {REMOTE_PATH_PREFIX}; LC_ALL=C; export LC_ALL; if top=$(git rev-parse --show-toplevel 2>/dev/null); then repo=1; else top=$(pwd -P) || exit 97; repo=; fi; p={}; case "$p" in /*) case "$p" in "$top"/*) p=${{p#"$top"/}} ;; *) exit 95 ;; esac ;; esac; cd "$top" || exit 97; if d=$(cd -P -- "$(dirname -- "$p")" 2>/dev/null && pwd -P); then case "$d/" in "$top"/*) ;; *) exit 95 ;; esac; fi; if [ -z "$repo" ]; then [ -f "$p" ] || exit 96; git --literal-pathspecs --no-optional-locks diff --no-index {flags} -- /dev/null "$p"; [ $? -le 1 ]; exit; fi; out=$(git --literal-pathspecs --no-optional-locks diff HEAD {flags} -- "$p"); if [ -z "$out" ] && [ -f "$p" ] && ! git --literal-pathspecs ls-files --error-unmatch -- "$p" >/dev/null 2>&1; then git --literal-pathspecs --no-optional-locks diff --no-index {flags} -- /dev/null "$p"; [ $? -le 1 ]; else printf '%s\n' "$out"; fi"#,
        quoted_dir(dir),
        quote(path)
    ))
}

/// Whether `path` may be asked of the host as a file in a thread's repository:
/// relative and inside it, or absolute with no `..` (the host checks that it
/// lies inside the top level). No NUL or line break, at most 4096 bytes.
pub(crate) fn valid_remote_path(path: &str) -> bool {
    use std::path::Component;
    if path.contains(['\0', '\n', '\r']) {
        return false;
    }
    if !path.starts_with('/') {
        return super::worktree::safe_relative(path);
    }
    path.len() <= 4096
        && path.len() > 1
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

/// The marker between a remote fingerprint's porcelain status and its file
/// stats. It follows an empty NUL field (or opens the output), which Git's
/// porcelain never prints, so a path named like it cannot be mistaken for it.
pub(crate) const FINGERPRINT_STAT_MARK: &[u8] = b"\0MAVI_STAT\0";

/// The POSIX script that prints the fingerprint of the worktree holding `dir`,
/// run from that repository's top level (a thread may start in a
/// subdirectory, and porcelain paths are relative to the top): the top level's
/// path, NUL-terminated, then the same porcelain status the local fingerprint reads
/// ([`super::worktree::fingerprint`]), [`FINGERPRINT_STAT_MARK`], then one
/// NUL-terminated `size mtime path` record per changed path that still exists.
/// GNU and uutils `stat` give nanoseconds; busybox (`stat -c`) and BSD
/// `stat` whole seconds; none follows a symlink, as the local
/// `symlink_metadata` does not. Exit 97 when
/// the directory is missing, 96 when `git status` fails there.
pub(crate) fn remote_fingerprint_script(dir: &str) -> String {
    format!(
        r#"cd {} || exit 97; top=$(git rev-parse --show-toplevel 2>/dev/null) || exit 96; cd "$top" || exit 97; printf '%s\0' "$top"; t=$(mktemp) || exit 98; trap 'rm -f "$t"' EXIT; git --no-optional-locks status --porcelain=v1 -z --untracked-files=all --ignore-submodules=dirty >"$t" 2>/dev/null || exit 96; cat "$t"; printf '\0MAVI_STAT\0'; xargs -0 sh -c 'for e; do printf "%s\0" "${{e#???}}"; done' sh <"$t" | {{ if stat --version >/dev/null 2>&1; then xargs -0 stat --printf '%s %.9Y %n\0' -- 2>/dev/null; elif stat -c %s . >/dev/null 2>&1; then xargs -0 sh -c 'for p; do s=$(stat -c "%s %Y" -- "$p" 2>/dev/null) && printf "%s %s\0" "$s" "$p"; done' sh; else xargs -0 sh -c 'for p; do s=$(stat -f "%z %m" -- "$p" 2>/dev/null) && printf "%s %s\0" "$s" "$p"; done' sh; fi; }}; exit 0"#,
        quoted_dir(dir)
    )
}

/// The most transcripts a remote search lists.
pub(crate) const MAX_REMOTE_TRANSCRIPTS: usize = 16;

/// The POSIX script that prints where Claude Code keeps `conversation` on the
/// host: the directory's physical path, its logical path, then every
/// `<config>/projects/<project>/<conversation>.jsonl` across the config
/// directories Claude Code reads there (`CLAUDE_CONFIG_DIR`, `~/.claude`,
/// `$XDG_CONFIG_HOME/claude`, `~/.claude-*`), at most
/// [`MAX_REMOTE_TRANSCRIPTS`]. The profile is read first, as it is before the
/// agent starts, so a `CLAUDE_CONFIG_DIR` set there counts. Which project is the
/// directory's is decided by the transcript-location owner
/// (`workbench::conversation::claude_project_dir_name`), not in shell.
pub(crate) fn remote_transcript_find_script(dir: &str, conversation: &str) -> String {
    format!(
        r#"cd {} 2>/dev/null || exit 97; {REMOTE_PATH_PREFIX}; pwd -P; pwd -L; n=0; for c in "${{CLAUDE_CONFIG_DIR:-}}" "$HOME/.claude" "${{XDG_CONFIG_HOME:-$HOME/.config}}/claude" "$HOME"/.claude-*; do [ -n "$c" ] && [ -d "$c/projects" ] || continue; for f in "$c"/projects/*/{}; do [ -f "$f" ] || continue; printf '%s\n' "$f"; n=$((n+1)); [ "$n" -ge {MAX_REMOTE_TRANSCRIPTS} ] && exit 0; done; done; exit 0"#,
        quoted_dir(dir),
        quote(&format!("{conversation}.jsonl"))
    )
}

/// The POSIX script that prints the size of the file at `path` on one line,
/// then its last `max` bytes. Exit 96 when it is not a regular file.
pub(crate) fn remote_tail_script(path: &str, max: u64) -> String {
    format!(
        r#"f={}; [ -f "$f" ] || exit 96; wc -c <"$f"; tail -c {max} -- "$f""#,
        quote(path)
    )
}

/// Runs `remote` on `host` through [`RunnerService`]'s multiplexed [`SshEnv`],
/// with strict host-key checking, `ControlMaster` connection sharing, and
/// `GITPULSE_*`/`WAYLODE_*` scrubbing. Returns whether it exited cleanly, its
/// stdout, and whether that was cut at `max`.
pub(crate) fn run_remote(
    host: &str,
    runner_id: Option<&str>,
    remote: &str,
    deadline: Duration,
    max: usize,
) -> Result<(bool, Vec<u8>, bool), String> {
    let (env, _) = resolve_ssh_env(runner_id, host)?;
    run_remote_in_env(&env, host, remote, deadline, max)
}

/// [`run_remote`] with an explicit [`SshEnv`] (for deterministic tests and callers
/// that already resolved the runner environment).
pub(crate) fn run_remote_in_env(
    env: &SshEnv,
    host: &str,
    remote: &str,
    deadline: Duration,
    max: usize,
) -> Result<(bool, Vec<u8>, bool), String> {
    let argv = batch_ssh_args(env, host, remote)?;
    let capped =
        runner_ssh::run_confined(env, &argv, None, deadline, max).map_err(|r| r.message)?;
    Ok((capped.run.status == 0, capped.run.stdout, capped.truncated))
}

/// The remote command that lists the files below `dir`, NUL-separated and
/// bounded: the ones Git knows or would add, or all of them outside Git. They are
/// named from `dir`, the folder the agent works from, and not from the top of a
/// repository above it.
pub(crate) fn remote_list_files_command(dir: &str) -> String {
    in_sh(&format!(
        r#"cd {} || exit 97; {REMOTE_PATH_PREFIX}; LC_ALL=C; export LC_ALL; if git rev-parse --show-toplevel >/dev/null 2>&1; then git --no-optional-locks ls-files --cached --others --exclude-standard -z 2>/dev/null || exit 96; else find . -maxdepth 6 -not -path '*/.*' -type f -print0 2>/dev/null | tr '\0' '\n' | sed 's|^\./||' | tr '\n' '\0'; fi"#,
        quoted_dir(dir)
    ))
}

/// The remote command that reads up to `max_bytes` of one file below `dir`, named
/// from there or by its absolute path. Refuses any path outside it or escaping via
/// symlink (exit 95), and non-regular files (exit 96).
pub(crate) fn remote_read_file_command(dir: &str, path: &str, max_bytes: usize) -> String {
    in_sh(&format!(
        r#"cd {} || exit 97; {REMOTE_PATH_PREFIX}; LC_ALL=C; export LC_ALL; top=$(pwd -P) || exit 97; p={}; case "$p" in /*) case "$p" in "$top"/*) p=${{p#"$top"/}} ;; *) exit 95 ;; esac ;; esac; cd "$top" || exit 97; d=$(cd -P -- "$(dirname -- "$p")" 2>/dev/null && pwd -P) || exit 96; case "$d/" in "$top"/*) ;; *) exit 95 ;; esac; [ -f "$p" ] && [ ! -L "$p" ] || exit 96; head -c {} -- "$p""#,
        quoted_dir(dir),
        quote(path),
        max_bytes.saturating_add(1)
    ))
}

/// Said of a file that is not below the folder of its thread.
const OUTSIDE_FOLDER: &str = "That file is not in this chat's folder on the host.";

/// Bounded remote file listing returned by `cmd_mavi_list_remote_files`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MaviRemoteFileList {
    pub files: Vec<String>,
    pub truncated: bool,
}

/// Bounded remote file preview returned by `cmd_mavi_read_remote_file`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MaviRemoteFilePreview {
    pub path: String,
    pub content: String,
    pub truncated: bool,
    pub binary: bool,
    pub bytes: usize,
}

/// Lists files in `dir` on `host` over multiplexed [`SshEnv`].
pub(crate) fn list_remote_files(
    host: &str,
    runner_id: Option<&str>,
    dir: &str,
) -> Result<MaviRemoteFileList, String> {
    let (env, _) = resolve_ssh_env(runner_id, host)?;
    list_remote_files_in_env(&env, host, dir)
}

/// [`list_remote_files`] with an explicit [`SshEnv`].
pub(crate) fn list_remote_files_in_env(
    env: &SshEnv,
    host: &str,
    dir: &str,
) -> Result<MaviRemoteFileList, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    let (ok, bytes, cut) = run_remote_in_env(
        env,
        host,
        &remote_list_files_command(dir),
        REMOTE_STATUS_DEADLINE,
        MAX_REMOTE_LIST_BYTES,
    )?;
    if !ok && bytes.is_empty() {
        return Err("Couldn't list files from the remote host.".into());
    }
    let mut files = Vec::new();
    let mut truncated = cut;
    for chunk in bytes.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let Ok(path) = std::str::from_utf8(chunk) else {
            continue;
        };
        let path = path.trim_start_matches("./");
        if path.is_empty() || !super::worktree::safe_relative(path) {
            continue;
        }
        if files.len() >= MAX_REMOTE_LIST_FILES {
            truncated = true;
            break;
        }
        files.push(path.to_owned());
    }
    files.sort();
    files.dedup();
    Ok(MaviRemoteFileList { files, truncated })
}

/// Reads a bounded preview of `path` inside `dir` on `host` over multiplexed [`SshEnv`].
pub(crate) fn read_remote_file(
    host: &str,
    runner_id: Option<&str>,
    dir: &str,
    path: &str,
) -> Result<MaviRemoteFilePreview, String> {
    let (env, _) = resolve_ssh_env(runner_id, host)?;
    read_remote_file_in_env(&env, host, dir, path)
}

/// [`read_remote_file`] with an explicit [`SshEnv`].
pub(crate) fn read_remote_file_in_env(
    env: &SshEnv,
    host: &str,
    dir: &str,
    path: &str,
) -> Result<MaviRemoteFilePreview, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    if !valid_remote_path(path) {
        return Err(OUTSIDE_FOLDER.into());
    }
    let argv = batch_ssh_args(
        env,
        host,
        &remote_read_file_command(dir, path, MAX_REMOTE_PREVIEW_BYTES),
    )?;
    let capped = runner_ssh::run_confined(
        env,
        &argv,
        None,
        REMOTE_STATUS_DEADLINE,
        MAX_REMOTE_PREVIEW_BYTES + 1,
    )
    .map_err(|r| r.message)?;
    match capped.run.status {
        0 => {}
        95 => return Err(OUTSIDE_FOLDER.into()),
        96 => return Err("That file could not be read as a regular file on the host.".into()),
        97 => return Err("That directory does not exist on the host.".into()),
        _ => return Err("Couldn't read that file from the host.".into()),
    }
    let truncated = capped.truncated || capped.run.stdout.len() > MAX_REMOTE_PREVIEW_BYTES;
    let slice = if capped.run.stdout.len() > MAX_REMOTE_PREVIEW_BYTES {
        &capped.run.stdout[..MAX_REMOTE_PREVIEW_BYTES]
    } else {
        &capped.run.stdout[..]
    };
    let binary = slice.contains(&0);
    let content = if binary {
        String::new()
    } else {
        crate::ledger::redact::vendor_text(&String::from_utf8_lossy(slice))
    };
    Ok(MaviRemoteFilePreview {
        path: path.to_owned(),
        content,
        truncated,
        binary,
        bytes: slice.len(),
    })
}

/// The exit code of an agent's script that did not get the Mac's sign-in.
pub(crate) const EXIT_NO_SIGNIN: i32 = 98;

/// How long an agent's script waits for its `claude` to say its version. Shorter
/// than [`SIGNIN_DEADLINE`], so the sign-in on its way is not given up meanwhile.
pub(crate) const CLAUDE_VERSION_WAIT_SECS: u32 = 10;

/// The piece of script that waits for the Mac's Claude sign-in on the named
/// pipe `pipe` and exports it, as a runner session's `start.sh` does
/// ([`crate::runner::launch`], [`crate::runner::mac_signin`]): the token is in no
/// command line and no regular file. It never waits for good. The pipe is opened
/// for reading and writing, which does not block, and a watchdog ends the wait
/// with an empty line after
/// [`MAC_SIGNIN_WAIT_SECS`](crate::runner::launch::MAC_SIGNIN_WAIT_SECS). Anything
/// shorter than a token, or anything at all once the Mac gave up
/// ([`abort_signin`]), ends the script with [`EXIT_NO_SIGNIN`], so a signed-out
/// agent is never started in its place.
///
/// Before the pipe is opened, `program`, as the script is about to run it, says
/// its version: the one the runner check recorded may be another `claude`, or an
/// earlier state of this one. Unless it is
/// [`MIN_SCRUB_CLAUDE`](crate::runner::launch::MIN_SCRUB_CLAUDE) or newer, the
/// token is dropped and the script ends with [`EXIT_NO_SIGNIN`]. A number the
/// shell cannot compare counts as older. The answer goes to a file, not a
/// substitution, which a program left behind could hold open for good.
fn signin_script(pipe: &str, program: &str) -> String {
    use crate::runner::launch::{MAC_SIGNIN_WAIT_SECS, MIN_SCRUB_CLAUDE, SUBPROCESS_ENV_SCRUB};
    let (major, minor, patch) = MIN_SCRUB_CLAUDE;
    // `exec` passes over a function of that name, as the start of the agent does.
    // On the way out one line is read and dropped, or waited for as long as the
    // version: a write cut off there would be told as a second, wrong reason. The
    // pipe is deleted while it is open, so no write is left waiting on it.
    let check = format!(
        r#"mavi_ver="$mavi_pipe.version"; ( umask 077; exec {program} --version </dev/null >"$mavi_ver" 2>/dev/null ) 2>/dev/null & mavi_ask=$! ; ( sleep {CLAUDE_VERSION_WAIT_SECS}; kill -KILL "$mavi_ask" ) </dev/null >/dev/null 2>&1 & mavi_dog=$! ; set -- ; wait "$mavi_ask" 2>/dev/null && set -- $(sed -n "s,^\([0-9][0-9]*\)[.]\([0-9][0-9]*\)[.]\([0-9][0-9]*\).*,\1 \2 \3,p" "$mavi_ver" 2>/dev/null); kill "$mavi_dog" 2>/dev/null; rm -f "$mavi_ver"; {{ [ "$#" -ge 3 ] && {{ [ "$1" -gt {major} ] || {{ [ "$1" -eq {major} ] && {{ [ "$2" -gt {minor} ] || {{ [ "$2" -eq {minor} ] && [ "$3" -ge {patch} ]; }}; }}; }}; }}; }} 2>/dev/null || {{ if [ "$#" -ge 3 ]; then mavi_ver="is $1.$2.$3"; else mavi_ver="did not say its version"; fi; echo "The Mac's sign-in needs Claude Code {major}.{minor}.{patch} or newer on this host: that is the first version that can keep it out of the commands the agent runs, and the one that would start $mavi_ver. The agent was not started. Update Claude Code there, or turn the Mac's sign-in off for this host." >&2; [ -p "$mavi_pipe" ] && exec 3<>"$mavi_pipe" && {{ ( sleep {CLAUDE_VERSION_WAIT_SECS}; echo >&3 ) </dev/null >/dev/null 2>&1 & mavi_dog=$! ; IFS= read -r mavi_ver <&3; mavi_ver=; kill "$mavi_dog" 2>/dev/null; }}; rm -f "$mavi_pipe" "$mavi_pipe.abort"; exit {EXIT_NO_SIGNIN}; }}; "#,
        program = quote(program),
    );
    // The watchdog holds none of the connection's streams, or ssh would wait
    // for its `sleep` after the agent ended. A space follows each `!` for csh
    // ([`AGENT_RECORDS`]).
    format!(
        r#"mavi_pipe={pipe}; mavi_none() {{ rm -f "$mavi_pipe" "$mavi_pipe.abort"; echo "The Mac's sign-in did not reach this host, so the agent was not started." >&2; exit {EXIT_NO_SIGNIN}; }}; unset {env}; {check}[ -p "$mavi_pipe" ] && exec 3<>"$mavi_pipe" || mavi_none; ( sleep {MAC_SIGNIN_WAIT_SECS}; echo >&3 ) </dev/null >/dev/null 2>&1 & mavi_dog=$! ; IFS= read -r {env} <&3 || unset {env}; kill "$mavi_dog" 2>/dev/null; exec 3>&-; if [ -e "$mavi_pipe.abort" ] || [ "${{#{env}}}" -lt {floor} ]; then unset {env}; mavi_none; fi; rm -f "$mavi_pipe"; {SUBPROCESS_ENV_SCRUB}=1; export {SUBPROCESS_ENV_SCRUB} {env}; "#,
        pipe = quote(pipe),
        env = crate::runner::mac_signin::TOKEN_ENV,
        floor = crate::harness::claude_key::MIN_TOKEN_LEN,
    )
}

/// How long handing the sign-in over may take. Shorter than the script waits.
const SIGNIN_DEADLINE: Duration = Duration::from_secs(20);

/// Makes the private named pipe an agent's script reads the Mac's sign-in from,
/// in the host's `~/.waylode-mavi`, and answers its path there. Pipes an earlier
/// start left behind are removed.
pub(crate) fn make_signin_pipe(env: &SshEnv, host: &str) -> Result<String, String> {
    let script = in_sh(&format!(
        r#"umask 077; d="$HOME/.waylode-mavi"; mkdir -p "$d" && chmod 700 "$d" || exit 1; find "$d" -name "token-*" -mmin +10 -exec rm -f {{}} + 2>/dev/null; p="$d/token-{}.fifo"; mkfifo "$p" && printf 'MAVI_PIPE %s\n' "$p""#,
        new_uuid()?
    ));
    let (ok, printed, _) = run_remote_in_env(env, host, &script, PROBE_DEADLINE, MAX_PROBE_OUTPUT)?;
    let printed = String::from_utf8_lossy(&printed);
    printed
        .lines()
        .filter_map(|line| line.strip_prefix("MAVI_PIPE "))
        .next_back()
        .filter(|path| ok && path.starts_with('/') && valid_remote_dir(path))
        .map(str::to_owned)
        .ok_or_else(|| "The host could not take the Mac's sign-in.".to_owned())
}

/// Writes `token` to the agent waiting at `pipe`. The token travels on stdin;
/// the command line is a constant but for the pipe's name. When it does not get
/// there the agent is told to stop waiting ([`abort_signin`]).
pub(crate) fn deliver_signin(
    env: &SshEnv,
    host: &str,
    pipe: &str,
    token: &crate::runner::mac_signin::Token,
) -> Result<(), String> {
    // Room for the newline, so the push never leaves an unwiped copy behind.
    let mut line = zeroize::Zeroizing::new(Vec::with_capacity(token.expose().len() + 1));
    line.extend_from_slice(token.expose().as_bytes());
    line.push(b'\n');
    let remote = in_sh(&format!(r#"p={}; [ -p "$p" ] && cat >"$p""#, quote(pipe)));
    let sent = batch_ssh_args(env, host, &remote).and_then(|argv| {
        runner_ssh::run_confined(
            env,
            &argv,
            Some(&line[..]),
            SIGNIN_DEADLINE,
            MAX_PROBE_OUTPUT,
        )
        .and_then(|capped| {
            capped
                .run
                .check("Handing over the Mac's sign-in")
                .map(|_| ())
        })
        .map_err(|r| r.message)
    });
    if sent.is_err() {
        abort_signin(env, host, pipe);
    }
    sent
}

/// Tells the agent waiting at `pipe` that no sign-in is coming. The mark is left
/// first, so half a token already in the pipe is not taken for a whole one. An
/// agent that has not started waiting finds no pipe, and one this cannot reach
/// stops by itself.
fn abort_signin(env: &SshEnv, host: &str, pipe: &str) {
    let remote = in_sh(&format!(
        r#"p={}; [ -p "$p" ] || exit 0; : >"$p.abort"; exec 3<>"$p"; echo >&3; rm -f "$p""#,
        quote(pipe)
    ));
    if let Err(why) = run_remote_in_env(env, host, &remote, SIGNIN_DEADLINE, MAX_PROBE_OUTPUT) {
        log::warn!(target: "mavi", "the host was not told that no sign-in is coming: {why}");
    }
}

/// Where `dir` is on `host`, as the absolute path a shell there resolves it to,
/// once `agent` was found on the `PATH` an agent gets. Codex and ACP are told
/// their directory in a message, which no shell expands: a `~/repo` sent as it
/// was typed would name a folder called `~`.
pub(crate) fn resolve_agent_dir(
    env: &SshEnv,
    host: &str,
    dir: &str,
    agent: &AgentProgram,
) -> Result<String, String> {
    let script = in_sh(&format!(
        r#"cd {} 2>/dev/null || exit 97; {REMOTE_PATH_PREFIX}; command -v {} >/dev/null 2>&1 || exit 94; printf 'MAVI_DIR %s\n' "$(pwd -P)""#,
        quoted_dir(dir),
        quote(&agent.program)
    ));
    let argv = batch_ssh_args(env, host, &script)?;
    let run = runner_ssh::run_confined(env, &argv, None, PROBE_DEADLINE, MAX_PROBE_OUTPUT)
        .map_err(|r| r.message)?
        .run;
    match run.status {
        0 => {}
        94 => return Err(agent_missing(&agent.label)),
        97 => return Err("That directory does not exist on the host.".into()),
        255 => return Err(classify_in_env(env, Some(255), "", &run.stderr, &agent.label).1),
        _ => return Err("The host could not say where that directory is.".into()),
    }
    String::from_utf8_lossy(&run.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("MAVI_DIR "))
        .next_back()
        .filter(|path| path.starts_with('/') && valid_remote_dir(path))
        .map(str::to_owned)
        .ok_or_else(|| "The host could not say where that directory is.".to_owned())
}

/// How long a remote fingerprint may take: a connection, then `git status`.
const REMOTE_STATUS_DEADLINE: Duration = Duration::from_secs(20);

/// The POSIX script [`remote_fingerprint`] runs: [`PROBE_SCRIPT_MARK_REPO`]
/// alone when `dir` is not in a Git repository, else
/// [`remote_fingerprint_script`]'s output. It reads the profile and the
/// user-local install directories first, as the probe does, so it finds the
/// same `git` the probe found. Only Git's own "not a git repository" answer
/// (read in the C locale) means no repository: a missing `git` exits 94 and any
/// other refusal (an unsafe owner, a broken repository) exits 96, so a check
/// that could not run is never reported as a directory outside Git.
pub(crate) fn remote_fingerprint_or_no_repo_script(dir: &str) -> String {
    format!(
        r#"cd {} 2>/dev/null || exit 97; {REMOTE_PATH_PREFIX}; LC_ALL=C; export LC_ALL; command -v git >/dev/null 2>&1 || exit 94; if ! e=$(git rev-parse --git-dir 2>&1 >/dev/null); then case "$e" in *"not a git repository"*|*"Not a git repository"*) printf {PROBE_SCRIPT_MARK_REPO}; exit 0 ;; *) exit 96 ;; esac; fi; {}"#,
        quoted_dir(dir),
        remote_fingerprint_script(dir)
    )
}

/// The fingerprint of the worktree at `dir` on `host`, read over ssh. `None`
/// when the directory is not in a Git repository: a remote thread may run
/// there, without change tracking, as the probe says.
pub(crate) fn remote_fingerprint(
    host: &str,
    runner_id: Option<&str>,
    dir: &str,
) -> Result<Option<super::worktree::Fingerprint>, String> {
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    let (ok, bytes, cut) = run_remote(
        host,
        runner_id,
        &in_sh(&remote_fingerprint_or_no_repo_script(dir)),
        REMOTE_STATUS_DEADLINE,
        super::worktree::MAX_REMOTE_STATUS_BYTES,
    )?;
    parse_remote_fingerprint_answer(ok, &bytes, cut)
}

/// What [`remote_fingerprint`]'s script printed, as its answer: paths
/// absolute on the host. Pure.
pub(crate) fn parse_remote_fingerprint_answer(
    ok: bool,
    bytes: &[u8],
    cut: bool,
) -> Result<Option<super::worktree::Fingerprint>, String> {
    if !ok {
        return Err("Couldn't read the worktree's state from the host.".into());
    }
    if bytes == PROBE_SCRIPT_MARK_REPO.as_bytes() {
        return Ok(None);
    }
    let (top, print) = super::worktree::parse_remote_fingerprint(bytes, cut)?;
    // Keyed by the absolute path on the host: the agent's edit tools name
    // files that way, and the page, holding no remote root, matches the two
    // by string, so an edited file is one change, not an edit and an "Other".
    let top = top.trim_end_matches('/');
    Ok(Some(super::worktree::Fingerprint {
        paths: print
            .paths
            .into_iter()
            .map(|(path, state)| (format!("{top}/{path}"), state))
            .collect(),
        partial: print.partial,
    }))
}

/// The largest file copied to a host as an attachment.
const MAX_UPLOAD_BYTES: u64 = 20 * 1024 * 1024;
/// The most copied to a host for one message.
const MAX_UPLOAD_TURN_BYTES: u64 = 50 * 1024 * 1024;
/// How long copying one file may take, connection included.
const UPLOAD_DEADLINE: Duration = Duration::from_secs(120);
const UPLOAD_DIR_PREFIX: &str = "mavi-attachments.";
/// Marks the line that names the upload directory, since a login shell may
/// print lines of its own first.
const UPLOAD_DIR_MARK: &str = "MAVI_UPLOAD_DIR ";

/// The directory on the host that holds what one thread attached. `mktemp`
/// makes it, so no other account on that machine can have prepared it or read
/// what is in it.
#[derive(Debug, Default)]
pub(crate) struct Uploads {
    dir: Option<String>,
    /// How many files were copied, for a name none of them shares.
    files: u64,
    /// The thread has ended: nothing more is copied for it.
    closed: bool,
}

/// `name` as a plain file name: ASCII letters, digits, `.`, `_` and `-`, at
/// most 100 bytes, never starting with a dot or a dash.
fn upload_name(name: &str) -> String {
    let safe: String = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c,
            '.' | '_' | '-' => c,
            _ => '_',
        })
        .collect();
    let safe = safe.trim_start_matches(['.', '-']);
    // The end is kept: it holds the extension.
    let from = safe.char_indices().rev().nth(99).map_or(0, |(at, _)| at);
    let safe = &safe[from..];
    if safe.is_empty() {
        "attachment".into()
    } else {
        safe.into()
    }
}

/// Whether `dir`, as the host printed it, is an upload directory [`Uploads`]
/// may name to the agent and remove.
fn valid_upload_dir(dir: &str) -> bool {
    let last = dir.rsplit('/').next().unwrap_or_default();
    dir.starts_with('/')
        && valid_remote_dir(dir)
        && !dir.chars().any(char::is_control)
        && dir.split('/').all(|part| part != "..")
        && last
            .strip_prefix(UPLOAD_DIR_PREFIX)
            .is_some_and(|rest| !rest.is_empty())
}

/// The POSIX script that writes its input to `name` in the upload directory
/// and prints that directory. `dir` is used when it is still there and this
/// account's own; otherwise a new one is made, readable by this account only.
/// A link that drops ends the input early, and nobody is left to hear which
/// directory that was, so anything but `size` bytes is removed again here.
fn upload_script(dir: Option<&str>, name: &str, size: usize) -> String {
    format!(
        r#"umask 077; new=; d={}; if [ -z "$d" ] || [ -L "$d" ] || [ ! -d "$d" ] || [ ! -O "$d" ]; then d=$(mktemp -d "${{TMPDIR:-/tmp}}/{UPLOAD_DIR_PREFIX}XXXXXXXXXX") && d=$(cd "$d" && pwd -P) || exit 94; new=1; fi; f="$d"/{}; cat >"$f" && [ "$(($(wc -c <"$f")))" -eq {size} ] || {{ rm -f -- "$f"; [ -z "$new" ] || rm -rf -- "$d"; exit 95; }}; printf '{UPLOAD_DIR_MARK}%s\n' "$d""#,
        quote(dir.unwrap_or_default()),
        quote(name)
    )
}

/// The POSIX script that removes an upload directory this account owns.
fn remove_uploads_script(dir: &str) -> String {
    format!(
        r#"d={}; [ ! -L "$d" ] && [ -d "$d" ] && [ -O "$d" ] && {{ rm -rf -- "$d" || exit 1; }}; exit 0"#,
        quote(dir)
    )
}

/// The upload directory [`upload_script`] printed.
fn parse_upload_dir(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(UPLOAD_DIR_MARK))
        .filter(|dir| valid_upload_dir(dir))
        .map(str::to_owned)
}

/// The content of the file at `path`, or why it is not copied. `left` is what
/// the message may still copy.
fn read_for_upload(path: Option<&str>, left: u64) -> Result<Vec<u8>, &'static str> {
    const UNREADABLE: &str = "File not found or unreadable.";
    const TOO_LARGE: &str = "Not copied to the host: the file is larger than 20 MiB.";
    let path = path.ok_or(UNREADABLE)?;
    let meta = std::fs::metadata(path).map_err(|_| UNREADABLE)?;
    if meta.is_dir() {
        return Err("Not copied to the host: folders are not copied, only files.");
    }
    if !meta.is_file() {
        return Err(UNREADABLE);
    }
    if meta.len() > MAX_UPLOAD_BYTES {
        return Err(TOO_LARGE);
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(MAX_UPLOAD_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| UNREADABLE)?;
    let size = bytes.len() as u64;
    if size > MAX_UPLOAD_BYTES {
        return Err(TOO_LARGE);
    }
    if size > left {
        return Err("Not copied to the host: a message copies at most 50 MiB.");
    }
    Ok(bytes)
}

impl Uploads {
    /// Copies one attachment to `host`. `sent` counts what the message has
    /// copied so far. A file that cannot be copied is named with the reason; a
    /// host that cannot be reached or written to is an error.
    pub(crate) fn copy(
        &mut self,
        host: &str,
        runner_id: Option<&str>,
        path: Option<&str>,
        name: &str,
        sent: &mut u64,
    ) -> Result<super::wire::HostFile, String> {
        use super::wire::HostFile;
        self.copy_with(path, name, sent, |script, bytes| {
            write_remote(host, runner_id, &in_sh(script), bytes)
                .map_err(|why| format!("Couldn't copy {name} to {host}: {why}"))
        })
        .map(|copied| match copied {
            Ok(path) => HostFile::At(path),
            Err(why) => HostFile::NotCopied(why.into()),
        })
    }

    /// [`Uploads::copy`] with `run` in place of ssh: it runs a script with
    /// input and answers what it printed.
    fn copy_with(
        &mut self,
        path: Option<&str>,
        name: &str,
        sent: &mut u64,
        run: impl FnOnce(&str, &[u8]) -> Result<String, String>,
    ) -> Result<Result<String, &'static str>, String> {
        if self.closed {
            return Err("The agent has ended. Start or resume the thread.".into());
        }
        let bytes = match read_for_upload(path, MAX_UPLOAD_TURN_BYTES.saturating_sub(*sent)) {
            Ok(bytes) => bytes,
            Err(why) => return Ok(Err(why)),
        };
        self.files += 1;
        let file = format!("{}-{}", self.files, upload_name(name));
        let printed = run(
            &upload_script(self.dir.as_deref(), &file, bytes.len()),
            &bytes,
        )?;
        let dir = parse_upload_dir(&printed).ok_or_else(|| {
            format!("Couldn't copy {name}: the host did not say where it put it.")
        })?;
        *sent += bytes.len() as u64;
        let path = format!("{}/{file}", dir.trim_end_matches('/'));
        self.dir = Some(dir);
        Ok(Ok(path))
    }

    /// [`Uploads::close`] when there is no directory to remove; `false`, and
    /// nothing closed, when there is one.
    pub(crate) fn close_if_unused(&mut self) -> bool {
        self.closed |= self.dir.is_none();
        self.dir.is_none()
    }

    /// The directory on the host, while there is one to remove.
    pub(crate) fn dir(&self) -> Option<&str> {
        self.dir.as_deref()
    }

    /// Nothing more is copied. Answers the directory to remove, once.
    pub(crate) fn close(&mut self) -> Option<String> {
        self.closed = true;
        self.dir.take()
    }
}

/// Removes an upload directory from `host`, as far as it can be reached.
pub(crate) fn remove_uploads(host: &str, runner_id: Option<&str>, dir: &str) -> Result<(), String> {
    let script = in_sh(&remove_uploads_script(dir));
    match run_remote(host, runner_id, &script, PROBE_DEADLINE, 4096)? {
        (true, _, _) => Ok(()),
        (false, _, _) => Err("the host did not remove them".into()),
    }
}

/// Runs `remote` on `host` as [`run_remote`] does, with `input` on its stdin,
/// and answers what it printed, or in one sentence why it failed.
fn write_remote(
    host: &str,
    runner_id: Option<&str>,
    remote: &str,
    input: &[u8],
) -> Result<String, String> {
    let (env, _) = resolve_ssh_env(runner_id, host)?;
    let argv = batch_ssh_args(&env, host, remote)?;
    let run = runner_ssh::run_confined(&env, &argv, Some(input), UPLOAD_DEADLINE, MAX_PROBE_OUTPUT)
        .map_err(|r| r.message)?
        .run;
    if run.status == 0 {
        return Ok(String::from_utf8_lossy(&run.stdout).into_owned());
    }
    if run.status == 255 {
        return Err(classify_in_env(&env, Some(255), "", &run.stderr, "the agent").1);
    }
    let first = run.stderr.lines().find(|l| !l.trim().is_empty());
    Err(first
        .unwrap_or("the host refused it.")
        .chars()
        .take(300)
        .collect())
}

/// The full ssh argument list for running a dedicated long-lived stream `remote`
/// on `host`, delegated to [`runner_ssh::stream_argv`] with the system `SshEnv`.
#[cfg(test)]
pub(crate) fn ssh_args(host: &str, remote: &str) -> Vec<String> {
    let (env, _) = SshEnv::system();
    runner_ssh::stream_argv(&env, host, remote).unwrap_or_default()
}

/// The concrete hosts in the person's `~/.ssh/config` and the files it
/// `Include`s, or none when it is absent.
pub(crate) fn list_hosts() -> Vec<String> {
    list_hosts_in(None)
}

/// [`list_hosts`] for the home directory `home`, or the person's own when it is
/// `None`. The transport's parser reads the config, so its caps on files,
/// depth and size hold here too, and every host passes [`valid_host`]: it
/// applies the same rules.
fn list_hosts_in(home: Option<&Path>) -> Vec<String> {
    crate::runner::transport::config_parse::list_user_ssh_hosts(home)
}

/// What a probe of a host and directory found.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaviProbeKind {
    Ok,
    AuthFailed,
    HostKey,
    Unreachable,
    NoSuchDir,
    AgentMissing,
    NotARepo,
    Timeout,
    SshMissing,
    Failed,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MaviProbe {
    pub kind: MaviProbeKind,
    /// One sentence the page shows, saying what to do.
    pub message: String,
    /// The repository root on the host, when the directory is in one.
    pub root: Option<String>,
    pub millis: u64,
}

const PROBE_SCRIPT_MARK_DIR: &str = "MAVI_NO_DIR";
const PROBE_SCRIPT_MARK_AGENT: &str = "MAVI_AGENT_OK";
const PROBE_SCRIPT_MARK_REPO: &str = "MAVI_NOT_REPO";

fn probe_script_for(dir: &str, program: &str) -> String {
    in_sh(&format!(
        "cd {} 2>/dev/null || {{ echo {PROBE_SCRIPT_MARK_DIR}; exit 0; }}; {REMOTE_PATH_PREFIX}; \
         command -v {} >/dev/null 2>&1 && echo {PROBE_SCRIPT_MARK_AGENT}; \
         git rev-parse --show-toplevel 2>/dev/null || echo {PROBE_SCRIPT_MARK_REPO}",
        quoted_dir(dir),
        quote(program)
    ))
}

/// Where the key ssh refused is on file (`<file>:<line>`), when ssh names it.
fn offending_entry(stderr: &str) -> Option<&str> {
    stderr
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("Offending "))
        .find_map(|l| l.split_once(" key in "))
        .map(|(_, at)| at)
}

/// What to do about a host key that is not the accepted one. It names the
/// `known_hosts` line ssh did, because an alias or a port can file the key under
/// another name than the one typed here.
fn changed_key_message(stderr: &str) -> String {
    let entry = offending_entry(stderr)
        .map(|at| at.chars().take(300).collect::<String>())
        .unwrap_or_else(|| "in known_hosts".to_owned());
    format!(
        "The host key is not the one you accepted before. The host may have been reinstalled, or someone may be intercepting the connection. Verify the new fingerprint with its administrator before removing anything. Then remove the old entry ({entry}) and connect once from a terminal."
    )
}

/// What to say when the host has no `agent`.
fn agent_missing(agent: &str) -> String {
    format!("{agent} is not installed on the host, or not on its PATH.")
}

/// Turns what ssh printed into a typed answer about `agent`, as the person knows
/// it. Pure, so every branch is tested.
pub(crate) fn classify_probe(
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
    agent: &str,
) -> (MaviProbeKind, String, Option<String>) {
    let err = stderr.to_ascii_lowercase();
    if exit == Some(255) || exit.is_none() && !err.is_empty() {
        // Asked first: ssh ends a changed key with the unknown-key line too.
        if err.contains("remote host identification has changed") {
            return (MaviProbeKind::HostKey, changed_key_message(stderr), None);
        }
        if err.contains("host key verification failed") {
            return (
                MaviProbeKind::HostKey,
                "The host key is unknown. Connect once from a terminal to confirm it.".into(),
                None,
            );
        }
        if err.contains("permission denied") || err.contains("too many authentication failures") {
            return (
                MaviProbeKind::AuthFailed,
                signin_refused(platform_supported()),
                None,
            );
        }
        if [
            "could not resolve",
            "connection refused",
            "timed out",
            "no route to host",
            "network is unreachable",
            "connection closed",
        ]
        .iter()
        .any(|needle| err.contains(needle))
        {
            return (
                MaviProbeKind::Unreachable,
                "The host did not answer. Check the name and your network.".into(),
                None,
            );
        }
        let first = stderr
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("ssh failed.");
        return (
            MaviProbeKind::Failed,
            first.chars().take(300).collect(),
            None,
        );
    }
    if stdout.contains(PROBE_SCRIPT_MARK_DIR) {
        return (
            MaviProbeKind::NoSuchDir,
            "That directory does not exist on the host.".into(),
            None,
        );
    }
    // The script exits 0 whenever it runs to its end, so what is missing from
    // its answer means nothing unless it did: a forced command or an account
    // without a shell prints its own words and never checks anything.
    if exit != Some(0) {
        let code = exit.map_or_else(|| "stopped".to_owned(), |code| format!("exit {code}"));
        let said = [stderr, stdout]
            .iter()
            .find_map(|text| text.lines().map(str::trim).find(|l| !l.is_empty()))
            .map(|line| format!(": {}", line.chars().take(300).collect::<String>()))
            .unwrap_or_else(|| ".".to_owned());
        return (
            MaviProbeKind::Failed,
            format!("The host accepted the sign-in but the check did not finish ({code}){said}"),
            None,
        );
    }
    if !stdout.contains(PROBE_SCRIPT_MARK_AGENT) {
        return (MaviProbeKind::AgentMissing, agent_missing(agent), None);
    }
    if stdout.contains(PROBE_SCRIPT_MARK_REPO) {
        return (
            MaviProbeKind::NotARepo,
            "The directory is not in a Git repository. Manvi can still run there, without change tracking.".into(),
            None,
        );
    }
    let root = stdout
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with('/'))
        .map(str::to_owned);
    (MaviProbeKind::Ok, "Ready.".into(), root)
}

/// What to do about a host that lets nobody in without a prompt. The sign-in
/// under Runners is named only where this OS has runners. One is named by an ssh
/// config alias, so `user@host` cannot be saved as one.
fn signin_refused(runners: bool) -> String {
    let mut said =
        "ssh could not sign in without a prompt. Add your key to ssh-agent or ~/.ssh/config."
            .to_owned();
    if runners {
        said.push_str(" If the host asks for a password or a second factor, save it under Runners by its alias in ~/.ssh/config (not as user@host), then choose Sign in there.");
    }
    said
}

/// What to do about a key other than the one a saved runner was pinned to. That
/// pin is Waylode's own file: connecting from a terminal does not change it.
const PINNED_KEY_REFUSED: &str = "The host key is not the one saved for this runner. The host may have been reinstalled, or someone may be intercepting the connection. Verify the new fingerprint with its administrator. Then remove the runner under Runners and add it again.";

/// [`PINNED_KEY_REFUSED`] for a Cloud VM Waylode made, which Runners does not
/// remove: its only way out is Teardown, which destroys the VM.
const CLOUD_VM_KEY_REFUSED: &str = "The host key is not the one saved for this Cloud VM. Someone may be intercepting the connection. Check the VM with your cloud provider before you go on. Its saved key cannot be replaced: Teardown under Runners destroys the VM and the work on it, and a new VM gets a key of its own.";

/// Whether the key ssh refused was checked against the runner's own pin in
/// `known_hosts`. A jump host's key is not: ssh checks it against the person's
/// own files, and names that file for a changed key. For an unknown one it only
/// loses the connection the jump host was to carry, which has no peer address.
fn is_pinned_key(known_hosts: &Path, stderr: &str) -> bool {
    match offending_entry(stderr) {
        Some(at) => at
            .rsplit_once(':')
            .is_some_and(|(file, _)| Path::new(file) == known_hosts),
        None => !stderr.contains("Connection closed by UNKNOWN port"),
    }
}

/// [`classify_probe`] for what ssh answered through `env`, which knows whether
/// the host key was checked against a saved runner's pin. Only a Cloud VM has an
/// ssh config of Waylode's own.
fn classify_in_env(
    env: &SshEnv,
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
    agent: &str,
) -> (MaviProbeKind, String, Option<String>) {
    let (kind, message, root) = classify_probe(exit, stdout, stderr, agent);
    let pinned = env.known_hosts_file.as_deref();
    if kind == MaviProbeKind::HostKey && pinned.is_some_and(|file| is_pinned_key(file, stderr)) {
        let said = if env.config_file.is_some() {
            CLOUD_VM_KEY_REFUSED
        } else {
            PINNED_KEY_REFUSED
        };
        return (kind, said.into(), root);
    }
    (kind, message, root)
}

/// The program a thread starts on a host, and what the person calls it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentProgram {
    pub program: String,
    pub label: String,
}

impl AgentProgram {
    /// The one `backend` starts there: for a custom agent, the program of the
    /// saved launcher `launcher_id`.
    pub(crate) fn of(
        backend: super::session::MaviBackend,
        launcher_id: Option<&str>,
    ) -> Result<Self, String> {
        use super::session::MaviBackend;
        let named = |program: &str, label: &str| Self {
            program: program.into(),
            label: label.into(),
        };
        match backend {
            MaviBackend::Claude => Ok(named("claude", "Claude Code")),
            MaviBackend::Codex => Ok(named("codex", "Codex")),
            MaviBackend::Acp => {
                let profile = super::acp_profile(launcher_id)?;
                Ok(named(&profile.binary, &profile.label))
            }
            MaviBackend::Manvi => {
                Err("A Manvi-run thread runs only in a folder on this computer.".into())
            }
        }
    }
}

/// Asks the host whether `agent` can run in `dir`, within [`PROBE_DEADLINE`],
/// through [`RunnerService`]'s multiplexed [`SshEnv`].
pub(crate) fn probe(
    host: &str,
    dir: &str,
    runner_id: Option<&str>,
    agent: Result<AgentProgram, String>,
) -> MaviProbe {
    let started = Instant::now();
    let resolved = agent.and_then(|agent| Ok((agent, resolve_ssh_env(runner_id, host)?.0)));
    match resolved {
        Ok((agent, env)) => probe_in_env(&env, host, dir, &agent),
        Err(message) => MaviProbe {
            kind: MaviProbeKind::Failed,
            message,
            root: None,
            millis: started.elapsed().as_millis() as u64,
        },
    }
}

/// [`probe`] with an explicit [`SshEnv`] (for deterministic tests).
pub(crate) fn probe_in_env(env: &SshEnv, host: &str, dir: &str, agent: &AgentProgram) -> MaviProbe {
    let started = Instant::now();
    let done = |kind, message: String, root| MaviProbe {
        kind,
        message,
        root,
        millis: started.elapsed().as_millis() as u64,
    };
    if !valid_host(host) {
        return done(
            MaviProbeKind::Failed,
            "That is not a host name ssh accepts here.".into(),
            None,
        );
    }
    if !valid_remote_dir(dir) {
        return done(
            MaviProbeKind::Failed,
            "Give the directory as an absolute or ~/ path.".into(),
            None,
        );
    }
    if !env.available() {
        return done(
            MaviProbeKind::SshMissing,
            "ssh is not installed on this computer.".into(),
            None,
        );
    }
    let argv = match batch_ssh_args(env, host, &probe_script_for(dir, &agent.program)) {
        Ok(argv) => argv,
        Err(msg) => return done(MaviProbeKind::Failed, msg, None),
    };
    let run = match runner_ssh::run_confined(env, &argv, None, PROBE_DEADLINE, MAX_PROBE_OUTPUT) {
        Ok(capped) => capped.run,
        Err(refusal) => {
            if runner_ssh::timed_out(&refusal) {
                return done(
                    MaviProbeKind::Timeout,
                    "The host took too long to answer.".into(),
                    None,
                );
            }
            return done(MaviProbeKind::Failed, refusal.message, None);
        }
    };
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let code = (run.status >= 0).then_some(run.status);
    let (kind, message, root) = classify_in_env(env, code, &stdout, &run.stderr, &agent.label);
    done(kind, message, root)
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the local `sh -c` round trips use these, and they run on Unix.
    #[cfg(unix)]
    use crate::procguard::LockedSpawn;
    #[cfg(unix)]
    use std::process::Command;

    const AGENT: RemoteAgent<'static> = RemoteAgent {
        conversation: "0d235a3d-03cf-44a9-ad04-effb59321456",
        continues: None,
        owner: "11111111-1111-4111-8111-111111111111",
    };

    /// What a login shell reads of the script is the script, whatever a file is
    /// called: fish takes a backslash inside single quotes for an escape, and csh a
    /// `!` for history.
    #[test]
    fn no_file_name_ends_the_quotes_a_login_shell_reads() {
        for name in [
            "it's (touch owned) #.md",
            "a\\'; touch owned; '",
            "ends in \\",
            "\\\\n",
            "x!#; touch owned; !!",
            "it's!'$(id)`id`",
        ] {
            let script = format!("printf '%s' {}; [ ! -L /none ]", quote(name));
            let command = in_sh(&script);
            let mut read = String::new();
            let mut quoted = false;
            let mut chars = command.strip_prefix("exec sh -c ").unwrap().chars();
            while let Some(c) = chars.next() {
                match c {
                    '\'' => quoted = !quoted,
                    '\\' => {
                        assert!(!quoted, "a backslash inside quotes: {command}");
                        read.extend(chars.next());
                    }
                    '!' => {
                        let next = chars.clone().next();
                        assert!(matches!(next, Some(' ' | '=')), "history: {command}");
                        read.push(c);
                    }
                    _ => {
                        assert!(quoted, "{c} outside quotes: {command}");
                        read.push(c);
                    }
                }
            }
            assert!(!quoted && read == script, "{read}");
            // By the shells that are here.
            #[cfg(unix)]
            for shell in ["sh", "dash", "bash", "zsh", "fish", "tcsh"] {
                let ran = Command::new(shell).args(["-c", &command]).output_locked();
                if let Ok(out) = ran {
                    assert_eq!(String::from_utf8_lossy(&out.stdout), name, "{shell}");
                }
            }
        }
    }

    #[test]
    fn host_names_cannot_smuggle_options() {
        for ok in ["devbox", "me@devbox.lan", "build-01", "10.0.0.4", "a_b"] {
            assert!(valid_host(ok), "{ok}");
        }
        for bad in [
            "",
            "-oProxyCommand=touch /tmp/x",
            "a b",
            "a;b",
            "a@b@c",
            "@a",
            "a@",
            "$(x)",
            "a/b",
            "host:22",
        ] {
            assert!(!valid_host(bad), "{bad}");
        }
    }

    #[test]
    fn remote_directories_are_absolute_or_home_relative() {
        assert!(valid_remote_dir("/srv/app"));
        assert!(valid_remote_dir("~"));
        assert!(valid_remote_dir("~/code/app"));
        assert!(!valid_remote_dir("code/app"));
        assert!(!valid_remote_dir("/a\nrm -rf ~"));
        assert!(!valid_remote_dir("~user/x"));
    }

    #[test]
    fn the_remote_command_quotes_every_argument() {
        let script = remote_script("~/my 'app'", "", "claude", &["-p".into(), "it's".into()]);
        assert!(
            script.starts_with(r"cd ~/'my '\''app'\''' || exit 97;"),
            "{script}"
        );
        assert!(
            script.ends_with(r"exec 'claude' '-p' 'it'\''s'"),
            "{script}"
        );
        assert!(remote_script("/srv/$(x)", "", "claude", &[]).starts_with("cd '/srv/$(x)' ||"));
        // What the login shell sees is one quoted argument to `sh -c`.
        let cmd = remote_agent_command("/srv/app", "claude", &[], &AGENT, None, true);
        assert!(
            cmd.starts_with("exec sh -c '") && cmd.ends_with('\''),
            "{cmd}"
        );
        // And `sh` itself round-trips it: the script runs, not its quotes.
        // A remote host is always a POSIX shell; locally that check needs one,
        // so it runs where `sh` is the system shell.
        #[cfg(unix)]
        {
            let out = Command::new("sh")
                .args(["-c", &in_sh("printf '%s' \"it's ok\"")])
                .output_locked()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), "it's ok");
        }
    }

    /// What ssh hands the remote login shell, run by a local shell: the
    /// directory with spaces and quotes is entered, and every argument
    /// reaches the program intact, one per argv slot.
    #[cfg(unix)]
    #[test]
    fn the_remote_command_runs_in_a_shell_with_every_argument_intact() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("it's a $(dir)");
        std::fs::create_dir(&dir).unwrap();
        let program = base.path().join("fake-agent");
        std::fs::write(
            &program,
            "#!/bin/sh\npwd\nfor a in \"$@\"; do printf '[%s]\\n' \"$a\"; done\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let args = vec![
            "--flag".to_string(),
            "a b".to_string(),
            "it's".to_string(),
            "$HOME".to_string(),
            "".to_string(),
        ];
        let command = remote_agent_command(
            dir.to_str().unwrap(),
            program.to_str().unwrap(),
            &args,
            &AGENT,
            None,
            false,
        );
        let out = Command::new("sh")
            .args(["-c", &command])
            .env("HOME", base.path())
            .output_locked()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let mut lines = text.lines();
        assert_eq!(
            std::fs::canonicalize(lines.next().unwrap()).unwrap(),
            std::fs::canonicalize(&dir).unwrap()
        );
        assert_eq!(
            lines.collect::<Vec<_>>(),
            vec!["[--flag]", "[a b]", "[it's]", "[$HOME]", "[]"]
        );
        // A directory that is not there stops before the program runs.
        let missing = remote_agent_command(
            "/nonexistent/mavi",
            program.to_str().unwrap(),
            &[],
            &AGENT,
            None,
            true,
        );
        let out = Command::new("sh")
            .args(["-c", &missing])
            .output_locked()
            .unwrap();
        assert_eq!(out.status.code(), Some(97));
        assert!(out.stdout.is_empty());
    }

    /// A csh or tcsh login shell reads the quoted script before `sh` does: a
    /// newline ends its quote, and a `!` before anything but these is history.
    #[test]
    fn the_agent_scripts_survive_a_csh_login_shell() {
        for command in [
            remote_agent_command("/srv/app", "claude", &[], &AGENT, None, true),
            remote_agent_command("/srv/app", "claude", &[], &AGENT, Some("/h/p.fifo"), true),
            remote_end_command(AGENT.owner, None),
            in_sh(&upload_script(
                Some("/tmp/mavi-attachments.Ab12"),
                "1-a.txt",
                5,
            )),
            in_sh(&remove_uploads_script("/tmp/mavi-attachments.Ab12")),
        ] {
            assert!(!command.contains('\n'), "{command}");
            for (at, _) in command.match_indices('!') {
                let next = command[at + 1..].chars().next();
                assert!(
                    matches!(next, Some(' ' | '=')),
                    "history expansion at {at}: {command}"
                );
            }
        }
    }

    #[test]
    fn the_destination_follows_a_double_dash() {
        let args = ssh_args("devbox", "true");
        let at = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[at + 1], "devbox");
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"StrictHostKeyChecking=yes".to_string()));
    }

    #[test]
    fn hosts_from_included_config_files_are_listed_once() {
        let home = tempfile::tempdir().unwrap();
        assert!(list_hosts_in(Some(home.path())).is_empty());
        let ssh_dir = home.path().join(".ssh");
        std::fs::create_dir_all(ssh_dir.join("config.d")).unwrap();
        std::fs::write(
            ssh_dir.join("config"),
            "Include config.d/*.conf\nHost *\n  User me\nHost devbox gpu-1 *.lan !bad\nhost=devbox\n  HostName 1.2.3.4\nHost build # comment\nMatch host x\nHost -evil\n",
        )
        .unwrap();
        std::fs::write(
            ssh_dir.join("config.d/work.conf"),
            "Host work\nHost gpu-1\n",
        )
        .unwrap();
        assert_eq!(
            list_hosts_in(Some(home.path())),
            vec!["work", "gpu-1", "devbox", "build"]
        );
    }

    #[test]
    fn an_upload_name_is_a_plain_file_name() {
        for (name, safe) in [
            ("stack.log", "stack.log"),
            ("../../etc/passwd", "passwd"),
            (r"C:\Users\me\my report (1).pdf", "my_report__1_.pdf"),
            ("..hidden$(id);'x'.txt", "hidden__id___x_.txt"),
            ("-rf", "rf"),
            ("...", "attachment"),
            ("", "attachment"),
        ] {
            assert_eq!(upload_name(name), safe, "{name}");
        }
        let long = format!("{}.log", "a".repeat(300));
        assert_eq!(upload_name(&long).len(), 100);
        assert!(upload_name(&long).ends_with(".log"));
    }

    #[test]
    fn only_an_upload_directory_is_named_or_removed() {
        let printed = "Welcome\nMAVI_UPLOAD_DIR /tmp/mavi-attachments.Ab12\n";
        assert_eq!(
            parse_upload_dir(printed).as_deref(),
            Some("/tmp/mavi-attachments.Ab12")
        );
        for bad in [
            "",
            "/tmp/mavi-attachments.Ab12",
            "MAVI_UPLOAD_DIR /tmp",
            "MAVI_UPLOAD_DIR /tmp/mavi-attachments.",
            "MAVI_UPLOAD_DIR mavi-attachments.Ab12",
            "MAVI_UPLOAD_DIR /tmp/../mavi-attachments.Ab12",
        ] {
            assert_eq!(parse_upload_dir(bad), None, "{bad}");
        }
    }

    /// The command that ends a thread's agents takes its attachments with it.
    #[cfg(unix)]
    #[test]
    fn ending_a_threads_agents_removes_its_attachments() {
        let home = tempfile::tempdir().unwrap();
        let uploads = home.path().join(format!("{UPLOAD_DIR_PREFIX}Ab12"));
        std::fs::create_dir(&uploads).unwrap();
        std::fs::write(uploads.join("1-note.txt"), "x").unwrap();
        let script = remote_end_command("nobody", uploads.to_str());
        let status = Command::new("sh")
            .args(["-c", &script])
            .env("HOME", home.path())
            .status_locked()
            .unwrap();
        assert!(status.success());
        assert!(!uploads.exists());
    }

    /// An `rm` that fails is not reported as a removal, and does not make the
    /// command that ends the agents say one is left.
    #[cfg(unix)]
    #[test]
    fn attachments_that_stay_are_said_apart_from_the_agents() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let uploads = home.path().join(format!("{UPLOAD_DIR_PREFIX}Ab12"));
        std::fs::create_dir(&uploads).unwrap();
        let rm = home.path().join("rm");
        std::fs::write(&rm, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&rm, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            home.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let run = |script: String| {
            Command::new("sh")
                .args(["-c", &script])
                .env("HOME", home.path())
                .env("PATH", &path)
                .output_locked()
                .unwrap()
        };
        let dir = uploads.to_str().unwrap();
        assert!(!run(in_sh(&remove_uploads_script(dir))).status.success());
        let ended = run(remote_end_command("nobody", Some(dir)));
        assert!(ended.status.success());
        assert!(String::from_utf8_lossy(&ended.stdout).contains(UPLOADS_LEFT_MARK));
    }

    #[test]
    fn what_cannot_be_copied_is_said_without_reaching_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        std::fs::write(path("small"), b"12345").unwrap();
        std::fs::File::create(path("huge"))
            .unwrap()
            .set_len(MAX_UPLOAD_BYTES + 1)
            .unwrap();
        let mut uploads = Uploads::default();
        let mut why = |path: Option<String>, mut sent: u64| {
            uploads
                .copy_with(path.as_deref(), "a", &mut sent, |_, _| {
                    panic!("nothing is sent")
                })
                .unwrap()
                .unwrap_err()
        };
        assert!(why(None, 0).contains("not found"));
        assert!(why(Some(path("missing")), 0).contains("not found"));
        assert!(why(Some(path("")), 0).contains("folders are not copied"));
        assert!(why(Some(path("huge")), 0).contains("20 MiB"));
        assert!(why(Some(path("small")), MAX_UPLOAD_TURN_BYTES - 4).contains("50 MiB"));
        // Once the thread has ended nothing is copied, whatever the file is.
        assert_eq!(uploads.close(), None);
        assert!(uploads
            .copy_with(Some(&path("small")), "a", &mut 0, |_, _| {
                panic!("nothing is sent")
            })
            .is_err());
    }

    /// The scripts, run here as the host would run them: one private directory
    /// for the thread, a file per attachment, a new directory when the old one
    /// is gone, and nothing left after the end.
    #[cfg(unix)]
    #[test]
    fn uploads_share_one_private_directory_until_the_thread_ends() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let tmp = base.path().join("it's tmp");
        std::fs::create_dir(&tmp).unwrap();
        let source = base.path().join("note.txt");
        std::fs::write(&source, b"first\n").unwrap();
        let source = source.to_string_lossy().into_owned();
        // Its input comes from a file, so the shell needs no pipe pumped here.
        // `output_locked` would close that input.
        let run = |script: &str, bytes: &[u8]| {
            let input = base.path().join("input");
            std::fs::write(&input, bytes).unwrap();
            let out = Command::new("sh")
                .args(["-c", &in_sh(script)])
                .env("TMPDIR", &tmp)
                .stdin(std::fs::File::open(&input).unwrap())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn_locked()
                .and_then(|child| child.wait_with_output())
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        };
        let mut uploads = Uploads::default();
        let mut sent = 0;
        let mut copy = |uploads: &mut Uploads| {
            uploads
                .copy_with(Some(&source), "my note.txt", &mut sent, run)
                .unwrap()
                .unwrap()
        };
        let first = copy(&mut uploads);
        let second = copy(&mut uploads);
        assert!(first.ends_with("/1-my_note.txt"), "{first}");
        assert!(second.ends_with("/2-my_note.txt"), "{second}");
        let dir = Path::new(&first).parent().unwrap().to_path_buf();
        assert_eq!(Path::new(&second).parent().unwrap(), dir);
        assert_eq!(std::fs::read(&second).unwrap(), b"first\n");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(Path::new(&first)), 0o600);

        // A host that cleaned its temporary files gets a new directory, even
        // with a symbolic link left under the old name.
        std::fs::remove_dir_all(&dir).unwrap();
        let elsewhere = base.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &dir).unwrap();
        let third = copy(&mut uploads);
        let new_dir = Path::new(&third).parent().unwrap().to_path_buf();
        assert_ne!(new_dir, dir);
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        assert_eq!(sent, 18);

        // A link that dropped part-way leaves nothing behind on the host: not
        // the new directory, and not the cut file in one already in use.
        let dropped = |dir: Option<&str>, tmp: &Path| {
            let out = Command::new("sh")
                .args(["-c", &in_sh(&upload_script(dir, "cut", 99))])
                .env("TMPDIR", tmp)
                .stdin(std::fs::File::open(&source).unwrap())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn_locked()
                .and_then(|child| child.wait_with_output())
                .unwrap();
            assert_eq!(out.status.code(), Some(95));
            assert!(out.stdout.is_empty());
        };
        dropped(None, &elsewhere);
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        dropped(new_dir.to_str(), &elsewhere);
        assert!(!new_dir.join("cut").exists());
        assert!(Path::new(&third).exists());

        let remove = uploads.close().unwrap();
        assert_eq!(Path::new(&remove), new_dir);
        run(&remove_uploads_script(&remove), b"").unwrap();
        assert!(!new_dir.exists());
        assert_eq!(uploads.close(), None);
    }

    /// The suggestions come from the parser that follows `Include` and quotes
    /// and survives a byte that is not UTF-8.
    #[cfg(unix)]
    #[test]
    fn host_suggestions_follow_includes_and_quotes() {
        let serial = crate::test_support::env::env_serial();
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(
            ssh.join("config"),
            b"# caf\xe9\nInclude config.d/*\nHost \"devbox\" *.lan\n",
        )
        .unwrap();
        std::fs::write(ssh.join("config.d").join("team"), "Host gpu-1\n").unwrap();
        let _env =
            crate::test_support::env::bind_env(&serial).set("HOME", home.path().to_str().unwrap());
        let hosts = list_hosts();
        assert_eq!(hosts, vec!["gpu-1", "devbox"]);
        assert!(hosts.iter().all(|h| valid_host(h)));
    }

    #[test]
    fn probe_answers_are_typed() {
        let k = |exit, out: &str, err: &str| classify_probe(exit, out, err, "Claude Code").0;
        assert_eq!(
            k(Some(255), "", "Host key verification failed."),
            MaviProbeKind::HostKey
        );
        assert_eq!(
            k(Some(255), "", "me@x: Permission denied (publickey)."),
            MaviProbeKind::AuthFailed
        );
        // The ways in: a key, or a sign-in under Runners, which takes an alias.
        let refused = signin_refused(true);
        for way in [
            "ssh-agent",
            "save it under Runners by its alias in ~/.ssh/config",
            "not as user@host",
            "choose Sign in there",
        ] {
            assert!(refused.contains(way), "{refused}");
        }
        // Where this OS has no runners, only the key is a way in.
        let no_runners = signin_refused(false);
        assert!(no_runners.contains("ssh-agent"), "{no_runners}");
        assert!(!no_runners.contains("Runners"), "{no_runners}");
        assert_eq!(
            classify_probe(Some(255), "", "Permission denied.", "Claude Code").1,
            signin_refused(platform_supported())
        );
        assert_eq!(
            k(Some(255), "", "ssh: Could not resolve hostname nope"),
            MaviProbeKind::Unreachable
        );
        assert_eq!(k(Some(255), "", "weird"), MaviProbeKind::Failed);
        assert_eq!(k(Some(0), "MAVI_NO_DIR\n", ""), MaviProbeKind::NoSuchDir);
        assert_eq!(k(Some(0), "/srv/app\n", ""), MaviProbeKind::AgentMissing);
        assert_eq!(
            k(Some(0), "MAVI_AGENT_OK\nMAVI_NOT_REPO\n", ""),
            MaviProbeKind::NotARepo
        );
        let (kind, _, root) =
            classify_probe(Some(0), "MAVI_AGENT_OK\n/srv/app\n", "", "Claude Code");
        assert_eq!(kind, MaviProbeKind::Ok);
        assert_eq!(root.as_deref(), Some("/srv/app"));
    }

    /// A changed key is not an unknown one: ssh prints both lines for it, and
    /// connecting from a terminal is refused too until the old entry is gone.
    #[test]
    fn a_changed_host_key_is_told_apart_from_an_unknown_one() {
        let changed = "@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@\nOffending ECDSA key in /home/me/.ssh/known_hosts:12\nHost key verification failed.\n";
        let (kind, message, _) = classify_probe(Some(255), "", changed, "Claude Code");
        assert_eq!(kind, MaviProbeKind::HostKey);
        assert!(
            message.contains("not the one you accepted before"),
            "{message}"
        );
        assert!(
            message.contains("(/home/me/.ssh/known_hosts:12)"),
            "{message}"
        );
        let verify = message.find("Verify the new fingerprint").unwrap();
        assert!(verify < message.find("remove the old entry").unwrap());
        let (kind, message, _) = classify_probe(
            Some(255),
            "",
            "No ED25519 host key is known for x and you have requested strict checking.\nHost key verification failed.",
            "Claude Code",
        );
        assert_eq!(kind, MaviProbeKind::HostKey);
        assert!(
            message.contains("unknown") && !message.contains("changed"),
            "{message}"
        );
    }

    /// What ssh 10.6 prints for a changed key filed in `file`.
    fn changed_key_in(file: &str) -> String {
        format!(
            "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nAdd correct host key in {file} to get rid of this message.\nOffending ED25519 key in {file}:3\nHost key for h has changed and you have requested strict checking.\nHost key verification failed.\n"
        )
    }

    fn pinned_env(config_file: Option<&str>) -> SshEnv {
        SshEnv {
            ssh: "ssh".into(),
            config_file: config_file.map(Into::into),
            known_hosts_file: Some("/gp/r-1.known_hosts".into()),
            control_dir: None,
        }
    }

    /// A runner behind a jump host: the pin holds the runner's key only, so
    /// adding the runner again does nothing for a jump host's.
    #[test]
    fn a_jump_hosts_refused_key_is_not_taken_for_the_runners() {
        let env = pinned_env(None);
        let said = |stderr: &str| {
            let (kind, message, _) = classify_in_env(&env, Some(255), "", stderr, "Claude Code");
            assert_eq!(kind, MaviProbeKind::HostKey, "{message}");
            message
        };
        let own = changed_key_in("/gp/r-1.known_hosts");
        assert_eq!(said(&own), PINNED_KEY_REFUSED);
        assert_eq!(
            said("No ED25519 host key is known for h and you have requested strict checking.\nHost key verification failed.\n"),
            PINNED_KEY_REFUSED
        );

        let lost = "Connection closed by UNKNOWN port 65535\n";
        let jump = said(&(changed_key_in("/home/me/.ssh/known_hosts") + lost));
        assert!(
            jump.contains("(/home/me/.ssh/known_hosts:3)") && !jump.contains("Runners"),
            "{jump}"
        );
        let unknown = said(&format!("Host key verification failed.\n{lost}"));
        assert!(
            unknown.contains("Connect once from a terminal") && !unknown.contains("Runners"),
            "{unknown}"
        );
    }

    /// Runners refuses to remove a Cloud VM, so it is not told to be added again.
    #[test]
    fn a_cloud_vms_refused_key_is_not_put_right_by_adding_it_again() {
        let env = pinned_env(Some("/gp/r-1.ssh_config"));
        let own = changed_key_in("/gp/r-1.known_hosts");
        let (kind, said, _) = classify_in_env(&env, Some(255), "", &own, "Claude Code");
        assert_eq!(kind, MaviProbeKind::HostKey);
        assert!(!said.contains("add it again"), "{said}");
        assert!(
            said.contains("Cloud VM") && said.contains("Teardown under Runners destroys the VM"),
            "{said}"
        );
    }

    /// Nothing is concluded from a check that did not run to its end.
    #[test]
    fn a_check_that_did_not_finish_is_not_a_missing_agent() {
        for (exit, out, err, said) in [
            (
                Some(128),
                "",
                "\nfatal: Interactive git shell is not enabled.\n",
                "(exit 128): fatal: Interactive git shell is not enabled.",
            ),
            (
                Some(1),
                "This account is currently not available.\n",
                "",
                "(exit 1): This account is currently not available.",
            ),
            (Some(97), "", "", "(exit 97)."),
            (None, "", "", "(stopped)."),
        ] {
            let (kind, message, _) = classify_probe(exit, out, err, "Claude Code");
            assert_eq!(kind, MaviProbeKind::Failed, "{message}");
            assert!(message.ends_with(said), "{message}");
        }
        let long = "x".repeat(5000);
        assert!(classify_probe(Some(1), "", &long, "Claude Code").1.len() < 400);
        assert_eq!(
            classify_probe(Some(1), "MAVI_NO_DIR\n", "", "Claude Code").0,
            MaviProbeKind::NoSuchDir
        );
    }

    #[test]
    fn new_uuids_are_uuids_and_differ() {
        let id = new_uuid().unwrap();
        assert!(is_uuid(&id) && id.as_bytes()[14] == b'4');
        assert!(id != new_uuid().unwrap());
    }

    #[test]
    fn uuids_are_checked_by_shape() {
        assert!(is_uuid("0d235a3d-03cf-44a9-ad04-effb59321456"));
        assert!(!is_uuid("0d235a3d-03cf-44a9-ad04-effb5932145"));
        assert!(!is_uuid("0d235a3d_03cf-44a9-ad04-effb59321456"));
    }

    #[test]
    fn transient_ssh_disconnect_classification() {
        assert!(is_transient_ssh_disconnect(
            Some(255),
            &["Connection closed by remote host".into()]
        ));
        assert!(is_transient_ssh_disconnect(
            Some(255),
            &["client_loop: send disconnect: Broken pipe".into()]
        ));
        assert!(is_transient_ssh_disconnect(Some(255), &[]));
        assert!(!is_transient_ssh_disconnect(
            Some(255),
            &["Permission denied (publickey).".into()]
        ));
        assert!(!is_transient_ssh_disconnect(
            Some(255),
            &["Host key verification failed.".into()]
        ));
        // ssh's own refusals, in each form it prints them.
        for refusal in [
            "me@devbox: Permission denied (publickey,password).",
            "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @",
            "Received disconnect from 10.0.0.4 port 22:2: Too many authentication failures",
        ] {
            let said = ["Broken pipe".to_owned(), format!("{refusal}\r")];
            assert!(!is_transient_ssh_disconnect(Some(255), &said), "{refusal}");
        }
        // The remote program's words on the same pipe.
        for remote in [
            "bash: /etc/foo: Permission denied",
            "git@github.com: Permission denied",
            "mcp server: authentication failed",
            "cat: x: Permission denied (os error 13)",
            "hint: Host key verification failed. Check known_hosts",
        ] {
            assert!(
                is_transient_ssh_disconnect(Some(255), &[remote.to_owned()]),
                "{remote}"
            );
        }
        assert!(!is_transient_ssh_disconnect(Some(1), &[]));
        assert!(!is_transient_ssh_disconnect(Some(0), &[]));
        assert!(!is_transient_ssh_disconnect(None, &[]));
    }

    #[test]
    fn every_call_refuses_agent_x11_and_local_command_forwarding() {
        let args = ssh_args("devbox", "true");
        for option in [
            "ForwardAgent=no",
            "ForwardX11=no",
            "PermitLocalCommand=no",
            "ClearAllForwardings=yes",
        ] {
            let at = args.iter().position(|a| a == option).expect(option);
            assert_eq!(args[at - 1], "-o", "{option}");
            assert!(at < args.iter().position(|a| a == "--").unwrap());
        }
    }

    /// The ssh child sees only the kept names: an inherited or explicitly set
    /// variable outside the list never reaches it, so no `SendEnv` can send it.
    #[cfg(unix)]
    #[test]
    fn an_ssh_child_keeps_only_what_ssh_needs() {
        let mut command = Command::new("/usr/bin/env");
        command
            .env("PATH", "/usr/bin:/bin")
            .env("WAYLODE_TEST_SECRET", "do-not-send")
            .env("GIT_DIR", "/elsewhere");
        confine_env(&mut command);
        let out = command.output_locked().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        let names: Vec<&str> = text
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        assert!(text.lines().any(|l| l == "PATH=/usr/bin:/bin"), "{text}");
        assert!(!text.contains("do-not-send"), "{text}");
        for name in &names {
            assert!(
                kept_env_names().any(|kept| kept == *name),
                "{name} reached the ssh child"
            );
        }
    }

    /// The setting that keeps Windows from starting a program out of the current
    /// folder survives the clearing.
    #[cfg(windows)]
    #[test]
    fn an_ssh_child_still_looks_for_programs_on_path_alone() {
        let mut command = std::process::Command::new("ssh");
        crate::engine::process::look_on_path_alone(&mut command);
        confine_env(&mut command);
        let kept = command.get_envs().any(|(name, value)| {
            name == crate::engine::process::NOT_IN_CURRENT_FOLDER && value.is_some()
        });
        assert!(kept, "{:?}", command.get_envs().collect::<Vec<_>>());
    }

    /// Runs one of the remote scripts here, through `sh -c` as the host would,
    /// with no git environment from the test runner leaking into it.
    #[cfg(unix)]
    fn run_script(script: &str, home: Option<&std::path::Path>) -> std::process::Output {
        let mut command = Command::new("sh");
        crate::test_support::pin_git(&mut command).args(["-c", script]);
        if let Some(home) = home {
            command
                .env("HOME", home)
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("XDG_CONFIG_HOME");
        }
        command.output_locked().unwrap()
    }

    #[cfg(unix)]
    fn fixture_git(root: &std::path::Path, args: &[&str]) {
        let mut command = Command::new("git");
        let ok = crate::test_support::pin_git(&mut command)
            .args([
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(root)
            .status_locked()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    /// The shells a host may have as `sh`, as far as they are here: the system's,
    /// dash, and busybox's.
    #[cfg(unix)]
    fn shells() -> Vec<Vec<&'static str>> {
        let mut shells = vec![vec!["sh"]];
        for other in [vec!["dash"], vec!["busybox", "sh"]] {
            let runs = Command::new(other[0])
                .args(&other[1..])
                .args(["-c", "exit 0"])
                .output_locked()
                .is_ok_and(|out| out.status.success());
            if runs {
                shells.push(other);
            }
        }
        shells
    }

    /// A host with its own home, where `sh` is `shell` and `agent` is a program
    /// that prints its pid and runs on, ignoring TERM when `stubborn` exists.
    #[cfg(unix)]
    struct FakeHost {
        base: tempfile::TempDir,
        children: Vec<std::process::Child>,
    }

    #[cfg(unix)]
    impl FakeHost {
        fn new(shell: &[&str]) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let base = tempfile::tempdir().unwrap();
            let bin = base.path().join(".local/bin");
            std::fs::create_dir_all(&bin).unwrap();
            // `.local/bin` is where the agent's PATH looks first.
            let write = |name: &str, body: String| {
                let path = bin.join(name);
                // Written with no process being created meanwhile: a child
                // another test thread forks keeps the file open for writing
                // until its exec, and the shell's own start of the program then
                // fails with "Text file busy".
                crate::procguard::with_inheritance_lock(|| {
                    std::fs::write(&path, body)?;
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                })
                .unwrap();
            };
            write(
                "agent",
                "#!/bin/sh\n[ -e \"$HOME/stubborn\" ] && trap '' TERM\necho \"pid $$\"\nwhile :; do sleep 0.1; done\n".into(),
            );
            if shell != ["sh"] {
                write(
                    "sh",
                    format!("#!/bin/sh\nexec {} \"$@\"\n", shell.join(" ")),
                );
            }
            Self {
                base,
                children: Vec::new(),
            }
        }

        fn command(&self, remote: &str) -> Command {
            let bin = self.base.path().join(".local/bin");
            let path = std::env::var("PATH").unwrap_or_default();
            let mut command = Command::new("sh");
            command
                .args(["-c", remote])
                .env("HOME", self.base.path())
                .env("PATH", format!("{}:{path}", bin.display()))
                .stdin(std::process::Stdio::null());
            command
        }

        /// Starts an agent and returns the pid it printed, and what came
        /// before it.
        fn start(&mut self, agent: &RemoteAgent<'_>, announce: bool) -> (i32, Vec<String>) {
            use std::io::{BufRead, Read};
            let dir = self.base.path().to_str().unwrap().to_owned();
            let mut command = self.command(&remote_agent_command(
                &dir,
                "agent",
                &[],
                agent,
                None,
                announce,
            ));
            command
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = command.spawn_locked().unwrap();
            let out = std::io::BufReader::new(child.stdout.take().unwrap());
            self.children.push(child);
            let mut before = Vec::new();
            for line in out.lines() {
                let line = line.unwrap();
                if let Some(pid) = line.strip_prefix("pid ") {
                    return (pid.parse().unwrap(), before);
                }
                before.push(line);
            }
            let child = self.children.last_mut().unwrap();
            let status = child.wait().unwrap();
            let mut said = String::new();
            let _ = child.stderr.take().unwrap().read_to_string(&mut said);
            panic!("the agent did not start ({status}): {before:?}\n{said}");
        }

        /// Whether the `nth` agent started has ended.
        fn ended(&mut self, nth: usize) -> bool {
            self.children[nth].try_wait().unwrap().is_some()
        }

        fn end(&self, owner: &str) -> Option<i32> {
            self.command(&remote_end_command(owner, None))
                .output_locked()
                .unwrap()
                .status
                .code()
        }

        fn record(&self) -> std::path::PathBuf {
            self.base
                .path()
                .join(".waylode-mavi")
                .join(format!("{}.agent", AGENT.conversation))
        }

        /// Files a record by hand: `pid`, then its owner, host and `identity`.
        fn file(&self, pid: &str, node: Option<&str>, identity: &str) {
            let node = node.map(str::to_owned).unwrap_or_else(|| {
                let out = Command::new("uname").arg("-n").output_locked().unwrap();
                String::from_utf8(out.stdout).unwrap().trim().to_owned()
            });
            std::fs::create_dir_all(self.record().parent().unwrap()).unwrap();
            std::fs::write(
                self.record(),
                format!("{pid} {} {node} {identity}\n", AGENT.owner),
            )
            .unwrap();
        }
    }

    /// [`shells`], and bash as `sh`, as it is on Fedora, Arch and macOS.
    #[cfg(unix)]
    fn relay_shells() -> Vec<Vec<&'static str>> {
        let mut shells = shells();
        let runs = Command::new("bash")
            .args(["--posix", "-c", "exit 0"])
            .output_locked()
            .is_ok_and(|out| out.status.success());
        if runs {
            shells.push(vec!["bash", "--posix"]);
        }
        shells
    }

    /// A client of a relay on a [`FakeHost`].
    #[cfg(unix)]
    struct Attached {
        child: std::process::Child,
        stdin: Option<std::process::ChildStdin>,
        out: std::path::PathBuf,
        err: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Attached {
        fn said(&self) -> String {
            std::fs::read_to_string(&self.out).unwrap()
        }

        fn errors(&self) -> String {
            std::fs::read_to_string(&self.err).unwrap()
        }

        fn wait_for(&self, text: &str) {
            assert!(
                crate::test_support::wait_until(Duration::from_secs(20), || self
                    .said()
                    .contains(text)),
                "no {text:?} in {:?}, {:?}",
                self.said(),
                self.errors()
            );
        }

        fn send(&mut self, line: &str) {
            use std::io::Write as _;
            writeln!(self.stdin.as_mut().unwrap(), "{line}").unwrap();
        }

        fn code(&mut self) -> Option<i32> {
            let child = &mut self.child;
            assert!(
                crate::test_support::wait_until(Duration::from_secs(20), || {
                    child.try_wait().unwrap().is_some()
                }),
                "the relay's client does not end"
            );
            self.child.wait().unwrap().code()
        }
    }

    #[cfg(unix)]
    impl Drop for Attached {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    #[cfg(unix)]
    impl FakeHost {
        /// A program for the relay to run, beside `agent`.
        fn install(&self, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let path = self.base.path().join(".local/bin").join(name);
            crate::procguard::with_inheritance_lock(|| {
                std::fs::write(&path, body)?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            })
            .unwrap();
        }

        /// Starts `program` in a relay, or with `after` reconnects to the one that
        /// is there, having seen so many of its lines.
        fn relay(&self, program: &str, agent: &RemoteAgent<'_>, after: Option<u64>) -> Attached {
            let remote = remote_relay_command(
                self.base.path().to_str().unwrap(),
                program,
                &[],
                agent,
                None,
                after.is_some(),
                RelayConfig {
                    after_seq: after.unwrap_or_default(),
                    // Ends what a failed test leaves running soon after.
                    grace_secs: 10,
                    ..RelayConfig::default()
                },
                None,
            );
            let named = |what: &str| {
                self.base
                    .path()
                    .join(format!("{what}-{}", new_uuid().unwrap()))
            };
            let (out, err) = (named("out"), named("err"));
            let mut child = self
                .command(&remote)
                .stdin(std::process::Stdio::piped())
                .stdout(std::fs::File::create(&out).unwrap())
                .stderr(std::fs::File::create(&err).unwrap())
                .spawn_locked()
                .unwrap();
            Attached {
                stdin: child.stdin.take(),
                child,
                out,
                err,
            }
        }
    }

    /// Repeats its input, and fails with a reason on `quit`.
    #[cfg(unix)]
    const ECHO_AGENT: &str = "#!/bin/sh\necho \"up $$\"\nwhile IFS= read -r line; do echo \"got $line\"; [ \"$line\" = quit ] && { echo 'the reason' >&2; exit 3; }; done\n";

    #[cfg(unix)]
    const OTHER_THREAD: RemoteAgent<'static> = RemoteAgent {
        owner: "22222222-2222-4222-8222-222222222222",
        ..AGENT
    };

    /// An agent that ended before the relay could tell which process it was ends
    /// the relay's client too, under every shell.
    #[cfg(unix)]
    #[test]
    fn a_relay_whose_agent_ends_at_once_ends_with_its_exit_code() {
        for shell in relay_shells() {
            let host = FakeHost::new(&shell);
            // Slow, so that the agent is gone when its identity is read.
            host.install(
                "cat",
                "#!/bin/sh\nsleep 0.1\nPATH=/usr/bin:/bin\nexec cat \"$@\"\n",
            );
            let mut client = host.relay("no-such-agent", &AGENT, None);
            assert_eq!(client.code(), Some(127), "{shell:?}");
            assert!(
                client.errors().contains("no-such-agent"),
                "{shell:?}: {:?}",
                client.errors()
            );
        }
    }

    /// What the agent said on stderr before it ended reaches the client that was
    /// there, and one that reconnects afterwards.
    #[cfg(unix)]
    #[test]
    fn a_relay_hands_over_the_reason_its_agent_ended() {
        for shell in relay_shells() {
            let host = FakeHost::new(&shell);
            host.install("echoer", ECHO_AGENT);
            let mut client = host.relay("echoer", &AGENT, None);
            client.wait_for("up ");
            client.send("quit");
            assert_eq!(client.code(), Some(3), "{shell:?}");
            assert_eq!(client.errors(), "the reason\n", "{shell:?}");

            host.install(
                "later",
                "#!/bin/sh\necho up\nwhile [ ! -e \"$HOME/end\" ]; do sleep 0.1; done\necho 'the reason' >&2\nexit 3\n",
            );
            let client = host.relay("later", &AGENT, None);
            client.wait_for("up");
            drop(client);
            std::fs::write(host.base.path().join("end"), "").unwrap();
            let code = host
                .base
                .path()
                .join(".waylode-mavi/sessions")
                .join(AGENT.conversation)
                .join("exit.code");
            assert!(crate::test_support::wait_until(
                Duration::from_secs(8),
                || code.exists()
            ));
            let mut again = host.relay("later", &AGENT, Some(1));
            assert_eq!(again.code(), Some(3), "{shell:?}");
            assert_eq!(again.errors(), "the reason\n", "{shell:?}");
        }
    }

    /// A relay's supervisor can outlive its agent, here because something the
    /// agent started still holds its output. It is ended before the next start or
    /// reconnect makes the directory anew, which it would remove.
    #[cfg(unix)]
    #[test]
    fn a_relay_left_without_its_agent_does_not_spoil_the_next_start() {
        for shell in relay_shells() {
            for after in [None, Some(1)] {
                let host = FakeHost::new(&shell);
                host.install(
                    "leaver",
                    "#!/bin/sh\n[ -e \"$HOME/left\" ] && { echo second; read line; exit 0; }\n: >\"$HOME/left\"\nsleep 8 &\necho \"first $$\"\nexit 0\n",
                );
                let first = host.relay("leaver", &AGENT, None);
                first.wait_for("first ");
                let said = first.said();
                let pid: i32 = said.trim().rsplit(' ').next().unwrap().parse().unwrap();
                // SAFETY: signal 0 delivers nothing.
                let gone = || unsafe { libc::kill(pid, 0) } != 0;
                assert!(
                    crate::test_support::wait_until(Duration::from_secs(5), gone),
                    "{shell:?}"
                );
                host.relay("leaver", &AGENT, after).wait_for("second");
            }
        }
    }

    /// A reconnect leaves the relay another thread started in the conversation
    /// alone, and says so.
    #[cfg(unix)]
    #[test]
    fn a_reconnect_does_not_take_over_another_threads_relay() {
        for shell in relay_shells() {
            let host = FakeHost::new(&shell);
            host.install("echoer", ECHO_AGENT);
            let mut theirs = host.relay("echoer", &OTHER_THREAD, None);
            theirs.wait_for("up ");
            let mut stale = host.relay("echoer", &AGENT, Some(500));
            assert_eq!(stale.code(), Some(EXIT_TAKEN_OVER), "{shell:?}");
            assert_eq!(stale.said(), "", "{shell:?}");
            assert!(stale.errors().contains("took this conversation over"));
            theirs.send("hello");
            theirs.wait_for("got hello");
        }
    }

    /// A live relay says how many lines of input its agent was handed, over every
    /// connection so far.
    #[cfg(unix)]
    #[test]
    fn a_live_relay_says_how_much_input_it_received() {
        for shell in relay_shells() {
            let host = FakeHost::new(&shell);
            host.install("echoer", ECHO_AGENT);
            let mut client = host.relay("echoer", &AGENT, None);
            client.wait_for("up ");
            client.send("one");
            client.send("two");
            client.wait_for("got two");
            let mut second = host.relay("echoer", &AGENT, Some(3));
            second.send("three");
            second.wait_for("got three");
            let third = host.relay("echoer", &AGENT, Some(4));
            third.wait_for(REMOTE_UP_MARK);
            let attached = |client: &Attached| {
                let said = client.said();
                parse_relay_attached(said.lines().next().unwrap())
            };
            assert_eq!(attached(&client), Some(RelayAttachState::Started));
            assert_eq!(attached(&second), Some(RelayAttachState::Live(Some(2))));
            assert_eq!(attached(&third), Some(RelayAttachState::Live(Some(3))));
        }
    }

    #[cfg(unix)]
    impl Drop for FakeHost {
        fn drop(&mut self) {
            for child in &mut self.children {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// Resuming a conversation ends the agent a dropped connection left
    /// running, whichever thread started it, before the new one starts; the
    /// mark comes last.
    #[cfg(unix)]
    #[test]
    fn resuming_a_conversation_ends_the_agent_left_running() {
        use std::os::unix::fs::PermissionsExt;
        for shell in shells() {
            let mut host = FakeHost::new(&shell);
            let (first, before) = host.start(&AGENT, false);
            assert!(before.is_empty(), "{shell:?}: {before:?}");
            let record = std::fs::read_to_string(host.record()).unwrap();
            let expected = format!("{first} {} ", AGENT.owner);
            assert!(record.starts_with(&expected), "{shell:?}: {record}");
            assert!(!record.contains("unknown"), "{shell:?}: {record}");
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&host.record()), 0o600);
            assert_eq!(mode(host.record().parent().unwrap()), 0o700);

            let later = RemoteAgent {
                owner: "22222222-2222-4222-8222-222222222222",
                ..AGENT
            };
            let (second, before) = host.start(&later, true);
            assert_eq!(before, vec!["", REMOTE_UP_MARK], "{shell:?}");
            assert!(host.ended(0), "{shell:?}: two agents hold one conversation");
            assert_ne!(first, second);

            // A late stop of the first thread leaves the second's agent alone.
            assert_eq!(host.end(AGENT.owner), Some(0));
            assert!(!host.ended(1), "{shell:?}");
            // An agent that ignores TERM is killed.
            assert_eq!(host.end(later.owner), Some(0));
            assert!(host.ended(1), "{shell:?}");
            assert!(!host.record().exists(), "{shell:?}: a stale record stays");
            std::fs::write(host.base.path().join("stubborn"), "").unwrap();
            host.start(&AGENT, false);
            assert_eq!(host.end(AGENT.owner), Some(0));
            assert!(host.ended(2), "{shell:?}: a stubborn agent was left");
        }
    }

    /// A pid is signalled only when it is still the recorded process. One that
    /// is another's is let be, and one that cannot be told is reported.
    #[cfg(unix)]
    #[test]
    fn a_process_that_cannot_be_confirmed_is_never_signalled() {
        for shell in shells() {
            let mut host = FakeHost::new(&shell);
            let bystander = Command::new("sleep").arg("60").spawn_locked().unwrap();
            let pid = bystander.id().to_string();
            host.children.push(bystander);
            // Reused: another start identity. Nothing is left, so it is stale.
            host.file(&pid, None, "1-another-boot");
            assert_eq!(host.end(AGENT.owner), Some(0), "{shell:?}");
            assert!(!host.record().exists(), "{shell:?}");
            // No identity to compare, or another machine sharing the home.
            for (node, identity) in [(None, "unknown"), (None, ""), (Some("elsewhere"), "1-x")] {
                host.file(&pid, node, identity);
                assert_eq!(host.end(AGENT.owner), Some(1), "{shell:?} {node:?}");
                assert!(host.record().exists(), "{shell:?}");
            }
            // The new agent starts all the same.
            host.start(&AGENT, false);
            // Not pids at all; 0 and -1 would name whole groups.
            for bad in ["0", "1", "-1", "12;x", "x"] {
                host.file(bad, None, "1-x");
                assert_eq!(host.end(AGENT.owner), Some(0), "{shell:?} {bad}");
                assert!(!host.record().exists());
            }
            assert!(!host.ended(0), "{shell:?}: a bystander was signalled");
            assert!(
                !host.ended(1),
                "{shell:?}: an unrecorded agent was signalled"
            );
        }
    }

    /// An agent that outlives KILL (here: `kill` does nothing) is not joined
    /// by a second one.
    #[cfg(unix)]
    #[test]
    fn no_second_agent_starts_beside_one_that_cannot_be_stopped() {
        let mut host = FakeHost::new(&["sh"]);
        host.start(&AGENT, false);
        // The profile is read before the records are; `kill -0` still answers.
        std::fs::write(
            host.base.path().join(".profile"),
            "kill() { [ \"$1\" = -0 ]; }\n",
        )
        .unwrap();
        let dir = host.base.path().to_str().unwrap().to_owned();
        let out = host
            .command(&remote_agent_command(
                &dir,
                "agent",
                &[],
                &AGENT,
                None,
                true,
            ))
            .output_locked()
            .unwrap();
        assert_eq!(out.status.code(), Some(EXIT_AGENT_LEFT));
        assert!(!String::from_utf8_lossy(&out.stdout).contains(REMOTE_UP_MARK));
        assert!(String::from_utf8_lossy(&out.stderr).contains("no second one was started"));
        assert!(!host.ended(0));
    }

    /// The remote fingerprint, run in a real shell, names the same paths with
    /// the same codes and sizes as the local fingerprint of the same worktree
    /// (the local one is the oracle), through spaces, quotes, a rename whose
    /// source is named like the marker, a deletion and an untracked file.
    #[cfg(unix)]
    #[test]
    fn the_remote_fingerprint_agrees_with_the_local_one() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("it's a $(repo)");
        std::fs::create_dir(&root).unwrap();
        fixture_git(&root, &["init", "-q"]);
        crate::test_support::trust_repo(&root);
        for name in ["a b.txt", "MAVI_STAT", "gone.txt"] {
            std::fs::write(root.join(name), "one\n").unwrap();
        }
        fixture_git(&root, &["add", "-A"]);
        fixture_git(&root, &["commit", "-qm", "init"]);
        std::fs::write(root.join("a b.txt"), "two lines\nhere\n").unwrap();
        fixture_git(&root, &["mv", "MAVI_STAT", "renamed"]);
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::write(root.join("it's new"), "n\n").unwrap();

        let out = run_script(
            &remote_fingerprint_or_no_repo_script(root.to_str().unwrap()),
            None,
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let remote = parse_remote_fingerprint_answer(true, &out.stdout, false)
            .unwrap()
            .expect("a repository");
        let local = super::super::worktree::fingerprint(&root).unwrap();

        // Keyed by the absolute path on the host; the local one, relative.
        let top = std::fs::canonicalize(&root).unwrap();
        let top = top.to_str().unwrap();
        let shape = |p: &super::super::worktree::Fingerprint, prefix: &str| {
            p.paths
                .iter()
                .map(|(path, s)| (format!("{prefix}{path}"), s.code.clone(), s.len))
                .collect::<Vec<_>>()
        };
        assert_eq!(shape(&remote, ""), shape(&local, &format!("{top}/")));
        assert_eq!(remote.paths.len(), 4, "{:?}", remote.paths.keys());
        assert!(!remote.paths.contains_key(&format!("{top}/MAVI_STAT")));
        // Times agree to the second (BSD `stat` prints whole seconds).
        for (path, state) in &local.paths {
            let secs = |ns: Option<u128>| ns.map(|n| n / 1_000_000_000);
            let there = &remote.paths[&format!("{top}/{path}")];
            assert_eq!(secs(there.mtime_ns), secs(state.mtime_ns), "{path}");
        }
        assert!(remote.paths[&format!("{top}/gone.txt")].len.is_none());

        // A thread started in a subdirectory fingerprints the same repository,
        // with sizes read from the top level rather than from the subdirectory.
        let sub = root.join("deep dir");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("inner.txt"), "x\n").unwrap();
        let out = run_script(
            &remote_fingerprint_or_no_repo_script(sub.to_str().unwrap()),
            None,
        );
        let from_sub = parse_remote_fingerprint_answer(true, &out.stdout, false)
            .unwrap()
            .unwrap();
        assert_eq!(from_sub.paths[&format!("{top}/a b.txt")].len, Some(15));
        assert_eq!(
            from_sub.paths[&format!("{top}/deep dir/inner.txt")].len,
            Some(2)
        );

        // Its patches: by the absolute path the agent uses, by the path
        // relative to the top level, and never for a file outside it.
        let diff = |path: &str| {
            let out = run_script(&remote_diff_command(sub.to_str().unwrap(), path), None);
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let errors = String::from_utf8_lossy(&out.stderr).into_owned();
            (out.status.code(), format!("{text}{errors}"))
        };
        let (code, patch) = diff(&format!("{top}/a b.txt"));
        assert_eq!(code, Some(0), "{patch}");
        assert!(patch.contains("+two lines"), "{patch}");
        let (code, patch) = diff("deep dir/inner.txt");
        assert_eq!(code, Some(0), "{patch}");
        assert!(patch.contains("+x"), "{patch}");
        let (code, patch) = diff("/etc/hosts");
        assert_eq!(code, Some(95));
        assert!(patch.is_empty());
        let (code, _) = diff(&format!("{top}-sibling/a b.txt"));
        assert_eq!(code, Some(95));
        // A path is literal: `:/` names no file, not the whole repository.
        let (_, patch) = diff(":/");
        assert!(!patch.contains("diff --git"), "{patch}");
        // Nor through a symbolic link to a directory outside it, by either path.
        let outside = base.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret"), "SECRET\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("door")).unwrap();
        for path in [format!("{top}/door/secret"), "door/secret".to_string()] {
            let (code, patch) = diff(&path);
            assert_eq!(code, Some(95), "{path}: {patch}");
            assert!(!patch.contains("SECRET"), "{patch}");
        }
        std::fs::remove_file(root.join("door")).unwrap();
        std::fs::remove_dir_all(&sub).unwrap();

        // An edit during a turn moves exactly that path.
        std::fs::write(root.join("renamed"), "edited by a shell command\n").unwrap();
        let out = run_script(
            &remote_fingerprint_or_no_repo_script(root.to_str().unwrap()),
            None,
        );
        let after = parse_remote_fingerprint_answer(true, &out.stdout, false)
            .unwrap()
            .unwrap();
        let moved: Vec<_> = super::super::worktree::moved(&remote, &after)
            .into_iter()
            .map(|m| m.path)
            .collect();
        assert_eq!(moved, vec![format!("{top}/renamed")]);
    }

    /// A fixture repository with one modified file, for the failure tests.
    #[cfg(unix)]
    fn modified_fixture(base: &std::path::Path) -> std::path::PathBuf {
        let root = base.join("repo");
        std::fs::create_dir(&root).unwrap();
        fixture_git(&root, &["init", "-q"]);
        crate::test_support::trust_repo(&root);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        fixture_git(&root, &["add", "-A"]);
        fixture_git(&root, &["commit", "-qm", "init"]);
        std::fs::write(root.join("a.txt"), "one\ntwo\n").unwrap();
        root
    }

    /// A HOME whose `~/.local/bin` (which the remote scripts put first on
    /// PATH, as they do on a host) holds `program` as the given script.
    #[cfg(unix)]
    fn home_with(base: &std::path::Path, program: &str, script: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let home = base.join(format!("home-{program}"));
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join(program);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        home
    }

    /// A check that could not run is never read as one that ran: a `git` that
    /// refuses the repository is not "outside Git", and a `stat` that fails on
    /// every path is not a worktree with no sizes. Both fail the reading, so the
    /// turn says its changes could not be listed.
    #[cfg(unix)]
    #[test]
    fn a_git_or_stat_that_cannot_run_fails_the_fingerprint() {
        let base = tempfile::tempdir().unwrap();
        let root = modified_fixture(base.path());
        let dir = root.to_str().unwrap();

        let refusing = home_with(
            base.path(),
            "git",
            "echo 'fatal: detected dubious ownership in repository' >&2; exit 128",
        );
        let out = run_script(&remote_fingerprint_or_no_repo_script(dir), Some(&refusing));
        assert_eq!(out.status.code(), Some(96), "{:?}", out);
        assert!(parse_remote_fingerprint_answer(false, &out.stdout, false).is_err());

        let failing = home_with(base.path(), "stat", "exit 1");
        let out = run_script(&remote_fingerprint_or_no_repo_script(dir), Some(&failing));
        assert!(out.status.success(), "{:?}", out);
        let read = parse_remote_fingerprint_answer(true, &out.stdout, false);
        assert_eq!(
            read.unwrap_err(),
            "Couldn't read file sizes on the host.".to_string()
        );
    }

    /// A profile that changes directory and prints on exit moves no remote
    /// script and adds nothing to what it prints.
    #[cfg(unix)]
    #[test]
    fn a_profile_that_moves_or_traps_changes_no_remote_answer() {
        let base = tempfile::tempdir().unwrap();
        let root = modified_fixture(base.path());
        let dir = root.to_str().unwrap();
        let home = base.path().join("home-profile");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".profile"),
            "cd /
trap 'echo BYE' EXIT
",
        )
        .unwrap();
        let top = std::fs::canonicalize(&root).unwrap();
        let top = top.to_str().unwrap();

        let out = run_script(&remote_fingerprint_or_no_repo_script(dir), Some(&home));
        assert!(out.status.success(), "{:?}", out);
        let print = parse_remote_fingerprint_answer(true, &out.stdout, false)
            .unwrap()
            .expect("the thread's directory is a repository");
        assert_eq!(print.paths[&format!("{top}/a.txt")].len, Some(8));

        let outside = base.path().join("plain");
        std::fs::create_dir(&outside).unwrap();
        let out = run_script(
            &remote_fingerprint_or_no_repo_script(outside.to_str().unwrap()),
            Some(&home),
        );
        assert_eq!(out.stdout, PROBE_SCRIPT_MARK_REPO.as_bytes());

        let out = run_script(&remote_diff_command(dir, "a.txt"), Some(&home));
        let patch = String::from_utf8_lossy(&out.stdout);
        assert!(patch.contains("+two") && !patch.contains("BYE"), "{patch}");
    }

    /// A host whose `stat` takes `-c` but not `--version` (busybox, toybox)
    /// gets sizes through `-c`; here a stand-in maps it onto the BSD `stat`.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_busybox_stat_gives_sizes_through_dash_c() {
        let base = tempfile::tempdir().unwrap();
        let root = modified_fixture(base.path());
        let busybox = home_with(
            base.path(),
            "stat",
            r#"[ "$1" = -c ] || exit 1
fmt=$(printf '%s' "$2" | sed 's/%s/%z/; s/%Y/%m/'); shift 2; [ "$1" = -- ] && shift
exec /usr/bin/stat -f "$fmt" -- "$@""#,
        );
        let out = run_script(
            &remote_fingerprint_or_no_repo_script(root.to_str().unwrap()),
            Some(&busybox),
        );
        assert!(out.status.success(), "{:?}", out);
        let print = parse_remote_fingerprint_answer(true, &out.stdout, false)
            .unwrap()
            .unwrap();
        let top = std::fs::canonicalize(&root).unwrap();
        let state = &print.paths[&format!("{}/a.txt", top.display())];
        assert_eq!(state.len, Some(8));
        assert!(state.mtime_ns.is_some() && !print.partial);
    }

    #[test]
    fn remote_diff_paths_stay_inside_a_repository() {
        for ok in ["a.rs", "src/a b.rs", "/home/me/app/a.rs", "/r/x"] {
            assert!(valid_remote_path(ok), "{ok}");
        }
        for bad in [
            "",
            "/",
            "../x",
            "a/../../x",
            "/home/me/app/../../etc/passwd",
            "a\nb",
            "a\0b",
            "/a\rb",
        ] {
            assert!(!valid_remote_path(bad), "{bad:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_remote_directory_outside_git_has_no_fingerprint_and_a_missing_one_fails() {
        let base = tempfile::tempdir().unwrap();
        let out = run_script(
            &remote_fingerprint_or_no_repo_script(base.path().to_str().unwrap()),
            None,
        );
        assert!(out.status.success());
        assert_eq!(
            parse_remote_fingerprint_answer(true, &out.stdout, false).unwrap(),
            None
        );
        // Its files still have patches, each read as new, by the agent's
        // absolute path or relative to the directory; nothing outside it.
        std::fs::write(base.path().join("notes.txt"), "hi\n").unwrap();
        let top = std::fs::canonicalize(base.path()).unwrap();
        let top = top.to_str().unwrap();
        let diff = |path: &str| {
            let out = run_script(&remote_diff_command(top, path), None);
            (
                out.status.code(),
                String::from_utf8_lossy(&out.stdout).into_owned(),
            )
        };
        for path in [format!("{top}/notes.txt"), "notes.txt".to_string()] {
            let (code, patch) = diff(&path);
            assert_eq!(code, Some(0), "{path}: {patch}");
            assert!(patch.contains("+hi"), "{patch}");
        }
        assert_eq!(diff("/etc/hosts").0, Some(95));
        assert_eq!(diff("missing.txt").0, Some(96));

        let out = run_script(
            &remote_fingerprint_or_no_repo_script("/nonexistent/mavi"),
            None,
        );
        assert_eq!(out.status.code(), Some(97));
        assert!(parse_remote_fingerprint_answer(false, &out.stdout, false).is_err());
        // A clean exit that printed nothing usable is not a clean worktree.
        assert!(parse_remote_fingerprint_answer(true, b"", false).is_err());
    }

    /// The transcript search finds the conversation in the directory's own
    /// project, across the config directories Claude Code reads, and reports
    /// one saved for another directory as elsewhere.
    #[cfg(unix)]
    #[test]
    fn the_remote_transcript_search_finds_the_directory_s_own_project() {
        use super::super::history::{pick_remote_transcript, RemoteTranscript};
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("work dir");
        std::fs::create_dir(&dir).unwrap();
        let id = "0d235a3d-03cf-44a9-ad04-effb59321456";
        let physical = std::fs::canonicalize(&dir).unwrap();
        let own = home.path().join(".claude-seat/projects").join(
            crate::workbench::conversation::claude_project_dir_name(&physical),
        );
        let other = home.path().join(".claude/projects/-somewhere-else");
        for project in [&own, &other] {
            std::fs::create_dir_all(project).unwrap();
            std::fs::write(project.join(format!("{id}.jsonl")), "{}\n").unwrap();
        }
        let script = remote_transcript_find_script(dir.to_str().unwrap(), id);
        let out = run_script(&script, Some(home.path()));
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let listing = String::from_utf8_lossy(&out.stdout);
        match pick_remote_transcript(&listing, id).unwrap() {
            RemoteTranscript::Found(path) => assert_eq!(
                std::fs::canonicalize(path).unwrap(),
                std::fs::canonicalize(own.join(format!("{id}.jsonl"))).unwrap()
            ),
            other => panic!("{other:?} from {listing}"),
        }

        std::fs::remove_dir_all(&own).unwrap();
        let out = run_script(&script, Some(home.path()));
        let listing = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            pick_remote_transcript(&listing, id).unwrap(),
            RemoteTranscript::Elsewhere
        );

        std::fs::remove_dir_all(&other).unwrap();
        let out = run_script(&script, Some(home.path()));
        let listing = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            pick_remote_transcript(&listing, id).unwrap(),
            RemoteTranscript::Absent
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_remote_tail_is_bounded_and_starts_at_a_line() {
        use super::super::history::parse_remote_tail;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("it's.jsonl");
        std::fs::write(&path, "first line is long\nsecond\nthird\n").unwrap();
        let out = run_script(&remote_tail_script(path.to_str().unwrap(), 10), None);
        assert!(out.status.success());
        let (text, cut) = parse_remote_tail(&out.stdout, 10).unwrap();
        assert!(cut);
        assert_eq!(text, "third\n");
        let out = run_script(&remote_tail_script(path.to_str().unwrap(), 1024), None);
        assert_eq!(
            parse_remote_tail(&out.stdout, 1024).unwrap(),
            ("first line is long\nsecond\nthird\n".to_string(), false)
        );
        let out = run_script(&remote_tail_script("/nonexistent/x.jsonl", 10), None);
        assert_eq!(out.status.code(), Some(96));
    }

    /// Against a real sshd: set `WAYLODE_TEST_MAVI_SSH_HOST` to an ssh alias that
    /// signs in without a prompt. Makes a throwaway repository under the host's
    /// `/tmp`, fingerprints it before and after a shell edit, looks for a
    /// conversation that does not exist, and removes the repository.
    #[test]
    #[ignore = "needs a live ssh host: WAYLODE_TEST_MAVI_SSH_HOST"]
    fn a_live_host_fingerprints_a_turn_and_answers_a_resume() {
        // Run on purpose (it is ignored otherwise): a missing host is a
        // failure, never a pass that checked nothing.
        let host = std::env::var("WAYLODE_TEST_MAVI_SSH_HOST").expect(
            "set WAYLODE_TEST_MAVI_SSH_HOST to an ssh alias that signs in without a prompt",
        );
        let deadline = Duration::from_secs(30);
        let make = "d=$(mktemp -d /tmp/mavi-live.XXXXXX) && cd \"$d\" && git init -q && printf 'a\\n' > 'a b.txt' && git add -A && git -c user.email=t@t -c user.name=t -c commit.gpgsign=false commit -qm i && printf 'b\\n' >> 'a b.txt' && pwd -P";
        let (ok, out, _) = run_remote(&host, None, &in_sh(make), deadline, 4096).unwrap();
        assert!(ok, "could not make the repository");
        let dir = String::from_utf8_lossy(&out).trim().to_owned();
        assert!(dir.starts_with("/tmp/mavi-live."), "{dir}");
        let before = remote_fingerprint(&host, None, &dir)
            .unwrap()
            .expect("a repository");
        assert_eq!(
            before.paths.keys().collect::<Vec<_>>(),
            vec![&format!("{dir}/a b.txt")]
        );
        let (ok, _, _) = run_remote(
            &host,
            None,
            &in_sh(&format!(
                "cd {} && printf 'n\\n' > new.txt && printf 'c\\n' >> 'a b.txt'",
                quote(&dir)
            )),
            deadline,
            4096,
        )
        .unwrap();
        assert!(ok);
        let after = remote_fingerprint(&host, None, &dir).unwrap().unwrap();
        let moved: Vec<_> = super::super::worktree::moved(&before, &after)
            .into_iter()
            .map(|m| (m.path, m.code))
            .collect();
        let resume = super::super::history::load_remote(
            &host,
            None,
            &dir,
            "00000000-0000-4000-8000-000000000000",
        );
        let _ = run_remote(
            &host,
            None,
            &in_sh(&format!(
                "case {0} in /tmp/mavi-live.*) rm -rf -- {0};; esac",
                quote(&dir)
            )),
            deadline,
            4096,
        );
        assert_eq!(
            moved,
            vec![
                (format!("{dir}/a b.txt"), " M".to_string()),
                (format!("{dir}/new.txt"), "??".to_string())
            ]
        );
        assert!(
            matches!(resume, Ok(super::super::history::RemoteLoad::Absent)),
            "{resume:?}"
        );
    }
}
