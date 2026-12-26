// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The secret scan as Git hooks, for commits and pushes Waylode does not make.
//!
//! [`crate::leak_scan`] stands in front of the commits and pushes the app runs. A
//! person's shell and an agent's own `git commit` pass it by. These are the same
//! scans, run by git through the hook files that [`super::pre_push`] writes when a
//! person asks for them. Nothing here writes, and nothing uses the network.
//!
//! Every mode fails closed: what could not be read refuses the commit or the
//! push. A refusal names shapes, paths and lines, never a value. `--no-verify`
//! skips every hook, [`SKIP_SCAN_ENV`] only the scan. Git runs no `pre-commit` for
//! a merge it completes itself or for a rebase; the scan at push reads those.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::pre_push::{is_zero_oid, parse_push_ref_lines};
use crate::engine::git_cli::{
    find_git_root, git_captured, resolve_git_dir, set_for_git, without_lazy_fetch, GitVariable,
};
use crate::insights::same_path;
use crate::leak_scan::range::{resolve_push, scan_range, PushRefs, RangeLimits};
use crate::leak_scan::staged::{refusal, scan_staged, Gate, Policy, ScanFailure};
use crate::leak_scan::Tally;

pub const PRE_COMMIT: &str = "git-pre-commit";
pub const COMMIT_MSG: &str = "git-commit-msg";
pub const PRE_PUSH: &str = "git-pre-push";

/// The commit hooks and the mode each one runs.
pub(super) const COMMIT_HOOKS: [(&str, &str); 2] =
    [("pre-commit", PRE_COMMIT), ("commit-msg", COMMIT_MSG)];

/// Set to `1`, the hook files leave the scan out and still run the person's hooks.
pub const SKIP_SCAN_ENV: &str = "WAYLODE_SKIP_SECRET_SCAN";

/// Set to `1` by the hook files. A scan then prints [`passed_line`] or
/// [`refused_line`] on stdout.
pub const ANSWER_ENV: &str = "WAYLODE_SCAN_ANSWER";

/// What the hook files read on stdout before git goes on. Exit 0 alone is not
/// taken for a pass.
pub fn passed_line(mode: &str) -> String {
    format!("waylode-secret-scan passed {mode}")
}

/// What the hook files read when the scan itself refused and has said why.
/// Without it, or [`passed_line`], they say that the scan did not run.
pub fn refused_line(mode: &str) -> String {
    format!("waylode-secret-scan refused {mode}")
}

/// Most bytes read of a commit message or of git's list of pushed refs.
const MAX_INPUT_BYTES: u64 = 16 * 1024 * 1024;

/// The end of the comment line under which `git commit --verbose` shows the diff.
/// Git drops it and all that follows, removed lines included.
const SCISSORS: &[u8] = b"------------------------ >8 ------------------------";

/// Whether `mode` is one of the scans here.
pub fn is_mode(mode: &str) -> bool {
    [PRE_COMMIT, COMMIT_MSG, PRE_PUSH].contains(&mode)
}

/// While the returned guard lives, git started on this thread has hook files
/// that leave the scan out: a person let these secrets through in the app,
/// which scans again itself before it starts git, and the hooks must not ask
/// again.
pub(crate) fn skip_for_override(policy: &Policy) -> Option<GitVariable> {
    matches!(policy, Policy::HumanOverride(_)).then(|| set_for_git(SKIP_SCAN_ENV, "1"))
}

/// Runs one mode with the arguments after its name:
/// `[--repo <path>] [git's own hook arguments]`. `Err` is the refusal to show.
pub fn run(mode: &str, args: &[String], stdin: impl Read) -> Result<(), String> {
    let gate = if mode == PRE_PUSH {
        Gate::Push
    } else {
        Gate::Commit
    };
    let scanned = checkout(args).and_then(|(repo, rest)| match mode {
        PRE_COMMIT => {
            let index = std::env::var_os("GIT_INDEX_FILE").filter(|index| !index.is_empty());
            scan_index(&repo, index.map(PathBuf::from))
        }
        COMMIT_MSG => {
            // What git sets for its hooks when it opens no editor.
            let edited = std::env::var_os("GIT_EDITOR").is_none_or(|editor| editor != ":");
            scan_message(&repo, rest, edited)
        }
        PRE_PUSH => scan_push(&repo, rest, stdin),
        _ => Err(ScanFailure(format!("{mode} is not a scan"))),
    });
    match scanned {
        Ok(tally) if tally.is_clean() => Ok(()),
        Ok(tally) => Err(refusal(gate, Some(&tally), None).into_message()),
        Err(failure) => Err(refusal(gate, None, Some(&failure)).into_message()),
    }
}

