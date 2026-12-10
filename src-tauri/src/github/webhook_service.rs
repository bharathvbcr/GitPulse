//! Hosted GitHub App webhook service for real-time pull request collision
//! checks with Check Runs and zero-knowledge relay presence.
//!
//! Responsibilities:
//! - Constant-time HMAC-SHA256 verification of `X-Hub-Signature-256`.
//! - Lifecycle handling for `pull_request` events (`opened`, `synchronize`,
//!   `reopened`, `edited`, `ready_for_review`, `closed`).
//! - Installation-isolated shallow bare mirrors (`inst_<id>/<repo_id>.git`) —
//!   plaintext source code is never checked out or persisted on disk.
//! - Per-job timeouts and bounded concurrency so large repos or push bursts
//!   cannot starve the service.
//! - Automatic re-evaluation of remaining affected open PRs when a competing PR
//!   updates, closes, or merges.

use crate::engine::git_cli::git_captured_with_stdin_timeout;
use crate::engine::git_writer::is_full_oid;
use crate::github::check_runs::{
    build_collision_check_run, CheckRunConclusion, CheckRunPublisher, CheckRunResponse,
    CreateCheckRunRequest, UpdateCheckRunRequest, DEFAULT_CHECK_RUN_NAME,
};
use crate::github::presence_join::{
    github_repo_identity, hex_encode, hmac_sha256, join_pr_with_relay_snapshot, PresenceJoinReport,
    RelayPresenceProvider, RepoSpaceBinding,
};
use crate::insights::ref_collision::{
    analyze_ref_collisions, RefBranch, DEFAULT_REF_ANALYSIS_BUDGET,
};
use crate::ipc_error::CommandError;
use crate::procguard::LockedSpawn;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

/// Maximum accepted webhook request body (2 MiB).
pub const MAX_WEBHOOK_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Default shallow fetch depth for bare mirrors.
pub const DEFAULT_SHALLOW_DEPTH: u32 = 50;

/// Default per-job wall-clock timeout.
pub const DEFAULT_JOB_TIMEOUT: Duration = Duration::from_secs(60);

/// Default maximum concurrent webhook evaluation jobs.
pub const DEFAULT_MAX_CONCURRENT_JOBS: usize = 8;

