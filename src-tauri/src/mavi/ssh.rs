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

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The most hosts read from `~/.ssh/config`.
const MAX_HOSTS: usize = 200;
const MAX_CONFIG_BYTES: u64 = 512 * 1024;
const PROBE_DEADLINE: Duration = Duration::from_secs(20);
const MAX_PROBE_OUTPUT: usize = 64 * 1024;
/// How long an idle ControlMaster stays open for turn-boundary reads (seconds).
pub(crate) const CONTROL_PERSIST_SECS: u64 = 120;
/// Safe ceiling for Unix domain socket paths across macOS (104) and Linux (108),
/// reserving space for the trailing NUL terminator.
pub(crate) const MAX_CONTROL_PATH_BYTES: usize = 103;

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

/// Returns `true` when an SSH process exit looks like a transient transport,
/// network, or VPN drop rather than a remote agent exit or permanent auth/host-key
/// refusal.
pub(crate) fn is_transient_ssh_disconnect(exit_code: Option<i32>, stderr_tail: &[String]) -> bool {
    if exit_code != Some(255) {
        return false;
    }
    let combined = stderr_tail.join("\n").to_ascii_lowercase();
    let permanent = [
        "host key verification failed",
        "remote host identification has changed",
        "permission denied",
        "too many authentication failures",
        "authentication failed",
    ];
    !permanent.iter().any(|needle| combined.contains(needle))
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

/// Returns a deterministic, hashed socket path for `host` inside `base_dir`,
/// guaranteed to stay within [`MAX_CONTROL_PATH_BYTES`] so OpenSSH never fails
/// with `ENAMETOOLONG` on long hostnames or usernames.
pub(crate) fn control_socket_path_for(base_dir: &Path, host: &str) -> Result<PathBuf, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    let digest = Sha256::digest(host.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    let path = base_dir.join(format!("mavi-{hex}.sock"));
    if path.as_os_str().len() > MAX_CONTROL_PATH_BYTES {
        return Err(format!(
            "SSH ControlPath exceeds {} bytes: {}",
            MAX_CONTROL_PATH_BYTES,
            path.display()
        ));
    }
    Ok(path)
}

/// Ensures a private `0700` local runtime directory exists for Mavi's SSH
/// `ControlMaster` sockets, picking a short path that keeps every hashed
/// socket well under [`MAX_CONTROL_PATH_BYTES`].
#[cfg(unix)]
pub(crate) fn ensure_control_socket_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    let uid = unsafe { libc::geteuid() };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(runtime).join("wl-ssh"));
    }
    candidates.push(std::env::temp_dir().join(format!("wl-ssh-{uid}")));
    candidates.push(PathBuf::from(format!("/tmp/wl-ssh-{uid}")));

    let sample_suffix_len = "/mavi-0123456789abcdef.sock".len();
    for dir in candidates {
        if dir.as_os_str().len() + sample_suffix_len > MAX_CONTROL_PATH_BYTES {
            continue;
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let meta =
            std::fs::symlink_metadata(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            continue;
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        return Ok(dir);
    }
    Err("Could not create a private 0700 directory for SSH ControlMaster sockets.".into())
}

/// Detects and removes a stale local `ControlMaster` Unix socket (one whose
/// master process has exited so `connect` is refused). Never removes regular
/// files, symlinks, or live sockets. Returns `true` when a stale socket was
/// removed.
#[cfg(unix)]
pub(crate) fn cleanup_stale_control_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixStream;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_socket() {
        return false;
    }
    match UnixStream::connect(path) {
        Ok(_) => false,
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::InvalidInput
            ) =>
        {
            std::fs::remove_file(path).is_ok()
        }
        Err(_) => false,
    }
}

/// Removes an existing Unix socket file at `path` (never regular files or
/// symlinks), used when OpenSSH reports a dead or wedged control master.
#[cfg(unix)]
pub(crate) fn force_remove_control_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_socket() {
        return false;
    }
    std::fs::remove_file(path).is_ok()
}