/// The checkout git runs the hook in, and git's own arguments.
fn checkout(args: &[String]) -> Result<(PathBuf, &[String]), ScanFailure> {
    let failed = |why: &str| ScanFailure(why.to_string());
    let (repo, rest) = match args {
        [flag, repo, rest @ ..] if flag == "--repo" => (PathBuf::from(repo), rest),
        _ => {
            let cwd = std::env::current_dir()
                .map_err(|_| failed("the current directory could not be read"))?;
            let root = find_git_root(&cwd).ok_or_else(|| failed("this is not a Git repository"))?;
            (root, args)
        }
    };
    crate::repository_trust::require_git_safe(&repo).map_err(|e| ScanFailure(e.into_message()))?;
    // Git run with `--git-dir` can work in a folder that is another repository's.
    if let Some(named) = std::env::var_os("GIT_DIR").filter(|dir| !dir.is_empty()) {
        let own =
            resolve_git_dir(&repo).map_err(|_| failed("the Git folder could not be found"))?;
        if !same_path(repo.join(named), own) {
            return Err(failed("Git was started with another repository's folder"));
        }
    }
    Ok((repo, rest))
}

/// Scans what the commit adds. `git commit -a` and `git commit <file>` build the
/// commit in an index of their own, which git names to the hook.
fn scan_index(repo: &Path, index: Option<PathBuf>) -> Result<Tally, ScanFailure> {
    let _index = index.map(|index| set_for_git("GIT_INDEX_FILE", repo.join(index)));
    scan_staged(repo, &[]).map(|scan| scan.tally)
}

fn read_capped(from: impl Read, what: &str) -> Result<Vec<u8>, ScanFailure> {
    let mut bytes = Vec::new();
    from.take(MAX_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ScanFailure(format!("{what} could not be read")))?;
    if bytes.len() as u64 > MAX_INPUT_BYTES {
        return Err(ScanFailure(format!("{what} is larger than the scan reads")));
    }
    Ok(bytes)
}

/// Scans the message in the file git names. Git cuts it at the scissors line only
/// when an editor showed it: `git commit -F` commits the line and what follows.
fn scan_message(repo: &Path, args: &[String], edited: bool) -> Result<Tally, ScanFailure> {
    let what = "the commit message";
    let file = args
        .first()
        .and_then(|path| std::fs::File::open(repo.join(path)).ok())
        .ok_or_else(|| ScanFailure(format!("{what} could not be read")))?;
    let message = read_capped(file, what)?;
    let mut tally = Tally::default();
    let kept = if edited {
        kept_message(&message)
    } else {
        &message
    };
    tally.scan_blob("commit message", kept);
    Ok(tally)
}

/// The message without what git shows under its scissors line.
fn kept_message(message: &[u8]) -> &[u8] {
    let mut start = 0;
    for line in message.split_inclusive(|byte| *byte == b'\n') {
        // The comment string is the person's to choose; it is never blank.
        let comment = line
            .trim_ascii_end()
            .strip_suffix(SCISSORS)
            .and_then(|before| before.strip_suffix(b" "));
        if comment.is_some_and(|mark| !mark.is_empty() && !mark.contains(&b' ')) {
            return &message[..start];
        }
        start += line.len();
    }
    message
}

