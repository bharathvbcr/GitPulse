//! GitLab CLI (`glab`) executor mirroring `github::pr_action_argv` and `github::run_pr_action`.
//!
//! Every command uses bounded timeouts and explicit `-R <host>/<full_path>` flags so interactive
//! prompts never hang the backend worker thread. Mutating `glab mr` and `glab ci` actions share
//! one argv builder that both the command gate (`guard`) and the executor consume verbatim.
//! When `glab` is missing or unauthenticated, [`load_gitlab_context`] falls back to read-only
//! REST v4 listings from [`super::gitlab::GitLabProvider`] with an actionable setup notice.

use super::gitlab::{parse_gitlab_issues, parse_gitlab_mrs, parse_gitlab_pipelines};
use super::{discover_forge_remote, load_non_github_forge_context, ForgeKind, ForgeRepoRef};
use crate::engine::git_cli::validate_repo;
use crate::engine::git_writer::validate_ref_name;
use crate::engine::process::{
    byte_tail, capture_command, classify_tool_probe, extended_child_path,
    resolve_spawn_program_with, run_command_in, ToolProbe,
};
use crate::github::{
    parse_pr_diff, GitHubContext, IssueInfo, PullRequestDetail, PullRequestDiff, PullRequestInfo,
    WorkflowRunInfo,
};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const GLAB_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const GLAB_READ_TIMEOUT: Duration = Duration::from_secs(45);
const GLAB_PIPELINE_TIMEOUT: Duration = Duration::from_secs(60);
const GLAB_MUTATION_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_GLAB_ERROR_BYTES: usize = 2048;
const MAX_MR_BODY_BYTES: usize = 64 * 1024;
const MAX_MR_TITLE_CHARS: usize = 256;

/// Unicode bidirectional override characters rejected in titles and bodies.
const BIDI_OVERRIDE_CHARS: &[char] = &[
    '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
    '\u{2069}', '\u{200E}', '\u{200F}',
];

static GLAB_PROBES: crate::tool_capability::BinaryProbeCache<ToolProbe> =
    crate::tool_capability::BinaryProbeCache::new();

/// Bounded probe for the `glab` CLI binary (`glab --version`).
pub(crate) fn probe_glab_cli() -> ToolProbe {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    let path = extended_child_path(std::env::var_os("PATH").as_deref(), home.as_deref());
    let program = resolve_spawn_program_with("glab", path.as_deref(), home.as_deref());
    GLAB_PROBES.get_or_probe(&program, || {
        let probe = classify_tool_probe(
            "glab",
            capture_command("glab", &["--version"], None, GLAB_PROBE_TIMEOUT, &[]),
        );
        let cacheable = matches!(probe, ToolProbe::Present(_));
        (probe, cacheable)
    })
}

/// True only when `glab` answered `--version`.
pub fn glab_cli_present() -> bool {
    matches!(probe_glab_cli(), ToolProbe::Present(_))
}

/// Human-readable reason when `glab` cannot be invoked, or `None` when usable.
pub(crate) fn glab_unavailable_reason(probe: &ToolProbe) -> Option<String> {
    match probe {
        ToolProbe::Present(_) => None,
        ToolProbe::NotFound(_) => {
            Some("GitLab CLI (`glab`) is not installed or not on PATH".to_string())
        }
        ToolProbe::FoundButFailed(detail) => Some(format!(
            "GitLab CLI (`glab`) was found but could not be run: {detail}"
        )),
        ToolProbe::NotRun(detail) => Some(format!(
            "GitLab CLI (`glab`) could not be checked: {detail}"
        )),
    }
}

/// Explicit repository pinning flags (`-R <host>/<full_path>`) so `glab` never
/// prompts for a remote or depends on implicit git remote discovery.
pub fn glab_repo_flags(remote: &ForgeRepoRef) -> [String; 2] {
    [
        "-R".to_string(),
        format!("{}/{}", remote.host, remote.full_path),
    ]
}

