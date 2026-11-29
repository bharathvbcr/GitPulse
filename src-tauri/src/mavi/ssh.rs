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

use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

/// The most hosts read from `~/.ssh/config`.
const MAX_HOSTS: usize = 200;
const MAX_CONFIG_BYTES: u64 = 512 * 1024;
const PROBE_DEADLINE: Duration = Duration::from_secs(20);
const MAX_PROBE_OUTPUT: usize = 64 * 1024;

/// Options every Mavi ssh call carries.
///
/// A command-line `-o` wins over the person's `~/.ssh/config` for every
/// single-valued option, so a host block cannot turn these back on. `SendEnv`
/// is the exception: it is a list, and `-o SendEnv=-*` clears only what came
/// before it on the command line, not what the config adds later (checked with
/// `ssh -G`, OpenSSH 10.5). So no variable reaches the host through it,
/// [`sent_env_names`] asks ssh which names it would send and the caller
/// removes them from ssh's environment.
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

/// A non-interactive ssh command does not read the person's login profile,
/// so `claude` installed under `~/.local/bin`, nvm or npm-global is often not
/// on its PATH. The script reads `~/.profile` quietly, then adds the usual
/// user-local install directories.
const REMOTE_PATH_PREFIX: &str = r#"[ -r "$HOME/.profile" ] && . "$HOME/.profile" >/dev/null 2>&1; PATH="$HOME/.local/bin:$HOME/.claude/local:$HOME/.npm-global/bin:$HOME/.bun/bin:/usr/local/bin:/opt/homebrew/bin:$PATH"; export PATH"#;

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
fn in_sh(script: &str) -> String {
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

/// The remote command that prints one path's patch against `HEAD` in `dir`
/// (or the whole content of an untracked file as added lines).
pub(crate) fn remote_diff_command(dir: &str, path: &str) -> String {
    let p = quote(path);
    let flags = "--no-ext-diff --no-textconv --no-color --no-renames";
    in_sh(&format!(
        r#"cd {} || exit 97; out=$(git --no-optional-locks diff HEAD {flags} -- {p}); if [ -z "$out" ] && [ -f {p} ] && ! git ls-files --error-unmatch -- {p} >/dev/null 2>&1; then git --no-optional-locks diff --no-index {flags} -- /dev/null {p}; else printf '%s\n' "$out"; fi"#,
        quoted_dir(dir)
    ))
}

/// The full ssh argument list for running `remote` on `host`.
pub(crate) fn ssh_args(host: &str, remote: &str) -> Vec<String> {
    let mut args: Vec<String> = SSH_OPTIONS.iter().map(|s| (*s).to_owned()).collect();
    args.push("--".into());
    args.push(host.to_owned());
    args.push(remote.to_owned());
    args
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
}

const PROBE_SCRIPT_MARK_DIR: &str = "MAVI_NO_DIR";
const PROBE_SCRIPT_MARK_AGENT: &str = "MAVI_AGENT_OK";
const PROBE_SCRIPT_MARK_REPO: &str = "MAVI_NOT_REPO";

fn probe_script(dir: &str) -> String {
    in_sh(&format!(
        "cd {} 2>/dev/null || {{ echo {PROBE_SCRIPT_MARK_DIR}; exit 0; }}; {REMOTE_PATH_PREFIX}; \
         command -v claude >/dev/null 2>&1 && echo {PROBE_SCRIPT_MARK_AGENT}; \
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
    let args = ssh_args(host, &probe_script(dir));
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
    if let Err(message) = strip_sent_env(&mut cmd, &program, host) {
        return done(MaviProbeKind::Failed, message, None);
    }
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
    let (kind, message, root) = classify_probe(code, &stdout, &stderr);
    done(kind, message, root)
}

/// How long `ssh -G` may take. It reads config files and connects nowhere,
/// but a `Match exec` line runs a command of the person's choosing.
const CONFIG_DEADLINE: Duration = Duration::from_secs(5);
const MAX_CONFIG_OUTPUT: usize = 256 * 1024;

/// The `SendEnv` patterns ssh resolves for `host`, read from `ssh -G`.
fn send_env_patterns(program: &str, host: &str) -> Result<Vec<String>, String> {
    send_env_patterns_in(program, host, None)
}

/// [`send_env_patterns`] reading `config` instead of the person's ssh config
/// files (`-F`); tests only.
fn send_env_patterns_in(
    program: &str,
    host: &str,
    config: Option<&Path>,
) -> Result<Vec<String>, String> {
    if !valid_host(host) {
        return Err("That is not a host name ssh accepts here.".into());
    }
    use crate::engine::process::{self, Incomplete};
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let config_text = config.map(|c| c.to_string_lossy().into_owned());
    let mut args: Vec<&str> = Vec::new();
    if let Some(config) = config_text.as_deref() {
        args.extend(["-F", config]);
    }
    args.extend(["-G", "--", host]);
    let cmd = process::build_capture_command(
        program,
        &args,
        None,
        &[],
        path_var.as_deref(),
        home.as_deref(),
    );
    let run = process::run_bounded_capped(cmd, "ssh", CONFIG_DEADLINE, None, MAX_CONFIG_OUTPUT)
        .map_err(|e| format!("Couldn't read this host's ssh settings: {}", e.message()))?;
    if run.incomplete.is_some() || run.signal.is_some() || run.status_code != 0 {
        let why = match &run.incomplete {
            Some(Incomplete::Deadline { .. }) => "ssh took too long to read them".to_owned(),
            _ => String::from_utf8_lossy(&run.stderr).trim().to_owned(),
        };
        return Err(format!("Couldn't read this host's ssh settings: {why}"));
    }
    Ok(send_env_from_config(&String::from_utf8_lossy(&run.stdout)))
}

/// The `sendenv` lines of `ssh -G` output, one pattern each.
pub(crate) fn send_env_from_config(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(' ')?;
            key.eq_ignore_ascii_case("sendenv")
                .then(|| value.trim().to_owned())
                .filter(|v| !v.is_empty())
        })
        .collect()
}

/// ssh's own wildcard match (`match_pattern`): `*` is any run of
/// characters, `?` any one, everything else literal. A leading `-` (removal)
/// is resolved by ssh before `-G` prints the list, so it never arrives here.
pub(crate) fn wildcard_match(pattern: &[u8], name: &[u8]) -> bool {
    match (pattern.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            wildcard_match(&pattern[1..], name)
                || (!name.is_empty() && wildcard_match(pattern, &name[1..]))
        }
        (Some(b'?'), Some(_)) => wildcard_match(&pattern[1..], &name[1..]),
        (Some(p), Some(n)) if p == n => wildcard_match(&pattern[1..], &name[1..]),
        _ => false,
    }
}

