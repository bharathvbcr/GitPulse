//! Integration tests for the Host-Load Governor's in-process launch admission queue.
//!
//! Runs under both default features and `--no-default-features` (headless),
//! verifying priority ordering, FIFO fairness, paced multi-ticket wakeup,
//! immediate cancellation (by ticket id and by token), timeout cleanup, and
//! bounded queue depth.

mod common;

use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};
use waylode_lib::sysload::{
    Admitted, Binding, CancellationToken, GovernorVerdict, LaunchPriority, LaunchQueue,
    LaunchQueueOutcome, LaunchQueueRequest, Reason, Refused, SensorState, Shed, Site, Tier,
    WaitOptions, CADENCE_MS,
};

fn make_req(id: &str, priority: LaunchPriority) -> LaunchQueueRequest {
    LaunchQueueRequest {
        ticket_id: id.to_string(),
        priority,
        site: Site::EnsureRoom,
        repo_path: "/tmp/waylode-test-repo".to_string(),
        label: format!("Claude Code · {id}"),
        task_id: Some(format!("task-{id}")),
        run_id: Some(id.to_string()),
        binding: Some(Binding::MemoryPressure),
        reason: Reason::Pressure,
        message: "memory pressure critical".to_string(),
    }
}

fn ok_admit(_site: Site, _repo: &str) -> Result<Admitted, Refused> {
    Ok(Admitted {
        warning: None,
        overridden: false,
    })
}

fn ok_override_admit(_site: Site, _repo: &str) -> Result<Admitted, Refused> {
    Ok(Admitted {
        warning: Some("admitted over memory pressure critical".to_string()),
        overridden: true,
    })
}

fn refuse_admit(site: Site, _repo: &str) -> Result<Admitted, Refused> {
    Err(Refused {
        site,
        verdict: GovernorVerdict {
            admit: false,
            shed: Shed::default(),
            reason: Reason::Pressure,
            tier: Tier::Severe,
            binding: Some(Binding::MemoryPressure),
            sensor: SensorState::Fresh,
            age_ms: Some(0),
            message: "memory pressure critical".to_string(),
            warnings: Vec::new(),
        },
    })
}

#[test]
fn interactive_launches_precede_orchestrated_children_and_preserve_fifo() {
    let queue = Arc::new(LaunchQueue::new(8, Duration::from_millis(1)));

    let mut handles = Vec::new();
    for (id, priority) in [
        ("child-1", LaunchPriority::Orchestrated),
        ("user-1", LaunchPriority::Interactive),
        ("child-2", LaunchPriority::Orchestrated),
        ("user-2", LaunchPriority::Interactive),
    ] {
        let q = queue.clone();
        let req = make_req(id, priority);
        handles.push(thread::spawn(move || {
            q.enqueue_and_wait(
                req,
                WaitOptions {
                    timeout: Duration::from_secs(5),
                    cancel: None,
                },
            )
        }));
        while !queue
            .snapshot(Instant::now())
            .iter()
            .any(|e| e.ticket_id == id)
        {
            thread::sleep(Duration::from_millis(2));
        }
    }

    let snap = queue.snapshot(Instant::now());
    let ids: Vec<&str> = snap.iter().map(|e| e.ticket_id.as_str()).collect();
    assert_eq!(ids, vec!["user-1", "user-2", "child-1", "child-2"]);
    assert_eq!(
        snap.iter().map(|e| e.position).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );

    let mut woken = Vec::new();
    let mut now = Instant::now();
    for _ in 0..4 {
        now += Duration::from_millis(5);
        woken.push(queue.try_wake_one(now, ok_admit).expect("ticket wakes"));
    }
    assert_eq!(woken, vec!["user-1", "user-2", "child-1", "child-2"]);

    for h in handles {
        assert!(matches!(h.join().unwrap(), LaunchQueueOutcome::Admitted(_)));
    }
    assert!(queue.is_empty());
}

