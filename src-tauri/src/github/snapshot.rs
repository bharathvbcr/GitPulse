//! Local, secret-redacted forge snapshot cache per repository.
//!
//! The desktop app writes a bounded, `dc_redact`-scrubbed snapshot to
//! `<git-common-dir>/gitpulse/forge-snapshot.json` whenever `cmd_remote_context`
//! (GitHub, GitLab, Bitbucket, Gitea, Forgejo) or `cmd_github_runs` succeeds. `waylode-mcp` reads
//! only this local file — zero outbound network requests, zero `gh` CLI spawns,
//! and zero OS Keychain or token lookups.
//!
//! Honesty invariant: missing, corrupt, stale, or partially fetched snapshots
//! report explicit `available`, `as_of`, `stale`, `age_s`, section-level
//! `*_error` / `*_truncated`, and `warnings` fields so agents never mistake
//! absent or outdated cache state for zero open pull requests or green CI.

use crate::engine::git_cli::{resolve_git_common_dir, validate_repo_git_safe, validate_repo_path};
use crate::github::forge::ForgeKind;
use crate::github::{
    GitHubContext, GitHubRunsReport, IssueInfo, PullRequestInfo, ReleaseInfo, WorkflowRunInfo,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Current on-disk schema version for `forge-snapshot.json`.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

/// Default staleness threshold in seconds (15 minutes).
pub const DEFAULT_STALE_AFTER_SECS: u64 = 900;

/// Maximum serialized snapshot size written to disk (256 KiB), safely below
/// MCP's `MAX_DOCUMENT_BYTES`.
pub const MAX_SNAPSHOT_BYTES: usize = 256 * 1024;

const MAX_PULL_REQUESTS: usize = 100;
const MAX_ISSUES: usize = 100;
const MAX_WORKFLOW_RUNS: usize = 100;
const MAX_RELEASES: usize = 50;
const MAX_WARNINGS: usize = 32;

const SNAPSHOT_REL_DIR: &str = "gitpulse";
const SNAPSHOT_FILE_NAME: &str = "forge-snapshot.json";

/// Persisted, secret-redacted snapshot of a repository's forge state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForgeSnapshot {
    pub schema_version: u32,
    /// ISO-8601 UTC timestamp when this snapshot was last persisted.
    pub as_of: String,
    /// Forge provider that produced the cached data (`git_hub`, `git_lab`, `bitbucket`).
    pub provider: ForgeKind,
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub html_url: String,
    pub pull_requests: Vec<PullRequestInfo>,
    #[serde(default)]
    pub prs_truncated: bool,
    #[serde(default)]
    pub prs_error: Option<String>,
    pub issues: Vec<IssueInfo>,
    #[serde(default)]
    pub issues_truncated: bool,
    #[serde(default)]
    pub issues_error: Option<String>,
    pub workflow_runs: Vec<WorkflowRunInfo>,
    #[serde(default)]
    pub runs_truncated: bool,
    #[serde(default)]
    pub runs_error: Option<String>,
    #[serde(default)]
    pub releases: Vec<ReleaseInfo>,
    #[serde(default)]
    pub releases_truncated: bool,
    #[serde(default)]
    pub releases_error: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// ISO-8601 UTC timestamp when `workflow_runs` was last refreshed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_as_of: Option<String>,
    /// Number of string fields modified by `dc_redact` prior to persistence.
    #[serde(default)]
    pub redacted_fields: usize,
}

/// Read-only envelope returned by `waylode_forge_snapshot` and `waylode://forge{+repo_path}`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForgeSnapshotResponse {
    pub ok: bool,
    pub available: bool,
    pub repo_path: String,
    pub as_of: Option<String>,
    pub age_s: Option<u64>,
    pub stale: bool,
    pub stale_after_s: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ForgeKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<ForgeSnapshot>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn now_epoch_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn snapshot_path_for_write(repo_path: &str) -> Result<PathBuf, String> {
    let canonical = validate_repo_path(repo_path)?;
    let common = resolve_git_common_dir(&canonical).map_err(|e| e.into_message())?;
    Ok(common.join(SNAPSHOT_REL_DIR).join(SNAPSHOT_FILE_NAME))
}