/// Which of `names` the `patterns` would send. A name that is not UTF-8
/// is matched on its bytes, as ssh does.
pub(crate) fn names_sent<'a>(
    patterns: &[String],
    names: impl IntoIterator<Item = &'a std::ffi::OsStr>,
) -> Vec<std::ffi::OsString> {
    names
        .into_iter()
        .filter(|name| {
            let bytes = name.as_encoded_bytes();
            patterns.iter().any(|p| wildcard_match(p.as_bytes(), bytes))
        })
        .map(std::ffi::OsStr::to_os_string)
        .collect()
}

/// The names in this process's environment, and those a spawn sets
/// explicitly (`extra`), that ssh would send to `host` under the person's
/// `SendEnv` settings. Every Mavi ssh spawn removes them, so a token or key
/// in Waylode's environment never reaches the host that way. Fails closed: a
/// config ssh cannot read is an error, not an empty list.
pub(crate) fn sent_env_names(
    program: &str,
    host: &str,
    extra: &[&std::ffi::OsStr],
) -> Result<Vec<std::ffi::OsString>, String> {
    let patterns = send_env_patterns(program, host)?;
    if patterns.is_empty() {
        return Ok(Vec::new());
    }
    let inherited: Vec<std::ffi::OsString> = std::env::vars_os().map(|(name, _)| name).collect();
    let mut sent = names_sent(
        &patterns,
        inherited
            .iter()
            .map(std::ffi::OsString::as_os_str)
            .chain(extra.iter().copied()),
    );
    sent.sort();
    sent.dedup();
    Ok(sent)
}

