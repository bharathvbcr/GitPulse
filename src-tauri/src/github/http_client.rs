//! Conditional GitHub REST HTTP read client with `ETag` / `Last-Modified`
//! revalidation, in-memory `gh auth token` caching, token redaction, and
//! [`RateGovernor`] header-driven cooldown enforcement.
//!
//! Uses the existing `reqwest` + `rustls` (`ring` provider, OS root store)
//! stack with zero OpenSSL / `native-tls` dependencies.

use crate::engine::process::run_command_in;
use crate::github::cache::HttpValidator;
use crate::github::{
    is_github_host, outcome, parse_pr_diff, sanitize_gh_body, sanitize_gh_title, GitHubRepoRef,
    IssueInfo, PullRequestDetail, PullRequestDiff, PullRequestInfo, ReleaseInfo, WorkflowRunInfo,
    PR_BODY_DISPLAY_BYTES,
};
use crate::workbench::rate_governor::RateGovernor;
use http::{header, HeaderMap, HeaderValue};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;
use zeroize::Zeroizing;

/// In-memory TTL for tokens obtained from `gh auth token`.
const TOKEN_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
/// Timeout for `gh auth token` subprocess lookup.
const TOKEN_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-request timeout for GitHub REST GET calls.
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// TCP/TLS connect timeout for GitHub REST GET calls.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard cap on JSON REST responses (2 MiB).
const MAX_JSON_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
/// Hard cap on unified diff responses (2 MiB before `parse_pr_diff` bounds to 512 KiB).
const MAX_DIFF_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// Maximum PRs kept in the open-PR list (matching `github::PR_DISPLAY_LIMIT`).
const PR_DISPLAY_LIMIT: usize = 50;
/// Maximum issues kept in the open-issue list.
const ISSUE_DISPLAY_LIMIT: usize = 50;
/// Maximum releases kept in the release list.
const RELEASE_DISPLAY_LIMIT: usize = 50;
/// Maximum workflow runs kept in the workflow-run list.
const RUN_DISPLAY_LIMIT: usize = 20;

#[derive(Debug)]
struct CachedToken {
    secret: Zeroizing<String>,
    fetched_at: Instant,
}

fn token_cache() -> &'static Mutex<HashMap<String, CachedToken>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Canonical `RateGovernor` provider key for a GitHub host.
pub fn rate_provider_key(host: &str) -> String {
    format!("github:{}", host.trim().to_ascii_lowercase())
}

/// Scrubs any secret token (both the active in-memory token and any credential
/// pattern recognized by `dc-redact`) from `text` so credentials never reach
/// SQLite, logs, or error strings.
pub fn redact_token(text: &str, token: Option<&str>) -> String {
    let mut scrubbed = text.to_string();
    if let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty()) {
        if scrubbed.contains(secret) {
            scrubbed = scrubbed.replace(secret, "[REDACTED]");
        }
    }
    dc_redact::redact_secrets(&scrubbed)
}

/// Returns `true` when custom proxy environment variables are configured.
/// Because `reqwest` is built without system-proxy features (`default-features = false`),
/// we fall back to `gh` CLI when a custom proxy is present so corporate/custom proxy
/// setups keep working identically to `gh`.
pub fn custom_proxy_configured() -> bool {
    [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|var| {
        std::env::var(var)
            .ok()
            .is_some_and(|val| !val.trim().is_empty())
    })
}

/// Builds the GitHub REST API base URL for `host` (pinning `github.com` to
/// `https://api.github.com` and GitHub Enterprise hosts to `https://<host>/api/v3`).
pub fn github_api_base(host: &str) -> Result<Url, String> {
    let normalized = host.trim().to_ascii_lowercase();
    if !is_github_host(&normalized) {
        return Err(format!("Refusing non-GitHub host '{normalized}'"));
    }
    let raw = if normalized == "github.com" {
        "https://api.github.com".to_string()
    } else {
        format!("https://{normalized}/api/v3")
    };
    let parsed = Url::parse(&raw).map_err(|e| format!("Invalid GitHub API URL: {e}"))?;
    if parsed.scheme() != "https" {
        return Err("GitHub API endpoint must use https://".to_string());
    }
    Ok(parsed)
}

