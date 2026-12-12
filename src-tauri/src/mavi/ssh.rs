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

/// Classifies a Mavi SSH process exit using the shared
/// [`crate::runner::transport::supervisor::classify_disconnect`] classifier.
///
/// Only OpenSSH transport exit code `255` represents an SSH-level disconnect;
/// other exit codes belong to the remote agent process.
pub(crate) fn classify_mavi_ssh_disconnect(
    exit_code: Option<i32>,
    stderr_tail: &[String],
) -> Option<crate::runner::transport::supervisor::DisconnectCause> {
    if exit_code != Some(255) {
        return None;
    }
    let combined = stderr_tail.join("\n");
    Some(crate::runner::transport::supervisor::classify_disconnect(
        &combined, exit_code,
    ))
}

/// Feeds a Mavi SSH disconnect into [`crate::runner::transport::supervisor::MachineSupervisor::on_disconnect`]
/// so Mavi SSH sessions enforce the same anti-fail2ban auth backoff (`2m -> 5m -> 10m`)
/// and host-key refusal rules as remote runners.
pub(crate) fn evaluate_mavi_ssh_disconnect(
    supervisor: &mut crate::runner::transport::supervisor::MachineSupervisor,
    exit_code: Option<i32>,
    stderr_tail: &[String],
    now_ms: u64,
) -> Option<crate::runner::transport::supervisor::ReconnectDecision> {
    let cause = classify_mavi_ssh_disconnect(exit_code, stderr_tail)?;
    Some(supervisor.on_disconnect(cause, now_ms))
}

/// Minimum time a reconnected SSH child must stay alive before consecutive
/// reconnect attempts reset to zero. Kept well above `ConnectTimeout=10` so
/// failed connection attempts and rapid crash loops still exhaust retries.
pub(crate) const SSH_RECONNECT_STABLE_AFTER: Duration = Duration::from_secs(30);

/// Returns `true` when an SSH process exit looks like a transient transport,
/// network, or VPN drop rather than a remote agent exit or permanent auth/host-key
/// refusal.
pub(crate) fn is_transient_ssh_disconnect(exit_code: Option<i32>, stderr_tail: &[String]) -> bool {
    matches!(
        classify_mavi_ssh_disconnect(exit_code, stderr_tail),
        Some(
            crate::runner::transport::supervisor::DisconnectCause::NetworkDrop
                | crate::runner::transport::supervisor::DisconnectCause::SilentLineTimeout
        )
    )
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

/// The POSIX script that runs `program args…` in `dir`.
pub(crate) fn remote_script(dir: &str, program: &str, args: &[String]) -> String {
    let mut script = format!(
        "cd {} || exit 97; {REMOTE_PATH_PREFIX}; exec {}",
        quoted_dir(dir),
        quote(program)
    );
    for arg in args {
        script.push(' ');
        script.push_str(&quote(arg));
    }
    script
}

/// The remote command (for ssh) that runs `program args…` in `dir`.
pub(crate) fn remote_command(dir: &str, program: &str, args: &[String]) -> String {
    in_sh(&remote_script(dir, program, args))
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
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    let program = crate::engine::process::find_external_tool("ssh")
        .ok_or_else(|| "ssh is not installed on this computer.".to_string())?;
    let args = ssh_args(host, remote, true);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    super::worktree::run_capped_with(&program, &refs, None, deadline, max, confine_env)
}

/// Maximum size of a single file staged onto a remote SSH host (20 MiB).
pub(crate) const MAX_STAGED_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// Maximum cumulative size of all files staged in a single turn (50 MiB).
pub(crate) const MAX_STAGED_TURN_BYTES: u64 = 50 * 1024 * 1024;
/// Transfer timeout for staging one attachment over SSH.
pub(crate) const STAGE_DEADLINE: Duration = Duration::from_secs(30);
/// Best-effort timeout for cleaning up a remote session's staging directory.
pub(crate) const CLEANUP_DEADLINE: Duration = Duration::from_secs(10);
const MAX_STAGE_OUTPUT: usize = 8 * 1024;
const REMOTE_STAGING_ROOT: &str = "/tmp/mavi-attachments";

/// Builds the private per-session remote staging directory path under
/// `/tmp/mavi-attachments/<session_id>`.
pub(crate) fn remote_staging_dir(session_id: &str) -> Result<String, String> {
    let trimmed = session_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("Invalid session id for remote attachment staging.".into());
    }
    Ok(format!("{REMOTE_STAGING_ROOT}/{trimmed}"))
}

