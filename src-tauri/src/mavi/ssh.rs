// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Running a Mavi agent on another machine through the system `ssh`.
//!
//! The agent's NDJSON channel is plain stdio, so SSH needs no daemon, port or
//! token: `ssh HOST -- 'cd DIR && exec claude …'` *is* the transport. The
//! system binary is used on purpose. It reads the person's `~/.ssh/config`
//! (aliases, users, ports, jump hosts, `ControlMaster`), their agent and their
//! `known_hosts`, and GitPulse does not keep a second copy of any of them.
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

use std::io::Read as _;
use std::path::Path;
use std::time::{Duration, Instant};

const PROBE_DEADLINE: Duration = Duration::from_secs(20);
const MAX_PROBE_OUTPUT: usize = 64 * 1024;

/// Options every Mavi ssh call carries.
///
/// A command-line `-o` wins over the person's `~/.ssh/config` for every
/// single-valued option, so a host block cannot turn these back on. `SendEnv`
/// is a list the command line cannot clear; [`confine_env`] handles it.
pub(crate) const SSH_OPTIONS: [&str; 19] = [
    "-T",
    // A host whose config forwards ports would fail to bind them on a second
    // connection; Mavi never needs a forward.
    "-o",
    "ClearAllForwardings=yes",
    // The host never gets this Mac's agent keys, its display, or a command
    // run here on its behalf (spec 004 D7).
    "-o",
    "ForwardAgent=no",
    "-o",
    "ForwardX11=no",
    "-o",
    "PermitLocalCommand=no",
    "-o",
    "BatchMode=yes",
    "-o",
    "StrictHostKeyChecking=yes",
    "-o",
    "ServerAliveInterval=15",
    "-o",
    "ServerAliveCountMax=4",
    "-o",
    "ConnectTimeout=10",
];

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
pub(crate) fn in_sh(script: &str) -> String {
    format!("exec sh -c {}", quote(script))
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

/// Names one agent Mavi starts on a host, so a later connection can find it.
pub(crate) struct RemoteAgent<'a> {
    /// The Claude Code conversation it holds (a UUID). A later thread that
    /// resumes the conversation ends this agent first, whoever started it.
    pub conversation: &'a str,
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
    r#"mavi_id() { if [ -r "/proc/$$/stat" ]; then mavi_s=$(cat "/proc/$1/stat" 2>/dev/null); set -- ${mavi_s##*) }; case "${1:-}" in "") ;; Z|X) echo gone ;; *) echo "${20:-}-$(cat /proc/sys/kernel/random/boot_id 2>/dev/null)" ;; esac; else LC_ALL=C TZ=UTC0 ps -o lstart= -p "$1" 2>/dev/null | tr -s " " _; fi; }; "#,
    // A record replaced meanwhile is another agent's: it stays.
    r#"mavi_drop() { read -r mavi_a mavi_b mavi_b mavi_c 2>/dev/null <"$mavi_f" && [ "$mavi_a $mavi_c" = "$mavi_p $mavi_i" ] && rm -f "$mavi_f"; return 0; }; "#,
    r#"mavi_wait() { mavi_k=0; while [ "$mavi_k" -lt "$1" ]; do [ "$(mavi_id "$mavi_p")" = "$mavi_i" ] || return 0; sleep 0.2 2>/dev/null || sleep 1; mavi_k=$((mavi_k+1)); done; [ "$(mavi_id "$mavi_p")" != "$mavi_i" ]; }; "#,
    r#"mavi_end() { [ "$mavi_h" = "$mavi_node" ] || return 2; kill -0 "$mavi_p" 2>/dev/null || { mavi_drop; return 0; }; mavi_now=$(mavi_id "$mavi_p"); if [ -z "$mavi_now" ] || [ -z "$mavi_i" ] || [ "$mavi_i" = unknown ]; then kill -0 "$mavi_p" 2>/dev/null && return 2; mavi_drop; return 0; fi; [ "$mavi_now" = "$mavi_i" ] || { mavi_drop; return 0; }; kill -TERM "$mavi_p" 2>/dev/null; if ! mavi_wait 15; then kill -KILL "$mavi_p" 2>/dev/null; mavi_wait 10 || return 1; fi; mavi_drop; return 0; }; "#,
    r#"mavi_sweep() { for mavi_f in "$mavi_d"/*.agent; do [ -f "$mavi_f" ] || continue; mavi_p=; mavi_t=; mavi_h=; mavi_i=; read -r mavi_p mavi_t mavi_h mavi_i 2>/dev/null <"$mavi_f"; case "$mavi_p" in ""|0*|+*|-*) mavi_p=1 ;; esac; [ "$mavi_p" -gt 1 ] 2>/dev/null || { rm -f "$mavi_f"; continue; }; if [ "$mavi_f" != "$mavi_d/$mavi_conv.agent" ] && [ "$mavi_t" != "$mavi_owner" ]; then [ "$mavi_h" = "$mavi_node" ] && { kill -0 "$mavi_p" 2>/dev/null || mavi_drop; }; continue; fi; mavi_end; case $? in 1) mavi_left=1 ;; 2) mavi_unsure=1 ;; esac; done; }; "#
);

/// The exit code of a start refused because the conversation's earlier agent
/// is still running and could not be stopped.
pub(crate) const EXIT_AGENT_LEFT: i32 = 93;

/// The remote command that starts `agent`. A dropped connection does not end
/// the agent it carried (there is no terminal to hang up, and the host may not
/// notice for hours), so an earlier agent of the same conversation is ended
/// first: two would edit one tree and append to one transcript. Then this
/// one's pid, which `exec` keeps, is recorded. `announce` prints
/// [`REMOTE_UP_MARK`] last, on a line of its own.
pub(crate) fn remote_agent_command(
    dir: &str,
    program: &str,
    args: &[String],
    agent: &RemoteAgent<'_>,
    announce: bool,
) -> String {
    remote_agent_command_with_signin(dir, program, args, agent, announce, None)
}