/// Verifies GitHub's `X-Hub-Signature-256` header (`sha256=<64 hex>`) against
/// `raw_body` using constant-time byte comparison.
pub fn verify_webhook_signature(secret: &[u8], raw_body: &[u8], signature_header: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(sig_hex) = signature_header.trim().strip_prefix("sha256=") else {
        return false;
    };
    if sig_hex.len() != 64 {
        return false;
    }
    let expected = hex_encode(&hmac_sha256(secret, raw_body));
    constant_time_eq(expected.as_bytes(), sig_hex.to_ascii_lowercase().as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Subset of GitHub's `pull_request` webhook payload needed for collision checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestWebhookEvent {
    pub action: String,
    pub number: u64,
    pub pull_request: WebhookPullRequest,
    pub repository: WebhookRepository,
    #[serde(default)]
    pub installation: Option<WebhookInstallation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookInstallation {
    pub id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookRepository {
    pub id: u64,
    pub name: String,
    pub full_name: String,
    pub owner: WebhookOwner,
    pub clone_url: String,
    #[serde(default = "default_github_host")]
    pub host: String,
}

fn default_github_host() -> String {
    "github.com".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookOwner {
    pub login: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookPullRequest {
    pub number: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub merged: bool,
    pub base: WebhookGitRef,
    pub head: WebhookGitRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookGitRef {
    #[serde(rename = "ref")]
    pub ref_name: String,
    pub sha: String,
}

/// One open pull request tracked by the webhook service for a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedPullRequest {
    pub number: u64,
    pub title: String,
    pub head_ref: String,
    pub base_oid: String,
    pub head_oid: String,
    /// Last Check Run ID created for `(number, head_oid)` so re-evaluations
    /// update the existing Check Run cleanly.
    pub check_run_id: Option<u64>,
}

impl TrackedPullRequest {
    fn as_ref_branch(&self) -> RefBranch {
        let label = if self.head_ref.is_empty() {
            format!("PR #{}", self.number)
        } else {
            format!("PR #{} ({})", self.number, self.head_ref)
        };
        RefBranch {
            id: self.number.to_string(),
            label,
            base_oid: self.base_oid.clone(),
            head_oid: self.head_oid.clone(),
        }
    }
}

/// Outcome of processing one webhook event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebhookJobOutcome {
    pub evaluated_prs: Vec<u64>,
    pub check_runs: Vec<CheckRunResponse>,
    pub skipped: bool,
    pub reason: Option<String>,
}

/// Resolves a scoped installation access token for `(installation_id, repo_name)`.
pub trait InstallationTokenProvider: Send + Sync {
    fn token_for<'a>(
        &'a self,
        installation_id: u64,
        repo_name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Zeroizing<String>, CommandError>> + Send + 'a>>;
}

/// Static token provider for local deployments / integration tests.
pub struct StaticTokenProvider {
    token: Zeroizing<String>,
}

impl StaticTokenProvider {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: Zeroizing::new(token.into()),
        }
    }
}

impl InstallationTokenProvider for StaticTokenProvider {
    fn token_for<'a>(
        &'a self,
        _installation_id: u64,
        _repo_name: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Zeroizing<String>, CommandError>> + Send + 'a>> {
        let tok = self.token.clone();
        Box::pin(async move { Ok(tok) })
    }
}

/// Manages installation-isolated shallow bare mirrors (`inst_<id>/<repo_id>.git`).
///
/// Never creates a working tree checkout; all git inspection happens on commit
/// OIDs inside the bare mirror and ephemeral [`crate::engine::object_quarantine::ObjectQuarantine`]
/// scratch directories.
pub struct BareMirrorManager {
    mirrors_root: PathBuf,
    shallow_depth: u32,
    fetch_timeout: Duration,
}

impl BareMirrorManager {
    pub fn new(mirrors_root: PathBuf) -> Self {
        Self {
            mirrors_root,
            shallow_depth: DEFAULT_SHALLOW_DEPTH,
            fetch_timeout: Duration::from_secs(30),
        }
    }

    pub fn with_shallow_depth(mut self, depth: u32) -> Self {
        self.shallow_depth = depth.max(1);
        self
    }

    /// Computes the installation-isolated bare mirror path. Numeric IDs prevent
    /// any path traversal or cross-installation leakage.
    pub fn mirror_path(&self, installation_id: u64, repo_id: u64) -> PathBuf {
        self.mirrors_root
            .join(format!("inst_{installation_id}"))
            .join(format!("{repo_id}.git"))
    }

    /// Ensures the bare mirror exists and fetches the required commit OIDs
    /// (plus PR head refs when cloning from a remote) without creating any
    /// working tree.
    pub fn sync_mirror_oids(
        &self,
        installation_id: u64,
        repo_id: u64,
        clone_url: &str,
        installation_token: &str,
        oids: &[&str],
    ) -> Result<PathBuf, CommandError> {
        let mirror = self.mirror_path(installation_id, repo_id);
        let parent = mirror
            .parent()
            .ok_or_else(|| CommandError::from("mirror path has no parent"))?;
        std::fs::create_dir_all(parent)
            .map_err(|e| CommandError::from(format!("create installation mirror dir: {e}")))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }

        if !mirror.join("HEAD").is_file() || !mirror.join("objects").is_dir() {
            std::fs::create_dir_all(&mirror)
                .map_err(|e| CommandError::from(format!("create bare mirror dir: {e}")))?;
            let init = std::process::Command::new("git")
                .arg("init")
                .arg("--bare")
                .arg(&mirror)
                .output_locked()
                .map_err(|e| CommandError::from(format!("spawn git init --bare: {e}")))?;
            if !init.status.success() {
                return Err(format!(
                    "git init --bare failed: {}",
                    String::from_utf8_lossy(&init.stderr).trim()
                )
                .into());
            }
        }

        // Verify all OIDs are full hex object names before passing to git.
        let mut missing_oids: Vec<&str> = Vec::new();
        for &oid in oids {
            if !is_full_oid(oid) {
                continue;
            }
            let check = git_captured_with_stdin_timeout(
                &mirror,
                &["cat-file", "-e", &format!("{oid}^{{commit}}")],
                b"",
                Duration::from_secs(5),
            );
            if !matches!(check, Ok(ref run) if run.status_code == 0) {
                missing_oids.push(oid);
            }
        }

        if !missing_oids.is_empty() {
            let fetch_url = authenticated_clone_url(clone_url, installation_token);
            let depth_arg = format!("--depth={}", self.shallow_depth);

            // Try direct shallow OID fetch first (works on GitHub and modern git).
            let mut args: Vec<&str> = vec!["fetch", "--no-tags", &depth_arg, &fetch_url];
            args.extend(missing_oids.iter().copied());
            let run = git_captured_with_stdin_timeout(&mirror, &args, b"", self.fetch_timeout);
            let direct_ok = matches!(run, Ok(ref r) if r.status_code == 0);

            if !direct_ok {
                // Fallback: fetch all heads + pull request refs shallowly (supports
                // local file:// test remotes that don't advertise arbitrary SHA fetch).
                let fallback = git_captured_with_stdin_timeout(
                    &mirror,
                    &[
                        "fetch",
                        "--no-tags",
                        &depth_arg,
                        &fetch_url,
                        "+refs/heads/*:refs/heads/*",
                    ],
                    b"",
                    self.fetch_timeout,
                )?;
                if fallback.status_code != 0 {
                    return Err(format!(
                        "git fetch into bare mirror failed: {}",
                        String::from_utf8_lossy(&fallback.stderr).trim()
                    )
                    .into());
                }
            }
        }

        Ok(mirror)
    }
}

