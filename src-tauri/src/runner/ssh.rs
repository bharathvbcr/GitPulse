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

/// `sun_path` is 104 bytes on macOS, NUL included.
const MAX_SOCKET_PATH: usize = 103;
/// `%C` expands to a 40-character hash.
const CONTROL_HASH_LEN: usize = 40;
/// While it binds, ssh names the socket `<path>.` plus 16 random characters.
const SSH_TEMP_SUFFIX: usize = 17;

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
        let (control_dir, note) = match shared_control_dir_result() {
            Ok(dir) => (Some(dir.clone()), None),
            Err(why) => (None, Some(why.clone())),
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

static SYSTEM_CONTROL_DIR: std::sync::OnceLock<Result<PathBuf, String>> =
    std::sync::OnceLock::new();

/// Returns the process-cached verified SSH connection-sharing directory (or
/// the reason sharing is off), resolved once via [`system_control_dir`]. Both
/// [`SshEnv::system`] (used by `RunnerService::global`) and Mavi batch SSH
/// callers read from this cache so they share the same socket directory.
pub fn shared_control_dir_result() -> &'static Result<PathBuf, String> {
    SYSTEM_CONTROL_DIR.get_or_init(system_control_dir)
}

/// Returns the process-cached verified SSH connection-sharing directory, or
/// `None` when multiplexing is unavailable or refused.
pub fn shared_control_dir() -> Option<&'static Path> {
    shared_control_dir_result().as_deref().ok()
}

/// Where the sharing sockets live: a short per-user directory, never macOS's
/// `$TMPDIR` (`/var/folders/xx/<28 characters>/T/`), whose own length leaves no
/// room for a socket name under the 104-byte limit. The home directory is short
/// and private to the user; elsewhere `$XDG_RUNTIME_DIR` (`/run/user/<uid>`) is
/// shorter still and is used first.
#[cfg(any(unix, test))]
fn control_base_for(
    home: Option<PathBuf>,
    runtime: Option<PathBuf>,
    prefer_home_first: bool,
) -> Option<PathBuf> {
    if prefer_home_first {
        home
    } else {
        runtime.or(home)
    }
}

#[cfg(test)]
fn control_base(home: Option<PathBuf>, runtime: Option<PathBuf>) -> Option<PathBuf> {
    control_base_for(home, runtime, cfg!(target_os = "macos"))
}

/// Resolves and verifies the connection-sharing socket directory: tries the
/// platform primary base (`$HOME` on macOS, `$XDG_RUNTIME_DIR` then `$HOME` on
/// other Unix) with [`CONTROL_DIR_NAME`] first, and falls back to a short
/// per-user directory `<fallback_root>/wl-<euid>` when `socket_path_error`
/// rejects the primary path (e.g. a macOS `$HOME` longer than 31 bytes).
#[cfg(unix)]
fn resolve_control_dir_with(
    home: Option<PathBuf>,
    runtime: Option<PathBuf>,
    prefer_home_first: bool,
    fallback_root: &Path,
    expected_uid: u32,
) -> Result<PathBuf, String> {
    let base = control_base_for(home, runtime, prefer_home_first)
        .filter(|base| base.is_absolute())
        .ok_or_else(|| {
            "there is no per-user directory to keep the shared connection in".to_string()
        })?;
    let primary = base.join(CONTROL_DIR_NAME);
    if socket_path_error(&primary).is_none() {
        return ensure_verified_control_dir_for_uid(&primary, expected_uid);
    }
    let fallback = fallback_root.join(format!("wl-{expected_uid}"));
    ensure_verified_control_dir_for_uid(&fallback, expected_uid)
}

fn system_control_dir() -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        resolve_control_dir_with(
            std::env::var_os("HOME").map(PathBuf::from),
            std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
            cfg!(target_os = "macos"),
            Path::new("/tmp"),
            me,
        )
    }
    #[cfg(not(unix))]
    {
        Err("connection sharing is not available on this platform".to_string())
    }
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

