use super::*;
use crate::sysload::Binding;

fn verdict(tier: Tier, admit: bool) -> Load {
    Load::Verdict(PublishedVerdict {
        tier,
        binding: Some(Binding::Swap),
        admit,
        shed_background: tier >= Tier::Elevated,
        shed_reactive: tier >= Tier::Severe,
    })
}

fn record(pid: i32, session: &str, priority: Priority, enqueued: u64) -> LeaseRecord {
    LeaseRecord {
        pid,
        start_us: 1,
        session_key: session.into(),
        priority,
        terminal_session: None,
        run_id: None,
        cwd: "/work".into(),
        label: "cargo build".into(),
        enqueued_mono_ns: enqueued,
        granted_mono_ns: None,
        tier_at_grant: None,
        verdict_unavailable_reason: None,
        overflow: false,
    }
}

fn waiter(pid: i32, session: &str, priority: Priority, enqueued: u64) -> LeaseWaiter {
    LeaseWaiter {
        name: format!("{enqueued}-{pid}.json"),
        record: record(pid, session, priority, enqueued),
    }
}

fn holder(slot: usize, pid: i32, session: &str) -> LeaseHolder {
    LeaseHolder {
        slot,
        pid,
        record: Some(record(pid, session, Priority::Observed, 1)),
    }
}

fn pids(waiters: &[LeaseWaiter]) -> Vec<i32> {
    waiters.iter().map(|w| w.record.pid).collect()
}

#[test]
fn elevated_halves_slots_severe_grants_none() {
    let clear = capacity(4, &verdict(Tier::Clear, true));
    assert_eq!((clear.slots, clear.refuses, clear.note), (4, false, None));

    let elevated = capacity(4, &verdict(Tier::Elevated, true));
    assert_eq!(elevated.slots, 2);
    assert!(!elevated.refuses);
    assert!(elevated.note.unwrap().contains("halved from 4"));
    // Never below one: an elevated host still builds, one at a time.
    assert_eq!(capacity(1, &verdict(Tier::Elevated, true)).slots, 1);
    assert_eq!(capacity(3, &verdict(Tier::Elevated, true)).slots, 1);

    let severe = capacity(4, &verdict(Tier::Severe, true));
    assert_eq!((severe.slots, severe.refuses), (0, true));
    // Launches not admitted is the same refusal at any tier.
    let refused = capacity(4, &verdict(Tier::Clear, false));
    assert_eq!((refused.slots, refused.refuses), (0, true));
    assert!(refused.note.unwrap().contains("not admitting"));
}

#[test]
fn no_verdict_keeps_the_setting_and_says_why() {
    let unknown = capacity(4, &Load::Unknown("the sampler last wrote 90s ago".into()));
    assert_eq!(unknown.slots, 4, "the setting applies");
    assert!(!unknown.refuses, "a missing reading is never a refusal");
    assert_eq!(unknown.tier, None);
    assert_eq!(
        unknown.note.as_deref(),
        Some("slots not lowered for load: the sampler last wrote 90s ago")
    );
    // The setting is still bounded.
    assert_eq!(capacity(0, &Load::Unknown(String::new())).slots, 1);
    assert_eq!(capacity(99, &Load::Unknown(String::new())).slots, MAX_SLOTS);
}

#[test]
fn a_session_holding_a_slot_ranks_behind_one_holding_none() {
    // `busy` queued first and holds a slot already; `idle` queued later and
    // holds none. The later one is served first.
    let holders = [holder(1, 100, "agent:busy")];
    let mut waiters = vec![
        waiter(201, "agent:busy", Priority::Observed, 10),
        waiter(202, "agent:idle", Priority::Observed, 20),
    ];
    order(&mut waiters, &holders);
    assert_eq!(pids(&waiters), [202, 201]);
    // Without the holder it is plain first come, first served.
    order(&mut waiters, &[]);
    assert_eq!(pids(&waiters), [201, 202]);
}

