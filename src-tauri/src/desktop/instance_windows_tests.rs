// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Windows Named Pipe transport and ACL security tests for `desktop::instance`.

use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION};
use windows_sys::Win32::System::Pipes::PIPE_REJECT_REMOTE_CLIENTS;

use super::platform::{
    build_user_only_sddl, check_principal, claim_expecting, connect_expecting,
    create_pipe_instance, current_user_sid_string, own_principal, UserOnlySecurityDescriptor,
    PIPE_MODE,
};
use super::*;
use crate::terminal::orchestrate::OrchestrateCall;

fn profile() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("gpiw")
        .tempdir()
        .expect("profile tempdir")
}

#[test]
fn pipe_name_is_deterministic_and_case_insensitive_under_pipe_namespace() {
    let dir = profile();
    let canonical = dir.path().canonicalize().unwrap();
    let name_a = pipe_name_for_dir(&canonical);
    let upper = std::path::PathBuf::from(canonical.to_string_lossy().to_ascii_uppercase());
    let name_b = pipe_name_for_dir(&upper);
    assert!(
        name_a.starts_with(r"\\.\pipe\waylode-instance-"),
        "unexpected pipe name: {name_a}"
    );
    assert_eq!(name_a, name_b, "pipe name must be case-insensitive");
    assert!(name_a.len() < 256, "pipe name must fit Windows limit");
}

#[test]
fn pipe_mode_always_rejects_remote_clients() {
    assert_ne!(
        PIPE_MODE & PIPE_REJECT_REMOTE_CLIENTS,
        0,
        "every pipe instance must set PIPE_REJECT_REMOTE_CLIENTS"
    );
}

#[test]
fn user_only_security_descriptor_grants_only_current_user_sid_and_blocks_others() {
    let sid = current_user_sid_string().expect("current user SID");
    let sd = UserOnlySecurityDescriptor::current_user().expect("build current-user DACL");

    // Verify a non-null, explicitly present DACL via GetSecurityDescriptorDacl.
    let mut dacl_present: i32 = 0;
    let mut dacl_defaulted: i32 = 0;
    let mut dacl: *mut ACL = ptr::null_mut();
    let ok = unsafe {
        GetSecurityDescriptorDacl(
            sd.as_ptr(),
            &mut dacl_present,
            &mut dacl,
            &mut dacl_defaulted,
        )
    };
    assert_ne!(ok, 0, "GetSecurityDescriptorDacl must succeed");
    assert_ne!(dacl_present, 0, "DACL must be explicitly present");
    assert_eq!(dacl_defaulted, 0, "DACL must not be defaulted");
    assert!(!dacl.is_null(), "NULL DACL (grant-all) is forbidden");

    // Round-trip the DACL to SDDL and verify it is protected (`D:P`) and
    // contains strictly the current user's SID with no broad principals.
    let mut wide_sddl: *mut u16 = ptr::null_mut();
    let mut sddl_len: u32 = 0;
    let converted = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd.as_ptr(),
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut wide_sddl,
            &mut sddl_len,
        )
    };
    assert_ne!(converted, 0, "SDDL round-trip must succeed");
    assert!(!wide_sddl.is_null());
    let sddl = unsafe {
        let slice = std::slice::from_raw_parts(wide_sddl, sddl_len as usize);
        let text = String::from_utf16_lossy(slice);
        LocalFree(wide_sddl as HLOCAL);
        text
    };
    let sddl = sddl.trim_end_matches('\0');
    assert!(
        sddl.starts_with("D:P("),
        "DACL must be protected (no inherited ACEs): {sddl}"
    );
    // Windows writes some accounts as an alias: the built-in Administrator,
    // which GitHub's runners run as, reads back as "LA".
    assert!(
        sddl.contains(&format!(";;;{sid})")) || (sid.ends_with("-500") && sddl.contains(";;;LA)")),
        "DACL must grant access to current user SID {sid}: {sddl}"
    );
    // Must have exactly one ACE.
    assert_eq!(
        sddl.matches('(').count(),
        1,
        "DACL must contain exactly one ACE (current user only): {sddl}"
    );
    // Must not grant access to Everyone, Authenticated Users, Users, or Network.
    for forbidden in [
        "WD",
        "AU",
        "BU",
        "NU",
        "S-1-1-0",
        "S-1-5-11",
        "S-1-5-32-545",
        "S-1-5-2",
    ] {
        assert!(
            !sddl.contains(forbidden),
            "DACL must not grant access to {forbidden}: {sddl}"
        );
    }
}