fn authenticated_clone_url(clone_url: &str, token: &str) -> String {
    if token.is_empty() || !clone_url.starts_with("https://") {
        return clone_url.to_string();
    }
    if let Ok(mut parsed) = url::Url::parse(clone_url) {
        let _ = parsed.set_username("x-access-token");
        let _ = parsed.set_password(Some(token));
        return parsed.to_string();
    }
    clone_url.to_string()
}

/// Per-repository tracked PR state and conflict adjacency graph.
#[derive(Default)]
struct RepoPrState {
    open_prs: BTreeMap<u64, TrackedPullRequest>,
    /// Undirected conflict/overlap graph: PR number -> peer PR numbers that
    /// overlapped on its last evaluation. Used to re-evaluate remaining PRs
    /// when a competing PR updates, closes, or merges.
    affected_peers: BTreeMap<u64, BTreeSet<u64>>,
}

/// Configuration for [`WebhookService`].
pub struct WebhookServiceConfig {
    pub webhook_secret: Zeroizing<String>,
    pub check_run_name: String,
    pub job_timeout: Duration,
    pub analysis_budget: Duration,
    pub max_concurrent_jobs: usize,
}

impl WebhookServiceConfig {
    pub fn new(webhook_secret: impl Into<String>) -> Self {
        Self {
            webhook_secret: Zeroizing::new(webhook_secret.into()),
            check_run_name: DEFAULT_CHECK_RUN_NAME.to_string(),
            job_timeout: DEFAULT_JOB_TIMEOUT,
            analysis_budget: DEFAULT_REF_ANALYSIS_BUDGET,
            max_concurrent_jobs: DEFAULT_MAX_CONCURRENT_JOBS,
        }
    }
}

/// Core GitHub App webhook service coordinating bare mirrors, ref collision
/// analysis, zero-knowledge relay presence joining, and Check Runs publishing.
pub struct WebhookService {
    config: WebhookServiceConfig,
    mirrors: Arc<BareMirrorManager>,
    publisher: Arc<dyn CheckRunPublisher>,
    tokens: Arc<dyn InstallationTokenProvider>,
    relay: Option<Arc<dyn RelayPresenceProvider>>,
    /// Maps `"owner/repo"` (lowercase) -> space binding (`space_id`, `space_key`).
    space_bindings: Mutex<BTreeMap<String, RepoSpaceBinding>>,
    /// Keyed by `(installation_id, repo_id)`.
    repos: Mutex<BTreeMap<(u64, u64), RepoPrState>>,
    job_semaphore: Arc<Semaphore>,
}