/// Scans the commits of every ref in git's `pre-push` list that the remote does
/// not have, and stops at the first ref with something to refuse.
fn scan_push(repo: &Path, args: &[String], stdin: impl Read) -> Result<Tally, ScanFailure> {
    let remote = args
        .first()
        .ok_or_else(|| ScanFailure("git did not name the remote".to_string()))?;
    let listed = read_capped(stdin, "git's list of pushed refs")?;
    let updates = parse_push_ref_lines(&String::from_utf8_lossy(&listed)).map_err(ScanFailure)?;
    let deadline = Instant::now() + RangeLimits::DEFAULT.time;

    // Commits that need no reading: what git says the remote's refs are at, where
    // this repository has them, and what an earlier ref already brought.
    let mut covered = Vec::new();
    for update in &updates {
        if !is_zero_oid(&update.remote_oid) && has_commit(repo, &update.remote_oid) {
            covered.push(update.remote_oid.clone());
        }
    }
    let mut seen = HashSet::new();
    for update in &updates {
        // An all-zero local id deletes the remote's ref and sends nothing.
        if is_zero_oid(&update.local_oid) || !seen.insert(update.local_oid.as_str()) {
            continue;
        }
        let refs = PushRefs::Branch(Some(&update.local_oid));
        let mut range = resolve_push(repo, Some(remote), refs)?;
        for name in &mut range.non_commits {
            name.clone_from(&update.local_ref);
        }
        for (name, _) in &mut range.tags {
            name.clone_from(&update.local_ref);
        }
        range.exclude.extend(covered.iter().cloned());
        covered.extend(range.include.iter().cloned());
        let limits = RangeLimits {
            time: deadline.saturating_duration_since(Instant::now()),
            ..RangeLimits::DEFAULT
        };
        let scan = scan_range(repo, &range, limits)?;
        if !scan.tally.is_clean() {
            return Ok(scan.tally);
        }
    }
    Ok(Tally::default())
}