#[test]
fn invalid_sid_or_sddl_fails_closed() {
    assert!(build_user_only_sddl("", 8192).is_err());
    assert!(build_user_only_sddl("WD", 8192).is_err());
    assert!(build_user_only_sddl("S-1-5-21-1)(A;;GA;;;WD", 8192).is_err());
    assert_eq!(
        build_user_only_sddl("S-1-5-21-1", 8192).as_deref(),
        Ok("O:S-1-5-21-1D:P(A;;GA;;;S-1-5-21-1)S:(ML;;NWNR;;;S-1-16-8192)")
    );
    assert!(UserOnlySecurityDescriptor::from_sddl("NOT_VALID_SDDL").is_err());
}

#[test]
fn windows_named_pipe_round_trips_agent_deliver_teardown_and_terminal_orchestrate() {
    let dir = profile();

    // 1. Offline: reach_owner returns None cleanly before any owner claims.
    assert!(
        reach_owner(dir.path(), Duration::from_millis(300)).is_none(),
        "reach_owner must return None when no Windows owner is running"
    );

    // 2. Claim primary owner via FILE_FLAG_FIRST_PIPE_INSTANCE.
    let owner = match claim(dir.path(), Duration::from_secs(2)) {
        Claim::Primary(owner) => owner,
        _ => panic!("expected Claim::Primary on fresh Windows profile"),
    };
    assert_eq!(owner.mailbox_error(), None);

    // 3. Second claim on the same profile must defer as Claim::Secondary.
    let second = match claim(dir.path(), Duration::from_secs(2)) {
        Claim::Secondary(sec) => sec,
        _ => panic!("second claim on same profile must return Claim::Secondary"),
    };
    assert_eq!(second.owner_pid(), std::process::id());
    drop(second);

    // 4. Attach AgentDeliver and TerminalOrchestrate handlers and round-trip both.
    let seen_deliver = Arc::new(Mutex::new(Vec::<Request>::new()));
    let deliver_sink = Arc::clone(&seen_deliver);
    owner.attach_agent_deliver(Arc::new(move |req| {
        deliver_sink.lock().unwrap().push(req.clone());
        Ok(json!({
            "ok": true,
            "delivery_outcome": "woken_immediately",
            "channel": "managed",
        }))
    }));

    let seen_orch = Arc::new(Mutex::new(Vec::<OrchestrateCall>::new()));
    let orch_sink = Arc::clone(&seen_orch);
    owner.attach_terminal_orchestrate(Arc::new(move |call| {
        orch_sink.lock().unwrap().push(call);
        Ok(json!({
            "ok": true,
            "children": [],
            "count": 0,
        }))
    }));

    let repo_str = dir.path().to_string_lossy().into_owned();

    // AgentDeliver (live wake / kickoff)
    let client = reach_owner(dir.path(), Duration::from_secs(2)).expect("reach owner for deliver");
    let deliver_req = Request::AgentDeliver {
        id: "win-dlv-1".into(),
        repo: repo_str.clone(),
        peer_id: "claude:worker".into(),
        msg_id: "msg-win-1".into(),
        spawn: Some("terminal".into()),
        provider: Some("claude".into()),
        branch: Some("main".into()),
        prompt: Some("run checks".into()),
        task_id: None,
        caller_token: None,
        caller_session_id: None,
        caller_thread: None,
    };
    let reply = client
        .agent_deliver(&deliver_req, Duration::from_secs(2))
        .expect("AgentDeliver round-trip");
    assert_eq!(reply["delivery_outcome"], "woken_immediately");

    // AgentDeliver (teardown)
    let client = reach_owner(dir.path(), Duration::from_secs(2)).expect("reach owner for teardown");
    let teardown_req = Request::AgentDeliver {
        id: "win-td-1".into(),
        repo: repo_str.clone(),
        peer_id: "teardown:idle".into(),
        msg_id: "td-win-1".into(),
        spawn: None,
        provider: None,
        branch: Some("term-1-1".into()),
        prompt: None,
        task_id: None,
        caller_token: Some(format!("gpst_{}", "a".repeat(64))),
        caller_session_id: None,
        caller_thread: None,
    };
    let td_reply = client
        .agent_deliver(&teardown_req, Duration::from_secs(2))
        .expect("teardown AgentDeliver round-trip");
    assert_eq!(td_reply["ok"], true);
    assert_eq!(*seen_deliver.lock().unwrap(), [deliver_req, teardown_req]);

    // TerminalOrchestrate
    let client =
        reach_owner(dir.path(), Duration::from_secs(2)).expect("reach owner for orchestrate");
    let orch_reply = client
        .orchestrate(
            "win-orch-1",
            OrchestrateCall::List {
                repo_path: repo_str,
                include_repo_shells: None,
                label: None,
                caller_session_id: None,
                caller_token: None,
                external_caller_id: Some("mcp-win-test".into()),
            },
        )
        .expect("TerminalOrchestrate round-trip");
    assert_eq!(orch_reply["ok"], true);
    assert_eq!(orch_reply["count"], 0);
    assert_eq!(seen_orch.lock().unwrap().len(), 1);

    // 5. Shutdown cleanly -> reach_owner returns None again.
    owner.shutdown();
    drop(owner);
    assert!(
        reach_owner(dir.path(), Duration::from_millis(300)).is_none(),
        "reach_owner must return None after owner shutdown"
    );
}

