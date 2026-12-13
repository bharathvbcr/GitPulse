//! End-to-end integration tests for the GitHub App webhook service,
//! Check Runs publishing, installation-isolated bare mirrors, cross-machine
//! zero-knowledge relay presence matching, and affected PR re-evaluation.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;
use waylode_lib::github::check_runs::GitHubCheckRunsClient;
use waylode_lib::github::presence_join::{
    github_repo_identity, repo_hash_bytes, scoped_path_hash_bytes, scoped_symbol_hash_bytes,
    HttpRelayPresenceProvider, RelayLaneSnapshot, RelayMemberSnapshot, RelayPresenceProvider,
    RelayPresenceSnapshot, RepoSpaceBinding,
};
use waylode_lib::github::webhook_service::{
    sign_webhook_body, BareMirrorManager, PullRequestWebhookEvent, StaticTokenProvider,
    WebhookGitRef, WebhookInstallation, WebhookOwner, WebhookPullRequest, WebhookRepository,
    WebhookService, WebhookServiceConfig,
};
use waylode_lib::procguard::LockedSpawn;
use zeroize::Zeroizing;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[derive(Debug, Clone)]
struct RecordedGitHubCall {
    method: String,
    path: String,
    body: serde_json::Value,
}

async fn spawn_mock_github_api(
    recorded: Arc<Mutex<Vec<RecordedGitHubCall>>>,
) -> (Url, tokio::sync::watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::watch::channel(false);

    tokio::spawn(async move {
        let mut next_id = 100u64;
        loop {
            tokio::select! {
                _ = rx.changed() => {
                    if *rx.borrow() {
                        break;
                    }
                }
                accept = listener.accept() => {
                    let Ok((mut sock, _)) = accept else { break };
                    let (method, path, body_bytes) = read_simple_http(&mut sock).await;
                    let body_json: serde_json::Value =
                        serde_json::from_slice(&body_bytes).unwrap_or(serde_json::Value::Null);
                    recorded.lock().unwrap().push(RecordedGitHubCall {
                        method: method.clone(),
                        path: path.clone(),
                        body: body_json.clone(),
                    });
                    let id = if method == "POST" {
                        let assigned = next_id;
                        next_id += 1;
                        assigned
                    } else {
                        path.rsplit('/')
                            .next()
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(100)
                    };
                    let conclusion = body_json
                        .get("conclusion")
                        .and_then(|v| v.as_str())
                        .unwrap_or("success");
                    let head_sha = body_json
                        .get("head_sha")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let resp_body = serde_json::json!({
                        "id": id,
                        "name": "Waylode Collision Radar",
                        "head_sha": head_sha,
                        "status": "completed",
                        "conclusion": conclusion,
                        "html_url": format!("https://github.com/acme/billing/runs/{id}")
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        }
    });

    (Url::parse(&format!("http://{addr}")).unwrap(), tx)
}

async fn spawn_mock_relay(
    snapshot: Arc<Mutex<RelayPresenceSnapshot>>,
) -> (Url, tokio::sync::watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, mut rx) = tokio::sync::watch::channel(false);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = rx.changed() => {
                    if *rx.borrow() {
                        break;
                    }
                }
                accept = listener.accept() => {
                    let Ok((mut sock, _)) = accept else { break };
                    let _ = read_simple_http(&mut sock).await;
                    let body = serde_json::to_string(&*snapshot.lock().unwrap()).unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                }
            }
        }
    });

    (Url::parse(&format!("http://{addr}")).unwrap(), tx)
}

async fn read_simple_http(sock: &mut TcpStream) -> (String, String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.unwrap();
        if n == 0 {
            return (String::new(), String::new(), Vec::new());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end - 4]);
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let content_len = lines
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = sock.read(&mut tmp).await.unwrap();
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    (method, path, body)
}

async fn post_webhook(
    addr: std::net::SocketAddr,
    event_name: &str,
    signature: &str,
    body: &[u8],
) -> (u16, serde_json::Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "POST /webhook HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nX-GitHub-Event: {event_name}\r\nX-Hub-Signature-256: {signature}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();

    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    let text = String::from_utf8_lossy(&resp);
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    let body_str = text.split("\r\n\r\n").nth(1).unwrap_or("{}");
    let json = serde_json::from_str(body_str).unwrap_or(serde_json::Value::Null);
    (status, json)
}