/// Discovers a GitLab remote for `repo_path`, returning an error when the repo
/// does not point at a GitLab host.
pub fn discover_gitlab_remote(repo_path: &str) -> Result<ForgeRepoRef, CommandError> {
    let remote = discover_forge_remote(repo_path)?
        .ok_or_else(|| CommandError::from("No GitLab remote configured"))?;
    if remote.kind != ForgeKind::GitLab {
        return Err(CommandError::from(format!(
            "Remote {} is {} rather than GitLab",
            remote.full_path,
            remote.kind.label()
        )));
    }
    Ok(remote)
}

/// Probes whether `glab` is authenticated against `remote.host`.
fn probe_glab_auth(host: &str) -> Result<(), String> {
    let output = capture_command(
        "glab",
        &["auth", "status", "--hostname", host],
        None,
        GLAB_PROBE_TIMEOUT,
        &[],
    )
    .map_err(|e| e.into_message())?;
    if output.success {
        return Ok(());
    }
    let detail = byte_tail(&output.stderr, MAX_GLAB_ERROR_BYTES);
    let detail = detail.trim();
    if detail.is_empty() {
        Err(format!("glab auth status exited {}", output.status_code))
    } else {
        Err(detail.to_string())
    }
}

/// Full GitLab context returned by `cmd_gitlab_context`.
///
/// Shares the exact listing fields of [`GitHubContext`] so the Remote panel can
/// render MRs, issues, and pipelines uniformly, while carrying `glab` auth and
/// read-only fallback metadata so missing/unauthenticated `glab` renders an
/// actionable setup notice instead of a generic error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitLabContext {
    #[serde(flatten)]
    pub context: GitHubContext,
    pub cli_authenticated: bool,
    pub read_only_fallback: bool,
    pub setup_notice: Option<String>,
}

impl GitLabContext {
    pub fn unavailable(error: String) -> Self {
        Self {
            context: GitHubContext {
                available: false,
                cli_present: false,
                host: String::new(),
                owner: String::new(),
                repo: String::new(),
                html_url: String::new(),
                pull_requests: Vec::new(),
                prs_truncated: false,
                prs_error: None,
                issues: Vec::new(),
                issues_truncated: false,
                issues_error: None,
                workflow_runs: Vec::new(),
                runs_error: None,
                runs_truncated: false,
                releases: Vec::new(),
                releases_truncated: false,
                releases_error: None,
                error: Some(error),
                warnings: Vec::new(),
            },
            cli_authenticated: false,
            read_only_fallback: false,
            setup_notice: None,
        }
    }
}

fn run_glab_read(
    remote: &ForgeRepoRef,
    leading_args: &[&str],
    timeout: Duration,
    repo_dir: Option<&std::path::Path>,
) -> Result<Vec<u8>, CommandError> {
    let mut args: Vec<String> = leading_args.iter().map(|s| (*s).to_string()).collect();
    args.extend(glab_repo_flags(remote));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = capture_command("glab", &refs, repo_dir, timeout, &[])?;
    if !output.success {
        let err = byte_tail(&output.stderr, MAX_GLAB_ERROR_BYTES);
        let msg = err.trim();
        return Err(if msg.is_empty() {
            CommandError::from(format!("glab exited {}", output.status_code))
        } else {
            CommandError::from(msg.to_string())
        });
    }
    Ok(output.stdout)
}

