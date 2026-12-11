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

/// One remote PR mutation parsed from a guarded `gh pr merge` or `gh pr close`
/// argv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemotePrMutation {
    /// `"merge"` or `"close"`.
    pub action_kind: String,
    /// Target PR number, if present on the command line.
    pub number: Option<u64>,
    /// Target head OID from `--match-head-commit`, if present.
    pub head_oid: Option<String>,
}

/// Parses a `gh pr merge` or `gh pr close` command for the remote PR approval
/// gate. Returns `None` for other commands.
pub(crate) fn remote_pr_mutation(argv: &[&str]) -> Option<RemotePrMutation> {
    if argv.first().copied() != Some("gh") {
        return None;
    }
    let mut i = 1;
    // Skip leading global `gh` flags like `-R owner/repo` / `--repo owner/repo`.
    while i < argv.len() {
        let arg = argv[i];
        if arg == "-R" || arg == "--repo" {
            i += 2;
            continue;
        }
        if arg.starts_with("--repo=") || (arg.starts_with("-R") && arg.len() > 2) {
            i += 1;
            continue;
        }
        break;
    }
    if argv.get(i).copied() != Some("pr") {
        return None;
    }
    i += 1;
    // Skip `gh pr` flags before the subcommand.
    while i < argv.len() {
        let arg = argv[i];
        if arg == "-R" || arg == "--repo" {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let verb = *argv.get(i)?;
    if !matches!(verb, "merge" | "close") {
        return None;
    }
    let rest = &argv[i + 1..];
    let valued_flags: &[&str] = &[
        "-R",
        "--repo",
        "--match-head-commit",
        "-t",
        "--subject",
        "-b",
        "--body",
        "-F",
        "--body-file",
        "-c",
        "--comment",
        "--author-email",
    ];
    let mut number: Option<u64> = None;
    let mut head_oid: Option<String> = None;
    let mut j = 0;
    let mut options_done = false;
    while j < rest.len() {
        let arg = rest[j];
        if !options_done {
            if arg == "--" {
                options_done = true;
                j += 1;
                continue;
            }
            if arg == "--match-head-commit" {
                if let Some(val) = rest.get(j + 1) {
                    head_oid = Some((*val).to_string());
                    j += 2;
                    continue;
                }
            }
            if let Some(val) = arg.strip_prefix("--match-head-commit=") {
                head_oid = Some(val.to_string());
                j += 1;
                continue;
            }
            if valued_flags.contains(&arg) {
                j += 2;
                continue;
            }
            if arg.starts_with('-') {
                j += 1;
                continue;
            }
        }
        if number.is_none() {
            if let Ok(parsed) = arg.trim_start_matches('#').parse::<u64>() {
                if parsed > 0 {
                    number = Some(parsed);
                }
            }
        }
        j += 1;
    }
    Some(RemotePrMutation {
        action_kind: verb.to_string(),
        number,
        head_oid,
    })
}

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
        for attempt in &attempts {
            if contains(repo, &attempt.tip, commit)? {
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
pub(crate) const RULE_PR_UNAPPROVED: &str = "review.pr_unapproved";

/// The review gate: `Ok` when the command lands no agent attempt (and performs
/// no unapproved remote PR mutation), the gate is off for this repository (for
/// local `git merge`/`cherry-pick`), or every target has a valid decision.
///
/// A refusal is GitPulse's own (`checked: false` — the harness is not asked),
/// returned as a verdict so [`super::guard_command`] records it in the ledger
/// like every other gate decision.
#[allow(dead_code)]
pub(crate) fn gate(repo_path: &str, argv: &[&str]) -> Result<(), Box<super::PolicyVerdict>> {
    gate_with_approval(repo_path, argv, None, None).map(|_| ())
}

/// Like [`gate`], returning the verified `PrMutationApproval` when `argv` is a
/// remote PR mutation (`gh pr merge` or `gh pr close`).
pub(crate) fn gate_with_approval(
    repo_path: &str,
    argv: &[&str],
    approval_id: Option<&str>,
    expected_head_oid: Option<&str>,
) -> Result<Option<crate::workbench::review::PrMutationApproval>, Box<super::PolicyVerdict>> {
    let target = super::render_command(argv);
    let refuse = |rule: &str, reason: String| refusal(rule, &target, reason);

    if let Some(mutation) = remote_pr_mutation(argv) {
        let Some(number) = mutation.number else {
            return Err(refuse(
                RULE_PR_UNAPPROVED,
                format!(
                    "remote PR {} requires an explicit PR number and host pr_mutation_approval",
                    mutation.action_kind
                ),
            ));
        };
        let effective_head_oid = match (mutation.head_oid.as_deref(), expected_head_oid) {
            (Some(cmd_oid), Some(exp_oid)) if !cmd_oid.eq_ignore_ascii_case(exp_oid) => {
                return Err(refuse(
                    RULE_STALE,
                    format!(
                        "PR #{number} command head commit ({cmd_oid}) does not match expected head commit ({exp_oid})"
                    ),
                ));
            }
            (Some(cmd_oid), _) => Some(cmd_oid),
            (None, Some(exp_oid)) => Some(exp_oid),
            (None, None) => None,
        };
        if mutation.action_kind == "merge" && effective_head_oid.is_none() {
            return Err(refuse(
                RULE_PR_UNAPPROVED,
                format!(
                    "gh pr merge for PR #{number} requires --match-head-commit bound to a pr_mutation_approval"
                ),
            ));
        }
        let state = crate::workbench::review::store();
        let verified = match approval_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => crate::workbench::review::verify_pr_mutation_approval(
                &state,
                repo_path,
                id,
                &mutation.action_kind,
                number,
                effective_head_oid,
                None,
            ),
            None => crate::workbench::review::find_matching_pr_mutation_approval(
                &state,
                repo_path,
                &mutation.action_kind,
                number,
                effective_head_oid,
                None,
            ),
        };
        use crate::workbench::review::PrMutationApprovalError;
        return match verified {
            Ok(approval) => Ok(Some(approval)),
            Err(PrMutationApprovalError::StaleHead {
                approval_id,
                number,
                approved_head,
                target_head,
            }) => Err(refuse(
                RULE_STALE,
                format!(
                    "pr_mutation_approval {approval_id} for PR #{number} approved head {}, but target head is {}",
                    &approved_head[..approved_head.len().min(12)],
                    &target_head[..target_head.len().min(12)],
                ),
            )),
            Err(PrMutationApprovalError::Expired { approval_id, .. }) => Err(refuse(
                RULE_PR_UNAPPROVED,
                format!(
                    "pr_mutation_approval {approval_id} for PR #{number} has expired; record a fresh operator approval"
                ),
            )),
            Err(PrMutationApprovalError::RepoMismatch { approval_id }) => Err(refuse(
                RULE_PR_UNAPPROVED,
                format!("pr_mutation_approval {approval_id} is bound to a different repository"),
            )),
            Err(PrMutationApprovalError::ActionMismatch {
                approval_id,
                approved_action,
                requested_action,
            }) => Err(refuse(
                RULE_PR_UNAPPROVED,
                format!(
                    "pr_mutation_approval {approval_id} approved {approved_action}, not {requested_action}"
                ),
            )),
            Err(PrMutationApprovalError::TargetMismatch { approval_id, number }) => Err(refuse(
                RULE_PR_UNAPPROVED,
                format!("pr_mutation_approval {approval_id} does not include PR #{number}"),
            )),
            Err(PrMutationApprovalError::Missing) => Err(refuse(
                RULE_PR_UNAPPROVED,
                format!(
                    "remote PR {} for PR #{number} has no matching non-expired pr_mutation_approval in the workbench ledger",
                    mutation.action_kind
                ),
            )),
            Err(PrMutationApprovalError::Store(err)) => Err(refuse(
                RULE_UNAVAILABLE,
                format!("could not read pr_mutation_approval ledger: {err}"),
            )),
        };
    }

    let Some(revisions) = landed_revisions(argv) else {
        return Ok(None);
    };
    let repo = Path::new(repo_path);
    let enabled = common_dir(repo)
        .and_then(|dir| crate::tool_config::review_gate_enabled(&dir).map_err(CommandError::from));
    if matches!(enabled, Ok(false)) {
        return Ok(None);
    }
    let landed = match attempts_landed(repo, &revisions) {
        Ok(landed) => landed,
        // A revision that cannot be resolved lands nothing Git will accept;
        // whether it is an attempt is only the gate's business when it is on.
        Err(_) if enabled.is_err() => return Ok(None),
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
        return Ok(None);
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
    Ok(None)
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
        assert_eq!(
            remote_pr_mutation(&[
                "gh",
                "pr",
                "merge",
                "1",
                "--squash",
                "--match-head-commit",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            ]),
            Some(RemotePrMutation {
                action_kind: "merge".to_string(),
                number: Some(1),
                head_oid: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()),
            })
        );
        assert_eq!(
            remote_pr_mutation(&["gh", "pr", "close", "7", "--delete-branch"]),
            Some(RemotePrMutation {
                action_kind: "close".to_string(),
                number: Some(7),
                head_oid: None,
            })
        );
        assert_eq!(remote_pr_mutation(&["gh", "pr", "view", "7"]), None);
    }

    #[test]
    fn remote_pr_merge_and_close_require_matching_non_expired_approval() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path().to_str().unwrap();
        let profile = dir.path().join("profile.sqlite");
        let _profile = crate::workbench::review::use_test_profile(&profile);
        let state = crate::workbench::review::store();

        let head_a = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let head_b = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

        // 1. Unapproved gh pr merge and gh pr close are blocked.
        let unapproved_merge = gate(
            repo,
            &[
                "gh",
                "pr",
                "merge",
                "12",
                "--squash",
                "--match-head-commit",
                head_a,
            ],
        )
        .expect_err("unapproved gh pr merge must be blocked");
        assert_eq!(unapproved_merge.rule, RULE_PR_UNAPPROVED);

        let unapproved_close = gate(repo, &["gh", "pr", "close", "12"])
            .expect_err("unapproved gh pr close must be blocked");
        assert_eq!(unapproved_close.rule, RULE_PR_UNAPPROVED);

        // 2. Merge without --match-head-commit is blocked even when an approval exists.
        let merge_approval = crate::workbench::review::record_pr_mutation_approval(
            &state,
            repo,
            "merge",
            &[crate::workbench::review::PrMutationTarget {
                number: 12,
                head_oid: head_a.to_string(),
            }],
            Some("verified"),
            Some(300),
        )
        .unwrap();

        let missing_oid = gate(repo, &["gh", "pr", "merge", "12", "--squash"])
            .expect_err("gh pr merge without --match-head-commit must be blocked");
        assert_eq!(missing_oid.rule, RULE_PR_UNAPPROVED);

        // 3. Stale head commit is blocked with RULE_STALE.
        let stale_merge = gate_with_approval(
            repo,
            &[
                "gh",
                "pr",
                "merge",
                "12",
                "--squash",
                "--match-head-commit",
                head_b,
            ],
            Some(&merge_approval.id),
            Some(head_b),
        )
        .expect_err("stale-head gh pr merge must be blocked");
        assert_eq!(stale_merge.rule, RULE_STALE);

        // 4. Matching non-expired merge approval passes.
        let passed = gate_with_approval(
            repo,
            &[
                "gh",
                "pr",
                "merge",
                "12",
                "--squash",
                "--match-head-commit",
                head_a,
            ],
            Some(&merge_approval.id),
            Some(head_a),
        )
        .expect("matching pr_mutation_approval must allow gh pr merge");
        assert_eq!(passed.unwrap().id, merge_approval.id);

        // 5. Merge approval does NOT authorize close.
        let wrong_action = gate_with_approval(
            repo,
            &["gh", "pr", "close", "12"],
            Some(&merge_approval.id),
            Some(head_a),
        )
        .expect_err("merge approval must not authorize close");
        assert_eq!(wrong_action.rule, RULE_PR_UNAPPROVED);

        // 6. Close approval authorizes close at matching head, blocks stale head.
        let close_approval = crate::workbench::review::record_pr_mutation_approval(
            &state,
            repo,
            "close",
            &[crate::workbench::review::PrMutationTarget {
                number: 12,
                head_oid: head_a.to_string(),
            }],
            Some("superseded"),
            Some(300),
        )
        .unwrap();
        let stale_close = gate_with_approval(
            repo,
            &["gh", "pr", "close", "12"],
            Some(&close_approval.id),
            Some(head_b),
        )
        .expect_err("stale-head gh pr close must be blocked");
        assert_eq!(stale_close.rule, RULE_STALE);

        let passed_close = gate_with_approval(
            repo,
            &["gh", "pr", "close", "12"],
            Some(&close_approval.id),
            Some(head_a),
        )
        .expect("matching close approval must pass");
        assert_eq!(passed_close.unwrap().id, close_approval.id);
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
}