/// Obtains a GitHub auth token for `host` via `gh auth token`, caching it in
/// memory only (never persisted to disk or SQLite).
pub fn get_gh_auth_token(host: &str) -> Result<Zeroizing<String>, String> {
    let key = host.trim().to_ascii_lowercase();
    if key.is_empty() {
        return Err("Empty GitHub hostname".to_string());
    }

    if let Ok(guard) = token_cache().lock() {
        if let Some(cached) = guard.get(&key) {
            if cached.fetched_at.elapsed() < TOKEN_CACHE_TTL {
                return Ok(Zeroizing::new(cached.secret.as_str().to_string()));
            }
        }
    }

    let args: Vec<&str> = if key == "github.com" {
        vec!["auth", "token"]
    } else {
        vec!["auth", "token", "--hostname", key.as_str()]
    };

    let stdout = run_command_in("gh", &args, TOKEN_LOOKUP_TIMEOUT, None)
        .map_err(|e| redact_token(&format!("gh auth token failed: {}", e.into_message()), None))?;

    let raw = String::from_utf8(stdout)
        .map_err(|_| "gh auth token returned non-UTF-8 output".to_string())?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || c == '\r' || c == '\n')
    {
        return Err("gh auth token returned an empty or invalid token".to_string());
    }

    let token = Zeroizing::new(trimmed.to_string());
    if let Ok(mut guard) = token_cache().lock() {
        guard.insert(
            key,
            CachedToken {
                secret: Zeroizing::new(token.as_str().to_string()),
                fetched_at: Instant::now(),
            },
        );
    }
    Ok(token)
}

/// Drops the in-memory cached token for `host` (e.g. after HTTP 401).
pub fn invalidate_cached_token(host: &str) {
    let key = host.trim().to_ascii_lowercase();
    if let Ok(mut guard) = token_cache().lock() {
        guard.remove(&key);
    }
}

/// Parsed rate-limit metadata extracted from GitHub HTTP response headers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RateLimitHeaders {
    pub remaining: Option<u64>,
    pub reset_epoch_secs: Option<u64>,
    pub retry_after: Option<Duration>,
}

impl RateLimitHeaders {
    /// Parses `X-RateLimit-Remaining`, `X-RateLimit-Reset`, and `Retry-After`
    /// headers from an HTTP response.
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let remaining = headers
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());

        let reset_epoch_secs = headers
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());

        let retry_after = headers
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(Duration::from_secs);

        Self {
            remaining,
            reset_epoch_secs,
            retry_after,
        }
    }

    /// Computes a cooldown hint duration from `Retry-After` or `X-RateLimit-Reset`.
    pub fn cooldown_hint(&self, now_epoch_secs: u64) -> Option<Duration> {
        if let Some(ra) = self.retry_after {
            return Some(ra.max(Duration::from_secs(1)));
        }
        if let Some(reset) = self.reset_epoch_secs {
            let delta = reset.saturating_sub(now_epoch_secs);
            if delta > 0 {
                return Some(Duration::from_secs(delta));
            }
            return Some(Duration::from_secs(1));
        }
        None
    }
}

/// Outcome of a conditional HTTP GET request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConditionalResponse {
    /// Server returned HTTP `304 Not Modified`; cached payload remains current
    /// and zero primary REST API quota was consumed.
    NotModified,
    /// Server returned HTTP `200 OK` with fresh payload and updated validators.
    Modified {
        body: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
}

/// Error category for direct HTTP reads so the sync coordinator knows whether
/// to serve stale SQLite cache (rate-limited) or fall back to `gh` CLI (auth/proxy).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpFetchError {
    /// Rate-limit active or triggered (`429`, `X-RateLimit-Remaining: 0`,
    /// `Retry-After`, or secondary rate-limit). Caller should serve cached
    /// SQLite snapshot with staleness metadata.
    RateLimited {
        retry_after: Duration,
        message: String,
    },
    /// Auth failed (missing `gh auth token`, 401, or non-rate-limit 403) or
    /// custom proxy configured; caller should fall back to `gh` CLI.
    FallbackToGh(String),
    /// Network or unexpected HTTP status error (already token-redacted).
    RequestFailed(String),
}

/// Builds the production `reqwest::Client` using the shared `rustls` `ring` TLS
/// configuration (`crate::remote::tunnel::relay_tls_client_config`).
pub fn github_http_client() -> Result<reqwest::Client, String> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| format!("Cannot configure rustls ring TLS for GitHub client: {e}"))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(HTTP_REQUEST_TIMEOUT)
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| "Failed to build GitHub HTTP client".to_string())
}

