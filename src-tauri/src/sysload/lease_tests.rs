// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
    let tools = crate::test_support::fake_build_tools(&temp.path().join("tools"));
    ensure_links(config, &hook, &tools).unwrap();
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
fn an_agent_outside_a_terminal_is_pointed_at_the_links_by_the_terminals_rule() {
    let serial = crate::test_support::env::env_serial();
    let (home, _env, bin) = crate::test_support::lease_links(&serial);
    let path = crate::test_support::command_path;
    let mut own = std::process::Command::new("agent");
    own.env("PATH", "/own/bin:/bin");
    apply_agent_launch_env(&mut own);
    assert_eq!(
        path(&own).unwrap(),
        [bin.clone(), "/own/bin".into(), "/bin".into()]
    );
    // One that sets no PATH keeps the one it would inherit, behind the links.
    let mut inherits = std::process::Command::new("agent");
    apply_agent_launch_env(&mut inherits);
    let mut expected = vec![bin.clone()];
    expected.extend(
        std::env::split_paths(&std::env::var_os("PATH").unwrap()).filter(|entry| *entry != bin),
    );
    assert_eq!(path(&inherits).unwrap(), expected);

    // Leases off: PATH as it was, and a stale marker taken away.
    std::fs::write(
        home.path().join("tools.json"),
        r#"{"version":1,"host_load_leases":{"mode":"off"}}"#,
    )
    .unwrap();
    crate::tool_config::invalidate_cache();
    let mut off = std::process::Command::new("agent");
    off.env("PATH", "/own/bin")
        .env(crate::hooks::lease_env::BIN_ENV, "/stale");
    apply_agent_launch_env(&mut off);
    assert_eq!(path(&off).unwrap(), [PathBuf::from("/own/bin")]);
    assert!(off
        .get_envs()
        .any(|(name, value)| name == crate::hooks::lease_env::BIN_ENV && value.is_none()));
}

#[cfg(unix)]
#[test]
fn the_links_are_made_repaired_by_rename_and_refused_without_a_hook_to_point_at() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path();
    let hook = temp.path().join("gitpulse-hook");
    let tools = crate::test_support::fake_build_tools(&temp.path().join("tools"));
    let missing = ensure_links(config, &hook, &tools).unwrap_err();
    assert!(missing.contains("does not exist"), "{missing}");
    crate::test_support::fake_lease_hook(&hook);
    ensure_links(config, &hook, &tools).unwrap();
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
    ensure_links(config, &hook, &tools).unwrap();
    assert_eq!(std::fs::read_link(&cargo).unwrap(), hook);
    assert_eq!(std::fs::read_link(&go).unwrap(), hook);
    let leftovers = std::fs::read_dir(bin_dir(config)).unwrap().count();
    assert_eq!(
        leftovers, 3,
        "cargo, go and the link to the hook: no temporary link is left behind"
    );
}