/// Same as [`remote_agent_command`], optionally waiting on a `0600` named pipe
/// under `~/.waylode-mavi/` for a Mac sign-in token delivered on stdin by
/// [`deliver_mac_signin_token`].
pub(crate) fn remote_agent_command_with_signin(
    dir: &str,
    program: &str,
    args: &[String],
    agent: &RemoteAgent<'_>,
    announce: bool,
    signin_fifo: Option<&str>,
) -> String {
    let up = if announce {
        format!(r"printf '\n%s\n' {REMOTE_UP_MARK}; ")
    } else {
        String::new()
    };
    let signin = signin_fifo
        .map(mac_signin_before_script)
        .unwrap_or_default();
    let before = format!(
        r#"{AGENT_RECORDS}mavi_conv={}; mavi_owner={}; mavi_sweep; [ -z "$mavi_left" ] || {{ echo "The agent that was working in this conversation is still running on this host and could not be stopped, so no second one was started." >&2; exit {EXIT_AGENT_LEFT}; }}; [ -z "$mavi_unsure" ] || echo "Waylode could not tell whether an earlier agent of this conversation is still running on this host." >&2; ( umask 077; mkdir -p "$mavi_d" && chmod 700 "$mavi_d" && mavi_i=$(mavi_id "$$"); printf '%s %s %s %s\n' "$$" "$mavi_owner" "$mavi_node" "${{mavi_i:-unknown}}" >"$mavi_d/.$$" && mv -f "$mavi_d/.$$" "$mavi_d/$mavi_conv.agent" ) 2>/dev/null || echo "Waylode could not record this agent on the host, so it cannot end it if the connection drops." >&2; {signin}{up}"#,
        quote(agent.conversation),
        quote(agent.owner),
    );
    in_sh(&remote_script(dir, &before, program, args))
}

/// Name of the short-lived `0600` FIFO inside `~/.waylode-mavi/` used to pass
/// a Mac sign-in token without ever placing it on argv or in a regular file.
pub(crate) fn mac_signin_fifo_name(nonce: &str) -> String {
    format!("signin-{nonce}.fifo")
}

/// POSIX snippet that creates a `0600` named pipe under `$HOME/.waylode-mavi/`,
/// reads one line into `CLAUDE_CODE_OAUTH_TOKEN`, removes the pipe immediately,
/// and enables `CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1`.
pub(crate) fn mac_signin_before_script(fifo_name: &str) -> String {
    let env_name = crate::runner::mac_signin::TOKEN_ENV;
    format!(
        r#"umask 077; mkdir -p "$mavi_d" && chmod 700 "$mavi_d" || exit 92; mavi_fifo="$mavi_d"/{}; rm -f -- "$mavi_fifo"; mkfifo -m 600 "$mavi_fifo" || exit 92; trap 'rm -f -- "$mavi_fifo"' EXIT; unset {env_name}; IFS= read -r {env_name} <"$mavi_fifo" || {{ rm -f -- "$mavi_fifo"; exit 92; }}; rm -f -- "$mavi_fifo"; trap - EXIT; [ -n "${{{env_name}:-}}" ] || exit 92; export {env_name}; CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1; export CLAUDE_CODE_SUBPROCESS_ENV_SCRUB; "#,
        quote(fifo_name),
    )
}

/// Remote command that waits briefly for the `0600` FIFO to appear, verifies
/// `[ -p "$mavi_fifo" ]` (never writing a regular file), and streams stdin to it.
pub(crate) fn mac_signin_delivery_command(fifo_name: &str) -> String {
    in_sh(&format!(
        r#"mavi_fifo="$HOME/.waylode-mavi"/{}; mavi_k=0; while [ "$mavi_k" -lt 80 ] && [ ! -p "$mavi_fifo" ]; do sleep 0.1 2>/dev/null || sleep 1; mavi_k=$((mavi_k+1)); done; [ -p "$mavi_fifo" ] || exit 92; cat >"$mavi_fifo""#,
        quote(fifo_name),
    ))
}

/// Delivers `token` to `fifo_name` on `host` strictly over stdin of a confined
/// batch `ssh` call. Never places the token in argv, scripts, or environment.
pub(crate) fn deliver_mac_signin_token(
    host: &str,
    fifo_name: &str,
    token: &crate::runner::mac_signin::Token,
) -> Result<(), String> {
    deliver_mac_signin_token_with(&ssh_program()?, host, fifo_name, token)
}

pub(crate) fn deliver_mac_signin_token_with(
    program: &str,
    host: &str,
    fifo_name: &str,
    token: &crate::runner::mac_signin::Token,
) -> Result<(), String> {
    use crate::engine::process::{self, Incomplete};
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    let remote = mac_signin_delivery_command(fifo_name);
    let args = ssh_args(host, &remote);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = process::build_capture_command(
        program,
        &refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    confine_env(&mut cmd);
    let mut payload = zeroize::Zeroizing::new(Vec::with_capacity(token.expose().len() + 1));
    payload.extend_from_slice(token.expose().as_bytes());
    payload.push(b'\n');
    let run = process::run_bounded_capped(
        cmd,
        "ssh",
        Duration::from_secs(20),
        Some(payload.as_slice()),
        4096,
    )
    .map_err(|e| e.message().to_string())?;
    if matches!(run.incomplete, Some(Incomplete::Deadline { .. })) {
        return Err("Timed out delivering Mac sign-in token to the remote host.".into());
    }
    if run.success {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&run.stderr);
    if run.status_code == 255 {
        return Err(classify_probe(Some(255), "", &stderr).1);
    }
    Err("The remote host did not accept the Mac sign-in token.".into())
}

/// Printed by [`remote_end_command`] when the attachments could not be removed.
const UPLOADS_LEFT_MARK: &str = "MAVI_UPLOADS_LEFT";

/// The remote command that ends every agent `owner` started and left running.
/// Exit 1 when one is, or may be, still running. Once none is, the attachment
/// directory `uploads` is removed too.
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
    in_sh(&format!(
        r#"{AGENT_RECORDS}mavi_conv=; mavi_owner={}; mavi_sweep; [ -z "$mavi_left$mavi_unsure" ]{remove}"#,
        quote(owner)
    ))
}