/// Builds a `reqwest::Client` using the shared `rustls` `ring` TLS config
/// without `https_only(true)` so loopback HTTP integration tests can exercise
/// `conditional_get_with_client` against a local `TcpListener`.
#[doc(hidden)]
pub fn github_http_client_for_loopback_test() -> Result<reqwest::Client, String> {
    let tls = crate::remote::tunnel::relay_tls_client_config()
        .map_err(|e| format!("Cannot configure rustls ring TLS for test client: {e}"))?;
    reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| "Failed to build loopback test HTTP client".to_string())
}

fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn is_secondary_rate_limit_body(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    text.contains("secondary rate limit")
        || text.contains("rate limit exceeded")
        || text.contains("abuse detection")
}

fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Applies GitHub rate-limit response header semantics to `governor`.
/// Returns `Some(cooldown)` when the response indicates rate limiting (HTTP 429,
/// `X-RateLimit-Remaining: 0`, `Retry-After`, or secondary rate-limit 403).
pub fn apply_rate_limit_headers(
    governor: &RateGovernor,
    host: &str,
    status: u16,
    headers: &HeaderMap,
    body: &[u8],
    now_epoch_secs: u64,
) -> Option<Duration> {
    let provider = rate_provider_key(host);
    let parsed = RateLimitHeaders::from_headers(headers);

    let is_rate_limited = status == 429
        || parsed.remaining == Some(0)
        || (status == 403 && (parsed.retry_after.is_some() || is_secondary_rate_limit_body(body)));

    if is_rate_limited {
        let hint = parsed.cooldown_hint(now_epoch_secs);
        let delay = governor.record_rate_limit(&provider, hint);
        return Some(delay);
    }

    if (200..400).contains(&status) {
        governor.record_success(&provider);
    }
    None
}

/// Executes a conditional HTTP GET request against `url` using `client`,
/// honoring `RateGovernor` cooldowns, sending `If-None-Match` / `If-Modified-Since`,
/// and scrubbing `token` from any returned error string.
#[allow(clippy::too_many_arguments)]
pub fn conditional_get_with_client(
    client: &reqwest::Client,
    governor: &RateGovernor,
    host: &str,
    url: Url,
    accept: &str,
    token: Option<&str>,
    validator: Option<&HttpValidator>,
    max_bytes: usize,
) -> Result<ConditionalResponse, HttpFetchError> {
    let provider = rate_provider_key(host);
    if let Some(remaining) = governor.backoff_remaining(&provider) {
        return Err(HttpFetchError::RateLimited {
            retry_after: remaining,
            message: format!(
                "GitHub API rate limit cooldown active for {host} (retry in {}s)",
                remaining.as_secs().max(1)
            ),
        });
    }

    let mut req = client
        .get(url)
        .header(header::ACCEPT, accept)
        .header("X-GitHub-Api-Version", "2022-11-28");

    if let Some(secret) = token.map(str::trim).filter(|s| !s.is_empty()) {
        let mut hv = HeaderValue::from_str(&format!("Bearer {secret}"))
            .map_err(|_| HttpFetchError::FallbackToGh("Invalid GitHub auth token header".into()))?;
        hv.set_sensitive(true);
        req = req.header(header::AUTHORIZATION, hv);
    }

    if let Some(v) = validator {
        if let Some(etag) = v.etag.as_deref().filter(|s| !s.is_empty()) {
            if let Ok(hv) = HeaderValue::from_str(etag) {
                req = req.header(header::IF_NONE_MATCH, hv);
            }
        } else if let Some(lm) = v.last_modified.as_deref().filter(|s| !s.is_empty()) {
            if let Ok(hv) = HeaderValue::from_str(lm) {
                req = req.header(header::IF_MODIFIED_SINCE, hv);
            }
        }
    }

    let run = async move {
        let mut resp = req.send().await.map_err(|e| {
            HttpFetchError::RequestFailed(redact_token(
                &format!("GitHub HTTP request failed: {e}"),
                token,
            ))
        })?;
        let status = resp.status().as_u16();
        let headers = resp.headers().clone();

        if status == 304 {
            // 304 Not Modified does not consume primary REST rate-limit quota.
            let _ = apply_rate_limit_headers(
                governor,
                host,
                status,
                &headers,
                &[],
                current_epoch_secs(),
            );
            return Ok(ConditionalResponse::NotModified);
        }

        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| {
            HttpFetchError::RequestFailed(redact_token(
                &format!("Failed reading GitHub HTTP response: {e}"),
                token,
            ))
        })? {
            if body.len().saturating_add(chunk.len()) > max_bytes {
                return Err(HttpFetchError::RequestFailed(format!(
                    "GitHub HTTP response exceeded {max_bytes} byte safety cap"
                )));
            }
            body.extend_from_slice(&chunk);
        }

        if let Some(cooldown) = apply_rate_limit_headers(
            governor,
            host,
            status,
            &headers,
            &body,
            current_epoch_secs(),
        ) {
            if status == 429 || status == 403 {
                return Err(HttpFetchError::RateLimited {
                    retry_after: cooldown,
                    message: format!(
                        "GitHub API rate limit reached (HTTP {status}; retry in {}s)",
                        cooldown.as_secs().max(1)
                    ),
                });
            }
        }

        if status == 401 {
            invalidate_cached_token(host);
            return Err(HttpFetchError::FallbackToGh(
                "GitHub HTTP authentication returned 401 Unauthorized".into(),
            ));
        }
        if status == 403 {
            return Err(HttpFetchError::FallbackToGh(
                "GitHub HTTP returned 403 Forbidden".into(),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(HttpFetchError::RequestFailed(format!(
                "GitHub HTTP returned status {status}"
            )));
        }

        let etag = header_string(&headers, "etag");
        let last_modified = header_string(&headers, "last-modified");
        Ok(ConditionalResponse::Modified {
            body,
            etag,
            last_modified,
        })
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(run))
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| {
                HttpFetchError::RequestFailed(format!("Cannot create async runtime: {e}"))
            })?;
        rt.block_on(run)
    }
}

