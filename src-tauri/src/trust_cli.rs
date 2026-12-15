//! `waylode-mcp trust`: the way a person grants repository trust on a host with
//! no desktop.
//!
//! A Linux cloud or SSH host has no Waylode app to open, so without this the
//! MCP server refuses every repository-scoped tool and the refusal points at
//! nothing. The grant itself is [`repository_trust::grant_confirmed_as`], the
//! one the desktop uses; this module only collects the confirmation and the
//! provenance label. The MCP server still never grants.
//!
//! # What the checks are, and are not
//!
//! On a host where an agent runs as the same user as the person, nothing here
//! can tell them apart: the trust store is plain JSON that user can already
//! write. The interactive path (a terminal on both ends, no agent marker in the
//! environment, the repository's folder name typed back) is a speed bump that
//! stops an agent from approving by accident. `--yes` skips the terminal and
//! the typed name, for setup scripts, and the record it leaves is labelled
//! [`GrantSource::CliScripted`] so a later reader of `--list` can tell it from
//! a grant a person typed. A label is not a gate. What `--yes` does not skip is
//! the agent-marker refusal: under an agent session it is refused like the
//! interactive form, and no text an agent can read names it.
//!
//! The host (terminals, environment, input, output) is injected, so tests
//! exercise every refusal without a real terminal and without reading the
//! environment of whatever agent runs them.

use crate::repository_trust::{self, folder, GrantSource};
use std::io::{BufRead, Write};
use std::path::Path;

/// What `waylode-mcp trust` was asked to do.
#[derive(Debug, PartialEq, Eq)]
pub enum TrustCommand {
    /// `trust <path>`, or `trust --yes <path>` when `scripted`.
    Grant { path: String, scripted: bool },
    /// `trust --folder <dir>`, or `trust --yes --folder <dir>` when `scripted`.
    GrantFolder { path: String, scripted: bool },
    /// `trust --list`.
    List,
    /// `trust --revoke <path>`.
    Revoke { path: String },
    /// `trust --revoke --folder <dir>`.
    RevokeFolder { path: String },
}

/// Exit statuses, the one-shot commands' own: `0` done, `1` refused or failed,
/// `2` the command line was wrong.
pub mod exit {
    pub const OK: i32 = 0;
    pub const REFUSED: i32 = 1;
    pub const USAGE: i32 = 2;
    /// `--list` could not show the whole store.
    pub const INCOMPLETE: i32 = 3;
}

pub const USAGE: &str = "\
    waylode-mcp trust <path>            grant trust to the repository at <path> (asks you to type its folder name)
    waylode-mcp trust --yes <path>      grant without asking, for a setup script; recorded as scripted
    waylode-mcp trust --folder <dir>    trust every repository inside <dir>, including ones added later
    waylode-mcp trust --yes --folder <dir>   the same, without asking, for a setup script
    waylode-mcp trust --list            show each grant, trusted folder and \"always ask\", and who recorded it
    waylode-mcp trust --revoke <path>   remove every grant for the repository at <path>, and always ask about it
    waylode-mcp trust --revoke --folder <dir>   stop trusting the folder <dir>";

/// The forms `trust` takes, as an error message lists them.
const FORMS: &str = "<path>, --yes <path>, --folder <dir>, --list or --revoke <path>";
/// The forms an agent may run: the grant forms refuse under an agent marker.
const AGENT_FORMS: &str = "--list or --revoke <path>";
/// What an agent is told in place of the grant forms. It names no flag.
const AGENT_GRANT_NOTE: &str = "Granting trust is the person's step: ask the person who owns \
this host to run `waylode-mcp trust <path>` in their own terminal. Do not retry.";

/// `trust`'s usage as `agent` should read it: the full text for a person, and
/// for a process under an agent marker only the forms it may run (the grant
/// forms refuse there, so listing them, `--yes` above all, would hand the
/// bypass to the reader the refusal exists for), then [`AGENT_GRANT_NOTE`].
/// One source: the agent text is the person's list and revoke lines.
pub fn usage(agent: bool) -> String {
    if !agent {
        return USAGE.to_string();
    }
    let mut lines: Vec<&str> = USAGE
        .lines()
        .filter(|line| line.contains("--list") || line.contains("--revoke"))
        .collect();
    lines.push(AGENT_GRANT_NOTE);
    lines.join("\n")
}

/// The text printed after a command line `trust` refused to parse, from
/// `waylode-mcp`: the message, then [`usage`] for this reader.
pub fn usage_failure(message: &str, agent: bool) -> String {
    format!("waylode-mcp: {message}\n{}", usage(agent))
}

/// Parses the arguments after `trust`, as a person reads its errors.
pub fn parse(args: &[String]) -> Result<TrustCommand, String> {
    parse_for(args, false)
}

/// Parses the arguments after `trust`. An `agent` reader's errors list only the
/// forms it may run; the same arguments parse the same either way, so the
/// grant forms still reach the gate and its refusal.
pub fn parse_for(args: &[String], agent: bool) -> Result<TrustCommand, String> {
    let forms = if agent { AGENT_FORMS } else { FORMS };
    let (mut yes, mut folder, mut list, mut revoke) = (false, false, false, false);
    let mut path: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--yes" => yes = true,
            "--folder" => folder = true,
            "--list" => list = true,
            "--revoke" => revoke = true,
            flag if flag.starts_with('-') => {
                return Err(format!("`trust` does not take {flag:?}; it takes {forms}"))
            }
            other => {
                if path.replace(other.to_string()).is_some() {
                    return Err(format!(
                        "`trust` does not take {:?}; it takes one path",
                        args.join(" ")
                    ));
                }
            }
        }
    }
    match (list, revoke, path) {
        (true, false, None) if !yes && !folder => Ok(TrustCommand::List),
        (false, true, Some(path)) if !yes => Ok(if folder {
            TrustCommand::RevokeFolder { path }
        } else {
            TrustCommand::Revoke { path }
        }),
        (false, false, Some(path)) => Ok(if folder {
            TrustCommand::GrantFolder {
                path,
                scripted: yes,
            }
        } else {
            TrustCommand::Grant {
                path,
                scripted: yes,
            }
        }),
        (false, false, None) => Err(
            "`trust` needs a repository path, --folder <dir>, --list, or --revoke <path>".into(),
        ),
        _ => Err(format!(
            "`trust` does not take {:?}; it takes {forms}",
            args.join(" ")
        )),
    }
}