/// How long ending a stopped thread's agents may take: a connection, then the
/// waits of `mavi_end`.
const REMOTE_END_DEADLINE: Duration = Duration::from_secs(18);

/// Ends the agents `owner` left running on `host`. `Err` when the host could
/// not be asked, or could not say that none is left.
pub(crate) fn end_remote_agents(
    host: &str,
    owner: &str,
    uploads: Option<&str>,
) -> Result<(), String> {
    end_remote_agents_with(&ssh_program()?, host, owner, uploads)
}

/// [`end_remote_agents`] with `program` as ssh.
pub(crate) fn end_remote_agents_with(
    program: &str,
    host: &str,
    owner: &str,
    uploads: Option<&str>,
) -> Result<(), String> {
    let (ended, printed, _) = run_remote_with(
        program,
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

/// A random UUID (version 4), for a conversation or a thread on a host.
pub(crate) fn new_uuid() -> Result<String, String> {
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

/// Maximum number of paths returned by [`list_remote_files`].
pub(crate) const MAX_REMOTE_FILE_LIST_PATHS: usize = 10_000;
/// Maximum raw stdout bytes read by [`list_remote_files`] (512 KiB).
pub(crate) const MAX_REMOTE_FILE_LIST_BYTES: usize = 512 * 1024;
/// Maximum raw file bytes read by [`read_remote_file`] (256 KiB).
pub(crate) const MAX_REMOTE_FILE_READ_BYTES: usize = 256 * 1024;

/// Bounded list of remote repository files for SSH `@` mentions.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviRemoteFileList {
    pub files: Vec<String>,
    pub truncated: bool,
    pub total: usize,
}

/// Bounded, secret-redacted remote file preview for SSH threads.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviRemoteFileRead {
    pub path: String,
    pub content: String,
    pub truncated: bool,
    pub size_bytes: usize,
}

/// Remote command that lists files inside the repository top level (or `dir`
/// when outside Git), NUL-separated, skipping `.git/`.
pub(crate) fn remote_list_files_command(dir: &str) -> String {
    in_sh(&format!(
        r#"cd {} || exit 97; {REMOTE_PATH_PREFIX}; LC_ALL=C; export LC_ALL; if top=$(git rev-parse --show-toplevel 2>/dev/null); then cd "$top" || exit 97; git --no-optional-locks ls-files --cached --others --exclude-standard -z 2>/dev/null; else top=$(pwd -P) || exit 97; cd "$top" || exit 97; find . -maxdepth 8 -type f ! -path '*/.git/*' -print0 2>/dev/null; fi"#,
        quoted_dir(dir),
    ))
}

/// Parses NUL-separated paths from [`remote_list_files_command`] into a bounded
/// [`MaviRemoteFileList`]. Pure.
pub(crate) fn parse_remote_file_list(bytes: &[u8], cut: bool) -> MaviRemoteFileList {
    let mut files = Vec::new();
    let mut truncated = cut;
    let mut total = 0usize;
    for chunk in bytes.split(|&b| b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let raw = String::from_utf8_lossy(chunk);
        let rel = raw.strip_prefix("./").unwrap_or(&raw);
        if rel.is_empty() || rel.starts_with('/') || !valid_remote_path(rel) {
            continue;
        }
        total += 1;
        if files.len() < MAX_REMOTE_FILE_LIST_PATHS {
            files.push(rel.to_owned());
        } else {
            truncated = true;
        }
    }
    files.sort();
    files.dedup();
    MaviRemoteFileList {
        files,
        truncated,
        total,
    }
}

/// Lists files in `dir` on `host`, bounded to [`MAX_REMOTE_FILE_LIST_PATHS`]
/// paths and [`MAX_REMOTE_FILE_LIST_BYTES`] bytes.
pub(crate) fn list_remote_files(host: &str, dir: &str) -> Result<MaviRemoteFileList, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    let (ok, bytes, cut) = run_remote(
        host,
        &remote_list_files_command(dir),
        Duration::from_secs(20),
        MAX_REMOTE_FILE_LIST_BYTES,
    )?;
    if !ok && bytes.is_empty() {
        return Err("Couldn't list files on the remote host.".into());
    }
    Ok(parse_remote_file_list(&bytes, cut))
}

/// Remote command that reads at most [`MAX_REMOTE_FILE_READ_BYTES`] + 1 bytes
/// of one regular file inside the repository top level (or `dir` outside Git),
/// refusing any path or symlink escaping the top level (exit 95) or non-regular
/// files (exit 96).
pub(crate) fn remote_read_file_command(dir: &str, path: &str) -> String {
    let cap = MAX_REMOTE_FILE_READ_BYTES + 1;
    in_sh(&format!(
        r#"cd {} || exit 97; {REMOTE_PATH_PREFIX}; LC_ALL=C; export LC_ALL; if top=$(git rev-parse --show-toplevel 2>/dev/null); then :; else top=$(pwd -P) || exit 97; fi; p={}; case "$p" in /*) case "$p" in "$top"/*) p=${{p#"$top"/}} ;; *) exit 95 ;; esac ;; esac; cd "$top" || exit 97; if d=$(cd -P -- "$(dirname -- "$p")" 2>/dev/null && pwd -P); then case "$d/" in "$top"/*) ;; *) exit 95 ;; esac; else exit 95; fi; [ ! -L "$p" ] && [ -f "$p" ] || exit 96; head -c {cap} -- "$p""#,
        quoted_dir(dir),
        quote(path),
    ))
}