impl WebhookService {
    pub fn new(
        config: WebhookServiceConfig,
        mirrors: Arc<BareMirrorManager>,
        publisher: Arc<dyn CheckRunPublisher>,
        tokens: Arc<dyn InstallationTokenProvider>,
        relay: Option<Arc<dyn RelayPresenceProvider>>,
    ) -> Self {
        let permits = config.max_concurrent_jobs.max(1);
        Self {
            config,
            mirrors,
            publisher,
            tokens,
            relay,
            space_bindings: Mutex::new(BTreeMap::new()),
            repos: Mutex::new(BTreeMap::new()),
            job_semaphore: Arc::new(Semaphore::new(permits)),
        }
    }

    /// Links a repository (`"owner/repo"`) to a team relay space for live agent
    /// symbol presence matching.
    pub fn bind_repo_space(&self, repo_full_name: &str, binding: RepoSpaceBinding) {
        let mut guard = self
            .space_bindings
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(repo_full_name.trim().to_ascii_lowercase(), binding);
    }

    /// Verifies `X-Hub-Signature-256` against the configured webhook secret.
    pub fn verify_signature(&self, raw_body: &[u8], signature_header: &str) -> bool {
        verify_webhook_signature(
            self.config.webhook_secret.as_bytes(),
            raw_body,
            signature_header,
        )
    }

    /// Handles a verified `pull_request` webhook event under strict concurrency
    /// and per-job timeout bounds.
    pub async fn handle_pull_request_event(
        self: &Arc<Self>,
        event: PullRequestWebhookEvent,
    ) -> Result<WebhookJobOutcome, CommandError> {
        let _permit = self
            .job_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CommandError::from("webhook job semaphore closed"))?;