/// The process the command runs in, injected.
pub struct Host<'a> {
    pub stdin_is_terminal: bool,
    pub stderr_is_terminal: bool,
    /// One environment variable, by name.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub input: &'a mut dyn BufRead,
    pub stdout: &'a mut dyn Write,
    /// Where the preview and the prompt go, so stdout stays a result.
    pub stderr: &'a mut dyn Write,
    /// Where a folder cannot be trusted from (the home folder and what contains
    /// it, temporary folders, the Trash, Downloads, `/Volumes`): this machine's,
    /// injected so a test states its own instead of bypassing the rule.
    pub places: &'a folder::Places,
}

/// The folder name the person must type: the repository's own folder, not the
/// linked worktree they happen to have entered. For `<dir>/.git` that is
/// `<dir>`'s name; a bare repository is its own folder.
fn repository_folder(common_dir: &Path) -> Option<String> {
    let folder = if common_dir.file_name() == Some(std::ffi::OsStr::new(".git")) {
        common_dir.parent()?
    } else {
        common_dir
    };
    folder.file_name()?.to_str().map(str::to_owned)
}

/// Runs a parsed command and returns the exit status. Writes to the host's
/// streams, so a write that fails (a closed pipe) is not an error worth
/// changing the verdict for: the grant either happened or did not.
pub fn run(command: TrustCommand, host: &mut Host<'_>) -> i32 {
    match command {
        TrustCommand::Grant { path, scripted } => grant(&path, scripted, host),
        TrustCommand::GrantFolder { path, scripted } => grant_folder(&path, scripted, host),
        TrustCommand::List => list(host),
        TrustCommand::Revoke { path } => match repository_trust::revoke(&path) {
            Ok(()) => {
                let _ = writeln!(
                    host.stdout,
                    "Revoked trust for the repository at {path}. It will ask before anything runs \
                     there, even where its Git setup runs no code or a trusted folder holds it, \
                     until you trust it again."
                );
                exit::OK
            }
            Err(error) => {
                let _ = writeln!(host.stderr, "waylode-mcp: {}", error.message());
                exit::REFUSED
            }
        },
        TrustCommand::RevokeFolder { path } => match folder::revoke(&path) {
            Ok(()) => {
                let _ = writeln!(host.stdout, "Stopped trusting the folder {path}.");
                exit::OK
            }
            Err(error) => {
                let _ = writeln!(host.stderr, "waylode-mcp: {}", error.message());
                exit::REFUSED
            }
        },
    }
}

/// The checks a grant stands on. An agent marker refuses every form, `--yes`
/// included: a setup script has no agent marker, so refusing one costs it
/// nothing, while an agent that could add `--yes` would turn the check into a
/// suggestion. The typed confirmation additionally needs a terminal on both
/// ends. `None` when they hold, else the exit status after the reason has been
/// written. The refusal says whose step this is and never names the flag.
fn interactive_gate(scripted: bool, what: &str, host: &mut Host<'_>) -> Option<i32> {
    if let Some(marker) = crate::agent_env::running_under(host.env) {
        let _ = writeln!(
            host.stderr,
            "waylode-mcp: refusing to grant trust from inside an agent session ({marker} is \
             set). This needs the person who owns this host: ask them to run \
             `waylode-mcp trust {what}` in their own terminal. Do not retry."
        );
        return Some(exit::REFUSED);
    }
    if !scripted && (!host.stdin_is_terminal || !host.stderr_is_terminal) {
        let _ = writeln!(
            host.stderr,
            "waylode-mcp: `trust` asks you to type the folder name, and needs a \
             terminal on stdin and stderr to do it. Run it in a terminal; over ssh, \
             `ssh -t <host> waylode-mcp trust {what}`."
        );
        return Some(exit::REFUSED);
    }
    None
}