#[test]
fn the_queue_is_first_come_first_served_within_a_priority_and_terminals_go_first() {
    let mut waiters = vec![
        waiter(3, "run:a", Priority::Run, 5),
        waiter(1, "agent:x", Priority::Observed, 1),
        waiter(4, "terminal:t", Priority::Terminal, 9),
        waiter(2, "agent:y", Priority::Observed, 2),
        waiter(5, "terminal:u", Priority::Terminal, 7),
    ];
    order(&mut waiters, &[]);
    assert_eq!(pids(&waiters), [5, 4, 3, 1, 2]);
}

#[test]
fn only_as_many_waiters_as_there_are_free_slots_may_take_one() {
    let cap = capacity(3, &verdict(Tier::Clear, true));
    // Three slots, one held: the first two waiters may go, the third may not.
    assert!(may_take(0, 1, &cap));
    assert!(may_take(1, 1, &cap));
    assert!(!may_take(2, 1, &cap));
    // All held: nobody.
    assert!(!may_take(0, 3, &cap));
    // More held than the lowered count allows: nobody, and no underflow.
    let lowered = capacity(4, &verdict(Tier::Elevated, true));
    assert!(!may_take(0, 3, &lowered));
    let severe = capacity(4, &verdict(Tier::Severe, true));
    assert!(!may_take(0, 0, &severe));
}

#[test]
fn a_session_is_named_by_its_terminal_then_its_run_then_its_agent_then_its_parent() {
    let parent = (77, 5);
    // A task run in a PTY carries both ids: it is a run, and does not queue as
    // a person at a terminal. Only a terminal with no run id is a person's.
    assert_eq!(
        session_of(Some("term-1"), Some("run-1"), Some((9, 9)), parent),
        ("run:run-1".into(), Priority::Run)
    );
    assert_eq!(
        session_of(Some("term-1"), None, Some((9, 9)), parent),
        ("terminal:term-1".into(), Priority::Terminal)
    );
    assert_eq!(
        session_of(None, Some("run-1"), Some((9, 9)), parent),
        ("run:run-1".into(), Priority::Run)
    );
    assert_eq!(
        session_of(None, None, Some((9, 8)), parent),
        ("agent:9-8".into(), Priority::Observed)
    );
    assert_eq!(
        session_of(None, None, None, parent),
        ("process:77-5".into(), Priority::Observed)
    );
    // A value that is not a plain token names nothing.
    assert_eq!(
        session_of(Some("bad id"), Some(""), None, parent).0,
        "process:77-5"
    );
}

#[test]
fn the_lease_folder_leads_the_agent_path_once() {
    let bin = Path::new("/c/lease-bin");
    let joined = |p: &std::ffi::OsString| {
        std::env::split_paths(p)
            .map(|e| e.display().to_string())
            .collect::<Vec<_>>()
    };
    // The inherited PATH in this platform's own separator (`:` or `;`).
    let path = |entries: &[&str]| std::env::join_paths(entries).unwrap();
    assert_eq!(
        joined(&path_with_bin_first(
            bin,
            Some(path(&["/usr/bin", "/bin"]).as_os_str())
        )),
        ["/c/lease-bin", "/usr/bin", "/bin"]
    );
    // Already there, but not first (a login shell put the shim ahead of it):
    // moved to the front, not repeated.
    assert_eq!(
        joined(&path_with_bin_first(
            bin,
            Some(path(&["/home/x/.claude-bin", "/c/lease-bin", "/bin"]).as_os_str())
        )),
        ["/c/lease-bin", "/home/x/.claude-bin", "/bin"]
    );
    assert_eq!(joined(&path_with_bin_first(bin, None)), ["/c/lease-bin"]);
}