#[cfg(unix)]
mod disk {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};

    const HOLD_ENV: &str = "GITPULSE_LEASE_TEST_HOLD";

    /// The body of the process that holds a slot or a ticket for a test: a
    /// record lock is invisible to its own process, so another one must hold
    /// it. Under a normal test run (no [`HOLD_ENV`]) it returns at once.
    #[test]
    fn hold_a_slot_or_a_ticket_process() {
        let Ok(spec) = std::env::var(HOLD_ENV) else {
            return;
        };
        let (root, what) = spec.split_once('|').unwrap();
        let dir = Dir::open(std::path::Path::new(root)).unwrap();
        let me = i32::try_from(std::process::id()).unwrap();
        let rec = record(me, "agent:held", Priority::Observed, 1);
        let held: Box<dyn std::any::Any> = match what {
            "ticket" => Box::new(dir.enqueue(&rec).unwrap()),
            "overflow" => Box::new(
                dir.take_overflow(&rec)
                    .unwrap()
                    .expect("the overflow slot is free"),
            ),
            "bare-slot" => {
                // A lock with no record beside it.
                use std::os::fd::AsRawFd;
                let file =
                    crate::fs_entry::open_private_record(&dir.root().join("slot-2")).unwrap();
                // SAFETY: plain data, valid zeroed.
                let mut lock: libc::flock = unsafe { std::mem::zeroed() };
                lock.l_type = libc::F_WRLCK as _;
                lock.l_whence = libc::SEEK_SET as _;
                lock.l_len = 1;
                // SAFETY: an open descriptor and a valid `flock`.
                assert_eq!(
                    unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &mut lock) },
                    0
                );
                Box::new(file)
            }
            slot => Box::new(
                dir.take(slot.parse().unwrap(), &rec)
                    .unwrap()
                    .expect("the slot is free"),
            ),
        };
        println!("held");
        std::io::stdout().flush().unwrap();
        // Until the parent closes our stdin or kills us.
        let mut sink = String::new();
        let _ = std::io::stdin().read_line(&mut sink);
        drop(held);
    }

    struct Holding {
        child: Child,
    }

    impl Holding {
        fn start(root: &std::path::Path, what: &str) -> Self {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "sysload::lease::tests::disk::hold_a_slot_or_a_ticket_process",
                    "--nocapture",
                    "--test-threads=1",
                    "-q",
                ])
                .env(HOLD_ENV, format!("{}|{what}", root.display()))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn_locked()
                .unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap());
            let mut line = String::new();
            loop {
                line.clear();
                assert!(
                    lines.read_line(&mut line).unwrap() > 0,
                    "the holder exited before it held"
                );
                if line.trim() == "held" {
                    break;
                }
            }
            Self { child }
        }

        fn pid(&self) -> i32 {
            i32::try_from(self.child.id()).unwrap()
        }

        fn kill(mut self) {
            self.child.kill().unwrap();
            self.child.wait().unwrap();
        }
    }

    fn dir() -> (tempfile::TempDir, Dir) {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open(&temp.path().join("leases")).unwrap();
        (temp, dir)
    }

    #[test]
    fn a_record_without_a_lock_is_not_a_holder() {
        let (_temp, dir) = dir();
        // The slot file exists and so does a record naming a build, but no
        // process holds the lock: the build died, or this is a leftover.
        crate::fs_entry::open_private_record(&dir.root().join("slot-1")).unwrap();
        std::fs::write(
            dir.root().join("slot-1.json"),
            serde_json::to_vec(&record(999_999, "agent:gone", Priority::Observed, 1)).unwrap(),
        )
        .unwrap();
        let board = dir.board(&Own::default());
        assert!(board.holders.is_empty(), "{:?}", board.holders);
        assert!(board.unreadable.is_empty());
        assert_eq!(Dir::lowest_free(&board, &Own::default()), Some(1));
    }

    #[test]
    fn a_lock_with_a_record_is_a_holder_and_one_without_is_a_holder_with_no_name() {
        let (_temp, dir) = dir();
        let named = Holding::start(dir.root(), "1");
        let bare = Holding::start(dir.root(), "bare-slot");
        // A record left by an earlier holder of the bare slot names another
        // pid: it is not shown as this holder's.
        std::fs::write(
            dir.root().join("slot-2.json"),
            serde_json::to_vec(&record(31337, "agent:earlier", Priority::Observed, 1)).unwrap(),
        )
        .unwrap();
        let board = dir.board(&Own::default());
        assert_eq!(board.holders.len(), 2, "{:?}", board.holders);
        let one = board.holders.iter().find(|h| h.slot == 1).unwrap();
        assert_eq!(one.pid, named.pid());
        assert_eq!(one.record.as_ref().unwrap().session_key, "agent:held");
        let two = board.holders.iter().find(|h| h.slot == 2).unwrap();
        assert_eq!((two.pid, two.record.as_ref()), (bare.pid(), None));
        assert_eq!(Dir::lowest_free(&board, &Own::default()), Some(3));
        named.kill();
        bare.kill();
        assert!(
            dir.board(&Own::default()).holders.is_empty(),
            "locks die with the holder"
        );
    }

    #[test]
    fn a_dead_waiters_ticket_is_removed() {
        let (_temp, dir) = dir();
        let alive = Holding::start(dir.root(), "ticket");
        let queue = dir.root().join(QUEUE_DIR);
        // Another waiter's ticket nobody holds the lock on.
        let dead = queue.join("00000000000000000005-31337.json");
        {
            use std::os::unix::fs::OpenOptionsExt;
            let dead_file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&dead)
                .unwrap();
            serde_json::to_writer(
                &dead_file,
                &record(31337, "agent:dead", Priority::Observed, 5),
            )
            .unwrap();
        }
        assert!(dead.exists());
        let board = dir.board(&Own::default());
        assert_eq!(board.waiters.len(), 1, "{:?}", board.waiters);
        assert_eq!(board.waiters[0].record.session_key, "agent:held");
        assert!(!dead.exists(), "the dead ticket is deleted by the reader");
        assert!(board.unreadable.is_empty());
        // And when the live waiter is killed its place is freed too.
        alive.kill();
        assert!(dir.board(&Own::default()).waiters.is_empty());
        assert_eq!(std::fs::read_dir(&queue).unwrap().count(), 0);
    }

    #[test]
    fn a_ticket_that_enqueue_made_is_in_the_queue_and_never_probed_by_its_owner() {
        let (_temp, dir) = dir();
        let mut mine = record(std::process::id() as i32, "agent:me", Priority::Observed, 3);
        mine.start_us = 2;
        let ticket = dir.enqueue(&mine).unwrap();
        assert!(dir.still_queued(&ticket));
        // Read as another process would see it, from this one: its own
        // ticket is skipped, which is what keeps the lock.
        let board = dir.board(&ticket.own());
        assert!(board.waiters.is_empty());
        // A reader that did not skip it would find it unlocked (a process's
        // own lock never conflicts with itself) and delete a live ticket.
        let naive = dir.board(&Own::default());
        assert!(
            naive.waiters.is_empty(),
            "own lock is invisible to own probe"
        );
        assert!(!dir.still_queued(&ticket), "so the naive read deleted it");
        ticket.withdraw();
    }

    #[test]
    fn a_directory_another_user_could_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("leases");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = Dir::open(&root).unwrap_err();
        assert!(error.contains("not a private directory"), "{error}");
        // A symlink in its place is refused too.
        let real = temp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(Dir::open(&link).is_err());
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
    let tools = crate::test_support::fake_build_tools(&temp.path().join("tools"));
    ensure_links(&config, &other, &tools).unwrap();
    // This install's hook predates leases.
    let stale = temp.path().join("gitpulse-hook");
    std::fs::write(
        &stale,
        "#!/bin/sh\nif [ \"$1\" = --version ]; then printf 'gitpulse-hook 1.0.0\\nsubcommands: collision-guard\\n'; fi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o755)).unwrap();
    let refused = ensure_links(&config, &stale, &tools).unwrap_err();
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
    let refused = ensure_links(&config, &stale, &tools).unwrap_err();
    assert!(
        refused.contains("removed the cargo and go link(s)"),
        "{refused}"
    );
    assert!(cargo.symlink_metadata().is_err());
    assert!(bin_dir(&config).join("go").symlink_metadata().is_err());
}