/// Sanitizes an attachment filename into a safe POSIX basename with no path
/// separators, traversal segments, leading dots, or shell metacharacters.
pub(crate) fn sanitize_staged_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name).trim();
    let mut cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while cleaned.starts_with('.') {
        cleaned.remove(0);
    }
    if cleaned.len() > 120 {
        cleaned.truncate(120);
    }
    let cleaned = cleaned.trim_matches('_');
    if cleaned.is_empty() {
        "attachment".to_owned()
    } else {
        cleaned.to_owned()
    }
}

/// Builds the remote path for one staged attachment using a unique prefix and
/// sanitized basename inside the session's staging directory.
pub(crate) fn remote_staged_path(
    staging_dir: &str,
    unique_prefix: &str,
    display_name: &str,
) -> Result<String, String> {
    if !staging_dir.starts_with(&format!("{REMOTE_STAGING_ROOT}/"))
        || staging_dir.contains("..")
        || staging_dir.chars().any(char::is_control)
    {
        return Err("Invalid remote staging directory.".into());
    }
    let prefix: String = unique_prefix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    let prefix = if prefix.is_empty() {
        "att".to_owned()
    } else {
        prefix
    };
    let safe_name = sanitize_staged_filename(display_name);
    Ok(format!("{staging_dir}/{prefix}-{safe_name}"))
}

/// Builds the POSIX script wrapped in [`in_sh`] that creates `staging_dir`
/// with `0700` permissions and writes stdin bytes into `remote_file`.
pub(crate) fn remote_stage_command(staging_dir: &str, remote_file: &str) -> String {
    let script = format!(
        "umask 077 && mkdir -p -- {dir} && chmod 0700 -- {dir} && cat > {file}",
        dir = quote(staging_dir),
        file = quote(remote_file),
    );
    in_sh(&script)
}

/// Builds the POSIX script wrapped in [`in_sh`] that removes a session's
/// remote staging directory under `/tmp/mavi-attachments/`.
pub(crate) fn remote_cleanup_command(staging_dir: &str) -> Result<String, String> {
    let expected_prefix = format!("{REMOTE_STAGING_ROOT}/");
    if !staging_dir.starts_with(&expected_prefix)
        || staging_dir.len() <= expected_prefix.len()
        || staging_dir.contains("..")
        || staging_dir.chars().any(char::is_control)
    {
        return Err("Refusing to clean up path outside /tmp/mavi-attachments/.".into());
    }
    Ok(in_sh(&format!("rm -rf -- {}", quote(staging_dir))))
}

/// Runs `remote` on `host` with [`SSH_OPTIONS`], confined environment, a
/// bounded deadline, and `stdin_bytes` streamed to the remote command's stdin.
pub(crate) fn run_remote_with_stdin(
    host: &str,
    remote: &str,
    stdin_bytes: &[u8],
    deadline: Duration,
    max_output: usize,
) -> Result<(bool, Vec<u8>, Vec<u8>), String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    let program = crate::engine::process::find_external_tool("ssh")
        .ok_or_else(|| "ssh is not installed on this computer.".to_string())?;
    // A bounded upload is a batch-style call, so it may reuse a warm master.
    let args = ssh_args(host, remote, true);
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let mut cmd = crate::engine::process::build_capture_command(
        &program,
        &refs,
        None,
        &[("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0")],
        path_var.as_deref(),
        home.as_deref(),
    );
    confine_env(&mut cmd);
    let run = crate::engine::process::run_bounded_capped(
        cmd,
        "ssh",
        deadline,
        Some(stdin_bytes),
        max_output,
    )
    .map_err(|e| format!("Could not run ssh: {}", e.message()))?;
    match &run.incomplete {
        None | Some(crate::engine::process::Incomplete::OverCap(_)) => {
            Ok((run.success, run.stdout, run.stderr))
        }
        Some(crate::engine::process::Incomplete::Deadline { .. }) => Err(format!(
            "Uploading attachment over SSH took longer than {}s.",
            deadline.as_secs()
        )),
        Some(other) => Err(format!("ssh output {}", other.describe())),
    }
}