#[cfg(unix)]
#[test]
fn a_launched_session_is_pointed_at_the_links_only_when_they_exist_and_leases_are_on() {
    use std::ffi::OsStr;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path();
    let names = |v: &[(&'static str, Option<std::ffi::OsString>)]| {
        v.iter().map(|(n, _)| *n).collect::<Vec<_>>()
    };
    // No links yet: nothing is added, and a stale marker is removed.
    let none = launch_env(Some(config), Some(OsStr::new("/bin")), true);
    assert_eq!(
        none,
        [("WAYLODE_LEASE_BIN", None), ("GITPULSE_LEASE_BIN", None)]
    );
    let hook = temp.path().join("waylode-hook");
    crate::test_support::fake_lease_hook(&hook);
    ensure_links(config, &hook).unwrap();
    let env = launch_env(Some(config), Some(OsStr::new("/bin")), true);
    assert_eq!(
        names(&env),
        ["PATH", "WAYLODE_LEASE_BIN", "GITPULSE_LEASE_BIN"]
    );
    let path = env[0].1.clone().unwrap();
    assert_eq!(
        std::env::split_paths(&path).next().unwrap(),
        bin_dir(config)
    );
    // Switched off, or no config directory: nothing is promised.
    assert_eq!(
        launch_env(Some(config), None, false),
        [("WAYLODE_LEASE_BIN", None), ("GITPULSE_LEASE_BIN", None)]
    );
    assert_eq!(
        launch_env(None, None, true),
        [("WAYLODE_LEASE_BIN", None), ("GITPULSE_LEASE_BIN", None)]
    );
}

#[cfg(unix)]
#[test]
fn the_links_are_made_repaired_by_rename_and_refused_without_a_hook_to_point_at() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path();
    let hook = temp.path().join("gitpulse-hook");
    let missing = ensure_links(config, &hook).unwrap_err();
    assert!(missing.contains("does not exist"), "{missing}");
    crate::test_support::fake_lease_hook(&hook);
    ensure_links(config, &hook).unwrap();
    let cargo = bin_dir(config).join("cargo");
    assert_eq!(std::fs::read_link(&cargo).unwrap(), hook);
    assert_eq!(
        std::fs::read_link(bin_dir(config).join("go")).unwrap(),
        hook
    );
    // A link to an older install, and a plain file where a link belongs.
    std::fs::remove_file(&cargo).unwrap();
    std::os::unix::fs::symlink("/old/gitpulse-hook", &cargo).unwrap();
    let go = bin_dir(config).join("go");
    std::fs::remove_file(&go).unwrap();
    std::fs::write(&go, "not a link").unwrap();
    ensure_links(config, &hook).unwrap();
    assert_eq!(std::fs::read_link(&cargo).unwrap(), hook);
    assert_eq!(std::fs::read_link(&go).unwrap(), hook);
    let leftovers = std::fs::read_dir(bin_dir(config)).unwrap().count();
    assert_eq!(
        leftovers,
        LINKED_PROGRAMS.len(),
        "every linked build tool is present and no temporary link is left behind"
    );
    for name in LINKED_PROGRAMS {
        assert_eq!(
            std::fs::read_link(bin_dir(config).join(name)).unwrap(),
            hook,
            "{name} links to hook"
        );
    }
}

mod broker {
    use super::*;
    use crate::sysload::lease_broker::{
        acquire_via_ipc, query_status, start_with_ports, AcquirePolicy, BrokerAcquireOutcome,
        BrokerPorts, DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_STATUS_TIMEOUT,
    };
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    struct TestPorts {
        load: Mutex<Load>,
        slots: Mutex<u32>,
        steward_cwd: Mutex<Option<(String, String)>>,
    }

    impl TestPorts {
        fn new(load: Load, slots: u32) -> Arc<Self> {
            Arc::new(Self {
                load: Mutex::new(load),
                slots: Mutex::new(slots),
                steward_cwd: Mutex::new(None),
            })
        }
    }

    impl BrokerPorts for TestPorts {
        fn load(&self) -> Load {
            self.load.lock().unwrap().clone()
        }