fn grant(path: &str, scripted: bool, host: &mut Host<'_>) -> i32 {
    if let Some(code) = interactive_gate(scripted, "<path>", host) {
        return code;
    }
    let preview = match repository_trust::inspect(path) {
        Ok(preview) => preview,
        Err(error) => {
            let _ = writeln!(host.stderr, "waylode-mcp: {}", error.message());
            return exit::REFUSED;
        }
    };
    if preview.scope == repository_trust::TrustScope::Folder {
        // Recording nothing is right (a folder already admits it), but "covers
        // every working tree" is a claim about a repository approval, which
        // does not exist here. Say what does cover it.
        let _ = writeln!(
            host.stdout,
            "Already trusted: the repository at {} is inside a trusted folder, so no approval \
             of its own was recorded. It stays trusted only while that folder is \
             (`waylode-mcp trust --list` shows the folders).",
            preview.common_dir
        );
        return exit::OK;
    }
    if preview.scope.runs_code() && preview.scope != repository_trust::TrustScope::Checkout {
        let _ = writeln!(
            host.stdout,
            "Already trusted: the repository at {} covers every working tree it has. Nothing \
             was recorded.",
            preview.common_dir
        );
        return exit::OK;
    }
    let _ = writeln!(
        host.stderr,
        "Path:        {}\nRepository:  {}\nCovers:      {} working tree{} of that repository",
        preview.path,
        preview.common_dir,
        preview.worktrees,
        if preview.worktrees == 1 { "" } else { "s" }
    );
    if let Some(reason) = &preview.not_inert {
        let _ = writeln!(
            host.stderr,
            "Why it asks: Git and the read tools are not admitted without approval because {reason}."
        );
    }
    if preview.always_ask {
        if preview.always_ask_reason == Some(crate::repository_trust::AlwaysAskReason::Cloned) {
            let _ = writeln!(
                host.stderr,
                "Freshly cloned: it asks for explicit trust until approved, even inside a \
                 trusted folder or where nothing in its Git setup runs code."
            );
        } else {
            let _ = writeln!(
                host.stderr,
                "Revoked earlier: it asks until it is trusted again, even where nothing in its \
                 Git setup runs code."
            );
        }
    }
    let source = if scripted {
        let _ = writeln!(
            host.stderr,
            "waylode-mcp: --yes: this grant is recorded as scripted. An agent on this host could \
             have run the same command, so the label tells a reader how the grant was made; it \
             does not prove a person made it."
        );
        GrantSource::CliScripted
    } else {
        GrantSource::Cli
    };
    let expected = repository_folder(Path::new(&preview.common_dir));
    let input = std::cell::RefCell::new(&mut *host.input);
    let stderr = std::cell::RefCell::new(&mut *host.stderr);
    let confirm = |_title: &str, message: &str| -> bool {
        if scripted {
            return true;
        }
        let Some(expected) = expected.as_deref() else {
            let _ = writeln!(
                stderr.borrow_mut(),
                "waylode-mcp: the repository folder has no name to type back."
            );
            return false;
        };
        let _ = write!(
            stderr.borrow_mut(),
            "\n{message}\n\nType the repository folder name ({expected}) to trust it: "
        );
        let _ = stderr.borrow_mut().flush();
        let mut line = String::new();
        let read = input.borrow_mut().read_line(&mut line);
        matches!(read, Ok(n) if n > 0) && line.trim() == expected
    };
    match repository_trust::grant_confirmed_as(path, &preview.identity, source, &confirm) {
        Ok(()) => {
            let _ = writeln!(
                host.stdout,
                "Trusted the repository at {} (recorded as {}).",
                preview.common_dir,
                source.as_str()
            );
            exit::OK
        }
        Err(error) => {
            let _ = writeln!(host.stderr, "waylode-mcp: {}", error.message());
            exit::REFUSED
        }
    }
}

/// `trust --folder <dir>`: the same checks as a repository, and the folder's name
/// typed back, because what is being approved is every repository inside it.
fn grant_folder(path: &str, scripted: bool, host: &mut Host<'_>) -> i32 {
    if let Some(code) = interactive_gate(scripted, "--folder <dir>", host) {
        return code;
    }
    let preview = match folder::inspect_with(path, host.places) {
        Ok(preview) => preview,
        Err(error) => {
            let _ = writeln!(host.stderr, "waylode-mcp: {}", error.message());
            return exit::REFUSED;
        }
    };
    if let Some(reason) = &preview.refused {
        let _ = writeln!(host.stderr, "waylode-mcp: not trusted: {reason}.");
        return exit::REFUSED;
    }
    if preview.trusted {
        let _ = writeln!(
            host.stdout,
            "Already trusted: every repository inside {} is. Nothing was recorded.",
            preview.path
        );
        note_revoked_inside(&preview.path, host);
        return exit::OK;
    }
    let _ = writeln!(
        host.stderr,
        "Folder:      {}\nCovers:      every repository inside it, including ones added later",
        preview.path
    );
    let source = if scripted {
        let _ = writeln!(
            host.stderr,
            "waylode-mcp: --yes: this grant is recorded as scripted. An agent on this host could \
             have run the same command, so the label tells a reader how the grant was made; it \
             does not prove a person made it."
        );
        GrantSource::CliScripted
    } else {
        GrantSource::Cli
    };
    let expected = Path::new(&preview.path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned);
    let places = host.places;
    let input = std::cell::RefCell::new(&mut *host.input);
    let stderr = std::cell::RefCell::new(&mut *host.stderr);
    let confirm = |_title: &str, message: &str| -> bool {
        if scripted {
            return true;
        }
        let Some(expected) = expected.as_deref() else {
            let _ = writeln!(
                stderr.borrow_mut(),
                "waylode-mcp: the folder has no name to type back."
            );
            return false;
        };
        let _ = write!(
            stderr.borrow_mut(),
            "\n{message}\n\nType the folder name ({expected}) to trust it: "
        );
        let _ = stderr.borrow_mut().flush();
        let mut line = String::new();
        let read = input.borrow_mut().read_line(&mut line);
        matches!(read, Ok(n) if n > 0) && line.trim() == expected
    };
    match folder::grant_confirmed_with(path, &preview.identity, source, places, &confirm) {
        Ok(()) => {
            let _ = writeln!(
                host.stdout,
                "Trusted the folder {} (recorded as {}).",
                preview.path,
                source.as_str()
            );
            note_revoked_inside(&preview.path, host);
            exit::OK
        }
        Err(error) => {
            let _ = writeln!(host.stderr, "waylode-mcp: {}", error.message());
            exit::REFUSED
        }
    }
}

/// A repository a person revoked keeps asking even inside a trusted folder, so
/// "every repository inside it" is not the whole truth until it is said.
fn note_revoked_inside(folder: &str, host: &mut Host<'_>) {
    let Ok(listing) = repository_trust::list_grants() else {
        return;
    };
    let inside: Vec<String> = listing
        .always_ask
        .iter()
        .filter(|entry| entry.live && entry.repository.starts_with(folder))
        .map(|entry| entry.repository.display().to_string())
        .collect();
    if !inside.is_empty() {
        let _ = writeln!(
            host.stdout,
            "Not covered: {} repositor{} inside it {} revoked and still ask: {}. Trust {} \
             individually to end that.",
            inside.len(),
            if inside.len() == 1 { "y" } else { "ies" },
            if inside.len() == 1 { "was" } else { "were" },
            inside.join(", "),
            if inside.len() == 1 { "it" } else { "each" },
        );
    }
}

