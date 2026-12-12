//! Integration tests for persistent WAL SQLite GitHub cache, conditional
//! `If-None-Match` HTTP 304/200 handling, token redaction, and `RateGovernor`
//! header-driven cooldowns. Runs cleanly under `--no-default-features` as well
//! as full desktop builds.

use http::{HeaderMap, HeaderValue};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;
use url::Url;
use waylode_lib::github::cache::{GitHubSyncCache, HttpValidator};
use waylode_lib::github::http_client::{
    apply_rate_limit_headers, conditional_get_with_client, github_api_base, github_http_client,
    github_http_client_for_loopback_test, parse_rest_pr_detail, parse_rest_pr_diff,
    parse_rest_pr_list, rate_provider_key, redact_token, ConditionalResponse, HttpFetchError,
};
use waylode_lib::github::{
    GitHubContext, GitHubRepoRef, PullRequestDetail, PullRequestDiff, PullRequestInfo,
};
use waylode_lib::workbench::rate_governor::{RateGovernor, RateGovernorConfig};

fn sample_remote() -> GitHubRepoRef {
    GitHubRepoRef {
        host: "github.com".to_string(),
        owner: "octocat".to_string(),
        name: "hello-world".to_string(),
    }
}

fn sample_context(remote: &GitHubRepoRef) -> GitHubContext {
    GitHubContext {
        available: true,
        cli_present: true,
        host: remote.host.clone(),
        owner: remote.owner.clone(),
        repo: remote.name.clone(),
        html_url: remote.html_url(),
        pull_requests: vec![PullRequestInfo {
            number: 42,
            title: "Add persistent SQLite cache".to_string(),
            state: "OPEN".to_string(),
            head_ref: "feat/cache".to_string(),
            base_ref: "main".to_string(),
            url: "https://github.com/octocat/hello-world/pull/42".to_string(),
            is_draft: false,
            ci_status: "success".to_string(),
            created_at: "2026-12-01T00:00:00Z".to_string(),
            updated_at: "2026-12-02T00:00:00Z".to_string(),
            review_decision: "APPROVED".to_string(),
            first_review_at: "2026-12-01T01:00:00Z".to_string(),
            is_cross_repository: false,
            head_owner: "octocat".to_string(),
        }],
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
        error: None,
        warnings: Vec::new(),
        stale: None,
        cached_at_ms: None,
        rate_limit_retry_after_ms: None,
    }
}

fn sample_detail(number: u64, head_oid: &str) -> PullRequestDetail {
    PullRequestDetail {
        number,
        title: format!("PR #{number}"),
        state: "OPEN".to_string(),
        url: format!("https://github.com/octocat/hello-world/pull/{number}"),
        is_draft: false,
        author: "octocat".to_string(),
        head_ref: "feat/cache".to_string(),
        base_ref: "main".to_string(),
        head_oid: head_oid.to_string(),
        body: "Detailed body".to_string(),
        body_truncated: false,
        additions: 12,
        deletions: 3,
        changed_files: 2,
        mergeable: "MERGEABLE".to_string(),
        merge_state: "CLEAN".to_string(),
        review_decision: "APPROVED".to_string(),
        ci_status: "success".to_string(),
    }
}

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
    let url = Url::parse(&format!("http://{addr}/repos/octocat/hello-world/pulls")).unwrap();
    (url, handle)
}

