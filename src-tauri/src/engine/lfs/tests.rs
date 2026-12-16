//! Unit and integration tests for the native Rust Git LFS engine.
//!
//! Covers pointer parsing, `.gitattributes` safe editing, SHA-256 mismatch
//! rejection, mock HTTP Batch API download/upload into `.git/lfs/objects`,
//! mock LFS Locks REST API, and progress callbacks.

use super::*;
use crate::engine::git_writer::CloneOptions;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use tempfile::TempDir;

/// Minimal in-process HTTP/1.1 mock LFS server for deterministic batch & locks tests.
fn spawn_mock_lfs_server(
    expected_oid: String,
    payload: Vec<u8>,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://{addr}/info/lfs");
    let base_for_thread = base_url.clone();

    let handle = thread::spawn(move || {
        // Serve up to 6 requests (batch + object download + locks calls) then exit.
        for _ in 0..6 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = vec![0u8; 16 * 1024];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");

            if first_line.starts_with("POST /info/lfs/objects/batch ") {
                let body = serde_json::json!({
                    "transfer": "basic",
                    "objects": [{
                        "oid": expected_oid,
                        "size": payload.len(),
                        "actions": {
                            "download": {
                                "href": format!("{base_for_thread}/objects/{expected_oid}"),
                                "header": {}
                            }
                        }
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            } else if first_line.starts_with(&format!("GET /info/lfs/objects/{expected_oid} ")) {
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&payload);
                let _ = stream.flush();
            } else if first_line.starts_with("GET /info/lfs/locks ") {
                let body = serde_json::json!({
                    "locks": [{
                        "id": "lock-42",
                        "path": "assets/hero.png",
                        "locked_at": "2026-12-15T12:00:00Z",
                        "owner": { "name": "alice" }
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            } else if first_line.starts_with("POST /info/lfs/locks ") {
                let body = serde_json::json!({
                    "lock": {
                        "id": "lock-99",
                        "path": "assets/model.bin",
                        "locked_at": "2026-12-15T12:05:00Z",
                        "owner": { "name": "bob" }
                    }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 201 Created\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            } else if first_line.starts_with("POST /info/lfs/locks/lock-99/unlock ") {
                let body = serde_json::json!({
                    "lock": {
                        "id": "lock-99",
                        "path": "assets/model.bin",
                        "locked_at": "2026-12-15T12:05:00Z",
                        "owner": { "name": "bob" }
                    }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            } else {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.flush();
            }
        }
    });

    (base_url, handle)
}

#[test]
fn parses_and_formats_valid_lfs_v1_pointer() {
    let oid = storage::sha256_bytes(b"hello lfs payload");
    let text = pointer::format_pointer(&oid, 17).expect("format pointer");
    let parsed = pointer::parse_pointer(&text).expect("parse pointer");
    assert_eq!(parsed.version, pointer::LFS_POINTER_VERSION);
    assert_eq!(parsed.oid, oid);
    assert_eq!(parsed.size, 17);

    assert!(pointer::parse_pointer("not a pointer").is_none());
    assert!(pointer::parse_pointer(
        "version https://git-lfs.github.com/spec/v1\noid sha256:short\nsize 1\n"
    )
    .is_none());
}

#[test]
fn rejects_sha256_mismatch_before_committing_to_object_store() {
    let tmp = TempDir::new().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    fs::create_dir_all(&git_dir).expect("mkdir .git");

    let real_bytes = b"corrupted payload bytes";
    let wrong_oid = storage::sha256_bytes(b"expected payload bytes");

    let err = storage::store_verified_bytes(
        &git_dir,
        &wrong_oid,
        Some(real_bytes.len() as u64),
        real_bytes,
    )
    .expect_err("must reject SHA-256 mismatch");
    let err_msg = format!("{err:?}");
    assert!(
        err_msg.contains("SHA-256 verification failed"),
        "unexpected error: {err_msg}"
    );
    assert!(
        !storage::has_object(&git_dir, &wrong_oid),
        "mismatched object must never be committed to .git/lfs/objects"
    );
}

#[test]
fn mock_batch_api_downloads_verifies_and_stores_object_with_progress() {
    let tmp = TempDir::new().expect("tempdir");
    let git_dir = tmp.path().join(".git");
    fs::create_dir_all(&git_dir).expect("mkdir .git");

    let payload = b"native rust git lfs batch download verified payload!".to_vec();
    let oid = storage::sha256_bytes(&payload);
    let (base_url, _server) = spawn_mock_lfs_server(oid.clone(), payload.clone());

    let auth_ctx = loopback_auth(base_url.clone());
    let specs = vec![batch::BatchObjectSpec {
        oid: oid.clone(),
        size: payload.len() as u64,
        path: Some("assets/sample.bin".into()),
    }];

    let mut progress_events = Vec::new();
    let outcome = batch::batch_download(&git_dir, &auth_ctx, &specs, &mut |evt| {
        progress_events.push(evt.clone());
    })
    .expect("batch download succeeds");

    assert_eq!(outcome.transferred_objects, 1);
    assert_eq!(outcome.transferred_bytes, payload.len() as u64);
    assert!(storage::has_object(&git_dir, &oid));
    let stored = fs::read(storage::object_path(&git_dir, &oid).unwrap()).unwrap();
    assert_eq!(stored, payload);
    assert!(
        progress_events
            .iter()
            .any(|e| e.done && e.bytes_transferred == payload.len() as u64),
        "expected completion progress event"
    );

    // Exercise mock Locks REST API against the same server.
    let listed = locks::list_locks(&auth_ctx).expect("list locks");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "lock-42");

    let created = locks::create_lock(&auth_ctx, "assets/model.bin").expect("create lock");
    assert_eq!(created.id, "lock-99");

    let unlocked = locks::delete_lock(&auth_ctx, "lock-99", false).expect("unlock");
    assert_eq!(unlocked.id, "lock-99");
}

#[test]
fn gitattributes_track_and_untrack_preserves_unrelated_rules() {
    let tmp = TempDir::new().expect("tempdir");
    let attr = tmp.path().join(".gitattributes");
    fs::write(&attr, "# Keep LF\n*.rs text eol=lf\n").expect("write .gitattributes");

    assert!(attributes::track_pattern(tmp.path(), "*.psd").expect("track"));
    assert!(!attributes::track_pattern(tmp.path(), "*.psd").expect("duplicate track"));

    let patterns = attributes::list_tracked_patterns(tmp.path()).expect("list");
    assert_eq!(patterns, vec!["*.psd"]);
    assert!(attributes::matches_any_pattern("art/hero.psd", &patterns));
    assert!(!attributes::matches_any_pattern("src/main.rs", &patterns));

    assert!(attributes::untrack_pattern(tmp.path(), "*.psd").expect("untrack"));
    let remaining = fs::read_to_string(&attr).expect("read .gitattributes");
    assert!(remaining.contains("# Keep LF"));
    assert!(remaining.contains("*.rs text eol=lf"));
    assert!(!remaining.contains("*.psd"));
}

#[test]
fn auth_parses_ssh_and_https_remotes_and_redacts_debug() {
    let ssh = auth::parse_ssh_remote("git@github.com:org/repo.git").expect("scp ssh");
    assert_eq!(ssh.host, "git@github.com");
    assert_eq!(ssh.remote_path, "org/repo.git");
    assert_eq!(ssh.port, None);

    let ssh_url =
        auth::parse_ssh_remote("ssh://git@example.com:2222/team/assets.git").expect("ssh url");
    assert_eq!(ssh_url.host, "git@example.com");
    assert_eq!(ssh_url.port, Some(2222));
    assert_eq!(ssh_url.remote_path, "team/assets.git");

    assert_eq!(
        auth::derive_lfs_endpoint_from_remote("https://github.com/org/repo"),
        Some("https://github.com/org/repo.git/info/lfs".into())
    );

    let mut headers = HashMap::new();
    headers.insert("Authorization".into(), "Bearer super-secret-token".into());
    let ctx = auth::LfsEndpointAuth::new("https://example.com/info/lfs".into(), headers);
    let debug_str = format!("{ctx:?}");
    assert!(!debug_str.contains("super-secret-token"));
}

#[test]
fn preserves_clone_options_skip_lfs_smudge() {
    let opts = CloneOptions {
        skip_lfs_smudge: true,
        ..CloneOptions::default()
    };
    assert!(opts.skip_lfs_smudge);
}

#[test]
fn bench_10_runs_status_and_batch_download_median_and_spread() {
    use crate::test_support::{git_in, git_repo};
    use std::time::Instant;

    let repo = git_repo();
    let payload: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
    let oid = storage::sha256_bytes(&payload);
    let ptr_text = pointer::format_pointer(&oid, payload.len() as u64).expect("format");
    fs::create_dir_all(repo.path().join("assets")).expect("mkdir assets");
    fs::write(repo.path().join("assets/blob.bin"), &ptr_text).expect("write pointer");
    attributes::track_pattern(repo.path(), "*.bin").expect("track *.bin");
    git_in(repo.path(), &["add", ".gitattributes", "assets/blob.bin"]);
    git_in(repo.path(), &["commit", "-q", "-m", "add lfs pointer"]);

    let repo_path = repo.path().to_string_lossy().into_owned();
    let mut status_ms: Vec<f64> = Vec::with_capacity(10);
    for _ in 0..10 {
        let t0 = Instant::now();
        let st = status(&repo_path).expect("lfs status");
        status_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(st.objects.len(), 1);
        assert_eq!(st.objects[0].oid, oid);
    }

    // Serve 10 batch downloads (20 HTTP requests total).
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let base_url = format!("http://{addr}/info/lfs");
    let base_for_thread = base_url.clone();
    let oid_clone = oid.clone();
    let payload_clone = payload.clone();
    let server = thread::spawn(move || {
        for _ in 0..20 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let Ok(n) = stream.read(&mut buf) else {
                continue;
            };
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("POST /info/lfs/objects/batch ") {
                let body = serde_json::json!({
                    "transfer": "basic",
                    "objects": [{
                        "oid": oid_clone,
                        "size": payload_clone.len(),
                        "actions": {
                            "download": {
                                "href": format!("{base_for_thread}/objects/{oid_clone}"),
                                "header": {}
                            }
                        }
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            } else if first.starts_with(&format!("GET /info/lfs/objects/{oid_clone} ")) {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload_clone.len()
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&payload_clone);
                let _ = stream.flush();
            }
        }
    });

    let git_dir = repo.path().join(".git");
    let auth_ctx = loopback_auth(base_url);
    let specs = vec![batch::BatchObjectSpec {
        oid: oid.clone(),
        size: payload.len() as u64,
        path: Some("assets/blob.bin".into()),
    }];

    let mut download_ms: Vec<f64> = Vec::with_capacity(10);
    for _ in 0..10 {
        if let Ok(p) = storage::object_path(&git_dir, &oid) {
            let _ = fs::remove_file(p);
        }
        let mut noop = |_p: &LfsTransferProgress| {};
        let t0 = Instant::now();
        let out =
            batch::batch_download(&git_dir, &auth_ctx, &specs, &mut noop).expect("batch download");
        download_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(out.transferred_objects, 1);
    }
    let _ = server.join();

    status_ms.sort_by(|a, b| a.total_cmp(b));
    download_ms.sort_by(|a, b| a.total_cmp(b));
    let median = |v: &[f64]| (v[4] + v[5]) / 2.0;
    let status_med = median(&status_ms);
    let dl_med = median(&download_ms);
    let mb_per_sec = (payload.len() as f64 / (1024.0 * 1024.0)) / (dl_med / 1000.0);
    println!(
        "LFS_BENCH_10_RUNS status_ms: median={status_med:.2} min={:.2} max={:.2} | batch_download_256k_ms: median={dl_med:.2} min={:.2} max={:.2} throughput={mb_per_sec:.1} MB/s",
        status_ms[0],
        status_ms[9],
        download_ms[0],
        download_ms[9],
    );
}

#[test]
fn legacy_hawser_pointer_version_accepted_on_read_canonical_on_write() {
    let oid = "c".repeat(64);
    let legacy = format!("version https://hawser.github.com/spec/v1\noid sha256:{oid}\nsize 42\n");
    let parsed = pointer::parse_pointer(&legacy).expect("legacy hawser v1 pointer must parse");
    assert_eq!(parsed.oid, oid);
    assert_eq!(parsed.size, 42);

    let formatted = pointer::format_pointer(&oid, 42).expect("format canonical");
    assert!(formatted.starts_with("version https://git-lfs.github.com/spec/v1\n"));
}

#[test]
fn endpoint_url_preserves_query_and_ssh_quoting_preserves_apostrophe() {
    let auth = auth::LfsEndpointAuth::new(
        "https://lfs.example.com/repo.git/info/lfs/?token=abc".to_string(),
        HashMap::new(),
    );
    assert_eq!(
        auth.endpoint_url(&["objects", "batch"]).unwrap(),
        "https://lfs.example.com/repo.git/info/lfs/objects/batch?token=abc"
    );
    assert_eq!(
        auth.endpoint_url(&["locks", "42", "unlock"]).unwrap(),
        "https://lfs.example.com/repo.git/info/lfs/locks/42/unlock?token=abc"
    );
    assert_eq!(
        auth::shell_quote_posix_arg("team/o'brien/repo.git"),
        "'team/o'\\''brien/repo.git'"
    );
}

#[test]
fn smudge_does_not_overwrite_locally_modified_file() {
    let repo = crate::test_support::git_repo();
    let git_dir = repo.path().join(".git");
    let original = b"original-lfs-bytes-12345";
    let oid = storage::sha256_bytes(original);
    storage::store_verified_bytes(&git_dir, &oid, Some(original.len() as u64), original)
        .expect("seed cache");

    // 1. Working tree has a locally modified file (different length & not a pointer): must NOT overwrite.
    let asset = repo.path().join("assets/hero.bin");
    fs::create_dir_all(asset.parent().unwrap()).unwrap();
    fs::write(
        &asset,
        b"user uncommitted edits that are longer than original",
    )
    .unwrap();

    let outcome = storage::smudge_object_to_worktree(
        repo.path(),
        &git_dir,
        "assets/hero.bin",
        &oid,
        original.len() as u64,
    )
    .expect("smudge check");
    assert_eq!(outcome, storage::SmudgeOutcome::SkippedModified);
    assert_eq!(
        fs::read(&asset).unwrap(),
        b"user uncommitted edits that are longer than original"
    );

    // 2. Working tree has an unchanged placeholder pointer for `oid`: MUST smudge.
    let ptr = pointer::format_pointer(&oid, original.len() as u64).unwrap();
    fs::write(&asset, ptr.as_bytes()).unwrap();
    let outcome2 = storage::smudge_object_to_worktree(
        repo.path(),
        &git_dir,
        "assets/hero.bin",
        &oid,
        original.len() as u64,
    )
    .expect("smudge placeholder");
    assert_eq!(outcome2, storage::SmudgeOutcome::Smudged);
    assert_eq!(fs::read(&asset).unwrap(), original);
}

#[test]
fn prune_retains_objects_referenced_by_older_unpushed_commits() {
    let repo = crate::test_support::git_repo();
    let git_dir = repo.path().join(".git");

    let old_payload = b"old-commit-lfs-blob";
    let old_oid = storage::sha256_bytes(old_payload);
    let new_payload = b"new-commit-lfs-blob";
    let new_oid = storage::sha256_bytes(new_payload);
    let orphan_payload = b"truly-unreferenced-lfs-blob";
    let orphan_oid = storage::sha256_bytes(orphan_payload);

    // Commit 1 references `old_oid`.
    fs::write(
        repo.path().join("model.bin"),
        pointer::format_pointer(&old_oid, old_payload.len() as u64).unwrap(),
    )
    .unwrap();
    crate::test_support::git_in(repo.path(), &["add", "model.bin"]);
    crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "v1"]);

    // Commit 2 replaces `model.bin` with `new_oid`.
    fs::write(
        repo.path().join("model.bin"),
        pointer::format_pointer(&new_oid, new_payload.len() as u64).unwrap(),
    )
    .unwrap();
    crate::test_support::git_in(repo.path(), &["add", "model.bin"]);
    crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "v2"]);

    // Seed all three objects in `.git/lfs/objects`.
    storage::store_verified_bytes(
        &git_dir,
        &old_oid,
        Some(old_payload.len() as u64),
        old_payload,
    )
    .unwrap();
    storage::store_verified_bytes(
        &git_dir,
        &new_oid,
        Some(new_payload.len() as u64),
        new_payload,
    )
    .unwrap();
    storage::store_verified_bytes(
        &git_dir,
        &orphan_oid,
        Some(orphan_payload.len() as u64),
        orphan_payload,
    )
    .unwrap();

    let repo_path = repo.path().to_string_lossy().into_owned();
    let mut noop = |_p: &LfsTransferProgress| {};
    let (_verdict, res) = execute_action_with(
        &repo_path,
        &LfsAction::Prune,
        |_argv| {
            Ok(crate::harness::PolicyVerdict {
                status: crate::harness::PolicyStatus::Allowed,
                checked: true,
                target: "git lfs prune".into(),
                rule: String::new(),
                severity: String::new(),
                reason: String::new(),
                demoted: String::new(),
                task_id: String::new(),
                grant_id: String::new(),
                granted_by: String::new(),
                widened: String::new(),
                degraded: Vec::new(),
                detail: String::new(),
                detail_code: String::new(),
            })
        },
        &mut noop,
    )
    .expect("prune should succeed");

    assert_eq!(res.pruned_objects, 1);
    assert!(
        storage::has_object(&git_dir, &old_oid),
        "object from older unpushed commit must be retained"
    );
    assert!(
        storage::has_object(&git_dir, &new_oid),
        "object from current HEAD must be retained"
    );
    assert!(
        !storage::has_object(&git_dir, &orphan_oid),
        "truly unreferenced object must be pruned"
    );
}

#[test]
fn batch_upload_rejects_unexpected_response_oid_and_emits_done_on_skipped_rows() {
    let dir = TempDir::new().expect("tempdir");
    let git_dir = dir.path().join(".git");
    let requested_bytes = b"requested-upload-object";
    let requested_oid = storage::sha256_bytes(requested_bytes);
    let secret_bytes = b"unrelated-cached-object";
    let secret_oid = storage::sha256_bytes(secret_bytes);

    storage::store_verified_bytes(
        &git_dir,
        &requested_oid,
        Some(requested_bytes.len() as u64),
        requested_bytes,
    )
    .unwrap();
    storage::store_verified_bytes(
        &git_dir,
        &secret_oid,
        Some(secret_bytes.len() as u64),
        secret_bytes,
    )
    .unwrap();

    // 1. Malicious server responds with `secret_oid` instead of `requested_oid`.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}/info/lfs");
    let secret_oid_for_srv = secret_oid.clone();
    let base_for_srv = base_url.clone();
    let srv = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = vec![0u8; 8192];
            let _ = stream.read(&mut buf);
            let body = serde_json::json!({
                "transfer": "basic",
                "objects": [{
                    "oid": secret_oid_for_srv,
                    "size": 23,
                    "actions": {
                        "upload": { "href": format!("{base_for_srv}/upload"), "header": {} }
                    }
                }]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let auth_ctx = loopback_auth(base_url);
    let specs = vec![batch::BatchObjectSpec {
        oid: requested_oid.clone(),
        size: requested_bytes.len() as u64,
        path: Some("a.bin".into()),
    }];
    let mut noop = |_p: &LfsTransferProgress| {};
    let err = batch::batch_upload(&git_dir, &auth_ctx, &specs, &mut noop)
        .expect_err("unexpected OID in batch upload response must be rejected");
    assert!(format!("{err:?}").contains("unexpected object OID"));
    let _ = srv.join();

    // 2. Server already has the requested object (no `actions`): must emit `done: true`.
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let base_url2 = format!("http://{addr2}/info/lfs");
    let req_oid_for_srv = requested_oid.clone();
    let req_len = requested_bytes.len();
    let srv2 = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener2.accept() {
            let mut buf = vec![0u8; 8192];
            let _ = stream.read(&mut buf);
            let body = serde_json::json!({
                "transfer": "basic",
                "objects": [{
                    "oid": req_oid_for_srv,
                    "size": req_len
                }]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.git-lfs+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });

    let auth_ctx2 = loopback_auth(base_url2);
    let mut events: Vec<LfsTransferProgress> = Vec::new();
    let out = batch::batch_upload(&git_dir, &auth_ctx2, &specs, &mut |p| {
        events.push(p.clone())
    })
    .expect("skipped upload should succeed");
    assert_eq!(out.skipped_objects, 1);
    assert!(
        events.last().is_some_and(|e| e.done && e.objects_done == 1),
        "final skipped upload row must emit done=true completion event"
    );
    let _ = srv2.join();
}