/// Loads GitLab MRs, issues, and pipelines.
///
/// Uses `glab` when installed and authenticated; otherwise falls back to
/// read-only REST v4 listings from [`super::gitlab::GitLabProvider`] and
/// attaches an actionable `setup_notice` prompting the user to install or
/// authenticate `glab` for write actions.
pub fn load_gitlab_context(repo_path: &str) -> GitLabContext {
    let remote = match discover_gitlab_remote(repo_path) {
        Ok(r) => r,
        Err(err) => return GitLabContext::unavailable(err.into_message()),
    };

    let probe = probe_glab_cli();
    let cli_present = !matches!(probe, ToolProbe::NotFound(_));

    if let Some(reason) = glab_unavailable_reason(&probe) {
        let mut fallback = load_non_github_forge_context(&remote);
        fallback.cli_present = cli_present;
        return GitLabContext {
            context: fallback,
            cli_authenticated: false,
            read_only_fallback: true,
            setup_notice: Some(format!(
                "{reason}. Showing read-only GitLab REST data. Install `glab` (https://gitlab.com/gitlab-org/cli) and run `glab auth login --hostname {}` to enable MR creation, approvals, merges, checkouts, and pipeline controls.",
                remote.host
            )),
        };
    }

    if let Err(auth_err) = probe_glab_auth(&remote.host) {
        let mut fallback = load_non_github_forge_context(&remote);
        fallback.cli_present = true;
        return GitLabContext {
            context: fallback,
            cli_authenticated: false,
            read_only_fallback: true,
            setup_notice: Some(format!(
                "GitLab CLI (`glab`) is not authenticated for {} ({auth_err}). Showing read-only GitLab REST data. Run `glab auth login --hostname {}` to enable write actions.",
                remote.host, remote.host
            )),
        };
    }

    let repo_dir = validate_repo(repo_path).ok();
    let mut warnings = Vec::new();

    let (pull_requests, prs_error) = match run_glab_read(
        &remote,
        &["mr", "list", "--output", "json", "--per-page", "30"],
        GLAB_READ_TIMEOUT,
        repo_dir.as_deref(),
    )
    .and_then(|bytes| parse_gitlab_mrs(&bytes))
    {
        Ok(mrs) => (mrs.into_iter().map(PullRequestInfo::from).collect(), None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("GitLab merge requests: {msg}"));
            (Vec::new(), Some(msg))
        }
    };

    let (issues, issues_error) = match run_glab_read(
        &remote,
        &["issue", "list", "--output", "json", "--per-page", "30"],
        GLAB_READ_TIMEOUT,
        repo_dir.as_deref(),
    )
    .and_then(|bytes| parse_gitlab_issues(&bytes))
    {
        Ok(list) => (list.into_iter().map(IssueInfo::from).collect(), None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("GitLab issues: {msg}"));
            (Vec::new(), Some(msg))
        }
    };

    let (workflow_runs, runs_error) = match run_glab_read(
        &remote,
        &["ci", "list", "--output", "json", "--per-page", "20"],
        GLAB_READ_TIMEOUT,
        repo_dir.as_deref(),
    )
    .and_then(|bytes| parse_gitlab_pipelines(&bytes))
    {
        Ok(runs) => (runs.into_iter().map(WorkflowRunInfo::from).collect(), None),
        Err(err) => {
            let msg = err.into_message();
            warnings.push(format!("GitLab pipelines: {msg}"));
            (Vec::new(), Some(msg))
        }
    };

    let all_failed = prs_error.is_some() && issues_error.is_some() && runs_error.is_some();
    let top_error = if all_failed {
        prs_error.clone().or_else(|| issues_error.clone())
    } else {
        None
    };

    GitLabContext {
        context: GitHubContext {
            available: !all_failed,
            cli_present: true,
            host: remote.host.clone(),
            owner: remote.owner.clone(),
            repo: remote.name.clone(),
            html_url: remote.html_url(),
            pull_requests,
            prs_truncated: false,
            prs_error,
            issues,
            issues_truncated: false,
            issues_error,
            workflow_runs,
            runs_error,
            runs_truncated: false,
            releases: Vec::new(),
            releases_truncated: false,
            releases_error: None,
            error: top_error,
            warnings,
        },
        cli_authenticated: true,
        read_only_fallback: false,
        setup_notice: None,
    }
}