/// Performs a conditional GET against a GitHub REST endpoint for `remote`,
/// obtaining the in-memory `gh auth token` and using the production rustls client.
pub fn conditional_get_github(
    remote: &GitHubRepoRef,
    path_and_query: &str,
    accept: &str,
    validator: Option<&HttpValidator>,
    max_bytes: usize,
) -> Result<ConditionalResponse, HttpFetchError> {
    if custom_proxy_configured() {
        return Err(HttpFetchError::FallbackToGh(
            "Custom proxy environment detected; falling back to gh CLI".into(),
        ));
    }

    let base = github_api_base(&remote.host).map_err(HttpFetchError::FallbackToGh)?;
    let full_url = format!(
        "{}/{}",
        base.as_str().trim_end_matches('/'),
        path_and_query.trim_start_matches('/')
    );
    let url = Url::parse(&full_url)
        .map_err(|e| HttpFetchError::RequestFailed(format!("Invalid GitHub API URL: {e}")))?;

    let token = get_gh_auth_token(&remote.host).map_err(HttpFetchError::FallbackToGh)?;
    let client = github_http_client().map_err(HttpFetchError::FallbackToGh)?;

    conditional_get_with_client(
        &client,
        RateGovernor::shared(),
        &remote.host,
        url,
        accept,
        Some(token.as_str()),
        validator,
        max_bytes,
    )
}

// ---------------------------------------------------------------------------
// GitHub REST JSON -> Waylode domain payload parsers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct RestUser {
    #[serde(default)]
    login: String,
}

