// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one owner of every `ssh` invocation the runner feature makes.
//!
//! Every call carries the same hard options on the command line: strict host
//! key checking, no agent, X11 or port forwarding, no local command, a connect
//! timeout. Nothing is read from the environment to loosen them, and the module
//! contains no spelling of the options that would accept an unknown host key
//! (a test scans the module to keep it so).
//!
//! What goes on a remote command line is only what [`sh_quote`] accepts: ids,
//! hex object names and recorded paths (anything on one line), always
//! POSIX single-quoted by the one owner in `transport`. The person's own text
//! (a prompt, a branch name) never reaches one: it travels on stdin, in a file the fixed `start.sh` reads.
//!
//! This is also the only file in the feature that builds a `Command`. It hands
//! it to `process::run_bounded_capped`, so the timeout, the stdout cap and the
//! spawn gate apply, and it scrubs `GITPULSE_*` from the child's environment so
//! the session capability token never reaches ssh.

use super::error::{Code, RunnerRefusal};
use super::transport;
use super::wire;
use crate::engine::process::run_bounded_capped;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Canonical Unix OpenSSH binary path. Cross-OS discovery delegates to
/// [`crate::runner::transport::default_ssh_path`].
pub const SSH_PATH: &str = transport::UNIX_SSH_PATH;

/// The directory name, under the per-user base directory, that holds the
/// connection-sharing sockets.
pub const CONTROL_DIR_NAME: &str = ".gitpulse-ssh";

/// How long the shared connection outlives its last batch call, in seconds:
/// long enough for the next call of a burst to join it, short enough that a
/// master never lingers (holding its port and a half-dead link) between them.
const CONTROL_PERSIST_SECS: u32 = transport::DEFAULT_CONTROL_PERSIST_SECS;

/// How long the connection of a sign-in tab outlives its last use, in seconds:
/// the person answered its prompts, and is not asked again meanwhile.
const SIGNIN_CONTROL_PERSIST_SECS: u32 = 600;

/// `sun_path` is 104 bytes on macOS, NUL included.
const MAX_SOCKET_PATH: usize = 103;
/// `%C` expands to a 40-character hash.
const CONTROL_HASH_LEN: usize = 40;
/// While it binds, ssh names the socket `<path>.` plus 16 random characters.
const SSH_TEMP_SUFFIX: usize = 17;

/// How long the local sharing socket may take to answer [`is_shared`] and
/// [`end_shared`].
const CONTROL_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// What a stderr tail in an error can hold.
pub const MAX_STDERR_TAIL: usize = 4096;
/// Output of an ordinary remote command.
pub const MAX_OUTPUT: usize = 64 * 1024;

/// The leading characters of a host alias, and the rest. A leading `-` would be
/// read as an option, so the first character is alphanumeric.
pub fn validate_alias(alias: &str) -> Result<(), RunnerRefusal> {
    transport::validate_host_alias(alias)
}

/// Whether `text` is a path or value GitPulse will record and put on a remote
/// command line: `^[A-Za-z0-9 ._/@+:=,-]+$`.
pub fn is_recorded_path(text: &str) -> bool {
    transport::is_recorded_path(text)
}

/// Whether `text` is a validated local SSH path (POSIX or Windows drive path)
/// safe to pass to the local OpenSSH client.
pub fn is_local_ssh_path(text: &str) -> bool {
    transport::is_local_ssh_path(text)
}

/// User-facing error message when the configured OpenSSH client binary is not
/// available on this machine.
pub fn unavailable_message(ssh: &Path) -> String {
    format!(
        "OpenSSH ({}) is not available here, so remote runners cannot be used.",
        ssh.display()
    )
}

/// Whether `text` can be one word on a remote command line (see
/// [`transport::is_remote_text`]): anything but empty, over-long or multi-line.
pub fn is_remote_text(text: &str) -> bool {
    transport::is_remote_text(text)
}

/// `text` as one POSIX single-quoted word (an embedded quote becomes `'\''`),
/// or a refusal when it is empty, over-long or holds NUL, LF or CR.
pub fn sh_quote(text: &str) -> Result<String, RunnerRefusal> {
    transport::sh_quote_recorded(text)
}

/// `text` as one single-quoted shell word for the body of a script GitPulse
/// writes itself, for any text but one holding a NUL. Used for the agent's
/// launch flags in `start.sh`, which is never a command line.
pub fn quote_for_script(text: &str) -> Result<String, RunnerRefusal> {
    if text.contains('\0') {
        return Err(RunnerRefusal::new(
            Code::RunnerNotReady,
            "A launch argument holds a NUL byte, so it was not sent.",
        ));
    }
    Ok(transport::sh_quote_posix(text))
}

/// Everything an invocation needs besides the alias and the remote command.
#[derive(Debug, Clone)]
pub struct SshEnv {
    /// The ssh program (cross-OS discovered; a test hands it a fake).
    pub ssh: PathBuf,
    /// `-F <file>` for a provisioned runner's GitPulse-owned config.
    pub config_file: Option<PathBuf>,
    /// GitPulse-owned `known_hosts` file when explicitly pinned by the user.
    pub known_hosts_file: Option<PathBuf>,
    /// The verified private directory for connection-sharing sockets, when
    /// there is one.
    pub control_dir: Option<PathBuf>,
}

impl SshEnv {
    /// The real ssh with the person's own config, and connection sharing when
    /// the private socket directory can be verified. The second value says why
    /// sharing is off when it is.
    pub fn system() -> (Self, Option<String>) {
        let (control_dir, note) = match system_control_dir() {
            Ok(dir) => (Some(dir), None),
            Err(why) => (None, Some(why)),
        };
        (
            Self {
                ssh: transport::default_ssh_path(),
                config_file: None,
                known_hosts_file: None,
                control_dir,
            },
            note,
        )
    }

    /// Whether this environment can run ssh on the current OS (Unix or Windows).
    pub fn available(&self) -> bool {
        transport::is_ssh_binary_available(&self.ssh)
    }
}

/// Where the sharing sockets live: a short per-user directory, never macOS's
/// `$TMPDIR` (`/var/folders/xx/<28 characters>/T/`), whose own length leaves no
/// room for a socket name under the 104-byte limit. The home directory is short
/// and private to the user; elsewhere `$XDG_RUNTIME_DIR` (`/run/user/<uid>`) is
/// shorter still and is used first.
fn control_base(home: Option<PathBuf>, runtime: Option<PathBuf>) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        home
    } else {
        runtime.or(home)
    }
}

fn system_control_dir() -> Result<PathBuf, String> {
    let base = control_base(
        std::env::var_os("HOME").map(PathBuf::from),
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
    )
    .filter(|base| base.is_absolute())
    .ok_or_else(|| "there is no per-user directory to keep the shared connection in".to_string())?;
    control_dir_in(&base)
}

/// Why a socket named `<dir>/<40-character hash>` cannot be bound, when it
/// cannot: ssh binds it as `<path>.` plus 16 random characters first, and a unix
/// socket path is 104 bytes with its NUL.
fn socket_path_error(dir: &Path) -> Option<String> {
    let socket = dir.as_os_str().len() + 1 + CONTROL_HASH_LEN + SSH_TEMP_SUFFIX;
    (socket > MAX_SOCKET_PATH).then(|| {
        format!(
            "the socket path would be {socket} bytes, over the {MAX_SOCKET_PATH} a unix socket allows"
        )
    })
}