#[derive(Debug, Deserialize)]
struct GlabMrAuthor {
    #[serde(default)]
    username: String,
}

#[derive(Debug, Deserialize)]
struct GlabMrDiffRefs {
    #[serde(default)]
    head_sha: String,
}

#[derive(Debug, Deserialize)]
struct GlabMrPipeline {
    #[serde(default)]
    status: String,
}

#[derive(Debug, Deserialize)]
struct GlabMrViewRaw {
    iid: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    work_in_progress: bool,
    #[serde(default)]
    author: Option<GlabMrAuthor>,
    #[serde(default)]
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    diff_refs: Option<GlabMrDiffRefs>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    merge_status: String,
    #[serde(default)]
    detailed_merge_status: String,
    #[serde(default)]
    changes_count: Option<String>,
    #[serde(default)]
    head_pipeline: Option<GlabMrPipeline>,
}

/// Parses `glab mr view <iid> --output json` into [`PullRequestDetail`].
pub fn parse_glab_mr_view(bytes: &[u8]) -> Result<PullRequestDetail, CommandError> {
    let raw: GlabMrViewRaw = serde_json::from_slice(bytes)
        .map_err(|e| CommandError::from(format!("Invalid GitLab MR detail JSON: {e}")))?;
    let head_oid = if !raw.sha.is_empty() {
        raw.sha
    } else {
        raw.diff_refs.map(|d| d.head_sha).unwrap_or_default()
    };
    let state = match raw.state.to_ascii_lowercase().as_str() {
        "opened" => "OPEN".to_string(),
        "merged" => "MERGED".to_string(),
        "closed" => "CLOSED".to_string(),
        other => other.to_ascii_uppercase(),
    };
    let body = raw.description.unwrap_or_default();
    let changed_files = raw
        .changes_count
        .as_deref()
        .and_then(|s| s.trim_end_matches('+').parse::<u64>().ok())
        .unwrap_or(0);
    let merge_state = if !raw.detailed_merge_status.is_empty() {
        raw.detailed_merge_status
    } else {
        raw.merge_status
    };
    let ci_status = raw
        .head_pipeline
        .map(|p| p.status)
        .unwrap_or_else(|| merge_state.clone());

    Ok(PullRequestDetail {
        number: raw.iid,
        title: raw.title,
        state,
        url: raw.web_url,
        is_draft: raw.draft || raw.work_in_progress,
        author: raw.author.map(|a| a.username).unwrap_or_default(),
        head_ref: raw.source_branch,
        base_ref: raw.target_branch,
        head_oid,
        body,
        body_truncated: false,
        additions: 0,
        deletions: 0,
        changed_files,
        mergeable: if merge_state.eq_ignore_ascii_case("mergeable")
            || merge_state.eq_ignore_ascii_case("can_be_merged")
        {
            "MERGEABLE".to_string()
        } else {
            merge_state.to_ascii_uppercase()
        },
        merge_state,
        review_decision: String::new(),
        ci_status,
    })
}