        let svc = Arc::clone(self);
        match tokio::time::timeout(
            self.config.job_timeout,
            svc.process_pull_request_event_inner(event),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => {
                Err(format!("webhook job exceeded {:?} timeout", self.config.job_timeout).into())
            }
        }
    }

    async fn process_pull_request_event_inner(
        &self,
        event: PullRequestWebhookEvent,
    ) -> Result<WebhookJobOutcome, CommandError> {
        let action = event.action.as_str();
        let is_open_update = matches!(
            action,
            "opened" | "synchronize" | "reopened" | "edited" | "ready_for_review"
        );
        let is_close = action == "closed";

        if !is_open_update && !is_close {
            return Ok(WebhookJobOutcome {
                evaluated_prs: Vec::new(),
                check_runs: Vec::new(),
                skipped: true,
                reason: Some(format!("ignoring pull_request action '{action}'")),
            });
        }

        let installation_id = event.installation.as_ref().map_or(0, |i| i.id);
        let repo_id = event.repository.id;
        let repo_key = (installation_id, repo_id);
        let pr_number = event.pull_request.number;

        let (prs_to_evaluate, all_open_snapshot) = {
            let mut repos = self.repos.lock().unwrap_or_else(|e| e.into_inner());
            let state = repos.entry(repo_key).or_default();

            let mut to_eval: BTreeSet<u64> = BTreeSet::new();

            if is_close {
                state.open_prs.remove(&pr_number);
                // Re-evaluate every remaining open PR that previously overlapped
                // with the closed/merged PR (or all remaining open PRs if we had
                // no prior edges, so branch-protection checks always refresh).
                if let Some(prev_peers) = state.affected_peers.remove(&pr_number) {
                    for peer_num in prev_peers {
                        if let Some(peer_edges) = state.affected_peers.get_mut(&peer_num) {
                            peer_edges.remove(&pr_number);
                        }
                        if state.open_prs.contains_key(&peer_num) {
                            to_eval.insert(peer_num);
                        }
                    }
                }
                for (&other_num, edges) in &mut state.affected_peers {
                    if edges.remove(&pr_number) && state.open_prs.contains_key(&other_num) {
                        to_eval.insert(other_num);
                    }
                }
            } else {
                let prev_check_run = state
                    .open_prs
                    .get(&pr_number)
                    .filter(|p| p.head_oid == event.pull_request.head.sha)
                    .and_then(|p| p.check_run_id);
                state.open_prs.insert(
                    pr_number,
                    TrackedPullRequest {
                        number: pr_number,
                        title: event.pull_request.title.clone(),
                        head_ref: event.pull_request.head.ref_name.clone(),
                        base_oid: event.pull_request.base.sha.clone(),
                        head_oid: event.pull_request.head.sha.clone(),
                        check_run_id: prev_check_run,
                    },
                );
                to_eval.insert(pr_number);
                // Also re-evaluate any peer PR that previously collided with this PR.
                if let Some(prev_peers) = state.affected_peers.get(&pr_number) {
                    for &peer_num in prev_peers {
                        if state.open_prs.contains_key(&peer_num) {
                            to_eval.insert(peer_num);
                        }
                    }
                }
            }

            (
                to_eval.into_iter().collect::<Vec<_>>(),
                state.open_prs.values().cloned().collect::<Vec<_>>(),
            )
        };

        if prs_to_evaluate.is_empty() {
            return Ok(WebhookJobOutcome {
                evaluated_prs: Vec::new(),
                check_runs: Vec::new(),
                skipped: false,
                reason: Some("no remaining open PRs affected".into()),
            });
        }

        let token = self
            .tokens
            .token_for(installation_id, &event.repository.name)
            .await?;

        // Sync shallow bare mirror with all open PR base & head OIDs.
        let all_oids: Vec<String> = all_open_snapshot
            .iter()
            .flat_map(|p| [p.base_oid.clone(), p.head_oid.clone()])
            .collect();
        let mirror_mgr = Arc::clone(&self.mirrors);
        let clone_url = event.repository.clone_url.clone();
        let token_for_sync = token.clone();
        let mirror_path = tokio::task::spawn_blocking(move || {
            let oid_refs: Vec<&str> = all_oids.iter().map(String::as_str).collect();
            mirror_mgr.sync_mirror_oids(
                installation_id,
                repo_id,
                &clone_url,
                token_for_sync.as_str(),
                &oid_refs,
            )
        })
        .await
        .map_err(|e| CommandError::from(format!("mirror sync task failed: {e}")))??;

        // Fetch relay presence snapshot once per webhook job if bound.
        let binding = {
            let guard = self
                .space_bindings
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .get(&event.repository.full_name.to_ascii_lowercase())
                .cloned()
        };
        let relay_snapshot = match (&self.relay, &binding) {
            (Some(provider), Some(b)) => match provider.fetch_snapshot(&b.space_id).await {
                Ok(snap) => Ok(snap),
                Err(err) => Err(err.into_message()),
            },
            (None, Some(_)) => Err("relay presence provider is not configured".into()),
            (_, None) => Err("repository is not linked to a team relay space".into()),
        };

        let repo_identity = github_repo_identity(
            &event.repository.host,
            &event.repository.owner.login,
            &event.repository.name,
        );

        let mut evaluated_set: BTreeSet<u64> = BTreeSet::new();
        let mut queue: Vec<u64> = prs_to_evaluate;
        let mut check_runs: Vec<CheckRunResponse> = Vec::new();

        while let Some(target_num) = queue.pop() {
            if !evaluated_set.insert(target_num) {
                continue;
            }
            let Some(target_pr) = all_open_snapshot.iter().find(|p| p.number == target_num) else {
                continue;
            };
            let target_branch = target_pr.as_ref_branch();
            let peer_branches: Vec<RefBranch> = all_open_snapshot
                .iter()
                .filter(|p| p.number != target_num)
                .map(TrackedPullRequest::as_ref_branch)
                .collect();

            let mirror_clone = mirror_path.clone();
            let budget = self.config.analysis_budget;
            let ref_report = tokio::task::spawn_blocking(move || {
                analyze_ref_collisions(&mirror_clone, &target_branch, &peer_branches, budget)
            })
            .await
            .map_err(|e| CommandError::from(format!("collision analysis task failed: {e}")))?;

            let presence_report = match (&binding, &relay_snapshot) {
                (Some(b), Ok(snap)) => join_pr_with_relay_snapshot(
                    &b.space_id,
                    &b.space_key,
                    &repo_identity,
                    &ref_report.target_touched,
                    snap,
                ),
                (_, Err(reason)) => PresenceJoinReport::Unavailable {
                    reason: reason.clone(),
                },
                (None, Ok(_)) => PresenceJoinReport::Unavailable {
                    reason: "repository is not linked to a team relay space".into(),
                },
            };

            let check_req: CreateCheckRunRequest = build_collision_check_run(
                &self.config.check_run_name,
                &target_pr.head_oid,
                Some(format!("waylode-pr-{}", target_pr.number)),
                &ref_report,
                &presence_report,
            );

            // Publish: update existing Check Run if we already created one for this
            // exact head_oid, otherwise create a new Check Run.
            let resp = if let Some(existing_id) = target_pr.check_run_id {
                let update_req = UpdateCheckRunRequest {
                    status: Some(check_req.status),
                    conclusion: check_req.conclusion,
                    output: check_req.output,
                };
                self.publisher
                    .update_check_run(
                        &event.repository.owner.login,
                        &event.repository.name,
                        token.as_str(),
                        existing_id,
                        &update_req,
                    )
                    .await?
            } else {
                self.publisher
                    .create_check_run(
                        &event.repository.owner.login,
                        &event.repository.name,
                        token.as_str(),
                        &check_req,
                    )
                    .await?
            };

            // Record updated Check Run ID and newly discovered colliding peers so
            // competing PRs also get their Check Runs updated on the same event.
            let overlapping_peer_nums: BTreeSet<u64> = ref_report
                .peer_collisions
                .iter()
                .filter_map(|p| p.peer_id.parse::<u64>().ok())
                .collect();

            {
                let mut repos = self.repos.lock().unwrap_or_else(|e| e.into_inner());
                let state = repos.entry(repo_key).or_default();
                if let Some(entry) = state.open_prs.get_mut(&target_num) {
                    if entry.head_oid == target_pr.head_oid {
                        entry.check_run_id = Some(resp.id);
                    }
                }
                state
                    .affected_peers
                    .insert(target_num, overlapping_peer_nums.clone());
                for &peer_num in &overlapping_peer_nums {
                    state
                        .affected_peers
                        .entry(peer_num)
                        .or_default()
                        .insert(target_num);
                    if !evaluated_set.contains(&peer_num) && state.open_prs.contains_key(&peer_num)
                    {
                        queue.push(peer_num);
                    }
                }
            }

            check_runs.push(resp);
        }

        Ok(WebhookJobOutcome {
            evaluated_prs: evaluated_set.into_iter().collect(),
            check_runs,
            skipped: false,
            reason: None,
        })
    }

    /// Serves HTTP/1.1 webhook requests (`GET /healthz`, `POST /webhook`) on
    /// `listener` until `shutdown` resolves.
    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), CommandError> {
        loop {
            tokio::select! {
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
                accept_res = listener.accept() => {
                    let (stream, _) = accept_res
                        .map_err(|e| CommandError::from(format!("accept failed: {e}")))?;
                    let svc = Arc::clone(&self);
                    tokio::spawn(async move {
                        let _ = handle_http_connection(svc, stream).await;
                    });
                }
            }
        }
        Ok(())
    }
}

