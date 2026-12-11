use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[test]
fn notify_waiter_has_zero_periodic_polling_during_quiet_window() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mailbox = Mailbox::new(dir.path().join("mailbox"));
    let scans = Arc::new(AtomicUsize::new(0));
    let scans_cb = Arc::clone(&scans);
    let mut count_scan = move || {
        scans_cb.fetch_add(1, Ordering::AcqRel);
    };

    let result = mailbox
        .wait_with_cap_impl(
            "quiet-notify-session",
            Duration::from_millis(700),
            WaitPool::Hosted,
            MAX_WAITERS_HOSTED,
            |_| true,
            true,
            Some(&mut count_scan),
        )
        .expect("wait completed");

    assert!(matches!(result, EnvelopeWait::TimedOut));
    // Only the initial scan after watcher registration and the final
    // pre-return check — zero 250ms polling wakeups during the 700ms window.
    let total = scans.load(Ordering::Acquire);
    assert!(
        total <= 2,
        "expected <= 2 scans during quiet notify wait (initial + final), got {total}"
    );
}

#[test]
fn notify_waiter_receives_message_and_turn_epoch_displacement_immediately() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mailbox = Mailbox::new(dir.path().join("mailbox"));

    // 1. Peer message delivery via notify.
    let waiter_mb = mailbox.clone();
    let scans = Arc::new(AtomicUsize::new(0));
    let scans_w = Arc::clone(&scans);
    let handle = std::thread::spawn(move || {
        let mut count_scan = move || {
            scans_w.fetch_add(1, Ordering::AcqRel);
        };
        waiter_mb
            .wait_with_cap_impl(
                "peer-notify-session",
                Duration::from_secs(5),
                WaitPool::Hosted,
                MAX_WAITERS_HOSTED,
                |_| true,
                true,
                Some(&mut count_scan),
            )
            .expect("wait result")
    });

    std::thread::sleep(Duration::from_millis(200));
    let deposit_at = Instant::now();
    mailbox
        .deposit(
            "peer-notify-session",
            "req-notify-1",
            "hello via notify",
            SystemTime::now(),
        )
        .expect("deposit");
    let waited = handle.join().expect("waiter joined");
    assert!(
        deposit_at.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(500)),
        "expected notify delivery within 500ms, took {:?}",
        deposit_at.elapsed()
    );
    match waited {
        EnvelopeWait::Message(env) => assert_eq!(env.claim.text, "hello via notify"),
        other => panic!("expected Message, got {other:?}"),
    }
    assert!(
        scans.load(Ordering::Acquire) <= 3,
        "expected minimal scans, got {}",
        scans.load(Ordering::Acquire)
    );

    // 2. Turn-epoch displacement via notify on `.epochs`.
    let epoch_mb = mailbox.clone();
    let epoch_handle = std::thread::spawn(move || {
        epoch_mb
            .wait_with_cap_impl(
                "epoch-notify-session",
                Duration::from_secs(5),
                WaitPool::Hosted,
                MAX_WAITERS_HOSTED,
                |_| true,
                true,
                None,
            )
            .expect("epoch wait result")
    });

    std::thread::sleep(Duration::from_millis(150));
    let bump_at = Instant::now();
    mailbox
        .bump_turn_epoch("epoch-notify-session")
        .expect("bump epoch");
    let displaced = epoch_handle.join().expect("epoch waiter joined");
    assert!(
        bump_at.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(500)),
        "expected epoch displacement within 500ms, took {:?}",
        bump_at.elapsed()
    );
    assert!(
        matches!(displaced, EnvelopeWait::Declined(_)),
        "expected Declined on turn_epoch bump, got {displaced:?}"
    );
}

#[test]
fn fallback_polling_delivers_message_when_notify_unavailable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mailbox = Mailbox::new(dir.path().join("mailbox"));
    let waiter_mb = mailbox.clone();

    let handle = std::thread::spawn(move || {
        waiter_mb
            .wait_with_cap_impl(
                "fallback-poll-session",
                Duration::from_secs(3),
                WaitPool::Hosted,
                MAX_WAITERS_HOSTED,
                |_| true,
                false,
                None,
            )
            .expect("fallback wait result")
    });

    std::thread::sleep(Duration::from_millis(100));
    mailbox
        .deposit(
            "fallback-poll-session",
            "req-fb-1",
            "hello via fallback",
            SystemTime::now(),
        )
        .expect("deposit");
    match handle.join().expect("fallback waiter joined") {
        EnvelopeWait::Message(env) => assert_eq!(env.claim.text, "hello via fallback"),
        other => panic!("expected Message via fallback polling, got {other:?}"),
    }
}

#[test]
fn concurrent_waiters_keep_heartbeat_alive_without_poll_churn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("mailbox");
    let mailbox = Mailbox::new(root.clone());
    let waiter_count = 8usize;
    let total_scans = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::with_capacity(waiter_count);
    for i in 0..waiter_count {
        let mb = mailbox.clone();
        let scans = Arc::clone(&total_scans);
        let session = format!("concurrent-session-{i}");
        handles.push(std::thread::spawn(move || {
            let mut count_scan = move || {
                scans.fetch_add(1, Ordering::AcqRel);
            };
            mb.wait_with_cap_impl(
                &session,
                Duration::from_secs(6),
                WaitPool::Hosted,
                MAX_WAITERS_HOSTED,
                |_| true,
                true,
                Some(&mut count_scan),
            )
            .expect("concurrent wait result")
        }));
    }

    // Sleep past one HEARTBEAT (2 s) so every waiter must refresh its
    // registration file mtime without performing 250 ms directory scans.
    std::thread::sleep(Duration::from_millis(2_400));

    // Every waiter file should still be fresh (< WAITER_STALE) and total
    // scans across all 8 waiters should be far below 250ms polling (~80+).
    let scans_before_deposit = total_scans.load(Ordering::Acquire);
    assert!(
        scans_before_deposit <= waiter_count * 2,
        "expected no 250ms poll churn across {waiter_count} waiters over 2.4s, got {scans_before_deposit} scans"
    );
    for i in 0..waiter_count {
        let key = session_key(&format!("concurrent-session-{i}")).unwrap();
        let files = regular_files(&root.join(&key));
        let now = SystemTime::now();
        assert!(
            files
                .iter()
                .any(|(name, mtime)| is_waiter_name(name) && age(now, *mtime) < WAITER_STALE),
            "waiter {i} registration must stay fresh under WAITER_STALE"
        );
    }

    let deposit_at = Instant::now();
    for i in 0..waiter_count {
        mailbox
            .deposit(
                &format!("concurrent-session-{i}"),
                &format!("req-conc-{i}"),
                &format!("msg-{i}"),
                SystemTime::now(),
            )
            .expect("deposit");
    }

    for (i, handle) in handles.into_iter().enumerate() {
        match handle.join().expect("waiter joined") {
            EnvelopeWait::Message(env) => assert_eq!(env.claim.text, format!("msg-{i}")),
            other => panic!("waiter {i} expected Message, got {other:?}"),
        }
    }
    assert!(
        deposit_at.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(1)),
        "expected all {waiter_count} concurrent waiters to receive messages quickly, took {:?}",
        deposit_at.elapsed()
    );
}