/// Stages raw bytes onto `host` under `/tmp/mavi-attachments/<session_id>/`
/// with `0700` directory permissions and `0600` file permissions.
pub(crate) fn stage_bytes(
    host: &str,
    session_id: &str,
    bytes: &[u8],
    display_name: &str,
    unique_prefix: &str,
    deadline: Duration,
) -> Result<(String, u64), String> {
    let size = bytes.len() as u64;
    if size > MAX_STAGED_FILE_BYTES {
        return Err(format!(
            "Attachment {display_name} exceeds the {} MiB SSH upload limit.",
            MAX_STAGED_FILE_BYTES / (1024 * 1024)
        ));
    }
    let staging_dir = remote_staging_dir(session_id)?;
    let remote_file = remote_staged_path(&staging_dir, unique_prefix, display_name)?;
    let remote_cmd = remote_stage_command(&staging_dir, &remote_file);
    let (ok, _stdout, stderr) =
        run_remote_with_stdin(host, &remote_cmd, bytes, deadline, MAX_STAGE_OUTPUT)?;
    if !ok {
        let detail = String::from_utf8_lossy(&stderr);
        let first = detail
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("remote write failed");
        let snippet: String = first.chars().take(240).collect();
        return Err(format!(
            "Couldn't stage attachment {display_name} on {host}: {snippet}"
        ));
    }
    Ok((remote_file, size))
}

