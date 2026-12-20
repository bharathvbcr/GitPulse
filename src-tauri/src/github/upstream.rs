// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The crash report's route to the project's own issue tracker.
//!
//! Every function here talks to one repository, fixed at compile time, through
//! the user's own signed-in `gh`. Each has a `_with` form that takes the runner
//! as an argument, so tests exercise the exact argv and file handling without
//! ever starting `gh`.
//!
//! Security impact: this is the one issue-creation route with no repository
//! checkout behind it, so there is no repository trust to judge and
//! `guard(&repo_path, …)` has no repo to guard. What stands in for the gate is
//! (1) the slug is the constant below and every line is built by the same
//! `issue_create_argv` as any other issue, (2) `GH_HOST` is pinned to
//! github.com so an ambient host cannot redirect a post, (3) the payload goes
//! through `validate_issue_payload` and carries no labels, (4) the callers in
//! `logging::crash` run only on an explicit click, only while a crash of a
//! previous session is pending, and re-check the text for credentials. The
//! calls use the user's own `gh` credentials; the app embeds and reads no
//! token. The child runs in the temp directory so no repository's git config
//! is involved, and the body travels in a private file that is always removed.

use super::{
    bounded_error, gh_repo_flags, gh_unavailable_reason, issue_create_argv, probe_gh_cli,
    validate_issue_payload, GitHubRepoRef, IssueBody,
};
use crate::engine::process::run_command_in_env;
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// The one repository a crash report may be posted to: the project's own
/// tracker. Nothing the user types or the webview sends can change it.
const UPSTREAM_SLUG: &str = "bharathvbcr/GitPulse";

const POST_TIMEOUT: Duration = Duration::from_secs(90);
/// Searches and the identity lookup are previews the person is waiting on.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HITS: usize = 5;
const MAX_HIT_TITLE_CHARS: usize = 200;

pub(crate) fn upstream_repo() -> GitHubRepoRef {
    let (owner, name) = UPSTREAM_SLUG.split_once('/').unwrap_or((UPSTREAM_SLUG, ""));
    GitHubRepoRef {
        host: "github.com".to_string(),
        owner: owner.to_string(),
        name: name.to_string(),
    }
}

/// How a `gh` call is made: arguments after the program name, and a deadline.
pub(crate) type GhRun<'a> = &'a dyn Fn(&[&str], Duration) -> Result<Vec<u8>, CommandError>;

/// The real runner: `gh` in the temp directory with the host pinned.
pub(crate) fn run_gh(args: &[&str], timeout: Duration) -> Result<Vec<u8>, CommandError> {
    run_command_in_env(
        "gh",
        args,
        timeout,
        Some(&std::env::temp_dir()),
        &[("GH_HOST", "github.com")],
    )
    .map_err(|e| e.wrap(|e| bounded_error(e.to_string())))
}

pub(crate) fn require_gh() -> Result<(), CommandError> {
    match gh_unavailable_reason(&probe_gh_cli()) {
        Some(reason) => Err(reason.into()),
        None => Ok(()),
    }
}

/// A private file holding an issue or comment body, removed when dropped, so
/// it is gone on success, on an error and on a timeout alike.
struct BodyFile {
    path: PathBuf,
}

static BODY_SEQ: AtomicU64 = AtomicU64::new(0);

impl BodyFile {
    fn create(dir: &Path, body: &str) -> Result<Self, CommandError> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!(
            "waylode-crash-body-{}-{nanos:x}-{}.md",
            std::process::id(),
            BODY_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&path)
            .map_err(|e| CommandError::plain(format!("could not stage the report body: {e}")))?;
        // From here the guard owns the path, so a failed write removes it too.
        let guard = Self { path };
        file.write_all(body.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| CommandError::plain(format!("could not stage the report body: {e}")))?;
        Ok(guard)
    }
}

impl Drop for BodyFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!(target: "crash", "could not remove the staged report body: {error}");
            }
        }
    }
}

fn args_after_program(argv: &[String]) -> Vec<&str> {
    argv.iter().skip(1).map(String::as_str).collect()
}

fn url_of(stdout: &[u8]) -> String {
    String::from_utf8_lossy(stdout).trim().to_string()
}

/// Creates an issue on [`upstream_repo`] as the signed-in user.
pub(crate) fn create_issue_with(
    run: GhRun<'_>,
    dir: &Path,
    title: &str,
    body: &str,
) -> Result<String, CommandError> {
    validate_issue_payload(title, body, &[])?;
    let file = BodyFile::create(dir, body)?;
    let argv = issue_create_argv(&upstream_repo(), title, IssueBody::File(&file.path), &[]);
    run(&args_after_program(&argv), POST_TIMEOUT).map(|out| url_of(&out))
}