        fn configured_slots(&self) -> u32 {
            *self.slots.lock().unwrap()
        }

        fn steward_refusal(&self, cwd: &str) -> Option<String> {
            let guard = self.steward_cwd.lock().unwrap();
            guard
                .as_ref()
                .filter(|(covered, _)| covered == cwd)
                .map(|(_, msg)| msg.clone())
        }

        fn now_ns(&self) -> u64 {
            crate::sysload::Clock::now().mono_ns
        }
    }

    fn test_config() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix("lb")
            .tempdir_in(std::env::temp_dir())
            .unwrap();
        let config = dir.path().join("cfg");
        std::fs::create_dir_all(&config).unwrap();
        (dir, config)
    }

    fn policy(slots: usize, wait_max_ms: u64, wait_hard_ms: u64) -> AcquirePolicy {
        AcquirePolicy {
            slots,
            wait_max_ms,
            wait_hard_ms,
            announce_ms: 100,
        }
    }

    #[test]
    fn dropping_a_holder_connection_wakes_the_next_waiter_immediately() {
        let (_dir, config) = test_config();
        let ports = TestPorts::new(verdict(Tier::Clear, true), 1);
        let _broker = start_with_ports(&config, ports).expect("start broker");

        let mut rec1 = record(1001, "agent:a", Priority::Observed, 1);
        rec1.label = "cargo build".into();
        let outcome1 = acquire_via_ipc(
            &config,
            &rec1,
            &policy(1, 5_000, 10_000),
            DEFAULT_HANDSHAKE_TIMEOUT,
            |_| {},
        )
        .expect("acquire 1");
        let BrokerAcquireOutcome::Granted(grant1) = outcome1 else {
            panic!("expected immediate grant");
        };
        assert_eq!((grant1.slot, grant1.overflow), (1, false));

        // Verify Health status reports the active holder.
        let snap = query_status(&config, DEFAULT_STATUS_TIMEOUT).expect("status");
        assert_eq!(snap.holders.len(), 1);
        assert_eq!(snap.holders[0].pid, 1001);
        assert!(snap.waiters.is_empty());

        // Start a second waiter on another thread; it must wait until grant1 drops.
        let config2 = config.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let rec2 = record(1002, "agent:b", Priority::Observed, 2);
            let started = Instant::now();
            let outcome2 = acquire_via_ipc(
                &config2,
                &rec2,
                &policy(1, 10_000, 20_000),
                DEFAULT_HANDSHAKE_TIMEOUT,
                |_| {},
            )
            .expect("acquire 2");
            tx.send((outcome2, started.elapsed())).unwrap();
        });

        // Wait until waiter 2 is visible in status.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let st = query_status(&config, DEFAULT_STATUS_TIMEOUT).expect("status");
            if st.waiters.len() == 1 {
                assert_eq!(st.waiters[0].record.pid, 1002);
                break;
            }
            assert!(Instant::now() < deadline, "waiter 2 never queued");
            std::thread::sleep(Duration::from_millis(15));
        }

        // Drop holder 1 and verify waiter 2 wakes up immediately (no 2s poll).
        let dropped_at = Instant::now();
        drop(grant1);
        let (outcome2, _) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let wakeup = dropped_at.elapsed();
        handle.join().unwrap();
        assert!(
            matches!(
                outcome2,
                BrokerAcquireOutcome::Granted(ref g) if g.slot == 1 && !g.overflow
            ),
            "expected slot 1 grant"
        );
        assert!(
            wakeup < Duration::from_millis(1_000),
            "expected immediate wakeup on disconnect, took {wakeup:?}"
        );
    }

    #[test]
    fn broker_enforces_steward_refusal_per_cwd_and_unblocks_when_cleared() {
        let (_dir, config) = test_config();
        let ports = TestPorts::new(verdict(Tier::Clear, true), 2);
        *ports.steward_cwd.lock().unwrap() = Some((
            "/covered/repo".into(),
            "Manvi system steward critical slowdown is active".into(),
        ));
        let _broker = start_with_ports(&config, Arc::clone(&ports)).expect("start broker");

        // Uncovered cwd is granted immediately.
        let mut uncovered = record(2001, "agent:u", Priority::Observed, 1);
        uncovered.cwd = "/other/repo".into();
        let out_u = acquire_via_ipc(
            &config,
            &uncovered,
            &policy(2, 5_000, 10_000),
            DEFAULT_HANDSHAKE_TIMEOUT,
            |_| {},
        )
        .expect("uncovered acquire");
        assert!(matches!(out_u, BrokerAcquireOutcome::Granted(_)));

        // Covered cwd is held back until steward refusal clears.
        let config_c = config.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let mut covered = record(2002, "agent:c", Priority::Observed, 2);
            covered.cwd = "/covered/repo".into();
            let mut notes = Vec::new();
            let out = acquire_via_ipc(
                &config_c,
                &covered,
                &policy(2, 5_000, 10_000),
                DEFAULT_HANDSHAKE_TIMEOUT,
                |line| notes.push(line.to_string()),
            )
            .expect("covered acquire");
            tx.send((out, notes)).unwrap();
        });

        // Wait until queued, then clear steward refusal.
        let deadline = Instant::now() + Duration::from_secs(5);
        while query_status(&config, DEFAULT_STATUS_TIMEOUT)
            .map(|s| s.waiters.len())
            .unwrap_or(0)
            == 0
        {
            assert!(Instant::now() < deadline, "covered waiter never queued");
            std::thread::sleep(Duration::from_millis(15));
        }
        *ports.steward_cwd.lock().unwrap() = None;

        let (out_c, notes) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        waiter.join().unwrap();
        assert!(matches!(out_c, BrokerAcquireOutcome::Granted(_)));
        assert!(
            notes.iter().any(|n| n.contains("Manvi system steward")),
            "expected steward refusal note, got {notes:?}"
        );
    }

    #[test]
    fn health_status_reads_live_broker_state_and_handles_offline_gracefully() {
        let (_dir, config) = test_config();
        let settings = crate::tool_config::HostLoadLeases::default();
        let load = verdict(Tier::Clear, true);

        // Offline broker: no error crash, empty holders/waiters, clear message.
        let offline = status(Some(&config), &settings, &load, Ok((0, false)), false);
        assert!(offline.holders.is_empty());
        assert!(offline.waiters.is_empty());
        assert!(offline.overflow.is_none());

        // Start broker and hold a slot -> status reports it live.
        let ports = TestPorts::new(load.clone(), 2);
        let _broker = start_with_ports(&config, ports).expect("start broker");
        let rec = record(3001, "agent:h", Priority::Observed, 1);
        let BrokerAcquireOutcome::Granted(_held) = acquire_via_ipc(
            &config,
            &rec,
            &policy(2, 5_000, 10_000),
            DEFAULT_HANDSHAKE_TIMEOUT,
            |_| {},
        )
        .expect("acquire") else {
            panic!("expected grant");
        };

        let live = status(Some(&config), &settings, &load, Ok((0, false)), false);
        assert_eq!(live.holders.len(), 1);
        assert_eq!(live.holders[0].pid, 3001);
        assert_eq!(live.error, None);
    }

    #[test]
    fn resolve_hook_binary_in_prefers_waylode_hook_and_falls_back_to_gitpulse_hook() {
        let dir = tempfile::tempdir().unwrap();
        let primary = dir
            .path()
            .join(format!("waylode-hook{}", std::env::consts::EXE_SUFFIX));
        let legacy = dir
            .path()
            .join(format!("gitpulse-hook{}", std::env::consts::EXE_SUFFIX));

        // Neither exists -> defaults to primary path.
        assert_eq!(resolve_hook_binary_in(dir.path()), primary);

        // Only legacy exists -> resolves to legacy.
        std::fs::write(&legacy, b"").unwrap();
        assert_eq!(resolve_hook_binary_in(dir.path()), legacy);

        // Both exist -> prefers primary.
        std::fs::write(&primary, b"").unwrap();
        assert_eq!(resolve_hook_binary_in(dir.path()), primary);
    }
}

