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

/// A parsed remote PR mutation command (`gh pr merge`, `gh pr close`,
/// `gh pr reopen`, or a mutating `gh api` PR call).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemotePrCommand {
    pub action: String,
    pub number: u64,
    pub head_oid: Option<String>,
}

fn is_gh_binary(arg: &str) -> bool {
    let base = arg
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(arg)
        .to_ascii_lowercase();
    base == "gh" || base == "gh.exe"
}

fn parse_pr_number(tok: &str) -> u64 {
    let trimmed = tok.trim().trim_start_matches('#');
    if let Ok(n) = trimmed.parse::<u64>() {
        if n > 0 {
            return n;
        }
    }
    if let Some((_, tail)) = trimmed.rsplit_once("/pull/") {
        let num_part = tail.split('/').next().unwrap_or(tail);
        if let Ok(n) = num_part.parse::<u64>() {
            if n > 0 {
                return n;
            }
        }
    }
    0
}

/// Detects whether `argv` invokes a remote GitHub PR mutation (`gh pr merge`,
/// `gh pr close`, `gh pr reopen`, or a mutating `gh api` PR call).
pub(crate) fn remote_pr_mutation(argv: &[&str]) -> Option<RemotePrCommand> {
    let first = *argv.first()?;
    if !is_gh_binary(first) {
        return None;
    }
    let mut rest = &argv[1..];
    while let Some(arg) = rest.first() {
        if arg.starts_with('-') {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    let sub = rest.first()?.to_ascii_lowercase();
    let sub_rest = &rest[1..];
    match sub.as_str() {
        "pr" => {
            let mut pr_rest = sub_rest;
            while let Some(arg) = pr_rest.first() {
                if arg.starts_with('-') {
                    pr_rest = &pr_rest[1..];
                } else {
                    break;
                }
            }
            let verb = pr_rest.first()?.to_ascii_lowercase();
            if !matches!(verb.as_str(), "merge" | "close" | "reopen") {
                return None;
            }
            let valued = [
                "-R",
                "--repo",
                "-b",
                "--body",
                "-F",
                "--body-file",
                "-t",
                "--subject",
                "-c",
                "--comment",
                "--match-head-commit",
                "--author-email",
            ];
            let mut number = 0u64;
            let mut head_oid = None;
            let mut i = 1;
            while i < pr_rest.len() {
                let tok = pr_rest[i];
                if tok == "--" {
                    if number == 0 {
                        if let Some(next) = pr_rest.get(i + 1) {
                            number = parse_pr_number(next);
                        }
                    }
                    break;
                }
                if let Some(val) = tok.strip_prefix("--match-head-commit=") {
                    head_oid = Some(val.to_ascii_lowercase());
                    i += 1;
                    continue;
                }
                if tok == "--match-head-commit" {
                    if let Some(val) = pr_rest.get(i + 1) {
                        head_oid = Some(val.to_ascii_lowercase());
                        i += 2;
                        continue;
                    }
                }
                if tok.starts_with('-') {
                    if !tok.contains('=') && valued.contains(&tok) {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    continue;
                }
                if number == 0 {
                    number = parse_pr_number(tok);
                }
                i += 1;
            }
            Some(RemotePrCommand {
                action: verb,
                number,
                head_oid,
            })
        }
        "api" => {
            let mut method = String::new();
            let mut has_body = false;
            let mut endpoint = String::new();
            let mut graphql_mutation = false;
            let valued = [
                "-X",
                "--method",
                "-f",
                "-F",
                "--field",
                "--raw-field",
                "--input",
                "-H",
                "--header",
                "-q",
                "--jq",
                "-t",
                "--template",
                "--hostname",
                "--cache",
                "-p",
                "--preview",
            ];
            let mut i = 0;
            while i < sub_rest.len() {
                let tok = sub_rest[i];
                if tok == "-X" || tok == "--method" {
                    if let Some(m) = sub_rest.get(i + 1) {
                        method = m.to_ascii_uppercase();
                        i += 2;
                        continue;
                    }
                } else if let Some(m) = tok.strip_prefix("--method=") {
                    method = m.to_ascii_uppercase();
                    i += 1;
                    continue;
                } else if matches!(tok, "-f" | "-F" | "--field" | "--raw-field" | "--input") {
                    has_body = true;
                    if let Some(val) = sub_rest.get(i + 1) {
                        let lower = val.to_ascii_lowercase();
                        if lower.contains("mergepullrequest")
                            || lower.contains("closepullrequest")
                            || lower.contains("reopenpullrequest")
                            || lower.contains("enablepullrequestautomerge")
                        {
                            graphql_mutation = true;
                        }
                        i += 2;
                        continue;
                    }
                } else if tok.starts_with("--field=")
                    || tok.starts_with("--raw-field=")
                    || tok.starts_with("--input=")
                    || tok.starts_with("-f")
                    || tok.starts_with("-F")
                {
                    has_body = true;
                    let lower = tok.to_ascii_lowercase();
                    if lower.contains("mergepullrequest")
                        || lower.contains("closepullrequest")
                        || lower.contains("reopenpullrequest")
                        || lower.contains("enablepullrequestautomerge")
                    {
                        graphql_mutation = true;
                    }
                    i += 1;
                    continue;
                } else if tok.starts_with('-') {
                    if !tok.contains('=') && valued.contains(&tok) {
                        i += 2;
                    } else {
                        i += 1;
                    }
                    continue;
                } else if endpoint.is_empty() {
                    endpoint = tok.to_string();
                }
                i += 1;
            }
            let trimmed_ep = endpoint.trim_start_matches('/');
            if trimmed_ep.eq_ignore_ascii_case("graphql") && graphql_mutation {
                return Some(RemotePrCommand {
                    action: "api_mutation".to_string(),
                    number: 0,
                    head_oid: None,
                });
            }
            let ep_no_query = trimmed_ep.split('?').next().unwrap_or(trimmed_ep);
            let parts: Vec<&str> = ep_no_query.split('/').collect();
            let pulls_idx = parts.iter().position(|p| p.eq_ignore_ascii_case("pulls"))?;
            let mutating = matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
                || (method.is_empty() && has_body);
            if !mutating {
                return None;
            }
            let number = parts
                .get(pulls_idx + 1)
                .and_then(|p| p.parse::<u64>().ok())
                .unwrap_or(0);
            let action = if ep_no_query.to_ascii_lowercase().ends_with("/merge") {
                "merge"
            } else {
                "api_mutation"
            };
            Some(RemotePrCommand {
                action: action.to_string(),
                number,
                head_oid: None,
            })
        }
        _ => None,
    }
}

fn split_shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Reports whether a rendered command line targets a remote PR mutation.
pub(crate) fn is_remote_pr_mutation_command(command: &str) -> bool {
    let words = split_shell_words(command);
    let refs: Vec<&str> = words.iter().map(String::as_str).collect();
    remote_pr_mutation(&refs).is_some()
}

/// The rules a review-gate refusal is reported under.
pub(crate) const RULE_UNREVIEWED: &str = "review.unreviewed";
pub(crate) const RULE_STALE: &str = "review.stale";
pub(crate) const RULE_REFUSED: &str = "review.refused";
pub(crate) const RULE_UNAVAILABLE: &str = "review.unavailable";
pub(crate) const RULE_REMOTE_PR_MUTATION: &str = "command.remote_pr_mutation";

/// The review gate: `Ok` when the command lands no agent attempt (and performs
/// no unapproved remote PR mutation), the gate is off for this repository, or
/// every attempt landed has a decision that permits landing exactly its current tip.
///
/// A refusal is GitPulse's own (`checked: false` — the harness is not asked),
/// returned as a verdict so [`super::guard_command`] records it in the ledger
/// like every other gate decision.
pub(crate) fn gate(repo_path: &str, argv: &[&str]) -> Result<(), Box<super::PolicyVerdict>> {
    gate_with_ticket(repo_path, argv, None, None)
}

/// Like [`gate`], optionally validating a signed single-use [`ApprovalTicket`]
/// for remote PR mutation commands (`gh pr merge`, `gh pr close`, mutating `gh api`).
pub(crate) fn gate_with_ticket(
    repo_path: &str,
    argv: &[&str],
    ticket: Option<&crate::grants::approval_ticket::ApprovalTicket>,
    head_oid_hint: Option<&str>,
) -> Result<(), Box<super::PolicyVerdict>> {
    if let Some(remote_pr) = remote_pr_mutation(argv) {
        let target = super::render_command(argv);
        let Some(ticket) = ticket else {
            return Err(refusal(
                RULE_REMOTE_PR_MUTATION,
                &target,
                format!(
                    "Remote pull-request mutation (`gh pr {}`) requires a valid, single-use signed approval ticket.",
                    remote_pr.action
                ),
            ));
        };
        let effective_head = remote_pr.head_oid.as_deref().or(head_oid_hint);
        if let Err(err) = crate::grants::approval_ticket::verify_and_consume_ticket_for_command(
            Path::new(repo_path),
            ticket,
            remote_pr.number,
            &remote_pr.action,
            effective_head,
        ) {
            return Err(refusal(
                RULE_REMOTE_PR_MUTATION,
                &target,
                format!("Remote pull-request mutation denied: {err}"),
            ));
        }
        return Ok(());
    }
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
        // Local git landed_revisions ignores gh pr merge, while remote_pr_mutation catches it.
        assert_eq!(argv(&["gh", "pr", "merge", "1"]), None);
        assert_eq!(
            remote_pr_mutation(&["gh", "pr", "merge", "1"]),
            Some(RemotePrCommand {
                action: "merge".to_string(),
                number: 1,
                head_oid: None,
            })
        );
    }

    #[test]
    fn review_gate_blocks_unapproved_gh_pr_mutations_and_records_via_record_gate() {
        let dir = crate::test_support::git_repo();
        let repo_buf = dir
            .path()
            .canonicalize()
            .unwrap_or_else(|_| dir.path().to_path_buf());
        let repo = repo_buf.to_str().expect("utf8 path");

        for argv in [
            &["gh", "pr", "merge", "42", "--squash"][..],
            &["gh", "pr", "close", "42", "--delete-branch"][..],
            &["gh", "api", "-X", "PUT", "repos/acme/app/pulls/42/merge"][..],
        ] {
            let err = gate(repo, argv).expect_err("unapproved gh pr mutation must block");
            assert_eq!(err.status, super::super::PolicyStatus::Blocked);
            assert_eq!(err.rule, RULE_REMOTE_PR_MUTATION);
            assert_eq!(err.severity, "hard");
        }

        // Read-only gh pr commands are not blocked by the remote PR mutation gate.
        assert!(gate(repo, &["gh", "pr", "view", "42"]).is_ok());
        assert!(gate(repo, &["gh", "pr", "list"]).is_ok());
        assert!(gate(repo, &["gh", "api", "repos/acme/app/pulls/42"]).is_ok());

        // Guarding through guard_command records the refusal in the ledger via record_gate.
        let before = crate::ledger::latest_cursor(repo).expect("cursor");
        let guard_res = super::super::guard_command(repo, &["gh", "pr", "merge", "42"]);
        assert!(
            guard_res.is_err(),
            "guard_command must reject unapproved gh pr merge"
        );
        let after = crate::ledger::latest_cursor(repo).expect("cursor");
        assert!(after > before, "record_gate must persist the gh pr refusal");
        let events = crate::ledger::tail(repo, before, 10).expect("tail");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].outcome, "blocked");
        assert!(
            events[0]
                .verdict_json
                .as_deref()
                .unwrap_or("")
                .contains(RULE_REMOTE_PR_MUTATION),
            "ledger row must record command.remote_pr_mutation"
        );
    }

    #[test]
    fn review_gate_with_ticket_allows_once_and_rejects_replay_or_head_oid_mismatch() {
        use crate::github::PrMergeMethod;
        use crate::grants::approval_ticket::{
            issue_approval_ticket, BulkPlan, BulkPlanAction, BulkPlanItem, HumanConfirmation,
        };

        let dir = crate::test_support::git_repo();
        let repo = dir.path().to_str().expect("utf8 path");
        let oid = "0123456789abcdef0123456789abcdef01234567";
        let wrong_oid = "fedcba9876543210fedcba9876543210fedcba98";
        let plan = BulkPlan {
            repo: "acme/app".into(),
            items: vec![BulkPlanItem {
                number: 42,
                action: BulkPlanAction::Merge,
                head_oid: oid.into(),
                method: Some(PrMergeMethod::Squash),
                delete_branch: false,
                comment: None,
            }],
        };
        let human = HumanConfirmation::confirm_on_host("alice").unwrap();
        let ticket = issue_approval_ticket(dir.path(), &plan, 300, &human).unwrap();

        // Wrong head_oid -> hard denial, nonce not consumed.
        let bad_err = gate_with_ticket(
            repo,
            &["gh", "pr", "merge", "42", "--match-head-commit", wrong_oid],
            Some(&ticket),
            None,
        )
        .unwrap_err();
        assert_eq!(bad_err.rule, RULE_REMOTE_PR_MUTATION);
        assert!(
            bad_err.reason.contains("head_oid mismatch"),
            "{}",
            bad_err.reason
        );

        // Valid ticket succeeds once.
        gate_with_ticket(
            repo,
            &["gh", "pr", "merge", "42", "--match-head-commit", oid],
            Some(&ticket),
            None,
        )
        .expect("valid ticket should pass");

        // Replay of the same ticket nonce -> hard denial.
        let replay_err = gate_with_ticket(
            repo,
            &["gh", "pr", "merge", "42", "--match-head-commit", oid],
            Some(&ticket),
            None,
        )
        .unwrap_err();
        assert_eq!(replay_err.rule, RULE_REMOTE_PR_MUTATION);
        assert!(
            replay_err.reason.contains("replay"),
            "{}",
            replay_err.reason
        );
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
