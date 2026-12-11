//! GitHub, Firebase and local CI commands.

use super::*;
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_github_context(repo_path: String) -> GitHubContext {
    // `load_github_context` shells out to `gh` (up to 45s per call), so it
    // must not occupy an async worker thread. A pool failure surfaces the
    // same degraded context a missing CLI would.
    off_thread(move || Ok::<_, String>(load_github_context(&repo_path)).map_err(CommandError::from))
        .await
        .map_err(|e| e.message)
        .unwrap_or_else(|e| GitHubContext {
            available: false,
            cli_present: false,
            host: String::new(),
            owner: String::new(),
            repo: String::new(),
            html_url: String::new(),
            pull_requests: Vec::new(),
            prs_truncated: false,
            prs_error: None,
            workflow_runs: Vec::new(),
            runs_error: None,
            runs_truncated: false,
            error: Some(e),
            issues: Vec::new(),
            issues_error: None,
            issues_truncated: false,
            releases: Vec::new(),
            releases_error: None,
            releases_truncated: false,
            warnings: Vec::new(),
        })
}

/// The workflow-run listing alone, for the live delivery poll.
///
/// One `gh` call where [`cmd_github_context`] makes four, because this one is
/// on a repeating timer while a run is in flight. Like every other report
/// here it carries its own failure rather than rejecting, and `checked:
/// false` is what stops a failed poll from rendering as "no runs".
#[tauri::command(async)]
pub async fn cmd_github_runs(repo_path: String) -> crate::github::GitHubRunsReport {
    off_thread(move || {
        Ok::<_, String>(load_workflow_runs_report(&repo_path)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::GitHubRunsReport {
        available: false,
        checked: false,
        cli_present: false,
        owner: String::new(),
        repo: String::new(),
        runs: Vec::new(),
        truncated: false,
        error: Some(e),
        went_red: Vec::new(),
    })
}

/// Open Dependabot alerts for the Health view, via `gh api`. Like
/// [`cmd_github_context`], the report carries its own error state instead of
/// rejecting: "could not check" must stay distinct from "no alerts".
#[tauri::command(async)]
pub async fn cmd_github_dependabot_alerts(repo_path: String) -> DependabotReport {
    off_thread(move || {
        Ok::<_, String>(load_dependabot_alerts(&repo_path)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(DependabotReport::transport_failure)
}

/// GitHub avatars for commit authors, resolved from commit oids via
/// `gh api graphql`. The report carries its own error state instead of
/// rejecting: "could not look up" must stay distinct from "no GitHub account".
#[tauri::command(async)]
pub async fn cmd_github_author_avatars(
    repo_path: String,
    authors: Vec<AuthorAvatarQuery>,
) -> AuthorAvatarReport {
    off_thread(move || {
        Ok::<_, String>(load_author_avatars(&repo_path, authors)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(AuthorAvatarReport::transport_failure)
}

/// Open GitHub code scanning alerts for the Health view, via `gh api`. Like
/// [`cmd_github_dependabot_alerts`], the report carries its own error state
/// instead of rejecting: "could not check" must stay distinct from "no alerts".
#[tauri::command(async)]
pub async fn cmd_github_code_scanning_alerts(repo_path: String) -> CodeScanningReport {
    off_thread(move || {
        Ok::<_, String>(load_code_scanning_alerts(&repo_path)).map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(CodeScanningReport::transport_failure)
}

#[tauri::command(async)]
pub async fn cmd_github_create_issue(
    repo_path: String,
    title: String,
    body: String,
    labels: Vec<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // Validate before anything external runs, then judge the exact argv
        // create_issue executes — built once by the shared `issue_create_argv`
        // builder (program name included) and consumed by both the gate and
        // the executor, so the judged line can never drift from the run one.
        validate_issue_payload(&title, &body, &labels)?;
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = issue_create_argv(&remote, &title, IssueBody::Inline(&body), &labels);
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = create_issue(&repo_path, &remote, &title, &body, &labels)?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_github_checkout_pr(
    repo_path: String,
    number: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // pr_checkout_argv refuses a fabricated number before discovery, so
        // an invalid request never produces a judged-but-unexecutable line.
        // One remote discovery feeds both the gate and the executor: the
        // `--repo` the gate approved is exactly the one gh is pinned to.
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = pr_checkout_argv(&remote, number)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = checkout_pull_request(&repo_path, &remote, number)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Opens pull request `number` in a new linked worktree. The main checkout is
/// not switched. `cow_caches` and `run_hooks` are the same options
/// [`cmd_add_worktree`] takes; the argv is built in `github::pr_worktree` and
/// `engine::worktree`, and every line is judged before it runs.
#[tauri::command(async)]
pub async fn cmd_github_open_pr_worktree(
    repo_path: String,
    number: u64,
    cow_caches: bool,
    run_hooks: bool,
) -> Result<Guarded<crate::github::pr_worktree::PrWorktreeOpened>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let gate = |repo: &str, argv: &[&str]| -> Result<(), String> {
            let verdict = guard(repo, argv)?;
            fold.record(verdict);
            Ok(())
        };
        let opened = crate::github::pr_worktree::open_pull_request_worktree(
            &repo_path, number, cow_caches, run_hooks, &gate,
        )?;
        let policy = fold
            .finish()
            .ok_or_else(|| CommandError::plain("Opening the pull request judged no command."))?;
        Ok(Guarded {
            policy,
            output: opened,
        })
    })
    .await
}

/// One pull request in detail (`gh pr view`). Read-only and ungated, like the
/// listings in [`cmd_github_context`].
#[tauri::command(async)]
pub async fn cmd_github_pr_view(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestDetail, IpcError> {
    off_thread(move || crate::github::view_pull_request(&repo_path, number)).await
}

#[tauri::command(async)]
pub async fn cmd_github_pr_diff(
    repo_path: String,
    number: u64,
) -> Result<crate::github::PullRequestDiff, IpcError> {
    off_thread(move || crate::github::fetch_pull_request_diff(&repo_path, number)).await
}

/// Single-use backend approval token lifetime (5 minutes).
const PR_MUTATION_APPROVAL_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// Maximum concurrent unconsumed tokens kept in memory.
const PR_MUTATION_APPROVAL_MAX_ENTRIES: usize = 128;

/// Single-use backend approval minted by [`cmd_github_approve_pr_mutation`] and
/// consumed by [`cmd_github_pr_action`] for `Merge`, `Close`, and `BulkMerge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrMutationApproval {
    pub token: String,
    pub digest: String,
    pub expires_in_secs: u64,
    pub commands: Vec<String>,
}

struct PrMutationApprovalEntry {
    digest: String,
    created_at: std::time::Instant,
    expires_at: std::time::Instant,
}

#[derive(Default)]
struct PrMutationApprovalRegistry {
    entries: HashMap<String, PrMutationApprovalEntry>,
}

impl PrMutationApprovalRegistry {
    fn prune_expired(&mut self, now: std::time::Instant) {
        self.entries.retain(|_, entry| now <= entry.expires_at);
    }

    fn mint(&mut self, digest: String, now: std::time::Instant) -> Result<String, CommandError> {
        self.prune_expired(now);
        if self.entries.len() >= PR_MUTATION_APPROVAL_MAX_ENTRIES {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.created_at)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw)
            .map_err(|_| CommandError::plain("Could not generate approval token randomness"))?;
        let mut token = String::with_capacity(64);
        for byte in raw {
            use std::fmt::Write as _;
            let _ = write!(&mut token, "{byte:02x}");
        }
        self.entries.insert(
            token.clone(),
            PrMutationApprovalEntry {
                digest,
                created_at: now,
                expires_at: now + PR_MUTATION_APPROVAL_TTL,
            },
        );
        Ok(token)
    }

    fn consume(
        &mut self,
        token: &str,
        expected_digest: &str,
        now: std::time::Instant,
    ) -> Result<(), CommandError> {
        self.prune_expired(now);
        let Some(entry) = self.entries.remove(token) else {
            return Err(CommandError::plain(
                "Remote PR mutation requires a valid single-use backend approval token",
            ));
        };
        if now > entry.expires_at {
            return Err(CommandError::plain(
                "Remote PR mutation approval token expired; approve the action again",
            ));
        }
        if entry.digest != expected_digest {
            return Err(CommandError::plain(
                "Remote PR mutation approval token does not match the requested action",
            ));
        }
        Ok(())
    }
}

fn pr_mutation_approval_registry() -> &'static std::sync::Mutex<PrMutationApprovalRegistry> {
    static REGISTRY: std::sync::OnceLock<std::sync::Mutex<PrMutationApprovalRegistry>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| std::sync::Mutex::new(PrMutationApprovalRegistry::default()))
}

fn pr_mutation_action_digest(
    repo_path: &str,
    remote: &crate::github::GitHubRepoRef,
    action: &crate::github::PrAction,
    argvs: &[Vec<String>],
) -> Result<String, CommandError> {
    let canonical_repo = std::path::Path::new(repo_path)
        .canonicalize()
        .unwrap_or_else(|_| std::path::PathBuf::from(repo_path));
    let payload = serde_json::json!({
        "repo": canonical_repo.to_string_lossy(),
        "host": &remote.host,
        "remote": format!("{}/{}", remote.owner, remote.name),
        "action": action,
        "argvs": argvs,
    });
    let bytes = serde_json::to_vec(&payload)
        .map_err(|e| CommandError::plain(format!("Could not encode PR action digest: {e}")))?;
    crate::tool_install::release::bytes_sha256_hex(&bytes)
}

fn approve_pr_mutation_in(
    registry: &std::sync::Mutex<PrMutationApprovalRegistry>,
    repo_path: &str,
    action: &crate::github::PrAction,
    now: std::time::Instant,
) -> Result<PrMutationApproval, CommandError> {
    if !action.requires_backend_approval() {
        return Err(CommandError::plain(
            "Only merge, close, and bulk-merge pull-request actions require backend approval",
        ));
    }
    let remote = discover_github_remote(repo_path)?
        .ok_or_else(|| "No GitHub remote configured".to_string())?;
    let argvs = crate::github::pr_action_argvs(&remote, action, None)?;
    let digest = pr_mutation_action_digest(repo_path, &remote, action, &argvs)?;
    let commands = argvs
        .iter()
        .map(|argv| {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            crate::harness::render_command(&refs)
        })
        .collect();
    let token = {
        let mut guard = registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.mint(digest.clone(), now)?
    };
    Ok(PrMutationApproval {
        token,
        digest,
        expires_in_secs: PR_MUTATION_APPROVAL_TTL.as_secs(),
        commands,
    })
}

fn consume_pr_mutation_approval_in(
    registry: &std::sync::Mutex<PrMutationApprovalRegistry>,
    token: Option<&str>,
    expected_digest: &str,
    now: std::time::Instant,
) -> Result<(), CommandError> {
    let token = token
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            CommandError::plain(
                "Remote PR mutation requires a valid single-use backend approval token minted via \
             cmd_github_approve_pr_mutation",
            )
        })?;
    let mut guard = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.consume(token, expected_digest, now)
}

/// Mints a short-lived (5-minute), single-use backend approval token bound to
/// the exact digest of a `Merge`, `Close`, or `BulkMerge` pull-request action,
/// returning the token alongside the exact rendered `gh pr` commands for preview.
#[tauri::command(async)]
pub async fn cmd_github_approve_pr_mutation(
    repo_path: String,
    action: crate::github::PrAction,
) -> Result<PrMutationApproval, IpcError> {
    off_thread(move || {
        approve_pr_mutation_in(
            pr_mutation_approval_registry(),
            &repo_path,
            &action,
            std::time::Instant::now(),
        )
    })
    .await
}

/// Creates, reviews, merges, closes, or bulk-merges pull requests through gh.
/// Remote mutations (`Merge`, `Close`, `BulkMerge`) require a single-use
/// backend approval token minted by [`cmd_github_approve_pr_mutation`] for the
/// exact action digest. The argv list is built once, judged, and executed
/// without rebuilding.
#[tauri::command(async)]
pub async fn cmd_github_pr_action(
    repo_path: String,
    action: crate::github::PrAction,
    approval_token: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let head = match action {
            crate::github::PrAction::Create { .. } => GitReader::current_branch(&repo_path)?,
            _ => None,
        };
        let argvs = crate::github::pr_action_argvs(&remote, &action, head.as_deref())?;
        if action.requires_backend_approval() {
            let digest = pr_mutation_action_digest(&repo_path, &remote, &action, &argvs)?;
            consume_pr_mutation_approval_in(
                pr_mutation_approval_registry(),
                approval_token.as_deref(),
                &digest,
                std::time::Instant::now(),
            )?;
            let _approval_scope =
                crate::harness::review::ApprovedPrMutationScope::enter(argvs.clone());

            if let crate::github::PrAction::BulkMerge {
                ref items, dry_run, ..
            } = action
            {
                if dry_run {
                    let summary = crate::github::run_bulk_merge(
                        &repo_path,
                        items,
                        &argvs,
                        true,
                        crate::github::BULK_MERGE_DEFAULT_DELAY,
                    )?;
                    return Ok(Guarded {
                        policy: no_git_verdict(),
                        output: summary.render_report(),
                    });
                }
                let fold = VerdictFold::default();
                for argv in &argvs {
                    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
                    let rendered = crate::harness::render_command(&refs);
                    let verdict = guard_allowing(&repo_path, &refs, &[rendered])?;
                    fold.record(verdict);
                }
                let policy = fold.finish().ok_or_else(|| {
                    CommandError::plain("Bulk merge judged no pull-request commands.")
                })?;
                let summary = crate::github::run_bulk_merge(
                    &repo_path,
                    items,
                    &argvs,
                    false,
                    crate::github::BULK_MERGE_DEFAULT_DELAY,
                )?;
                let report = summary.render_report();
                if summary.halted_on_rate_limit {
                    return Err(CommandError::plain(report));
                }
                return Ok(Guarded {
                    policy,
                    output: report,
                });
            }

            let argv = &argvs[0];
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let rendered = crate::harness::render_command(&refs);
            let policy = guard_allowing(&repo_path, &refs, &[rendered])?;
            let output = crate::github::run_pr_action(&repo_path, argv)?;
            return Ok(Guarded { policy, output });
        }

        let argv = &argvs[0];
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::run_pr_action(&repo_path, argv)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// The repository's Actions workflows (`gh workflow list`). A separate,
/// lazily-loaded command rather than another section of
/// [`cmd_github_context`]: that call already serializes four gh round trips,
/// and the workflows list is only needed on its own panel.
#[tauri::command(async)]
pub async fn cmd_github_workflows(repo_path: String) -> crate::github::actions::WorkflowsReport {
    off_thread(move || {
        Ok::<_, String>(crate::github::actions::load_workflows_report(&repo_path))
            .map_err(CommandError::from)
    })
    .await
    .map_err(|e| e.message)
    .unwrap_or_else(|e| crate::github::actions::WorkflowsReport::unavailable(false, Some(e)))
}

/// Dispatches a workflow (`gh workflow run <selector> --ref <ref>`), after
/// the command gate has judged the exact line. The selector is the workflow's
/// file path from the listing; only dispatchable workflows succeed upstream.
#[tauri::command(async)]
pub async fn cmd_github_trigger_workflow(
    repo_path: String,
    workflow: String,
    git_ref: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned =
            crate::github::actions::trigger_workflow_argv(&remote, &workflow, &git_ref)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output =
            crate::github::actions::trigger_workflow(&repo_path, &remote, &workflow, &git_ref)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Re-runs a workflow run (`gh run rerun <id>`), gated like every action.
#[tauri::command(async)]
pub async fn cmd_github_rerun_run(
    repo_path: String,
    run_id: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = crate::github::actions::rerun_run_argv(&remote, run_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::actions::rerun_workflow_run(&repo_path, &remote, run_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Cancels an in-flight workflow run (`gh run cancel <id>`), gated.
#[tauri::command(async)]
pub async fn cmd_github_cancel_run(
    repo_path: String,
    run_id: u64,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let remote = discover_github_remote(&repo_path)?
            .ok_or_else(|| "No GitHub remote configured".to_string())?;
        let argv_owned = crate::github::actions::cancel_run_argv(&remote, run_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::github::actions::cancel_workflow_run(&repo_path, &remote, run_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// What the working tree says about this repository's Firebase setup.
///
/// Reads `.firebaserc` and `firebase.json` plus a bounded `firebase --version`
/// probe. No network, no credential, no possible mutation — so unlike the
/// listings below it is free to run on panel mount, and it returns a report
/// rather than a `Result`: "this repository does not use Firebase" is an
/// answer, not a failure.
#[tauri::command(async)]
pub async fn cmd_firebase_status(repo_path: String) -> crate::firebase::FirebaseStatus {
    off_thread(move || {
        Ok::<_, String>(crate::firebase::discover_firebase_projects(&repo_path))
            .map_err(CommandError::from)
    })
    .await
    // A thread-pool failure is not "no Firebase config": it is a status that
    // could not be read, and it says so rather than rendering as a repository
    // that does not use Firebase.
    .map_err(|e| e.message)
    .unwrap_or_else(crate::firebase::FirebaseStatus::unreadable)
}

/// Lists App Hosting backends for one project.
///
/// Returns `Guarded` because this read can mutate: upstream runs
/// `ensureApiEnabled` before the listing, which enables the App Hosting API on
/// the user's Cloud project when it is off. In this codebase `Guarded<T>` *is*
/// the declaration that a command mutates, and `command-policy-contract`
/// enforces that anything wearing it calls the write gate — so the type is the
/// honest one even though the verb reads like a query.
#[tauri::command(async)]
pub async fn cmd_firebase_backends(
    repo_path: String,
    project_id: String,
) -> Result<Guarded<crate::firebase::apphosting::FirebaseBackendsReport>, IpcError> {
    off_thread(move || {
        let probe = crate::firebase::firebase_cli_probe();
        if !probe.present {
            return Err(probe
                .reason
                .unwrap_or_else(|| "The Firebase CLI is not available".to_string())
                .into());
        }
        let argv_owned = crate::firebase::apphosting::backends_list_argv(&project_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::firebase::apphosting::load_backends_report(
            &repo_path,
            &project_id,
            &argv_owned,
            probe.present,
        );
        Ok(Guarded { policy, output })
    })
    .await
}

/// Lists rollouts for one App Hosting backend, joined to local commits.
///
/// Gated for the same reason as [`cmd_firebase_backends`].
#[tauri::command(async)]
pub async fn cmd_firebase_rollouts(
    repo_path: String,
    project_id: String,
    backend_id: String,
) -> Result<Guarded<crate::firebase::apphosting::FirebaseRolloutsReport>, IpcError> {
    off_thread(move || {
        let probe = crate::firebase::firebase_cli_probe();
        if !probe.present {
            return Err(probe
                .reason
                .unwrap_or_else(|| "The Firebase CLI is not available".to_string())
                .into());
        }
        let argv_owned = crate::firebase::apphosting::rollouts_list_argv(&project_id, &backend_id)?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = crate::firebase::apphosting::load_rollouts_report(
            &repo_path,
            &project_id,
            &backend_id,
            &argv_owned,
            probe.present,
        );
        Ok(Guarded { policy, output })
    })
    .await
}

/// Creates an App Hosting rollout pinned to one commit.
///
/// ## Security impact
///
/// This is the only command in the Firebase module that changes what the
/// user's production traffic serves, and it is not reversible by this app:
/// App Hosting publishes no rollback verb, so undoing a rollout means creating
/// another one against an earlier commit. It is also **not idempotent** —
/// upstream allocates the next rollout id per call — so calling it twice
/// deploys twice.
///
/// The containment is the same as every other action here, in the same order
/// `cmd_publish_release` establishes: validate every input before it can reach
/// argv, resolve nothing implicitly, build the argv through the *single*
/// builder that also names the program, hand that exact line to the write gate,
/// and only then execute the very bytes the gate judged. A refused verdict
/// returns `Err` before any process is spawned.
///
/// What it does **not** do: hold a credential (the user's `firebase` login
/// owns that), accept an abbreviated SHA (an ambiguous target for something
/// that reaches production), or pass `--force`. Upstream prompts only when
/// neither a branch nor a commit was named, and this always names a commit —
/// so nothing here suppresses a confirmation the user would otherwise see.
#[tauri::command(async)]
pub async fn cmd_firebase_create_rollout(
    repo_path: String,
    project_id: String,
    backend_id: String,
    git_commit: String,
) -> Result<Guarded<crate::firebase::apphosting::RolloutCreateOutcome>, IpcError> {
    off_thread(move || {
        let probe = crate::firebase::firebase_cli_probe();
        if !probe.present {
            return Err(probe
                .reason
                .unwrap_or_else(|| "The Firebase CLI is not available".to_string())
                .into());
        }
        let argv_owned = crate::firebase::apphosting::rollout_create_argv(
            &project_id,
            &backend_id,
            &git_commit,
        )?;
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        // Gate first, spawn second. `?` here is what keeps a refusal from
        // reaching production: nothing below runs on a blocked verdict.
        let policy = guard(&repo_path, &refs)?;
        let output = crate::firebase::apphosting::create_rollout(
            &repo_path,
            &project_id,
            &backend_id,
            &git_commit,
            &argv_owned,
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// CI:local — runs the repository's CI pipeline on this machine.
///
/// Every step is judged by the harness command gate and reaches the ledger
/// with its verdict; a completed run against a clean tree is recorded as a
/// git-native verification note on HEAD. See `ci_local` for both.
///
/// In an agent attempt's worktree the run is also the attempt's: its note names
/// the attempt's task, and the result is reported to that task as a `ci_local`
/// signal (see `workbench::ci_watch`). Failing to find the attempt is not a
/// failure of the run, so it is reported in `signal_error`, never swallowed.
#[tauri::command(async)]
pub async fn cmd_ci_local(
    workbench: State<'_, crate::workbench::WorkbenchState>,
    repo_path: String,
) -> Result<crate::ci_local::CiLocalReport, IpcError> {
    let host = workbench.inner().clone();
    off_thread(move || {
        let (attempt, lookup_error) =
            match crate::workbench::ci_watch::attempt_of(&host, &repo_path) {
                Ok(found) => (found, String::new()),
                Err(error) => (
                    None,
                    format!(
                        "the attempt for this checkout could not be looked up: {}",
                        error.message
                    ),
                ),
            };
        let mut report = crate::ci_local::run_ci_local_for(
            &repo_path,
            attempt.as_ref().map(|a| a.task_id.as_str()),
        )?;
        report.signal_error = lookup_error;
        if let (Some(attempt), Some((kind, conclusion))) =
            (attempt, crate::ci_local::attempt_signal(&report))
        {
            if let Err(error) = crate::workbench::ci_watch::record_local(
                &host,
                &attempt,
                kind,
                conclusion,
                &report.recorded_commit,
            ) {
                report.signal_error =
                    format!("the task was not told of this result: {}", error.message);
            }
        }
        Ok::<_, CommandError>(report)
    })
    .await
}

#[cfg(test)]
mod pr_mutation_approval_tests {
    use super::*;
    use crate::github::{BulkMergeItem, PrAction, PrMergeMethod};
    use crate::test_support::git_in;

    fn repo_with_github_remote() -> tempfile::TempDir {
        let dir = crate::test_support::git_repo();
        git_in(
            dir.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/acme/gitpulse.git",
            ],
        );
        dir
    }

    #[test]
    fn registry_enforces_single_use_digest_binding_and_five_minute_ttl() {
        let dir = repo_with_github_remote();
        let repo = dir.path().to_str().unwrap();
        let registry = std::sync::Mutex::new(PrMutationApprovalRegistry::default());
        let now = std::time::Instant::now();
        let oid = "a".repeat(40);
        let merge = PrAction::Merge {
            number: 7,
            method: PrMergeMethod::Squash,
            delete_branch: false,
            head_oid: oid.clone(),
        };

        let approval = approve_pr_mutation_in(&registry, repo, &merge, now).unwrap();
        assert_eq!(approval.expires_in_secs, 300);
        assert_eq!(approval.commands.len(), 1);
        assert!(approval.commands[0].contains("gh pr merge 7"));

        // Mismatched digest is rejected (and invalidates the single-use token).
        let wrong_digest = "0".repeat(64);
        assert!(consume_pr_mutation_approval_in(
            &registry,
            Some(&approval.token),
            &wrong_digest,
            now
        )
        .is_err());

        // Mint again: valid consumption succeeds once, then replay fails.
        let approval2 = approve_pr_mutation_in(&registry, repo, &merge, now).unwrap();
        assert!(consume_pr_mutation_approval_in(
            &registry,
            Some(&approval2.token),
            &approval2.digest,
            now + std::time::Duration::from_secs(299)
        )
        .is_ok());
        assert!(consume_pr_mutation_approval_in(
            &registry,
            Some(&approval2.token),
            &approval2.digest,
            now + std::time::Duration::from_secs(299)
        )
        .is_err());

        // Expiration beyond 5 minutes fails closed.
        let approval3 = approve_pr_mutation_in(&registry, repo, &merge, now).unwrap();
        assert!(consume_pr_mutation_approval_in(
            &registry,
            Some(&approval3.token),
            &approval3.digest,
            now + std::time::Duration::from_secs(301)
        )
        .is_err());
    }

    #[test]
    fn cmd_github_pr_action_rejects_merge_close_and_bulk_merge_without_approval_token() {
        let dir = repo_with_github_remote();
        let repo = dir.path().to_str().unwrap().to_string();
        let oid = "b".repeat(40);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        let actions = vec![
            PrAction::Merge {
                number: 11,
                method: PrMergeMethod::Squash,
                delete_branch: false,
                head_oid: oid.clone(),
            },
            PrAction::Close {
                number: 12,
                head_oid: oid.clone(),
                comment: Some("duplicate".into()),
                delete_branch: true,
            },
            PrAction::BulkMerge {
                items: vec![BulkMergeItem {
                    number: 13,
                    head_oid: oid.clone(),
                }],
                method: PrMergeMethod::Merge,
                delete_branch: false,
                dry_run: true,
            },
        ];

        rt.block_on(async {
            for action in &actions {
                let err = cmd_github_pr_action(repo.clone(), action.clone(), None)
                    .await
                    .expect_err("unapproved remote PR mutation must be rejected");
                assert!(
                    err.message.contains("approval token"),
                    "expected approval-token refusal, got: {}",
                    err.message
                );
            }

            // Approving BulkMerge { dry_run: true } lets it run once and blocks replay.
            let dry_bulk = actions[2].clone();
            let approval = cmd_github_approve_pr_mutation(repo.clone(), dry_bulk.clone())
                .await
                .expect("minting approval for dry-run bulk merge should succeed");
            let guarded =
                cmd_github_pr_action(repo.clone(), dry_bulk.clone(), Some(approval.token.clone()))
                    .await
                    .expect("approved dry-run bulk merge should succeed");
            assert!(guarded
                .output
                .contains("Dry run: 1 pull request(s) planned"));

            let replay = cmd_github_pr_action(repo.clone(), dry_bulk, Some(approval.token))
                .await
                .expect_err("replaying a consumed single-use token must fail");
            assert!(
                replay.message.contains("approval token"),
                "{}",
                replay.message
            );
        });
    }
}