/// Removes from `command`'s environment every name ssh would send to
/// `host` ([`sent_env_names`]), whether inherited or set on `command`. The
/// one place every Mavi ssh spawn clears `SendEnv`.
pub(crate) fn strip_sent_env(
    command: &mut std::process::Command,
    program: &str,
    host: &str,
) -> Result<(), String> {
    let set: Vec<std::ffi::OsString> = command
        .get_envs()
        .filter(|(_, value)| value.is_some())
        .map(|(name, _)| name.to_os_string())
        .collect();
    let extra: Vec<&std::ffi::OsStr> = set.iter().map(std::ffi::OsString::as_os_str).collect();
    for name in sent_env_names(program, host, &extra)? {
        command.env_remove(name);
    }
    Ok(())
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

    #[test]
    fn send_env_patterns_match_like_ssh() {
        let m = |p: &str, n: &str| wildcard_match(p.as_bytes(), n.as_bytes());
        assert!(m("LANG", "LANG"));
        assert!(!m("LANG", "LANGUAGE"));
        assert!(m("LC_*", "LC_ALL"));
        assert!(m("LC_*", "LC_"));
        assert!(!m("LC_*", "XLC_ALL"));
        assert!(m("*", "ANTHROPIC_API_KEY"));
        assert!(m("*_TOKEN", "GITHUB_TOKEN"));
        assert!(m("A?C", "ABC"));
        assert!(!m("A?C", "AC"));
        assert!(m("*a*b*", "xxaxxbxx"));
        assert!(!m("", "X"));
    }

    #[test]
    fn the_names_ssh_would_send_are_read_from_its_resolved_config() {
        let text =
            "user me\nsendenv LANG\nsendenv LC_*\nSendEnv GITHUB_TOKEN\nsetenv FOO=1\nsendenv \n";
        let patterns = send_env_from_config(text);
        assert_eq!(patterns, ["LANG", "LC_*", "GITHUB_TOKEN"]);
        let names: Vec<std::ffi::OsString> = ["LANG", "LC_CTYPE", "GITHUB_TOKEN", "HOME", "PATH"]
            .iter()
            .map(std::ffi::OsString::from)
            .collect();
        let sent = names_sent(&patterns, names.iter().map(|n| n.as_os_str()));
        assert_eq!(sent, ["LANG", "LC_CTYPE", "GITHUB_TOKEN"]);
        assert!(names_sent(&[], names.iter().map(|n| n.as_os_str())).is_empty());
    }

    /// Against the real ssh: `-o SendEnv=-*` does not clear what a config
    /// adds (so the option alone would be a check that looks like it ran),
    /// and `ssh -G` names what the config would send.
    #[cfg(unix)]
    #[test]
    fn send_env_from_the_config_survives_a_command_line_clear_and_is_found() {
        let Some(program) = crate::engine::process::find_external_tool("ssh") else {
            panic!("this test needs an ssh client on PATH");
        };
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::write(
            &config,
            "Host probe-a\n  HostName 127.0.0.1\n  SendEnv WAYLODE_PROBE_SECRET\nHost *\n  SendEnv LC_*\n",
        )
        .unwrap();
        let patterns = send_env_patterns_in(&program, "probe-a", Some(&config)).unwrap();
        assert!(
            patterns.iter().any(|p| p == "WAYLODE_PROBE_SECRET"),
            "{patterns:?}"
        );
        assert!(patterns.iter().any(|p| p == "LC_*"), "{patterns:?}");
        let cleared = Command::new(&program)
            .args(["-F"])
            .arg(&config)
            .args(["-o", "SendEnv=-*", "-G", "--", "probe-a"])
            .output_locked()
            .unwrap();
        let cleared = send_env_from_config(&String::from_utf8_lossy(&cleared.stdout));
        assert!(
            cleared.iter().any(|p| p == "WAYLODE_PROBE_SECRET"),
            "-o SendEnv=-* now clears config entries; the env strip may be simplified: {cleared:?}"
        );
        assert!(send_env_patterns_in(&program, "-oProxyCommand=x", Some(&config)).is_err());
    }
}