#[test]
fn a_waiting_wrapper_and_a_proxys_child_are_not_builds_that_bypassed_the_wrapper() {
    use std::collections::HashSet;
    // (pid, ppid, is a leased build by argv)
    let rows = [
        (1, 0, false),
        (10, 1, false), // a shell
        (20, 10, true), // a wrapper waiting for a slot: argv is `cargo build`
        (30, 10, true), // a build holding a slot (exec'd wrapper)
        (31, 30, true), // its child
        (40, 10, true), // a rustup proxy that runs the real cargo as a child
        (41, 40, true), // the toolchain cargo
        (50, 10, true), // a build that never went through the wrapper
        (60, 10, false),
    ];
    let covered: HashSet<i32> = [20, 30].into_iter().collect();
    // Only the proxy chain (one build) and the bypassing build count.
    assert_eq!(count_unleased(&rows, &covered), 2);
    // Without the holder and the waiter being known, all four roots count: the
    // waiting wrapper was the false positive.
    assert_eq!(count_unleased(&rows, &HashSet::new()), 4);
}

#[test]
fn a_queue_only_status_does_not_claim_to_have_counted_what_it_skipped() {
    let temp = tempfile::tempdir().unwrap();
    let load = Load::Unknown("test".into());
    let settings = crate::tool_config::HostLoadLeases::default();
    let out = status(
        Some(temp.path()),
        &settings,
        &load,
        Err("skipped".into()),
        false,
    );
    assert_eq!(out.unleased_running, None);
    assert!(out
        .unleased_error
        .as_deref()
        .unwrap()
        .contains("queue-only"));
    assert_eq!(out.misses, None);
    // A capped miss count is carried as a floor.
    let capped = status(Some(temp.path()), &settings, &load, Ok((7, true)), false);
    assert_eq!((capped.misses, capped.misses_truncated), (Some(7), true));
}