fn make_pr_event(
    action: &str,
    number: u64,
    branch: &str,
    base_oid: &str,
    head_oid: &str,
    clone_url: &str,
) -> PullRequestWebhookEvent {
    PullRequestWebhookEvent {
        action: action.into(),
        number,
        installation: Some(WebhookInstallation { id: 42 }),
        repository: WebhookRepository {
            id: 9001,
            name: "billing".into(),
            full_name: "acme/billing".into(),
            owner: WebhookOwner {
                login: "acme".into(),
            },
            clone_url: clone_url.into(),
            host: "github.com".into(),
        },
        pull_request: WebhookPullRequest {
            number,
            title: format!("PR #{number} ({branch})"),
            state: if action == "closed" { "closed" } else { "open" }.into(),
            merged: action == "closed",
            base: WebhookGitRef {
                ref_name: "main".into(),
                sha: base_oid.into(),
            },
            head: WebhookGitRef {
                ref_name: branch.into(),
                sha: head_oid.into(),
            },
        },
    }
}

fn setup_origin_repo() -> (TempDir, PathBuf, String, String, String, String) {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    std::fs::create_dir_all(origin.join("src")).unwrap();
    git(&origin, &["init", "-b", "main"]);
    std::fs::write(
        origin.join("src/billing.rs"),
        "pub fn charge(cents: u64) -> u64 {\n    let fee = 10;\n    cents + fee\n}\n\npub fn refund(cents: u64) -> u64 {\n    let penalty = 0;\n    cents - penalty\n}\n",
    )
    .unwrap();
    git(&origin, &["add", "."]);
    git(&origin, &["commit", "-m", "initial billing"]);
    let base_oid = git(&origin, &["rev-parse", "HEAD"]);

    // PR 1: edits charge()
    git(&origin, &["checkout", "-b", "feat/pr-1", &base_oid]);
    std::fs::write(
        origin.join("src/billing.rs"),
        "pub fn charge(cents: u64) -> u64 {\n    let fee = 25;\n    cents + fee\n}\n\npub fn refund(cents: u64) -> u64 {\n    let penalty = 0;\n    cents - penalty\n}\n",
    )
    .unwrap();
    git(&origin, &["commit", "-am", "pr1 charge fee"]);
    let pr1_oid = git(&origin, &["rev-parse", "HEAD"]);

    // PR 2: also edits charge() -> symbol collision + merge conflict with PR 1
    git(&origin, &["checkout", "-b", "feat/pr-2", &base_oid]);
    std::fs::write(
        origin.join("src/billing.rs"),
        "pub fn charge(cents: u64) -> u64 {\n    let fee = 50;\n    cents + fee\n}\n\npub fn refund(cents: u64) -> u64 {\n    let penalty = 0;\n    cents - penalty\n}\n",
    )
    .unwrap();
    git(&origin, &["commit", "-am", "pr2 charge fee"]);
    let pr2_oid = git(&origin, &["rev-parse", "HEAD"]);

    // PR 3: edits refund() -> disjoint from PR 1, but overlaps live agent on refund()
    git(&origin, &["checkout", "-b", "feat/pr-3", &base_oid]);
    std::fs::write(
        origin.join("src/billing.rs"),
        "pub fn charge(cents: u64) -> u64 {\n    let fee = 10;\n    cents + fee\n}\n\npub fn refund(cents: u64) -> u64 {\n    let penalty = 5;\n    cents - penalty\n}\n",
    )
    .unwrap();
    git(&origin, &["commit", "-am", "pr3 refund penalty"]);
    let pr3_oid = git(&origin, &["rev-parse", "HEAD"]);

    (tmp, origin, base_oid, pr1_oid, pr2_oid, pr3_oid)
}