/// Prepares the per-host `ControlMaster` socket path, cleaning up any stale
/// socket before returning it.
#[cfg(unix)]
pub(crate) fn prepare_control_socket(host: &str) -> Option<PathBuf> {
    let dir = ensure_control_socket_dir().ok()?;
    let path = control_socket_path_for(&dir, host).ok()?;
    let _ = cleanup_stale_control_socket(&path);
    Some(path)
}

#[cfg(not(unix))]
pub(crate) fn prepare_control_socket(_host: &str) -> Option<PathBuf> {
    None
}

/// Removes a stale or dead local `ControlMaster` socket for `host` before a
/// reconnect attempt so a dead master never wedges retries.
#[cfg(unix)]
pub(crate) fn cleanup_control_socket_for_host(host: &str, force: bool) -> bool {
    let Ok(dir) = ensure_control_socket_dir() else {
        return false;
    };
    let Ok(path) = control_socket_path_for(&dir, host) else {
        return false;
    };
    if force {
        force_remove_control_socket(&path)
    } else {
        cleanup_stale_control_socket(&path)
    }
}

#[cfg(not(unix))]
pub(crate) fn cleanup_control_socket_for_host(_host: &str, _force: bool) -> bool {
    false
}

/// Whether ssh stderr indicates a broken or wedged `ControlMaster` mux socket.
pub(crate) fn is_control_socket_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    [
        "control socket connect",
        "mux_client",
        "controlpath",
        "connection closed by remote host",
        "broken pipe",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// The remote command (for ssh) that attaches stdio to a supervised
/// `wayloded --mavi-host` session at sequence cursor `after_seq`.
pub(crate) fn remote_mavi_attach_command(dir: &str, session_id: &str, after_seq: u64) -> String {
    remote_command(
        dir,
        "wayloded",
        &[
            "--mavi-attach".into(),
            session_id.to_owned(),
            "--after".into(),
            after_seq.to_string(),
        ],
    )
}

/// The remote command (for ssh) that starts a supervised session inside
/// `wayloded --mavi-host` (auto-starting the host daemon if needed).
pub(crate) fn remote_mavi_start_command(
    dir: &str,
    spec: &crate::mavi_host::StartSessionSpec,
) -> Result<String, String> {
    let json = serde_json::to_string(spec).map_err(|e| e.to_string())?;
    Ok(remote_command(
        dir,
        "wayloded",
        &["--mavi-start".into(), "--spec".into(), json],
    ))
}

/// The remote command (for ssh) that stops a supervised session on
/// `wayloded --mavi-host`.
#[allow(dead_code)]
pub(crate) fn remote_mavi_stop_command(dir: &str, session_id: &str) -> String {
    remote_command(
        dir,
        "wayloded",
        &["--mavi-stop".into(), session_id.to_owned()],
    )
}

/// Checks whether `wayloded` is installed on `host`, multiplexing over the
/// active `ControlMaster` socket.
pub(crate) fn host_has_wayloded(host: &str) -> bool {
    if !valid_host(host) {
        return false;
    }
    let script = in_sh(&format!(
        "{REMOTE_PATH_PREFIX}; command -v wayloded >/dev/null 2>&1"
    ));
    matches!(
        run_remote(host, &script, Duration::from_secs(10), 1024),
        Ok((true, _, _))
    )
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

/// Runs `remote` on `host` with [`SSH_OPTIONS`], a managed per-host
/// `ControlMaster` socket, and the environment confined ([`confine_env`]),
/// through the process seam's deadline and output cap: the one spawn path
/// every Mavi read over ssh shares. If the multiplexed master socket has gone
/// stale, cleans it up and retries once. Returns whether it exited cleanly,
/// its stdout and whether that was cut at `max`.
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
    let control_path = prepare_control_socket(host);
    let args = ssh_args_with_control(host, remote, control_path.as_deref());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let first =
        super::worktree::run_capped_with(&program, &refs, None, deadline, max, confine_env)?;
    if !first.0 && first.1.is_empty() {
        if let Some(sock) = control_path.as_deref() {
            #[cfg(unix)]
            let removed = cleanup_stale_control_socket(sock);
            #[cfg(not(unix))]
            let removed = {
                let _ = sock;
                false
            };
            if removed {
                let retry_args = ssh_args_with_control(host, remote, Some(sock));
                let retry_refs: Vec<&str> = retry_args.iter().map(String::as_str).collect();
                return super::worktree::run_capped_with(
                    &program,
                    &retry_refs,
                    None,
                    deadline,
                    max,
                    confine_env,
                );
            }
        }
    }
    Ok(first)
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

/// The full ssh argument list for running `remote` on `host`, optionally
/// multiplexing over `control_path` with `ControlMaster=auto` and
/// `ControlPersist=120`.
pub(crate) fn ssh_args_with_control(
    host: &str,
    remote: &str,
    control_path: Option<&Path>,
) -> Vec<String> {
    let mut args: Vec<String> = SSH_OPTIONS.iter().map(|s| (*s).to_owned()).collect();
    if let Some(path) = control_path {
        args.push("-o".into());
        args.push("ControlMaster=auto".into());
        args.push("-o".into());
        args.push(format!("ControlPersist={CONTROL_PERSIST_SECS}"));
        args.push("-o".into());
        args.push(format!("ControlPath={}", path.to_string_lossy()));
    }
    args.push("--".into());
    args.push(host.to_owned());
    args.push(remote.to_owned());
    args
}

/// The full ssh argument list for running `remote` on `host`, using the
/// managed per-host `ControlMaster` socket when available.
pub(crate) fn ssh_args(host: &str, remote: &str) -> Vec<String> {
    let control = prepare_control_socket(host);
    ssh_args_with_control(host, remote, control.as_deref())
}

/// The concrete `Host` aliases in an ssh config text. Patterns (`*`, `?`,
/// `!`) are skipped because they name no machine. `Include` is not followed.
pub(crate) fn config_hosts(text: &str) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let mut words = line
            .split(|c: char| c.is_whitespace() || c == '=')
            .filter(|w| !w.is_empty());
        let Some(key) = words.next() else { continue };
        if !key.eq_ignore_ascii_case("host") {
            continue;
        }
        for alias in words {
            if alias.starts_with('#') {
                break;
            }
            if alias.contains(['*', '?', '!']) || !valid_host(alias) {
                continue;
            }
            if !hosts.iter().any(|h| h == alias) {
                hosts.push(alias.to_owned());
            }
            if hosts.len() >= MAX_HOSTS {
                return hosts;
            }
        }
    }
    hosts
}