/// Reads a bounded, secret-redacted preview of `path` inside `dir` on `host`.
pub(crate) fn read_remote_file(
    host: &str,
    dir: &str,
    path: &str,
) -> Result<MaviRemoteFileRead, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    if !valid_remote_path(path) {
        return Err("That path is not inside the remote repository.".into());
    }
    let (ok, mut bytes, cut) = run_remote(
        host,
        &remote_read_file_command(dir, path),
        Duration::from_secs(20),
        MAX_REMOTE_FILE_READ_BYTES + 1,
    )?;
    if !ok && bytes.is_empty() {
        return Err("Couldn't read that file from the remote host.".into());
    }
    let truncated = cut || bytes.len() > MAX_REMOTE_FILE_READ_BYTES;
    if bytes.len() > MAX_REMOTE_FILE_READ_BYTES {
        bytes.truncate(MAX_REMOTE_FILE_READ_BYTES);
    }
    let size_bytes = bytes.len();
    let content = crate::ledger::redact::vendor_text(&String::from_utf8_lossy(&bytes));
    Ok(MaviRemoteFileRead {
        path: path.to_owned(),
        content,
        truncated,
        size_bytes,
    })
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

/// Runs `remote` on `host` with [`SSH_OPTIONS`] and the environment confined
/// ([`confine_env`]), through the process seam's deadline and output cap: the
/// one spawn path every Mavi read over ssh shares. Returns whether it exited
/// cleanly, its stdout and whether that was cut at `max`.
pub(crate) fn run_remote(
    host: &str,
    remote: &str,
    deadline: Duration,
    max: usize,
) -> Result<(bool, Vec<u8>, bool), String> {
    run_remote_with(&ssh_program()?, host, remote, deadline, max)
}

fn ssh_program() -> Result<String, String> {
    crate::engine::process::find_external_tool("ssh")
        .ok_or_else(|| "ssh is not installed on this computer.".to_string())
}

