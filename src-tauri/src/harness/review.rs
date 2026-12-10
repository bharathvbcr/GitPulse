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
use std::collections::HashSet;
use std::path::Path;

use serde_json::{json, Value};

use crate::engine::git_cli;

/// The branch prefix GitPulse gives a new attempt worktree
/// (`workbench::agent_worktree`).
pub(crate) const ATTEMPT_BRANCH_PREFIX: &str = "gitpulse/";

/// Upper bound on the attempt branches one gate decision considers. A
/// repository with more is refused rather than judged on a prefix of them.
const MAX_ATTEMPT_BRANCHES: usize = 512;

/// Maximum number of `--contains=<sha>` flags passed to one `git for-each-ref`
/// call, keeping command lines safely below Windows' `CreateProcess` limit.
const CONTAINS_BATCH_SIZE: usize = 128;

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
    let ref_prefix = format!("refs/heads/{ATTEMPT_BRANCH_PREFIX}");
    let listing = git_cli::git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short) %(objectname)",
            &ref_prefix,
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
    let mut unlanded_commits: Vec<String> = Vec::new();
    let mut seen_commits: HashSet<String> = HashSet::new();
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
        let commit = commit.trim().to_string();
        if contains(repo, "HEAD", &commit)? {
            continue;
        }
        if seen_commits.insert(commit.clone()) {
            unlanded_commits.push(commit);
        }
    }
    for chunk in unlanded_commits.chunks(CONTAINS_BATCH_SIZE) {
        let contains_flags: Vec<String> = chunk
            .iter()
            .map(|sha| format!("--contains={sha}"))
            .collect();
        let mut args: Vec<&str> = Vec::with_capacity(contains_flags.len() + 3);
        args.push("for-each-ref");
        args.push("--format=%(refname:short) %(objectname)");
        args.extend(contains_flags.iter().map(String::as_str));
        args.push(&ref_prefix);
        let matches = git_cli::git_text(repo, &args)?;
        for line in matches.lines() {
            if let Some((branch, tip)) = line.split_once(' ') {
                push_unique(
                    &mut landed,
                    &Landed {
                        branch: branch.to_string(),
                        tip: tip.to_string(),
                    },
                );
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

/// Whether `tip` contains `commit`. Git answers 0 for yes and 1 for no; any
/// other outcome is an error, not a no.
pub(crate) fn contains(repo: &Path, tip: &str, commit: &str) -> Result<bool, CommandError> {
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
        let short = &attempt.tip[..attempt.tip.len().min(12)];
        let run = crate::workbench::review::attempt_run(&state, &attempt.branch).map_err(|e| {
            refuse(
                RULE_UNAVAILABLE,
                format!(
                    "could not read the task run for {}: {}",
                    attempt.branch, e.message
                ),
            )
        })?;
        let Some(run) = run else {
            return Err(refuse(
                RULE_UNREVIEWED,
                format!(
                    "{} is an agent attempt branch with no task run recorded, so there is nothing a \
                     review could be attached to. Turn the review gate off for this repository to land it.",
                    attempt.branch
                ),
            ));
        };
        if !crate::workbench::review::ended(&run) {
            return Err(refuse(
                RULE_UNREVIEWED,
                format!(
                    "the attempt on {} is still {}; its commits can be reviewed once it has ended.",
                    attempt.branch,
                    run["state"].as_str().unwrap_or("active")
                ),
            ));
        }
        let run_id = run["id"].as_str().unwrap_or_default();
        let review =
            crate::workbench::review::review_of(&state, run_id, &attempt.tip).map_err(|e| {
                refuse(
                    RULE_UNAVAILABLE,
                    format!(
                        "could not read the reviews of {}: {}",
                        attempt.branch, e.message
                    ),
                )
            })?;
        use crate::workbench::review::ReviewStatus;
        let with_note =
            |note: Option<String>| note.map(|n| format!(" Note: {n}")).unwrap_or_default();
        match review {
            ReviewStatus::Approved { .. } | ReviewStatus::Overridden { .. } => {}
            ReviewStatus::Unreviewed => {
                return Err(refuse(
                    RULE_UNREVIEWED,
                    format!(
                        "nobody has reviewed {}@{short}. Review the attempt's changes from its task \
                         (approve, request changes or deny), or record a merge without review there, saying why.",
                        attempt.branch
                    ),
                ))
            }
            ReviewStatus::Stale { reviewed_head } => {
                return Err(refuse(
                    RULE_STALE,
                    format!(
                        "{} was approved at {}, and has moved to {short} since. Review the new commits.",
                        attempt.branch,
                        &reviewed_head[..reviewed_head.len().min(12)]
                    ),
                ))
            }
            ReviewStatus::ChangesRequested { note } => {
                return Err(refuse(
                    RULE_REFUSED,
                    format!("changes were requested on {}@{short}.{}", attempt.branch, with_note(note)),
                ))
            }
            ReviewStatus::Denied { note } => {
                return Err(refuse(
                    RULE_REFUSED,
                    format!("{}@{short} was denied in review.{}", attempt.branch, with_note(note)),
                ))
            }
        }
    }
    Ok(())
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

    #[test]
    fn batched_ancestry_handles_multi_commit_shared_ancestors_merges_and_invalid_revisions() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        git_in(repo, &["add", "base.txt"]);
        git_in(repo, &["commit", "-q", "-m", "base"]);

        // Create a shared unlanded commit that two attempt branches both build on.
        git_in(repo, &["switch", "-q", "-c", "gitpulse/shared-a"]);
        std::fs::write(repo.join("shared.txt"), "shared\n").unwrap();
        git_in(repo, &["add", "shared.txt"]);
        git_in(repo, &["commit", "-q", "-m", "shared"]);
        let shared = git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Branch gitpulse/shared-b from the shared commit.
        git_in(repo, &["switch", "-q", "-c", "gitpulse/shared-b"]);
        std::fs::write(repo.join("b.txt"), "b\n").unwrap();
        git_in(repo, &["add", "b.txt"]);
        git_in(repo, &["commit", "-q", "-m", "b"]);
        let tip_b = git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Advance gitpulse/shared-a with its own commit.
        git_in(repo, &["switch", "-q", "gitpulse/shared-a"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git_in(repo, &["add", "a.txt"]);
        git_in(repo, &["commit", "-q", "-m", "a"]);
        let tip_a = git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create a third attempt branch with a merge commit (unlanded).
        git_in(repo, &["switch", "-q", "main"]);
        git_in(repo, &["switch", "-q", "-c", "side-feature"]);
        std::fs::write(repo.join("side.txt"), "side\n").unwrap();
        git_in(repo, &["add", "side.txt"]);
        git_in(repo, &["commit", "-q", "-m", "side"]);

        git_in(repo, &["switch", "-q", "main"]);
        git_in(repo, &["switch", "-q", "-c", "gitpulse/merged-c"]);
        std::fs::write(repo.join("c.txt"), "c\n").unwrap();
        git_in(repo, &["add", "c.txt"]);
        git_in(repo, &["commit", "-q", "-m", "c"]);
        git_in(
            repo,
            &["merge", "-q", "--no-ff", "-m", "merge side", "side-feature"],
        );
        let tip_c = git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create an attempt branch whose commit is already merged into main.
        git_in(repo, &["switch", "-q", "main"]);
        git_in(repo, &["switch", "-q", "-c", "gitpulse/already-landed"]);
        std::fs::write(repo.join("landed.txt"), "landed\n").unwrap();
        git_in(repo, &["add", "landed.txt"]);
        git_in(repo, &["commit", "-q", "-m", "landed"]);
        let already_landed_commit = git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        git_in(repo, &["switch", "-q", "main"]);
        git_in(
            repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "land it",
                "gitpulse/already-landed",
            ],
        );

        // 1. Shared ancestor commit matches both attempt branches in refname order.
        let shared_matches = attempts_landed(repo, std::slice::from_ref(&shared)).unwrap();
        assert_eq!(
            shared_matches,
            vec![
                Landed {
                    branch: "gitpulse/shared-a".to_string(),
                    tip: tip_a.clone(),
                },
                Landed {
                    branch: "gitpulse/shared-b".to_string(),
                    tip: tip_b.clone(),
                },
            ]
        );

        // 2. Multi-commit cherry-pick across distinct attempt branches (with a duplicate)
        //    returns the union of matching attempt branches without duplicates.
        let multi = attempts_landed(repo, &[tip_b.clone(), tip_c.clone(), tip_b.clone()]).unwrap();
        assert_eq!(
            multi,
            vec![
                Landed {
                    branch: "gitpulse/merged-c".to_string(),
                    tip: tip_c.clone(),
                },
                Landed {
                    branch: "gitpulse/shared-b".to_string(),
                    tip: tip_b.clone(),
                },
            ]
        );

        // 3. A commit already contained in HEAD does not trigger an attempt match.
        let landed_already =
            attempts_landed(repo, std::slice::from_ref(&already_landed_commit)).unwrap();
        assert!(landed_already.is_empty());

        // 4. An unlanded merge commit on an attempt branch triggers that branch.
        let merge_match = attempts_landed(repo, std::slice::from_ref(&tip_c)).unwrap();
        assert_eq!(
            merge_match,
            vec![Landed {
                branch: "gitpulse/merged-c".to_string(),
                tip: tip_c.clone(),
            }]
        );

        // 5. Invalid revision mixed with a valid unlanded commit still fails closed.
        let err = attempts_landed(repo, &[tip_a, "does-not-exist".to_string()]);
        assert!(err.is_err());
    }

    #[test]
    fn attempts_landed_batches_ancestry_checks_with_64_attempt_branches() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git_in(repo, &["add", "a.txt"]);
        git_in(repo, &["commit", "-q", "-m", "base"]);
        let base = git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let tree = git_cli::git_text(repo, &["rev-parse", "HEAD^{tree}"])
            .unwrap()
            .trim()
            .to_string();

        let mut updates = String::new();
        let mut commit_05 = String::new();
        let mut commit_42 = String::new();
        let mut commit_63 = String::new();
        for i in 0..64usize {
            let msg = format!("attempt {i}");
            let sha = git_cli::git_text(repo, &["commit-tree", &tree, "-p", &base, "-m", &msg])
                .unwrap()
                .trim()
                .to_string();
            updates.push_str(&format!("create refs/heads/gitpulse/branch-{i:02} {sha}\n"));
            match i {
                5 => commit_05 = sha,
                42 => commit_42 = sha,
                63 => commit_63 = sha,
                _ => {}
            }
        }
        let run =
            git_cli::git_captured_with_stdin(repo, &["update-ref", "--stdin"], updates.as_bytes())
                .unwrap();
        assert_eq!(run.status_code, 0);

        // Single unlanded commit: 1 for-each-ref + 1 rev-parse + 1 merge-base(HEAD) + 1 batched for-each-ref = 4 spawns.
        let before_single = crate::engine::process::spawn_log::spawns_in(repo).len();
        let single = attempts_landed(repo, std::slice::from_ref(&commit_42)).unwrap();
        let single_spawns =
            crate::engine::process::spawn_log::spawns_in(repo).len() - before_single;
        assert_eq!(
            single,
            vec![Landed {
                branch: "gitpulse/branch-42".to_string(),
                tip: commit_42.clone(),
            }]
        );
        assert!(
            single_spawns <= 4,
            "expected batched ancestry check to spawn at most 4 git processes, got {single_spawns}"
        );

        // Three unlanded commits: 1 for-each-ref + 3*(rev-parse + merge-base(HEAD)) + 1 batched for-each-ref = 8 spawns.
        let before_multi = crate::engine::process::spawn_log::spawns_in(repo).len();
        let multi = attempts_landed(
            repo,
            &[commit_63.clone(), commit_05.clone(), commit_42.clone()],
        )
        .unwrap();
        let multi_spawns = crate::engine::process::spawn_log::spawns_in(repo).len() - before_multi;
        assert_eq!(
            multi,
            vec![
                Landed {
                    branch: "gitpulse/branch-05".to_string(),
                    tip: commit_05,
                },
                Landed {
                    branch: "gitpulse/branch-42".to_string(),
                    tip: commit_42,
                },
                Landed {
                    branch: "gitpulse/branch-63".to_string(),
                    tip: commit_63,
                },
            ]
        );
        assert!(
            multi_spawns <= 8,
            "expected batched multi-commit check to spawn at most 8 git processes, got {multi_spawns}"
        );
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

    #[test]
    #[ignore]
    fn bench_attempts_landed_256_branches() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        std::fs::write(repo.join("a.txt"), "base\n").unwrap();
        git_in(repo, &["add", "a.txt"]);
        git_in(repo, &["commit", "-q", "-m", "base"]);
        let base = git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        let tree = git_cli::git_text(repo, &["rev-parse", "HEAD^{tree}"])
            .unwrap()
            .trim()
            .to_string();

        // Create 256 distinct attempt commits and branches quickly via commit-tree + update-ref --stdin.
        let mut updates = String::new();
        let mut target_commits = Vec::new();
        for i in 0..256usize {
            let msg = format!("attempt {i}");
            let sha = git_cli::git_text(repo, &["commit-tree", &tree, "-p", &base, "-m", &msg])
                .unwrap()
                .trim()
                .to_string();
            updates.push_str(&format!("create refs/heads/gitpulse/bench-{i:03} {sha}\n"));
            if i == 10 || i == 128 || i == 250 {
                target_commits.push(sha);
            }
        }
        let run =
            git_cli::git_captured_with_stdin(repo, &["update-ref", "--stdin"], updates.as_bytes())
                .unwrap();
        assert_eq!(run.status_code, 0);

        // Single unlanded commit
        let before_1 = crate::engine::process::spawn_log::spawns_in(repo).len();
        let t0 = std::time::Instant::now();
        let found_1 = attempts_landed(repo, std::slice::from_ref(&target_commits[0])).unwrap();
        let dt_1 = t0.elapsed();
        let spawns_1 = crate::engine::process::spawn_log::spawns_in(repo).len() - before_1;
        assert_eq!(found_1.len(), 1);
        assert_eq!(found_1[0].branch, "gitpulse/bench-010");

        // Multi-commit (3 unlanded commits)
        let before_3 = crate::engine::process::spawn_log::spawns_in(repo).len();
        let t1 = std::time::Instant::now();
        let found_3 = attempts_landed(repo, &target_commits).unwrap();
        let dt_3 = t1.elapsed();
        let spawns_3 = crate::engine::process::spawn_log::spawns_in(repo).len() - before_3;
        assert_eq!(found_3.len(), 3);

        println!(
            "BENCH_256_SINGLE: elapsed_ms={:.2} spawns={}",
            dt_1.as_secs_f64() * 1000.0,
            spawns_1
        );
        println!(
            "BENCH_256_MULTI3: elapsed_ms={:.2} spawns={}",
            dt_3.as_secs_f64() * 1000.0,
            spawns_3
        );
    }
}