#[derive(Debug, Deserialize)]
struct RestLabel {
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct RestRepoStub {
    #[serde(default)]
    full_name: String,
    owner: Option<RestUser>,
}

#[derive(Debug, Deserialize)]
struct RestBranchRef {
    #[serde(rename = "ref", default)]
    ref_name: String,
    #[serde(default)]
    sha: String,
    repo: Option<RestRepoStub>,
}

#[derive(Debug, Deserialize)]
struct RestPullRequest {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    user: Option<RestUser>,
    head: RestBranchRef,
    base: RestBranchRef,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    additions: u64,
    #[serde(default)]
    deletions: u64,
    #[serde(default)]
    changed_files: u64,
    #[serde(default)]
    mergeable: Option<bool>,
    #[serde(default)]
    mergeable_state: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestIssue {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    labels: Vec<RestLabel>,
    #[serde(default)]
    updated_at: String,
    user: Option<RestUser>,
    /// Present when this REST `/issues` item is actually a Pull Request.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct RestRelease {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    html_url: String,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRunsEnvelope {
    #[serde(default)]
    workflow_runs: Vec<RestWorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRun {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    display_title: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    head_branch: Option<String>,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    created_at: Option<String>,
    #[serde(default)]
    run_started_at: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    event: Option<String>,
}

/// Parses GitHub REST `GET /repos/{owner}/{repo}/pulls` JSON into `PullRequestInfo`s.
pub fn parse_rest_pr_list(body: &[u8]) -> Result<(Vec<PullRequestInfo>, bool), String> {
    let mut raw: Vec<RestPullRequest> = serde_json::from_slice(body)
        .map_err(|e| format!("Failed parsing GitHub REST pull requests: {e}"))?;
    let truncated = raw.len() > PR_DISPLAY_LIMIT;
    raw.truncate(PR_DISPLAY_LIMIT);

    let prs = raw
        .into_iter()
        .map(|pr| {
            let head_full = pr
                .head
                .repo
                .as_ref()
                .map(|r| r.full_name.as_str())
                .unwrap_or("");
            let base_full = pr
                .base
                .repo
                .as_ref()
                .map(|r| r.full_name.as_str())
                .unwrap_or("");
            let is_cross_repository =
                !head_full.is_empty() && !base_full.is_empty() && head_full != base_full;
            let head_owner = pr
                .head
                .repo
                .as_ref()
                .and_then(|r| r.owner.as_ref())
                .map(|u| u.login.clone())
                .or_else(|| pr.user.as_ref().map(|u| u.login.clone()))
                .unwrap_or_default();

            PullRequestInfo {
                number: pr.number,
                title: sanitize_gh_title(&pr.title),
                state: pr.state.to_ascii_uppercase(),
                head_ref: pr.head.ref_name,
                base_ref: pr.base.ref_name,
                url: pr.html_url,
                is_draft: pr.draft,
                ci_status: "unknown".to_string(),
                created_at: pr.created_at,
                updated_at: pr.updated_at,
                review_decision: String::new(),
                first_review_at: String::new(),
                is_cross_repository,
                head_owner,
            }
        })
        .collect();
    Ok((prs, truncated))
}

/// Parses GitHub REST `GET /repos/{owner}/{repo}/pulls/{number}` JSON into [`PullRequestDetail`].
pub fn parse_rest_pr_detail(
    body: &[u8],
    prior: Option<&PullRequestDetail>,
) -> Result<PullRequestDetail, String> {
    let pr: RestPullRequest = serde_json::from_slice(body)
        .map_err(|e| format!("Failed parsing GitHub REST pull request detail: {e}"))?;

    let clean_body = sanitize_gh_body(pr.body.as_deref().unwrap_or(""));
    let body_truncated = clean_body.len() > PR_BODY_DISPLAY_BYTES;
    let body = if body_truncated {
        let mut cut = PR_BODY_DISPLAY_BYTES;
        while !clean_body.is_char_boundary(cut) {
            cut -= 1;
        }
        clean_body[..cut].to_string()
    } else {
        clean_body
    };

    let mergeable = match pr.mergeable {
        Some(true) => "MERGEABLE".to_string(),
        Some(false) => "CONFLICTING".to_string(),
        None => "UNKNOWN".to_string(),
    };
    let merge_state = pr
        .mergeable_state
        .unwrap_or_else(|| "UNKNOWN".to_string())
        .to_ascii_uppercase();

    // Preserve GraphQL-only review/CI fields from prior cache when head_oid is unchanged.
    let same_head = prior.is_some_and(|p| !p.head_oid.is_empty() && p.head_oid == pr.head.sha);
    let review_decision = if same_head {
        prior.map(|p| p.review_decision.clone()).unwrap_or_default()
    } else {
        String::new()
    };
    let ci_status = if same_head {
        prior
            .map(|p| p.ci_status.clone())
            .unwrap_or_else(|| "unknown".to_string())
    } else {
        "unknown".to_string()
    };

    Ok(PullRequestDetail {
        number: pr.number,
        title: sanitize_gh_title(&pr.title),
        state: pr.state.to_ascii_uppercase(),
        url: pr.html_url,
        is_draft: pr.draft,
        author: pr.user.map(|u| u.login).unwrap_or_default(),
        head_ref: pr.head.ref_name,
        base_ref: pr.base.ref_name,
        head_oid: pr.head.sha,
        body,
        body_truncated,
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        mergeable,
        merge_state,
        review_decision,
        ci_status,
    })
}

/// Parses GitHub REST `GET /repos/{owner}/{repo}/issues` JSON (filtering out PRs).
pub fn parse_rest_issue_list(body: &[u8]) -> Result<(Vec<IssueInfo>, bool), String> {
    let raw: Vec<RestIssue> = serde_json::from_slice(body)
        .map_err(|e| format!("Failed parsing GitHub REST issues: {e}"))?;
    let mut issues: Vec<IssueInfo> = raw
        .into_iter()
        .filter(|item| item.pull_request.is_none())
        .map(|issue| IssueInfo {
            number: issue.number,
            title: sanitize_gh_title(&issue.title),
            state: issue.state.to_ascii_uppercase(),
            url: issue.html_url,
            labels: issue.labels.into_iter().map(|l| l.name).collect(),
            updated_at: issue.updated_at,
            author: issue.user.map(|u| u.login).unwrap_or_default(),
        })
        .collect();
    let truncated = issues.len() > ISSUE_DISPLAY_LIMIT;
    issues.truncate(ISSUE_DISPLAY_LIMIT);
    Ok((issues, truncated))
}

/// Parses GitHub REST `GET /repos/{owner}/{repo}/releases` JSON.
pub fn parse_rest_release_list(body: &[u8]) -> Result<(Vec<ReleaseInfo>, bool), String> {
    let mut raw: Vec<RestRelease> = serde_json::from_slice(body)
        .map_err(|e| format!("Failed parsing GitHub REST releases: {e}"))?;
    let truncated = raw.len() > RELEASE_DISPLAY_LIMIT;
    raw.truncate(RELEASE_DISPLAY_LIMIT);

    let latest_idx = raw.iter().position(|r| !r.draft && !r.prerelease);
    let releases = raw
        .into_iter()
        .enumerate()
        .map(|(idx, rel)| ReleaseInfo {
            tag_name: rel.tag_name.clone(),
            name: rel.name.unwrap_or_else(|| rel.tag_name.clone()),
            is_draft: rel.draft,
            is_prerelease: rel.prerelease,
            is_latest: latest_idx == Some(idx),
            published_at: rel.published_at.unwrap_or_default(),
            created_at: rel.created_at.unwrap_or_default(),
            url: rel.html_url,
        })
        .collect();
    Ok((releases, truncated))
}

/// Parses GitHub REST `GET /repos/{owner}/{repo}/actions/runs` JSON.
pub fn parse_rest_workflow_runs(body: &[u8]) -> Result<(Vec<WorkflowRunInfo>, bool), String> {
    let envelope: RestWorkflowRunsEnvelope = serde_json::from_slice(body)
        .map_err(|e| format!("Failed parsing GitHub REST workflow runs: {e}"))?;
    let mut raw = envelope.workflow_runs;
    let truncated = raw.len() > RUN_DISPLAY_LIMIT;
    raw.truncate(RUN_DISPLAY_LIMIT);

    let runs = raw
        .into_iter()
        .map(|run| {
            let status = run.status.unwrap_or_default();
            let conclusion = run.conclusion.unwrap_or_default();
            WorkflowRunInfo {
                id: run.id,
                name: run.name.unwrap_or_default(),
                title: run.display_title.unwrap_or_default(),
                outcome: outcome::classify(&status, &conclusion),
                status,
                conclusion,
                head_branch: run.head_branch.unwrap_or_default(),
                url: run.html_url,
                created_at: run.created_at.unwrap_or_default(),
                started_at: run.run_started_at.unwrap_or_default(),
                updated_at: run.updated_at.unwrap_or_default(),
                head_sha: run.head_sha.unwrap_or_default(),
                event: run.event.unwrap_or_default(),
            }
        })
        .collect();
    Ok((runs, truncated))
}

/// Conditional fetch helpers for each GitHub REST read endpoint.
pub fn fetch_prs_conditional(
    remote: &GitHubRepoRef,
    validator: Option<&HttpValidator>,
) -> Result<ConditionalResponse, HttpFetchError> {
    let path = format!(
        "repos/{}/{}/pulls?state=open&per_page={}",
        remote.owner,
        remote.name,
        PR_DISPLAY_LIMIT + 1
    );
    conditional_get_github(
        remote,
        &path,
        "application/vnd.github+json",
        validator,
        MAX_JSON_RESPONSE_BYTES,
    )
}

pub fn fetch_issues_conditional(
    remote: &GitHubRepoRef,
    validator: Option<&HttpValidator>,
) -> Result<ConditionalResponse, HttpFetchError> {
    let path = format!(
        "repos/{}/{}/issues?state=open&per_page={}",
        remote.owner,
        remote.name,
        ISSUE_DISPLAY_LIMIT + 1
    );
    conditional_get_github(
        remote,
        &path,
        "application/vnd.github+json",
        validator,
        MAX_JSON_RESPONSE_BYTES,
    )
}

pub fn fetch_releases_conditional(
    remote: &GitHubRepoRef,
    validator: Option<&HttpValidator>,
) -> Result<ConditionalResponse, HttpFetchError> {
    let path = format!(
        "repos/{}/{}/releases?per_page={}",
        remote.owner,
        remote.name,
        RELEASE_DISPLAY_LIMIT + 1
    );
    conditional_get_github(
        remote,
        &path,
        "application/vnd.github+json",
        validator,
        MAX_JSON_RESPONSE_BYTES,
    )
}

pub fn fetch_workflow_runs_conditional(
    remote: &GitHubRepoRef,
    validator: Option<&HttpValidator>,
) -> Result<ConditionalResponse, HttpFetchError> {
    let path = format!(
        "repos/{}/{}/actions/runs?per_page={}",
        remote.owner,
        remote.name,
        RUN_DISPLAY_LIMIT + 1
    );
    conditional_get_github(
        remote,
        &path,
        "application/vnd.github+json",
        validator,
        MAX_JSON_RESPONSE_BYTES,
    )
}

pub fn fetch_pr_detail_conditional(
    remote: &GitHubRepoRef,
    number: u64,
    validator: Option<&HttpValidator>,
) -> Result<ConditionalResponse, HttpFetchError> {
    let path = format!("repos/{}/{}/pulls/{number}", remote.owner, remote.name);
    conditional_get_github(
        remote,
        &path,
        "application/vnd.github+json",
        validator,
        MAX_JSON_RESPONSE_BYTES,
    )
}

pub fn fetch_pr_diff_conditional(
    remote: &GitHubRepoRef,
    number: u64,
    validator: Option<&HttpValidator>,
) -> Result<ConditionalResponse, HttpFetchError> {
    let path = format!("repos/{}/{}/pulls/{number}", remote.owner, remote.name);
    conditional_get_github(
        remote,
        &path,
        "application/vnd.github.v3.diff",
        validator,
        MAX_DIFF_RESPONSE_BYTES,
    )
}

/// Parses a raw HTTP diff body into [`PullRequestDiff`].
pub fn parse_rest_pr_diff(number: u64, body: &[u8]) -> PullRequestDiff {
    let patch = String::from_utf8_lossy(body);
    parse_pr_diff(number, &patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::rate_governor::RateGovernorConfig;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn test_http_client() -> reqwest::Client {
        github_http_client_for_loopback_test().expect("test client")
    }

    fn spawn_single_response_server(response: String) -> (Url, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let received = String::from_utf8_lossy(&buf[..n]).to_string();
            stream.write_all(response.as_bytes()).expect("write");
            stream.flush().expect("flush");
            received
        });
        let url = Url::parse(&format!("http://{addr}/repos/octocat/hello/pulls")).unwrap();
        (url, handle)
    }

    #[test]
    fn production_client_builds_with_rustls_ring_tls() {
        github_http_client().expect("github_http_client must build with rustls ring TLS");
    }

    #[test]
    fn ghe_host_pinning_builds_expected_api_bases() {
        assert_eq!(
            github_api_base("github.com").unwrap().as_str(),
            "https://api.github.com/"
        );
        assert_eq!(
            github_api_base("corp.ghe.com").unwrap().as_str(),
            "https://corp.ghe.com/api/v3"
        );
        assert!(github_api_base("evil.example.com").is_err());
    }

    #[test]
    fn conditional_get_sends_if_none_match_and_handles_304() {
        let resp =
            "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nContent-Length: 0\r\n\r\n".to_string();
        let (url, handle) = spawn_single_response_server(resp);
        let gov = RateGovernor::new(RateGovernorConfig::default());
        let validator = HttpValidator {
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            updated_at_ms: 1_000,
        };

        let result = conditional_get_with_client(
            &test_http_client(),
            &gov,
            "github.com",
            url,
            "application/vnd.github+json",
            Some("test-secret-token-12345"),
            Some(&validator),
            MAX_JSON_RESPONSE_BYTES,
        )
        .expect("304 should succeed");

        assert_eq!(result, ConditionalResponse::NotModified);
        let raw_req = handle.join().expect("server thread");
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("if-none-match: \"v1\""),
            "expected If-None-Match header in request: {raw_req}"
        );
        assert!(gov
            .backoff_remaining(&rate_provider_key("github.com"))
            .is_none());
    }