fn has_commit(repo: &Path, oid: &str) -> bool {
    let commit = format!("{oid}^{{commit}}");
    without_lazy_fetch(|| git_captured(repo, &["rev-parse", "--verify", "--quiet", &commit]))
        .is_ok_and(|run| run.success)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{git_in, git_repo, git_stdout};

    fn token() -> String {
        format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5")
    }

    fn refused(outcome: Result<(), String>, stopped: &str, place: &str) {
        // What was scanned held the token, so no failure here prints it.
        let said = outcome.expect_err("a token is refused");
        assert!(said.contains(stopped), "expected {stopped}");
        assert!(said.contains(place), "expected {place}");
        assert!(!said.contains(&token()), "the refusal shows the token");
    }

    fn hook(repo: &Path, mode: &str, args: &[&str], stdin: &str) -> Result<(), String> {
        let mut all = vec!["--repo".to_string(), repo.to_string_lossy().into_owned()];
        all.extend(args.iter().map(|arg| (*arg).to_string()));
        run(mode, &all, stdin.as_bytes())
    }

    fn commit(repo: &Path, file: &str, text: &str) -> String {
        std::fs::write(repo.join(file), text).unwrap();
        git_in(repo, &["add", file]);
        git_in(repo, &["commit", "-q", "-m", file]);
        git_stdout(repo, &["rev-parse", "HEAD"]).trim().to_string()
    }

    #[test]
    fn a_staged_token_is_refused_and_the_index_git_names_is_the_one_read() {
        let repo = git_repo();
        let root = repo.path();
        commit(root, "a.txt", "clean\n");
        assert!(hook(root, PRE_COMMIT, &[], "").is_ok(), "nothing is staged");

        // What `git commit -a` does: the change is only in its own index.
        std::fs::write(root.join("a.txt"), format!("key = {}\n", token())).unwrap();
        std::fs::copy(root.join(".git/index"), root.join(".git/other")).unwrap();
        {
            let _other = set_for_git("GIT_INDEX_FILE", root.join(".git/other"));
            crate::engine::git_cli::git(root, &["add", "a.txt"]).unwrap();
        }
        assert!(scan_index(root, None).is_ok_and(|tally| tally.is_clean()));
        let named = scan_index(root, Some(".git/other".into()));
        assert!(named.is_ok_and(|tally| tally.hits_total == 1));

        git_in(root, &["add", "a.txt"]);
        refused(
            hook(root, PRE_COMMIT, &[], ""),
            "Nothing was committed",
            "a.txt:1",
        );
    }

    #[test]
    fn a_token_in_the_message_is_refused_and_the_diff_below_it_is_not_read() {
        let repo = git_repo();
        let root = repo.path();
        let args = ["MSG".to_string()];
        let scan = |text: &str, edited: bool| {
            std::fs::write(root.join("MSG"), text).unwrap();
            scan_message(root, &args, edited)
        };
        let message = |text: &str| {
            std::fs::write(root.join("MSG"), text).unwrap();
            hook(root, COMMIT_MSG, &["MSG"], "")
        };
        assert!(message("fix: plain\n").is_ok());
        refused(
            message(&format!("fix: it\n\nuses {}\n", token())),
            "Nothing was committed",
            "commit message:3",
        );
        let cut = String::from_utf8_lossy(SCISSORS).into_owned();
        let shown = format!("fix: drop it\n# {cut}\n-key = {}\n", token());
        assert!(scan(&shown, true).is_ok_and(|tally| tally.is_clean()));
        // `git commit -F` opens no editor and commits all of it.
        assert!(scan(&shown, false).is_ok_and(|tally| tally.hits_total == 1));
        // Not git's own line, so git keeps what follows.
        refused(
            message(&format!("fix: it\nsee {cut} below\nkey = {}\n", token())),
            "Nothing was committed",
            "commit message:3",
        );
        assert!(hook(root, COMMIT_MSG, &["missing"], "").is_err());
        assert!(hook(root, COMMIT_MSG, &[], "").is_err());
    }

    #[test]
    fn a_push_is_scanned_for_what_the_remote_does_not_have() {
        let repo = git_repo();
        let root = repo.path();
        let zero = "0".repeat(40);
        let clean = commit(root, "a.txt", "clean\n");
        let leaked = commit(root, "b.txt", &format!("key = {}\n", token()));
        let after = commit(root, "b.txt", "gone\n");
        let push = |lines: &str| hook(root, PRE_PUSH, &["origin", "url"], lines);
        let line =
            |local: &str, remote: &str| format!("refs/heads/x {local} refs/heads/x {remote}\n");

        assert!(push("").is_ok());
        assert!(push(&line(&clean, &zero)).is_ok());
        assert!(push(&format!("(delete) {zero} refs/heads/x {leaked}\n")).is_ok());
        let known = push(&line(&after, &leaked));
        assert!(known.is_ok(), "the remote has the commit with the token");
        // A remote tip this repository has never seen does not stop the scan.
        for remote in [&zero, &clean, &"1".repeat(40)] {
            refused(push(&line(&after, remote)), "Nothing was pushed", "b.txt:1");
        }
        // A clean ref does not hide the next one.
        let both = format!("{}{}", line(&clean, &zero), line(&after, &zero));
        refused(push(&both), "Nothing was pushed", "b.txt:1");
        // An annotated tag is named by its ref, not by its object id.
        std::fs::write(root.join("TAG"), token()).unwrap();
        git_in(root, &["tag", "-a", "v1", "-F", "TAG", &clean]);
        let tag = git_stdout(root, &["rev-parse", "v1"]);
        let tagged = format!("refs/tags/v1 {} refs/tags/v1 {zero}\n", tag.trim());
        refused(push(&tagged), "Nothing was pushed", "tag:v1:1");

        assert!(push("refs/heads/x abc\n").is_err());
        assert!(hook(root, PRE_PUSH, &[], &line(&clean, &zero)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn an_override_in_the_app_reaches_the_hooks_and_nothing_else_does() {
        use crate::engine::git_writer::{GitWriter, SecretPolicy};
        use std::os::unix::fs::PermissionsExt as _;
        let repo = git_repo();
        let root = repo.path();
        let own = root.join(".git/hooks/pre-commit");
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(&own, format!("#!/bin/sh\n[ \"${SKIP_SCAN_ENV}\" = 1 ]\n")).unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git_in(root, &["add", "a.txt"]);

        let commit = |policy| {
            GitWriter::commit_with_policy(root.to_str().unwrap(), "m", false, policy, false)
        };
        assert!(commit(SecretPolicy::Enforce).is_err());
        commit(SecretPolicy::HumanOverride(Default::default())).unwrap();
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        git_in(root, &["add", "a.txt"]);
        assert!(
            commit(SecretPolicy::Enforce).is_err(),
            "it ends with the call"
        );
    }

    #[test]
    fn an_unknown_mode_and_an_unapproved_repository_are_refused() {
        let repo = git_repo();
        assert!(hook(repo.path(), "git-post-commit", &[], "").is_err());
        let folder = tempfile::tempdir().unwrap();
        assert!(hook(folder.path(), PRE_COMMIT, &[], "").is_err());
    }
}