/// The sharing-socket directory under `base`: made 0700 if absent, and refused
/// unless it is a real directory (not a link) owned by this user with no group
/// or other access, and short enough for a unix socket path. The `Err` is the
/// sentence `cmd_runner_status` shows for why sharing is off.
pub fn control_dir_in(base: &Path) -> Result<PathBuf, String> {
    let dir = base.join(CONTROL_DIR_NAME);
    if let Some(too_long) = socket_path_error(&dir) {
        return Err(too_long);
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

/// The options every invocation carries. One list, so none can lose one.
/// `shared` adds connection sharing (batch calls); an interactive tab and the
/// terminal host stream pass `false`, so neither ever joins, becomes, or holds
/// open a master, whatever the person's own config says.
fn common_options(env: &SshEnv, shared: bool) -> Result<Vec<String>, RunnerRefusal> {
    transport::build_common_options(
        env.config_file.as_deref(),
        env.known_hosts_file.as_deref(),
        env.control_dir.as_deref().filter(|_| shared),
        CONTROL_PERSIST_SECS,
    )
}

/// `-o` pairs for [`transport::KEEPALIVE_SSH_OPTIONS`]: a link that went silent
/// is dropped within about a minute instead of hanging the call until its
/// timeout.
fn keepalive_args() -> impl Iterator<Item = String> {
    transport::KEEPALIVE_SSH_OPTIONS
        .iter()
        .flat_map(|option| ["-o".to_string(), (*option).to_string()])
}

/// A non-interactive call: no prompt may be asked, no terminal is allocated.
/// `remote` is one fixed command string made of [`sh_quote`]d words.
pub fn batch_argv(env: &SshEnv, alias: &str, remote: &str) -> Result<Vec<String>, RunnerRefusal> {
    let mut args = common_options(env, true)?;
    args.extend(["-o".into(), "BatchMode=yes".into(), "-T".into()]);
    args.extend(keepalive_args());
    args.extend(["--".into(), alias.into(), remote.into()]);
    Ok(args)
}

/// The terminal host stream: a non-interactive call on a connection of its own.
/// It lives as long as the app uses the runner, so on a shared connection it
/// would hold the master open and put every short call on it, dead or alive.
pub fn stream_argv(env: &SshEnv, alias: &str, remote: &str) -> Result<Vec<String>, RunnerRefusal> {
    let mut args = common_options(env, false)?;
    args.extend(["-o".into(), "BatchMode=yes".into(), "-T".into()]);
    args.extend(keepalive_args());
    args.extend(["--".into(), alias.into(), remote.into()]);
    Ok(args)
}

/// Raw stdio forwarding (`ssh -W <remote_target>`) for environments where a
/// Windows pipe wrapper or login shell interferes with binary `PROTOCOL = 6`
/// framing over `ssh -T`. Does not allocate a TTY or invoke a remote shell.
pub fn stdio_forward_argv(
    env: &SshEnv,
    alias: &str,
    remote_target: &str,
) -> Result<Vec<String>, RunnerRefusal> {
    if !is_remote_text(remote_target)
        || remote_target.starts_with('-')
        || remote_target.chars().any(char::is_whitespace)
    {
        return Err(RunnerRefusal::new(
            Code::RunnerNotReady,
            "The stdio-forward target for ssh -W is empty, contains whitespace, or starts with '-'.",
        ));
    }
    let mut args = common_options(env, false)?;
    args.extend([
        "-o".into(),
        "BatchMode=yes".into(),
        "-W".into(),
        remote_target.into(),
    ]);
    args.extend(keepalive_args());
    args.extend(["--".into(), alias.into()]);
    Ok(args)
}

/// [`stream_argv`] over the connection a sign-in left open, for a host that
/// turned the stream's own login down. It joins that connection and never
/// becomes one: ssh takes the first value given for an option.
pub fn shared_stream_argv(
    env: &SshEnv,
    alias: &str,
    remote: &str,
) -> Result<Vec<String>, RunnerRefusal> {
    let mut args = vec!["-o".to_string(), "ControlMaster=no".to_string()];
    args.extend(batch_argv(env, alias, remote)?);
    Ok(args)
}

/// How long the check of [`agent_stream_argv`] may take.
const OWN_SIGNIN_TIMEOUT: Duration = Duration::from_secs(15);

/// The argv of a chat agent's stream. It takes a connection of its own, which
/// lives as long as the agent, unless the host lets nobody in without the person
/// (a password, a passphrase, a second factor) and a sign-in tab left a
/// connection open: then it runs over that one ([`shared_stream_argv`]).
/// Only a refused sign-in chooses the shared one, so a host the machine can
/// sign in to by itself never ties the agent to somebody else's connection.
pub fn agent_stream_argv(
    env: &SshEnv,
    alias: &str,
    remote: &str,
) -> Result<Vec<String>, RunnerRefusal> {
    let own = |remote: &str| stream_argv(env, alias, remote);
    if is_shared(env, alias) {
        let asked = run_confined(env, &own("true")?, None, OWN_SIGNIN_TIMEOUT, MAX_OUTPUT);
        let refused = asked.is_ok_and(|capped| {
            capped
                .run
                .check("Signing in")
                .is_err_and(|refusal| refusal.code == Code::SshAuthFailed)
        });
        if refused {
            return shared_stream_argv(env, alias, remote);
        }
    }
    own(remote)
}

/// The sign-in tab: ssh may ask the person anything, the host key is checked as
/// strictly as ever, and the connection stays for the batch calls to join.
/// `true` rather than no command, so exit 0 means the login went through. The
/// caller refuses an `env` with no `control_dir`: nothing would be kept.
pub fn signin_argv(env: &SshEnv, alias: &str) -> Result<Vec<String>, RunnerRefusal> {
    let mut args = transport::build_common_options(
        env.config_file.as_deref(),
        env.known_hosts_file.as_deref(),
        env.control_dir.as_deref(),
        SIGNIN_CONTROL_PERSIST_SECS,
    )?;
    args.extend(keepalive_args());
    args.push("-t".into());
    args.extend(["--".into(), alias.into(), "true".into()]);
    Ok(args)
}

/// `ssh -O <request>` about the shared connection to `alias`: `check` asks
/// whether it is open, `exit` closes it. Asks the local socket only.
fn control_argv(env: &SshEnv, alias: &str, request: &str) -> Result<Vec<String>, RunnerRefusal> {
    let mut args = common_options(env, true)?;
    args.extend(["-O".into(), request.into()]);
    args.extend(["--".into(), alias.into()]);
    Ok(args)
}

/// Whether a shared connection to `alias` is open now. `false` when it could
/// not be asked.
pub fn is_shared(env: &SshEnv, alias: &str) -> bool {
    env.control_dir.is_some() && control(env, alias, "check").is_ok_and(|run| run.status == 0)
}

fn control(env: &SshEnv, alias: &str, request: &str) -> Result<Run, RunnerRefusal> {
    let argv = control_argv(env, alias, request)?;
    run(env, &argv, None, CONTROL_CHECK_TIMEOUT, MAX_OUTPUT)
}

/// Closes the shared connection to `alias`, with everything that still uses it.
/// `false` when none was open. One that could not be closed is an error, and so
/// is not being able to ask.
pub fn end_shared(env: &SshEnv, alias: &str) -> Result<bool, RunnerRefusal> {
    if env.control_dir.is_none() {
        return Ok(false);
    }
    let asked = control(env, alias, "exit")?;
    if asked.status == 0 {
        return Ok(true);
    }
    if control(env, alias, "check")?.status == 0 {
        return Err(RunnerRefusal::new(
            Code::RemoteFailed,
            format!(
                "The sign-in is still open: ssh did not close it. {}",
                asked.stderr
            ),
        ));
    }
    Ok(false)
}

/// `ssh -G`: what the alias resolves to, without connecting.
pub fn config_argv(env: &SshEnv, alias: &str) -> Result<Vec<String>, RunnerRefusal> {
    let mut args = common_options(env, true)?;
    args.push("-G".into());
    args.extend(["--".into(), alias.into()]);
    Ok(args)
}

/// An interactive tab: ssh may ask the person (a passphrase, a password), a
/// terminal is allocated, and a dead link is noticed within a minute.
pub fn tab_argv(env: &SshEnv, alias: &str, remote: &str) -> Result<Vec<String>, RunnerRefusal> {
    let mut args = common_options(env, false)?;
    args.extend(keepalive_args());
    args.push("-t".into());
    args.extend(["--".into(), alias.into(), remote.into()]);
    Ok(args)
}

/// The program that removes names from an environment before it execs ssh.
const ENV_PROGRAM: &str = "/usr/bin/env";

/// Every environment name that must not reach an ssh child: the names the
/// terminal sets for a session ([`crate::runner::launch::STRIPPED_ENV`]), and
/// every `GITPULSE_*` name `vars` holds. Sorted, no duplicates. A name that is
/// not UTF-8 cannot be put on a command line, so it is left out here and
/// removed by [`command`] directly.
pub fn scrubbed_names(vars: impl IntoIterator<Item = std::ffi::OsString>) -> Vec<String> {
    transport::scrubbed_env_names_from(vars)
}

/// [`scrubbed_names`] for this process's environment.
pub fn scrubbed_env_names() -> Vec<String> {
    scrubbed_names(std::env::vars_os().map(|(name, _)| name))
}

/// The value of git's `core.sshCommand`: the same hard options, batch mode, and
/// each word quoted. Git's own environment scrub removes `GIT_SSH_COMMAND` and
/// the other `GIT_*` names but not `GITPULSE_*`, so the transport is named on
/// git's command line instead, behind `env -u` for every name
/// [`scrubbed_env_names`] holds: the session token never reaches the ssh that
/// git starts. Git appends its own options and the host, so there is no
/// trailing `--` (the alias rule already rules out a leading dash).
pub fn git_ssh_command(env: &SshEnv) -> Result<String, RunnerRefusal> {
    git_ssh_command_scrubbing(env, &scrubbed_env_names())
}

/// Quotes one word for `core.sshCommand` (`/bin/sh -c`). Allows the inner
/// double quotes around `UserKnownHostsFile="<path>"` when `<path>` itself
/// matches [`is_local_ssh_path`], while keeping [`sh_quote`] strict for all
/// other words.
fn quote_git_ssh_word(word: &str) -> Result<String, RunnerRefusal> {
    if let Some(path) = word
        .strip_prefix("UserKnownHostsFile=\"")
        .and_then(|rest| rest.strip_suffix('"'))
    {
        if is_local_ssh_path(path) {
            return Ok(format!("'{word}'"));
        }
    }
    sh_quote(word)
}

fn is_windows_ssh_binary(ssh: &Path) -> bool {
    let raw = ssh.to_string_lossy();
    let bytes = raw.as_bytes();
    raw.to_ascii_lowercase().ends_with(".exe")
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

/// [`git_ssh_command`] with the names to remove given, so a test can pass some.
pub fn git_ssh_command_scrubbing(
    env: &SshEnv,
    scrubbed: &[String],
) -> Result<String, RunnerRefusal> {
    git_ssh_command_for_platform(
        env,
        scrubbed,
        cfg!(windows) || is_windows_ssh_binary(&env.ssh),
    )
}

/// Builds `core.sshCommand` for either Unix (`'/usr/bin/env' '-u' ...`) or
/// Windows (no `/usr/bin/env`, forward-slash normalized local paths for Git
/// for Windows' POSIX `sh` and Win32-OpenSSH).
pub fn git_ssh_command_for_platform(
    env: &SshEnv,
    scrubbed: &[String],
    windows_target: bool,
) -> Result<String, RunnerRefusal> {
    let mut words: Vec<String> = Vec::new();
    if !windows_target {
        words.push(ENV_PROGRAM.to_string());
        for name in scrubbed {
            words.push("-u".into());
            words.push(name.clone());
        }
    }
    let ssh_word = env.ssh.to_string_lossy().into_owned();
    words.push(if windows_target {
        transport::normalize_ssh_path(&ssh_word)
    } else {
        ssh_word
    });
    let mut options = common_options(env, true)?;
    if windows_target {
        // Normalize any `-F <config_file>` path to forward slashes so Git for
        // Windows' `sh` and `ssh.exe` agree without backslash escaping.
        let mut iter = options.iter_mut();
        while let Some(arg) = iter.next() {
            if arg == "-F" {
                if let Some(path_arg) = iter.next() {
                    *path_arg = transport::normalize_ssh_path(path_arg);
                }
            }
        }
    }
    words.extend(options);
    words.extend(["-o".into(), "BatchMode=yes".into(), "-T".into()]);
    words.extend(keepalive_args());
    let quoted: Result<Vec<String>, RunnerRefusal> =
        words.iter().map(|w| quote_git_ssh_word(w)).collect();
    Ok(quoted?.join(" "))
}

/// Quoting carries any text safely, so what keeps a name on the runner honest
/// is checking the id itself.
fn check_session_id(sid: &str) -> Result<(), RunnerRefusal> {
    if wire::is_session_id(sid) {
        Ok(())
    } else {
        Err(RunnerRefusal::new(
            Code::UnknownSession,
            "That is not a session id.",
        ))
    }
}

/// The remote command of a session's first tab: attaches to the tmux session or
/// creates it, running `start.sh`. Only `start` uses it: a command that can
/// create a session can also run the agent again. It is one tmux invocation on
/// the runner's own socket that first starts the server and sets
/// [`wire::TMUX_OPTIONS`], so they apply whether the server is new or not.
pub fn attach_command(tmux: &str, sid: &str) -> Result<String, RunnerRefusal> {
    check_session_id(sid)?;
    let mut prelude = String::new();
    for word in wire::tmux_server_prelude() {
        prelude.push_str(&if word == ";" { sh_quote(";")? } else { word });
        prelude.push(' ');
    }
    Ok(format!(
        "{} -L {} {prelude}new-session -A -s {} {} {}",
        sh_quote(tmux)?,
        wire::TMUX_SOCKET,
        sh_quote(&wire::tmux_session(sid))?,
        sh_quote("/bin/sh")?,
        sh_quote(&format!("{}/start.sh", wire::session_dir(sid)))?
    ))
}

/// The remote command of every later tab: attaches to the session's tmux
/// session and does nothing else. `attach-session` cannot create a session, so
/// a session that ended in the meantime is an error in the tab, never a second
/// run of the agent with the prompt sent again.
pub fn reattach_command(tmux: &str, sid: &str) -> Result<String, RunnerRefusal> {
    check_session_id(sid)?;
    Ok(format!(
        "{} -L {} attach-session -t {}",
        sh_quote(tmux)?,
        wire::TMUX_SOCKET,
        sh_quote(&wire::tmux_session(sid))?
    ))
}

use crate::terminal::host::takeover::RESPECT_ENV;

/// The remote command for a runner's persistent `waylode-ptyd connect` bridge.
/// Validates that `waylode_ptyd` is an absolute single-line path and POSIX-quotes
/// it through [`sh_quote`], ensuring `$HOME/.waylode-runner/ptyd` exists before
/// execing `waylode-ptyd connect --dir "$HOME/.waylode-runner/ptyd"`. Without
/// `take_over` that `connect` leaves the runner to one already serving someone.
/// `env` sets that, since the login shell may be csh or fish.
pub fn ptyd_connect_command(waylode_ptyd: &str, take_over: bool) -> Result<String, RunnerRefusal> {
    if !waylode_ptyd.starts_with('/') || !is_remote_text(waylode_ptyd) {
        return Err(RunnerRefusal::new(
            Code::RunnerNotReady,
            "The recorded waylode-ptyd path is empty, not absolute, or holds a line break.",
        ));
    }
    let quoted_bin = sh_quote(waylode_ptyd)?;
    let respect = if take_over {
        String::new()
    } else {
        format!("env {}=1 ", RESPECT_ENV)
    };
    Ok(format!(
        "umask 077 && mkdir -p \"$HOME/{}/ptyd\" && exec {respect}{quoted_bin} connect --dir \"$HOME/{}/ptyd\"",
        wire::RUNNER_DIR,
        wire::RUNNER_DIR,
    ))
}

/// What one ssh call came back with.
#[derive(Debug)]
pub struct Run {
    pub status: i32,
    pub stdout: Vec<u8>,
    /// The tail of stderr: bounded, control characters removed, secrets masked.
    pub stderr: String,
}

impl Run {
    /// `Ok(self)` for exit 0. An ssh-level failure (exit 255) maps to the code
    /// that names why, and any other exit is the remote command's own failure,
    /// with the redacted stderr tail.
    pub fn check(self, what: &str) -> Result<Self, RunnerRefusal> {
        match self.status {
            0 => Ok(self),
            255 => Err(classify_failure(&self.stderr)),
            status => Err(RunnerRefusal::new(
                Code::RemoteFailed,
                format!(
                    "{what} failed on the runner (exit {status}): {}",
                    self.stderr
                ),
            )),
        }
    }
}

/// Which code an ssh-level failure (exit 255) is, from OpenSSH's own words. The
/// changed-key warning is checked before the unknown-key one, because it ends
/// with the same "Host key verification failed." line.
pub fn classify_failure(stderr: &str) -> RunnerRefusal {
    let lower = stderr.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    // What OpenSSH said, bounded and with credentials masked, for the two
    // refusals whose own words do not say which key or which method failed.
    let said = match stderr_tail(stderr.as_bytes()) {
        detail if detail.is_empty() => String::new(),
        detail => format!(" OpenSSH said: {detail}"),
    };
    if has("remote host identification has changed") || (has("offending") && has("key in")) {
        return RunnerRefusal::new(
            Code::HostKeyChanged,
            format!(
                "The runner's SSH host key is not the one on record, so Waylode refused to \
                 connect. OpenSSH said: {stderr}"
            ),
        );
    }
    // A negotiation failure is not an unknown key: no key was ever offered to
    // compare, so telling the person to "check the fingerprint" would send them
    // the wrong way. It is checked before the unknown-key words below, because
    // OpenSSH can follow it with "Host key verification failed." too.
    if has("no matching host key type") || has("no matching host key") {
        return RunnerRefusal::new(
            Code::HostKeyAlgorithm,
            format!(
                "SSH and the runner share no host key algorithm, so the connection was refused \
                 before any key could be checked. This is a configuration mismatch (an old \
                 OpenSSH on one side, or a HostKeyAlgorithms setting in ~/.ssh/config), not an \
                 unknown key. OpenSSH said: {stderr}"
            ),
        );
    }
    if has("host key verification failed") || has("strict checking") || has("is not known") {
        return RunnerRefusal::new(
            Code::HostKeyUnknown,
            format!(
                "The runner's SSH host key is not in known_hosts. Waylode never accepts an \
                 unknown key: pin the host public key when adding the runner or verify the \
                 fingerprint in OpenSSH first.{said}"
            ),
        );
    }
    if has("permission denied")
        || has("authentication failed")
        || has("too many authentication failures")
    {
        return RunnerRefusal::new(
            Code::SshAuthFailed,
            format!(
                "SSH could not authenticate to the runner without a prompt. Load the key into \
                 your agent (ssh-add) or use a key without a passphrase, then try again.{said}"
            ),
        );
    }
    RunnerRefusal::new(
        Code::RunnerUnreachable,
        format!("The runner could not be reached over SSH: {stderr}"),
    )
}

/// The ssh `Command` for `argv`, with `GITPULSE_*` removed from its
/// environment: the session capability token and the terminal id are the
/// laptop's, and ssh has no use for them. Private: [`run`] and [`run_confined`]
/// are its production callers, so every ssh child is bounded by
/// `run_bounded_capped` (the reason `tests/spawn_seam.rs` lists this file).
fn command(env: &SshEnv, argv: &[String]) -> Command {
    command_scrubbing(env, argv, std::env::vars_os().map(|(name, _)| name))
}

/// [`command`] with the environment's names given, so a test can pass some.
fn command_scrubbing(
    env: &SshEnv,
    argv: &[String],
    vars: impl IntoIterator<Item = std::ffi::OsString>,
) -> Command {
    let mut cmd = Command::new(&env.ssh);
    transport::apply_no_window(&mut cmd);
    cmd.args(argv);
    for name in vars {
        let lossy = name.to_string_lossy();
        if lossy.starts_with("GITPULSE_") || lossy.starts_with("WAYLODE_") {
            cmd.env_remove(&name);
        }
    }
    for name in crate::runner::launch::STRIPPED_ENV {
        cmd.env_remove(name);
    }
    cmd
}

/// The environment names an ssh child keeps; every other one is cleared
/// before a chat thread starts ssh (spec 004 D7, [T-06]). ssh sends a local variable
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
pub const SSH_ENV_KEEP: [&str; 10] = [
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
pub fn kept_env_names() -> impl Iterator<Item = &'static str> {
    SSH_ENV_KEEP.iter().chain(PLATFORM_ENV_KEEP.iter()).copied()
}

/// Clears `command`'s environment down to [`kept_env_names`]. A value the
/// command sets explicitly (the extended `PATH`) wins over the inherited one.
/// Every ssh that carries a command for a chat thread calls this last, so nothing
/// set before it survives: the batch calls through [`run_confined`], and the
/// long-lived agents through `mavi::ssh_command` and the `confine_ssh_env` of
/// [`crate::acp::AcpLaunchConfig`] and
/// [`crate::remote::codex_app_server::CodexLaunchConfig`]. `ssh -O check`
/// ([`is_shared`]) only asks a local socket and sends the host nothing.
pub fn confine_env(command: &mut std::process::Command) {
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

/// What one bounded ssh call came back with, including whether stdout hit `stdout_cap`.
#[derive(Debug)]
pub struct CappedRun {
    pub run: Run,
    pub truncated: bool,
}

/// Runs ssh with `argv` for a chat thread, feeding `stdin` when there is some:
/// its environment holds only what [`confine_env`] keeps, and stdout past
/// `stdout_cap` is cut and said so (`truncated`) instead of failing. `PATH` is
/// the one a GUI launch can see, so a `ProxyCommand` is found.
pub fn run_confined(
    env: &SshEnv,
    argv: &[String],
    stdin: Option<&[u8]>,
    timeout: Duration,
    stdout_cap: usize,
) -> Result<CappedRun, RunnerRefusal> {
    use crate::engine::process::Incomplete;
    let mut cmd = command(env, argv);
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = std::env::var_os("PATH");
    if let Some(path) =
        crate::engine::process::extended_child_path(path.as_deref(), home.as_deref())
    {
        cmd.env("PATH", path);
    }
    crate::engine::process::look_on_path_alone(&mut cmd);
    confine_env(&mut cmd);
    let (run, incomplete) = run_command(env, cmd, stdin, timeout, stdout_cap)?;
    let truncated = match incomplete {
        None => false,
        Some(Incomplete::OverCap(_)) => true,
        Some(reason) => return Err(incomplete_refusal(&reason)),
    };
    Ok(CappedRun { run, truncated })
}

/// Runs ssh with `argv`, feeding `stdin` when there is some. `Err` only when
/// ssh could not run or finished past the deadline; a command that ran and
/// failed is an `Ok(Run)` whose [`Run::check`] says so.
pub fn run(
    env: &SshEnv,
    argv: &[String],
    stdin: Option<&[u8]>,
    timeout: Duration,
    stdout_cap: usize,
) -> Result<Run, RunnerRefusal> {
    match run_command(env, command(env, argv), stdin, timeout, stdout_cap)? {
        (run, None) => Ok(run),
        (_, Some(reason)) => Err(incomplete_refusal(&reason)),
    }
}

fn incomplete_refusal(reason: &crate::engine::process::Incomplete) -> RunnerRefusal {
    RunnerRefusal::new(
        Code::RemoteFailed,
        format!(
            "The runner's answer was refused: its output {}.",
            reason.describe()
        ),
    )
}

/// How a refusal opens when ssh was started and ran past its deadline.
const SSH_TIMED_OUT: &str = "ssh did not finish in time";

/// Whether `refusal` says that ssh ran out of time, and not that it did not
/// start or that its answer could not be used.
pub(crate) fn timed_out(refusal: &RunnerRefusal) -> bool {
    refusal.message.starts_with(SSH_TIMED_OUT)
}

/// What [`run`] and [`run_confined`] share: the bounds, and what ssh said.
fn run_command(
    env: &SshEnv,
    cmd: Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
    stdout_cap: usize,
) -> Result<(Run, Option<crate::engine::process::Incomplete>), RunnerRefusal> {
    // The bounded runner feeds a child at most this much stdin. Saying so here,
    // in its own words, keeps an oversized send from surfacing later as "ssh did
    // not finish" (and a wrong `runner_unreachable`) after other work was done.
    let limit = crate::engine::process::MAX_OUTPUT_BYTES;
    if stdin.is_some_and(|bytes| bytes.len() > limit) {
        return Err(RunnerRefusal::new(
            Code::SnapshotRefused,
            format!(
                "What would be sent is larger than {} MiB, the most Waylode sends to a runner \
                 in one piece.",
                limit / (1024 * 1024)
            ),
        ));
    }
    if !env.available() {
        return Err(RunnerRefusal::new(
            Code::SshUnavailable,
            unavailable_message(&env.ssh),
        ));
    }
    let out = run_bounded_capped(cmd, "ssh", timeout, stdin, stdout_cap).map_err(|error| {
        use crate::engine::process::RunError;
        let what = match RunError::classify(error.message()) {
            RunError::Timeout => SSH_TIMED_OUT,
            RunError::SpawnNotFound | RunError::SpawnFailed => "ssh could not be started",
            RunError::Deferred | RunError::SlotWaitTimeout => "ssh was not started",
            RunError::Other => "ssh did not finish",
        };
        RunnerRefusal::new(
            Code::RunnerUnreachable,
            format!("{what}: {}", error.message()),
        )
    })?;
    Ok((
        Run {
            status: out.status_code,
            stdout: out.stdout,
            stderr: stderr_tail(&out.stderr),
        },
        out.incomplete,
    ))
}

/// Runs a validated [`transport::via::TransportCommandSpec`] (such as
/// `podman exec -i` or `docker exec -i`) through the gated process seam over
/// clean non-TTY stdio pipes.
pub fn run_transport_spec(
    spec: &transport::via::TransportCommandSpec,
    stdin: Option<&[u8]>,
    timeout: Duration,
    stdout_cap: usize,
) -> Result<Run, RunnerRefusal> {
    let limit = crate::engine::process::MAX_OUTPUT_BYTES;
    if stdin.is_some_and(|bytes| bytes.len() > limit) {
        return Err(RunnerRefusal::new(
            Code::SnapshotRefused,
            format!(
                "What would be sent is larger than {} MiB, the most Waylode sends to a runner \
                 in one piece.",
                limit / (1024 * 1024)
            ),
        ));
    }
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME");
    let arg_refs: Vec<&str> = spec.args.iter().map(String::as_str).collect();
    let mut cmd = crate::engine::process::build_capture_command(
        &spec.program,
        &arg_refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    if spec.windows_no_window {
        transport::apply_no_window(&mut cmd);
    }
    for name in &spec.scrubbed_env {
        cmd.env_remove(name);
    }
    for name in crate::runner::launch::STRIPPED_ENV {
        cmd.env_remove(name);
    }
    let out =
        run_bounded_capped(cmd, &spec.program, timeout, stdin, stdout_cap).map_err(|error| {
            RunnerRefusal::new(
                Code::RunnerUnreachable,
                format!("{} did not finish: {}", spec.program, error.message()),
            )
        })?;
    if let Some(reason) = out.incomplete {
        return Err(RunnerRefusal::new(
            Code::RemoteFailed,
            format!(
                "The runner's answer was refused: its output {}.",
                reason.describe()
            ),
        ));
    }
    Ok(Run {
        status: out.status_code,
        stdout: out.stdout,
        stderr: stderr_tail(&out.stderr),
    })
}

/// Whether `text` is a full container ID as podman and docker print it from
/// `run -d`: 64 lowercase hex digits. A runner is pinned to that ID, never to a
/// name, so a container later started under the same name is never adopted.
pub fn is_container_id(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The pinned SSH hop in front of a container on another host.
#[derive(Debug, Clone)]
struct SshHop {
    env: SshEnv,
    alias: String,
}

/// How a command reaches a container runner: `podman exec -i` / `docker exec
/// -i` on this machine, or the same `exec` sent to another host over the
/// runner's pinned ssh (its own `ssh_config` and `known_hosts`, the hard options
/// and batch mode every SSH runner call carries). Every command for a container
/// runner is built here, so none can run on that host outside the container.
#[derive(Debug, Clone)]
pub struct ExecRoute {
    via: transport::via::ViaTransport,
    hop: Option<SshHop>,
}

impl ExecRoute {
    /// `via` run on this machine.
    pub fn local(via: transport::via::ViaTransport) -> Self {
        Self { via, hop: None }
    }

    /// `via` run on the host `alias` names, reached with `env`. `env` must name
    /// the runner's own pinned `known_hosts`: a hop never falls back to the
    /// person's own file.
    pub fn over_ssh(
        via: transport::via::ViaTransport,
        env: SshEnv,
        alias: &str,
    ) -> Result<Self, RunnerRefusal> {
        validate_alias(alias)?;
        if env.known_hosts_file.is_none() {
            return Err(RunnerRefusal::new(
                Code::HostKeyUnknown,
                "The container's host has no pinned known_hosts file, so Waylode will not \
                 connect to it.",
            ));
        }
        Ok(Self {
            via,
            hop: Some(SshHop {
                env,
                alias: alias.to_string(),
            }),
        })
    }

    /// Whether the `exec` is sent to another host over ssh.
    pub fn is_remote(&self) -> bool {
        self.hop.is_some()
    }

    /// The command that runs `argv` inside the container over clean pipes.
    /// Over ssh, the container `exec` argv becomes one remote command of
    /// single-quoted words (`exec 'podman' 'exec' '-i' … '<id>' 'argv'…`), so
    /// the host's shell only ever runs the runtime, and any text in `argv`
    /// (spaces, `;`, `$()`, quotes, newlines) arrives as the same bytes.
    pub fn build_pipe_command(
        &self,
        argv: &[String],
    ) -> Result<transport::via::TransportCommandSpec, RunnerRefusal> {
        self.pipe_command(argv, batch_argv)
    }

    /// [`Self::build_pipe_command`] for the long-lived terminal host stream,
    /// which over ssh gets a connection of its own ([`stream_argv`]).
    pub fn build_stream_command(
        &self,
        argv: &[String],
    ) -> Result<transport::via::TransportCommandSpec, RunnerRefusal> {
        self.pipe_command(argv, stream_argv)
    }

    fn pipe_command(
        &self,
        argv: &[String],
        ssh_argv: fn(&SshEnv, &str, &str) -> Result<Vec<String>, RunnerRefusal>,
    ) -> Result<transport::via::TransportCommandSpec, RunnerRefusal> {
        let inner = self.via.build_pipe_command(argv)?;
        let Some(hop) = &self.hop else {
            return Ok(inner);
        };
        if !hop.env.available() {
            return Err(RunnerRefusal::new(
                Code::SshUnavailable,
                unavailable_message(&hop.env.ssh),
            ));
        }
        let mut words = Vec::with_capacity(inner.args.len() + 1);
        words.push(inner.program);
        words.extend(inner.args);
        let remote = transport::via::posix_exec_string(&words);
        Ok(transport::via::TransportCommandSpec {
            program: hop.env.ssh.to_string_lossy().into_owned(),
            args: ssh_argv(&hop.env, &hop.alias, &remote)?,
            stdio_clean: true,
            scrubbed_env: inner.scrubbed_env,
            windows_no_window: true,
        })
    }

    /// Git's `core.sshCommand` and `ssh.variant` for this route.
    ///
    /// Local: a wrapper that drops the options and dummy host git passes and
    /// runs git's last argument (the pack program and the quoted path) with
    /// `/bin/sh -c` inside the container. Remote: the runner's own pinned
    /// [`git_ssh_command`]; the container `exec` is then carried by
    /// [`Self::git_program`], which git puts verbatim at the front of the
    /// command the host's shell runs.
    pub fn git_transport(&self) -> Result<(String, &'static str), RunnerRefusal> {
        if let Some(hop) = &self.hop {
            return Ok((git_ssh_command(&hop.env)?, "ssh.variant=ssh"));
        }
        let spec = self
            .via
            .build_pipe_command(&["/bin/sh".into(), "-c".into()])?;
        let mut inner = String::from("while [ $# -gt 1 ]; do shift; done; exec ");
        inner.push_str(&sh_quote(&spec.program)?);
        for arg in &spec.args {
            inner.push(' ');
            inner.push_str(&sh_quote(arg)?);
        }
        inner.push_str(" \"$1\"");
        Ok((
            format!("sh -c {} _", sh_quote(&inner)?),
            "ssh.variant=simple",
        ))
    }

    /// The `--upload-pack` / `--receive-pack` program for `tool` (a path inside
    /// the container). Git places this text unquoted before the quoted
    /// repository path, so it is single-quoted words: just `tool` locally, and
    /// over ssh the container `exec` followed by `tool`, so the host's shell
    /// runs the runtime and the pack program runs in the container.
    pub fn git_program(&self, tool: &str) -> Result<String, RunnerRefusal> {
        if self.hop.is_none() {
            return sh_quote(tool);
        }
        let spec = self.via.build_pipe_command(&[tool.to_string()])?;
        let mut words = vec![sh_quote(&spec.program)?];
        for arg in &spec.args {
            words.push(sh_quote(arg)?);
        }
        Ok(words.join(" "))
    }
}

/// Writes `body` to `<dir>/<stem><suffix>`, mode 0600, creating `dir`. The path
/// must be one GitPulse will put on an ssh command line.
fn write_owned_ssh_file(
    dir: &Path,
    stem: &str,
    suffix: &str,
    what: &str,
    body: &[u8],
) -> Result<PathBuf, RunnerRefusal> {
    use std::io::Write as _;
    let refusal = |message: String| RunnerRefusal::new(Code::InvalidConfig, message);
    std::fs::create_dir_all(dir)
        .map_err(|_| refusal(format!("Could not create the folder for the {what} file.")))?;
    let path = dir.join(format!("{stem}{suffix}"));
    if !path.to_str().is_some_and(is_local_ssh_path) {
        return Err(refusal(format!(
            "The {what} path contains characters Waylode will not pass to ssh."
        )));
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut handle = options
        .open(&path)
        .map_err(|_| refusal(format!("Could not write the {what} file.")))?;
    handle
        .write_all(body)
        .and_then(|()| handle.sync_all())
        .map_err(|_| {
            let _ = std::fs::remove_file(&path);
            refusal(format!("Could not write the {what} file."))
        })?;
    Ok(path)
}

/// The folder, beside `runners.json`, that holds GitPulse-owned pinned
/// `known_hosts` files.
pub const KNOWN_HOSTS_DIR: &str = "runner-known-hosts";
/// The folder, beside `runners.json`, that holds GitPulse-owned `ssh_config`
/// files for provisioned hosts.
pub const SSH_CONFIGS_DIR: &str = "runner-ssh-configs";

/// Writes `line` (one `known_hosts` line from [`super::hostkey`]) to
/// `<base>/runner-known-hosts/<stem>.known_hosts`, mode 0600.
pub fn write_pinned_known_hosts(
    base: &Path,
    stem: &str,
    line: &str,
) -> Result<PathBuf, RunnerRefusal> {
    write_owned_ssh_file(
        &base.join(KNOWN_HOSTS_DIR),
        stem,
        ".known_hosts",
        "pinned known_hosts",
        line.as_bytes(),
    )
}

/// Writes the `ssh_config` that maps `reg.alias` to its host, port, user and
/// identity to `<base>/runner-ssh-configs/<stem>.ssh_config`, mode 0600.
/// `reg` must have passed [`super::provision::Registration::validate`].
pub fn write_provisioned_ssh_config(
    base: &Path,
    stem: &str,
    reg: &super::provision::Registration,
) -> Result<PathBuf, RunnerRefusal> {
    let body = format!(
        "Host {alias}\n  HostName {host}\n  Port {port}\n  User {user}\n  IdentityFile {identity}\n  IdentitiesOnly yes\n",
        alias = reg.alias,
        host = reg.host,
        port = reg.effective_port(),
        user = reg.user,
        identity = reg.identity_file,
    );
    write_owned_ssh_file(
        &base.join(SSH_CONFIGS_DIR),
        stem,
        ".ssh_config",
        "provisioned ssh_config",
        body.as_bytes(),
    )
}

/// A stream's child with its place in the process registry, which stops and
/// reaps it.
pub type StreamChild = (std::process::Child, crate::procguard::Registration);

/// Spawns a long-lived clean-pipe `ssh` child (stdin/stdout/stderr piped) with
/// all `GITPULSE_*`, `WAYLODE_*`, and [`crate::runner::launch::STRIPPED_ENV`]
/// variables scrubbed. Registered with procguard: it lives as long as the
/// connection it carries and never longer than this process.
pub fn spawn_stream(env: &SshEnv, argv: &[String]) -> Result<StreamChild, RunnerRefusal> {
    use std::process::Stdio;

    if !env.available() {
        return Err(RunnerRefusal::new(
            Code::SshUnavailable,
            unavailable_message(&env.ssh),
        ));
    }
    let mut cmd = command(env, argv);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::procguard::spawn(
        &mut cmd,
        "runner ssh stream",
        crate::procguard::Ownership::Owned,
    )
    .map_err(|error| {
        RunnerRefusal::new(
            Code::RunnerUnreachable,
            format!("ssh stream could not start: {error}"),
        )
    })
}

/// Spawns a long-lived clean-pipe child for a validated
/// [`transport::via::TransportCommandSpec`] (such as `podman exec -i` or
/// `docker exec -i`) with stdin/stdout/stderr piped and scrubbed environment,
/// registered with procguard like [`spawn_stream`].
pub fn spawn_transport_stream(
    spec: &transport::via::TransportCommandSpec,
) -> Result<StreamChild, RunnerRefusal> {
    use std::process::Stdio;

    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME");
    let arg_refs: Vec<&str> = spec.args.iter().map(String::as_str).collect();
    let mut cmd = crate::engine::process::build_capture_command(
        &spec.program,
        &arg_refs,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    if spec.windows_no_window {
        transport::apply_no_window(&mut cmd);
    }
    for name in &spec.scrubbed_env {
        cmd.env_remove(name);
    }
    for name in crate::runner::launch::STRIPPED_ENV {
        cmd.env_remove(name);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::procguard::spawn(
        &mut cmd,
        "runner transport stream",
        crate::procguard::Ownership::Owned,
    )
    .map_err(|error| {
        RunnerRefusal::new(
            Code::RunnerUnreachable,
            format!("{} stream could not start: {error}", spec.program),
        )
    })
}
/// The last [`MAX_STDERR_TAIL`] bytes of `stderr`, as printable text with
/// credentials masked.
pub fn stderr_tail(stderr: &[u8]) -> String {
    let start = stderr.len().saturating_sub(MAX_STDERR_TAIL);
    let text = String::from_utf8_lossy(&stderr[start..]);
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    crate::ledger::redact::full_text(clean.trim())
}

/// What `ssh -G` printed: the first value of each option. `ssh -G` prints one
/// lower-case `key value` line per option, so a repeat is not expected, and the
/// first one wins when there is one.
pub fn config_values(stdout: &[u8]) -> std::collections::BTreeMap<String, String> {
    let mut values = std::collections::BTreeMap::new();
    for line in String::from_utf8_lossy(stdout).lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        values
            .entry(key.to_string())
            .or_insert_with(|| value.trim().to_string());
    }
    values
}

/// The `ssh -G` options a target is bound to: where the connection goes and how
/// it gets there. An approval is tied to these, not to the alias, so an alias
/// that is edited to point elsewhere stops being the host that was approved.
const TARGET_OPTIONS: [&str; 6] = [
    "hostname",
    "port",
    "user",
    "proxyjump",
    "proxycommand",
    "hostkeyalias",
];

/// The one owner of the digest that says "this is the same place". Hex SHA-256
/// of the [`TARGET_OPTIONS`] as `ssh -G` resolved them, with the options that
/// are not set written as empty so that setting one changes the digest.
///
/// A host that does not name its `hostname` is refused: nothing was resolved.
pub fn resolved_target_hash(config_stdout: &[u8]) -> Result<String, RunnerRefusal> {
    use sha2::{Digest, Sha256};
    let values = config_values(config_stdout);
    if values.get("hostname").is_none_or(|host| host.is_empty()) {
        return Err(RunnerRefusal::new(
            Code::RunnerUnreachable,
            "ssh could not say where that alias goes.",
        ));
    }
    let mut text = String::from("waylode-target-v1\n");
    for option in TARGET_OPTIONS {
        let value = values.get(option).map_or("", String::as_str);
        text.push_str(option);
        text.push('=');
        text.push_str(value);
        text.push('\n');
    }
    Ok(Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::procguard::LockedSpawn as _;

    fn env(control: Option<&str>, config: Option<&str>) -> SshEnv {
        SshEnv {
            ssh: PathBuf::from(SSH_PATH),
            config_file: config.map(PathBuf::from),
            known_hosts_file: None,
            control_dir: control.map(PathBuf::from),
        }
    }

    fn has_option(argv: &[String], option: &str) -> bool {
        argv.windows(2).any(|w| w[0] == "-o" && w[1] == option)
    }

    #[test]
    fn every_argv_forces_strict_host_keys_and_no_forwarding() {
        for e in [
            env(None, None),
            env(Some("/tmp/gp-ssh"), Some("/x/ssh_config")),
        ] {
            let all = [
                batch_argv(&e, "mini", "'true'").unwrap(),
                tab_argv(&e, "mini", "'true'").unwrap(),
                stream_argv(&e, "mini", "'true'").unwrap(),
                shared_stream_argv(&e, "mini", "'true'").unwrap(),
                signin_argv(&e, "mini").unwrap(),
                control_argv(&e, "mini", "check").unwrap(),
                control_argv(&e, "mini", "exit").unwrap(),
                config_argv(&e, "mini").unwrap(),
            ];
            for argv in all {
                for required in [
                    "StrictHostKeyChecking=yes",
                    "ForwardAgent=no",
                    "ForwardX11=no",
                    "ClearAllForwardings=yes",
                    "PermitLocalCommand=no",
                    "ConnectTimeout=10",
                    "RemoteCommand=none",
                ] {
                    assert!(
                        has_option(&argv, required),
                        "{required} missing in {argv:?}"
                    );
                }
                assert!(
                    !argv.iter().any(|a| a.starts_with("StrictHostKeyChecking=")
                        && a != "StrictHostKeyChecking=yes"),
                    "{argv:?}"
                );
                // The alias follows `--`, so it can never be read as an option.
                let dashes = argv.iter().position(|a| a == "--").unwrap();
                assert_eq!(argv[dashes + 1], "mini");
            }
            let git = git_ssh_command(&e).unwrap();
            for required in [
                "StrictHostKeyChecking=yes",
                "ForwardAgent=no",
                "ClearAllForwardings=yes",
                "BatchMode=yes",
            ] {
                assert!(git.contains(required), "{required} missing in {git}");
            }
            assert!(
                !git.trim_end().ends_with("--"),
                "git appends its own options and host"
            );
        }
        let batch = batch_argv(&env(None, None), "mini", "'true'").unwrap();
        assert!(has_option(&batch, "BatchMode=yes") && batch.contains(&"-T".to_string()));
        let tab = tab_argv(&env(None, None), "mini", "'true'").unwrap();
        assert!(
            !has_option(&tab, "BatchMode=yes"),
            "a tab may ask the person"
        );
        assert!(tab.contains(&"-t".to_string()) && has_option(&tab, "ServerAliveInterval=15"));
        assert!(has_option(&tab, "ServerAliveCountMax=4"));
    }

    #[test]
    fn the_module_never_spells_an_option_that_accepts_an_unknown_host_key() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/runner");
        // Assembled here so this file does not contain what it forbids.
        let needles = [
            ["accept", "-new"].concat(),
            ["StrictHostKeyChecking", "=no"].concat(),
            ["StrictHostKeyChecking", " no"].concat(),
            ["UserKnownHostsFile", "=/dev/null"].concat(),
        ];
        let mut scanned = 0;
        let mut stack = vec![dir];
        while let Some(path) = stack.pop() {
            for entry in std::fs::read_dir(&path).unwrap() {
                let entry = entry.unwrap().path();
                if entry.is_dir() {
                    stack.push(entry);
                    continue;
                }
                let text = std::fs::read_to_string(&entry).unwrap_or_default();
                scanned += 1;
                for needle in &needles {
                    assert!(
                        !text.contains(needle.as_str()),
                        "{} holds {needle}",
                        entry.display()
                    );
                }
            }
        }
        assert!(scanned >= 8, "the scan read only {scanned} files");
    }

    #[test]
    fn aliases_with_leading_dash_or_shell_chars_are_refused() {
        for good in ["mini", "mac-mini.local", "a", "build_box-2", "A1.b"] {
            assert!(validate_alias(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "-oProxyCommand=x",
            "-F",
            "a b",
            "a;b",
            "a$(b)",
            "a`b`",
            "a'b",
            "a\"b",
            "a\nb",
            "a/b",
            ".hidden",
            "_x",
            "a..b",
            "x.lock",
            "x.",
            &"a".repeat(65),
        ] {
            assert!(validate_alias(bad).is_err(), "{bad:?}");
        }
        assert!(validate_alias(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn sh_quote_single_quotes_anything_on_one_line() {
        assert_eq!(
            sh_quote("/opt/homebrew/bin/git").unwrap(),
            "'/opt/homebrew/bin/git'"
        );
        assert_eq!(sh_quote("/Users/a b/c").unwrap(), "'/Users/a b/c'");
        assert_eq!(sh_quote("/tmp/gp-ssh/%C").unwrap(), "'/tmp/gp-ssh/%C'");
        assert_eq!(sh_quote("a'b").unwrap(), "'a'\\''b'");
        assert_eq!(sh_quote("a$(b)`c`").unwrap(), "'a$(b)`c`'");
        assert_eq!(sh_quote("~").unwrap(), "'~'");
        for bad in ["", "a\nb", "a\rb", "a\0b"] {
            assert!(sh_quote(bad).is_err(), "{bad:?}");
        }
    }

    // Windows: the round trip runs `/bin/sh`, which is not there.
    #[cfg(unix)]
    #[test]
    fn quote_for_script_round_trips_through_a_real_shell() {
        for text in [
            "plain",
            "it's",
            "a b",
            "$(touch /tmp/x)",
            "`id`",
            "line\nbreak",
            "--flag=\"v\"",
            "back\\slash",
            "",
        ] {
            let quoted = quote_for_script(text).unwrap();
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf '%s' {quoted}"))
                .output_locked()
                .unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), text, "{quoted}");
        }
        assert!(quote_for_script("a\0b").is_err());
    }

    /// `ControlPath=none` and no other sharing option.
    fn assert_sharing_is_off(argv: &[String]) {
        let sharing: Vec<&String> = argv.iter().filter(|a| a.starts_with("Control")).collect();
        assert_eq!(sharing, ["ControlPath=none"], "{argv:?}");
    }

    /// The stream lives as long as the app: on the shared connection it would
    /// hold the master open and every short call would ride it.
    #[test]
    fn the_terminal_host_stream_and_a_tab_never_share_a_connection() {
        let e = env(Some("/tmp/gp-ssh"), None);
        let stream = stream_argv(&e, "mini", "'true'").unwrap();
        assert_sharing_is_off(&stream);
        assert_sharing_is_off(&tab_argv(&e, "mini", "'true'").unwrap());
        assert!(has_option(&stream, "BatchMode=yes") && stream.contains(&"-T".to_string()));
        assert!(has_option(&stream, "ServerAliveInterval=15"));

        let route = ExecRoute::over_ssh(
            transport::via::ViaTransport::oci_exec("podman", "a".repeat(64), None, None).unwrap(),
            SshEnv {
                ssh: std::env::current_exe().unwrap(),
                known_hosts_file: Some(PathBuf::from("/tmp/gp.known_hosts")),
                ..e
            },
            "mini",
        )
        .unwrap();
        let argv = ["true".to_string()];
        assert_sharing_is_off(&route.build_stream_command(&argv).unwrap().args);
        assert!(has_option(
            &route.build_pipe_command(&argv).unwrap().args,
            "ControlMaster=auto"
        ));
    }

    /// Real OpenSSH: the stream that takes a sign-in's connection never becomes
    /// one itself, and the sign-in outlives its tab.
    #[cfg(unix)]
    #[test]
    fn a_joined_stream_is_no_master_and_a_sign_in_is_kept() {
        if !Path::new(SSH_PATH).exists() {
            return;
        }
        let e = env(Some("/tmp/gp-ssh"), Some("/dev/null"));
        let resolved = |argv: Vec<String>| {
            let mut resolve = vec!["-G".to_string()];
            resolve.extend(argv);
            let out = command(&e, &resolve).output_locked().unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).to_lowercase()
        };
        let stream = resolved(shared_stream_argv(&e, "mini", "'true'").unwrap());
        assert!(stream.contains("controlmaster false"), "{stream}");
        assert!(stream.contains("controlpath /tmp/gp-ssh/"), "{stream}");
        assert!(stream.contains("batchmode yes"), "{stream}");
        let signin = resolved(signin_argv(&e, "mini").unwrap());
        assert!(signin.contains("controlmaster auto"), "{signin}");
        assert!(signin.contains("controlpersist 600"), "{signin}");
        assert!(signin.contains("batchmode no"), "{signin}");
    }

    /// Real OpenSSH: neither the person's own sharing nor their `RemoteCommand`
    /// reaches a call.
    #[cfg(unix)]
    #[test]
    fn a_persons_sharing_and_remote_command_do_not_reach_a_call() {
        if !Path::new(SSH_PATH).exists() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::write(
            &config,
            "Host *\n  ControlMaster auto\n  ControlPath /tmp/personal-%C\n  \
             ControlPersist yes\n  RemoteCommand tmux attach\n",
        )
        .unwrap();
        let e = env(None, config.to_str());
        for argv in [
            batch_argv(&e, "mini", "'true'").unwrap(),
            tab_argv(&e, "mini", "'true'").unwrap(),
            stream_argv(&e, "mini", "'true'").unwrap(),
        ] {
            let mut resolve = vec!["-G".to_string()];
            // The remote command stays: with a `RemoteCommand` ssh refuses it.
            resolve.extend(argv);
            let out = command(&e, &resolve).output_locked().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).to_lowercase();
            assert!(out.status.success(), "{out:?}");
            assert!(!text.contains("personal-"), "{text}");
            assert!(!text.contains("tmux attach"), "{text}");
        }
    }

    #[test]
    fn a_long_control_path_turns_multiplexing_off() {
        let base = tempfile::tempdir().unwrap();
        let short = control_dir_in(base.path());
        // A test temp directory is short enough on every platform CI uses.
        if let Ok(dir) = &short {
            assert!(dir.ends_with(CONTROL_DIR_NAME));
        }
        let long = base.path().join("x".repeat(80));
        let refusal = control_dir_in(&long).unwrap_err();
        assert!(refusal.contains("over the"), "{refusal}");
        assert!(!long.exists(), "a refused directory is not created");
        // With no verified directory, sharing is off, the person's own included.
        let argv = batch_argv(&env(None, None), "mini", "'true'").unwrap();
        assert_sharing_is_off(&argv);
        let shared = batch_argv(&env(Some("/tmp/gp-ssh"), None), "mini", "'true'").unwrap();
        assert!(
            has_option(&shared, "ControlMaster=auto")
                && has_option(&shared, "ControlPath=/tmp/gp-ssh/%C")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_control_directory_that_is_not_private_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        // A short base: the socket-path length check runs before the privacy
        // check, and a macOS $TMPDIR alone is nearly the whole budget.
        let base = tempfile::Builder::new()
            .prefix("gp")
            .tempdir_in("/tmp")
            .unwrap();
        let dir = base.path().join(CONTROL_DIR_NAME);
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let refusal = control_dir_in(base.path()).unwrap_err();
        assert!(refusal.contains("accessible to other users"), "{refusal}");
        std::fs::remove_dir(&dir).unwrap();
        std::os::unix::fs::symlink(base.path(), &dir).unwrap();
        let refusal = control_dir_in(base.path()).unwrap_err();
        assert!(refusal.contains("not a plain directory"), "{refusal}");
    }

    /// An agent takes the connection a sign-in tab left open only where ssh gets
    /// no connection of its own.
    #[cfg(unix)]
    #[test]
    fn an_agent_takes_the_shared_connection_only_where_it_must() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let ssh = tmp.path().join("ssh");
        let mut e = env(Some("/tmp/ctl"), None);
        e.ssh = ssh.clone();
        for (open, own, shared) in [
            ("exit 0", "exit 0", false),
            (
                "exit 0",
                "echo 'me@mini: Permission denied (keyboard-interactive).' >&2; exit 255",
                true,
            ),
            // Down is not refused: its own attempt says so.
            (
                "exit 0",
                "echo 'ssh: connect to host mini port 22: Connection refused' >&2; exit 255",
                false,
            ),
            ("exit 1", "exit 255", false),
        ] {
            crate::procguard::with_inheritance_lock(|| {
                std::fs::write(
                    &ssh,
                    format!("#!/bin/sh\ncase \" $* \" in *' -O '*) {open} ;; esac\n{own}\n"),
                )?;
                std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755))
            })
            .unwrap();
            let want = if shared {
                shared_stream_argv(&e, "mini", "agent")
            } else {
                stream_argv(&e, "mini", "agent")
            };
            assert_eq!(
                agent_stream_argv(&e, "mini", "agent").unwrap(),
                want.unwrap(),
                "{open} / {own}"
            );
        }
    }

    #[test]
    fn exit_255_is_classified_by_what_openssh_said() {
        let code = |text: &str| classify_failure(text).code;
        assert_eq!(
            code("No ED25519 host key is known for mini and you have requested strict checking.\nHost key verification failed."),
            Code::HostKeyUnknown
        );
        assert_eq!(
            code("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nOffending ECDSA key in /Users/a/.ssh/known_hosts:3\nHost key verification failed."),
            Code::HostKeyChanged
        );
        assert_eq!(
            code("mini: Permission denied (publickey)."),
            Code::SshAuthFailed
        );
        assert_eq!(
            code("ssh: connect to host mini port 22: Connection timed out"),
            Code::RunnerUnreachable
        );
        assert_eq!(
            code("ssh: Could not resolve hostname mini: nodename nor servname provided"),
            Code::RunnerUnreachable
        );
        assert_eq!(code("something nobody has seen"), Code::RunnerUnreachable);
    }

    #[test]
    fn the_ssh_child_env_has_no_session_token() {
        let cmd = command(&env(None, None), &["-G".to_string()]);
        let removed: Vec<String> = cmd
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        for name in [
            crate::terminal::orchestrate::SESSION_TOKEN_ENV,
            crate::terminal::TERMINAL_SESSION_ENV,
        ] {
            assert!(
                removed.iter().any(|r| r == name),
                "{name} must be removed: {removed:?}"
            );
        }
    }

    /// The names the terminal sets plus any other `GITPULSE_*` the environment
    /// holds are removed from the ssh child itself and named in git's transport
    /// command; names that are not GITPULSE_* are left alone.
    #[test]
    fn every_gitpulse_name_is_scrubbed_from_the_ssh_child_and_from_gits_transport() {
        let vars = [
            std::ffi::OsString::from("GITPULSE_SOME_FUTURE_NAME"),
            std::ffi::OsString::from("GITPULSE_AGENT_KIND"),
            std::ffi::OsString::from("PATH"),
            std::ffi::OsString::from("NOT_GITPULSE_X"),
        ];
        let names = scrubbed_names(vars.clone());
        assert!(names.contains(&"GITPULSE_SOME_FUTURE_NAME".to_string()));
        for fixed in crate::runner::launch::STRIPPED_ENV {
            assert!(names.contains(&fixed.to_string()), "{fixed}: {names:?}");
        }
        assert!(!names.iter().any(|n| n == "PATH" || n == "NOT_GITPULSE_X"));
        assert_eq!(
            names.iter().filter(|n| *n == "GITPULSE_AGENT_KIND").count(),
            1,
            "no duplicates"
        );

        // The ssh child: removed from its environment.
        let cmd = command_scrubbing(&env(None, None), &["-G".to_string()], vars.clone());
        let removed: Vec<String> = cmd
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        assert!(
            removed.iter().any(|r| r == "GITPULSE_SOME_FUTURE_NAME"),
            "{removed:?}"
        );
        assert!(!removed.iter().any(|r| r == "PATH"), "{removed:?}");

        // Git's transport: `env -u <name>` for each, before the ssh program.
        let git = git_ssh_command_scrubbing(&env(None, None), &names).unwrap();
        assert!(git.starts_with("'/usr/bin/env' '-u' "), "{git}");
        for name in &names {
            assert!(git.contains(&format!("'-u' '{name}'")), "{name} in {git}");
        }
        let env_end = git.rfind("'-u' '").unwrap();
        let ssh_at = git.find("'/usr/bin/ssh'").expect("the ssh program follows");
        assert!(env_end < ssh_at, "ssh comes after every -u: {git}");
        // The real helper reads the process's own environment and always names
        // the six the terminal sets.
        let own = git_ssh_command(&env(None, None)).unwrap();
        assert!(own.contains("'GITPULSE_SESSION_TOKEN'"), "{own}");
    }

    #[test]
    fn an_unknown_key_and_a_failed_sign_in_keep_what_openssh_said() {
        let unknown = classify_failure(
            "\x1b[31mNo ED25519 host key is known for mini and you have requested strict checking.\nHost key verification failed.",
        );
        assert_eq!(unknown.code, Code::HostKeyUnknown);
        assert!(
            unknown
                .message
                .contains("OpenSSH said: [31mNo ED25519 host key is known for mini"),
            "{}",
            unknown.message
        );
        assert!(
            !unknown.message.contains('\x1b'),
            "control characters are stripped: {}",
            unknown.message
        );

        let secret = "sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let auth = classify_failure(&format!(
            "Permission denied (publickey,keyboard-interactive). token={secret}"
        ));
        assert_eq!(auth.code, Code::SshAuthFailed);
        // No message text in these failures: it is tainted by the credential
        // (CodeQL rust/cleartext-logging).
        assert!(auth
            .message
            .contains("OpenSSH said: Permission denied (publickey,keyboard-interactive)."));
        assert!(!auth.message.contains(secret), "credentials are not masked");
    }

    #[test]
    fn a_host_key_algorithm_mismatch_is_not_an_unknown_key() {
        let text = "Unable to negotiate with 10.0.0.2 port 22: no matching host key type found. Their offer: ssh-rsa";
        let error = classify_failure(text);
        assert_eq!(error.code, Code::HostKeyAlgorithm);
        assert!(
            !error.message.contains("fingerprint"),
            "it must not send the person to compare a fingerprint: {}",
            error.message
        );
        assert!(
            error.message.contains("HostKeyAlgorithms"),
            "{}",
            error.message
        );
        // The same words followed by OpenSSH's closing line are still a mismatch.
        assert_eq!(
            classify_failure(&format!("{text}\nHost key verification failed.")).code,
            Code::HostKeyAlgorithm
        );
        // A genuinely unknown key keeps its code.
        assert_eq!(
            classify_failure("Host key verification failed.").code,
            Code::HostKeyUnknown
        );
    }

    #[test]
    fn what_cannot_fit_in_one_send_is_refused_in_its_own_words_before_ssh_runs() {
        let oversized = vec![0u8; crate::engine::process::MAX_OUTPUT_BYTES + 1];
        let missing = SshEnv {
            ssh: PathBuf::from("/nonexistent/ssh"),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        };
        let error = run(
            &missing,
            &["-G".to_string()],
            Some(&oversized),
            Duration::from_secs(1),
            MAX_OUTPUT,
        )
        .unwrap_err();
        assert_eq!(error.code, Code::SnapshotRefused, "{}", error.message);
        assert!(error.message.contains("MiB"), "{}", error.message);
    }

    #[test]
    fn the_default_sharing_directory_is_short_enough_where_tmpdir_was_not() {
        // macOS: the home directory, never $TMPDIR; elsewhere the runtime
        // directory first.
        let home = Some(PathBuf::from("/Users/someone"));
        let runtime = Some(PathBuf::from("/run/user/1000"));
        if cfg!(target_os = "macos") {
            assert_eq!(control_base(home.clone(), runtime.clone()), home);
        } else {
            assert_eq!(control_base(home.clone(), runtime.clone()), runtime);
            assert_eq!(control_base(home.clone(), None), home);
        }
        assert_eq!(control_base(None, None), None);
        // A realistic home leaves the socket under the limit...
        let dir = PathBuf::from("/Users/a-long-account-name").join(CONTROL_DIR_NAME);
        assert_eq!(socket_path_error(&dir), None, "{dir:?}");
        // ...where the old location (macOS's $TMPDIR plus `gp-ssh`) did not.
        let old = PathBuf::from("/var/folders/9z/x1y2z3a4b5c6d7e8f9g0h1i2j3k4/T/gp-ssh");
        assert!(socket_path_error(&old).is_some(), "{old:?}");
        // Still honest when even the short location is too long.
        let long = PathBuf::from(format!("/home/{}", "x".repeat(60))).join(CONTROL_DIR_NAME);
        assert!(socket_path_error(&long).unwrap().contains("over the"));
    }

    #[test]
    fn a_session_tab_after_the_first_attaches_and_cannot_create() {
        let first = attach_command("/usr/bin/tmux", "0123456789abcdef").unwrap();
        let later = reattach_command("/usr/bin/tmux", "0123456789abcdef").unwrap();
        assert!(first.contains("new-session -A"), "{first}");
        assert!(first.contains("start.sh"), "{first}");
        assert!(
            later.contains("attach-session -t 'wl-0123456789abcdef'"),
            "{later}"
        );
        for forbidden in ["new-session", "start.sh", " sh ", "/bin/sh"] {
            assert!(!later.contains(forbidden), "{forbidden} in {later}");
        }
        // A tool path with shell syntax in it is data: one quoted word.
        assert_eq!(
            reattach_command("/opt/tmux; rm -rf ~", "0123456789abcdef").unwrap(),
            "'/opt/tmux; rm -rf ~' -L waylode attach-session -t 'wl-0123456789abcdef'"
        );
        // An id is checked, not quoted.
        assert!(reattach_command("/opt/tmux", "x'y").is_err());
    }

    #[test]
    fn stderr_tails_are_bounded_clean_and_masked() {
        let token = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyzA");
        let long = format!("{}\x1b[31mred\x1b[0m token={token}", "x".repeat(10_000));
        let tail = stderr_tail(long.as_bytes());
        assert!(tail.len() <= MAX_STDERR_TAIL + 64, "{}", tail.len());
        assert!(!tail.contains('\x1b'));
        assert!(!tail.contains(token), "a credential must be masked");
        // Masked for the header it is in, not for its own shape.
        let tail = stderr_tail(b"remote: Authorization: Bearer shorttok\nfatal: denied");
        assert!(!tail.contains("shorttok"));
        assert!(tail.ends_with("fatal: denied"), "{tail}");
    }

    #[test]
    fn known_hosts_with_spaces_is_quoted_for_openssh_and_git_ssh_command() {
        let kh_path = "/Users/dev/Library/Application Support/GitPulse/runner-known-hosts/r-1234567890ab.known_hosts";
        let e = SshEnv {
            ssh: PathBuf::from(SSH_PATH),
            config_file: Some(PathBuf::from("/dev/null")),
            known_hosts_file: Some(PathBuf::from(kh_path)),
            control_dir: None,
        };
        let expected_opt = format!("UserKnownHostsFile=\"{kh_path}\"");
        for argv in [
            batch_argv(&e, "mini", "'true'").unwrap(),
            tab_argv(&e, "mini", "'true'").unwrap(),
            config_argv(&e, "mini").unwrap(),
        ] {
            assert!(has_option(&argv, &expected_opt), "{argv:?}");
        }
        let git_cmd = git_ssh_command_scrubbing(&e, &["GITPULSE_SESSION_TOKEN".into()]).unwrap();
        assert!(
            git_cmd.contains(&format!("'-o' '{expected_opt}'")),
            "{git_cmd}"
        );

        // Unsafe characters in known_hosts_file are always refused.
        for bad in [
            "",
            "/tmp/a\"b.known_hosts",
            "/tmp/a'b.known_hosts",
            "/tmp/a\nb.known_hosts",
            "/tmp/a\rb.known_hosts",
            "/tmp/a\0b.known_hosts",
            "/tmp/a;b.known_hosts",
            "/tmp/a$b.known_hosts",
        ] {
            let bad_env = SshEnv {
                known_hosts_file: Some(PathBuf::from(bad)),
                ..e.clone()
            };
            assert_eq!(
                batch_argv(&bad_env, "mini", "'true'").unwrap_err().code,
                Code::InvalidConfig,
                "{bad:?}"
            );
            assert_eq!(
                git_ssh_command_scrubbing(&bad_env, &[]).unwrap_err().code,
                Code::InvalidConfig,
                "{bad:?}"
            );
        }
        // Any other word is one POSIX single-quoted word, double quotes and all.
        assert_eq!(
            quote_git_ssh_word("ControlPath=\"/tmp/a\"").unwrap(),
            "'ControlPath=\"/tmp/a\"'"
        );

        // Real OpenSSH `ssh -G` parsing check for paths containing "Application Support".
        #[cfg(unix)]
        if Path::new(SSH_PATH).is_file() {
            let argv = config_argv(&e, "mini").unwrap();
            let direct = std::process::Command::new(SSH_PATH)
                .args(&argv)
                .output_locked()
                .unwrap();
            assert!(
                direct.status.success(),
                "{}",
                String::from_utf8_lossy(&direct.stderr)
            );
            let direct_out = String::from_utf8_lossy(&direct.stdout);
            assert!(
                direct_out
                    .lines()
                    .any(|line| line.trim() == format!("userknownhostsfile {kh_path}")),
                "expected full unsplit path in ssh -G output:\n{direct_out}"
            );

            // And through `/bin/sh -c` just as Git runs `core.sshCommand`.
            let sh_out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("{git_cmd} -G -- mini"))
                .output_locked()
                .unwrap();
            assert!(
                sh_out.status.success(),
                "{}",
                String::from_utf8_lossy(&sh_out.stderr)
            );
            let sh_stdout = String::from_utf8_lossy(&sh_out.stdout);
            assert!(
                sh_stdout
                    .lines()
                    .any(|line| line.trim() == format!("userknownhostsfile {kh_path}")),
                "expected full unsplit path via git_ssh_command:\n{sh_stdout}"
            );
        }
    }

    #[test]
    fn the_attach_command_quotes_every_word_and_names_no_person_text() {
        let command = attach_command("/opt/homebrew/bin/tmux", "0123456789abcdef").unwrap();
        assert_eq!(
            command,
            "'/opt/homebrew/bin/tmux' -L waylode start-server ';' \
             set-option -sq extended-keys on ';' set-option -sq focus-events on ';' \
             set-option -sq set-clipboard on ';' set-option -gq allow-passthrough on ';' \
             new-session -A -s 'wl-0123456789abcdef' '/bin/sh' \
             '.waylode-runner/sessions/0123456789abcdef/start.sh'"
        );
        assert!(attach_command("/opt/tmux; rm -rf ~", "0123456789abcdef")
            .unwrap()
            .starts_with("'/opt/tmux; rm -rf ~' -L waylode "));
        for bad_sid in ["x'y", "", "0123456789ABCDEF", "0123456789abcdef0"] {
            assert!(attach_command("/opt/tmux", bad_sid).is_err(), "{bad_sid:?}");
        }
    }

    #[test]
    fn windows_git_ssh_command_omits_usr_bin_env_and_normalizes_paths() {
        let win_env = SshEnv {
            ssh: PathBuf::from(transport::WINDOWS_OPENSSH_PATH),
            config_file: Some(PathBuf::from(
                r"C:\Users\alice\AppData\Roaming\waylode\runner-ssh-configs\r-1.ssh_config",
            )),
            known_hosts_file: Some(PathBuf::from(
                r"C:\Users\alice\AppData\Roaming\waylode\runner-known-hosts\r-1.known_hosts",
            )),
            control_dir: None,
        };
        let cmd = git_ssh_command_for_platform(&win_env, &["GITPULSE_SESSION_TOKEN".into()], true)
            .unwrap();
        assert!(!cmd.contains("/usr/bin/env"), "{cmd}");
        assert!(
            cmd.starts_with("'C:/Windows/System32/OpenSSH/ssh.exe' "),
            "{cmd}"
        );
        assert!(
            cmd.contains(
                "'C:/Users/alice/AppData/Roaming/waylode/runner-ssh-configs/r-1.ssh_config'"
            ),
            "{cmd}"
        );
        assert!(
            cmd.contains(
                r#"'UserKnownHostsFile="C:/Users/alice/AppData/Roaming/waylode/runner-known-hosts/r-1.known_hosts"'"#
            ),
            "{cmd}"
        );
        assert!(cmd.contains("'ControlPath=none'"), "{cmd}");
        assert!(cmd.contains("'BatchMode=yes'"), "{cmd}");
        assert!(cmd.contains("'-T'"), "{cmd}");
    }

    #[test]
    fn stdio_forward_argv_builds_hardened_ssh_w_and_rejects_unsafe_targets() {
        let e = SshEnv {
            ssh: PathBuf::from(transport::WINDOWS_OPENSSH_PATH),
            config_file: None,
            known_hosts_file: None,
            control_dir: None,
        };
        let argv = stdio_forward_argv(&e, "mini", "127.0.0.1:43210").unwrap();
        assert!(argv.windows(2).any(|w| w == ["-o", "ControlPath=none"]));
        assert!(argv.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(argv.windows(2).any(|w| w == ["-W", "127.0.0.1:43210"]));
        assert!(argv.ends_with(&["--".to_string(), "mini".to_string()]));
        for bad in ["", "-oProxyCommand=evil", "127.0.0.1 22", "host:22\n"] {
            assert!(stdio_forward_argv(&e, "mini", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn unavailable_message_names_configured_ssh_binary() {
        let msg = unavailable_message(Path::new(transport::WINDOWS_OPENSSH_PATH));
        assert!(msg.contains(transport::WINDOWS_OPENSSH_PATH), "{msg}");
        assert!(!msg.contains("/usr/bin/ssh"), "{msg}");
    }
}

#[cfg(test)]
mod target_hash_tests {
    use super::*;

    const GOOD: &[u8] = b"user fake\nhostname mini.test\nport 22\nidentityfile ~/.ssh/id_ed25519\n";

    fn hash(text: &str) -> String {
        resolved_target_hash(text.as_bytes()).expect("a hash")
    }

    #[test]
    fn the_hash_covers_where_the_connection_goes_and_nothing_else() {
        let base = hash("user fake\nhostname mini.test\nport 22\n");
        assert_eq!(base.len(), 64, "a hex SHA-256");
        assert_eq!(
            base,
            resolved_target_hash(GOOD).unwrap(),
            "other options are not part of it"
        );
        assert_eq!(
            base,
            hash("port 22\nidentityfile /x\nhostname mini.test\nuser fake\n"),
            "nor is the order they were printed in"
        );
        for changed in [
            "user other\nhostname mini.test\nport 22\n",
            "user fake\nhostname elsewhere.test\nport 22\n",
            "user fake\nhostname mini.test\nport 2222\n",
            "user fake\nhostname mini.test\nport 22\nproxyjump jump.test\n",
            "user fake\nhostname mini.test\nport 22\nproxycommand nc %h %p\n",
            "user fake\nhostname mini.test\nport 22\nhostkeyalias other\n",
        ] {
            assert_ne!(hash(changed), base, "{changed:?}");
        }
    }

    #[test]
    fn a_target_that_names_no_host_is_refused() {
        assert!(resolved_target_hash(b"user fake\nport 22\n").is_err());
        assert!(resolved_target_hash(b"").is_err());
        assert!(resolved_target_hash(b"hostname \nport 22\n").is_err());
    }
}