fn snapshot_path_for_read(repo_path: &str) -> Result<PathBuf, String> {
    let canonical = validate_repo_git_safe(repo_path).map_err(|e| e.into_message())?;
    let common = resolve_git_common_dir(&canonical).map_err(|e| e.into_message())?;
    Ok(common.join(SNAPSHOT_REL_DIR).join(SNAPSHOT_FILE_NAME))
}

fn redact_string(raw: &str, redacted_fields: &mut usize) -> String {
    let scrubbed = dc_redact::redact_secrets(raw);
    if scrubbed != raw {
        *redacted_fields = redacted_fields.saturating_add(1);
    }
    scrubbed
}

fn redact_opt(raw: &Option<String>, redacted_fields: &mut usize) -> Option<String> {
    raw.as_ref().map(|s| redact_string(s, redacted_fields))
}

fn redact_pr(pr: &PullRequestInfo, redacted_fields: &mut usize) -> PullRequestInfo {
    PullRequestInfo {
        number: pr.number,
        title: redact_string(&pr.title, redacted_fields),
        state: redact_string(&pr.state, redacted_fields),
        head_ref: redact_string(&pr.head_ref, redacted_fields),
        base_ref: redact_string(&pr.base_ref, redacted_fields),
        url: redact_string(&pr.url, redacted_fields),
        is_draft: pr.is_draft,
        ci_status: redact_string(&pr.ci_status, redacted_fields),
        created_at: redact_string(&pr.created_at, redacted_fields),
        updated_at: redact_string(&pr.updated_at, redacted_fields),
        review_decision: redact_string(&pr.review_decision, redacted_fields),
        first_review_at: redact_string(&pr.first_review_at, redacted_fields),
        is_cross_repository: pr.is_cross_repository,
        head_owner: redact_string(&pr.head_owner, redacted_fields),
    }
}

fn redact_issue(issue: &IssueInfo, redacted_fields: &mut usize) -> IssueInfo {
    IssueInfo {
        number: issue.number,
        title: redact_string(&issue.title, redacted_fields),
        state: redact_string(&issue.state, redacted_fields),
        url: redact_string(&issue.url, redacted_fields),
        labels: issue
            .labels
            .iter()
            .map(|l| redact_string(l, redacted_fields))
            .collect(),
        updated_at: redact_string(&issue.updated_at, redacted_fields),
        author: redact_string(&issue.author, redacted_fields),
    }
}

fn redact_run(run: &WorkflowRunInfo, redacted_fields: &mut usize) -> WorkflowRunInfo {
    WorkflowRunInfo {
        id: run.id,
        name: redact_string(&run.name, redacted_fields),
        title: redact_string(&run.title, redacted_fields),
        status: redact_string(&run.status, redacted_fields),
        conclusion: redact_string(&run.conclusion, redacted_fields),
        head_branch: redact_string(&run.head_branch, redacted_fields),
        url: redact_string(&run.url, redacted_fields),
        created_at: redact_string(&run.created_at, redacted_fields),
        started_at: redact_string(&run.started_at, redacted_fields),
        updated_at: redact_string(&run.updated_at, redacted_fields),
        head_sha: redact_string(&run.head_sha, redacted_fields),
        event: redact_string(&run.event, redacted_fields),
        outcome: run.outcome,
    }
}

fn redact_release(rel: &ReleaseInfo, redacted_fields: &mut usize) -> ReleaseInfo {
    ReleaseInfo {
        tag_name: redact_string(&rel.tag_name, redacted_fields),
        name: redact_string(&rel.name, redacted_fields),
        is_draft: rel.is_draft,
        is_prerelease: rel.is_prerelease,
        is_latest: rel.is_latest,
        published_at: redact_string(&rel.published_at, redacted_fields),
        created_at: redact_string(&rel.created_at, redacted_fields),
        url: redact_string(&rel.url, redacted_fields),
    }
}