/// Creates `dir` with mode `0o700` if absent and verifies it is a real
/// directory (not a symlink), owned by `expected_uid`, with zero group or
/// other permissions (`mode & 0o077 == 0`), and short enough for a unix
/// socket path.
#[cfg(unix)]
fn ensure_verified_control_dir_for_uid(dir: &Path, expected_uid: u32) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if let Some(too_long) = socket_path_error(dir) {
        return Err(too_long);
    }
    let made = std::fs::DirBuilder::new().mode(0o700).create(dir);
    if let Err(error) = made {
        if error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err("the socket directory could not be created".to_string());
        }
    }
    let meta = std::fs::symlink_metadata(dir)
        .map_err(|_| "the socket directory could not be inspected".to_string())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("the socket directory is not a plain directory".to_string());
    }
    if meta.uid() != expected_uid {
        return Err("the socket directory is owned by someone else".to_string());
    }
    if meta.mode() & 0o077 != 0 {
        return Err("the socket directory is accessible to other users".to_string());
    }
    Ok(dir.to_path_buf())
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
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        ensure_verified_control_dir_for_uid(&dir, me)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Err("connection sharing is not available on this platform".to_string())
    }
}

/// The options every invocation carries. One list, so none can lose one.
/// `shared` adds connection sharing (batch calls); an interactive tab passes
/// `false` so it never becomes, or holds open, a master.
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
/// matches [`is_recorded_path`], while keeping [`sh_quote`] strict for all
/// other words.
fn quote_git_ssh_word(word: &str) -> Result<String, RunnerRefusal> {
    if let Some(path) = word
        .strip_prefix("UserKnownHostsFile=\"")
        .and_then(|rest| rest.strip_suffix('"'))
    {
        if is_recorded_path(path) {
            return Ok(format!("'{word}'"));
        }
    }
    sh_quote(word)
}

/// [`git_ssh_command`] with the names to remove given, so a test can pass some.
pub fn git_ssh_command_scrubbing(
    env: &SshEnv,
    scrubbed: &[String],
) -> Result<String, RunnerRefusal> {
    let mut words = vec![ENV_PROGRAM.to_string()];
    for name in scrubbed {
        words.push("-u".into());
        words.push(name.clone());
    }
    words.push(env.ssh.to_string_lossy().into_owned());
    words.extend(common_options(env, true)?);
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
            "The runner's SSH host key is not in known_hosts. Waylode never accepts an unknown \
             key: pin the host public key when adding the runner or verify the fingerprint in \
             OpenSSH first.",
        );
    }
    if has("permission denied")
        || has("authentication failed")
        || has("too many authentication failures")
    {
        return RunnerRefusal::new(
            Code::SshAuthFailed,
            "SSH could not authenticate to the runner without a prompt. Load the key into your \
             agent (ssh-add) or use a key without a passphrase, then try again.",
        );
    }
    RunnerRefusal::new(
        Code::RunnerUnreachable,
        format!("The runner could not be reached over SSH: {stderr}"),
    )
}