#[test]
fn sqlite_wal_schema_persists_across_restart_and_prunes_by_age_and_diff_size() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("github-sync-cache.sqlite");
    let remote = sample_remote();
    let ctx = sample_context(&remote);
    let detail = sample_detail(42, "abc1234567890");
    let diff = PullRequestDiff {
        number: 42,
        patch: "diff --git a/a.rs b/a.rs\n+hello\n".to_string(),
        truncated: false,
        total_bytes: 32,
    };

    {
        let cache = GitHubSyncCache::open_at(&db_path).expect("open cache");
        assert_eq!(cache.journal_mode().unwrap().to_ascii_lowercase(), "wal");
        cache
            .put_repo_context(&remote, &ctx, Some("W/\"etag-ctx\""), None, 1_000)
            .unwrap();
        cache
            .put_pr_detail(&remote, &detail, Some("\"etag-pr\""), None, 1_000)
            .unwrap();
        cache
            .put_pr_diff(
                &remote,
                &detail.head_oid,
                &diff,
                Some("\"etag-diff\""),
                None,
                1_000,
            )
            .unwrap();
        cache
            .put_validator(
                "github.com/octocat/hello-world:prs",
                Some("\"etag-prs\""),
                None,
                1_000,
            )
            .unwrap();
    }

    // Reopen simulates cold restart.
    let reopened = GitHubSyncCache::open_at(&db_path).expect("reopen");
    let cached_ctx = reopened
        .get_repo_context(&remote)
        .unwrap()
        .expect("cached context");
    assert_eq!(cached_ctx.context.pull_requests.len(), 1);
    assert_eq!(cached_ctx.context.pull_requests[0].number, 42);

    let cached_detail = reopened
        .get_pr_detail(&remote, 42)
        .unwrap()
        .expect("cached detail");
    assert_eq!(cached_detail.detail, detail);

    let cached_diff = reopened
        .get_pr_diff(&remote, 42, Some("abc1234567890"), 2_000)
        .unwrap()
        .expect("cached diff");
    assert_eq!(cached_diff.diff, diff);

    // Insert 3 sized diffs and verify age + LRU byte-size pruning.
    for (num, oid, ts) in [
        (101, "oid-a", 9_000),
        (102, "oid-b", 9_100),
        (103, "oid-c", 9_200),
    ] {
        let d = PullRequestDiff {
            number: num,
            patch: "z".repeat(120),
            truncated: false,
            total_bytes: 120,
        };
        reopened
            .put_pr_diff(&remote, oid, &d, None, None, ts)
            .unwrap();
    }
    // Touch PR 101 so PR 102 is oldest by last_accessed_ms.
    let _ = reopened
        .get_pr_diff(&remote, 101, Some("oid-a"), 9_300)
        .unwrap();

    // At t=10_000 with max_age=5_000 (cutoff=5_000), entries from t=1_000..2_000 expire,
    // and max_diff_bytes=240 evicts PR 102 (120 bytes) leaving PR 101 & 103 (240 bytes).
    let stats = reopened.prune(10_000, 5_000, 240).unwrap();
    assert_eq!(stats.expired_contexts, 1);
    assert_eq!(stats.expired_pr_details, 1);
    assert_eq!(stats.expired_pr_diffs, 1);
    assert_eq!(stats.expired_validators, 1);
    assert_eq!(stats.evicted_diffs_for_size, 1);
    assert_eq!(stats.remaining_diff_bytes, 240);
    assert!(reopened
        .get_pr_diff(&remote, 102, Some("oid-b"), 10_001)
        .unwrap()
        .is_none());
    assert!(reopened
        .get_pr_diff(&remote, 101, Some("oid-a"), 10_001)
        .unwrap()
        .is_some());
    assert!(reopened
        .get_pr_diff(&remote, 103, Some("oid-c"), 10_001)
        .unwrap()
        .is_some());
}

#[test]
fn production_http_client_uses_rustls_ring_and_pins_ghe_hosts() {
    github_http_client().expect("rustls ring client must construct");
    assert_eq!(
        github_api_base("github.com").unwrap().as_str(),
        "https://api.github.com/"
    );
    assert_eq!(
        github_api_base("acme.ghe.com").unwrap().as_str(),
        "https://acme.ghe.com/api/v3"
    );
    assert!(github_api_base("not-github.example.com").is_err());
}

