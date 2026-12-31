// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The agent-output review gate (`docs/AGENT_OUTPUT_REVIEW.md`).
//!
//! An agent attempt works on its own `gitpulse/<task>-<id>` branch. With the
//! gate on for a repository, a guarded Git action that would land an attempt's
//! commits on another branch — `git merge` in every form (fast-forward,
//! `--squash`, `--no-ff`) or `git cherry-pick` — is refused unless a person
//! recorded a `change_review` approving exactly the commit range being landed,
//! or an explicit `merge_unreviewed` override for it. The record lives in the
//! workbench store beside the run it reviews.
//!
//! It runs inside [`super::guard_command`], before the harness is asked, so the
//! panels, the attempt's **Merge** button and the GitPulse terminal are fenced
//! alike. A `git merge` typed into some other terminal is not; the record still
//! shows which ranges were landed without one.

use crate::ipc_error::CommandError;
use std::path::Path;

use serde_json::{json, Value};

use crate::engine::git_cli;

/// The branch prefix GitPulse gives a new attempt worktree
/// (`workbench::agent_worktree`).
pub(crate) const ATTEMPT_BRANCH_PREFIX: &str = "gitpulse/";

/// Upper bound on the attempt branches one gate decision considers. A
/// repository with more is refused rather than judged on a prefix of them.
const MAX_ATTEMPT_BRANCHES: usize = 512;

/// The revisions a guarded command would land on the current branch, or
/// `None` when it lands nothing (a different verb, or `--abort`/`--continue`,
/// which resume or drop an operation the gate already judged when it began).
pub(crate) fn landed_revisions(argv: &[&str]) -> Option<Vec<String>> {
    let (verb, rest) = match argv {
        ["git", verb, rest @ ..] => (*verb, rest),
        _ => return None,
    };
    // Options that consume the next argument, per verb.
    let valued: &[&str] = match verb {
        "merge" => &[
            "-m",
            "-F",
            "--file",
            "-s",
            "--strategy",
            "-X",
            "--strategy-option",
            "--into-name",
            "--cleanup",
        ],
        "cherry-pick" => &[
            "-m",
            "--mainline",
            "-s",
            "--strategy",
            "-X",
            "--strategy-option",
            "--cleanup",
        ],
        _ => return None,
    };
    let mut revisions = Vec::new();
    let mut args = rest.iter();
    let mut options_done = false;
    while let Some(arg) = args.next() {
        if !options_done {
            if matches!(*arg, "--abort" | "--continue" | "--quit" | "--skip") {
                return None;
            }
            if *arg == "--" {
                options_done = true;
                continue;
            }
            if valued.contains(arg) {
                args.next();
                continue;
            }
            if arg.starts_with('-') {
                continue;
            }
        }
        revisions.push((*arg).to_string());
    }
    (!revisions.is_empty()).then_some(revisions)
}

/// One attempt branch a guarded command would land commits from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Landed {
    /// Short branch name, `gitpulse/<task>-<id>`.
    pub branch: String,
    /// The branch tip now.
    pub tip: String,
}