/// The hosts in the person's `~/.ssh/config`, or none when it is absent.
pub(crate) fn list_hosts() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    let path = Path::new(&home).join(".ssh").join("config");
    let Ok(file) = std::fs::File::open(&path) else {
        return Vec::new();
    };
    let mut text = String::new();
    if file
        .take(MAX_CONFIG_BYTES)
        .read_to_string(&mut text)
        .is_err()
    {
        return Vec::new();
    }
    config_hosts(&text)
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
    /// Whether `wayloded` is installed on the host for persistent session supervision.
    pub wayloded: bool,
}

const PROBE_SCRIPT_MARK_DIR: &str = "MAVI_NO_DIR";
const PROBE_SCRIPT_MARK_AGENT: &str = "MAVI_AGENT_OK";
const PROBE_SCRIPT_MARK_REPO: &str = "MAVI_NOT_REPO";
const PROBE_SCRIPT_MARK_WAYLODED: &str = "MAVI_WAYLODED_OK";

fn probe_script(dir: &str) -> String {
    in_sh(&format!(
        "cd {} 2>/dev/null || {{ echo {PROBE_SCRIPT_MARK_DIR}; exit 0; }}; {REMOTE_PATH_PREFIX}; \
         command -v claude >/dev/null 2>&1 && echo {PROBE_SCRIPT_MARK_AGENT}; \
         command -v wayloded >/dev/null 2>&1 && echo {PROBE_SCRIPT_MARK_WAYLODED}; \
         git rev-parse --show-toplevel 2>/dev/null || echo {PROBE_SCRIPT_MARK_REPO}",
        quoted_dir(dir)
    ))
}