/// Fetches a single GitLab MR's details via `glab mr view`. Read-only.
pub fn view_gitlab_mr(repo_path: &str, number: u64) -> Result<PullRequestDetail, CommandError> {
    if number == 0 {
        return Err("Invalid merge request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = glab_unavailable_reason(&probe_glab_cli()) {
        return Err(reason.into());
    }
    let remote = discover_gitlab_remote(repo_path)?;
    let num_str = number.to_string();
    let stdout = run_glab_read(
        &remote,
        &["mr", "view", &num_str, "--output", "json"],
        GLAB_READ_TIMEOUT,
        Some(&repo),
    )?;
    parse_glab_mr_view(&stdout)
}

/// Fetches a GitLab MR's unified diff via `glab mr diff`. Read-only.
pub fn fetch_gitlab_mr_diff(repo_path: &str, number: u64) -> Result<PullRequestDiff, CommandError> {
    if number == 0 {
        return Err("Invalid merge request number".into());
    }
    let repo = validate_repo(repo_path)?;
    if let Some(reason) = glab_unavailable_reason(&probe_glab_cli()) {
        return Err(reason.into());
    }
    let remote = discover_gitlab_remote(repo_path)?;
    let num_str = number.to_string();
    let stdout = run_glab_read(
        &remote,
        &["mr", "diff", &num_str, "--color=never"],
        GLAB_READ_TIMEOUT,
        Some(&repo),
    )?;
    let patch = String::from_utf8_lossy(&stdout);
    Ok(parse_pr_diff(number, &patch))
}

fn validate_mr_title(title: &str) -> Result<(), String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err("Merge request title must not be empty".into());
    }
    if trimmed.chars().count() > MAX_MR_TITLE_CHARS {
        return Err(format!(
            "Merge request title exceeds the {MAX_MR_TITLE_CHARS} character limit"
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("Merge request title must not contain control characters".into());
    }
    if let Some(bidi) = trimmed.chars().find(|c| BIDI_OVERRIDE_CHARS.contains(c)) {
        return Err(format!(
            "Merge request title must not contain bidirectional override U+{:04X}",
            bidi as u32
        ));
    }
    Ok(())
}

fn validate_mr_body(subject: &str, body: &str) -> Result<(), String> {
    if body.len() > MAX_MR_BODY_BYTES {
        return Err(format!("{subject} body exceeds the 64 KiB limit"));
    }
    if let Some(ctrl) = body
        .chars()
        .find(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(format!(
            "{subject} body must not contain control characters (found U+{:04X})",
            ctrl as u32
        ));
    }
    if let Some(bidi) = body.chars().find(|c| BIDI_OVERRIDE_CHARS.contains(c)) {
        return Err(format!(
            "{subject} body must not contain bidirectional override U+{:04X}",
            bidi as u32
        ));
    }
    Ok(())
}

/// Mutating GitLab Merge Request action executed via `glab mr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GitLabPrAction {
    /// Opens a merge request from the current branch without interactive prompts (`--yes`).
    Create {
        title: String,
        body: String,
        base: String,
        draft: bool,
    },
    /// Approves a merge request (`glab mr approve <iid>`).
    Approve { number: u64 },
    /// Posts a comment/note on a merge request (`glab mr note <iid> --message ...`).
    Comment { number: u64, body: String },
    /// Merges a merge request (`glab mr merge <iid> --yes`).
    Merge {
        number: u64,
        squash: bool,
        delete_branch: bool,
        #[serde(default)]
        sha: Option<String>,
    },
    /// Checks out a merge request locally (`glab mr checkout <iid>`).
    Checkout { number: u64 },
}

