//! In-process GitHub REST and GraphQL HTTP client with `ETag` caching.
//!
//! Routes read-only GitHub REST and GraphQL requests through Waylode's
//! existing `reqwest` + `rustls` TLS stack (no new crates, no subprocess spawn
//! per read) with an in-memory `ETag` / `If-None-Match` cache per endpoint key.
//! Unchanged REST polls return `304 Not Modified` and consume zero GitHub REST
//! quota. When token resolution is unavailable, callers fall back cleanly to
//! the `gh` CLI.

use super::rate_limit::{self, RateLimitCoordinator};
use super::{capture_command, GitHubRepoRef};
use crate::ipc_error::CommandError;
use http::header::{self, HeaderValue};
use http::Method;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use url::Url;
use zeroize::Zeroizing;

/// Upper bound on cached ETag responses in memory.
const MAX_ETAG_ENTRIES: usize = 512;
/// Hard safety cap on a single GitHub HTTP response body (16 MiB).
const MAX_GITHUB_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Request timeout for in-process GitHub API calls.
const GITHUB_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Connect timeout for in-process GitHub API calls.
const GITHUB_HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a `gh auth token` result is cached before re-checking.
const TOKEN_CACHE_TTL: Duration = Duration::from_secs(300);

/// Result of one GitHub HTTP request.
#[derive(Debug, Clone)]
pub struct GitHubHttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub etag: Option<String>,
    pub rate_limit_remaining: Option<u32>,
    pub rate_limit_limit: Option<u32>,
    pub rate_limit_reset: Option<u64>,
    /// True when the server answered `304 Not Modified` and `body` was served
    /// from the in-memory `ETag` cache.
    pub from_cache_304: bool,
}

/// Low-level HTTP transport abstraction so unit tests can inject deterministic
/// mock responses (`200` + `ETag`, `304 Not Modified`, `401`, `403`, etc.)
/// without touching the network.
pub trait GitHubHttpTransport: Send + Sync {
    fn send(
        &self,
        method: Method,
        url: &str,
        bearer_token: &str,
        if_none_match: Option<&str>,
        json_body: Option<&serde_json::Value>,
    ) -> Result<GitHubHttpResponse, CommandError>;
}

struct CachedEtagEntry {
    etag: String,
    body: Vec<u8>,
    last_used: Instant,
}

/// In-memory `ETag` / `If-None-Match` cache bounded to [`MAX_ETAG_ENTRIES`].
#[derive(Default)]
pub struct EtagCache {
    entries: Mutex<HashMap<String, CachedEtagEntry>>,
}

impl EtagCache {
    pub fn get_etag(&self, key: &str) -> Option<String> {
        let map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(key).map(|e| e.etag.clone())
    }

    pub fn get_body_and_touch(&self, key: &str) -> Option<Vec<u8>> {
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = map.get_mut(key)?;
        entry.last_used = Instant::now();
        Some(entry.body.clone())
    }