/// Adds a comment to issue `number` of [`upstream_repo`].
pub(crate) fn comment_with(
    run: GhRun<'_>,
    dir: &Path,
    number: u64,
    body: &str,
) -> Result<String, CommandError> {
    if number == 0 {
        return Err("an issue number is required".to_string().into());
    }
    validate_issue_payload("comment", body, &[])?;
    let file = BodyFile::create(dir, body)?;
    let mut argv = vec![
        "issue".to_string(),
        "comment".to_string(),
        number.to_string(),
        "--body-file".to_string(),
        file.path.to_string_lossy().into_owned(),
    ];
    argv.extend(gh_repo_flags(&upstream_repo()));
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    run(&refs, POST_TIMEOUT).map(|out| url_of(&out))
}

/// An issue the search found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueHit {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
}

/// A search needle is a hex token the app generated; anything else is refused
/// before it can reach a command line.
fn valid_needle(needle: &str) -> bool {
    (16..=32).contains(&needle.len())
        && needle
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Issues of [`upstream_repo`] whose body holds `needle`. An answer of "none"
/// is only ever returned for a search that ran and found nothing; a search that
/// could not run is an error.
///
/// Limit: GitHub's search index lags a new issue by seconds to minutes, so a
/// retry made immediately after a timed-out post may not find the issue the
/// first attempt made, and a second one can be filed. The `Crash-Report-Id`
/// line in both bodies lets a maintainer spot and close the duplicate.
pub(crate) fn search_with(run: GhRun<'_>, needle: &str) -> Result<Vec<IssueHit>, String> {
    if !valid_needle(needle) {
        return Err("the search token is not a lowercase hex id".to_string());
    }
    let repo = super::gh_repo_flag_value(&upstream_repo());
    let limit = MAX_HITS.to_string();
    let args = [
        "search",
        "issues",
        "--repo",
        repo.as_str(),
        "--match",
        "body",
        "--json",
        "number,title,url,state",
        "--limit",
        limit.as_str(),
        needle,
    ];
    let out = run(&args, LOOKUP_TIMEOUT).map_err(|e| e.message().to_string())?;
    let hits: Vec<IssueHit> = serde_json::from_slice(&out)
        .map_err(|e| format!("gh search printed something unexpected: {e}"))?;
    let prefix = format!("{}/issues/", upstream_repo().html_url());
    // A hit outside the project's tracker means the answer cannot be trusted:
    // that is a failed check, never an empty (or shorter) list.
    if let Some(stray) = hits
        .iter()
        .find(|hit| hit.number == 0 || !hit.url.starts_with(&prefix))
    {
        return Err(format!(
            "gh search returned an issue outside the project's tracker ({})",
            stray.url.chars().take(80).collect::<String>()
        ));
    }
    Ok(hits
        .into_iter()
        .take(MAX_HITS)
        .map(|mut hit| {
            hit.title = hit.title.chars().take(MAX_HIT_TITLE_CHARS).collect();
            hit
        })
        .collect())
}

/// The login `gh` will act as, which can differ from what the person expects
/// when `GH_TOKEN` or `GITHUB_TOKEN` is set in the app's environment.
pub(crate) fn identity_with(run: GhRun<'_>) -> Result<String, String> {
    let out = run(&["api", "user", "-q", ".login"], LOOKUP_TIMEOUT)
        .map_err(|e| e.message().to_string())?;
    let login = url_of(&out);
    let plausible = (1..=39).contains(&login.len())
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'[' || b == b']');
    if plausible {
        Ok(login)
    } else {
        Err("gh did not return a GitHub login".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    type Call = (Vec<String>, Option<String>);

    /// A runner that records its argv and, when a body file is named, what the
    /// file held at that moment; it never starts anything.
    struct Recorder {
        calls: RefCell<Vec<Call>>,
        files: RefCell<Vec<PathBuf>>,
        reply: Box<dyn Fn() -> Result<Vec<u8>, CommandError>>,
    }

    impl Recorder {
        fn new(reply: impl Fn() -> Result<Vec<u8>, CommandError> + 'static) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                files: RefCell::new(Vec::new()),
                reply: Box::new(reply),
            }
        }

        fn run(&self, args: &[&str], _timeout: Duration) -> Result<Vec<u8>, CommandError> {
            let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let body = argv
                .iter()
                .position(|a| a == "--body-file")
                .map(|i| PathBuf::from(&argv[i + 1]));
            let held = body.as_ref().map(|p| std::fs::read_to_string(p).unwrap());
            #[cfg(unix)]
            if let Some(p) = &body {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "the body file must be private");
            }
            if let Some(p) = body {
                self.files.borrow_mut().push(p);
            }
            self.calls.borrow_mut().push((argv, held));
            (self.reply)()
        }
    }

    fn url_reply() -> Result<Vec<u8>, CommandError> {
        Ok(b"https://github.com/bharathvbcr/GitPulse/issues/9
"
        .to_vec())
    }

    /// The crash-report route has no checkout to read a remote from, so its
    /// repository is a constant: the project's own tracker, always github.com.
    #[test]
    fn the_target_is_the_constant_project_tracker() {
        assert_eq!(
            upstream_repo().html_url(),
            env!("CARGO_PKG_REPOSITORY"),
            "the crash-report slug must be the repository Cargo.toml declares"
        );
    }

    #[test]
    fn a_post_sends_the_body_in_a_private_file_and_removes_it() {
        let dir = tempfile::tempdir().unwrap();
        let rec = Recorder::new(url_reply);
        let big = "x".repeat(60 * 1024);
        let url = create_issue_with(&|a, t| rec.run(a, t), dir.path(), "Crash", &big).unwrap();
        assert_eq!(url, "https://github.com/bharathvbcr/GitPulse/issues/9");
        let calls = rec.calls.borrow();
        let (argv, held) = &calls[0];
        assert_eq!(&argv[..3], ["issue", "create", "--title"]);
        assert!(
            !argv.iter().any(|a| a == "--body"),
            "the body is never inline"
        );
        assert!(
            argv.iter().all(|a| a.len() < 1024),
            "no argv entry carries the body"
        );
        assert_eq!(held.as_deref(), Some(big.as_str()));
        assert_eq!(&argv[argv.len() - 2..], ["--repo", "bharathvbcr/GitPulse"]);
        assert!(!argv.iter().any(|a| a == "--label"));
        assert!(!rec.files.borrow()[0].exists(), "removed after success");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_body_file_is_removed_on_an_error_and_on_a_timeout() {
        for message in ["gh: not signed in", "command timed out after 90s"] {
            let dir = tempfile::tempdir().unwrap();
            let rec = Recorder::new(move || Err(message.to_string().into()));
            let result = create_issue_with(&|a, t| rec.run(a, t), dir.path(), "Crash", "body");
            assert!(result.is_err());
            assert!(!rec.files.borrow()[0].exists(), "{message}");
            let comment = comment_with(&|a, t| rec.run(a, t), dir.path(), 3, "body");
            assert!(comment.is_err());
            assert!(!rec.files.borrow()[1].exists(), "{message}");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn nothing_runs_for_a_payload_the_validator_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let rec = Recorder::new(url_reply);
        for (title, body) in [("", "b"), ("multi\nline", "b"), ("t", "bad \u{0} body")] {
            assert!(create_issue_with(&|a, t| rec.run(a, t), dir.path(), title, body).is_err());
        }
        assert!(comment_with(&|a, t| rec.run(a, t), dir.path(), 0, "b").is_err());
        assert!(rec.calls.borrow().is_empty(), "gh was never reached");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_comment_targets_the_fixed_repo_through_a_body_file() {
        let dir = tempfile::tempdir().unwrap();
        let rec = Recorder::new(url_reply);
        comment_with(&|a, t| rec.run(a, t), dir.path(), 42, "+1 from 1.2.3").unwrap();
        let calls = rec.calls.borrow();
        let (argv, held) = &calls[0];
        assert_eq!(&argv[..3], ["issue", "comment", "42"]);
        assert_eq!(&argv[argv.len() - 2..], ["--repo", "bharathvbcr/GitPulse"]);
        assert_eq!(held.as_deref(), Some("+1 from 1.2.3"));
    }

    #[test]
    fn a_search_asks_for_the_token_in_bodies_of_the_fixed_repo_only() {
        let rec = Recorder::new(|| {
            Ok(br#"[
              {"number":7,"title":"Crash","url":"https://github.com/bharathvbcr/GitPulse/issues/7","state":"OPEN"}
            ]"#
            .to_vec())
        });
        let hits = search_with(&|a, t| rec.run(a, t), "0123456789abcdef").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].number, 7);
        let calls = rec.calls.borrow();
        let argv = &calls[0].0;
        assert_eq!(&argv[..2], ["search", "issues"]);
        assert!(argv
            .windows(2)
            .any(|w| w == ["--repo", "bharathvbcr/GitPulse"]));
        assert!(argv.windows(2).any(|w| w == ["--match", "body"]));
        assert_eq!(argv.last().map(String::as_str), Some("0123456789abcdef"));
    }

    #[test]
    fn a_hit_outside_the_project_tracker_fails_the_check_instead_of_shrinking_it() {
        for stray in [
            r#"{"number":8,"title":"Elsewhere","url":"https://github.com/someone/else/issues/8","state":"OPEN"}"#,
            r#"{"number":0,"title":"Zero","url":"https://github.com/bharathvbcr/GitPulse/issues/0","state":"OPEN"}"#,
        ] {
            let body = format!(
                r#"[{{"number":7,"title":"Crash","url":"https://github.com/bharathvbcr/GitPulse/issues/7","state":"OPEN"}},{stray}]"#
            );
            let rec = Recorder::new(move || Ok(body.clone().into_bytes()));
            let error = search_with(&|a, t| rec.run(a, t), "0123456789abcdef").unwrap_err();
            assert!(error.contains("outside the project's tracker"), "{error}");
        }
        // The only stray hit must not turn into "none found" either.
        let only = Recorder::new(|| {
            Ok(br#"[{"number":8,"title":"x","url":"https://github.com/someone/else/issues/8","state":"OPEN"}]"#.to_vec())
        });
        assert!(search_with(&|a, t| only.run(a, t), "0123456789abcdef").is_err());
    }

    /// The real runner kills a `gh` that outlives its deadline: a fake `gh` on
    /// an explicit PATH records its pid and sleeps, and is gone once the call
    /// returns its timeout error. (The deadline itself is
    /// `run_bounded` in `engine/process/runner.rs`, reaped by `stop_and_reap`.)
    #[cfg(unix)]
    #[test]
    fn a_gh_that_outlives_its_deadline_is_killed() {
        use crate::engine::process::{capture_command_with_env, PathSource};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let fake = dir.path().join("gh");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho $$ > '{}'\nexec /bin/sleep 60\n",
                pidfile.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().as_os_str().to_owned();
        let started = std::time::Instant::now();
        let error = capture_command_with_env(
            "gh",
            &["api", "user"],
            Some(dir.path()),
            Duration::from_secs(1),
            &[("GH_HOST", "github.com")],
            Some(path.as_os_str()),
            None,
            PathSource::Explicit,
        )
        .unwrap_err();
        assert!(error.message().contains("timed out"), "{}", error.message());
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(20)));
        let pid: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !crate::test_support::process_alive(pid),
            "gh {pid} outlived its deadline"
        );
    }

    #[test]
    fn a_search_that_could_not_run_is_an_error_never_an_empty_list() {
        let down = Recorder::new(|| Err("network is down".to_string().into()));
        assert!(search_with(&|a, t| down.run(a, t), "0123456789abcdef").is_err());
        let junk = Recorder::new(|| Ok(b"not json".to_vec()));
        assert!(search_with(&|a, t| junk.run(a, t), "0123456789abcdef").is_err());
        let none = Recorder::new(|| Ok(b"[]".to_vec()));
        assert_eq!(
            search_with(&|a, t| none.run(a, t), "0123456789abcdef").unwrap(),
            vec![]
        );
    }

    #[test]
    fn a_search_token_that_is_not_lowercase_hex_never_reaches_gh() {
        let rec = Recorder::new(|| Ok(b"[]".to_vec()));
        for bad in [
            "",
            "short",
            "--repo=evil/repo-padding",
            "0123456789ABCDEF",
            "0123456789abcdefg",
            &"a".repeat(33),
        ] {
            assert!(search_with(&|a, t| rec.run(a, t), bad).is_err(), "{bad}");
        }
        assert!(rec.calls.borrow().is_empty());
    }

    #[test]
    fn the_identity_is_the_login_gh_reports_and_nothing_else() {
        let ok = Recorder::new(|| Ok(b"octo-cat\n".to_vec()));
        assert_eq!(identity_with(&|a, t| ok.run(a, t)).unwrap(), "octo-cat");
        assert_eq!(ok.calls.borrow()[0].0, ["api", "user", "-q", ".login"]);
        for junk in ["", "two words", "<html>", &"a".repeat(40)] {
            let rec = Recorder::new({
                let junk = junk.to_string();
                move || Ok(junk.clone().into_bytes())
            });
            assert!(identity_with(&|a, t| rec.run(a, t)).is_err(), "{junk}");
        }
        let down = Recorder::new(|| Err("gh: not logged in".to_string().into()));
        assert!(identity_with(&|a, t| down.run(a, t)).is_err());
    }
}