#[tokio::test]
async fn end_to_end_webhook_signature_check_runs_presence_and_close_refresh() {
    common::unmetered_spawns();
    let (tmp, origin, base_oid, pr1_oid, pr2_oid, pr3_oid) = setup_origin_repo();
    let clone_url = format!("file://{}", origin.display());
    let mirrors_dir = tmp.path().join("mirrors");

    let recorded_github = Arc::new(Mutex::new(Vec::<RecordedGitHubCall>::new()));
    let (github_url, github_stop) = spawn_mock_github_api(Arc::clone(&recorded_github)).await;

    // Seed zero-knowledge relay presence: live agent editing `refund` in `src/billing.rs`.
    let space_key = b"team-space-secret-key-0123456789";
    let repo_id_str = github_repo_identity("github.com", "acme", "billing");
    let repo_hash = repo_hash_bytes(space_key, &repo_id_str).unwrap();
    let refund_sym_hash =
        scoped_symbol_hash_bytes(space_key, &repo_hash, "src/billing.rs", "refund").unwrap();
    let billing_file_hash =
        scoped_path_hash_bytes(space_key, &repo_hash, "src/billing.rs").unwrap();

    // Verify zero-knowledge property: the relay snapshot never contains plaintext paths or symbols.
    let relay_snap = RelayPresenceSnapshot {
        ttl_seconds: 120,
        capabilities: vec!["symbol_presence".into()],
        members: vec![RelayMemberSnapshot {
            account: "acct_teammate".into(),
            login: "teammate-dev".into(),
            device_id: "dev_mbp_2".into(),
            at: "2026-12-09T12:00:00Z".into(),
            lanes: vec![RelayLaneSnapshot {
                lane: "l-0123456789abcdef".into(),
                branch: "agent/refund-work".into(),
                repo_hash: Some(repo_hash),
                files_touched_hashes: vec![billing_file_hash],
                symbols_touched_hashes: vec![refund_sym_hash],
                base_sha: Some(base_oid.clone()),
            }],
        }],
    };
    let snap_json = serde_json::to_string(&relay_snap).unwrap();
    assert!(!snap_json.contains("src/billing.rs"));
    assert!(!snap_json.contains("refund\"") && !snap_json.contains(":\"refund\""));

    let (relay_url, relay_stop) = spawn_mock_relay(Arc::new(Mutex::new(relay_snap))).await;

    let secret = b"webhook-e2e-secret";
    let publisher = Arc::new(GitHubCheckRunsClient::new(github_url, true).unwrap());
    let relay = Arc::new(HttpRelayPresenceProvider::new(relay_url, None, true).unwrap())
        as Arc<dyn RelayPresenceProvider>;
    let tokens = Arc::new(StaticTokenProvider::new("ghs_scoped_test_token"));
    let mirrors = Arc::new(BareMirrorManager::new(mirrors_dir.clone()));

    let service = Arc::new(WebhookService::new(
        WebhookServiceConfig::new(std::str::from_utf8(secret).unwrap()),
        mirrors,
        publisher,
        tokens,
        Some(relay),
    ));
    service.bind_repo_space(
        "acme/billing",
        RepoSpaceBinding {
            space_id: "sp_team_1".into(),
            space_key: Zeroizing::new(space_key.to_vec()),
        },
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let webhook_addr = listener.local_addr().unwrap();
    let (srv_stop_tx, srv_stop_rx) = tokio::sync::watch::channel(false);
    let srv_handle = tokio::spawn(Arc::clone(&service).serve(listener, srv_stop_rx));

    // 1. Invalid webhook signature must be rejected with 401.
    let pr1_body = serde_json::to_vec(&make_pr_event(
        "opened",
        1,
        "feat/pr-1",
        &base_oid,
        &pr1_oid,
        &clone_url,
    ))
    .unwrap();
    let (bad_status, _) =
        post_webhook(webhook_addr, "pull_request", "sha256=deadbeef", &pr1_body).await;
    assert_eq!(bad_status, 401);

    // 2. Open PR #1 -> clean (no peer PRs, live agent is on `refund` while PR #1 is on `charge`).
    let sig1 = sign_webhook_body(secret, &pr1_body);
    let (st1, _) = post_webhook(webhook_addr, "pull_request", &sig1, &pr1_body).await;
    assert_eq!(st1, 200);
    {
        let calls = recorded_github.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].method, "POST");
        assert_eq!(calls[0].body["conclusion"], "success");
    }

    // Verify bare mirror is isolated under inst_42/9001.git and has NO working tree.
    let mirror = mirrors_dir.join("inst_42").join("9001.git");
    assert!(mirror.join("HEAD").is_file());
    assert!(mirror.join("objects").is_dir());
    assert!(
        !mirror.join("src").exists(),
        "bare mirror must never persist plaintext working tree"
    );

    // 3. Open PR #2 (also edits `charge`) -> PR #2 gets failing Check Run AND PR #1 is refreshed to failure.
    let pr2_body = serde_json::to_vec(&make_pr_event(
        "opened",
        2,
        "feat/pr-2",
        &base_oid,
        &pr2_oid,
        &clone_url,
    ))
    .unwrap();
    let sig2 = sign_webhook_body(secret, &pr2_body);
    let (st2, outcome2) = post_webhook(webhook_addr, "pull_request", &sig2, &pr2_body).await;
    assert_eq!(st2, 200);
    let eval2 = outcome2["evaluated_prs"].as_array().unwrap();
    assert_eq!(
        eval2.len(),
        2,
        "both PR #2 and affected PR #1 must be evaluated"
    );
    {
        let calls = recorded_github.lock().unwrap();
        // Call 1: POST PR #2 (failure), Call 2: PATCH PR #1 (failure).
        let pr2_call = calls
            .iter()
            .find(|c| c.method == "POST" && c.body["head_sha"] == pr2_oid)
            .expect("PR #2 check run created");
        assert_eq!(pr2_call.body["conclusion"], "failure");
        let anns = pr2_call.body["output"]["annotations"].as_array().unwrap();
        assert!(!anns.is_empty(), "expected inline file/line annotations");
        assert_eq!(anns[0]["path"], "src/billing.rs");
        assert!(
            anns[0]["message"].as_str().unwrap().contains("charge"),
            "annotation must name colliding symbol 'charge'"
        );

        let pr1_patch = calls
            .iter()
            .rev()
            .find(|c| c.method == "PATCH" && c.path.ends_with("/check-runs/100"))
            .expect("PR #1 check run patched to failure");
        assert_eq!(pr1_patch.body["conclusion"], "failure");
    }

    // 4. Close/merge PR #2 -> PR #1 is automatically re-evaluated and refreshed back to success!
    let pr2_close_body = serde_json::to_vec(&make_pr_event(
        "closed",
        2,
        "feat/pr-2",
        &base_oid,
        &pr2_oid,
        &clone_url,
    ))
    .unwrap();
    let sig_close = sign_webhook_body(secret, &pr2_close_body);
    let (st_close, _) =
        post_webhook(webhook_addr, "pull_request", &sig_close, &pr2_close_body).await;
    assert_eq!(st_close, 200);
    {
        let calls = recorded_github.lock().unwrap();
        let last = calls.last().unwrap();
        assert_eq!(last.method, "PATCH");
        assert!(last.path.ends_with("/check-runs/100"));
        assert_eq!(
            last.body["conclusion"], "success",
            "closing PR #2 must refresh PR #1 back to success"
        );
    }

    // 5. Open PR #3 (edits `refund`) -> disjoint from PR #1, but overlaps live agent on `refund`!
    let pr3_body = serde_json::to_vec(&make_pr_event(
        "opened",
        3,
        "feat/pr-3",
        &base_oid,
        &pr3_oid,
        &clone_url,
    ))
    .unwrap();
    let sig3 = sign_webhook_body(secret, &pr3_body);
    let (st3, _) = post_webhook(webhook_addr, "pull_request", &sig3, &pr3_body).await;
    assert_eq!(st3, 200);
    {
        let calls = recorded_github.lock().unwrap();
        let pr3_call = calls
            .iter()
            .find(|c| c.method == "POST" && c.body["head_sha"] == pr3_oid)
            .expect("PR #3 check run created");
        assert_eq!(
            pr3_call.body["conclusion"], "failure",
            "PR #3 must fail due to live agent symbol overlap on refund"
        );
        let anns = pr3_call.body["output"]["annotations"].as_array().unwrap();
        assert!(
            anns.iter().any(
                |a| a["message"].as_str().unwrap_or("").contains("teammate-dev")
                    && a["message"].as_str().unwrap_or("").contains("refund")
            ),
            "expected live agent symbol annotation for teammate-dev on refund: {anns:?}"
        );
    }

    let _ = srv_stop_tx.send(true);
    let _ = github_stop.send(true);
    let _ = relay_stop.send(true);
    let _ = srv_handle.await;
}