    #[test]
    fn conditional_get_200_returns_body_and_etag() {
        let body = r#"[{"number":7,"title":"Fast PR","state":"open","html_url":"https://github.com/o/r/pull/7","draft":false,"head":{"ref":"feat","sha":"abc123"},"base":{"ref":"main","sha":"def456"}}]"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: W/\"etag-7\"\r\nX-RateLimit-Remaining: 4999\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let (url, _handle) = spawn_single_response_server(resp);
        let gov = RateGovernor::new(RateGovernorConfig::default());

        let result = conditional_get_with_client(
            &test_http_client(),
            &gov,
            "github.com",
            url,
            "application/vnd.github+json",
            None,
            None,
            MAX_JSON_RESPONSE_BYTES,
        )
        .expect("200 should succeed");

        match result {
            ConditionalResponse::Modified {
                body: bytes, etag, ..
            } => {
                assert_eq!(etag.as_deref(), Some("W/\"etag-7\""));
                let (prs, truncated) = parse_rest_pr_list(&bytes).expect("parse PR list");
                assert!(!truncated);
                assert_eq!(prs.len(), 1);
                assert_eq!(prs[0].number, 7);
                assert_eq!(prs[0].title, "Fast PR");
            }
            other => panic!("expected Modified, got {other:?}"),
        }
    }