fn list(host: &mut Host<'_>) -> i32 {
    let listing = match repository_trust::list_grants() {
        Ok(listing) => listing,
        Err(error) => {
            let _ = writeln!(host.stderr, "waylode-mcp: {}", error.message());
            return exit::REFUSED;
        }
    };
    if listing.from_legacy_store {
        let _ = writeln!(
            host.stdout,
            "Showing the pre-rename trust store: nothing has been recorded in the current one yet."
        );
    }
    if listing.grants.is_empty() && listing.folders.is_empty() && listing.always_ask.is_empty() {
        let _ = writeln!(host.stdout, "No repository grants are recorded.");
    }
    for entry in &listing.grants {
        let _ = writeln!(
            host.stdout,
            "{:<12} {:<8} {}  {}(approved from {})",
            entry.granted_by.as_str(),
            entry.status(),
            entry.repository.display(),
            when(entry.granted_at),
            entry.approved.display()
        );
    }
    for entry in &listing.folders {
        let _ = writeln!(
            host.stdout,
            "{:<12} {:<8} folder {}  {}(every repository inside it)",
            entry.granted_by.as_str(),
            if entry.live { "trusted" } else { "stale" },
            entry.folder.display(),
            when(entry.granted_at),
        );
    }
    for entry in &listing.always_ask {
        let _ = writeln!(
            host.stdout,
            "{:<12} {:<8} {}  {}(revoked: asks even where a rule would admit it)",
            "-",
            if entry.live { "ask" } else { "stale" },
            entry.repository.display(),
            when(entry.granted_at),
        );
    }
    // A cut or partly unreadable listing must not read as the whole store.
    if listing.truncated || listing.unreadable > 0 {
        let _ = writeln!(
            host.stderr,
            "waylode-mcp: this list is incomplete: {}{}",
            if listing.truncated {
                "the store has more records than were read; "
            } else {
                ""
            },
            if listing.unreadable > 0 {
                format!("{} record(s) could not be read", listing.unreadable)
            } else {
                String::new()
            }
        );
        return exit::INCOMPLETE;
    }
    exit::OK
}