    pub fn put(&self, key: String, etag: String, body: Vec<u8>) {
        if etag.is_empty() {
            return;
        }
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        map.insert(
            key,
            CachedEtagEntry {
                etag,
                body,
                last_used: now,
            },
        );
        if map.len() > MAX_ETAG_ENTRIES {
            // Evict the stalest entry.
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
    }

    pub fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// Production `reqwest` + `rustls` transport reusing the relay's TLS config.
pub struct ReqwestGitHubTransport {
    client: reqwest::Client,
}

impl ReqwestGitHubTransport {
    pub fn build() -> Result<Self, CommandError> {
        let tls = crate::remote::tunnel::relay_tls_client_config().map_err(|e| {
            CommandError::from(format!("Cannot set up TLS for GitHub requests: {e}"))
        })?;
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(GITHUB_HTTP_TIMEOUT)
            .connect_timeout(GITHUB_HTTP_CONNECT_TIMEOUT)
            .user_agent(concat!("Waylode/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| CommandError::from("Failed to build GitHub HTTP client"))?;
        Ok(Self { client })
    }
}

impl GitHubHttpTransport for ReqwestGitHubTransport {
    fn send(
        &self,
        method: Method,
        url: &str,
        bearer_token: &str,
        if_none_match: Option<&str>,
        json_body: Option<&serde_json::Value>,
    ) -> Result<GitHubHttpResponse, CommandError> {
        let parsed =
            Url::parse(url).map_err(|_| CommandError::from("Invalid GitHub API request URL"))?;
        if parsed.scheme() != "https" {
            return Err(CommandError::from("GitHub API URL must use HTTPS"));
        }

        let mut auth_header = HeaderValue::from_str(&format!("Bearer {bearer_token}"))
            .map_err(|_| CommandError::from("Invalid GitHub authorization token"))?;
        auth_header.set_sensitive(true);

        let mut req = self
            .client
            .request(method, parsed)
            .header(header::ACCEPT, "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header(header::AUTHORIZATION, auth_header);

        if let Some(etag) = if_none_match {
            if let Ok(hv) = HeaderValue::from_str(etag) {
                req = req.header(header::IF_NONE_MATCH, hv);
            }
        }
        if let Some(body) = json_body {
            let encoded = serde_json::to_vec(body)
                .map_err(|e| CommandError::from(format!("Failed to encode GraphQL body: {e}")))?;
            req = req
                .header(header::CONTENT_TYPE, "application/json")
                .body(encoded);
        }

        let run =
            async move {
                let mut resp = req
                    .send()
                    .await
                    .map_err(|_| CommandError::from("GitHub HTTP request failed or timed out"))?;
                let status = resp.status().as_u16();
                let headers = resp.headers();
                let etag = headers
                    .get(header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                let rate_limit_remaining = parse_u32_header(headers, "x-ratelimit-remaining");
                let rate_limit_limit = parse_u32_header(headers, "x-ratelimit-limit");
                let rate_limit_reset = parse_u64_header(headers, "x-ratelimit-reset");

                let mut buf = Vec::new();
                if status != 304 {
                    while let Some(chunk) = resp.chunk().await.map_err(|_| {
                        CommandError::from("Failed reading GitHub HTTP response stream")
                    })? {
                        if buf.len().saturating_add(chunk.len()) > MAX_GITHUB_RESPONSE_BYTES {
                            return Err(CommandError::from(
                                "GitHub HTTP response exceeded safety cap",
                            ));
                        }
                        buf.extend_from_slice(&chunk);
                    }
                }
                Ok(GitHubHttpResponse {
                    status,
                    body: buf,
                    etag,
                    rate_limit_remaining,
                    rate_limit_limit,
                    rate_limit_reset,
                    from_cache_304: false,
                })
            };

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            tokio::task::block_in_place(|| handle.block_on(run))
        } else {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| CommandError::from(format!("Cannot create async runtime: {e}")))?;
            rt.block_on(run)
        }
    }
}

fn parse_u32_header(headers: &http::HeaderMap, name: &str) -> Option<u32> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn parse_u64_header(headers: &http::HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// Builds the REST API URL for a GitHub / GHES host and endpoint path.
pub fn rest_url(host: &str, endpoint: &str) -> String {
    let trimmed = endpoint.trim_start_matches('/');
    if host.eq_ignore_ascii_case("github.com") {
        format!("https://api.github.com/{trimmed}")
    } else {
        format!("https://{host}/api/v3/{trimmed}")
    }
}

/// Builds the GraphQL API URL for a GitHub / GHES host.
pub fn graphql_url(host: &str) -> String {
    if host.eq_ignore_ascii_case("github.com") {
        "https://api.github.com/graphql".to_string()
    } else {
        format!("https://{host}/api/graphql")
    }
}

/// Executes a conditional REST `GET` through `transport` using `etag_cache`
/// and updates `coordinator` with any rate-limit headers.
pub fn rest_get_with_cache(
    transport: &dyn GitHubHttpTransport,
    etag_cache: &EtagCache,
    coordinator: &RateLimitCoordinator,
    host: &str,
    endpoint: &str,
    token: &str,
) -> Result<GitHubHttpResponse, CommandError> {
    let url = rest_url(host, endpoint);
    let cache_key = format!("{}::{}", host.to_ascii_lowercase(), endpoint);
    let prior_etag = etag_cache.get_etag(&cache_key);

    let mut resp = transport.send(Method::GET, &url, token, prior_etag.as_deref(), None)?;

    coordinator.record_rest_headers(
        host,
        resp.rate_limit_remaining,
        resp.rate_limit_limit,
        resp.rate_limit_reset,
    );

    if resp.status == 304 {
        if let Some(cached_body) = etag_cache.get_body_and_touch(&cache_key) {
            resp.body = cached_body;
            resp.from_cache_304 = true;
            return Ok(resp);
        }
        // Defensive: server returned 304 but entry was evicted between lookup
        // and completion. Re-fetch unconditionally once.
        let mut retry = transport.send(Method::GET, &url, token, None, None)?;
        coordinator.record_rest_headers(
            host,
            retry.rate_limit_remaining,
            retry.rate_limit_limit,
            retry.rate_limit_reset,
        );
        if retry.status == 200 {
            if let Some(ref etag) = retry.etag {
                etag_cache.put(cache_key, etag.clone(), retry.body.clone());
            }
        }
        retry.from_cache_304 = false;
        return Ok(retry);
    }

    if resp.status == 200 {
        if let Some(ref etag) = resp.etag {
            etag_cache.put(cache_key, etag.clone(), resp.body.clone());
        }
    }
    Ok(resp)
}

/// Executes a GraphQL `POST` through `transport` and records both HTTP
/// rate-limit headers and the JSON `data.rateLimit` block in `coordinator`.
pub fn graphql_post_with_transport(
    transport: &dyn GitHubHttpTransport,
    coordinator: &RateLimitCoordinator,
    host: &str,
    query: &str,
    variables: &serde_json::Value,
    token: &str,
) -> Result<GitHubHttpResponse, CommandError> {
    let url = graphql_url(host);
    let body = serde_json::json!({
        "query": query,
        "variables": variables,
    });
    let resp = transport.send(Method::POST, &url, token, None, Some(&body))?;
    coordinator.record_rest_headers(
        host,
        resp.rate_limit_remaining,
        resp.rate_limit_limit,
        resp.rate_limit_reset,
    );
    if resp.status == 200 {
        record_graphql_rate_limit_from_body(coordinator, host, &resp.body);
    }
    Ok(resp)
}

/// Extracts `data.rateLimit.{cost, remaining, limit, resetAt}` from a GraphQL
/// response body and reports it to `coordinator`.
pub fn record_graphql_rate_limit_from_body(
    coordinator: &RateLimitCoordinator,
    host: &str,
    body: &[u8],
) {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(body) else {
        return;
    };
    let Some(rl) = val.get("data").and_then(|d| d.get("rateLimit")) else {
        return;
    };
    let cost = rl.get("cost").and_then(|v| v.as_u64()).map(|v| v as u32);
    let remaining = rl
        .get("remaining")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32);
    let limit = rl.get("limit").and_then(|v| v.as_u64()).map(|v| v as u32);
    let reset_epoch_secs = rl
        .get("resetAt")
        .and_then(|v| v.as_str())
        .and_then(rate_limit::parse_rfc3339_utc_epoch_secs);
    coordinator.record_graphql_rate_limit(host, cost, remaining, limit, reset_epoch_secs);
}

// ---------------------------------------------------------------------------
// Process-wide singletons & token resolution
// ---------------------------------------------------------------------------

struct CachedToken {
    token: Option<Zeroizing<String>>,
    fetched_at: Instant,
}

fn token_cache() -> &'static Mutex<HashMap<String, CachedToken>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CachedToken>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn shared_etag_cache() -> &'static EtagCache {
    static CACHE: OnceLock<EtagCache> = OnceLock::new();
    CACHE.get_or_init(EtagCache::default)
}

fn shared_transport() -> Option<&'static ReqwestGitHubTransport> {
    static TRANSPORT: OnceLock<Option<ReqwestGitHubTransport>> = OnceLock::new();
    TRANSPORT
        .get_or_init(|| match ReqwestGitHubTransport::build() {
            Ok(t) => Some(t),
            Err(e) => {
                log::warn!(
                    target: "github",
                    "in-process GitHub HTTP client unavailable; falling back to gh CLI: {}",
                    e.message()
                );
                None
            }
        })
        .as_ref()
}

/// Validates that a candidate token looks like a real GitHub credential
/// (non-empty, >= 10 chars, ASCII printable without whitespace/JSON delimiters).
fn is_plausible_github_token(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.len() >= 10
        && trimmed.len() <= 512
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Resolves a GitHub API token for `host` from environment variables or
/// `gh auth token`, returning `None` when unavailable so callers fall back to
/// the `gh` CLI.
pub fn resolve_github_token(host: &str) -> Option<Zeroizing<String>> {
    let is_dotcom = host.eq_ignore_ascii_case("github.com");
    let env_vars: &[&str] = if is_dotcom {
        &["GH_TOKEN", "GITHUB_TOKEN"]
    } else {
        &["GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN"]
    };
    for var in env_vars {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if is_plausible_github_token(trimmed) {
                return Some(Zeroizing::new(trimmed.to_string()));
            }
        }
    }

    let key = host.to_ascii_lowercase();
    {
        let cache = token_cache().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = cache.get(&key) {
            if entry.fetched_at.elapsed() < TOKEN_CACHE_TTL {
                return entry.token.clone();
            }
        }
    }

    // Use `-h <host>` for GHES (never `--hostname`, which some tests and older
    // `gh` stubs reject on subcommands).
    let mut args = vec!["auth", "token"];
    if !is_dotcom {
        args.push("-h");
        args.push(host);
    }
    let resolved = match capture_command("gh", &args, None, Duration::from_secs(5), &[]) {
        Ok(out) if out.success => {
            let text = String::from_utf8_lossy(&out.stdout);
            let trimmed = text.trim();
            if is_plausible_github_token(trimmed) {
                Some(Zeroizing::new(trimmed.to_string()))
            } else {
                None
            }
        }
        _ => None,
    };

    let mut cache = token_cache().lock().unwrap_or_else(PoisonError::into_inner);
    cache.insert(
        key,
        CachedToken {
            token: resolved.clone(),
            fetched_at: Instant::now(),
        },
    );
    resolved
}

/// Invalidates any cached token for `host` (e.g. after HTTP 401).
pub fn invalidate_cached_token(host: &str) {
    let mut cache = token_cache().lock().unwrap_or_else(PoisonError::into_inner);
    cache.remove(&host.to_ascii_lowercase());
}

/// Attempts a conditional REST `GET` via the in-process `reqwest` client.
/// Returns `Ok(None)` when token resolution or the HTTP client is unavailable,
/// signaling the caller to fall back to `gh` CLI.
pub fn try_rest_get(
    remote: &GitHubRepoRef,
    endpoint: &str,
) -> Result<Option<GitHubHttpResponse>, CommandError> {
    let Some(token) = resolve_github_token(&remote.host) else {
        return Ok(None);
    };
    let Some(transport) = shared_transport() else {
        return Ok(None);
    };
    let resp = rest_get_with_cache(
        transport,
        shared_etag_cache(),
        rate_limit::coordinator(),
        &remote.host,
        endpoint,
        token.as_str(),
    )?;
    if resp.status == 401 {
        invalidate_cached_token(&remote.host);
    }
    Ok(Some(resp))
}

/// Attempts a GraphQL `POST` via the in-process `reqwest` client.
/// Returns `Ok(None)` when token resolution or the HTTP client is unavailable,
/// signaling the caller to fall back to `gh` CLI.
pub fn try_graphql_post(
    remote: &GitHubRepoRef,
    query: &str,
    variables: &serde_json::Value,
) -> Result<Option<GitHubHttpResponse>, CommandError> {
    let Some(token) = resolve_github_token(&remote.host) else {
        return Ok(None);
    };
    let Some(transport) = shared_transport() else {
        return Ok(None);
    };
    let resp = graphql_post_with_transport(
        transport,
        rate_limit::coordinator(),
        &remote.host,
        query,
        variables,
        token.as_str(),
    )?;
    if resp.status == 401 {
        invalidate_cached_token(&remote.host);
    }
    Ok(Some(resp))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct MockEtagTransport {
        etag: String,
        body: Vec<u8>,
        quota_remaining: AtomicU32,
        seen_if_none_match: Mutex<Vec<Option<String>>>,
    }

    impl GitHubHttpTransport for MockEtagTransport {
        fn send(
            &self,
            _method: Method,
            _url: &str,
            _bearer_token: &str,
            if_none_match: Option<&str>,
            _json_body: Option<&serde_json::Value>,
        ) -> Result<GitHubHttpResponse, CommandError> {
            self.seen_if_none_match
                .lock()
                .unwrap()
                .push(if_none_match.map(str::to_string));

            if if_none_match == Some(self.etag.as_str()) {
                // 304 Not Modified does NOT decrement REST quota.
                let rem = self.quota_remaining.load(Ordering::SeqCst);
                return Ok(GitHubHttpResponse {
                    status: 304,
                    body: Vec::new(),
                    etag: Some(self.etag.clone()),
                    rate_limit_remaining: Some(rem),
                    rate_limit_limit: Some(5_000),
                    rate_limit_reset: Some(1_700_003_600),
                    from_cache_304: false,
                });
            }

            let rem = self.quota_remaining.fetch_sub(1, Ordering::SeqCst) - 1;
            Ok(GitHubHttpResponse {
                status: 200,
                body: self.body.clone(),
                etag: Some(self.etag.clone()),
                rate_limit_remaining: Some(rem),
                rate_limit_limit: Some(5_000),
                rate_limit_reset: Some(1_700_003_600),
                from_cache_304: false,
            })
        }
    }

    #[test]
    fn reqwest_github_transport_builds_with_existing_rustls_config() {
        ReqwestGitHubTransport::build()
            .unwrap_or_else(|e| panic!("GitHub HTTP client must build on rustls: {e:?}"));
    }

    #[test]
    fn repeated_rest_poll_hits_etag_cache_with_304_without_decrementing_quota() {
        let transport = MockEtagTransport {
            etag: r#"W/"runs-v1""#.to_string(),
            body: br#"{"total_count":1,"workflow_runs":[{"id":99}]}"#.to_vec(),
            quota_remaining: AtomicU32::new(5_000),
            seen_if_none_match: Mutex::new(Vec::new()),
        };
        let cache = EtagCache::default();
        let coord = RateLimitCoordinator::default();

        // First call: 200 OK, stores ETag, decrements quota to 4999.
        let first = rest_get_with_cache(
            &transport,
            &cache,
            &coord,
            "github.com",
            "repos/acme/app/actions/runs?per_page=100&page=1",
            "ghp_test_token_1234567890",
        )
        .unwrap();
        assert_eq!(first.status, 200);
        assert!(!first.from_cache_304);
        assert_eq!(first.body, transport.body);
        assert_eq!(transport.quota_remaining.load(Ordering::SeqCst), 4_999);

        // Second call: sends If-None-Match, gets 304 Not Modified, returns
        // cached body, and quota stays at 4999 (zero REST quota burned).
        let second = rest_get_with_cache(
            &transport,
            &cache,
            &coord,
            "github.com",
            "repos/acme/app/actions/runs?per_page=100&page=1",
            concat!("ghp_", "test_token_1234567890"),
        )
        .unwrap();
        assert_eq!(second.status, 304);
        assert!(second.from_cache_304);
        assert_eq!(second.body, transport.body);
        assert_eq!(transport.quota_remaining.load(Ordering::SeqCst), 4_999);

        let sent = transport.seen_if_none_match.lock().unwrap();
        assert_eq!(sent.as_slice(), &[None, Some(r#"W/"runs-v1""#.to_string())]);
    }

    #[test]
    fn plausible_token_check_rejects_fake_gh_json_array_output() {
        assert!(!is_plausible_github_token("[]"));
        assert!(!is_plausible_github_token(""));
        assert!(!is_plausible_github_token("gh: not logged in"));
        assert!(is_plausible_github_token(concat!(
            "ghp_",
            "1234567890abcdef"
        )));
        assert!(is_plausible_github_token(concat!(
            "github_",
            "pat_11AA_xyz-123"
        )));
    }
}