    #[test]
    fn rate_limit_429_and_retry_after_activate_rate_governor_cooldown() {
        let body = r#"{"message":"API rate limit exceeded"}"#;
        let resp = format!(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 30\r\nX-RateLimit-Remaining: 0\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let (url, _handle) = spawn_single_response_server(resp);
        let gov = RateGovernor::new(RateGovernorConfig::default());

        let err = conditional_get_with_client(
            &test_http_client(),
            &gov,
            "github.com",
            url.clone(),
            "application/vnd.github+json",
            None,
            None,
            MAX_JSON_RESPONSE_BYTES,
        )
        .expect_err("429 should return RateLimited");

        match err {
            HttpFetchError::RateLimited { retry_after, .. } => {
                assert!(retry_after >= Duration::from_secs(15));
            }
            other => panic!("expected RateLimited, got {other:?}"),
        }

        // Subsequent request is immediately short-circuited by RateGovernor without hitting network.
        assert!(gov
            .backoff_remaining(&rate_provider_key("github.com"))
            .is_some());
        let second = conditional_get_with_client(
            &test_http_client(),
            &gov,
            "github.com",
            url,
            "application/vnd.github+json",
            None,
            None,
            MAX_JSON_RESPONSE_BYTES,
        )
        .expect_err("second call should be blocked by governor");
        assert!(matches!(second, HttpFetchError::RateLimited { .. }));
    }

    #[test]
    fn zero_remaining_header_on_200_proactively_activates_cooldown() {
        let mut headers = HeaderMap::new();
        headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
        headers.insert("x-ratelimit-reset", HeaderValue::from_static("1060"));
        let gov = RateGovernor::new(RateGovernorConfig::default());

        let delay = apply_rate_limit_headers(&gov, "github.com", 200, &headers, b"[]", 1000);
        assert!(delay.is_some());
        assert!(gov
            .backoff_remaining(&rate_provider_key("github.com"))
            .is_some());
    }

    #[test]
    fn token_redaction_scrubs_both_active_token_and_github_pat_patterns() {
        let token = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyz");
        let raw = format!("request failed with Authorization: Bearer {token}");
        let scrubbed = redact_token(&raw, Some(token));
        assert!(!scrubbed.contains(token));
        assert!(scrubbed.contains("[REDACTED]"));

        // Even without passing `token`, dc-redact scrubs GitHub PAT shapes.
        let scrubbed_without_hint = redact_token(&raw, None);
        assert!(!scrubbed_without_hint.contains(token));
    }
}