/// Scrubs every text field in `snapshot` through `dc_redact` and bounds list
/// lengths and serialized byte size to [`MAX_SNAPSHOT_BYTES`].
fn sanitize_and_bound(mut snapshot: ForgeSnapshot) -> Result<Vec<u8>, String> {
    let mut redacted_fields = 0usize;

    snapshot.host = redact_string(&snapshot.host, &mut redacted_fields);
    snapshot.owner = redact_string(&snapshot.owner, &mut redacted_fields);
    snapshot.repo = redact_string(&snapshot.repo, &mut redacted_fields);
    snapshot.html_url = redact_string(&snapshot.html_url, &mut redacted_fields);
    snapshot.prs_error = redact_opt(&snapshot.prs_error, &mut redacted_fields);
    snapshot.issues_error = redact_opt(&snapshot.issues_error, &mut redacted_fields);
    snapshot.runs_error = redact_opt(&snapshot.runs_error, &mut redacted_fields);
    snapshot.releases_error = redact_opt(&snapshot.releases_error, &mut redacted_fields);

    if snapshot.pull_requests.len() > MAX_PULL_REQUESTS {
        snapshot.pull_requests.truncate(MAX_PULL_REQUESTS);
        snapshot.prs_truncated = true;
    }
    snapshot.pull_requests = snapshot
        .pull_requests
        .iter()
        .map(|pr| redact_pr(pr, &mut redacted_fields))
        .collect();

    if snapshot.issues.len() > MAX_ISSUES {
        snapshot.issues.truncate(MAX_ISSUES);
        snapshot.issues_truncated = true;
    }
    snapshot.issues = snapshot
        .issues
        .iter()
        .map(|issue| redact_issue(issue, &mut redacted_fields))
        .collect();

    if snapshot.workflow_runs.len() > MAX_WORKFLOW_RUNS {
        snapshot.workflow_runs.truncate(MAX_WORKFLOW_RUNS);
        snapshot.runs_truncated = true;
    }
    snapshot.workflow_runs = snapshot
        .workflow_runs
        .iter()
        .map(|run| redact_run(run, &mut redacted_fields))
        .collect();

    if snapshot.releases.len() > MAX_RELEASES {
        snapshot.releases.truncate(MAX_RELEASES);
        snapshot.releases_truncated = true;
    }
    snapshot.releases = snapshot
        .releases
        .iter()
        .map(|rel| redact_release(rel, &mut redacted_fields))
        .collect();

    snapshot.warnings = snapshot
        .warnings
        .iter()
        .take(MAX_WARNINGS)
        .map(|w| redact_string(w, &mut redacted_fields))
        .collect();
    snapshot.redacted_fields = redacted_fields;

    let mut bytes =
        serde_json::to_vec(&snapshot).map_err(|e| format!("serialize forge snapshot: {e}"))?;
    let mut trimmed_for_size = false;
    while bytes.len() > MAX_SNAPSHOT_BYTES {
        let mut shrank = false;
        if snapshot.workflow_runs.len() > 1 {
            snapshot
                .workflow_runs
                .truncate(snapshot.workflow_runs.len() / 2);
            snapshot.runs_truncated = true;
            shrank = true;
        } else if !snapshot.workflow_runs.is_empty() {
            snapshot.workflow_runs.clear();
            snapshot.runs_truncated = true;
            shrank = true;
        }
        if snapshot.issues.len() > 1 {
            snapshot.issues.truncate(snapshot.issues.len() / 2);
            snapshot.issues_truncated = true;
            shrank = true;
        } else if !snapshot.issues.is_empty() {
            snapshot.issues.clear();
            snapshot.issues_truncated = true;
            shrank = true;
        }
        if snapshot.pull_requests.len() > 1 {
            snapshot
                .pull_requests
                .truncate(snapshot.pull_requests.len() / 2);
            snapshot.prs_truncated = true;
            shrank = true;
        } else if !snapshot.pull_requests.is_empty() {
            snapshot.pull_requests.clear();
            snapshot.prs_truncated = true;
            shrank = true;
        }
        if snapshot.releases.len() > 1 {
            snapshot.releases.truncate(snapshot.releases.len() / 2);
            snapshot.releases_truncated = true;
            shrank = true;
        } else if !snapshot.releases.is_empty() {
            snapshot.releases.clear();
            snapshot.releases_truncated = true;
            shrank = true;
        }
        if !shrank {
            break;
        }
        trimmed_for_size = true;
        bytes =
            serde_json::to_vec(&snapshot).map_err(|e| format!("serialize forge snapshot: {e}"))?;
    }

    if trimmed_for_size {
        let note = format!(
            "Snapshot lists were trimmed to stay within the {MAX_SNAPSHOT_BYTES}-byte local cache limit."
        );
        if !snapshot.warnings.iter().any(|w| w == &note) && snapshot.warnings.len() < MAX_WARNINGS {
            snapshot.warnings.push(note);
        }
        bytes =
            serde_json::to_vec(&snapshot).map_err(|e| format!("serialize forge snapshot: {e}"))?;
    }

    Ok(bytes)
}