/// The attempt branches whose commits `revisions` would land in `repo`.
///
/// A revision counts when it names an attempt branch, or resolves to a commit
/// an attempt branch contains that the current `HEAD` does not — so landing an
/// attempt's commit by its id, or by a range ending in it, is caught as well as
/// landing it by name. Every lookup that fails is an error: a gate that could
/// not tell must not answer "no attempt involved".
pub(crate) fn attempts_landed(
    repo: &Path,
    revisions: &[String],
) -> Result<Vec<Landed>, CommandError> {
    let listing = git_cli::git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            &format!("refs/heads/{ATTEMPT_BRANCH_PREFIX}"),
        ],
    )?;
    let attempts: Vec<Landed> = listing
        .lines()
        .filter_map(|line| line.split_once(' '))
        .map(|(branch, tip)| Landed {
            branch: branch.to_string(),
            tip: tip.to_string(),
        })
        .collect();
    if attempts.is_empty() {
        return Ok(Vec::new());
    }
    if attempts.len() > MAX_ATTEMPT_BRANCHES {
        return Err(format!(
            "this repository has {} attempt branches, more than the {MAX_ATTEMPT_BRANCHES} \
             the review gate judges",
            attempts.len()
        )
        .into());
    }
    let mut landed: Vec<Landed> = Vec::new();
    for revision in revisions {
        // `a..b` and `a...b` land what `b` reaches; a cherry-pick of `^x`
        // excludes rather than lands.
        let end = revision
            .rsplit_once("...")
            .or_else(|| revision.rsplit_once(".."))
            .map_or(revision.as_str(), |(_, end)| end);
        if end.is_empty() || end.starts_with('^') {
            continue;
        }
        let named = end.trim_prefix("refs/heads/");
        if let Some(attempt) = attempts.iter().find(|a| a.branch == named) {
            push_unique(&mut landed, attempt);
            continue;
        }
        let commit = git_cli::git_text(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{end}^{{commit}}"),
            ],
        )
        .map_err(|e| e.wrap(|e| format!("could not resolve {end}: {e}")))?;
        let commit = commit.trim();
        if contains(repo, "HEAD", commit)? {
            continue;
        }
        let tips: Vec<&str> = attempts.iter().map(|a| a.tip.as_str()).collect();
        for (attempt, holds) in attempts.iter().zip(tips_containing(repo, commit, &tips)?) {
            if holds {
                push_unique(&mut landed, attempt);
            }
        }
    }
    Ok(landed)
}

fn push_unique(landed: &mut Vec<Landed>, attempt: &Landed) {
    if !landed.iter().any(|known| known.branch == attempt.branch) {
        landed.push(attempt.clone());
    }
}

#[cfg(test)]
fn contains_check_counts(
) -> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, usize>> {
    static COUNTS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, usize>>,
    > = std::sync::OnceLock::new();
    COUNTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(test)]
pub(crate) fn contains_checks_in(repo: &Path) -> usize {
    let key = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
    contains_check_counts()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .copied()
        .unwrap_or(0)
}