/// Reads a local regular file (bounded by [`MAX_STAGED_FILE_BYTES`]) and stages
/// it onto `host` under `/tmp/mavi-attachments/<session_id>/`.
pub(crate) fn stage_file(
    host: &str,
    session_id: &str,
    local_path: &Path,
    display_name: &str,
    unique_prefix: &str,
    deadline: Duration,
) -> Result<(String, u64), String> {
    let file = std::fs::File::open(local_path)
        .map_err(|e| format!("Couldn't read attachment {display_name}: {e}"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("Couldn't inspect attachment {display_name}: {e}"))?;
    if meta.is_dir() {
        return Err(
            "Directory attachments are not supported on remote SSH threads; attach individual files instead."
                .into(),
        );
    }
    if !meta.is_file() {
        return Err(format!(
            "Attachment {display_name} is not a regular file and cannot be staged over SSH."
        ));
    }
    if meta.len() > MAX_STAGED_FILE_BYTES {
        return Err(format!(
            "Attachment {display_name} exceeds the {} MiB SSH upload limit.",
            MAX_STAGED_FILE_BYTES / (1024 * 1024)
        ));
    }
    let cap = usize::try_from(meta.len()).unwrap_or(MAX_STAGED_FILE_BYTES as usize);
    let mut buf = Vec::with_capacity(cap);
    file.take(MAX_STAGED_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Couldn't read attachment {display_name}: {e}"))?;
    if buf.len() as u64 > MAX_STAGED_FILE_BYTES {
        return Err(format!(
            "Attachment {display_name} exceeds the {} MiB SSH upload limit.",
            MAX_STAGED_FILE_BYTES / (1024 * 1024)
        ));
    }
    stage_bytes(
        host,
        session_id,
        &buf,
        display_name,
        unique_prefix,
        deadline,
    )
}

/// Removes a session's remote staging directory best-effort over SSH.
pub(crate) fn cleanup_staging_dir(host: &str, session_id: &str) -> Result<(), String> {
    let staging_dir = remote_staging_dir(session_id)?;
    let cmd = remote_cleanup_command(&staging_dir)?;
    let (ok, _, _) = run_remote(host, &cmd, CLEANUP_DEADLINE, MAX_STAGE_OUTPUT)?;
    if !ok {
        return Err(format!(
            "Remote staging cleanup exited non-zero for {staging_dir}."
        ));
    }
    Ok(())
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

/// The fingerprint of the worktree at `dir` on `host`, dispatching through
/// `RemoteControlPlane` when `host` has an open daemon RPC stream advertising
/// `mavi.fingerprint`, and falling back to strict SSH otherwise. `None` when
/// the directory is not in a Git repository.
pub(crate) fn remote_fingerprint(
    host: &str,
    dir: &str,
) -> Result<Option<super::worktree::Fingerprint>, String> {
    remote_fingerprint_with_control_plane(
        crate::runner::control_plane::RemoteControlPlane::global(),
        host,
        dir,
    )
}

/// Testable variant of [`remote_fingerprint`] parameterized over
/// [`crate::runner::control_plane::RemoteControlPlane`].
pub(crate) fn remote_fingerprint_with_control_plane(
    control_plane: &crate::runner::control_plane::RemoteControlPlane,
    host: &str,
    dir: &str,
) -> Result<Option<super::worktree::Fingerprint>, String> {
    if !valid_remote_dir(dir) {
        return Err("Give the remote directory as an absolute or ~/ path.".into());
    }
    if let Some(client) = control_plane.client_supporting(host, "mavi.fingerprint") {
        if let Ok(result) = client.mavi_fingerprint(dir) {
            if !result.is_git_repo {
                return Ok(None);
            }
            let paths = result
                .paths
                .into_iter()
                .map(|(path, state)| {
                    (
                        path,
                        super::worktree::State {
                            code: state.code,
                            len: state.len,
                            mtime_ns: state.mtime_ns,
                        },
                    )
                })
                .collect();
            return Ok(Some(super::worktree::Fingerprint {
                paths,
                partial: result.partial,
            }));
        }
    }
    let (ok, bytes, cut) = run_remote(
        host,
        &in_sh(&remote_fingerprint_or_no_repo_script(dir)),
        REMOTE_STATUS_DEADLINE,
        super::worktree::MAX_REMOTE_STATUS_BYTES,
    )?;
    parse_remote_fingerprint_answer(ok, &bytes, cut)
}

/// Reads one path's diff against `HEAD` on `host`, dispatching through
/// `RemoteControlPlane` when `host` has an open daemon RPC stream advertising
/// `mavi.file_diff`, and falling back to strict SSH otherwise.
pub(crate) fn remote_file_diff(
    host: &str,
    dir: &str,
    path: &str,
) -> Result<(String, bool), String> {
    remote_file_diff_with_control_plane(
        crate::runner::control_plane::RemoteControlPlane::global(),
        host,
        dir,
        path,
    )
}

/// Testable variant of [`remote_file_diff`] parameterized over
/// [`crate::runner::control_plane::RemoteControlPlane`].
pub(crate) fn remote_file_diff_with_control_plane(
    control_plane: &crate::runner::control_plane::RemoteControlPlane,
    host: &str,
    dir: &str,
    path: &str,
) -> Result<(String, bool), String> {
    if !valid_remote_path(path) {
        return Err("That path is not inside the remote repository.".into());
    }
    if let Some(client) = control_plane.client_supporting(host, "mavi.file_diff") {
        if let Ok(result) = client.mavi_file_diff(dir, path) {
            let patch = redact_remote_diff(result.patch.as_bytes());
            return Ok((patch, result.truncated));
        }
    }
    let (ok, bytes, truncated) = run_remote(
        host,
        &remote_diff_command(dir, path),
        Duration::from_secs(30),
        super::worktree::MAX_DIFF_BYTES,
    )?;
    if !ok && bytes.is_empty() {
        return Err("Couldn't read that file's diff from the host.".into());
    }
    let patch = redact_remote_diff(&bytes);
    Ok((patch, truncated))
}

/// Redacts a diff read from an SSH host through [`crate::ledger::redact::text`]
/// rather than `dc_redact` alone, so a multiline PEM private key block in the
/// patch is removed whole instead of leaving its body lines behind.
pub(crate) fn redact_remote_diff(bytes: &[u8]) -> String {
    crate::ledger::redact::text(&String::from_utf8_lossy(bytes))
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

/// The full ssh argument list for running `remote` on `host`.
///
/// When `shared` is `true` and a verified private control directory is
/// available, connection-sharing options (`ControlMaster=auto`,
/// `ControlPath=<dir>/%C`, `ControlPersist=10`) are appended before `--` so
/// bursts of Mavi batch calls reuse a warm connection. Long-lived streaming
/// agent sessions pass `shared = false` so they never become or hold open a
/// master.
pub(crate) fn ssh_args(host: &str, remote: &str, shared: bool) -> Vec<String> {
    let control_dir = shared
        .then(|| crate::runner::ssh::system_control_dir().ok())
        .flatten();
    ssh_args_with_control_dir(host, remote, control_dir.as_deref())
}

/// Pure variant of [`ssh_args`] accepting an explicit verified `control_dir`,
/// used for deterministic testing without touching the host filesystem.
pub(crate) fn ssh_args_with_control_dir(
    host: &str,
    remote: &str,
    control_dir: Option<&Path>,
) -> Vec<String> {
    let mut args: Vec<String> = SSH_OPTIONS.iter().map(|s| (*s).to_owned()).collect();
    if let Some(dir) = control_dir {
        let persist = crate::runner::transport::DEFAULT_CONTROL_PERSIST_SECS;
        for option in [
            "ControlMaster=auto".to_string(),
            format!("ControlPath={}/%C", dir.display()),
            format!("ControlPersist={persist}"),
        ] {
            args.push("-o".into());
            args.push(option);
        }
    }
    args.push("--".into());
    args.push(host.to_owned());
    args.push(remote.to_owned());
    args
}

/// The hosts in the person's `~/.ssh/config` (including `Include` directives),
/// or none when it is absent.
pub(crate) fn list_hosts() -> Vec<String> {
    crate::runner::transport::config_parse::list_user_ssh_hosts(None)
}

#[cfg(test)]
fn list_hosts_in(home: &Path) -> Vec<String> {
    crate::runner::transport::config_parse::list_user_ssh_hosts(Some(home))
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

pub(crate) fn probe_script_for(dir: &str, binary: &str) -> String {
    in_sh(&format!(
        "cd {} 2>/dev/null || {{ echo {PROBE_SCRIPT_MARK_DIR}; exit 0; }}; {REMOTE_PATH_PREFIX}; \
         command -v {} >/dev/null 2>&1 && echo {PROBE_SCRIPT_MARK_AGENT}; \
         git rev-parse --show-toplevel 2>/dev/null || echo {PROBE_SCRIPT_MARK_REPO}",
        quoted_dir(dir),
        quote(binary),
    ))
}

/// Turns what ssh printed into a typed answer. Pure, so every branch is tested.
/// Production probes go through [`classify_probe_for`] with the backend's
/// binary and label; this Claude-only form remains for the classifier tests.
#[cfg(test)]
pub(crate) fn classify_probe(
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> (MaviProbeKind, String, Option<String>) {
    classify_probe_for(exit, stdout, stderr, "claude", "Claude Code", None)
}

/// Backend-aware variant of [`classify_probe`] reporting the target binary and
/// display label in ready / agent-missing messages.
pub(crate) fn classify_probe_for(
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
    binary: &str,
    label: &str,
    host: Option<&str>,
) -> (MaviProbeKind, String, Option<String>) {
    let err = stderr.to_ascii_lowercase();
    if exit == Some(255) || exit.is_none() && !err.is_empty() {
        if err.contains("host key verification failed")
            || err.contains("remote host identification has changed")
        {
            return (
                MaviProbeKind::HostKey,
                "The host key is unknown or has changed. Connect once from a terminal to confirm it.".into(),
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
    if !stdout.contains(PROBE_SCRIPT_MARK_AGENT) {
        let missing_msg = if binary == "claude" && label == "Claude Code" {
            "Claude Code is not installed on the host, or not on its PATH.".into()
        } else {
            format!("{label} ({binary}) is not installed on the host, or not on its PATH.")
        };
        return (MaviProbeKind::AgentMissing, missing_msg, None);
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
    let ready_msg = match host {
        Some(h) if !h.trim().is_empty() => format!("{label} ready on {h}"),
        _ => "Ready.".into(),
    };
    (MaviProbeKind::Ok, ready_msg, root)
}

/// Asks the host whether Mavi can run `claude` in `dir`, within [`PROBE_DEADLINE`].
#[allow(dead_code)]
pub(crate) fn probe(host: &str, dir: &str) -> MaviProbe {
    probe_for(host, dir, "claude", "Claude Code")
}

/// Asks the host whether Mavi can run `binary` (`label`) in `dir`, within [`PROBE_DEADLINE`].
pub(crate) fn probe_for(host: &str, dir: &str, binary: &str, label: &str) -> MaviProbe {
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
    let binary = binary.trim();
    if binary.is_empty() || binary.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
        return done(
            MaviProbeKind::Failed,
            "Invalid agent binary name.".into(),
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
    let args = ssh_args(host, &probe_script_for(dir, binary), true);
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
    let (kind, message, root) =
        classify_probe_for(code, &stdout, &stderr, binary, label, Some(host));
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
        let script = remote_script("~/my 'app'", "claude", &["-p".into(), "it's".into()]);
        assert!(
            script.starts_with(r"cd ~/'my '\''app'\''' || exit 97;"),
            "{script}"
        );
        assert!(
            script.ends_with(r"exec 'claude' '-p' 'it'\''s'"),
            "{script}"
        );
        assert!(remote_script("/srv/$(x)", "claude", &[]).starts_with("cd '/srv/$(x)' ||"));
        // What the login shell sees is one quoted argument to `sh -c`.
        let cmd = remote_command("/srv/app", "claude", &[]);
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
        let command = remote_command(dir.to_str().unwrap(), program.to_str().unwrap(), &args);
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
        let missing = remote_command("/nonexistent/mavi", program.to_str().unwrap(), &[]);
        let out = Command::new("sh")
            .args(["-c", &missing])
            .output_locked()
            .unwrap();
        assert_eq!(out.status.code(), Some(97));
        assert!(out.stdout.is_empty());
    }

    #[test]
    fn the_destination_follows_a_double_dash() {
        let args = ssh_args("devbox", "true", false);
        let at = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[at + 1], "devbox");
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"StrictHostKeyChecking=yes".to_string()));
    }

    #[test]
    fn list_hosts_lists_concrete_aliases_once() {
        let home = tempfile::tempdir().unwrap();
        let ssh_dir = home.path().join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        let text = "Host *\n  User me\nHost devbox gpu-1 *.lan !bad\nhost=devbox\n  HostName 1.2.3.4\nHost build # comment\nMatch host x\nHost -evil\n";
        std::fs::write(ssh_dir.join("config"), text).unwrap();
        assert_eq!(list_hosts_in(home.path()), vec!["devbox", "gpu-1", "build"]);
    }

    #[test]
    fn list_hosts_follows_include_directives() {
        let home = tempfile::tempdir().unwrap();
        let ssh_dir = home.path().join(".ssh");
        let conf_d = ssh_dir.join("config.d");
        std::fs::create_dir_all(&conf_d).unwrap();

        std::fs::write(
            ssh_dir.join("config"),
            "Include config.d/*.conf\nInclude ~/.ssh/extra.conf\nHost primary\n",
        )
        .unwrap();
        std::fs::write(
            conf_d.join("01-work.conf"),
            "Host build-box gpu-1 *.wildcard !negated\n",
        )
        .unwrap();
        std::fs::write(conf_d.join("02-tail.conf"), "Host ts-mini\n").unwrap();
        std::fs::write(ssh_dir.join("extra.conf"), "Host extra-host\nHost -evil\n").unwrap();

        assert_eq!(
            list_hosts_in(home.path()),
            vec!["build-box", "gpu-1", "ts-mini", "extra-host", "primary"]
        );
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
        assert!(!is_transient_ssh_disconnect(Some(1), &[]));
        assert!(!is_transient_ssh_disconnect(Some(0), &[]));
        assert!(!is_transient_ssh_disconnect(None, &[]));
    }

    #[test]
    fn mavi_ssh_disconnect_delegates_to_machine_supervisor_auth_backoff_and_host_key_refusal() {
        use crate::runner::transport::supervisor::{
            DisconnectCause, MachineConnectionState, MachineSupervisor, AUTH_BACKOFF_LADDER,
        };
        use crate::runner::transport::RemotePosture;

        let mut sup = MachineSupervisor::new("mavi-host", RemotePosture::Ungated, 1_000);
        sup.on_connected(1_000);

        // Auth failure -> NeedsLogin with anti-fail2ban 2m -> 5m -> 10m ladder (no fast retry).
        let d1 = evaluate_mavi_ssh_disconnect(
            &mut sup,
            Some(255),
            &["Permission denied (publickey).".into()],
            2_000,
        )
        .expect("exit 255 classified");
        assert_eq!(d1.state, MachineConnectionState::NeedsLogin);
        assert_eq!(d1.cause, DisconnectCause::AuthDenied);
        assert_eq!(d1.next_retry_in, Some(AUTH_BACKOFF_LADDER[0]));
        assert!(!d1.fast_retry);
        assert!(d1.suggest_interactive_signin);

        let d2 = evaluate_mavi_ssh_disconnect(
            &mut sup,
            Some(255),
            &["Too many authentication failures".into()],
            3_000,
        )
        .expect("exit 255 classified");
        assert_eq!(d2.state, MachineConnectionState::NeedsLogin);
        assert_eq!(d2.cause, DisconnectCause::TooManyAuthFailures);
        assert_eq!(d2.next_retry_in, Some(AUTH_BACKOFF_LADDER[1]));

        // Host key rejection -> Unreachable with no automatic retry.
        let d3 = evaluate_mavi_ssh_disconnect(
            &mut sup,
            Some(255),
            &["REMOTE HOST IDENTIFICATION HAS CHANGED!".into()],
            4_000,
        )
        .expect("exit 255 classified");
        assert_eq!(d3.state, MachineConnectionState::Unreachable);
        assert_eq!(d3.cause, DisconnectCause::HostKeyRejected);
        assert_eq!(d3.next_retry_in, None);

        // Non-255 agent exit is not classified as an SSH transport disconnect.
        assert!(evaluate_mavi_ssh_disconnect(&mut sup, Some(1), &[], 5_000).is_none());
    }

    #[test]
    fn every_call_refuses_agent_x11_and_local_command_forwarding() {
        for args in [
            ssh_args("devbox", "true", false),
            ssh_args_with_control_dir("devbox", "true", Some(Path::new("/tmp/wl-1000"))),
        ] {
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
    }

    #[test]
    fn batch_ssh_args_enable_multiplexing_while_streaming_omits_control_options() {
        let batch = ssh_args_with_control_dir("devbox", "true", Some(Path::new("/tmp/wl-1000")));
        let dashes = batch.iter().position(|a| a == "--").unwrap();
        for expected in [
            "ControlMaster=auto",
            "ControlPath=/tmp/wl-1000/%C",
            "ControlPersist=10",
        ] {
            let at = batch
                .iter()
                .position(|a| a == expected)
                .unwrap_or_else(|| panic!("{expected} missing in {batch:?}"));
            assert_eq!(batch[at - 1], "-o", "{expected}");
            assert!(at < dashes, "{expected} must precede -- in {batch:?}");
        }

        for streaming in [
            ssh_args("devbox", "true", false),
            ssh_args_with_control_dir("devbox", "true", None),
        ] {
            for forbidden in ["ControlMaster", "ControlPath", "ControlPersist"] {
                assert!(
                    !streaming.iter().any(|a| a.contains(forbidden)),
                    "{forbidden} must not appear in streaming args: {streaming:?}"
                );
            }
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
        assert_eq!(
            resume.err().as_deref(),
            Some("Claude Code saved no conversation with this id on the host.")
        );
    }

    #[test]
    fn remote_fingerprint_and_file_diff_dispatch_over_control_plane_without_spawning_ssh() {
        use crate::daemon::{serve_streams, DaemonConfig};
        use crate::runner::control_plane::RemoteControlPlane;
        use crate::runner::tunnel::{TransportStream, TunnelError, TunnelTransport};
        use std::collections::VecDeque;
        use std::io::{self, BufReader, BufWriter, Read, Write};
        use std::sync::{mpsc, Arc};

        struct PipeR {
            rx: mpsc::Receiver<Vec<u8>>,
            buf: VecDeque<u8>,
        }
        impl Read for PipeR {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.buf.is_empty() {
                    match self.rx.recv() {
                        Ok(chunk) if !chunk.is_empty() => self.buf.extend(chunk),
                        Ok(_) | Err(_) => return Ok(0),
                    }
                }
                let n = out.len().min(self.buf.len());
                for b in out.iter_mut().take(n) {
                    *b = self.buf.pop_front().unwrap();
                }
                Ok(n)
            }
        }
        struct PipeW(mpsc::Sender<Vec<u8>>);
        impl Write for PipeW {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0
                    .send(buf.to_vec())
                    .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        struct InProcessDaemon;
        impl TunnelTransport for InProcessDaemon {
            fn open(&self) -> Result<TransportStream, TunnelError> {
                let (c2s_tx, c2s_rx) = mpsc::channel();
                let (s2c_tx, s2c_rx) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = serve_streams(
                        BufReader::new(PipeR {
                            rx: c2s_rx,
                            buf: VecDeque::new(),
                        }),
                        BufWriter::new(PipeW(s2c_tx)),
                        &DaemonConfig::default(),
                    );
                });
                Ok(TransportStream {
                    reader: Box::new(BufReader::new(PipeR {
                        rx: s2c_rx,
                        buf: VecDeque::new(),
                    })),
                    writer: Box::new(BufWriter::new(PipeW(c2s_tx))),
                    close_hook: None,
                    stderr_tail: None,
                })
            }
        }

        // Create a temporary trusted git repository.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("mavi-cp-repo");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status_locked()
            .unwrap()
            .success());
        std::fs::write(repo.join("alpha.txt"), "line1\n").unwrap();
        assert!(Command::new("git")
            .args(["add", "-A"])
            .current_dir(&repo)
            .status_locked()
            .unwrap()
            .success());
        assert!(Command::new("git")
            .args([
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "init",
            ])
            .current_dir(&repo)
            .status_locked()
            .unwrap()
            .success());
        let canonical = repo.canonicalize().unwrap();
        let canonical_str = canonical.to_string_lossy().into_owned();
        let preview = crate::repository_trust::inspect(&canonical_str).unwrap();
        crate::repository_trust::grant(&canonical_str, &preview.identity, false).unwrap();

        std::fs::write(canonical.join("alpha.txt"), "line1\nline2\n").unwrap();

        // Pre-populate the control plane with an in-process daemon for a fake host alias
        // that would fail if SSH were spawned.
        let cp = RemoteControlPlane::new();
        let host = "fake-mavi-daemon-host.invalid";
        let _client = cp
            .connect_or_get_with_transport(
                host,
                Arc::new(InProcessDaemon),
                Duration::from_secs(5),
                crate::runner::tunnel::ReconnectPolicy::default(),
                crate::runner::transport::RemotePosture::default(),
            )
            .unwrap();

        let fp = remote_fingerprint_with_control_plane(&cp, host, &canonical_str)
            .unwrap()
            .expect("should detect git repo over daemon RPC");
        let alpha_key = format!("{}/alpha.txt", canonical_str.trim_end_matches('/'));
        assert!(fp.paths.contains_key(&alpha_key), "paths={:?}", fp.paths);

        let (patch, truncated) =
            remote_file_diff_with_control_plane(&cp, host, &canonical_str, "alpha.txt").unwrap();
        assert!(!truncated);
        assert!(patch.contains("line2"), "patch={patch}");

        cp.shutdown_all();
    }

    #[test]
    fn probe_script_and_classification_support_non_claude_backends() {
        let script = probe_script_for("~/repo", "codex");
        assert!(
            script.contains("codex"),
            "script should look for codex binary"
        );
        let (kind, msg, root) =
            classify_probe_for(Some(0), "NO_AGENT\n", "", "codex", "Codex", Some("devbox"));
        assert_eq!(kind, MaviProbeKind::AgentMissing);
        assert!(msg.contains("Codex"));
        assert!(root.is_none());
        let ok_stdout = format!("{PROBE_SCRIPT_MARK_AGENT}\n/home/dev/repo\n");
        let (ok_kind, _, ok_root) = classify_probe_for(
            Some(0),
            &ok_stdout,
            "",
            "opencode",
            "OpenCode",
            Some("devbox"),
        );
        assert_eq!(ok_kind, MaviProbeKind::Ok);
        assert_eq!(ok_root.as_deref(), Some("/home/dev/repo"));
    }

    #[test]
    fn staging_filename_sanitization_prevents_traversal_and_shell_injection() {
        assert_eq!(sanitize_staged_filename("stack.log"), "stack.log");
        assert_eq!(sanitize_staged_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_staged_filename("..hidden$(rm -rf /);'file'.txt"),
            "file_.txt"
        );
        assert_eq!(
            sanitize_staged_filename("..hidden$(id);'file'.txt"),
            "hidden__id___file_.txt"
        );
        assert_eq!(sanitize_staged_filename("..."), "attachment");
        assert_eq!(sanitize_staged_filename(""), "attachment");
        assert_eq!(
            sanitize_staged_filename(r"C:\Users\me\my report (1).pdf"),
            "my_report__1_.pdf"
        );
    }

    #[test]
    fn staging_dir_and_commands_quote_paths_and_enforce_bounds() {
        let dir = remote_staging_dir("mavi-1700000000000-1").unwrap();
        assert_eq!(dir, "/tmp/mavi-attachments/mavi-1700000000000-1");
        assert!(remote_staging_dir("../escape").is_err());
        assert!(remote_staging_dir("bad;id").is_err());
        assert!(remote_staging_dir("").is_err());

        let file = remote_staged_path(&dir, "t1-0", "../weird 'name'.log").unwrap();
        assert_eq!(
            file,
            "/tmp/mavi-attachments/mavi-1700000000000-1/t1-0-weird__name_.log"
        );

        let stage_cmd = remote_stage_command(&dir, &file);
        assert!(stage_cmd.starts_with("exec sh -c "));
        assert!(stage_cmd.contains("umask 077"));
        assert!(stage_cmd.contains("chmod 0700"));
        assert!(stage_cmd.contains("mkdir -p --"));
        assert!(stage_cmd.contains("cat >"));

        let cleanup_cmd = remote_cleanup_command(&dir).unwrap();
        assert!(cleanup_cmd.starts_with("exec sh -c "));
        assert!(cleanup_cmd.contains("rm -rf --"));
        assert!(remote_cleanup_command("/tmp").is_err());
        assert!(remote_cleanup_command("/tmp/mavi-attachments/../other").is_err());
    }

    #[test]
    fn stage_bytes_and_stage_file_enforce_size_and_directory_limits() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("folder");
        std::fs::create_dir(&sub).unwrap();
        let err = stage_file(
            "devbox",
            "mavi-1-1",
            &sub,
            "folder",
            "0",
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("Directory attachments are not supported"));

        let huge_path = dir.path().join("huge.bin");
        let f = std::fs::File::create(&huge_path).unwrap();
        f.set_len(MAX_STAGED_FILE_BYTES + 1).unwrap();
        let err = stage_file(
            "devbox",
            "mavi-1-1",
            &huge_path,
            "huge.bin",
            "0",
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("20 MiB"));

        let oversized = vec![0u8; MAX_STAGED_FILE_BYTES as usize + 1];
        let err = stage_bytes(
            "devbox",
            "mavi-1-1",
            &oversized,
            "big.bin",
            "0",
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(err.contains("20 MiB"));
    }
}