/// The ssh `Command` for `argv`, with `GITPULSE_*` removed from its
/// environment: the session capability token and the terminal id are the
/// laptop's, and ssh has no use for them. Private: [`run`] is its one
/// production caller, so every ssh child is bounded by `run_bounded_capped`
/// (the reason `tests/spawn_seam.rs` lists this file).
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
            "/usr/bin/ssh is not available here, so remote runners cannot be used.",
        ));
    }
    let cmd = command(env, argv);
    let out = run_bounded_capped(cmd, "ssh", timeout, stdin, stdout_cap).map_err(|error| {
        RunnerRefusal::new(
            Code::RunnerUnreachable,
            format!("ssh did not finish: {}", error.message()),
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

/// The last [`MAX_STDERR_TAIL`] bytes of `stderr`, as printable text with
/// credentials masked.
pub fn stderr_tail(stderr: &[u8]) -> String {
    let start = stderr.len().saturating_sub(MAX_STDERR_TAIL);
    let text = String::from_utf8_lossy(&stderr[start..]);
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    dc_redact::redact_secrets(clean.trim())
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
        // With no verified directory, no sharing option is in any argv.
        let argv = batch_argv(&env(None, None), "mini", "'true'").unwrap();
        assert!(!argv.iter().any(|a| a.starts_with("Control")), "{argv:?}");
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

    #[cfg(unix)]
    #[test]
    fn long_macos_home_falls_back_to_verified_per_user_tmp_directory() {
        use std::os::unix::fs::MetadataExt;
        // A macOS $HOME longer than 31 bytes (35 bytes here) exceeds
        // MAX_SOCKET_PATH (103) once `/.gitpulse-ssh` and the `%C` socket
        // suffix are appended.
        let long_home = PathBuf::from("/Users/firstname.lastname.corp.user");
        assert!(long_home.as_os_str().len() > 31);
        assert!(socket_path_error(&long_home.join(CONTROL_DIR_NAME)).is_some());

        let fallback_root = tempfile::Builder::new()
            .prefix("gp")
            .tempdir_in("/tmp")
            .unwrap();
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        let resolved = resolve_control_dir_with(
            Some(long_home),
            Some(PathBuf::from("/run/user/1000")),
            true,
            fallback_root.path(),
            me,
        )
        .expect("long macOS $HOME should fall back to /tmp/wl-<euid>");

        assert_eq!(resolved, fallback_root.path().join(format!("wl-{me}")));
        assert_eq!(socket_path_error(&resolved), None, "{resolved:?}");
        let meta = std::fs::symlink_metadata(&resolved).unwrap();
        assert!(meta.is_dir() && !meta.file_type().is_symlink());
        assert_eq!(meta.uid(), me);
        assert_eq!(meta.mode() & 0o077, 0);
    }

    #[cfg(unix)]
    #[test]
    fn unsafe_tmp_fallback_directory_is_refused_and_disables_sharing_safely() {
        use std::os::unix::fs::PermissionsExt;
        let long_home = PathBuf::from("/Users/firstname.lastname.corp.user");
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };

        // 1. Symlinked fallback directory is refused.
        let root_symlink = tempfile::Builder::new()
            .prefix("gp")
            .tempdir_in("/tmp")
            .unwrap();
        let target = root_symlink.path().join("real");
        std::fs::create_dir(&target).unwrap();
        let fallback_link = root_symlink.path().join(format!("wl-{me}"));
        std::os::unix::fs::symlink(&target, &fallback_link).unwrap();
        let err =
            resolve_control_dir_with(Some(long_home.clone()), None, true, root_symlink.path(), me)
                .unwrap_err();
        assert!(err.contains("not a plain directory"), "{err}");

        // 2. Group- or world-accessible fallback directory is refused.
        for bad_mode in [0o750, 0o755, 0o777] {
            let root_perms = tempfile::Builder::new()
                .prefix("gp")
                .tempdir_in("/tmp")
                .unwrap();
            let dir = root_perms.path().join(format!("wl-{me}"));
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(bad_mode)).unwrap();
            let err = resolve_control_dir_with(
                Some(long_home.clone()),
                None,
                true,
                root_perms.path(),
                me,
            )
            .unwrap_err();
            assert!(
                err.contains("accessible to other users"),
                "mode {bad_mode:o}: {err}"
            );
        }

        // 3. Foreign-owned fallback directory is refused.
        let root_owner = tempfile::Builder::new()
            .prefix("gp")
            .tempdir_in("/tmp")
            .unwrap();
        let other_uid = me.wrapping_add(1);
        let dir = root_owner.path().join(format!("wl-{other_uid}"));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let err =
            resolve_control_dir_with(Some(long_home), None, true, root_owner.path(), other_uid)
                .unwrap_err();
        assert!(err.contains("owned by someone else"), "{err}");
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