#[test]
fn only_an_identity_that_names_lease_is_a_lease_wrapper() {
    // What `hooks::identity` prints on this tree.
    assert_eq!(
        identity_serves_lease(&crate::hooks::identity()),
        Ok(()),
        "this build's own --version answer passes"
    );
    assert_eq!(
        identity_serves_lease(
            "waylode-hook 1.2.3\nsubcommands: collision-guard, command-gate, lease\n"
        ),
        Ok(())
    );
    assert_eq!(
        identity_serves_lease(
            "gitpulse-hook 1.2.3\nsubcommands: collision-guard, command-gate, lease\n"
        ),
        Ok(())
    );
    // A build from before leases: it answers, and does not serve lease mode.
    let old = identity_serves_lease(
        "gitpulse-hook 1.0.0\nsubcommands: collision-guard, command-gate, session-brief\n",
    )
    .unwrap_err();
    assert!(old.contains("does not serve lease mode"), "{old}");
    // `lease` must be a whole entry, not part of one.
    assert!(identity_serves_lease("gitpulse-hook 1\nsubcommands: release, leases\n").is_err());
    // A build older than --version answers nothing at all.
    let silent = identity_serves_lease("").unwrap_err();
    assert!(silent.contains("no identity"), "{silent}");
    // Something else entirely.
    assert!(identity_serves_lease("cargo 1.91.0 (abc 2025-10-10)\n").is_err());
    assert!(identity_serves_lease("gitpulse-hook 1.0.0\n").is_err());
}

