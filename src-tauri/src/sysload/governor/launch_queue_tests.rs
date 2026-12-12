use super::*;
use crate::tool_config::LaunchPolicy;

fn critical_input() -> Input {
    Input {
        platform: Platform::Governed,
        state: SensorState::Fresh,
        age_ms: Some(200),
        level: Some(Level::Critical),
        enabled: true,
        compressor_thrash: false,
        thrash_wakeups: None,
        swapouts: None,
        largest_foreign: None,
        govern_launches: true,
        readings: Readings::default(),
        thresholds: Thresholds::default(),
    }
}

fn normal_input() -> Input {
    Input {
        level: Some(Level::Normal),
        ..critical_input()
    }
}

#[test]
fn launch_queue_enforces_fifo_order_and_stagger_interval() {
    let mut queue = LaunchQueue::default();
    let t0 = Instant::now();

    let (tx1, rx1) = mpsc::channel();
    let (tx2, rx2) = mpsc::channel();

    let t1 = queue
        .enqueue(
            t0,
            Site::CheckoutProbe,
            "/repo/alpha".into(),
            "Alpha task".into(),
            Some("task-1".into()),
            Some(tx1),
        )
        .expect("first enqueue succeeds");
    let t2 = queue
        .enqueue(
            t0 + Duration::from_secs(1),
            Site::EnsureRoom,
            "/repo/beta".into(),
            "Beta task".into(),
            Some("task-2".into()),
            Some(tx2),
        )
        .expect("second enqueue succeeds");

    assert_eq!(t1.position, 1);
    assert_eq!(t1.queue_len, 1);
    assert_eq!(t2.position, 2);
    assert_eq!(t2.queue_len, 2);

    // First release happens immediately once admitted.
    let first = queue
        .drain_next(t0 + Duration::from_secs(2), true)
        .expect("first ticket released");
    assert_eq!(first.ticket_id, t1.ticket_id);
    assert_eq!(first.status, TicketStatus::Admitted);
    assert_eq!(rx1.recv().unwrap(), LaunchRelease::Admitted);

    // Within the 5-second stagger window, nothing is released.
    assert!(queue
        .drain_next(t0 + Duration::from_secs(6), true)
        .is_none());

    // Once 5 seconds have elapsed, the second ticket is released in FIFO order.
    let second = queue
        .drain_next(t0 + Duration::from_secs(7), true)
        .expect("second ticket released after stagger");
    assert_eq!(second.ticket_id, t2.ticket_id);
    assert_eq!(rx2.recv().unwrap(), LaunchRelease::Admitted);
    assert!(queue.is_empty());
}

#[test]
fn launch_queue_caps_at_sixteen_pending_tickets() {
    let mut queue = LaunchQueue::default();
    let t0 = Instant::now();
    for i in 0..LAUNCH_QUEUE_MAX {
        queue
            .enqueue(
                t0,
                Site::CheckoutProbe,
                "/repo/cap".into(),
                format!("Task {i}"),
                None,
                None,
            )
            .expect("within cap");
    }
    let overflow = queue.enqueue(
        t0,
        Site::CheckoutProbe,
        "/repo/cap".into(),
        "Overflow".into(),
        None,
        None,
    );
    assert!(overflow.is_err());
}

#[test]
fn launch_queue_cancels_ticket_and_never_releases_it() {
    let mut queue = LaunchQueue::default();
    let t0 = Instant::now();
    let (tx1, rx1) = mpsc::channel();
    let (tx2, rx2) = mpsc::channel();
    let t1 = queue
        .enqueue(
            t0,
            Site::PtySpawn,
            "/repo/cancel".into(),
            "Cancelled".into(),
            None,
            Some(tx1),
        )
        .unwrap();
    let t2 = queue
        .enqueue(
            t0,
            Site::PtySpawn,
            "/repo/keep".into(),
            "Kept".into(),
            None,
            Some(tx2),
        )
        .unwrap();

    let cancelled = queue
        .cancel_ticket(t0, &t1.ticket_id)
        .expect("cancel succeeds");
    assert_eq!(cancelled.status, TicketStatus::Cancelled);
    assert_eq!(cancelled.position, 0);
    assert_eq!(cancelled.queue_len, 1);
    assert_eq!(rx1.recv().unwrap(), LaunchRelease::Cancelled);
    assert!(queue.cancel_ticket(t0, &t1.ticket_id).is_none());

    let released = queue.drain_next(t0, true).expect("second ticket released");
    assert_eq!(released.ticket_id, t2.ticket_id);
    assert_eq!(rx2.recv().unwrap(), LaunchRelease::Admitted);
}

#[test]
fn launch_queue_expires_tickets_after_thirty_minutes() {
    let mut queue = LaunchQueue::default();
    let t0 = Instant::now();
    let (tx1, rx1) = mpsc::channel();
    let _t1 = queue
        .enqueue(
            t0,
            Site::CheckoutProbe,
            "/repo/old".into(),
            "Abandoned".into(),
            None,
            Some(tx1),
        )
        .unwrap();

    let expired = queue.expire(t0 + LAUNCH_QUEUE_EXPIRY);
    assert_eq!(expired, 1);
    assert_eq!(rx1.recv().unwrap(), LaunchRelease::Expired);
    assert!(queue.is_empty());
}

#[test]
fn governor_drains_queue_only_after_exit_samples_clear() {
    let mut gov = Governor::default();
    gov.set_launch_policy(LaunchPolicy::Queue);
    let t0 = Instant::now();

    // Enter severe pressure (requires ENTER_SAMPLES consecutive severe ticks).
    for i in 0..ENTER_SAMPLES {
        let at = t0 + Duration::from_secs(2 * i as u64);
        gov.observe(at, critical_input());
    }
    let entered_at = t0 + Duration::from_secs(2 * ENTER_SAMPLES as u64);
    assert!(!gov.verdict(entered_at).admit);

    let ticket = gov
        .enqueue_launch(
            entered_at,
            Site::CheckoutProbe,
            "/repo/wait".into(),
            "Queued task".into(),
            Some("t1".into()),
            None,
        )
        .unwrap();
    assert_eq!(gov.report(entered_at).launch_queue.len(), 1);
    assert_eq!(gov.report(entered_at).launch_policy, LaunchPolicy::Queue);

    // Still under pressure: nothing drains.
    assert!(gov
        .drain_launch_queue(entered_at + Duration::from_secs(2))
        .is_none());

    // Clear ticks before EXIT_SAMPLES is reached: still held, nothing drains.
    for i in 1..EXIT_SAMPLES {
        let at = entered_at + Duration::from_secs(2 * (i as u64 + 1));
        gov.observe(at, normal_input());
        assert!(!gov.verdict(at).admit);
        assert!(gov.drain_launch_queue(at).is_none());
    }

    // On the EXIT_SAMPLES-th clear tick, verdict.admit becomes true and the ticket drains.
    let clear_at = entered_at + Duration::from_secs(2 * (EXIT_SAMPLES as u64 + 2));
    gov.observe(clear_at, normal_input());
    assert!(gov.verdict(clear_at).admit);
    let released = gov
        .drain_launch_queue(clear_at)
        .expect("ticket drains once pressure clears");
    assert_eq!(released.ticket_id, ticket.ticket_id);
    assert!(gov.report(clear_at).launch_queue.is_empty());
}