#[tokio::test]
async fn check_run_degrades_explicitly_when_relay_presence_is_unavailable() {
    common::unmetered_spawns();
    let (tmp, origin, base_oid, pr1_oid, _, _) = setup_origin_repo();
    let clone_url = format!("file://{}", origin.display());
    let recorded_github = Arc::new(Mutex::new(Vec::<RecordedGitHubCall>::new()));
    let (github_url, github_stop) = spawn_mock_github_api(Arc::clone(&recorded_github)).await;

    let publisher = Arc::new(GitHubCheckRunsClient::new(github_url, true).unwrap());
    let tokens = Arc::new(StaticTokenProvider::new("ghs_scoped_test_token"));
    let mirrors = Arc::new(BareMirrorManager::new(tmp.path().join("mirrors")));

    // No relay provider configured -> must degrade explicitly to neutral warning.
    let service = Arc::new(WebhookService::new(
        WebhookServiceConfig::new("secret"),
        mirrors,
        publisher,
        tokens,
        None,
    ));

    let outcome = service
        .handle_pull_request_event(make_pr_event(
            "opened",
            1,
            "feat/pr-1",
            &base_oid,
            &pr1_oid,
            &clone_url,
        ))
        .await
        .unwrap();
    assert_eq!(outcome.evaluated_prs, vec![1]);

    let calls = recorded_github.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body["conclusion"], "neutral");
    assert!(
        calls[0].body["output"]["summary"]
            .as_str()
            .unwrap()
            .contains("Relay presence degraded"),
        "summary must explicitly disclose relay presence degradation"
    );

    let _ = github_stop.send(true);
}