#[cfg(unix)]
#[test]
fn a_hook_that_is_not_a_lease_wrapper_is_never_linked_and_takes_its_stale_links_with_it() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let other = temp.path().join("other-install-hook");
    crate::test_support::fake_lease_hook(&other);
    // Links an earlier install made to its own, working, wrapper.
    ensure_links(&config, &other).unwrap();
    // This install's hook predates leases.
    let stale = temp.path().join("gitpulse-hook");
    std::fs::write(
        &stale,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then printf 'gitpulse-hook 1.0.0\\nsubcommands: collision-guard\\n'; fi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o755)).unwrap();
    let refused = ensure_links(&config, &stale).unwrap_err();
    assert!(refused.contains("does not serve lease mode"), "{refused}");
    let cargo = bin_dir(&config).join("cargo");
    assert_eq!(
        std::fs::read_link(&cargo).unwrap(),
        other,
        "a link that reaches a working wrapper is not taken away"
    );
    assert_eq!(links_problem(&bin_dir(&config), None), None);
    // The other install's wrapper goes stale as well (an in-place downgrade):
    // now nothing in the folder reaches a wrapper, and it is emptied.
    std::fs::remove_file(&other).unwrap();
    std::fs::copy(&stale, &other).unwrap();
    let refused = ensure_links(&config, &stale).unwrap_err();
    assert!(
        refused.contains("removed the")
            && refused.contains("link(s) that did not reach a lease wrapper"),
        "{refused}"
    );
    for name in LINKED_PROGRAMS {
        assert!(bin_dir(&config).join(name).symlink_metadata().is_err());
    }
}

#[cfg(unix)]
#[test]
fn a_hook_that_cannot_be_asked_makes_and_takes_away_no_link() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let good = temp.path().join("other-install-hook");
    crate::test_support::fake_lease_hook(&good);
    ensure_links(&config, &good).unwrap();
    let cargo = bin_dir(&config).join("cargo");
    // A hook that never answers --version, as a spawn deferred under load or
    // a wedged binary looks to the probe: unknown, which is not a verdict.
    let silent = temp.path().join("gitpulse-hook");
    // It writes its pid first (an `exec` keeps it), so the test can see that
    // the probe does not leave the silent hook running behind it.
    let silent_pid = temp.path().join("silent.pid");
    std::fs::write(
        &silent,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n",
            silent_pid.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&silent, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        hook_serves_lease(&silent).is_err(),
        "unknown is never a pass"
    );
    let pid: i32 = std::fs::read_to_string(&silent_pid)
        .expect("the silent hook ran far enough to write its pid")
        .trim()
        .parse()
        .unwrap();
    let still_running = |pid: i32| {
        use crate::procguard::LockedSpawn;
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output_locked()
            .unwrap();
        let stat = String::from_utf8_lossy(&out.stdout).trim().to_string();
        !stat.is_empty() && !stat.starts_with('Z')
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
    while still_running(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let left = still_running(pid);
    if left {
        // SAFETY: a pid this test recorded from the process it started.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    assert!(!left, "the probe left the silent hook ({pid}) running");
    let first = ensure_links(&config, &silent).unwrap_err();
    assert_eq!(
        std::fs::read_link(&cargo).unwrap(),
        good,
        "a working link is not replaced by one that could not be checked: {first}"
    );
    // Links whose own target could not be asked are not taken away either.
    for name in LINKED_PROGRAMS {
        let link = bin_dir(&config).join(name);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&silent, &link).unwrap();
    }
    let second = ensure_links(&config, &silent).unwrap_err();
    for name in LINKED_PROGRAMS {
        assert_eq!(
            std::fs::read_link(bin_dir(&config).join(name)).ok(),
            Some(silent.clone()),
            "{name}: a probe that did not run is not grounds to remove a link: {second}"
        );
    }
    assert!(first.contains("could not be verified"), "{first}");
    assert!(!second.contains("removed"), "{second}");
    // Health and routing still say the links are not verified.
    let problem = links_problem(&bin_dir(&config), None).unwrap();
    assert!(problem.contains("not verified"), "{problem}");
}
