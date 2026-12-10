use super::*;
use crate::tool_config::LaunchPolicy;

fn critical_input() -> Input {
    Input {
        platform: Platform::Governed,
        enabled: true,
        govern_launches: true,
        sensor: SensorState::Fresh,
        age_ms: Some(200),
        pressure: Reading::Value(Level::Critical),
        compressor_thrash: false,
        largest_foreign: None,
        swap_used: Reading::Unavailable(Why::NotYet),
        swap_total: Reading::Unavailable(Why::NotYet),
        compressor_segments: Reading::Unavailable(Why::NotYet),
        load_1m: Reading::Unavailable(Why::NotYet),
        logical_cores: Reading::Unavailable(Why::NotYet),
        free_disk: Reading::Unavailable(Why::NotYet),
        thermal: Reading::Unavailable(Why::NotYet),
        power: Reading::Unavailable(Why::NotYet),
        disk_fill: None,
        exec_latency: None,
        thresholds: super::super::thresholds::Thresholds::default(),
    }
}

fn normal_input() -> Input {
    Input {
        pressure: Reading::Value(Level::Normal),
        ..critical_input()
    }
}

#[test]
fn launch_queue_enforces_fifo_order_and_stagger_interval() {
    let mut queue = LaunchQueue::new();
    let t0 = Instant::now();

    let (t1, rx1) = queue
        .enqueue(
            Site::CheckoutProbe,
            "/repo/alpha",
            "Alpha task",
            Some("task-1".into()),
            t0,
            true,
        )
        .expect("first enqueue succeeds");
    let (t2, rx2) = queue
        .enqueue(
            Site::EnsureRoom,
            "/repo/beta",
            "Beta task",
            Some("task-2".into()),
            t0 + Duration::from_secs(1),
            true,
        )
        .expect("second enqueue succeeds");

    assert_eq!(t1.position, 1);
    assert_eq!(t1.queue_length, 1);
    assert_eq!(t2.position, 2);
    assert_eq!(t2.queue_length, 2);

    // First release happens immediately once admitted.
    let first = queue
        .drain_next(t0 + Duration::from_secs(2))
        .expect("first ticket released");
    assert_eq!(first.ticket_id, t1.ticket_id);
    assert_eq!(first.status, TicketStatus::Admitted);
    assert_eq!(rx1.unwrap().recv().unwrap(), LaunchRelease::Admitted);

    // Within the 5-second stagger window, nothing is released.
    assert!(queue.drain_next(t0 + Duration::from_secs(6)).is_none());

    // Once 5 seconds have elapsed, the second ticket is released in FIFO order.
    let second = queue
        .drain_next(t0 + Duration::from_secs(7))
        .expect("second ticket released after stagger");
    assert_eq!(second.ticket_id, t2.ticket_id);
    assert_eq!(rx2.unwrap().recv().unwrap(), LaunchRelease::Admitted);
    assert!(queue.is_empty());
}

#[test]
fn launch_queue_caps_at_sixteen_pending_tickets() {
    let mut queue = LaunchQueue::new();
    let t0 = Instant::now();
    for i in 0..LAUNCH_QUEUE_MAX {
        queue
            .enqueue(
                Site::CheckoutProbe,
                "/repo/cap",
                &format!("Task {i}"),
                None,
                t0,
                false,
            )
            .expect("within cap");
    }
    let overflow = queue.enqueue(
        Site::CheckoutProbe,
        "/repo/cap",
        "Overflow",
        None,
        t0,
        false,
    );
    assert!(overflow.is_err());
}

#[test]
fn launch_queue_cancels_ticket_and_never_releases_it() {
    let mut queue = LaunchQueue::new();
    let t0 = Instant::now();
    let (t1, rx1) = queue
        .enqueue(Site::PtySpawn, "/repo/cancel", "Cancelled", None, t0, true)
        .unwrap();
    let (t2, rx2) = queue
        .enqueue(Site::PtySpawn, "/repo/keep", "Kept", None, t0, true)
        .unwrap();

    let cancelled = queue.cancel(&t1.ticket_id).expect("cancel succeeds");
    assert_eq!(cancelled.status, TicketStatus::Cancelled);
    assert_eq!(rx1.unwrap().recv().unwrap(), LaunchRelease::Cancelled);

    let released = queue.drain_next(t0).expect("second ticket released");
    assert_eq!(released.ticket_id, t2.ticket_id);
    assert_eq!(rx2.unwrap().recv().unwrap(), LaunchRelease::Admitted);
}

#[test]
fn launch_queue_expires_tickets_after_thirty_minutes() {
    let mut queue = LaunchQueue::new();
    let t0 = Instant::now();
    let (_t1, rx1) = queue
        .enqueue(
            Site::CheckoutProbe,
            "/repo/old",
            "Abandoned",
            None,
            t0,
            true,
        )
        .unwrap();

    let expired = queue.expire_stale(t0 + LAUNCH_QUEUE_EXPIRY);
    assert_eq!(expired, 1);
    assert_eq!(rx1.unwrap().recv().unwrap(), LaunchRelease::Expired);
    assert!(queue.is_empty());
}

#[test]
fn governor_drains_queue_only_after_exit_samples_clear() {
    let mut gov = Governor::new();
    gov.set_launch_policy(LaunchPolicy::Queue);
    let t0 = Instant::now();

    // Enter severe pressure.
    gov.observe(&critical_input(), t0);
    assert!(!gov.verdict(t0).admit);

    let (ticket, _rx) = gov
        .enqueue_launch(
            Site::CheckoutProbe,
            "/repo/wait",
            "Queued task",
            Some("t1".into()),
            t0,
            false,
        )
        .unwrap();
    assert_eq!(gov.report(t0).launch_queue.len(), 1);
    assert_eq!(gov.report(t0).launch_policy, LaunchPolicy::Queue);

    // Still under pressure: nothing drains.
    assert!(gov
        .drain_launch_queue(t0 + Duration::from_secs(2))
        .is_none());

    // Clear ticks before EXIT_SAMPLES is reached: still held, nothing drains.
    for i in 1..EXIT_SAMPLES {
        let at = t0 + Duration::from_secs(2 * (i as u64 + 1));
        gov.observe(&normal_input(), at);
        assert!(!gov.verdict(at).admit);
        assert!(gov.drain_launch_queue(at).is_none());
    }

    // On the EXIT_SAMPLES-th clear tick, verdict.admit becomes true and the ticket drains.
    let clear_at = t0 + Duration::from_secs(2 * (EXIT_SAMPLES as u64 + 2));
    gov.observe(&normal_input(), clear_at);
    assert!(gov.verdict(clear_at).admit);
    let released = gov
        .drain_launch_queue(clear_at)
        .expect("ticket drains once pressure clears");
    assert_eq!(released.ticket_id, ticket.ticket_id);
    assert!(gov.report(clear_at).launch_queue.is_empty());
}