fn run_remote_with(
    program: &str,
    host: &str,
    remote: &str,
    deadline: Duration,
    max: usize,
) -> Result<(bool, Vec<u8>, bool), String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    let args = ssh_args(host, remote);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    super::worktree::run_capped_with(program, &refs, None, deadline, max, confine_env)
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
    dir: &str,
) -> Result<Option<super::worktree::Fingerprint>, String> {
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    let (ok, bytes, cut) = run_remote(
        host,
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
        path: Option<&str>,
        name: &str,
        sent: &mut u64,
    ) -> Result<super::wire::HostFile, String> {
        use super::wire::HostFile;
        self.copy_with(path, name, sent, |script, bytes| {
            write_remote(host, &in_sh(script), bytes)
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
pub(crate) fn remove_uploads(host: &str, dir: &str) -> Result<(), String> {
    let script = in_sh(&remove_uploads_script(dir));
    match run_remote(host, &script, PROBE_DEADLINE, 4096)? {
        (true, _, _) => Ok(()),
        (false, _, _) => Err("the host did not remove them".into()),
    }
}

/// Runs `remote` on `host` as [`run_remote`] does, with `input` on its stdin,
/// and answers what it printed, or in one sentence why it failed.
fn write_remote(host: &str, remote: &str, input: &[u8]) -> Result<String, String> {
    use crate::engine::process::{self, Incomplete};
    if !valid_host(host) {
        return Err("that is not a host name ssh accepts here.".into());
    }
    let program = process::find_external_tool("ssh")
        .ok_or_else(|| "ssh is not installed on this computer.".to_string())?;
    let args = ssh_args(host, remote);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = process::build_capture_command(
        &program,
        &refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    confine_env(&mut cmd);
    let run =
        process::run_bounded_capped(cmd, "ssh", UPLOAD_DEADLINE, Some(input), MAX_PROBE_OUTPUT)
            .map_err(|e| e.message().to_string())?;
    if matches!(run.incomplete, Some(Incomplete::Deadline { .. })) {
        return Err("the host took too long to answer.".into());
    }
    if run.success {
        return Ok(String::from_utf8_lossy(&run.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&run.stderr);
    if run.status_code == 255 {
        return Err(classify_probe(Some(255), "", &stderr).1);
    }
    let first = stderr.lines().find(|l| !l.trim().is_empty());
    Err(first
        .unwrap_or("the host refused it.")
        .chars()
        .take(300)
        .collect())
}

/// Waylode-managed `known_hosts` file for explicitly confirmed Mavi SSH hosts.
pub(crate) fn mavi_known_hosts_path() -> Option<std::path::PathBuf> {
    crate::path_layout::state_dir().map(|dir| dir.join("mavi-known_hosts"))
}

/// The full ssh argument list for running `remote` on `host`, optionally
/// including a Waylode-managed pinned `known_hosts` file alongside
/// `StrictHostKeyChecking=yes` and all other hardened [`SSH_OPTIONS`].
pub(crate) fn ssh_args_with_known_hosts(
    host: &str,
    remote: &str,
    known_hosts: Option<&Path>,
) -> Vec<String> {
    let mut args: Vec<String> = SSH_OPTIONS.iter().map(|s| (*s).to_owned()).collect();
    if let Some(path) = known_hosts {
        let path_str = path.to_string_lossy();
        if !path_str.is_empty()
            && !path_str.contains('"')
            && !path_str.chars().any(char::is_control)
        {
            args.push("-o".into());
            args.push(format!(
                "UserKnownHostsFile=\"{path_str}\" ~/.ssh/known_hosts ~/.ssh/known_hosts2"
            ));
        }
    }
    args.push("--".into());
    args.push(host.to_owned());
    args.push(remote.to_owned());
    args
}

/// The full ssh argument list for running `remote` on `host`.
pub(crate) fn ssh_args(host: &str, remote: &str) -> Vec<String> {
    let pinned = mavi_known_hosts_path().filter(|p| p.is_file());
    ssh_args_with_known_hosts(host, remote, pinned.as_deref())
}

/// Result of scanning or pinning an SSH host key for Mavi onboarding.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaviHostKeyTrustResult {
    pub host: String,
    pub host_entry: String,
    pub key_type: String,
    pub fingerprint: String,
    pub pinned: bool,
}

/// Scans `host`'s SSH host key via [`crate::runner::hostkey::scan`]. When
/// `expected_fingerprint` is `None`, returns the scanned `SHA256:` fingerprint
/// without writing anything so the UI can ask for explicit user confirmation.
/// When `expected_fingerprint` is `Some(fp)`, verifies an exact match and pins
/// the key into Waylode's managed `mavi-known_hosts` file (`0600`).
pub(crate) fn trust_ssh_host(
    host: &str,
    expected_fingerprint: Option<&str>,
) -> Result<MaviHostKeyTrustResult, String> {
    let ssh = std::path::PathBuf::from(ssh_program()?);
    let known_hosts = mavi_known_hosts_path().ok_or_else(|| {
        "Cannot resolve Waylode's state folder for pinned SSH host keys.".to_string()
    })?;
    trust_ssh_host_with(&ssh, &known_hosts, host, expected_fingerprint)
}

pub(crate) fn trust_ssh_host_with(
    ssh_path: &Path,
    known_hosts_path: &Path,
    host: &str,
    expected_fingerprint: Option<&str>,
) -> Result<MaviHostKeyTrustResult, String> {
    use crate::engine::process;
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cfg_cmd = process::build_capture_command(
        &ssh_path.to_string_lossy(),
        &["-G", "--", host],
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    confine_env(&mut cfg_cmd);
    let config_stdout = process::run_bounded_capped(
        cfg_cmd,
        "ssh",
        Duration::from_secs(10),
        None,
        MAX_PROBE_OUTPUT,
    )
    .ok()
    .filter(|r| r.success)
    .map(|r| r.stdout)
    .unwrap_or_default();

    let values = crate::runner::ssh::config_values(&config_stdout);
    let resolved_host = values
        .get("hostname")
        .filter(|h| !h.is_empty())
        .cloned()
        .unwrap_or_else(|| host.to_owned());
    let port = values
        .get("port")
        .filter(|p| !p.is_empty())
        .cloned()
        .unwrap_or_else(|| "22".to_owned());

    let host_entry =
        crate::runner::hostkey::known_hosts_name(&config_stdout, &resolved_host, &port)
            .map_err(|e| e.message)?;
    let env = crate::runner::ssh::SshEnv {
        ssh: ssh_path.to_path_buf(),
        config_file: None,
        known_hosts_file: None,
        control_dir: None,
    };
    let scanned = crate::runner::hostkey::scan(&env, &config_stdout, &resolved_host, &port)
        .map_err(|e| e.message)?;

    let Some(expected) = expected_fingerprint
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(MaviHostKeyTrustResult {
            host: host.to_owned(),
            host_entry,
            key_type: scanned.key_type,
            fingerprint: scanned.fingerprint,
            pinned: false,
        });
    };

    if expected != scanned.fingerprint {
        return Err(format!(
            "The host key fingerprint changed during verification (expected {expected}, got {}). Nothing was pinned.",
            scanned.fingerprint
        ));
    }

    pin_host_key_line(
        known_hosts_path,
        &host_entry,
        &scanned.key_type,
        &scanned.key_b64,
    )?;

    Ok(MaviHostKeyTrustResult {
        host: host.to_owned(),
        host_entry,
        key_type: scanned.key_type,
        fingerprint: scanned.fingerprint,
        pinned: true,
    })
}

fn pin_host_key_line(
    known_hosts_path: &Path,
    host_entry: &str,
    key_type: &str,
    key_b64: &str,
) -> Result<(), String> {
    if let Some(parent) = known_hosts_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create state directory for known_hosts: {e}"))?;
    }
    let existing = match std::fs::read_to_string(known_hosts_path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read pinned known_hosts: {err}")),
    };
    let new_line = crate::runner::hostkey::named_key_line(host_entry, key_type, key_b64);
    let mut already_present = false;
    for line in existing.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if let [entry, kt, kb, ..] = parts[..] {
            if entry == host_entry && kt == key_type {
                if kb != key_b64 {
                    return Err(format!(
                        "A different {key_type} host key is already pinned for {host_entry}. Remove the old pin manually before trusting a new key."
                    ));
                }
                already_present = true;
            }
        }
    }
    if !already_present {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(known_hosts_path)
            .map_err(|e| format!("Could not open pinned known_hosts for writing: {e}"))?;
        if !existing.is_empty() && !existing.ends_with('\n') {
            file.write_all(b"\n")
                .map_err(|e| format!("Could not write pinned known_hosts: {e}"))?;
        }
        writeln!(file, "{new_line}")
            .map_err(|e| format!("Could not write pinned known_hosts: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ =
                std::fs::set_permissions(known_hosts_path, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(())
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

/// Probe script that verifies `dir` exists, checks whether `binary` is on the
/// remote PATH, and checks whether `dir` is inside a Git repository.
pub(crate) fn probe_script_for(dir: &str, binary: &str) -> String {
    in_sh(&format!(
        "cd {} 2>/dev/null || {{ echo {PROBE_SCRIPT_MARK_DIR}; exit 0; }}; {REMOTE_PATH_PREFIX}; \
         command -v {} >/dev/null 2>&1 && echo {PROBE_SCRIPT_MARK_AGENT}; \
         git rev-parse --show-toplevel 2>/dev/null || echo {PROBE_SCRIPT_MARK_REPO}",
        quoted_dir(dir),
        quote(binary),
    ))
}

/// What to do about a host key that is not the accepted one. It names the
/// `known_hosts` line ssh did, because an alias or a port can file the key under
/// another name than the one typed here.
fn changed_key_message(stderr: &str) -> String {
    let entry = stderr
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("Offending "))
        .find_map(|l| l.split_once(" key in "))
        .map(|(_, at)| {
            at.trim_end_matches('\r')
                .chars()
                .take(300)
                .collect::<String>()
        })
        .unwrap_or_else(|| "in known_hosts".to_owned());
    format!(
        "The host key is not the one you accepted before. The host may have been reinstalled, or someone may be intercepting the connection. Verify the new fingerprint with its administrator before removing anything. Then remove the old entry ({entry}) and connect once from a terminal."
    )
}

/// Turns what ssh printed into a typed answer. Pure, so every branch is tested.
pub(crate) fn classify_probe(
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> (MaviProbeKind, String, Option<String>) {
    classify_probe_for(exit, stdout, stderr, "Claude Code")
}

pub(crate) fn classify_probe_for(
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
    agent_label: &str,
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
                "The host key is unknown. Verify and trust it here, or connect once from a terminal.".into(),
                None,
            );
        }
        if err.contains("permission denied") || err.contains("too many authentication failures") {
            return (
                MaviProbeKind::AuthFailed,
                "ssh could not sign in without a prompt. Add your key to ssh-agent or ~/.ssh/config.".into(),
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
        return (
            MaviProbeKind::AgentMissing,
            format!("{agent_label} is not installed on the host, or not on its PATH."),
            None,
        );
    }
    if stdout.contains(PROBE_SCRIPT_MARK_REPO) {
        return (
            MaviProbeKind::NotARepo,
            "The directory is not in a Git repository. Mavi can still run there, without change tracking.".into(),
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

/// Asks the host whether `binary` (`agent_label`) can run in `dir`, within
/// [`PROBE_DEADLINE`].
pub(crate) fn probe_for(host: &str, dir: &str, binary: &str, agent_label: &str) -> MaviProbe {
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
    if binary.trim().is_empty() || binary.chars().any(char::is_control) {
        return done(
            MaviProbeKind::Failed,
            "That agent binary name cannot be probed over ssh.".into(),
            None,
        );
    }
    use crate::engine::process::{self, Incomplete};
    let Some(program) = process::find_external_tool("ssh") else {
        return done(
            MaviProbeKind::SshMissing,
            "ssh is not installed on this computer.".into(),
            None,
        );
    };
    // Through the process seam: its deadline stops ssh (and anything it
    // started), and both streams are capped.
    let args = ssh_args(host, &probe_script_for(dir, binary));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = process::build_capture_command(
        &program,
        &refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    confine_env(&mut cmd);
    let run = match process::run_bounded_capped(cmd, "ssh", PROBE_DEADLINE, None, MAX_PROBE_OUTPUT)
    {
        Ok(run) => run,
        Err(e) => {
            return done(
                MaviProbeKind::Failed,
                format!("Could not start ssh: {}", e.message()),
                None,
            )
        }
    };
    if matches!(run.incomplete, Some(Incomplete::Deadline { .. })) {
        return done(
            MaviProbeKind::Timeout,
            "The host took too long to answer.".into(),
            None,
        );
    }
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let code = (run.signal.is_none() && run.status_code >= 0).then_some(run.status_code);
    let (kind, message, root) = classify_probe_for(code, &stdout, &stderr, agent_label);
    done(kind, message, root)
}

/// The environment names an ssh child keeps; every other one is cleared
/// before Mavi starts ssh (spec 004 D7, [T-06]). ssh sends a local variable
/// to the host when the person's config names it in `SendEnv`, and a list
/// option cannot be cleared from the command line: `-o SendEnv=-*` removes
/// only names already listed, and the config files, `Match` blocks for the
/// command or session type, and a jump host's own block are read after it
/// (checked with `ssh -G` on OpenSSH 10.5). With the environment cleared there
/// is nothing secret left to send, wherever `SendEnv` was written.
///
/// Kept: what ssh and a `ProxyCommand` need to find programs and the agent
/// (`PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TMPDIR`, `SSH_AUTH_SOCK`) and the
/// locale macOS sends by default. A `ProxyCommand` that needs another variable
/// (an `AWS_PROFILE`, say) has to set it in the ssh config.
pub(crate) const SSH_ENV_KEEP: [&str; 10] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
];

/// What Windows' own `ssh.exe` needs besides [`SSH_ENV_KEEP`]: Winsock does
/// not start without `SystemRoot`, the system `ssh_config` lives under
/// `ProgramData`, the user's `.ssh` under `USERPROFILE`, and a `ProxyCommand`
/// runs through `ComSpec`. None of them carries a secret.
#[cfg(windows)]
const PLATFORM_ENV_KEEP: &[&str] = &[
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "USERNAME",
    "USERDOMAIN",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    // Set by `look_on_path_alone`; without it `ProxyCommand`'s `cmd.exe` looks
    // for a program in the current folder first.
    crate::engine::process::NOT_IN_CURRENT_FOLDER,
];
#[cfg(not(windows))]
const PLATFORM_ENV_KEEP: &[&str] = &[];

/// Every name an ssh child keeps on this platform.
pub(crate) fn kept_env_names() -> impl Iterator<Item = &'static str> {
    SSH_ENV_KEEP.iter().chain(PLATFORM_ENV_KEEP.iter()).copied()
}

/// Clears `command`'s environment down to [`kept_env_names`]. A value the
/// command sets explicitly (the extended `PATH`) wins over the inherited one.
/// Every Mavi ssh spawn calls this last, so nothing set before it survives.
pub(crate) fn confine_env(command: &mut std::process::Command) {
    let explicit: std::collections::HashMap<std::ffi::OsString, std::ffi::OsString> = command
        .get_envs()
        .filter_map(|(name, value)| value.map(|v| (name.to_os_string(), v.to_os_string())))
        .collect();
    command.env_clear();
    for name in kept_env_names() {
        let value = explicit
            .get(std::ffi::OsStr::new(name))
            .cloned()
            .or_else(|| std::env::var_os(name));
        if let Some(value) = value {
            command.env(name, value);
        }
    }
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
        owner: "11111111-1111-4111-8111-111111111111",
    };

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
        let cmd = remote_agent_command("/srv/app", "claude", &[], &AGENT, true);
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
            remote_agent_command("/srv/app", "claude", &[], &AGENT, true),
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
        let k = |exit, out: &str, err: &str| classify_probe(exit, out, err).0;
        assert_eq!(
            k(Some(255), "", "Host key verification failed."),
            MaviProbeKind::HostKey
        );
        assert_eq!(
            k(Some(255), "", "me@x: Permission denied (publickey)."),
            MaviProbeKind::AuthFailed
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
        let (kind, _, root) = classify_probe(Some(0), "MAVI_AGENT_OK\n/srv/app\n", "");
        assert_eq!(kind, MaviProbeKind::Ok);
        assert_eq!(root.as_deref(), Some("/srv/app"));
    }

    /// A changed key is not an unknown one: ssh prints both lines for it, and
    /// connecting from a terminal is refused too until the old entry is gone.
    #[test]
    fn a_changed_host_key_is_told_apart_from_an_unknown_one() {
        let changed = "@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n@@@@@\nOffending ECDSA key in /home/me/.ssh/known_hosts:12\nHost key verification failed.\n";
        let (kind, message, _) = classify_probe(Some(255), "", changed);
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
        );
        assert_eq!(kind, MaviProbeKind::HostKey);
        assert!(
            message.contains("unknown") && !message.contains("changed"),
            "{message}"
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
            let (kind, message, _) = classify_probe(exit, out, err);
            assert_eq!(kind, MaviProbeKind::Failed, "{message}");
            assert!(message.ends_with(said), "{message}");
        }
        let long = "x".repeat(5000);
        assert!(classify_probe(Some(1), "", &long).1.len() < 400);
        assert_eq!(
            classify_probe(Some(1), "MAVI_NO_DIR\n", "").0,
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
                std::fs::write(&path, body).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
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
            use std::io::BufRead;
            let dir = self.base.path().to_str().unwrap().to_owned();
            let mut command =
                self.command(&remote_agent_command(&dir, "agent", &[], agent, announce));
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
            panic!("the agent did not start: {before:?}");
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
            .command(&remote_agent_command(&dir, "agent", &[], &AGENT, true))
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
        let (ok, out, _) = run_remote(&host, &in_sh(make), deadline, 4096).unwrap();
        assert!(ok, "could not make the repository");
        let dir = String::from_utf8_lossy(&out).trim().to_owned();
        assert!(dir.starts_with("/tmp/mavi-live."), "{dir}");
        let before = remote_fingerprint(&host, &dir)
            .unwrap()
            .expect("a repository");
        assert_eq!(
            before.paths.keys().collect::<Vec<_>>(),
            vec![&format!("{dir}/a b.txt")]
        );
        let (ok, _, _) = run_remote(
            &host,
            &in_sh(&format!(
                "cd {} && printf 'n\\n' > new.txt && printf 'c\\n' >> 'a b.txt'",
                quote(&dir)
            )),
            deadline,
            4096,
        )
        .unwrap();
        assert!(ok);
        let after = remote_fingerprint(&host, &dir).unwrap().unwrap();
        let moved: Vec<_> = super::super::worktree::moved(&before, &after)
            .into_iter()
            .map(|m| (m.path, m.code))
            .collect();
        let resume =
            super::super::history::load_remote(&host, &dir, "00000000-0000-4000-8000-000000000000");
        let _ = run_remote(
            &host,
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

    #[test]
    fn ssh_args_with_known_hosts_preserves_security_options_and_pins_file() {
        let kh = Path::new("/tmp/waylode/mavi-known_hosts");
        let args = ssh_args_with_known_hosts("devbox", "echo ok", Some(kh));
        for required in [
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ClearAllForwardings=yes",
            "ForwardAgent=no",
            "ForwardX11=no",
            "PermitLocalCommand=no",
        ] {
            assert!(
                args.iter().any(|a| a == required),
                "missing required SSH option {required}: {args:?}"
            );
        }
        assert!(
            args.iter().any(|a| {
                a == r#"UserKnownHostsFile="/tmp/waylode/mavi-known_hosts" ~/.ssh/known_hosts ~/.ssh/known_hosts2"#
            }),
            "missing pinned UserKnownHostsFile: {args:?}"
        );
        let sep = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[sep + 1], "devbox");
        assert_eq!(args[sep + 2], "echo ok");
    }

    #[test]
    fn probe_script_for_checks_requested_backend_binary() {
        for bin in ["claude", "codex", "manvi", "my-acp-agent"] {
            let script = probe_script_for("/srv/app", bin);
            assert!(
                script.contains(&format!(r"command -v '\''{bin}'\''")),
                "probe_script_for({bin}) should check quoted binary: {script}"
            );
        }
        let (kind, msg, _) = classify_probe_for(Some(0), "", "", "Codex");
        assert_eq!(kind, MaviProbeKind::AgentMissing);
        assert!(msg.contains("Codex"), "{msg}");
    }

    #[test]
    fn parse_remote_file_list_filters_traversal_and_caps_count() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"./src/main.rs\0../etc/passwd\0/abs/path\0Cargo.toml\0");
        let list = parse_remote_file_list(&raw, false);
        assert_eq!(list.files, vec!["Cargo.toml", "src/main.rs"]);
        assert!(!list.truncated);
        assert_eq!(list.total, 2);

        let mut huge = Vec::new();
        for i in 0..(MAX_REMOTE_FILE_LIST_PATHS + 5) {
            huge.extend_from_slice(format!("f{i}.rs\0").as_bytes());
        }
        let capped = parse_remote_file_list(&huge, false);
        assert_eq!(capped.files.len(), MAX_REMOTE_FILE_LIST_PATHS);
        assert!(capped.truncated);
        assert_eq!(capped.total, MAX_REMOTE_FILE_LIST_PATHS + 5);
    }

    #[cfg(unix)]
    #[test]
    fn remote_list_and_read_file_commands_enforce_containment_and_bounds() {
        let base = tempfile::tempdir().unwrap();
        let repo = base.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        let outside = base.path().join("secret.txt");
        std::fs::write(&outside, "TOP_SECRET").unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("src/escape.txt")).unwrap();

        let dir = repo.to_string_lossy().into_owned();
        let list_out = Command::new("sh")
            .args(["-c", &remote_list_files_command(&dir)])
            .output_locked()
            .unwrap();
        assert!(list_out.status.success());
        let listed = parse_remote_file_list(&list_out.stdout, false);
        assert!(listed.files.contains(&"src/lib.rs".to_string()));

        let read_ok = Command::new("sh")
            .args(["-c", &remote_read_file_command(&dir, "src/lib.rs")])
            .output_locked()
            .unwrap();
        assert!(read_ok.status.success());
        assert_eq!(String::from_utf8_lossy(&read_ok.stdout), "pub fn ok() {}\n");

        // Absolute path outside repo fails closed with exit 95.
        let read_outside = Command::new("sh")
            .args([
                "-c",
                &remote_read_file_command(&dir, &outside.to_string_lossy()),
            ])
            .output_locked()
            .unwrap();
        assert_eq!(read_outside.status.code(), Some(95));
        assert!(read_outside.stdout.is_empty());

        // Symlink inside repo fails closed with exit 96.
        let read_symlink = Command::new("sh")
            .args(["-c", &remote_read_file_command(&dir, "src/escape.txt")])
            .output_locked()
            .unwrap();
        assert!(!read_symlink.status.success());
        assert!(read_symlink.stdout.is_empty());

        // Path traversal rejected before ssh even runs.
        assert!(!valid_remote_path("../etc/passwd"));
        assert!(read_remote_file("devbox", &dir, "../etc/passwd").is_err());
    }

    #[test]
    fn mac_signin_fifo_scripts_never_carry_token_and_require_fifo() {
        let fifo = mac_signin_fifo_name("11111111-1111-4111-8111-111111111111");
        let before = mac_signin_before_script(&fifo);
        assert!(before.contains("mkfifo -m 600"), "{before}");
        assert!(
            before.contains("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB=1"),
            "{before}"
        );
        assert!(
            before.contains(crate::runner::mac_signin::TOKEN_ENV),
            "{before}"
        );

        let deliver = mac_signin_delivery_command(&fifo);
        assert!(deliver.contains("[ -p \"$mavi_fifo\" ]"), "{deliver}");
        assert!(deliver.contains("cat >\"$mavi_fifo\""), "{deliver}");

        let token =
            crate::runner::mac_signin::Token::new("sk-ant-oat01-test-token-value-1234567890")
                .expect("valid setup token");
        assert_eq!(format!("{token:?}"), "Token(redacted)");
    }

    #[cfg(unix)]
    #[test]
    fn trust_ssh_host_requires_explicit_confirmation_and_pins_key() {
        use std::os::unix::fs::PermissionsExt as _;

        let base = tempfile::tempdir().unwrap();
        let bin_dir = base.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let fake_ssh = bin_dir.join("ssh");
        let fake_keyscan = bin_dir.join("ssh-keyscan");
        let key_b64 = "AAAAC3NzaC1lZDI1NTE5AAAAIMockKeyDataForMaviSshTrustTest1234567890AB";

        std::fs::write(
            &fake_ssh,
            "#!/bin/sh\nprintf 'hostname devbox.internal\\nport 2222\\n'\n",
        )
        .unwrap();
        std::fs::write(
            &fake_keyscan,
            format!("#!/bin/sh\nprintf 'devbox.internal ssh-ed25519 {key_b64}\\n'\n"),
        )
        .unwrap();
        for p in [&fake_ssh, &fake_keyscan] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let known_hosts = base.path().join("mavi-known_hosts");

        // Step 1: scan without confirmation writes nothing.
        let scanned = trust_ssh_host_with(&fake_ssh, &known_hosts, "devbox", None).unwrap();
        assert!(!scanned.pinned);
        assert_eq!(scanned.host_entry, "[devbox.internal]:2222");
        assert!(scanned.fingerprint.starts_with("SHA256:"));
        assert!(!known_hosts.exists());

        // Step 2: wrong fingerprint fails closed and writes nothing.
        let mismatch = trust_ssh_host_with(
            &fake_ssh,
            &known_hosts,
            "devbox",
            Some("SHA256:wrongfingerprint"),
        );
        assert!(mismatch.is_err());
        assert!(!known_hosts.exists());

        // Step 3: exact fingerprint confirmation pins the key with mode 0600.
        let pinned = trust_ssh_host_with(
            &fake_ssh,
            &known_hosts,
            "devbox",
            Some(&scanned.fingerprint),
        )
        .unwrap();
        assert!(pinned.pinned);
        assert!(known_hosts.is_file());
        let contents = std::fs::read_to_string(&known_hosts).unwrap();
        assert!(contents.contains(&format!("[devbox.internal]:2222 ssh-ed25519 {key_b64}")));
        let mode = std::fs::metadata(&known_hosts)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