#[cfg(unix)]
#[test]
fn a_hook_that_cannot_be_asked_makes_and_takes_away_no_link() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let good = temp.path().join("other-install-hook");
    crate::test_support::fake_lease_hook(&good);
    let tools = crate::test_support::fake_build_tools(&temp.path().join("tools"));
    ensure_links(&config, &good, &tools).unwrap();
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
    let first = ensure_links(&config, &silent, &tools).unwrap_err();
    assert_eq!(
        std::fs::read_link(&cargo).unwrap(),
        good,
        "a working link is not replaced by one that could not be checked: {first}"
    );
    // Links whose own target could not be asked are not taken away either.
    for name in ["cargo", "go"] {
        let link = bin_dir(&config).join(name);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&silent, &link).unwrap();
    }
    let second = ensure_links(&config, &silent, &tools).unwrap_err();
    for name in ["cargo", "go"] {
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

/// Writes an executable called `name` into `dir`.
#[cfg(unix)]
fn installed(dir: &Path, name: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let program = dir.join(name);
    std::fs::write(&program, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The programs that have a link in the folder, sorted.
#[cfg(unix)]
fn linked(bin: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(bin)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != HOOK_LINK)
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
#[test]
fn only_the_setting_links_more_than_cargo_and_go_and_only_what_is_installed() {
    let serial = crate::test_support::env::env_serial();
    let (home, _env, bin) = crate::test_support::lease_links(&serial);
    let _flag = crate::test_support::env::bind_env(&serial)
        .remove(crate::tool_config::LEASE_SHELL_SHIM_ENV);
    let own = home.path().join("own-bin");
    installed(&own, "npm");
    installed(&own, "pytest");
    let set = |on: bool| {
        std::fs::write(
            home.path().join("tools.json"),
            format!(r#"{{"version":1,"host_load_leases":{{"shell_shim":{on}}}}}"#),
        )
        .unwrap();
        crate::tool_config::invalidate_cache();
    };
    let launch = || {
        let mut command = std::process::Command::new("agent");
        command.env("PATH", &own).env("ZDOTDIR", "/theirs");
        apply_agent_launch_env(&mut command);
        let get = |name: &str| {
            command
                .get_envs()
                .find(|(have, _)| *have == name)
                .and_then(|(_, value)| value.map(PathBuf::from))
        };
        (
            get("ZDOTDIR"),
            get(crate::hooks::lease_shim::ORIG_ZDOTDIR_ENV),
        )
    };

    // As installed: two links, and the shell's own startup.
    assert_eq!(launch(), (Some("/theirs".into()), None));
    assert_eq!(linked(&bin), ["cargo", "go"]);

    // On: what this agent's PATH has. pnpm is not there, so nothing says it is.
    set(true);
    let (zdotdir, theirs) = launch();
    assert!(zdotdir.unwrap().ends_with("lease-shim/zdotdir"));
    assert_eq!(
        theirs,
        Some("/theirs".into()),
        "the agent's, not this app's"
    );
    assert_eq!(linked(&bin), ["cargo", "go", "npm", "pytest"]);
    assert_eq!(
        std::fs::read_link(bin.join("npm")).unwrap(),
        std::fs::read_link(bin.join("cargo")).unwrap()
    );
    // One in a sandbox that may not read the folder keeps its own startup.
    let env_of = |name: &str| (name == "PATH").then(|| own.clone().into_os_string());
    assert!(!agent_launch_env(&env_of, false)
        .iter()
        .any(|(name, _)| *name == "ZDOTDIR" || *name == "BASH_ENV"));

    // Uninstalled: its link goes at the next launch.
    std::fs::remove_file(own.join("npm")).unwrap();
    launch();
    assert_eq!(linked(&bin), ["cargo", "go", "pytest"]);

    set(false);
    assert_eq!(launch(), (Some("/theirs".into()), None));
    assert_eq!(linked(&bin), ["cargo", "go"]);
}

#[cfg(unix)]
#[test]
fn a_hook_that_is_no_wrapper_takes_the_extra_links_away_too() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path();
    let hook = config.join("waylode-hook");
    crate::test_support::fake_lease_hook(&hook);
    let tools = crate::test_support::fake_build_tools(&config.join("tools"));
    ensure_links(config, &hook, &tools).unwrap();
    let own = config.join("own-bin");
    installed(&own, "npm");
    let bin = bin_dir(config);
    sync_extra_links(&bin, Some(own.as_os_str()), true);
    assert_eq!(linked(&bin), ["cargo", "go", "npm"]);
    std::fs::remove_file(&hook).unwrap();
    ensure_links(config, &hook, &tools).unwrap_err();
    assert_eq!(linked(&bin), Vec::<String>::new());
    assert!(bin.join(HOOK_LINK).symlink_metadata().is_err());
}

#[cfg(unix)]
#[test]
fn a_build_tool_that_is_not_installed_has_no_link_until_it_is() {
    use std::ffi::OsStr;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path();
    let hook = config.join("waylode-hook");
    crate::test_support::fake_lease_hook(&hook);
    let own = config.join("own-bin");
    let path = own.as_os_str();
    installed(&own, "npm");
    let bin = bin_dir(config);
    let routed = || {
        launch_env(Some(config), Some(OsStr::new("/bin")), true)
            .iter()
            .any(|(name, value)| *name == "PATH" && value.is_some())
    };

    // Neither: `command -v cargo` finds nothing, and the folder is still fit
    // for an agent to start with.
    ensure_links(config, &hook, path).unwrap();
    assert_eq!(linked(&bin), Vec::<String>::new());
    assert_eq!(links_problem(&bin, Some(&hook)), None);
    assert!(routed());
    link_installed(&bin, path);
    assert_eq!(linked(&bin), Vec::<String>::new());
    // A computer with JavaScript alone still has its builds leased.
    sync_extra_links(&bin, Some(path), true);
    assert_eq!(linked(&bin), ["npm"]);
    sync_extra_links(&bin, None, false);

    // Rust only.
    installed(&own, "cargo");
    ensure_links(config, &hook, path).unwrap();
    assert_eq!(linked(&bin), ["cargo"]);
    assert_eq!(links_problem(&bin, None), None);

    // Go is installed while the app runs: the next agent's builds go through
    // the wrapper, and an agent without it on PATH takes nothing away.
    installed(&own, "go");
    link_installed(&bin, path);
    link_installed(&bin, OsStr::new("/nowhere"));
    assert_eq!(linked(&bin), ["cargo", "go"]);
    assert_eq!(std::fs::read_link(bin.join("go")).unwrap(), hook);

    // Uninstalled: gone when the app starts again.
    std::fs::remove_file(own.join("go")).unwrap();
    ensure_links(config, &hook, path).unwrap();
    assert_eq!(linked(&bin), ["cargo"]);

    // A link that is there and does not work is still a problem.
    std::fs::remove_file(bin.join("cargo")).unwrap();
    std::os::unix::fs::symlink("/gone/waylode-hook", bin.join("cargo")).unwrap();
    assert!(links_problem(&bin, None).is_some());
    assert!(!routed());
}

#[cfg(unix)]
#[test]
fn an_agent_launched_after_a_tool_was_installed_gets_its_link() {
    let serial = crate::test_support::env::env_serial();
    let (home, _env, bin) = crate::test_support::lease_links(&serial);
    let own = home.path().join("own-bin");
    installed(&own, "cargo");
    let hook = home.path().join("waylode-hook");
    ensure_links(&home.path().join("state"), &hook, own.as_os_str()).unwrap();
    assert_eq!(linked(&bin), ["cargo"]);
    installed(&own, "go");
    let mut command = std::process::Command::new("agent");
    command.env("PATH", &own);
    apply_agent_launch_env(&mut command);
    assert_eq!(linked(&bin), ["cargo", "go"]);
}

#[cfg(unix)]
#[test]
fn a_headless_server_makes_missing_links_and_leaves_working_ones() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let (first, second) = (temp.path().join("first"), temp.path().join("second"));
    for dir in [&first, &second] {
        std::fs::create_dir_all(dir).unwrap();
        crate::test_support::fake_lease_hook(&dir.join("waylode-hook"));
    }
    let tools = temp.path().join("tools");
    installed(&tools, "cargo");
    let path = tools.as_os_str();
    fill_missing_links(&config, &first.join("wayloded"), path).unwrap();
    let cargo = bin_dir(&config).join("cargo");
    assert_eq!(
        std::fs::read_link(&cargo).unwrap(),
        first.join("waylode-hook")
    );
    // Another install's server does not take them over, also when it links a
    // tool installed since.
    installed(&tools, "go");
    fill_missing_links(&config, &second.join("wayloded"), path).unwrap();
    assert_eq!(
        std::fs::read_link(bin_dir(&config).join("go")).unwrap(),
        first.join("waylode-hook")
    );
    assert_eq!(
        std::fs::read_link(&cargo).unwrap(),
        first.join("waylode-hook")
    );
    std::fs::remove_file(first.join("waylode-hook")).unwrap();
    fill_missing_links(&config, &second.join("wayloded"), path).unwrap();
    assert_eq!(
        std::fs::read_link(&cargo).unwrap(),
        second.join("waylode-hook")
    );
}

#[cfg(unix)]
#[test]
fn a_hook_that_cannot_be_verified_gets_no_link_for_a_tool_installed_since() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let hook = temp.path().join("waylode-hook");
    // It fails to say what it is until `ready` is there.
    let ready = temp.path().join("ready");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n[ -e '{}' ] || exit 1\nprintf 'waylode-hook 0.0.0-test\\nsubcommands: lease\\n'\n",
            ready.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(check_hook(&hook), HookCheck::Unverified(_)));

    let bin = bin_dir(&config);
    std::fs::create_dir_all(&config).unwrap();
    crate::hooks::advisory_once::private_dir(&bin).unwrap();
    for name in [HOOK_LINK, "cargo"] {
        std::os::unix::fs::symlink(&hook, bin.join(name)).unwrap();
    }
    let tools = crate::test_support::fake_build_tools(&temp.path().join("tools"));
    let exe = temp.path().join("wayloded");

    // A session that is running has the folder on PATH, so a `go` link to this
    // hook would answer its `go test` with a success and no test run.
    fill_missing_links(&config, &exe, &tools).unwrap();
    assert_eq!(linked(&bin), ["cargo"]);
    link_installed(&bin, &tools);
    assert_eq!(linked(&bin), ["cargo"]);

    std::fs::write(&ready, "").unwrap();
    fill_missing_links(&config, &exe, &tools).unwrap();
    assert_eq!(linked(&bin), ["cargo", "go"]);
}