/// Builds the exact argv for a [`GitLabPrAction`] (program name included) —
/// the single value both the command gate judges and [`run_glab_pr_action`] runs.
pub fn glab_pr_action_argv(
    remote: &ForgeRepoRef,
    action: &GitLabPrAction,
    head_branch: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    if remote.kind != ForgeKind::GitLab {
        return Err("glab actions require a GitLab remote".into());
    }
    let mut args: Vec<String> = vec!["glab".into(), "mr".into()];
    match action {
        GitLabPrAction::Create {
            title,
            body,
            base,
            draft,
        } => {
            validate_mr_title(title)?;
            validate_mr_body("Merge request", body)?;
            validate_ref_name(base).map_err(|e| e.wrap(|e| format!("Target branch: {e}")))?;
            let head =
                head_branch.ok_or("A merge request is opened from a branch; HEAD is detached")?;
            validate_ref_name(head).map_err(|e| e.wrap(|e| format!("Source branch: {e}")))?;
            if head == base {
                return Err(format!("The source and target branch are both {head}").into());
            }
            args.extend(
                [
                    "create",
                    "--title",
                    title.trim(),
                    "--description",
                    body,
                    "--target-branch",
                    base,
                    "--source-branch",
                    head,
                    "--yes",
                ]
                .map(String::from),
            );
            if *draft {
                args.push("--draft".into());
            }
        }
        GitLabPrAction::Approve { number } => {
            if *number == 0 {
                return Err("Invalid merge request number".into());
            }
            args.extend(["approve".to_string(), number.to_string()]);
        }
        GitLabPrAction::Comment { number, body } => {
            if *number == 0 {
                return Err("Invalid merge request number".into());
            }
            validate_mr_body("Merge request note", body)?;
            let trimmed = body.trim();
            if trimmed.is_empty() {
                return Err("Merge request comment body must not be empty".into());
            }
            args.extend([
                "note".to_string(),
                number.to_string(),
                "--message".to_string(),
                trimmed.to_string(),
            ]);
        }
        GitLabPrAction::Merge {
            number,
            squash,
            delete_branch,
            sha,
        } => {
            if *number == 0 {
                return Err("Invalid merge request number".into());
            }
            args.extend(["merge".to_string(), number.to_string(), "--yes".to_string()]);
            if *squash {
                args.push("--squash".into());
            }
            if *delete_branch {
                args.push("--remove-source-branch".into());
            }
            if let Some(expected_sha) = sha.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !matches!(expected_sha.len(), 40 | 64)
                    || !expected_sha.chars().all(|c| c.is_ascii_hexdigit())
                {
                    return Err(
                        "Merge SHA must be a full 40- or 64-character hex commit OID".into(),
                    );
                }
                args.extend(["--sha".to_string(), expected_sha.to_string()]);
            }
        }
        GitLabPrAction::Checkout { number } => {
            if *number == 0 {
                return Err("Invalid merge request number".into());
            }
            args.extend(["checkout".to_string(), number.to_string()]);
        }
    }
    args.extend(glab_repo_flags(remote));
    Ok(args)
}

/// Runs an argv built by [`glab_pr_action_argv`] — the exact value the command gate judged.
pub fn run_glab_pr_action(repo_path: &str, argv: &[String]) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("glab")
        || argv.get(1).map(String::as_str) != Some("mr")
    {
        return Err("Not a GitLab merge-request command".into());
    }
    if let Some(reason) = glab_unavailable_reason(&probe_glab_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("glab", &refs, GLAB_MUTATION_TIMEOUT, Some(&repo))?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

/// Mutating GitLab CI pipeline action executed via `glab ci`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GitLabPipelineAction {
    /// Triggers a new pipeline on `git_ref` (`glab ci run --branch <ref>`).
    Trigger { git_ref: String },
    /// Retries a pipeline (`glab ci retry <pipeline_id>`).
    Retry { pipeline_id: u64 },
    /// Cancels a running pipeline (`glab ci cancel pipeline <pipeline_id>`).
    Cancel { pipeline_id: u64 },
}

/// Builds the exact argv for a [`GitLabPipelineAction`] (program name included) —
/// the single value both the command gate judges and [`run_glab_pipeline_action`] runs.
pub fn glab_pipeline_action_argv(
    remote: &ForgeRepoRef,
    action: &GitLabPipelineAction,
) -> Result<Vec<String>, CommandError> {
    if remote.kind != ForgeKind::GitLab {
        return Err("glab pipeline actions require a GitLab remote".into());
    }
    let mut args: Vec<String> = vec!["glab".into(), "ci".into()];
    match action {
        GitLabPipelineAction::Trigger { git_ref } => {
            let trimmed = git_ref.trim();
            validate_ref_name(trimmed).map_err(|e| e.wrap(|e| format!("Pipeline ref: {e}")))?;
            args.extend([
                "run".to_string(),
                "--branch".to_string(),
                trimmed.to_string(),
            ]);
        }
        GitLabPipelineAction::Retry { pipeline_id } => {
            if *pipeline_id == 0 {
                return Err("Invalid pipeline ID".into());
            }
            args.extend(["retry".to_string(), pipeline_id.to_string()]);
        }
        GitLabPipelineAction::Cancel { pipeline_id } => {
            if *pipeline_id == 0 {
                return Err("Invalid pipeline ID".into());
            }
            args.extend([
                "cancel".to_string(),
                "pipeline".to_string(),
                pipeline_id.to_string(),
            ]);
        }
    }
    args.extend(glab_repo_flags(remote));
    Ok(args)
}