async fn handle_http_connection(
    svc: Arc<WebhookService>,
    mut stream: TcpStream,
) -> Result<(), String> {
    let req = tokio::time::timeout(Duration::from_secs(15), read_http_request(&mut stream))
        .await
        .map_err(|_| "request read timeout".to_string())??;

    let (status, body) = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/healthz") => (200, serde_json::json!({"ok": true}).to_string()),
        ("POST", "/webhook") => {
            let sig = req
                .headers
                .get("x-hub-signature-256")
                .map(String::as_str)
                .unwrap_or("");
            if !svc.verify_signature(&req.body, sig) {
                (
                    401,
                    serde_json::json!({"ok": false, "error": "invalid webhook signature"})
                        .to_string(),
                )
            } else {
                let event_type = req
                    .headers
                    .get("x-github-event")
                    .map(String::as_str)
                    .unwrap_or("");
                if event_type == "ping" {
                    (
                        200,
                        serde_json::json!({"ok": true, "pong": true}).to_string(),
                    )
                } else if event_type != "pull_request" {
                    (
                        202,
                        serde_json::json!({"ok": true, "ignored_event": event_type}).to_string(),
                    )
                } else {
                    match serde_json::from_slice::<PullRequestWebhookEvent>(&req.body) {
                        Ok(payload) => match svc.handle_pull_request_event(payload).await {
                            Ok(outcome) => (
                                200,
                                serde_json::to_string(&outcome)
                                    .unwrap_or_else(|_| r#"{"ok":true}"#.into()),
                            ),
                            Err(err) => (
                                500,
                                serde_json::json!({
                                    "ok": false,
                                    "error": err.into_message()
                                })
                                .to_string(),
                            ),
                        },
                        Err(err) => (
                            400,
                            serde_json::json!({
                                "ok": false,
                                "error": format!("invalid pull_request payload: {err}")
                            })
                            .to_string(),
                        ),
                    }
                }
            }
        }
        _ => (
            404,
            serde_json::json!({"ok": false, "error": "not found"}).to_string(),
        ),
    };

    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|e| format!("write response: {e}"))?;
    let _ = stream.shutdown().await;
    Ok(())
}