/// For each of `tips`, in order, whether it contains `commit`: the answers
/// [`contains`] gives one pair at a time, at one `git` spawn at most for the
/// whole list instead of one per tip.
///
/// Each pair is first asked in process ([`gix_pool::is_ancestor`], no
/// spawn). The tips it cannot answer (altered history, a walk past its
/// bound) are asked together in one
/// `git rev-list --ancestry-path ^<commit> <tip>...`, which lists exactly
/// the commits that descend from `commit` and are reachable from some tip.
/// So, for a tip `T` and the commit `C`:
///
/// - `T == C`: `^C` excludes `T`, so it is not listed; it contains itself,
///   which is what `merge-base --is-ancestor C C` answers. Checked by id.
/// - `C` a strict ancestor of `T`: `T` is reachable from itself, not from
///   `C` (a commit cannot reach a descendant), and lies on a path from `C`,
///   so it is listed.
/// - `T` an ancestor of `C`, or unrelated: `T` is either excluded by `^C`
///   or descends from no `C`, so it is not listed.
///
/// That is per-pair equivalence when tips and `commit` are full lower-case
/// object ids of one length, which is what the attempt listing and
/// `rev-parse` give; a tip that is not one (a ref name, an abbreviation, an
/// upper-case spelling) is asked per pair. A
/// tip that names a missing object fails the batch, never answers "no": the
/// batch then falls back to `merge-base --is-ancestor` per tip, so each pair errs or
/// answers exactly as it did before. A cut or failed listing is an error of
/// [`git_cli::git_text`], so a partial listing is never read as complete.
///
/// [`gix_pool::is_ancestor`]: crate::engine::gix_pool::is_ancestor
pub(crate) fn tips_containing(
    repo: &Path,
    commit: &str,
    tips: &[&str],
) -> Result<Vec<bool>, CommandError> {
    // Lower case, as git prints them: the listing is matched by string.
    let full_id = |rev: &str| {
        matches!(rev.len(), 40 | 64)
            && rev.len() == commit.len()
            && rev.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    let mut answers: Vec<Option<bool>> = Vec::with_capacity(tips.len());
    for tip in tips {
        answers.push(if full_id(tip) && full_id(commit) {
            crate::engine::gix_pool::is_ancestor(repo, commit, tip)?
        } else {
            Some(contains(repo, tip, commit)?)
        });
    }
    let unanswered: Vec<&str> = tips
        .iter()
        .zip(&answers)
        .filter(|(_, answer)| answer.is_none())
        .map(|(tip, _)| *tip)
        .collect();
    if unanswered.is_empty() {
        return Ok(answers.into_iter().map(|a| a.unwrap_or(false)).collect());
    }
    let listed = descendants_listed(repo, commit, &unanswered).ok();
    tips.iter()
        .zip(answers)
        .map(|(tip, answer)| match (answer, &listed) {
            (Some(answer), _) => Ok(answer),
            (None, Some(listed)) => Ok(*tip == commit || listed.contains(*tip)),
            // The in-process walk already declined this pair.
            (None, None) => contains_by_git(repo, tip, commit),
        })
        .collect()
}

/// The commits `git rev-list --ancestry-path ^<commit> <tips>...` lists.
fn descendants_listed(
    repo: &Path,
    commit: &str,
    tips: &[&str],
) -> Result<std::collections::HashSet<String>, CommandError> {
    #[cfg(test)]
    {
        let key = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        *contains_check_counts()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
            .or_insert(0) += 1;
    }
    let exclude = format!("^{commit}");
    let mut args = vec!["rev-list", "--ancestry-path", exclude.as_str()];
    args.extend(tips.iter().copied());
    // Every argument before `--` is a revision, never a path.
    args.push("--");
    let listing = git_cli::git_text(repo, &args)?;
    Ok(listing
        .lines()
        .map(|line| line.trim().to_string())
        .collect())
}

/// Whether `tip` contains `commit`. Git answers 0 for yes and 1 for no; any
/// other outcome is an error, not a no.
pub(crate) fn contains(repo: &Path, tip: &str, commit: &str) -> Result<bool, CommandError> {
    #[cfg(test)]
    {
        let key = repo.canonicalize().unwrap_or_else(|_| repo.to_path_buf());
        *contains_check_counts()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
            .or_insert(0) += 1;
    }
    if let Some(result) = crate::engine::gix_pool::is_ancestor(repo, commit, tip)? {
        return Ok(result);
    }
    contains_by_git(repo, tip, commit)
}

/// [`contains`] asked of `git merge-base --is-ancestor`, without the
/// in-process attempt first.
fn contains_by_git(repo: &Path, tip: &str, commit: &str) -> Result<bool, CommandError> {
    let run = git_cli::git_captured(repo, &["merge-base", "--is-ancestor", commit, tip])?;
    match (run.cancelled, run.status_code) {
        (false, 0) => Ok(true),
        (false, 1) => Ok(false),
        (_, code) => Err(format!(
            "could not tell whether {tip} contains {commit} (git exited {code}): {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
    }
}

/// The rules a review-gate refusal is reported under.
pub(crate) const RULE_UNREVIEWED: &str = "review.unreviewed";
pub(crate) const RULE_STALE: &str = "review.stale";
pub(crate) const RULE_REFUSED: &str = "review.refused";
pub(crate) const RULE_UNAVAILABLE: &str = "review.unavailable";

/// The review gate: `Ok` when the command lands no agent attempt, the gate is
/// off for this repository, or every attempt landed has a decision that
/// permits landing exactly its current tip.
///
/// A refusal is GitPulse's own (`checked: false` — the harness is not asked),
/// returned as a verdict so [`super::guard_command`] records it in the ledger
/// like every other gate decision.
pub(crate) fn gate(repo_path: &str, argv: &[&str]) -> Result<(), Box<super::PolicyVerdict>> {
    let Some(revisions) = landed_revisions(argv) else {
        return Ok(());
    };
    let repo = Path::new(repo_path);
    let target = super::render_command(argv);
    let refuse = |rule: &str, reason: String| refusal(rule, &target, reason);
    let enabled = common_dir(repo)
        .and_then(|dir| crate::tool_config::review_gate_enabled(&dir).map_err(CommandError::from));
    if matches!(enabled, Ok(false)) {
        return Ok(());
    }
    let landed = match attempts_landed(repo, &revisions) {
        Ok(landed) => landed,
        // A revision that cannot be resolved lands nothing Git will accept;
        // whether it is an attempt is only the gate's business when it is on.
        Err(_) if enabled.is_err() => return Ok(()),
        Err(error) => {
            return Err(refuse(
                RULE_UNAVAILABLE,
                format!(
                    "could not tell whether this lands an agent attempt's commits: {error}",
                    error = error.message()
                ),
            ))
        }
    };
    if landed.is_empty() {
        return Ok(());
    }
    if let Err(error) = enabled {
        return Err(refuse(
            RULE_UNAVAILABLE,
            format!("this lands an agent attempt, and whether the review gate is on could not be read: {error}", error = error.message()),
        ));
    }
    let state = crate::workbench::review::store();
    for attempt in landed {
        check_attempt(&state, &target, &attempt.branch, &attempt.tip)?;
    }
    Ok(())
}

/// The review gate for a pull request merge: `Ok` when the pull request's head
/// branch is not an agent attempt, the gate is off for this repository, or the
/// attempt has a decision that permits landing exactly `tip`.
///
/// [`gate`] reads only `git` command lines, and `gh pr merge` lands an
/// attempt's commits on the remote without one, so the forge merge path asks
/// here with the head branch its preflight already read. An attempt is known
/// by its branch name, as everywhere else: one pushed under another name is
/// not seen. A head branch that could not be read is refused while the gate
/// is on, because it may be one.
pub(crate) fn gate_pr_head(
    repo_path: &str,
    target: &str,
    head_ref: &str,
    tip: &str,
) -> Result<(), Box<super::PolicyVerdict>> {
    let branch = head_ref.strip_prefix("refs/heads/").unwrap_or(head_ref);
    if !branch.is_empty() && !branch.starts_with(ATTEMPT_BRANCH_PREFIX) {
        return Ok(());
    }
    let enabled = common_dir(Path::new(repo_path))
        .and_then(|dir| crate::tool_config::review_gate_enabled(&dir).map_err(CommandError::from));
    match enabled {
        Ok(false) => return Ok(()),
        Ok(true) => {}
        Err(error) => {
            return Err(refusal(
                RULE_UNAVAILABLE,
                target,
                format!(
                    "this may land an agent attempt, and whether the review gate is on could not be read: {error}",
                    error = error.message()
                ),
            ))
        }
    }
    if branch.is_empty() {
        return Err(refusal(
            RULE_UNAVAILABLE,
            target,
            "the pull request's head branch could not be read, so whether this lands an agent \
             attempt is unknown."
                .to_string(),
        ));
    }
    let state = crate::workbench::review::store();
    check_attempt(&state, target, branch, tip)
}

/// Whether the attempt on `branch` has a decision that permits landing `tip`.
fn check_attempt(
    state: &crate::workbench::WorkbenchState,
    target: &str,
    branch: &str,
    tip: &str,
) -> Result<(), Box<super::PolicyVerdict>> {
    let refuse = |rule: &str, reason: String| refusal(rule, target, reason);
    let short = &tip[..tip.len().min(12)];
    let run = crate::workbench::review::attempt_run(state, branch).map_err(|e| {
        refuse(
            RULE_UNAVAILABLE,
            format!("could not read the task run for {branch}: {}", e.message),
        )
    })?;
    let Some(run) = run else {
        return Err(refuse(
            RULE_UNREVIEWED,
            format!(
                "{branch} is an agent attempt branch with no task run recorded, so there is nothing a \
                 review could be attached to. Turn the review gate off for this repository to land it."
            ),
        ));
    };
    if !crate::workbench::review::ended(&run) {
        return Err(refuse(
            RULE_UNREVIEWED,
            format!(
                "the attempt on {branch} is still {}; its commits can be reviewed once it has ended.",
                run["state"].as_str().unwrap_or("active")
            ),
        ));
    }
    let run_id = run["id"].as_str().unwrap_or_default();
    let review = crate::workbench::review::review_of(state, run_id, tip).map_err(|e| {
        refuse(
            RULE_UNAVAILABLE,
            format!("could not read the reviews of {branch}: {}", e.message),
        )
    })?;
    use crate::workbench::review::ReviewStatus;
    let with_note = |note: Option<String>| note.map(|n| format!(" Note: {n}")).unwrap_or_default();
    match review {
        ReviewStatus::Approved { .. } | ReviewStatus::Overridden { .. } => Ok(()),
        ReviewStatus::Unreviewed => Err(refuse(
            RULE_UNREVIEWED,
            format!(
                "nobody has reviewed {branch}@{short}. Review the attempt's changes from its task \
                 (approve, request changes or deny), or record a merge without review there, saying why."
            ),
        )),
        ReviewStatus::Stale { reviewed_head } => Err(refuse(
            RULE_STALE,
            format!(
                "{branch} was approved at {}, and has moved to {short} since. Review the new commits.",
                &reviewed_head[..reviewed_head.len().min(12)]
            ),
        )),
        ReviewStatus::ChangesRequested { note } => Err(refuse(
            RULE_REFUSED,
            format!(
                "changes were requested on {branch}@{short}.{}",
                with_note(note)
            ),
        )),
        ReviewStatus::Denied { note } => Err(refuse(
            RULE_REFUSED,
            format!("{branch}@{short} was denied in review.{}", with_note(note)),
        )),
    }
}

fn refusal(rule: &str, target: &str, reason: String) -> Box<super::PolicyVerdict> {
    Box::new(super::PolicyVerdict {
        status: super::PolicyStatus::Blocked,
        checked: false,
        target: target.to_string(),
        rule: rule.to_string(),
        severity: "hard".to_string(),
        reason,
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail: "GitPulse's agent-output review gate refused before asking the harness."
            .to_string(),
        detail_code: "review_gate".to_string(),
        ticket_id: String::new(),
        key_id: String::new(),
    })
}

/// The key the review gate setting is stored under: the repository's
/// canonical common Git directory, shared by every linked worktree.
pub(crate) fn common_dir(repo: &Path) -> Result<String, CommandError> {
    let dir = git_cli::resolve_git_common_dir(repo)?;
    let dir = dir.canonicalize().unwrap_or(dir);
    Ok(dir.to_string_lossy().into_owned())
}

/// The JSON a `change_review` decision binds, built from the repository as it
/// is now: the base the attempt started from and the tip being landed.
pub(crate) fn review_payload(
    repo: &Path,
    repository_id: &str,
    branch: &str,
    base_oid: &str,
    head_oid: &str,
) -> Result<Value, CommandError> {
    let range = format!("{base_oid}..{head_oid}");
    let names = git_cli::git_text(repo, &["diff", "--name-only", "-z", &range])?;
    let files_changed = names.split('\0').filter(|name| !name.is_empty()).count();
    let diff = git_cli::git(
        repo,
        &["diff", "--binary", "--no-color", "--no-ext-diff", &range],
    )?;
    Ok(json!({
        "repository_id": repository_id,
        "base_oid": base_oid,
        "head_oid": head_oid,
        "branch": branch,
        "files_changed": files_changed,
        "diff_digest": crate::tool_install::release::bytes_sha256_hex(&diff)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;

    #[test]
    fn only_verbs_that_land_commits_are_read_and_resuming_one_lands_nothing_new() {
        let argv = |a: &[&'static str]| landed_revisions(a);
        assert_eq!(
            argv(&["git", "merge", "--no-edit", "gitpulse/x-1"]),
            Some(vec!["gitpulse/x-1".to_string()])
        );
        assert_eq!(
            argv(&["git", "merge", "--squash", "-m", "msg", "-s", "ort", "b"]),
            Some(vec!["b".to_string()])
        );
        assert_eq!(
            argv(&["git", "cherry-pick", "--no-edit", "a1", "b2"]),
            Some(vec!["a1".to_string(), "b2".to_string()])
        );
        assert_eq!(
            argv(&["git", "cherry-pick", "-m", "1", "c3"]),
            Some(vec!["c3".to_string()])
        );
        assert_eq!(argv(&["git", "merge", "--abort"]), None);
        assert_eq!(argv(&["git", "cherry-pick", "--continue"]), None);
        assert_eq!(argv(&["git", "commit", "-m", "x"]), None);
        assert_eq!(argv(&["git", "merge"]), None);
        assert_eq!(argv(&["gh", "pr", "merge", "1"]), None);
    }

    fn repo_with_attempt() -> (tempfile::TempDir, String) {
        let dir = crate::test_support::git_repo();
        std::fs::write(dir.path().join("a.txt"), "a").unwrap();
        git_in(dir.path(), &["add", "a.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "base"]);
        git_in(dir.path(), &["switch", "-q", "-c", "gitpulse/fix-1234abcd"]);
        std::fs::write(dir.path().join("b.txt"), "b").unwrap();
        git_in(dir.path(), &["add", "b.txt"]);
        git_in(dir.path(), &["commit", "-q", "-m", "agent"]);
        let tip = git_cli::git_text(dir.path(), &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(dir.path(), &["switch", "-q", "main"]);
        (dir, tip)
    }

    /// Landing an attempt by name, by commit id, or by a range ending in it is
    /// one landing; a branch the attempt never touched is none.
    #[test]
    fn an_attempt_is_found_by_name_by_commit_and_by_range() {
        let (dir, tip) = repo_with_attempt();
        let expect = vec![Landed {
            branch: "gitpulse/fix-1234abcd".to_string(),
            tip: tip.clone(),
        }];
        for revision in [
            "gitpulse/fix-1234abcd".to_string(),
            "refs/heads/gitpulse/fix-1234abcd".to_string(),
            tip.clone(),
            format!("main..{tip}"),
        ] {
            assert_eq!(
                attempts_landed(dir.path(), std::slice::from_ref(&revision)).unwrap(),
                expect,
                "{revision}"
            );
        }
        git_in(dir.path(), &["switch", "-q", "-c", "feature"]);
        git_in(dir.path(), &["switch", "-q", "main"]);
        assert!(attempts_landed(dir.path(), &["feature".to_string()])
            .unwrap()
            .is_empty());
        assert!(
            attempts_landed(dir.path(), &["no-such-branch".to_string()]).is_err(),
            "a revision the gate cannot resolve is not 'no attempt involved'"
        );
    }

    /// The one-listing answer must be the per-pair `merge-base --is-ancestor`
    /// answer for every (commit, tip) in a history with branches, a merge,
    /// an unrelated root, a tip behind the commit and a tip equal to it — and
    /// a tip whose object does not exist must be an error, never a "no".
    #[test]
    fn tips_containing_matches_merge_base_per_pair() {
        let dir = crate::test_support::git_repo();
        let path = dir.path();
        let commit = |name: &str| {
            std::fs::write(path.join(name), name).unwrap();
            git_in(path, &["add", name]);
            git_in(path, &["commit", "-q", "-m", name]);
        };
        commit("base");
        commit("main1");
        git_in(path, &["switch", "-q", "-c", "gitpulse/a-1"]);
        commit("a1");
        commit("a2");
        git_in(path, &["switch", "-q", "-c", "gitpulse/b-2", "main"]);
        commit("b1");
        git_in(path, &["merge", "-q", "--no-edit", "gitpulse/a-1"]);
        commit("b2");
        git_in(path, &["switch", "-q", "-c", "gitpulse/old-3", "main~1"]);
        git_in(path, &["switch", "-q", "--orphan", "gitpulse/root-4"]);
        commit("orphan");
        git_in(path, &["switch", "-q", "main"]);
        commit("main2");

        let text = |args: &[&str]| git_cli::git_text(path, args).unwrap();
        let tips: Vec<String> = text(&["for-each-ref", "--format=%(objectname)", "refs/heads"])
            .lines()
            .map(str::to_string)
            .collect();
        let tips: Vec<&str> = tips.iter().map(String::as_str).collect();
        let all = text(&["rev-list", "--all"]);
        let commits: Vec<&str> = all.lines().collect();
        assert!(
            commits.len() >= 9 && tips.len() == 5,
            "{commits:?} {tips:?}"
        );

        let mut seen = (0, 0);
        for c in &commits {
            let per_pair: Vec<bool> = tips
                .iter()
                .map(|tip| contains_by_git(path, tip, c).unwrap())
                .collect();
            // Refusing the in-process walk and every `merge-base` spawn
            // leaves the one listing as the only way to answer.
            let batched =
                crate::engine::process::with_forced_spawn_failure_of("merge-base", || {
                    tips_containing(path, c, &tips)
                })
                .unwrap_or_else(|e| panic!("{c}: {}", e.message()));
            assert_eq!(batched, per_pair, "commit {c}");
            // And the in-process path agrees as well.
            assert_eq!(tips_containing(path, c, &tips).unwrap(), per_pair, "{c}");
            seen.0 += per_pair.iter().filter(|b| **b).count();
            seen.1 += per_pair.iter().filter(|b| !**b).count();
        }
        assert!(seen.0 > 0 && seen.1 > 0, "both answers exercised: {seen:?}");

        let missing = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(missing.len(), commits[0].len());
        let with_missing = [tips[0], missing];
        let answer = tips_containing(path, commits[0], &with_missing);
        assert!(answer.is_err(), "a missing tip is not 'no': {answer:?}");
    }

    #[test]
    fn the_payload_binds_the_exact_range() {
        let (dir, tip) = repo_with_attempt();
        let base = git_cli::git_text(dir.path(), &["rev-parse", "main"])
            .unwrap()
            .trim()
            .to_string();
        let payload =
            review_payload(dir.path(), "local:x", "gitpulse/fix-1234abcd", &base, &tip).unwrap();
        assert_eq!(payload["files_changed"], 1);
        assert_eq!(payload["head_oid"], tip.as_str());
        assert_eq!(payload["diff_digest"].as_str().unwrap().len(), 64);
    }

    /// A pull request merge is judged by its head branch: only an attempt
    /// branch is the gate's business, and only while the gate is on.
    #[test]
    fn a_pull_request_head_is_gated_only_when_it_is_an_attempt_and_the_gate_is_on() {
        let config_lock = crate::test_support::env::env_serial();
        let config = tempfile::tempdir().unwrap();
        let _env = crate::test_support::env::bind_env(&config_lock)
            .set(
                crate::tool_config::TOOL_CONFIG_ENV,
                config.path().join("tools.json"),
            )
            .invalidating(crate::tool_config::invalidate_cache);
        let (dir, tip) = repo_with_attempt();
        let profile = dir.path().join("profile.sqlite");
        let _profile = crate::workbench::review::use_test_profile(&profile);
        let repo = dir.path().to_str().unwrap();
        let target = "gh pr merge 1";
        let attempt = "gitpulse/fix-1234abcd";
        let key = common_dir(dir.path()).unwrap();

        // Gate off: nothing is refused, whatever the head branch is.
        crate::tool_config::set_review_gate(Some(&key), Some(false)).unwrap();
        assert!(gate_pr_head(repo, target, attempt, &tip).is_ok());
        assert!(gate_pr_head(repo, target, "", &tip).is_ok());

        crate::tool_config::set_review_gate(Some(&key), Some(true)).unwrap();
        // Another branch is never an attempt.
        assert!(gate_pr_head(repo, target, "feature/non-attempt", &tip).is_ok());
        // An attempt with no task run has nothing a review could be attached to.
        let refused = gate_pr_head(repo, target, attempt, &tip)
            .expect_err("an attempt branch with no run must be refused");
        assert_eq!(refused.rule, RULE_UNREVIEWED);
        assert_eq!(refused.target, target);
        assert_eq!(
            gate_pr_head(repo, target, &format!("refs/heads/{attempt}"), &tip)
                .unwrap_err()
                .rule,
            RULE_UNREVIEWED
        );
        // A head branch nobody could read may be an attempt.
        assert_eq!(
            gate_pr_head(repo, target, "", &tip).unwrap_err().rule,
            RULE_UNAVAILABLE
        );
    }
}