#[test]
fn paced_multi_ticket_wakeup_spaces_admissions_by_cadence_ms() {
    let pacing = Duration::from_millis(CADENCE_MS);
    let queue = Arc::new(LaunchQueue::new(8, pacing));

    let mut handles = Vec::new();
    for id in ["run-1", "run-2"] {
        let q = queue.clone();
        handles.push(thread::spawn(move || {
            q.enqueue_and_wait(
                make_req(id, LaunchPriority::Interactive),
                WaitOptions {
                    timeout: Duration::from_secs(5),
                    cancel: None,
                },
            )
        }));
        while !queue
            .snapshot(Instant::now())
            .iter()
            .any(|e| e.ticket_id == id)
        {
            thread::sleep(Duration::from_millis(2));
        }
    }

    let t0 = Instant::now();
    // Under severe refusal, nobody wakes (safety rule: never silently allow).
    assert_eq!(queue.try_wake_one(t0, refuse_admit), None);
    assert_eq!(queue.len(), 2);

    // Override or recovery wakes exactly one ticket.
    assert_eq!(
        queue.try_wake_one(t0, ok_override_admit).as_deref(),
        Some("run-1")
    );
    assert_eq!(queue.len(), 1);

    // Within CADENCE_MS, second ticket must remain queued.
    assert_eq!(
        queue.try_wake_one(t0 + Duration::from_millis(CADENCE_MS - 1), ok_admit),
        None
    );
    assert_eq!(queue.len(), 1);

    // After CADENCE_MS, second ticket wakes.
    assert_eq!(
        queue.try_wake_one(t0 + pacing, ok_admit).as_deref(),
        Some("run-2")
    );
    assert!(queue.is_empty());

    let outcomes: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert!(matches!(
        outcomes[0],
        LaunchQueueOutcome::Admitted(Admitted {
            overridden: true,
            ..
        })
    ));
    assert!(matches!(
        outcomes[1],
        LaunchQueueOutcome::Admitted(Admitted {
            overridden: false,
            ..
        })
    ));
}

#[test]
fn cancellation_removes_ticket_immediately_and_timeout_cleans_up() {
    let queue = Arc::new(LaunchQueue::new(2, Duration::from_millis(10)));
    let token = CancellationToken::new();

    let q1 = queue.clone();
    let h1 = thread::spawn(move || {
        q1.enqueue_and_wait(
            make_req("ipc-cancel", LaunchPriority::Interactive),
            WaitOptions {
                timeout: Duration::from_secs(10),
                cancel: None,
            },
        )
    });

    let q2 = queue.clone();
    let tok2 = token.clone();
    let h2 = thread::spawn(move || {
        q2.enqueue_and_wait(
            make_req("token-cancel", LaunchPriority::Orchestrated),
            WaitOptions {
                timeout: Duration::from_secs(10),
                cancel: Some(tok2),
            },
        )
    });

    while queue.len() < 2 {
        thread::sleep(Duration::from_millis(2));
    }

    // Queue depth cap (2) rejects a 3rd launch immediately.
    let overflow = queue.enqueue_and_wait(
        make_req("overflow", LaunchPriority::Interactive),
        WaitOptions {
            timeout: Duration::from_secs(1),
            cancel: None,
        },
    );
    assert!(matches!(overflow, LaunchQueueOutcome::QueueFull { .. }));

    // Cancel by ticket id and by token.
    assert!(queue.cancel("ipc-cancel"));
    assert_eq!(h1.join().unwrap(), LaunchQueueOutcome::Cancelled);

    token.cancel();
    assert_eq!(h2.join().unwrap(), LaunchQueueOutcome::Cancelled);
    assert!(queue.is_empty());

    // Timeout cleans up automatically.
    let barrier = Arc::new(Barrier::new(2));
    let q3 = queue.clone();
    let b3 = barrier.clone();
    let h3 = thread::spawn(move || {
        b3.wait();
        q3.enqueue_and_wait(
            make_req("timeout-run", LaunchPriority::Orchestrated),
            WaitOptions {
                timeout: Duration::from_millis(60),
                cancel: None,
            },
        )
    });
    barrier.wait();
    assert!(matches!(
        h3.join().unwrap(),
        LaunchQueueOutcome::TimedOut { .. }
    ));
    assert!(queue.is_empty());
}
