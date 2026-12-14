use super::*;
use std::io::Cursor;
use std::sync::{Barrier, Mutex};

fn valid_request(cwd: &Path) -> TurnCheckpointRequest {
    TurnCheckpointRequest {
        id: "turn-ipc-1".into(),
        cwd: cwd.to_string_lossy().into_owned(),
        session_id: Some("sess-ipc".into()),
        event: "turn_end".into(),
        label: Some("ipc label".into()),
    }
}

#[test]
fn peer_uid_matches_fails_closed_on_missing_or_mismatched_uid() {
    assert!(peer_uid_matches(Some(1000), 1000));
    assert!(!peer_uid_matches(Some(1001), 1000));
    assert!(!peer_uid_matches(None, 1000));
    assert!(!peer_uid_matches(Some(0), 1000));
}

#[test]
fn pipe_name_for_dir_is_deterministic_and_scoped() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let p1 = pipe_name_for_dir(a.path());
    let p2 = pipe_name_for_dir(a.path());
    let p3 = pipe_name_for_dir(b.path());
    assert_eq!(p1, p2);
    assert_ne!(p1, p3);
    assert!(p1.starts_with(r"\\.\pipe\waylode-turn-checkpoint-"), "{p1}");
}

#[test]
fn read_bounded_line_enforces_size_utf8_and_non_empty() {
    let ok = read_bounded_line(Cursor::new(b"{\"hello\":1}\nextra"), 64).unwrap();
    assert_eq!(ok, "{\"hello\":1}");

    let empty = read_bounded_line(Cursor::new(b""), 64).unwrap_err();
    assert!(empty.contains("empty"), "{empty}");

    let too_big = read_bounded_line(Cursor::new(b"1234567890\n"), 8).unwrap_err();
    assert!(too_big.contains("exceeds"), "{too_big}");

    let bad_utf8 = read_bounded_line(Cursor::new([0xff, 0xfe, b'\n']), 64).unwrap_err();
    assert!(bad_utf8.contains("UTF-8"), "{bad_utf8}");
}

#[test]
fn dispatch_request_line_rejects_malformed_and_invalid_requests() {
    let handler: CheckpointHandler = Arc::new(|req| {
        Ok(serde_json::json!({
            "outcome": "captured",
            "id": req.id,
        }))
    });

    let bad_json = dispatch_request_line("{not json", &handler);
    assert!(!bad_json.ok);
    assert!(bad_json
        .error
        .as_deref()
        .unwrap()
        .contains("malformed request"));

    let invalid = TurnCheckpointRequest {
        id: "x".into(),
        cwd: "relative/path".into(),
        session_id: None,
        event: "turn_end".into(),
        label: None,
    };
    let bad_req = dispatch_request_line(&serde_json::to_string(&invalid).unwrap(), &handler);
    assert!(!bad_req.ok);
    assert!(bad_req.error.as_deref().unwrap().contains("absolute"));

    let dir = tempfile::tempdir().unwrap();
    let good = valid_request(dir.path());
    let ok = dispatch_request_line(&serde_json::to_string(&good).unwrap(), &handler);
    assert!(ok.ok);
    assert_eq!(ok.result.unwrap()["id"], "turn-ipc-1");
}

#[test]
fn recorder_server_round_trips_and_cleans_up() {
    let profile = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<TurnCheckpointRequest>::new()));
    let seen_cb = Arc::clone(&seen);
    let mut server = RecorderServer::start(
        profile.path(),
        Arc::new(move |req| {
            seen_cb.lock().unwrap().push(req.clone());
            Ok(serde_json::json!({
                "outcome": "captured",
                "event": req.event,
            }))
        }),
    )
    .expect("start recorder server");

    let req = valid_request(repo.path());
    let reply = send_turn_checkpoint(profile.path(), &req, Duration::from_secs(5))
        .expect("send turn checkpoint");
    assert_eq!(reply["outcome"], "captured");
    assert_eq!(reply["event"], "turn_end");
    assert_eq!(seen.lock().unwrap().len(), 1);

    server.shutdown();
    #[cfg(unix)]
    assert!(
        !socket_path_for_dir(profile.path()).exists(),
        "shutdown should remove the unix socket"
    );
}

#[test]
fn recorder_server_enforces_max_concurrent_handlers() {
    let profile = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let entered = Arc::new(Barrier::new(MAX_CHECKPOINT_HANDLERS + 1));
    let release = Arc::new(Barrier::new(MAX_CHECKPOINT_HANDLERS + 1));
    let entered_cb = Arc::clone(&entered);
    let release_cb = Arc::clone(&release);

    let server = RecorderServer::start(
        profile.path(),
        Arc::new(move |_req| {
            entered_cb.wait();
            release_cb.wait();
            Ok(serde_json::json!({"outcome": "captured"}))
        }),
    )
    .expect("start recorder server");

    let mut handles = Vec::new();
    for i in 0..MAX_CHECKPOINT_HANDLERS {
        let dir = profile.path().to_path_buf();
        let mut req = valid_request(repo.path());
        req.id = format!("slot-{i}");
        handles.push(std::thread::spawn(move || {
            send_turn_checkpoint(&dir, &req, Duration::from_secs(10))
        }));
    }

    // Wait until all MAX_CHECKPOINT_HANDLERS slots are occupied inside the handler.
    entered.wait();

    // The next request must receive a fast busy rejection.
    let mut overflow_req = valid_request(repo.path());
    overflow_req.id = "overflow".into();
    let err = send_turn_checkpoint(profile.path(), &overflow_req, Duration::from_secs(5))
        .expect_err("expected busy rejection");
    assert!(err.contains("busy"), "expected busy error, got: {err}");

    // Release the in-flight handlers and verify they complete cleanly.
    release.wait();
    for handle in handles {
        let reply = handle.join().unwrap().expect("in-flight request succeeded");
        assert_eq!(reply["outcome"], "captured");
    }
    drop(server);
}