fn name_of(dir: &tempfile::TempDir) -> String {
    pipe_name_for_dir(&dir.path().canonicalize().expect("canonical profile"))
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain(Some(0)).collect()
}

fn primary(dir: &tempfile::TempDir) -> Primary {
    match claim(dir.path(), Duration::from_secs(2)) {
        Claim::Primary(owner) => {
            assert_eq!(owner.mailbox_error(), None);
            owner
        }
        _ => panic!("a fresh profile is claimed"),
    }
}

/// A single account cannot make a pipe another one owns, so who the other end
/// must be is what differs here: the pipe and the processes are real.
#[test]
fn another_account_or_integrity_level_is_refused_on_both_ends() {
    let own = own_principal().expect("own token");
    let mut stranger = own.clone();
    *stranger.user.last_mut().unwrap() ^= 1;
    let mut lower = own.clone();
    *lower.integrity.last_mut().unwrap() ^= 1;

    assert!(check_principal(Some(own.clone()), &own).is_ok());
    assert!(check_principal(None, &own).is_err());
    assert!(check_principal(Some(stranger.clone()), &own).is_err());
    assert!(check_principal(Some(lower.clone()), &own).is_err());

    // The client's end: a pipe it must not use gets no request from it.
    let dir = profile();
    let owner = primary(&dir);
    let name = name_of(&dir);
    for expected in [&stranger, &lower] {
        assert!(
            connect_expecting(&name, Duration::from_secs(2), expected).is_err(),
            "a server that is not the expected one is refused"
        );
    }
    assert!(connect_expecting(&name, Duration::from_secs(2), &own).is_ok());
    drop(owner);

    // The server's end: it does not so much as greet the wrong client.
    for expected in [stranger, lower] {
        let dir = profile();
        let owner = match claim_expecting(dir.path(), Duration::from_secs(2), expected) {
            Claim::Primary(owner) => owner,
            _ => panic!("a fresh profile is claimed"),
        };
        assert!(reach_owner(dir.path(), Duration::from_secs(2)).is_none());
        drop(owner);
    }
}

#[test]
fn a_name_someone_holds_is_not_claimed_and_the_app_holds_its_own() {
    // Someone else made the pipe first and never answers: no second instance
    // is added to it, and the claim says why.
    let dir = profile();
    let name = name_of(&dir);
    let sd = UserOnlySecurityDescriptor::current_user().expect("descriptor");
    let squatter = create_pipe_instance(&wide(&name), &sd, true).expect("the squatter's pipe");
    match claim(dir.path(), Duration::from_millis(500)) {
        Claim::Blocked { reason, .. } => assert!(!reason.is_empty()),
        _ => panic!("a held name must block the claim"),
    }
    drop(squatter);

    // While the app answers, the name cannot be claimed again, not even after
    // connections have come and gone.
    let owner = primary(&dir);
    for _ in 0..3 {
        assert!(reach_owner(dir.path(), Duration::from_secs(2)).is_some());
        assert!(create_pipe_instance(&wide(&name), &sd, true).is_err());
    }

    // Once it ends, nobody answers and the name is free.
    owner.shutdown();
    drop(owner);
    assert!(reach_owner(dir.path(), Duration::from_millis(300)).is_none());
    assert!(
        crate::test_support::wait_until(Duration::from_secs(10), || {
            matches!(
                claim(dir.path(), Duration::from_millis(200)),
                Claim::Primary(_)
            )
        }),
        "the next start claims the name"
    );
}

#[test]
fn clients_that_say_nothing_are_let_go() {
    let dir = profile();
    let owner = primary(&dir);
    let silent: Vec<_> = (0..HandlerPool::MAX_WORKERS)
        .filter_map(|_| reach_owner(dir.path(), Duration::from_secs(2)))
        .collect();
    assert_eq!(silent.len(), HandlerPool::MAX_WORKERS);
    assert!(
        crate::test_support::wait_until(HANDLER_TIMEOUT * 5, || {
            reach_owner(dir.path(), Duration::from_millis(500)).is_some()
        }),
        "every handler is given back"
    );
    owner.shutdown();
    drop(silent);
}