/// Runs an argv built by [`glab_pipeline_action_argv`] — the exact value the command gate judged.
pub fn run_glab_pipeline_action(repo_path: &str, argv: &[String]) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    if argv.first().map(String::as_str) != Some("glab")
        || argv.get(1).map(String::as_str) != Some("ci")
    {
        return Err("Not a GitLab pipeline command".into());
    }
    if let Some(reason) = glab_unavailable_reason(&probe_glab_cli()) {
        return Err(reason.into());
    }
    let refs: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
    let stdout = run_command_in("glab", &refs, GLAB_PIPELINE_TIMEOUT, Some(&repo))?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_gitlab_remote() -> ForgeRepoRef {
        ForgeRepoRef {
            kind: ForgeKind::GitLab,
            host: "gitlab.com".to_string(),
            owner: "acme/platform".to_string(),
            name: "core".to_string(),
            full_path: "acme/platform/core".to_string(),
        }
    }

    #[test]
    fn glab_pr_action_argv_builds_explicit_non_interactive_commands() {
        let remote = sample_gitlab_remote();

        let create = glab_pr_action_argv(
            &remote,
            &GitLabPrAction::Create {
                title: "  feat: add glab adapter  ".into(),
                body: "Body text".into(),
                base: "main".into(),
                draft: true,
            },
            Some("feat/glab"),
        )
        .unwrap();
        assert_eq!(
            create,
            vec![
                "glab",
                "mr",
                "create",
                "--title",
                "feat: add glab adapter",
                "--description",
                "Body text",
                "--target-branch",
                "main",
                "--source-branch",
                "feat/glab",
                "--yes",
                "--draft",
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );

        let approve =
            glab_pr_action_argv(&remote, &GitLabPrAction::Approve { number: 42 }, None).unwrap();
        assert_eq!(
            approve,
            vec![
                "glab",
                "mr",
                "approve",
                "42",
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );

        let comment = glab_pr_action_argv(
            &remote,
            &GitLabPrAction::Comment {
                number: 42,
                body: "  LGTM  ".into(),
            },
            None,
        )
        .unwrap();
        assert_eq!(
            comment,
            vec![
                "glab",
                "mr",
                "note",
                "42",
                "--message",
                "LGTM",
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );

        let sha = "a".repeat(40);
        let merge = glab_pr_action_argv(
            &remote,
            &GitLabPrAction::Merge {
                number: 42,
                squash: true,
                delete_branch: true,
                sha: Some(sha.clone()),
            },
            None,
        )
        .unwrap();
        assert_eq!(
            merge,
            vec![
                "glab",
                "mr",
                "merge",
                "42",
                "--yes",
                "--squash",
                "--remove-source-branch",
                "--sha",
                &sha,
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );

        let checkout =
            glab_pr_action_argv(&remote, &GitLabPrAction::Checkout { number: 42 }, None).unwrap();
        assert_eq!(
            checkout,
            vec![
                "glab",
                "mr",
                "checkout",
                "42",
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );
    }

    #[test]
    fn glab_pr_action_argv_rejects_invalid_inputs() {
        let remote = sample_gitlab_remote();

        // Detached HEAD on create
        assert!(glab_pr_action_argv(
            &remote,
            &GitLabPrAction::Create {
                title: "Test".into(),
                body: String::new(),
                base: "main".into(),
                draft: false,
            },
            None,
        )
        .is_err());

        // Same source and target branch
        assert!(glab_pr_action_argv(
            &remote,
            &GitLabPrAction::Create {
                title: "Test".into(),
                body: String::new(),
                base: "main".into(),
                draft: false,
            },
            Some("main"),
        )
        .is_err());

        // Zero MR number
        assert!(
            glab_pr_action_argv(&remote, &GitLabPrAction::Approve { number: 0 }, None).is_err()
        );
        assert!(glab_pr_action_argv(
            &remote,
            &GitLabPrAction::Comment {
                number: 5,
                body: "   ".into(),
            },
            None,
        )
        .is_err());

        // Invalid SHA on merge
        assert!(glab_pr_action_argv(
            &remote,
            &GitLabPrAction::Merge {
                number: 5,
                squash: false,
                delete_branch: false,
                sha: Some("not-a-sha".into()),
            },
            None,
        )
        .is_err());
    }

    #[test]
    fn glab_pipeline_action_argv_builds_and_validates_commands() {
        let remote = sample_gitlab_remote();

        let trigger = glab_pipeline_action_argv(
            &remote,
            &GitLabPipelineAction::Trigger {
                git_ref: "main".into(),
            },
        )
        .unwrap();
        assert_eq!(
            trigger,
            vec![
                "glab",
                "ci",
                "run",
                "--branch",
                "main",
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );

        let retry =
            glab_pipeline_action_argv(&remote, &GitLabPipelineAction::Retry { pipeline_id: 9001 })
                .unwrap();
        assert_eq!(
            retry,
            vec![
                "glab",
                "ci",
                "retry",
                "9001",
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );

        let cancel =
            glab_pipeline_action_argv(&remote, &GitLabPipelineAction::Cancel { pipeline_id: 9001 })
                .unwrap();
        assert_eq!(
            cancel,
            vec![
                "glab",
                "ci",
                "cancel",
                "pipeline",
                "9001",
                "-R",
                "gitlab.com/acme/platform/core",
            ]
        );

        // Rejects zero IDs and flag-like refs
        assert!(glab_pipeline_action_argv(
            &remote,
            &GitLabPipelineAction::Retry { pipeline_id: 0 }
        )
        .is_err());
        assert!(glab_pipeline_action_argv(
            &remote,
            &GitLabPipelineAction::Trigger {
                git_ref: "--evil".into(),
            },
        )
        .is_err());
    }

    #[test]
    fn parses_glab_mr_view_json_into_pull_request_detail() {
        let raw = br#"{
            "iid": 17,
            "title": "Add glab CLI adapter",
            "state": "opened",
            "web_url": "https://gitlab.com/acme/platform/core/-/merge_requests/17",
            "draft": false,
            "author": {"username": "ada"},
            "source_branch": "feat/glab",
            "target_branch": "main",
            "sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "description": "Wires glab mr and glab ci.",
            "detailed_merge_status": "mergeable",
            "changes_count": "4",
            "head_pipeline": {"status": "success"}
        }"#;
        let detail = parse_glab_mr_view(raw).unwrap();
        assert_eq!(detail.number, 17);
        assert_eq!(detail.state, "OPEN");
        assert_eq!(detail.author, "ada");
        assert_eq!(detail.head_ref, "feat/glab");
        assert_eq!(detail.base_ref, "main");
        assert_eq!(detail.head_oid, "a".repeat(40));
        assert_eq!(detail.changed_files, 4);
        assert_eq!(detail.mergeable, "MERGEABLE");
        assert_eq!(detail.ci_status, "success");
    }

    #[test]
    fn run_glab_action_rejects_non_glab_argv() {
        let dir = tempfile::tempdir().unwrap();
        let _ = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status();
        let path = dir.path().to_str().unwrap();
        assert!(run_glab_pr_action(path, &["gh".into(), "pr".into(), "list".into()]).is_err());
        assert!(
            run_glab_pipeline_action(path, &["glab".into(), "mr".into(), "list".into()]).is_err()
        );
    }
}