/// Turns what ssh printed into a typed answer. Pure, so every branch is tested.
pub(crate) fn classify_probe(
    exit: Option<i32>,
    stdout: &str,
    stderr: &str,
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
        return (
            MaviProbeKind::AgentMissing,
            "Claude Code is not installed on the host, or not on its PATH.".into(),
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

/// Asks the host whether Mavi can run in `dir`, within [`PROBE_DEADLINE`].
pub(crate) fn probe(host: &str, dir: &str) -> MaviProbe {
    let started = Instant::now();
    let done = |kind, message: String, root, wayloded| MaviProbe {
        kind,
        message,
        root,
        millis: started.elapsed().as_millis() as u64,
        wayloded,
    };
    if !valid_host(host) {
        return done(
            MaviProbeKind::Failed,
            "That is not a host name ssh accepts here.".into(),
            None,
            false,
        );
    }
    if !valid_remote_dir(dir) {
        return done(
            MaviProbeKind::Failed,
            "Give the directory as an absolute or ~/ path.".into(),
            None,
            false,
        );
    }
    use crate::engine::process::{self, Incomplete};
    let Some(program) = process::find_external_tool("ssh") else {
        return done(
            MaviProbeKind::SshMissing,
            "ssh is not installed on this computer.".into(),
            None,
            false,
        );
    };
    let script = probe_script(dir);
    let control_path = prepare_control_socket(host);
    let run_once = |control: Option<&Path>| {
        let args = ssh_args_with_control(host, &script, control);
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
        process::run_bounded_capped(cmd, "ssh", PROBE_DEADLINE, None, MAX_PROBE_OUTPUT)
    };
    // Through the process seam: its deadline stops ssh (and anything it
    // started), and both streams are capped.
    let mut run = match run_once(control_path.as_deref()) {
        Ok(run) => run,
        Err(e) => {
            return done(
                MaviProbeKind::Failed,
                format!("Could not start ssh: {}", e.message()),
                None,
                false,
            )
        }
    };
    if matches!(run.incomplete, Some(Incomplete::Deadline { .. })) {
        return done(
            MaviProbeKind::Timeout,
            "The host took too long to answer.".into(),
            None,
            false,
        );
    }
    let stderr_first = String::from_utf8_lossy(&run.stderr).into_owned();
    if run.status_code == 255 && is_control_socket_error(&stderr_first) {
        if let Some(sock) = control_path.as_deref() {
            #[cfg(unix)]
            let cleaned = force_remove_control_socket(sock);
            #[cfg(not(unix))]
            let cleaned = {
                let _ = sock;
                false
            };
            if cleaned {
                if let Ok(retried) = run_once(Some(sock)) {
                    run = retried;
                }
            }
        }
    }
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let code = (run.signal.is_none() && run.status_code >= 0).then_some(run.status_code);
    let (kind, message, root) = classify_probe(code, &stdout, &stderr);
    let wayloded = stdout.contains(PROBE_SCRIPT_MARK_WAYLODED);
    done(kind, message, root, wayloded)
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
        let args = ssh_args("devbox", "true");
        let at = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[at + 1], "devbox");
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"StrictHostKeyChecking=yes".to_string()));
    }

    #[test]
    fn config_hosts_lists_concrete_aliases_once() {
        let text = "Host *\n  User me\nHost devbox gpu-1 *.lan !bad\nhost=devbox\n  HostName 1.2.3.4\nHost build # comment\nMatch host x\nHost -evil\n";
        assert_eq!(config_hosts(text), vec!["devbox", "gpu-1", "build"]);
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
    fn control_path_is_hashed_bounded_and_preserves_security_invariants() {
        let base = Path::new("/tmp/wl-ssh-1000");
        let long_host = format!("user@{}.example.com", "a".repeat(230));
        assert!(valid_host(&long_host));
        let path = control_socket_path_for(base, &long_host).unwrap();
        assert!(
            path.as_os_str().len() <= MAX_CONTROL_PATH_BYTES,
            "path too long: {} bytes",
            path.as_os_str().len()
        );
        assert!(path.starts_with(base));
        // Deterministic per host, distinct across hosts.
        assert_eq!(path, control_socket_path_for(base, &long_host).unwrap());
        assert_ne!(path, control_socket_path_for(base, "devbox").unwrap());
        // Rejects invalid hosts and overly long base directories.
        assert!(control_socket_path_for(base, "-oProxyCommand=bad").is_err());
        let too_long_dir = PathBuf::from(format!("/{}", "d".repeat(100)));
        assert!(control_socket_path_for(&too_long_dir, "devbox").is_err());

        // ssh_args_with_control includes ControlMaster=auto, ControlPersist=120,
        // ControlPath=<path> AND all security invariants before `--`.
        let args = ssh_args_with_control("devbox", "true", Some(&path));
        let dash = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[dash + 1], "devbox");
        for expected in [
            "ClearAllForwardings=yes",
            "ForwardAgent=no",
            "ForwardX11=no",
            "PermitLocalCommand=no",
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "ControlMaster=auto",
            "ControlPersist=120",
        ] {
            let pos = args.iter().position(|a| a == expected).expect(expected);
            assert_eq!(args[pos - 1], "-o", "{expected}");
            assert!(pos < dash, "{expected} must precede --");
        }
        let cp = format!("ControlPath={}", path.to_string_lossy());
        let cp_pos = args.iter().position(|a| a == &cp).expect("ControlPath");
        assert_eq!(args[cp_pos - 1], "-o");
        assert!(cp_pos < dash);
    }

    #[cfg(unix)]
    #[test]
    fn stale_control_socket_cleanup_removes_dead_sockets_only() {
        use std::os::unix::net::UnixListener;
        let dir = tempfile::tempdir().unwrap();

        // 1. Live socket is NOT removed.
        let live_path = dir.path().join("live.sock");
        let _listener = UnixListener::bind(&live_path).unwrap();
        assert!(!cleanup_stale_control_socket(&live_path));
        assert!(live_path.exists());

        // 2. Dead socket (listener dropped, file left behind) IS removed.
        let stale_path = dir.path().join("stale.sock");
        {
            let _dead = UnixListener::bind(&stale_path).unwrap();
        }
        assert!(stale_path.exists());
        assert!(cleanup_stale_control_socket(&stale_path));
        assert!(!stale_path.exists());

        // 3. Regular file is NEVER removed.
        let regular = dir.path().join("not-a-socket.sock");
        std::fs::write(&regular, "keep").unwrap();
        assert!(!cleanup_stale_control_socket(&regular));
        assert!(!force_remove_control_socket(&regular));
        assert!(regular.exists());
    }

    #[test]
    fn remote_mavi_attach_command_quotes_and_uses_in_sh() {
        let cmd = remote_mavi_attach_command("~/my 'repo'", "mavi-123-0", 42);
        assert!(
            cmd.starts_with("exec sh -c '") && cmd.ends_with('\''),
            "{cmd}"
        );
        assert!(cmd.contains("wayloded"), "{cmd}");
        assert!(cmd.contains("--mavi-attach"), "{cmd}");
        assert!(cmd.contains("mavi-123-0"), "{cmd}");
        assert!(cmd.contains("--after"), "{cmd}");
        assert!(cmd.contains("42"), "{cmd}");
    }
}