fn write_snapshot_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create forge snapshot directory {}: {e}", parent.display()))?;
    }
    devmap_query::write_atomic(path, bytes)
        .map_err(|e| format!("write forge snapshot {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Persists a full forge context (via [`persist_remote_context`], or directly in tests)
/// to `<git-common-dir>/gitpulse/forge-snapshot.json`.
///
/// Unavailable contexts (for example when `gh` is missing or authentication
/// failed before reaching the forge) are skipped so an existing cache is not
/// overwritten with an empty error payload. Partial contexts where `available`
/// is true carry their section-level `*_error` and `warnings` fields verbatim.
pub fn persist_forge_context(
    repo_path: &str,
    provider: ForgeKind,
    ctx: &GitHubContext,
) -> Result<(), String> {
    if !ctx.available {
        return Ok(());
    }
    let path = snapshot_path_for_write(repo_path)?;
    let now = dc_store::format_iso_utc(now_epoch_s());
    let snapshot = ForgeSnapshot {
        schema_version: SNAPSHOT_SCHEMA_VERSION,
        as_of: now.clone(),
        provider,
        host: ctx.host.clone(),
        owner: ctx.owner.clone(),
        repo: ctx.repo.clone(),
        html_url: ctx.html_url.clone(),
        pull_requests: ctx.pull_requests.clone(),
        prs_truncated: ctx.prs_truncated,
        prs_error: ctx.prs_error.clone(),
        issues: ctx.issues.clone(),
        issues_truncated: ctx.issues_truncated,
        issues_error: ctx.issues_error.clone(),
        workflow_runs: ctx.workflow_runs.clone(),
        runs_truncated: ctx.runs_truncated,
        runs_error: ctx.runs_error.clone(),
        releases: ctx.releases.clone(),
        releases_truncated: ctx.releases_truncated,
        releases_error: ctx.releases_error.clone(),
        warnings: ctx.warnings.clone(),
        runs_as_of: if ctx.runs_error.is_none() {
            Some(now)
        } else {
            None
        },
        redacted_fields: 0,
    };
    let bytes = sanitize_and_bound(snapshot)?;
    write_snapshot_file(&path, &bytes)
}

/// Persists the unified Remote payload (`cmd_remote_context`, which replaced
/// `cmd_github_context` / `cmd_forge_load_context`) for whichever forge the
/// selected remote points at. A context with no resolved forge is recorded as
/// GitHub, matching the GitHub fallback loader that produced it.
pub fn persist_remote_context(
    repo_path: &str,
    ctx: &crate::github::forge::RemoteContext,
) -> Result<(), String> {
    let provider = ctx
        .forge
        .as_ref()
        .map(|forge| forge.kind)
        .unwrap_or(ForgeKind::GitHub);
    let gh = GitHubContext {
        available: ctx.available,
        cli_present: ctx.cli_present,
        host: ctx.host.clone(),
        owner: ctx.owner.clone(),
        repo: ctx.repo.clone(),
        html_url: ctx.html_url.clone(),
        remote_name: ctx.remote_name.clone().unwrap_or_default(),
        remotes: Vec::new(),
        pull_requests: ctx.pull_requests.clone(),
        prs_truncated: ctx.prs_truncated,
        prs_total_count: ctx.prs_total_count,
        prs_has_more: ctx.prs_has_more,
        prs_next_cursor: ctx.prs_next_cursor.clone(),
        prs_error: ctx.prs_error.clone(),
        issues: ctx.issues.clone(),
        issues_truncated: ctx.issues_truncated,
        issues_total_count: ctx.issues_total_count,
        issues_has_more: ctx.issues_has_more,
        issues_next_cursor: ctx.issues_next_cursor.clone(),
        issues_error: ctx.issues_error.clone(),
        workflow_runs: ctx.workflow_runs.clone(),
        runs_error: ctx.runs_error.clone(),
        runs_truncated: ctx.runs_truncated,
        runs_total_count: ctx.runs_total_count,
        runs_has_more: ctx.runs_has_more,
        runs_next_cursor: ctx.runs_next_cursor.clone(),
        releases: ctx.releases.clone(),
        releases_truncated: ctx.releases_truncated,
        releases_total_count: ctx.releases_total_count,
        releases_has_more: ctx.releases_has_more,
        releases_next_cursor: ctx.releases_next_cursor.clone(),
        releases_error: ctx.releases_error.clone(),
        error: ctx.error.clone(),
        warnings: ctx.warnings.clone(),
    };
    persist_forge_context(repo_path, provider, &gh)
}

/// Persists a workflow-runs poll (`cmd_github_runs`) into the cached snapshot.
///
/// When a snapshot already exists on disk, its PRs, issues, and releases are
/// preserved while `workflow_runs` and `runs_as_of` / `as_of` are refreshed.
/// When no snapshot exists yet, unfetched sections carry explicit error notes
/// so readers never mistake a runs-only poll for zero open PRs or issues.
pub fn persist_github_runs(repo_path: &str, report: &GitHubRunsReport) -> Result<(), String> {
    if !report.available || !report.checked {
        return Ok(());
    }
    let path = snapshot_path_for_write(repo_path)?;
    let now = dc_store::format_iso_utc(now_epoch_s());

    let existing: Option<ForgeSnapshot> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());

    let snapshot = match existing {
        Some(mut prev) => {
            prev.schema_version = SNAPSHOT_SCHEMA_VERSION;
            prev.as_of = now.clone();
            prev.runs_as_of = Some(now);
            if prev.owner.is_empty() && !report.owner.is_empty() {
                prev.owner = report.owner.clone();
            }
            if prev.repo.is_empty() && !report.repo.is_empty() {
                prev.repo = report.repo.clone();
            }
            prev.workflow_runs = report.runs.clone();
            prev.runs_truncated = report.truncated;
            prev.runs_error = None;
            prev
        }
        None => {
            let not_fetched = "not fetched in workflow-runs poll".to_string();
            let html_url = if !report.owner.is_empty() && !report.repo.is_empty() {
                format!("https://github.com/{}/{}", report.owner, report.repo)
            } else {
                String::new()
            };
            ForgeSnapshot {
                schema_version: SNAPSHOT_SCHEMA_VERSION,
                as_of: now.clone(),
                provider: ForgeKind::GitHub,
                host: "github.com".to_string(),
                owner: report.owner.clone(),
                repo: report.repo.clone(),
                html_url,
                pull_requests: Vec::new(),
                prs_truncated: false,
                prs_error: Some(not_fetched.clone()),
                issues: Vec::new(),
                issues_truncated: false,
                issues_error: Some(not_fetched.clone()),
                workflow_runs: report.runs.clone(),
                runs_truncated: report.truncated,
                runs_error: None,
                releases: Vec::new(),
                releases_truncated: false,
                releases_error: Some(not_fetched),
                warnings: vec![
                    "Snapshot populated from workflow-runs poll only; pull requests, issues, and releases have not been fetched yet."
                        .to_string(),
                ],
                runs_as_of: Some(now),
                redacted_fields: 0,
            }
        }
    };

    let bytes = sanitize_and_bound(snapshot)?;
    write_snapshot_file(&path, &bytes)
}

/// Reads the cached forge snapshot for `repo_path` purely from local disk.
///
/// Enforces repository trust via [`validate_repo_git_safe`], never spawns `gh`,
/// never reads OS Keychain secrets, and never performs network I/O.
pub fn read_forge_snapshot(
    repo_path: &str,
    stale_after_s: Option<u64>,
) -> Result<ForgeSnapshotResponse, String> {
    read_forge_snapshot_at(repo_path, stale_after_s, now_epoch_s())
}

fn read_forge_snapshot_at(
    repo_path: &str,
    stale_after_s: Option<u64>,
    now_s: i64,
) -> Result<ForgeSnapshotResponse, String> {
    let path = snapshot_path_for_read(repo_path)?;
    let threshold = stale_after_s.unwrap_or(DEFAULT_STALE_AFTER_SECS).max(1);

    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ForgeSnapshotResponse {
                ok: true,
                available: false,
                repo_path: repo_path.to_string(),
                as_of: None,
                age_s: None,
                stale: true,
                stale_after_s: threshold,
                provider: None,
                snapshot: None,
                warnings: vec![
                    "No cached forge snapshot exists for this repository yet. Open the Remote tab or poll the forge in Waylode desktop to populate it."
                        .to_string(),
                ],
                error: None,
            });
        }
        Err(err) => {
            return Ok(ForgeSnapshotResponse {
                ok: false,
                available: false,
                repo_path: repo_path.to_string(),
                as_of: None,
                age_s: None,
                stale: true,
                stale_after_s: threshold,
                provider: None,
                snapshot: None,
                warnings: Vec::new(),
                error: Some(format!("Could not read cached forge snapshot: {err}")),
            });
        }
    };

    let snapshot: ForgeSnapshot = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(err) => {
            return Ok(ForgeSnapshotResponse {
                ok: false,
                available: false,
                repo_path: repo_path.to_string(),
                as_of: None,
                age_s: None,
                stale: true,
                stale_after_s: threshold,
                provider: None,
                snapshot: None,
                warnings: Vec::new(),
                error: Some(format!("Cached forge snapshot is malformed JSON: {err}")),
            });
        }
    };

    let parsed_as_of = dc_store::parse_iso_utc(&snapshot.as_of);
    let age_s = parsed_as_of.map(|ts| now_s.saturating_sub(ts).max(0) as u64);
    let stale = match age_s {
        Some(age) => age > threshold,
        None => true,
    };

    let mut warnings = snapshot.warnings.clone();
    if parsed_as_of.is_none() {
        warnings.push(
            "Cached forge snapshot has an unparseable as_of timestamp; treating as stale."
                .to_string(),
        );
    } else if stale {
        let age = age_s.unwrap_or(0);
        warnings.push(format!(
            "Cached forge snapshot is stale ({age}s old; threshold {threshold}s). Refresh the Remote tab in Waylode desktop for live state."
        ));
    }

    Ok(ForgeSnapshotResponse {
        ok: true,
        available: true,
        repo_path: repo_path.to_string(),
        as_of: Some(snapshot.as_of.clone()),
        age_s,
        stale,
        stale_after_s: threshold,
        provider: Some(snapshot.provider),
        snapshot: Some(snapshot),
        warnings,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::outcome::RunOutcome;
    use crate::procguard::LockedSpawn;

    fn init_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .expect("git init");
        assert!(status.success());
        dir
    }

    fn sample_context() -> GitHubContext {
        GitHubContext {
            available: true,
            cli_present: true,
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            repo: "waylode".to_string(),
            html_url: "https://github.com/acme/waylode".to_string(),
            remote_name: String::new(),
            remotes: Vec::new(),
            pull_requests: vec![PullRequestInfo {
                number: 42,
                title: "Add local forge snapshot".to_string(),
                state: "OPEN".to_string(),
                head_ref: "feat/forge-snapshot".to_string(),
                base_ref: "main".to_string(),
                url: "https://github.com/acme/waylode/pull/42".to_string(),
                is_draft: false,
                ci_status: "SUCCESS".to_string(),
                created_at: "2026-12-09T10:00:00Z".to_string(),
                updated_at: "2026-12-09T11:00:00Z".to_string(),
                review_decision: "APPROVED".to_string(),
                first_review_at: "2026-12-09T10:30:00Z".to_string(),
                is_cross_repository: false,
                head_owner: "acme".to_string(),
            }],
            prs_truncated: false,
            prs_total_count: None,
            prs_has_more: false,
            prs_next_cursor: None,
            prs_error: None,
            issues: vec![IssueInfo {
                number: 7,
                title: "Expose cached forge state".to_string(),
                state: "OPEN".to_string(),
                url: "https://github.com/acme/waylode/issues/7".to_string(),
                labels: vec!["mcp".to_string()],
                updated_at: "2026-12-09T10:00:00Z".to_string(),
                author: "ada".to_string(),
            }],
            issues_truncated: false,
            issues_total_count: None,
            issues_has_more: false,
            issues_next_cursor: None,
            issues_error: None,
            workflow_runs: vec![WorkflowRunInfo {
                id: 999,
                name: "CI".to_string(),
                title: "CI".to_string(),
                status: "completed".to_string(),
                conclusion: "success".to_string(),
                head_branch: "main".to_string(),
                url: "https://github.com/acme/waylode/actions/runs/999".to_string(),
                created_at: "2026-12-09T10:00:00Z".to_string(),
                started_at: "2026-12-09T10:01:00Z".to_string(),
                updated_at: "2026-12-09T10:05:00Z".to_string(),
                head_sha: "abc1234".to_string(),
                event: "push".to_string(),
                outcome: RunOutcome::Passed,
            }],
            runs_error: None,
            runs_truncated: false,
            runs_total_count: None,
            runs_has_more: false,
            runs_next_cursor: None,
            releases: Vec::new(),
            releases_truncated: false,
            releases_total_count: None,
            releases_has_more: false,
            releases_next_cursor: None,
            releases_error: Some("releases query timed out".to_string()),
            error: None,
            warnings: vec!["releases query timed out".to_string()],
        }
    }

    #[test]
    fn missing_snapshot_reports_unavailable_and_stale() {
        let dir = init_git_repo();
        let repo = dir.path().to_str().unwrap();
        let resp = read_forge_snapshot(repo, None).expect("read missing");
        assert!(resp.ok);
        assert!(!resp.available);
        assert!(resp.stale);
        assert!(resp.as_of.is_none());
        assert!(resp.snapshot.is_none());
        assert!(!resp.warnings.is_empty());
    }

    #[test]
    fn persist_and_read_roundtrip_with_freshness_and_partial_errors() {
        let dir = init_git_repo();
        let repo = dir.path().to_str().unwrap();
        let ctx = sample_context();

        persist_forge_context(repo, ForgeKind::GitHub, &ctx).expect("persist");

        let fresh = read_forge_snapshot(repo, Some(900)).expect("read fresh");
        assert!(fresh.ok);
        assert!(fresh.available);
        assert!(!fresh.stale);
        assert_eq!(fresh.provider, Some(ForgeKind::GitHub));
        assert!(fresh.as_of.is_some());
        let snap = fresh.snapshot.expect("snapshot present");
        assert_eq!(snap.pull_requests.len(), 1);
        assert_eq!(snap.issues.len(), 1);
        assert_eq!(snap.workflow_runs.len(), 1);
        assert_eq!(
            snap.releases_error.as_deref(),
            Some("releases query timed out")
        );

        let as_of_epoch = dc_store::parse_iso_utc(fresh.as_of.as_deref().unwrap()).unwrap();
        let stale = read_forge_snapshot_at(repo, Some(60), as_of_epoch + 120).expect("read stale");
        assert!(stale.ok);
        assert!(stale.available);
        assert!(stale.stale);
        assert_eq!(stale.age_s, Some(120));
        assert!(stale.warnings.iter().any(|w| w.contains("stale")));
    }

    #[test]
    fn persist_redacts_secrets_with_dc_redact() {
        let dir = init_git_repo();
        let repo = dir.path().to_str().unwrap();
        let secret = format!("ghp_{}", "A".repeat(36));
        let mut ctx = sample_context();
        ctx.pull_requests[0].title = format!("Fix token leak {secret}");
        ctx.warnings.push(format!("debug {secret}"));

        persist_forge_context(repo, ForgeKind::GitLab, &ctx).expect("persist");

        let path = snapshot_path_for_write(repo).unwrap();
        let raw = std::fs::read_to_string(path).unwrap();
        assert!(
            !raw.contains(&secret),
            "raw snapshot file must never contain unredacted secrets"
        );
        assert!(!dc_redact::contains_secret(&raw));

        let resp = read_forge_snapshot(repo, None).unwrap();
        let snap = resp.snapshot.unwrap();
        assert!(snap.redacted_fields >= 2);
        assert_eq!(snap.provider, ForgeKind::GitLab);
    }

    #[test]
    fn persist_github_runs_merges_existing_and_marks_unfetched_when_cold() {
        let dir = init_git_repo();
        let repo = dir.path().to_str().unwrap();

        let report = GitHubRunsReport {
            available: true,
            checked: true,
            cli_present: true,
            host: "github.com".to_string(),
            owner: "acme".to_string(),
            repo: "waylode".to_string(),
            runs: vec![WorkflowRunInfo {
                id: 1001,
                name: "Lint".to_string(),
                title: "Lint".to_string(),
                status: "completed".to_string(),
                conclusion: "failure".to_string(),
                head_branch: "main".to_string(),
                url: "https://github.com/acme/waylode/actions/runs/1001".to_string(),
                created_at: "2026-12-09T12:00:00Z".to_string(),
                started_at: "2026-12-09T12:00:10Z".to_string(),
                updated_at: "2026-12-09T12:01:00Z".to_string(),
                head_sha: "def5678".to_string(),
                event: "pull_request".to_string(),
                outcome: RunOutcome::Failed,
            }],
            truncated: false,
            total_count: None,
            has_more: false,
            next_cursor: None,
            error: None,
            went_red: Vec::new(),
        };

        // Cold runs-only poll: unfetched sections must carry explicit errors.
        persist_github_runs(repo, &report).expect("cold runs persist");
        let cold = read_forge_snapshot(repo, None).unwrap().snapshot.unwrap();
        assert_eq!(cold.workflow_runs.len(), 1);
        assert!(cold.prs_error.is_some());
        assert!(cold.issues_error.is_some());
        assert!(cold.releases_error.is_some());

        // Full context followed by runs poll: PRs/issues are preserved while runs refresh.
        persist_forge_context(repo, ForgeKind::GitHub, &sample_context()).expect("full persist");
        persist_github_runs(repo, &report).expect("merge runs persist");
        let merged = read_forge_snapshot(repo, None).unwrap().snapshot.unwrap();
        assert_eq!(merged.pull_requests.len(), 1);
        assert_eq!(merged.issues.len(), 1);
        assert_eq!(merged.workflow_runs.len(), 1);
        assert_eq!(merged.workflow_runs[0].id, 1001);
        assert!(merged.prs_error.is_none());
    }

    #[test]
    fn corrupt_snapshot_reports_error_not_empty_healthy_state() {
        let dir = init_git_repo();
        let repo = dir.path().to_str().unwrap();
        let path = snapshot_path_for_write(repo).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not valid json").unwrap();

        let resp = read_forge_snapshot(repo, None).unwrap();
        assert!(!resp.ok);
        assert!(!resp.available);
        assert!(resp.stale);
        assert!(resp
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("malformed"));
    }

    #[test]
    fn snapshot_enforces_max_bytes_bound() {
        let dir = init_git_repo();
        let repo = dir.path().to_str().unwrap();
        let mut ctx = sample_context();
        ctx.pull_requests = (0..120)
            .map(|i| PullRequestInfo {
                number: i,
                title: format!("PR #{i} {}", "x".repeat(4000)),
                state: "OPEN".to_string(),
                head_ref: format!("branch-{i}"),
                base_ref: "main".to_string(),
                url: format!("https://github.com/acme/waylode/pull/{i}"),
                is_draft: false,
                ci_status: "SUCCESS".to_string(),
                created_at: "2026-12-09T10:00:00Z".to_string(),
                updated_at: "2026-12-09T11:00:00Z".to_string(),
                review_decision: String::new(),
                first_review_at: String::new(),
                is_cross_repository: false,
                head_owner: "acme".to_string(),
            })
            .collect();

        persist_forge_context(repo, ForgeKind::GitHub, &ctx).expect("persist huge");
        let path = snapshot_path_for_write(repo).unwrap();
        let len = std::fs::metadata(&path).unwrap().len() as usize;
        assert!(
            len <= MAX_SNAPSHOT_BYTES + 512,
            "snapshot size {len} exceeded cap"
        );
        let snap = read_forge_snapshot(repo, None).unwrap().snapshot.unwrap();
        assert!(snap.prs_truncated);
    }
}