/// `2026-11-29 07:13:00Z, ` for a recorded time, nothing for a record that has
/// none. UTC and to the second, so two machines print the same line.
fn when(unix_seconds: Option<u64>) -> String {
    let Some(seconds) = unix_seconds else {
        return String::new();
    };
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z, ",
        rest / 3_600,
        rest % 3_600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::io::Cursor;

    struct Outcome {
        code: i32,
        stdout: String,
        stderr: String,
    }

    /// Runs the command as a process with these terminals, environment and
    /// typed input would. Nothing here reads the real terminal or the real
    /// environment, which on a developer's machine holds `CLAUDECODE`.
    fn run_as(args: &[&str], terminals: bool, env: &[(&str, &str)], typed: &str) -> Outcome {
        // A listing reads every record in the process-wide store; the test that
        // plants an unreadable record holds the write side while it is there.
        let _listing = (args.first() == Some(&"--list"))
            .then(|| STORE_LISTING.read().unwrap_or_else(|e| e.into_inner()));
        run_as_unlocked(args, terminals, env, typed)
    }

    /// Serialises `--list` against a deliberately corrupt record in the shared store.
    static STORE_LISTING: std::sync::RwLock<()> = std::sync::RwLock::new(());

    fn run_as_unlocked(
        args: &[&str],
        terminals: bool,
        env: &[(&str, &str)],
        typed: &str,
    ) -> Outcome {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let command = parse(&args).expect("a well-formed command line");
        let lookup = |name: &str| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        };
        let mut input = Cursor::new(typed.as_bytes().to_vec());
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run(
            command,
            &mut Host {
                stdin_is_terminal: terminals,
                stderr_is_terminal: terminals,
                env: &lookup,
                input: &mut input,
                stdout: &mut stdout,
                stderr: &mut stderr,
                places: &folder::Places::default(),
            },
        );
        Outcome {
            code,
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8(stderr).unwrap(),
        }
    }

    /// A plain `git init`: `test_support::git_in` would grant trust to it, and
    /// these tests are about how trust gets granted.
    fn untrusted_repo(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let parent = tempfile::tempdir().unwrap();
        let repo = parent.path().join(name);
        std::fs::create_dir(&repo).unwrap();
        let status = crate::test_support::pinned_git_command()
            .args(["init", "-q"])
            .arg(&repo)
            .status_locked()
            .unwrap();
        assert!(status.success());
        (parent, repo)
    }

    fn trusted(repo: &Path) -> bool {
        repository_trust::require(repo).is_ok()
    }

    /// How the store records this repository, read through the listing.
    fn recorded_as(repo: &Path) -> Option<GrantSource> {
        let common = repository_trust::inspect(repo.to_str().unwrap())
            .unwrap()
            .common_dir;
        repository_trust::list_grants()
            .unwrap()
            .grants
            .into_iter()
            .find(|entry| entry.repository == Path::new(&common))
            .map(|entry| entry.granted_by)
    }

    fn typed_name(repo: &Path) -> String {
        format!("{}\n", repo.file_name().unwrap().to_str().unwrap())
    }

    fn path(repo: &Path) -> &str {
        repo.to_str().unwrap()
    }

    #[test]
    fn the_command_line_is_parsed_strictly() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse(&args(&["/r"])),
            Ok(TrustCommand::Grant {
                path: "/r".into(),
                scripted: false
            })
        );
        for form in [&["--yes", "/r"][..], &["/r", "--yes"][..]] {
            assert_eq!(
                parse(&args(form)),
                Ok(TrustCommand::Grant {
                    path: "/r".into(),
                    scripted: true
                })
            );
        }
        assert_eq!(parse(&args(&["--list"])), Ok(TrustCommand::List));
        assert_eq!(
            parse(&args(&["--revoke", "/r"])),
            Ok(TrustCommand::Revoke { path: "/r".into() })
        );
        for bad in [
            &[][..],
            &["--list", "/r"][..],
            &["--revoke"][..],
            &["--yes"][..],
            &["--nope", "/r"][..],
            &["/a", "/b"][..],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    /// The usage and the parse errors an agent reads name no flag that skips the
    /// terminal, while a person reads every form; the parse is the same.
    #[test]
    fn an_agent_reads_no_form_that_skips_the_terminal() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let person = usage(false);
        assert_eq!(person, USAGE);
        assert!(person.contains("--yes <path>") && person.contains("--yes --folder <dir>"));
        let agent = usage(true);
        assert!(!agent.contains("--yes"), "{agent}");
        assert!(
            agent.contains("--list") && agent.contains("--revoke <path>"),
            "{agent}"
        );
        assert!(agent.contains("the person's step"), "{agent}");
        for bad in [
            &[][..],
            &["--nope"][..],
            &["/a", "/b"][..],
            &["--list", "/r"][..],
        ] {
            let message = parse_for(&args(bad), true).unwrap_err();
            assert!(!message.contains("--yes"), "{bad:?}: {message}");
            assert!(!usage_failure(&message, true).contains("--yes"), "{bad:?}");
            assert!(
                parse_for(&args(bad), false).is_err(),
                "{bad:?}: the same input is refused for a person"
            );
        }
        assert!(parse_for(&args(&["--nope"]), false)
            .unwrap_err()
            .contains("--yes <path>"));
        // The grant forms still parse for an agent, so the gate refuses them.
        assert_eq!(
            parse_for(&args(&["--yes", "/r"]), true),
            Ok(TrustCommand::Grant {
                path: "/r".into(),
                scripted: true
            })
        );
    }

    #[test]
    fn a_list_with_an_unreadable_record_exits_incomplete_and_still_lists_the_rest() {
        let (_keep, repo) = untrusted_repo("list-incomplete");
        run_as(&["--yes", path(&repo)], false, &[], "");
        let root = repository_trust::persistent_root_for_test();
        let bad = root.join("0000000000000000.repository.json");
        let out = {
            let _exclusive = STORE_LISTING.write().unwrap_or_else(|e| e.into_inner());
            std::fs::write(&bad, b"{ not json").unwrap();
            let out = run_as_unlocked(&["--list"], false, &[], "");
            std::fs::remove_file(&bad).unwrap();
            out
        };
        assert_eq!(out.code, exit::INCOMPLETE, "{}", out.stderr);
        assert!(
            out.stderr.contains("this list is incomplete"),
            "{}",
            out.stderr
        );
        assert!(out.stdout.contains("cli_scripted"), "{}", out.stdout);
    }

    #[test]
    fn a_recorded_time_prints_in_utc_and_a_missing_one_prints_nothing() {
        assert_eq!(when(None), "");
        assert_eq!(when(Some(0)), "1970-01-01 00:00:00Z, ");
        assert_eq!(when(Some(951_782_400)), "2000-02-29 00:00:00Z, ");
        assert_eq!(when(Some(1_800_000_000)), "2027-01-15 08:00:00Z, ");
    }

    #[test]
    fn without_a_terminal_it_refuses_and_records_nothing() {
        let (_keep, repo) = untrusted_repo("no-tty");
        let out = run_as(&[path(&repo)], false, &[], &typed_name(&repo));
        assert_eq!(out.code, exit::REFUSED, "{}", out.stderr);
        assert!(out.stderr.contains("terminal"), "{}", out.stderr);
        assert!(out.stderr.contains("ssh -t"), "{}", out.stderr);
        assert!(
            !out.stderr.contains("--yes"),
            "the refusal an agent reads must not hand it the bypass: {}",
            out.stderr
        );
        assert!(!trusted(&repo));
        // Either stream alone is not enough: stdin a terminal but stderr piped.
        let args = vec![path(&repo).to_string()];
        let mut input = Cursor::new(typed_name(&repo).into_bytes());
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run(
            parse(&args).unwrap(),
            &mut Host {
                stdin_is_terminal: true,
                stderr_is_terminal: false,
                env: &|_| None,
                input: &mut input,
                stdout: &mut stdout,
                stderr: &mut stderr,
                places: &folder::Places::default(),
            },
        );
        assert_eq!(code, exit::REFUSED);
        assert!(!trusted(&repo));
    }

    #[test]
    fn inside_an_agent_session_it_refuses_and_records_nothing() {
        let (_keep, repo) = untrusted_repo("under-agent");
        for marker in [
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "ANTIGRAVITY_EDITOR_APP_ROOT",
            "WAYLODE_TERMINAL_SESSION",
        ] {
            let out = run_as(&[path(&repo)], true, &[(marker, "1")], &typed_name(&repo));
            assert_eq!(out.code, exit::REFUSED, "{marker}: {}", out.stderr);
            assert!(out.stderr.contains(marker), "{}", out.stderr);
            assert!(out.stderr.contains("agent"), "{}", out.stderr);
            assert!(
                !out.stderr.contains("--yes") && !out.stderr.contains("yourself"),
                "{marker}: {}",
                out.stderr
            );
            assert!(
                out.stderr.contains("person who owns this host"),
                "{}",
                out.stderr
            );
            assert!(!trusted(&repo), "{marker}");
        }
    }

    /// The owner's decision (2026-11-29): `--yes` is for setup scripts, which
    /// carry no agent marker. Under one it is refused like every other form, for
    /// a repository and for a folder, with the same words and nothing recorded.
    #[test]
    fn yes_under_an_agent_marker_is_refused_and_records_nothing() {
        let (_keep, repo) = untrusted_repo("yes-under-agent");
        for marker in [
            "CLAUDECODE",
            "CODEX_SANDBOX",
            "CODEX_SANDBOX_NETWORK_DISABLED",
            "WAYLODE_RUNNER_AGENT",
        ] {
            for terminals in [false, true] {
                let out = run_as(&["--yes", path(&repo)], terminals, &[(marker, "1")], "");
                assert_eq!(out.code, exit::REFUSED, "{marker}: {}", out.stderr);
                assert!(out.stderr.contains(marker), "{}", out.stderr);
                assert!(!out.stderr.contains("--yes"), "{}", out.stderr);
                assert!(!trusted(&repo), "{marker}: --yes must not grant");
            }
        }
        let folder = repo.parent().unwrap();
        let out = run_as(
            &["--yes", "--folder", path(folder)],
            false,
            &[("CLAUDECODE", "1")],
            "",
        );
        assert_eq!(out.code, exit::REFUSED, "{}", out.stderr);
        assert!(!out.stderr.contains("--yes"), "{}", out.stderr);
        assert!(!trusted(&repo));
    }

    /// `--yes` under one agent marker is refused, the refusal names the marker
    /// and not the flag, and nothing is recorded.
    fn assert_yes_refused_under(marker: &str) {
        let (_keep, repo) = untrusted_repo("yes-further-marker");
        let out = run_as(&["--yes", path(&repo)], false, &[(marker, "1")], "");
        assert_eq!(out.code, exit::REFUSED, "{marker}: {}", out.stderr);
        assert!(out.stderr.contains(marker), "{marker}: {}", out.stderr);
        assert!(!out.stderr.contains("--yes"), "{}", out.stderr);
        assert!(!trusted(&repo), "{marker}: --yes must not grant");
    }

    #[test]
    fn yes_under_cursor_agent_is_refused_and_records_nothing() {
        assert_yes_refused_under("CURSOR_AGENT");
    }

    #[test]
    fn yes_under_gemini_cli_is_refused_and_records_nothing() {
        assert_yes_refused_under("GEMINI_CLI");
    }

    #[test]
    fn yes_under_codex_thread_id_is_refused_and_records_nothing() {
        assert_yes_refused_under("CODEX_THREAD_ID");
    }

    #[test]
    fn yes_under_codex_session_id_is_refused_and_records_nothing() {
        assert_yes_refused_under("CODEX_SESSION_ID");
    }

    #[test]
    fn yes_under_opencode_session_id_is_refused_and_records_nothing() {
        assert_yes_refused_under("OPENCODE_SESSION_ID");
    }

    #[test]
    fn yes_under_vscode_copilot_agent_is_refused_and_records_nothing() {
        assert_yes_refused_under("COPILOT_AGENT");
    }

    #[test]
    fn yes_under_copilot_cli_session_id_is_refused_and_records_nothing() {
        assert_yes_refused_under("COPILOT_AGENT_SESSION_ID");
    }

    #[test]
    fn yes_under_copilot_cli_is_refused_and_records_nothing() {
        assert_yes_refused_under("COPILOT_CLI");
    }

    /// The folder form refuses under the same markers, with nothing recorded.
    #[test]
    fn yes_folder_under_the_further_markers_is_refused() {
        let (_keep, repo) = untrusted_repo("yes-folder-further");
        let folder = repo.parent().unwrap();
        for marker in [
            "OPENCODE_SESSION_ID",
            "COPILOT_AGENT",
            "COPILOT_AGENT_SESSION_ID",
            "COPILOT_CLI",
        ] {
            let out = run_as(
                &["--yes", "--folder", path(folder)],
                false,
                &[(marker, "1")],
                "",
            );
            assert_eq!(out.code, exit::REFUSED, "{marker}: {}", out.stderr);
            assert!(out.stderr.contains(marker), "{marker}: {}", out.stderr);
            assert!(!out.stderr.contains("--yes"), "{}", out.stderr);
            assert!(!trusted(&repo), "{marker}: --yes --folder must not grant");
        }
    }

    #[test]
    fn a_wrong_or_missing_folder_name_refuses_and_records_nothing() {
        let (_keep, repo) = untrusted_repo("typed-name");
        for typed in ["wrong\n", "TYPED-NAME\n", "", "\n", "typed-name extra\n"] {
            let out = run_as(&[path(&repo)], true, &[], typed);
            assert_eq!(out.code, exit::REFUSED, "{typed:?}: {}", out.stderr);
            assert!(out.stderr.contains("not confirmed"), "{}", out.stderr);
            assert!(!trusted(&repo), "{typed:?}");
        }
    }

    #[test]
    fn typing_the_folder_name_grants_and_records_the_cli() {
        let (_keep, repo) = untrusted_repo("typed-ok");
        let out = run_as(&[path(&repo)], true, &[], &typed_name(&repo));
        assert_eq!(out.code, exit::OK, "{}", out.stderr);
        assert!(trusted(&repo));
        assert_eq!(recorded_as(&repo), Some(GrantSource::Cli));
        // The preview names the path, the repository and what the grant covers.
        assert!(
            out.stderr.contains(path(&repo.canonicalize().unwrap())),
            "{}",
            out.stderr
        );
        assert!(out.stderr.contains(".git"), "{}", out.stderr);
        assert!(out.stderr.contains("1 working tree "), "{}", out.stderr);
        assert!(out.stdout.contains("cli"), "{}", out.stdout);
        assert!(!out.stdout.contains("cli_scripted"));
    }

    /// The name to type is the repository's folder, not whichever linked
    /// worktree the person happens to be standing in.
    #[test]
    fn from_a_linked_worktree_the_repository_folder_name_is_asked_for() {
        let (_keep, repo) = untrusted_repo("main-checkout");
        for args in [
            vec![
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
            vec!["worktree", "add", "-q", "../linked-tree"],
        ] {
            let status = crate::test_support::pinned_git_command()
                .arg("-C")
                .arg(&repo)
                .args(&args)
                .status_locked()
                .unwrap();
            assert!(status.success(), "{args:?}");
        }
        let linked = repo.parent().unwrap().join("linked-tree");

        let wrong = run_as(&[path(&linked)], true, &[], "linked-tree\n");
        assert_eq!(wrong.code, exit::REFUSED, "{}", wrong.stderr);
        assert!(!trusted(&linked));
        assert!(wrong.stderr.contains("(main-checkout)"), "{}", wrong.stderr);
        assert!(wrong.stderr.contains("2 working trees"), "{}", wrong.stderr);

        let right = run_as(&[path(&linked)], true, &[], "main-checkout\n");
        assert_eq!(right.code, exit::OK, "{}", right.stderr);
        assert!(
            trusted(&repo) && trusted(&linked),
            "one grant covers the family"
        );
    }

    #[test]
    fn yes_needs_no_terminal_and_is_recorded_as_scripted() {
        let (_keep, repo) = untrusted_repo("scripted");
        let out = run_as(&["--yes", path(&repo)], false, &[], "");
        assert_eq!(out.code, exit::OK, "{}", out.stderr);
        assert!(trusted(&repo));
        assert_eq!(recorded_as(&repo), Some(GrantSource::CliScripted));
        assert!(out.stderr.contains("scripted"), "{}", out.stderr);
        assert!(
            out.stderr.contains("agent on this host could"),
            "{}",
            out.stderr
        );
        assert!(out.stdout.contains("cli_scripted"), "{}", out.stdout);
    }

    /// A second run is a no-op, so it cannot relabel a grant someone typed.
    #[test]
    fn an_already_trusted_repository_is_not_re_recorded() {
        let (_keep, repo) = untrusted_repo("twice");
        assert_eq!(
            run_as(&[path(&repo)], true, &[], &typed_name(&repo)).code,
            exit::OK
        );
        let again = run_as(&["--yes", path(&repo)], false, &[], "");
        assert_eq!(again.code, exit::OK, "{}", again.stderr);
        assert!(again.stdout.contains("Already trusted"), "{}", again.stdout);
        assert_eq!(recorded_as(&repo), Some(GrantSource::Cli));
    }

    #[test]
    fn listing_shows_each_grant_with_its_provenance_and_revoke_removes_it() {
        let (_keep, repo) = untrusted_repo("listed");
        run_as(&["--yes", path(&repo)], false, &[], "");
        let common = repository_trust::inspect(path(&repo)).unwrap().common_dir;

        let listed = run_as(&["--list"], false, &[], "");
        assert_eq!(listed.code, exit::OK, "{}", listed.stderr);
        let line = listed
            .stdout
            .lines()
            .find(|line| line.contains(&common))
            .unwrap_or_else(|| panic!("{}", listed.stdout));
        assert!(
            line.contains("cli_scripted") && line.contains("trusted"),
            "{line}"
        );

        let revoked = run_as(&["--revoke", path(&repo)], false, &[], "");
        assert_eq!(revoked.code, exit::OK, "{}", revoked.stderr);
        assert!(!trusted(&repo));
        assert_eq!(recorded_as(&repo), None);
    }

    #[test]
    fn a_path_that_is_not_a_repository_is_refused_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_as(&["--yes", path(dir.path())], false, &[], "");
        assert_eq!(out.code, exit::REFUSED);
        assert!(out.stderr.starts_with("waylode-mcp: "), "{}", out.stderr);
    }

    /// A folder holding one repository that is not inert (its config names a
    /// hooks path), so only a person's approval or a trusted folder admits it.
    fn folder_with_a_hooked_repo(
        name: &str,
    ) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let parent = tempfile::tempdir().unwrap();
        let folder = parent.path().join(name);
        let repo = folder.join("app");
        std::fs::create_dir_all(&repo).unwrap();
        let status = crate::test_support::pinned_git_command()
            .args(["init", "-q"])
            .arg(&repo)
            .status_locked()
            .unwrap();
        assert!(status.success());
        let config = repo.join(".git").join("config");
        let mut text = std::fs::read_to_string(&config).unwrap();
        text.push_str("[core]\n\thooksPath = hooks-elsewhere\n");
        std::fs::write(&config, text).unwrap();
        (parent, folder, repo)
    }

    #[test]
    fn the_folder_forms_are_parsed_strictly() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(
            parse(&args(&["--folder", "/f"])),
            Ok(TrustCommand::GrantFolder {
                path: "/f".into(),
                scripted: false
            })
        );
        for form in [
            &["--yes", "--folder", "/f"][..],
            &["--folder", "/f", "--yes"][..],
        ] {
            assert_eq!(
                parse(&args(form)),
                Ok(TrustCommand::GrantFolder {
                    path: "/f".into(),
                    scripted: true
                }),
                "{form:?}"
            );
        }
        assert_eq!(
            parse(&args(&["--revoke", "--folder", "/f"])),
            Ok(TrustCommand::RevokeFolder { path: "/f".into() })
        );
        for bad in [
            &["--folder"][..],
            &["--folder", "/f", "/r"][..],
            &["--list", "--folder", "/f"][..],
            &["--revoke", "--yes", "--folder", "/f"][..],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_folder_needs_a_terminal_and_its_name_typed_back_and_names_the_trade() {
        let (_keep, folder, repo) = folder_with_a_hooked_repo("typed-folder");
        let name = folder.file_name().unwrap().to_str().unwrap().to_owned();

        let no_tty = run_as(
            &["--folder", path(&folder)],
            false,
            &[],
            &format!("{name}\n"),
        );
        assert_eq!(no_tty.code, exit::REFUSED, "{}", no_tty.stderr);
        let agent = run_as(
            &["--folder", path(&folder)],
            true,
            &[("CLAUDECODE", "1")],
            &format!("{name}\n"),
        );
        assert_eq!(agent.code, exit::REFUSED, "{}", agent.stderr);
        let wrong = run_as(&["--folder", path(&folder)], true, &[], "somewhere-else\n");
        assert_eq!(wrong.code, exit::REFUSED, "{}", wrong.stderr);
        assert!(!trusted(&repo), "nothing was recorded by a refusal");

        let typed = run_as(
            &["--folder", path(&folder)],
            true,
            &[],
            &format!("{name}\n"),
        );
        assert_eq!(typed.code, exit::OK, "{}", typed.stderr);
        assert!(
            typed.stderr.contains("including ones added later"),
            "{}",
            typed.stderr
        );
        assert!(trusted(&repo), "a repository inside the folder is trusted");
        let (_other, elsewhere) = untrusted_repo("outside");
        assert!(trusted(&repo) && elsewhere.exists());
        let later = folder.join("added-later");
        std::fs::create_dir_all(&later).unwrap();
        let init = crate::test_support::pinned_git_command()
            .args(["init", "-q"])
            .arg(&later)
            .status_locked()
            .unwrap();
        assert!(init.success());
        assert!(trusted(&later), "a repository added later is trusted");
    }

    #[test]
    fn trusting_a_repository_a_folder_already_covers_says_so_and_records_nothing() {
        let (_keep, folder, repo) = folder_with_a_hooked_repo("covered-message");
        let granted = run_as(&["--yes", "--folder", path(&folder)], false, &[], "");
        assert_eq!(granted.code, exit::OK, "{}", granted.stderr);
        let out = run_as(&["--yes", path(&repo)], false, &[], "");
        assert_eq!(out.code, exit::OK, "{}", out.stderr);
        assert!(
            out.stdout.contains("inside a trusted folder"),
            "{}",
            out.stdout
        );
        assert!(
            !out.stdout.contains("covers every working tree"),
            "that sentence describes a repository approval, which was not recorded: {}",
            out.stdout
        );
        assert_eq!(recorded_as(&repo), None, "nothing was recorded for it");
    }

    #[test]
    fn a_revoked_repository_inside_a_folder_is_named_as_not_covered() {
        let (_keep, folder, repo) = folder_with_a_hooked_repo("revoked-inside");
        run_as(&["--yes", path(&repo)], false, &[], "");
        let revoked = run_as(&["--revoke", path(&repo)], false, &[], "");
        assert_eq!(revoked.code, exit::OK, "{}", revoked.stderr);
        let granted = run_as(&["--yes", "--folder", path(&folder)], false, &[], "");
        assert_eq!(granted.code, exit::OK, "{}", granted.stderr);
        assert!(granted.stdout.contains("Not covered"), "{}", granted.stdout);
        assert!(
            granted.stdout.contains(path(&repo).trim_end_matches('/')),
            "{}",
            granted.stdout
        );
        assert!(!trusted(&repo), "a folder does not end a person's revoke");
    }

    #[test]
    fn yes_trusts_a_folder_as_scripted_and_listing_and_revoking_show_and_end_it() {
        let (_keep, folder, repo) = folder_with_a_hooked_repo("scripted-folder");
        let granted = run_as(&["--yes", "--folder", path(&folder)], false, &[], "");
        assert_eq!(granted.code, exit::OK, "{}", granted.stderr);
        assert!(
            granted.stdout.contains("cli_scripted"),
            "{}",
            granted.stdout
        );
        assert!(trusted(&repo));

        let again = run_as(&["--yes", "--folder", path(&folder)], false, &[], "");
        assert_eq!(again.code, exit::OK);
        assert!(again.stdout.contains("Already trusted"), "{}", again.stdout);

        let listed = run_as(&["--list"], false, &[], "");
        let canonical = std::fs::canonicalize(&folder).unwrap();
        assert!(
            listed
                .stdout
                .lines()
                .any(|line| line.contains("folder") && line.contains(canonical.to_str().unwrap())),
            "{}",
            listed.stdout
        );

        let revoked = run_as(&["--revoke", "--folder", path(&folder)], false, &[], "");
        assert_eq!(revoked.code, exit::OK, "{}", revoked.stderr);
        assert!(!trusted(&repo), "the folder no longer covers it");
    }

    #[test]
    fn a_refused_folder_is_refused_with_its_reason_and_revoking_a_repository_lists_it_as_asking() {
        let (_keep, folder, repo) = folder_with_a_hooked_repo("refusal-places");
        let places = folder::Places {
            home: Some(std::fs::canonicalize(&folder).unwrap()),
            temporary: Vec::new(),
            ..folder::Places::default()
        };
        let command = parse(&[
            "--yes".to_string(),
            "--folder".to_string(),
            path(&folder).to_string(),
        ])
        .unwrap();
        let (mut input, mut stdout, mut stderr) = (Cursor::new(Vec::new()), Vec::new(), Vec::new());
        let code = run(
            command,
            &mut Host {
                stdin_is_terminal: false,
                stderr_is_terminal: false,
                env: &|_| None,
                input: &mut input,
                stdout: &mut stdout,
                stderr: &mut stderr,
                places: &places,
            },
        );
        assert_eq!(code, exit::REFUSED, "{}", String::from_utf8_lossy(&stderr));
        assert!(String::from_utf8_lossy(&stderr).contains("not trusted"));
        assert!(!trusted(&repo));

        run_as(&["--yes", path(&repo)], false, &[], "");
        assert!(trusted(&repo));
        let revoked = run_as(&["--revoke", path(&repo)], false, &[], "");
        assert!(
            revoked.stdout.contains("always ask") || revoked.stdout.contains("ask before"),
            "{}",
            revoked.stdout
        );
        let listed = run_as(&["--list"], false, &[], "");
        let common = repository_trust::inspect(path(&repo)).unwrap().common_dir;
        assert!(
            listed
                .stdout
                .lines()
                .any(|line| line.contains(&common) && line.contains("ask")),
            "{}",
            listed.stdout
        );
    }
}