#[test]
fn conditional_etag_304_and_200_responses_behave_correctly() {
    let gov = RateGovernor::new(RateGovernorConfig::default());

    // 1) 304 Not Modified sends If-None-Match and consumes no rate-limit penalty.
    let resp_304 =
        "HTTP/1.1 304 Not Modified\r\nETag: \"v1\"\r\nContent-Length: 0\r\n\r\n".to_string();
    let (url_304, handle_304) = spawn_single_response_server(resp_304);
    let validator = HttpValidator {
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        updated_at_ms: 1_000,
    };
    let out_304 = conditional_get_with_client(
        &test_http_client(),
        &gov,
        "github.com",
        url_304,
        "application/vnd.github+json",
        Some(concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyz")),
        Some(&validator),
        1024 * 1024,
    )
    .expect("304 should succeed");
    assert_eq!(out_304, ConditionalResponse::NotModified);
    let raw_req = handle_304.join().expect("server");
    assert!(raw_req
        .to_ascii_lowercase()
        .contains("if-none-match: \"v1\""));

    // 2) 200 OK returns fresh JSON body and ETag.
    let body = r#"[{"number":9,"title":"Conditional PR","state":"open","html_url":"https://github.com/octocat/hello-world/pull/9","draft":false,"head":{"ref":"feat","sha":"1111"},"base":{"ref":"main","sha":"2222"}}]"#;
    let resp_200 = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: \"v2\"\r\nX-RateLimit-Remaining: 4998\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let (url_200, _handle_200) = spawn_single_response_server(resp_200);
    let out_200 = conditional_get_with_client(
        &test_http_client(),
        &gov,
        "github.com",
        url_200,
        "application/vnd.github+json",
        None,
        None,
        1024 * 1024,
    )
    .expect("200 should succeed");
    match out_200 {
        ConditionalResponse::Modified { body, etag, .. } => {
            assert_eq!(etag.as_deref(), Some("\"v2\""));
            let (prs, truncated) = parse_rest_pr_list(&body).expect("parse prs");
            assert!(!truncated);
            assert_eq!(prs.len(), 1);
            assert_eq!(prs[0].number, 9);
            assert_eq!(prs[0].title, "Conditional PR");
        }
        other => panic!("expected Modified, got {other:?}"),
    }

    // 3) PR detail and diff parsers work cleanly.
    let detail_json = br#"{"number":9,"title":"Conditional PR","state":"open","html_url":"https://github.com/octocat/hello-world/pull/9","draft":false,"user":{"login":"octocat"},"head":{"ref":"feat","sha":"1111"},"base":{"ref":"main","sha":"2222"},"body":"Hello","additions":5,"deletions":1,"changed_files":1,"mergeable":true,"mergeable_state":"clean"}"#;
    let detail = parse_rest_pr_detail(detail_json, None).expect("parse detail");
    assert_eq!(detail.head_oid, "1111");
    assert_eq!(detail.mergeable, "MERGEABLE");
    let diff = parse_rest_pr_diff(9, b"diff --git a/x b/x\n+ok\n");
    assert_eq!(diff.number, 9);
    assert!(!diff.truncated);
}

#[test]
fn rate_governor_header_driven_backoff_handles_429_zero_remaining_and_secondary_limits() {
    // HTTP 429 with Retry-After activates cooldown and short-circuits next request.
    let body = r#"{"message":"API rate limit exceeded"}"#;
    let resp_429 = format!(
        "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 25\r\nX-RateLimit-Remaining: 0\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let (url, _handle) = spawn_single_response_server(resp_429);
    let gov = RateGovernor::new(RateGovernorConfig::default());

    let err = conditional_get_with_client(
        &test_http_client(),
        &gov,
        "github.com",
        url.clone(),
        "application/vnd.github+json",
        None,
        None,
        1024 * 1024,
    )
    .expect_err("429 must return RateLimited");
    assert!(matches!(err, HttpFetchError::RateLimited { .. }));
    assert!(gov
        .backoff_remaining(&rate_provider_key("github.com"))
        .is_some());

    // Second request immediately returns RateLimited without connecting.
    let err2 = conditional_get_with_client(
        &test_http_client(),
        &gov,
        "github.com",
        url,
        "application/vnd.github+json",
        None,
        None,
        1024 * 1024,
    )
    .expect_err("active cooldown must block second call");
    assert!(matches!(err2, HttpFetchError::RateLimited { .. }));

    // X-RateLimit-Remaining: 0 with X-RateLimit-Reset activates cooldown even on 200.
    let gov_zero = RateGovernor::new(RateGovernorConfig::default());
    let mut headers = HeaderMap::new();
    headers.insert("x-ratelimit-remaining", HeaderValue::from_static("0"));
    headers.insert("x-ratelimit-reset", HeaderValue::from_static("2045"));
    assert!(
        apply_rate_limit_headers(&gov_zero, "corp.ghe.com", 200, &headers, b"[]", 2000).is_some()
    );
    assert!(gov_zero
        .backoff_remaining(&rate_provider_key("corp.ghe.com"))
        .is_some());

    // HTTP 403 secondary rate limit activates cooldown.
    let gov_sec = RateGovernor::new(RateGovernorConfig::default());
    let empty_headers = HeaderMap::new();
    assert!(apply_rate_limit_headers(
        &gov_sec,
        "github.com",
        403,
        &empty_headers,
        br#"{"message":"You have exceeded a secondary rate limit"}"#,
        2000
    )
    .is_some());
    assert!(gov_sec
        .backoff_remaining(&rate_provider_key("github.com"))
        .is_some());
}

#[test]
fn token_redaction_prevents_secret_leakage() {
    let secret = concat!("ghp_", "0123456789abcdefghijklmnopqrstuvwxyz");
    let err_msg = format!("HTTP error for Authorization: Bearer {secret} on api.github.com");
    let redacted = redact_token(&err_msg, Some(secret));
    assert!(!redacted.contains(secret));
    assert!(redacted.contains("[REDACTED]"));

    let redacted_no_hint = redact_token(&err_msg, None);
    assert!(!redacted_no_hint.contains(secret));
}