struct ParsedHttpRequest {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> Result<ParsedHttpRequest, String> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("read header: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF reading headers".into());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 64 * 1024 {
            return Err("HTTP headers exceeded 64 KiB".into());
        }
    };

    let header_text =
        std::str::from_utf8(&buf[..header_end - 4]).map_err(|_| "non-UTF8 HTTP headers")?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or("missing request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("missing method")?.to_string();
    let raw_path = parts.next().ok_or("missing path")?;
    let path = raw_path.split('?').next().unwrap_or(raw_path).to_string();

    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > MAX_WEBHOOK_BODY_BYTES {
        return Err(format!(
            "webhook payload exceeds {MAX_WEBHOOK_BODY_BYTES}-byte limit"
        ));
    }

    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(tmp.len());
        let n = stream
            .read(&mut tmp[..to_read])
            .await
            .map_err(|e| format!("read body: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF reading body".into());
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    Ok(ParsedHttpRequest {
        method,
        path,
        headers,
        body,
    })
}

/// Helper to compute a GitHub `X-Hub-Signature-256` header value (useful for
/// tests and webhook signing).
pub fn sign_webhook_body(secret: &[u8], body: &[u8]) -> String {
    format!("sha256={}", hex_encode(&hmac_sha256(secret, body)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_signature_validation_accepts_valid_and_rejects_tampered() {
        let secret = b"super-secret-webhook-key";
        let body = br#"{"action":"opened","number":1}"#;
        let sig = sign_webhook_body(secret, body);

        assert!(verify_webhook_signature(secret, body, &sig));
        assert!(!verify_webhook_signature(secret, b"{}", &sig));
        assert!(!verify_webhook_signature(b"wrong", body, &sig));
        assert!(!verify_webhook_signature(secret, body, "sha256=deadbeef"));
        assert!(!verify_webhook_signature(secret, body, ""));
        assert!(!verify_webhook_signature(b"", body, &sig));
    }

    #[test]
    fn bare_mirror_paths_are_isolated_per_installation() {
        let mgr = BareMirrorManager::new(PathBuf::from("/var/lib/waylode/mirrors"));
        let p1 = mgr.mirror_path(1001, 42);
        let p2 = mgr.mirror_path(2002, 42);
        assert_ne!(p1, p2);
        assert!(p1.ends_with("inst_1001/42.git"));
        assert!(p2.ends_with("inst_2002/42.git"));
    }
}