#[cfg(unix)]
#[test]
fn a_headless_server_takes_away_what_an_older_version_linked_without_looking() {
    use std::ffi::OsStr;
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let bin = bin_dir(&config);
    let (own, other) = (temp.path().join("own"), temp.path().join("other"));
    for dir in [&own, &other] {
        std::fs::create_dir_all(dir).unwrap();
        crate::test_support::fake_lease_hook(&dir.join("waylode-hook"));
    }
    std::fs::create_dir_all(&config).unwrap();
    crate::hooks::advisory_once::private_dir(&bin).unwrap();
    for name in LINKED_PROGRAMS {
        std::os::unix::fs::symlink(own.join("waylode-hook"), bin.join(name)).unwrap();
    }
    let tools = temp.path().join("tools");
    installed(&tools, "cargo");
    // Another install's links are not this one's to take away.
    fill_missing_links(&config, &other.join("wayloded"), tools.as_os_str()).unwrap();
    assert_eq!(linked(&bin), ["cargo", "go"]);
    fill_missing_links(&config, &own.join("wayloded"), tools.as_os_str()).unwrap();
    assert_eq!(linked(&bin), ["cargo"]);
    // Once: a server that a host started with a short PATH takes nothing.
    fill_missing_links(&config, &own.join("wayloded"), OsStr::new("/nowhere")).unwrap();
    assert_eq!(linked(&bin), ["cargo"]);
}

#[cfg(unix)]
#[test]
fn a_headless_server_makes_no_links_unless_the_setting_is_on() {
    let serial = crate::test_support::env::env_serial();
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("state");
    let _env = crate::test_support::env::bind_env(&serial)
        .set("WAYLODE_STATE_DIR", &state)
        .set(
            crate::tool_config::TOOL_CONFIG_ENV,
            temp.path().join("tools.json"),
        )
        .remove(crate::tool_config::LEASE_SHELL_SHIM_ENV)
        .invalidating(crate::tool_config::invalidate_cache);
    assert!(!crate::tool_config::lease_shell_shim_enabled());
    install_headless_links();
    assert!(!bin_dir(&state).exists());
}
