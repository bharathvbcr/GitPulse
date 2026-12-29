// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use crate::sysload::lease::{Priority, MAX_SLOTS};
use crate::sysload::{Binding, PublishedVerdict, Tier};
use std::os::unix::fs::symlink;

fn os(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

fn verdict(tier: Tier, admit: bool) -> Load {
    Load::Verdict(PublishedVerdict {
        tier,
        binding: Some(Binding::Swap),
        admit,
        shed_background: false,
        shed_reactive: false,
    })
}

/// A clock that only moves when the wrapper sleeps, and a verdict that stays.
struct Fake {
    now: u64,
    load: Load,
    said: Vec<String>,
    slept: Duration,
}

impl Fake {
    fn new(load: Load) -> Self {
        Self {
            now: 1_000_000_000,
            load,
            said: Vec::new(),
            slept: Duration::ZERO,
        }
    }
}

impl Ports for Fake {
    fn load(&mut self) -> Load {
        self.load.clone()
    }
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn sleep(&mut self, how_long: Duration) {
        self.now += how_long.as_nanos() as u64;
        self.slept += how_long;
    }
    fn say(&mut self, line: &str) {
        self.said.push(line.to_string());
    }
}

fn policy() -> Policy {
    Policy {
        slots: 2,
        wait_max: Duration::from_secs(60),
        wait_hard: Duration::from_secs(600),
        poll: Duration::from_secs(2),
        announce: Duration::from_secs(30),
    }
}

fn mine(now: u64) -> LeaseRecord {
    LeaseRecord {
        pid: i32::try_from(std::process::id()).unwrap(),
        start_us: 1,
        session_key: "agent:test".into(),
        priority: Priority::Observed,
        terminal_session: None,
        run_id: None,
        cwd: "/work/repo".into(),
        label: "cargo build".into(),
        enqueued_mono_ns: now,
        granted_mono_ns: None,
        tier_at_grant: None,
        verdict_unavailable_reason: None,
        overflow: false,
    }
}

fn dir() -> (tempfile::TempDir, Dir) {
    let temp = tempfile::tempdir().unwrap();
    let dir = Dir::open(&temp.path().join("leases")).unwrap();
    (temp, dir)
}

#[test]
fn it_runs_as_cargo_or_go_or_as_the_lease_subcommand_and_as_nothing_else() {
    assert_eq!(
        invocation(&os(&["cargo", "build", "--release"])),
        Some(("cargo".into(), os(&["build", "--release"])))
    );
    assert_eq!(
        invocation(&os(&["/x/lease-bin/go", "test", "./..."])),
        Some(("go".into(), os(&["test", "./..."])))
    );
    assert_eq!(
        invocation(&os(&["waylode-hook", "lease", "--", "cargo", "test"])),
        Some(("cargo".into(), os(&["test"])))
    );
    assert_eq!(
        invocation(&os(&[
            "waylode-hook",
            "lease",
            "/Users/x/.cargo/bin/cargo",
            "check"
        ])),
        Some(("cargo".into(), os(&["check"]))),
        "a program by path is named by its last segment"
    );
    for not_a_wrapper in [
        os(&["waylode-hook"]),
        os(&["waylode-hook", "command-gate"]),
        os(&["waylode-hook", "lease"]),
        os(&["waylode-hook", "lease", "--"]),
        os(&["waylode-hook", "--version"]),
        os(&[]),
    ] {
        assert_eq!(invocation(&not_a_wrapper), None, "{not_a_wrapper:?}");
    }
}

#[test]
fn the_real_program_is_found_past_the_wrappers_own_link_and_never_the_wrapper() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let (lease_bin, real_bin, other_bin) = (
        root.join("lease-bin"),
        root.join("real"),
        root.join("other"),
    );
    for d in [&lease_bin, &real_bin, &other_bin] {
        std::fs::create_dir(d).unwrap();
    }
    let hook = root.join("waylode-hook");
    std::fs::write(&hook, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&hook, lease_bin.join("cargo")).unwrap();
    // A second link to the wrapper elsewhere on PATH, which is not in the
    // skip list: found, recognised as the wrapper, passed over.
    symlink(&hook, other_bin.join("cargo")).unwrap();
    let real = real_bin.join("cargo");
    std::fs::write(&real, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A file that is not executable is not a program.
    let plain = other_bin.join("go");
    std::fs::write(&plain, "x").unwrap();

    let path = std::env::join_paths([&lease_bin, &other_bin, &real_bin]).unwrap();
    let found = resolve_program("cargo", &path, std::slice::from_ref(&lease_bin), &hook);
    assert_eq!(found, Some(real.clone()));
    // Without the skip list the wrapper's own link is still never chosen.
    assert_eq!(resolve_program("cargo", &path, &[], &hook), Some(real));
    assert_eq!(resolve_program("go", &path, &[], &hook), None);
    assert_eq!(resolve_program("cargo", OsStr::new(""), &[], &hook), None);
}

#[test]
fn the_build_starts_with_its_slot_held_marked_and_its_jobs_split() {
    let base = vec![
        (OsString::from("PATH"), OsString::from("/bin")),
        (OsString::from("CARGO_INCREMENTAL"), OsString::from("1")),
        (OsString::from("CARGO_BUILD_JOBS"), OsString::from("3")),
    ];
    let env = exec_env(
        base.clone(),
        &[
            ("WAYLODE_LEASE_HELD", "2".into()),
            ("GITPULSE_LEASE_HELD", "2".into()),
            ("CARGO_INCREMENTAL", "0".into()),
        ],
        &[("CARGO_BUILD_JOBS", "8".into()), ("OTHER", "x".into())],
    );
    let get = |name: &str| {
        env.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    };
    assert_eq!(get("WAYLODE_LEASE_HELD").as_deref(), Some("2"));
    assert_eq!(get("GITPULSE_LEASE_HELD").as_deref(), Some("2"));
    assert_eq!(
        get("CARGO_INCREMENTAL").as_deref(),
        Some("0"),
        "set overrides"
    );
    assert_eq!(
        get("CARGO_BUILD_JOBS").as_deref(),
        Some("3"),
        "a default never overrides"
    );
    assert_eq!(get("OTHER").as_deref(), Some("x"));
    assert_eq!(
        env.iter().filter(|(k, _)| k == "CARGO_INCREMENTAL").count(),
        1
    );
    assert_eq!(jobs_for(18, 4), 4);
    assert_eq!(jobs_for(18, 1), 18);
    assert_eq!(jobs_for(4, 4), 2, "never below two");
    assert_eq!(jobs_for(8, 0), 8, "no division by zero");
}

const _: () = assert!(MAX_SLOTS >= 4);

#[test]
fn a_free_slot_is_granted_at_once_and_recorded_with_why_it_was_granted() {
    let (_temp, dir) = dir();
    let mut ports = Fake::new(verdict(Tier::Clear, true));
    let tpl = mine(ports.now);
    let Acquired::Granted {
        grant,
        waited,
        capacity,
    } = acquire(&dir, &tpl, &policy(), &mut ports).unwrap()
    else {
        panic!("a free slot is granted")
    };
    assert_eq!(grant.slot, 1);
    assert_eq!((waited, capacity.slots), (Duration::ZERO, 2));
    assert!(
        ports.said.is_empty(),
        "granted at once: nothing to announce"
    );
    assert_eq!(ports.slept, Duration::ZERO);
    let written: LeaseRecord =
        serde_json::from_slice(&std::fs::read(dir.root().join("slot-1.json")).unwrap()).unwrap();
    assert_eq!(written.tier_at_grant, Some(Tier::Clear));
    assert_eq!(written.granted_mono_ns, Some(ports.now));
    assert!(!written.overflow);
    // The ticket is gone: a granted build is not also waiting.
    assert_eq!(
        std::fs::read_dir(dir.root().join("queue")).unwrap().count(),
        0
    );
}

#[test]
fn no_verdict_still_grants_and_records_why_it_was_not_load_checked() {
    let (_temp, dir) = dir();
    let mut ports = Fake::new(Load::Unknown("no readable host-load snapshot".into()));
    let tpl = mine(ports.now);
    let Acquired::Granted { capacity, .. } = acquire(&dir, &tpl, &policy(), &mut ports).unwrap()
    else {
        panic!("an unreadable verdict is not a refusal")
    };
    assert_eq!(capacity.slots, 2);
    let written: LeaseRecord =
        serde_json::from_slice(&std::fs::read(dir.root().join("slot-1.json")).unwrap()).unwrap();
    assert_eq!(written.tier_at_grant, None);
    assert_eq!(
        written.verdict_unavailable_reason.as_deref(),
        Some("no readable host-load snapshot")
    );
}

#[test]
fn a_severe_verdict_keeps_a_build_waiting_until_the_hard_limit_and_builds_nothing() {
    let (_temp, dir) = dir();
    let mut ports = Fake::new(verdict(Tier::Severe, true));
    let tpl = mine(ports.now);
    let outcome = acquire(&dir, &tpl, &policy(), &mut ports).unwrap();
    let Acquired::GaveUp { waited } = outcome else {
        panic!("a refusing verdict gives up, it does not overflow: {outcome:?}")
    };
    assert!(waited >= Duration::from_secs(600), "{waited:?}");
    // It said where it was, more than once, and why no slot was free.
    assert!(ports.said.len() > 3, "{:?}", ports.said);
    assert!(
        ports.said[0].contains("1st of 1 in line"),
        "{}",
        ports.said[0]
    );
    assert!(ports.said[0].contains("severe"), "{}", ports.said[0]);
    // The wait was the hard limit and not the soft one: it never overflowed
    // at `wait_max` while the governor refused.
    assert!(waited > Duration::from_secs(60));
    assert_eq!(
        std::fs::read_dir(dir.root().join("queue")).unwrap().count(),
        0
    );
    assert!(!dir.root().join("slot-1.json").exists());
}

#[test]
fn an_elevated_verdict_halves_the_slots_a_build_may_take() {
    let (_temp, dir) = dir();
    let mut ports = Fake::new(verdict(Tier::Elevated, true));
    let tpl = mine(ports.now);
    let Acquired::Granted { capacity, .. } = acquire(&dir, &tpl, &policy(), &mut ports).unwrap()
    else {
        panic!("one slot of two still builds")
    };
    assert_eq!(capacity.slots, 1);
    assert!(capacity.note.unwrap().contains("halved"));
}

#[test]
fn the_waiting_line_names_the_place_the_holders_and_the_reason() {
    let capacity = crate::sysload::lease::capacity(4, &verdict(Tier::Elevated, true));
    let holder = |slot, pid| crate::sysload::lease::LeaseHolder {
        slot,
        pid,
        record: (pid != 7).then(|| LeaseRecord {
            granted_mono_ns: Some(1_000_000_000),
            ..mine(1_000_000_000)
        }),
    };
    let line = waiting_line(
        1,
        3,
        &[holder(1, 10), holder(2, 7)],
        None,
        &capacity,
        721_000_000_000,
    );
    assert!(line.contains("2nd of 3 in line"), "{line}");
    assert!(line.contains("2 of 2 slots held"), "{line}");
    assert!(line.contains("cargo build in repo (pid 10, 12m)"), "{line}");
    assert!(
        line.contains("pid 7, unknown"),
        "a lock with no record is named as such: {line}"
    );
    assert!(line.contains("halved from 4"), "{line}");
    for (n, word) in [
        (1, "1st"),
        (2, "2nd"),
        (3, "3rd"),
        (4, "4th"),
        (11, "11th"),
        (12, "12th"),
        (21, "21st"),
        (112, "112th"),
    ] {
        assert_eq!(ordinal(n), word);
    }
}

#[test]
fn a_build_is_labelled_by_its_program_and_verb_and_nothing_it_could_inject() {
    assert_eq!(
        label_of("cargo", &os(&["+nightly", "--locked", "test", "-p", "x"])),
        "cargo test"
    );
    assert_eq!(label_of("go", &os(&["build", "./..."])), "go build");
    assert_eq!(label_of("cargo", &os(&[])), "cargo");
    assert_eq!(label_of("cargo", &os(&["te\nst;rm"])), "cargo te?st?rm");
}

#[test]
fn session_brief_writes_lease_path_to_claude_env_file() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let hook = temp.path().join("waylode-hook");
    crate::test_support::fake_lease_hook(&hook);
    let env_file = temp.path().join("env");
    std::fs::write(&env_file, "export KEEP=1\n").unwrap();

    // No links yet: nothing is written, and the brief says it is not gating.
    let route = route_session("sess-1", Some(env_file.as_os_str()), Some(&config), false);
    let Route::Skipped(why) = &route else {
        panic!("{route:?}")
    };
    assert!(why.contains("links"), "{why}");
    assert!(route.describe().contains("NOT gating"));
    assert_eq!(
        std::fs::read_to_string(&env_file).unwrap(),
        "export KEEP=1\n"
    );
    assert!(!session_has_path(&config, "sess-1"));

    lease::ensure_links(&config, &hook).unwrap();
    let route = route_session("sess-1", Some(env_file.as_os_str()), Some(&config), false);
    assert_eq!(route, Route::EnvFile);
    let written = std::fs::read_to_string(&env_file).unwrap();
    assert!(
        written.starts_with("export KEEP=1\n"),
        "appended, never replaced: {written}"
    );
    assert!(
        written.ends_with(&format!(
            "export PATH=\"{}:$PATH\"\n",
            lease::bin_dir(&config).display()
        )),
        "{written}"
    );
    assert!(session_has_path(&config, "sess-1"));
    assert!(!session_has_path(&config, "sess-2"), "per session");
    assert!(
        !session_has_path(&config, "../escape"),
        "only a plain token names a session"
    );

    // A host with no env file, and a session GitPulse launched.
    let none = route_session("sess-3", None, Some(&config), false);
    assert!(
        matches!(&none, Route::Skipped(w) if w.contains("CLAUDE_ENV_FILE")),
        "{none:?}"
    );
    assert!(!session_has_path(&config, "sess-3"));
    // A launched session with no env file is NOT verified as gated without the
    // shell shim: a shell startup file can put another cargo ahead of the lease
    // folder, and only the env file line or the shim puts it back.
    let launched_alone = route_session_with_shim("sess-4", None, Some(&config), true, false);
    assert!(
        matches!(&launched_alone, Route::Skipped(w) if w.contains("cannot be verified")),
        "{launched_alone:?}"
    );
    assert!(!session_has_path(&config, "sess-4"));

    // With the unified waylode-lease-env shell shim active, non-Claude CLIs
    // (Codex, Cursor, Antigravity, Gemini CLI) are verified as gated without
    // CLAUDE_ENV_FILE.
    for sess in [
        "sess-codex",
        "sess-cursor",
        "sess-antigravity",
        "sess-gemini",
    ] {
        let shimmed = route_session_with_shim(sess, None, Some(&config), true, true);
        assert_eq!(shimmed, Route::Shim, "{sess} must be verified via shim");
        assert!(
            shimmed.describe().contains("waylode-lease-env"),
            "{}",
            shimmed.describe()
        );
        assert!(
            session_has_path(&config, sess),
            "{sess} path record must be written"
        );
    }
    // A folder that cannot be quoted safely is refused, not escaped.
    let hostile = temp.path().join("we\"ird$dir");
    lease::ensure_links(&hostile, &hook).unwrap();
    let route = route_session("sess-5", Some(env_file.as_os_str()), Some(&hostile), false);
    assert!(
        matches!(&route, Route::Skipped(w) if w.contains("quoted")),
        "{route:?}"
    );
}

fn routed(temp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
    let config = temp.path().join("config");
    let hook = temp.path().join("waylode-hook");
    crate::test_support::fake_lease_hook(&hook);
    lease::ensure_links(&config, &hook).unwrap();
    (config, temp.path().join("env"))
}

#[test]
fn a_launched_session_also_gets_the_path_line_and_is_gated_only_once_that_is_recorded() {
    let temp = tempfile::tempdir().unwrap();
    let (config, env_file) = routed(&temp);
    let route = route_session("sess-l", Some(env_file.as_os_str()), Some(&config), true);
    assert_eq!(route, Route::Launched);
    let written = std::fs::read_to_string(&env_file).unwrap();
    assert_eq!(
        written,
        format!(
            "export PATH=\"{}:$PATH\"\n",
            lease::bin_dir(&config).display()
        ),
        "a launched session needs the line too: a shell startup file re-prepends another cargo"
    );
    assert!(session_has_path(&config, "sess-l"));
}

#[test]
fn the_env_file_line_is_written_once_however_often_the_session_starts() {
    let temp = tempfile::tempdir().unwrap();
    let (config, env_file) = routed(&temp);
    // No trailing newline on what was there: the line must not be glued on.
    std::fs::write(&env_file, "export KEEP=1").unwrap();
    for _ in 0..3 {
        assert_eq!(
            route_session("sess-i", Some(env_file.as_os_str()), Some(&config), false),
            Route::EnvFile
        );
    }
    let written = std::fs::read_to_string(&env_file).unwrap();
    let line = format!(
        "export PATH=\"{}:$PATH\"",
        lease::bin_dir(&config).display()
    );
    assert_eq!(written, format!("export KEEP=1\n{line}\n"));
}

#[test]
fn a_launched_session_with_an_unusable_id_writes_and_records_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let (config, env_file) = routed(&temp);
    let route = route_session("../escape", Some(env_file.as_os_str()), Some(&config), true);
    assert!(
        matches!(&route, Route::Skipped(w) if w.contains("usable id")),
        "{route:?}"
    );
    assert!(
        !env_file.exists(),
        "nothing is written for a session that cannot be recorded"
    );
}

#[test]
fn a_dangling_link_is_not_a_link() {
    let temp = tempfile::tempdir().unwrap();
    let (config, env_file) = routed(&temp);
    let bin = lease::bin_dir(&config);
    assert_eq!(lease::links_problem(&bin, None), None);
    std::fs::remove_file(temp.path().join("waylode-hook")).unwrap();
    // The links are still there, and point at nothing.
    assert!(bin.join("cargo").symlink_metadata().is_ok());
    let problem = lease::links_problem(&bin, None).unwrap();
    assert!(problem.contains("does not exist"), "{problem}");
    let route = route_session("sess-d", Some(env_file.as_os_str()), Some(&config), false);
    assert!(
        matches!(&route, Route::Skipped(w) if w.contains("do not work")),
        "{route:?}"
    );
    assert!(
        lease::launch_env(Some(&config), None, true)
            .iter()
            .all(|(_, value)| value.is_none()),
        "a dangling link adds nothing to a launched PATH"
    );
}

#[test]
fn links_that_point_at_another_binary_are_not_this_gitpulses() {
    let temp = tempfile::tempdir().unwrap();
    let (config, _) = routed(&temp);
    let other = temp.path().join("other-hook");
    std::fs::write(&other, "y").unwrap();
    let bin = lease::bin_dir(&config);
    assert_eq!(
        lease::links_problem(&bin, Some(&temp.path().join("waylode-hook"))),
        None
    );
    let problem = lease::links_problem(&bin, Some(&other)).unwrap();
    assert!(problem.contains("not at this Waylode"), "{problem}");
}

#[test]
fn the_miss_count_says_when_it_read_only_part_of_the_directory() {
    let temp = tempfile::tempdir().unwrap();
    for n in 0..5 {
        std::fs::write(temp.path().join(format!("{MISS_PREFIX}{n}")), b"").unwrap();
    }
    assert_eq!(misses_in(temp.path(), 100).unwrap(), (5, false));
    let (count, truncated) = misses_in(temp.path(), 3).unwrap();
    assert!(truncated, "five entries, three read");
    assert!(count <= 3);
    assert_eq!(
        misses_in(&temp.path().join("absent"), 3).unwrap(),
        (0, false)
    );
}

#[test]
fn a_slot_file_that_cannot_be_read_is_passed_over_and_counts_as_held() {
    let (temp, dir) = dir();
    // Slot 1 is a symlink: refused by the private-record open, so unreadable.
    let target = temp.path().join("elsewhere");
    std::fs::write(&target, b"").unwrap();
    symlink(&target, dir.root().join("slot-1")).unwrap();
    let board = dir.board(&crate::sysload::lease::Own::default());
    assert_eq!(board.unreadable_slots, vec![1]);
    assert_eq!(board.occupied(), 1);
    assert_eq!(
        Dir::lowest_free(&board, &crate::sysload::lease::Own::default()),
        Some(2)
    );

    let mut ports = Fake::new(verdict(Tier::Clear, true));
    let acquired = acquire(&dir, &mine(ports.now), &policy(), &mut ports)
        .expect("one bad slot file must not abort the wait");
    let Acquired::Granted { grant, .. } = acquired else {
        panic!("{acquired:?}")
    };
    assert_eq!(grant.slot, 2);
}

#[test]
fn an_unreadable_slot_uses_up_a_slot_of_the_capacity() {
    let (temp, dir) = dir();
    let target = temp.path().join("elsewhere");
    std::fs::write(&target, b"").unwrap();
    symlink(&target, dir.root().join("slot-1")).unwrap();
    let mut one = policy();
    one.slots = 1;
    one.wait_max = Duration::from_secs(4);
    let mut ports = Fake::new(verdict(Tier::Clear, true));
    // One slot, and the only readable-or-not file is unreadable: it may be
    // held, so the build waits and then overflows rather than taking slot 2.
    let acquired = acquire(&dir, &mine(ports.now), &one, &mut ports).unwrap();
    let Acquired::Overflow { waited, .. } = acquired else {
        panic!("{acquired:?}")
    };
    assert!(waited >= Duration::from_secs(4));
}

#[test]
fn steward_critical_slowdown_gates_builds_even_when_leases_off_or_verdict_admits() {
    // 1. Wrapper entry decision: `LeaseMode::Off` still enters the queue when
    //    `steward_active` is true, while nested and `MAC_HEAVY_LABEL` stay exempt.
    assert!(!should_enter_wrapper(
        false,
        false,
        true,
        LeaseMode::Off,
        false
    ));
    assert!(should_enter_wrapper(
        false,
        false,
        true,
        LeaseMode::Off,
        true
    ));
    assert!(!should_enter_wrapper(
        true,
        false,
        true,
        LeaseMode::Off,
        true
    ));
    assert!(!should_enter_wrapper(
        false,
        true,
        true,
        LeaseMode::Off,
        true
    ));
    assert!(!should_enter_wrapper(
        false,
        false,
        false,
        LeaseMode::On,
        true
    ));

    // 2. Even when `load` is `Tier::Clear` (`admit: true`) or `Load::Unknown` (for
    //    instance `host_load.govern_launches == false`), an active steward critical
    //    slowdown holds slots at 0 (`refuses = true`), blocks overflow past `wait_max`,
    //    and grants immediately once critical slowdown clears.
    struct StewardFake {
        inner: Fake,
        steward_until_ns: Option<u64>,
    }
    impl Ports for StewardFake {
        fn load(&mut self) -> Load {
            self.inner.load()
        }
        fn steward_refusal(&mut self) -> Option<String> {
            self.steward_until_ns
                .filter(|until| self.inner.now < *until)
                .map(|_| {
                    "Manvi system steward critical slowdown is active (severe load: swap)".into()
                })
        }
        fn now_ns(&self) -> u64 {
            self.inner.now_ns()
        }
        fn sleep(&mut self, how_long: Duration) {
            // The inner fake's clock, advanced the same way: no real wait.
            self.inner.now += how_long.as_nanos() as u64;
            self.inner.slept += how_long;
        }
        fn say(&mut self, line: &str) {
            self.inner.say(line);
        }
    }

    let (_temp, dir) = dir();
    let mut pol = policy();
    pol.wait_max = Duration::from_secs(10);
    pol.wait_hard = Duration::from_secs(60);

    // Steward stays active past `wait_max` (10s) and clears at 20s -> does NOT overflow
    // at 10s, then grants a slot at >= 20s!
    let start_ns = 1_000_000_000;
    let mut ports = StewardFake {
        inner: Fake::new(verdict(Tier::Clear, true)),
        steward_until_ns: Some(start_ns + Duration::from_secs(20).as_nanos() as u64),
    };
    let acquired = acquire(&dir, &mine(start_ns), &pol, &mut ports).unwrap();
    let Acquired::Granted { grant, waited, .. } = acquired else {
        panic!("expected Granted after steward slowdown cleared, got {acquired:?}");
    };
    assert!(
        waited >= Duration::from_secs(20),
        "must wait until steward slowdown clears rather than overflowing at 10s: {waited:?}"
    );
    assert!(ports
        .inner
        .said
        .iter()
        .any(|line| line.contains("Manvi system steward critical slowdown is active")));
    drop(grant);

    // Steward stays active past `wait_hard` (60s) even with `Load::Unknown` -> `GaveUp`!
    let mut hard_ports = StewardFake {
        inner: Fake::new(Load::Unknown("govern_launches switched off".into())),
        steward_until_ns: Some(u64::MAX),
    };
    let gave_up = acquire(&dir, &mine(hard_ports.now_ns()), &pol, &mut hard_ports).unwrap();
    assert!(
        matches!(gave_up, Acquired::GaveUp { waited } if waited >= Duration::from_secs(60)),
        "expected GaveUp at wait_hard under persistent steward critical slowdown, got {gave_up:?}"
    );

    // Terminal PATH injection predicate: non-hook agents (Codex/CLI) must still receive
    // `lease-bin` on PATH when `LeaseMode::Off` and steward `slow_critical` is enabled,
    // so an active steward slowdown mid-session is never bypassed.
    assert!(!should_inject_lease_bin(LeaseMode::Off, false));
    assert!(should_inject_lease_bin(LeaseMode::Off, true));
    assert!(should_inject_lease_bin(LeaseMode::On, false));
}

#[test]
fn a_lease_names_the_session_above_it_by_the_one_ancestor_walk_never_a_recycled_pid_or_init() {
    let links = |at: i32| match at {
        20 => Some((10, 300)),
        10 => Some((1, 100)),
        70 => Some((2, 900)),
        _ => None,
    };
    let sessions = [(10, 100), (70, 900)];
    // 30 -> 20 (a shell) -> 10 (a session): the walk goes through the shell.
    assert_eq!(
        agent_ancestor_among(30, (20, 400), &links, &sessions),
        Some((10, 100))
    );
    // 31's parent is session 70, which started after 31 did: the kernel gave 31's real parent's
    // pid to a newer process, so it is not 31's session.
    assert_eq!(agent_ancestor_among(31, (70, 200), &links, &sessions), None);
    // Init is never a session, whatever the table says.
    assert_eq!(agent_ancestor_among(32, (1, 500), &links, &[(1, 10)]), None);
}

#[test]
fn jobs_follow_the_capacity_in_force_not_the_configured_slots() {
    // Configured 2 slots, 18 CPUs: an elevated verdict halves the capacity to
    // 1, so the one build that runs may use all 18, not the 9 the configured
    // count would give.
    let (_temp, dir) = self::dir();
    let mut ports = Fake::new(verdict(Tier::Elevated, true));
    let acquired = acquire(&dir, &mine(ports.now), &policy(), &mut ports).unwrap();
    assert!(matches!(acquired, Acquired::Granted { .. }));
    assert_eq!(slots_in_force(Some(&acquired), 2), 1);
    assert_eq!(jobs_for(18, slots_in_force(Some(&acquired), 2)), 18);
    assert_eq!(
        jobs_for(18, 2),
        9,
        "the configured count gives the old, smaller answer"
    );

    // A clear host keeps the configured count.
    let (_temp_clear, dir_clear) = self::dir();
    let mut ports = Fake::new(verdict(Tier::Clear, true));
    let acquired = acquire(&dir_clear, &mine(ports.now), &policy(), &mut ports).unwrap();
    assert_eq!(slots_in_force(Some(&acquired), 2), 2);
    // No capacity read (queue unused): the configured count stands.
    assert_eq!(slots_in_force(None, 3), 3);
}

#[test]
fn an_overflow_start_uses_the_capacity_it_started_under() {
    let (temp, dir) = dir();
    let target = temp.path().join("elsewhere");
    std::fs::write(&target, b"").unwrap();
    symlink(&target, dir.root().join("slot-1")).unwrap();
    let mut one = policy();
    one.slots = 2;
    one.wait_max = Duration::from_secs(4);
    let mut ports = Fake::new(verdict(Tier::Elevated, true));
    // Capacity 1 (halved from 2) and the only slot file is unreadable.
    let acquired = acquire(&dir, &mine(ports.now), &one, &mut ports).unwrap();
    let Acquired::Overflow { capacity, .. } = &acquired else {
        panic!("{acquired:?}")
    };
    assert_eq!(capacity.slots, 1);
    assert_eq!(slots_in_force(Some(&acquired), 2), 1);
}

#[test]
fn the_waiting_line_explains_more_held_than_the_capacity() {
    let capacity = crate::sysload::lease::capacity(2, &verdict(Tier::Elevated, true));
    assert_eq!(capacity.slots, 1);
    let holder = |slot, pid, overflow| crate::sysload::lease::LeaseHolder {
        slot,
        pid,
        record: Some(LeaseRecord {
            granted_mono_ns: Some(1_000_000_000),
            overflow,
            ..mine(1_000_000_000)
        }),
    };
    let line = waiting_line(
        0,
        1,
        &[holder(1, 10, false), holder(2, 11, false)],
        None,
        &capacity,
        2_000_000_000,
    );
    assert!(line.contains("2 of 1 slots held"), "{line}");
    assert!(line.contains("capacity is 1 now"), "{line}");
    assert!(line.contains("granted before it was lowered"), "{line}");
    assert!(!line.contains("overflow"), "{line}");

    let line = waiting_line(
        0,
        1,
        &[holder(1, 10, false), holder(2, 11, true)],
        None,
        &capacity,
        2_000_000_000,
    );
    assert!(
        line.contains("an overflow build is running without a slot"),
        "{line}"
    );

    let line = waiting_line(
        0,
        1,
        &[holder(1, 10, false)],
        None,
        &capacity,
        2_000_000_000,
    );
    assert!(
        !line.contains("more held"),
        "no note when within capacity: {line}"
    );
}

#[test]
fn only_an_absolute_target_inside_repository_scratch_gets_an_owner_marker() {
    let inside = "/repo/.gitpulse/scratch/target-x";
    assert_eq!(
        scratch_target(OsStr::new(inside)),
        Some(PathBuf::from(inside))
    );
    for not in [
        "relative/.gitpulse/scratch/target-x",
        "/repo/.gitpulse/scratch",
        "/repo/target",
        "/repo/.gitpulse/scratch/../../target",
        "/repo/.gitpulse/worktrees/w/target",
    ] {
        assert_eq!(scratch_target(OsStr::new(not)), None, "{not}");
    }
}

#[test]
fn a_cargo_build_in_another_worktree_rewrites_the_scratch_owner_marker() {
    use crate::storage::hygiene::agent::{OwnerMarker, OWNER_MARKER};
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("repo/.gitpulse/scratch/target-x");
    let worktree_a = temp.path().join("worktree-a");
    let worktree_b = temp.path().join("worktree-b");
    std::fs::create_dir_all(&worktree_a).unwrap();
    std::fs::create_dir_all(&worktree_b).unwrap();
    let read = |target: &Path| -> OwnerMarker {
        serde_json::from_slice(&std::fs::read(target.join(OWNER_MARKER)).unwrap()).unwrap()
    };

    record_scratch_owner(&target, &worktree_a.to_string_lossy(), "s-a");
    assert!(read(&target).worktree.ends_with("worktree-a"));
    // The same worktree again leaves the marker as it was.
    record_scratch_owner(&target, &worktree_a.to_string_lossy(), "s-a2");
    assert_eq!(read(&target).session_id.as_deref(), Some("s-a"));
    // A later worktree reusing the label owns it now.
    record_scratch_owner(&target, &worktree_b.to_string_lossy(), "s-b");
    let now = read(&target);
    assert!(now.worktree.ends_with("worktree-b"), "{now:?}");
    assert_eq!(now.session_id.as_deref(), Some("s-b"));
}

/// A record lock is invisible to its own process, so a slot another build
/// holds is held by another process: the lease tests' holder, run again.
struct OtherBuild {
    child: std::process::Child,
}

impl OtherBuild {
    fn holding(root: &Path, what: &str) -> Self {
        use crate::procguard::LockedSpawn;
        use std::io::BufRead;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sysload::lease::tests::disk::hold_a_slot_or_a_ticket_process",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .env(
                "GITPULSE_LEASE_TEST_HOLD",
                format!("{}|{what}", root.display()),
            )
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn_locked()
            .unwrap();
        let mut lines = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        loop {
            line.clear();
            assert!(
                lines.read_line(&mut line).unwrap() > 0,
                "the holder exited early"
            );
            if line.trim() == "held" {
                break;
            }
        }
        Self { child }
    }
}

impl Drop for OtherBuild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn one_slot_policy() -> Policy {
    let mut one = policy();
    one.slots = 1;
    one.wait_max = Duration::from_secs(4);
    one.wait_hard = Duration::from_secs(30);
    one
}

#[test]
fn after_the_wait_a_build_takes_the_single_overflow_slot_and_never_a_normal_one() {
    let (_temp, dir) = dir();
    let _busy = OtherBuild::holding(dir.root(), "1");
    let mut ports = Fake::new(verdict(Tier::Clear, true));
    let acquired = acquire(&dir, &mine(ports.now), &one_slot_policy(), &mut ports).unwrap();
    let Acquired::Overflow { grant, waited, .. } = acquired else {
        panic!("{acquired:?}")
    };
    assert!(waited >= Duration::from_secs(4));
    let grant = grant.expect("the overflow slot was free");
    assert!(grant.record.overflow);
    assert!(dir.root().join("overflow-1").exists());
    assert!(dir.root().join("overflow-1.json").exists());
    assert!(
        !dir.root().join("slot-2.json").exists() && !dir.root().join("slot-2").exists(),
        "an overflow is not a second normal slot"
    );
    // It does not count against the capacity either.
    assert_eq!(
        dir.board(&crate::sysload::lease::Own::default()).occupied(),
        1
    );
}

#[test]
fn a_second_overflow_keeps_waiting_and_gives_up_at_the_hard_limit() {
    let (_temp, dir) = dir();
    let _busy = OtherBuild::holding(dir.root(), "1");
    let _overflowing = OtherBuild::holding(dir.root(), "overflow");
    let mut ports = Fake::new(verdict(Tier::Clear, true));
    let acquired = acquire(&dir, &mine(ports.now), &one_slot_policy(), &mut ports).unwrap();
    let Acquired::GaveUp { waited } = acquired else {
        panic!("a held overflow slot means waiting, not a third way to start: {acquired:?}")
    };
    assert!(waited >= Duration::from_secs(30), "{waited:?}");
    assert!(!dir.root().join("slot-2.json").exists());
}

#[test]
fn a_refusing_verdict_takes_no_overflow_slot_either() {
    let (_temp, dir) = dir();
    let mut ports = Fake::new(verdict(Tier::Severe, true));
    let acquired = acquire(&dir, &mine(ports.now), &one_slot_policy(), &mut ports).unwrap();
    assert!(matches!(acquired, Acquired::GaveUp { .. }), "{acquired:?}");
    assert!(!dir.root().join("overflow-1.json").exists());
}

#[test]
fn an_overflow_build_runs_with_one_job_even_over_a_preset_value() {
    let preset = vec![
        (OsString::from("CARGO_BUILD_JOBS"), OsString::from("8")),
        (OsString::from("GOMAXPROCS"), OsString::from("1")),
        (
            OsString::from("CMAKE_BUILD_PARALLEL_LEVEL"),
            OsString::from("6"),
        ),
        (OsString::from("OTHER"), OsString::from("x")),
    ];
    let (set, note) = overflow_env(&preset);
    assert_eq!(
        set,
        vec![
            ("CARGO_BUILD_JOBS", "1".to_string()),
            ("GOMAXPROCS", "1".to_string()),
            ("CMAKE_BUILD_PARALLEL_LEVEL", "1".to_string())
        ]
    );
    let note = note.expect("overriding a preset value is said");
    assert!(note.contains("CARGO_BUILD_JOBS=8"), "{note}");
    assert!(note.contains("CMAKE_BUILD_PARALLEL_LEVEL=6"), "{note}");
    assert!(
        !note.contains("GOMAXPROCS"),
        "already 1, nothing overridden: {note}"
    );
    let env = exec_env(
        preset,
        &set,
        &[
            ("CARGO_BUILD_JOBS", "16".into()),
            ("CMAKE_BUILD_PARALLEL_LEVEL", "16".into()),
        ],
    );
    let get = |k: &str| {
        env.iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.to_string_lossy().into_owned())
    };
    assert_eq!(get("CARGO_BUILD_JOBS").as_deref(), Some("1"));
    assert_eq!(get("GOMAXPROCS").as_deref(), Some("1"));
    assert_eq!(get("CMAKE_BUILD_PARALLEL_LEVEL").as_deref(), Some("1"));
    assert_eq!(get("OTHER").as_deref(), Some("x"));

    let (_, quiet) = overflow_env(&[]);
    assert_eq!(quiet, None);
}

#[test]
fn an_overflow_holder_shows_on_the_board_apart_from_the_capacity_and_in_the_waiting_line() {
    let (_temp, dir) = dir();
    let _overflowing = OtherBuild::holding(dir.root(), "overflow");
    let board = dir.board(&crate::sysload::lease::Own::default());
    let overflow = board
        .overflow
        .as_ref()
        .expect("the overflow holder is on the board");
    assert_eq!(overflow.slot, 0, "it is not one of the numbered slots");
    assert!(board.holders.is_empty());
    assert_eq!(
        board.occupied(),
        0,
        "it does not count against the capacity"
    );

    let capacity = crate::sysload::lease::capacity(1, &verdict(Tier::Clear, true));
    let line = waiting_line(
        0,
        1,
        &board.holders,
        board.overflow.as_ref(),
        &capacity,
        2_000_000_000,
    );
    assert!(line.contains("0 of 1 slots held"), "{line}");
    assert!(line.contains("an overflow build"), "{line}");
    assert!(line.contains("beyond the capacity"), "{line}");
    assert!(line.contains(&format!("pid {}", overflow.pid)), "{line}");
}

#[test]
fn health_status_carries_the_overflow_holder_beside_the_holders() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let dir = Dir::open(&crate::sysload::lease::lease_dir(&config)).unwrap();
    let _overflowing = OtherBuild::holding(dir.root(), "overflow");
    let status = crate::sysload::lease::status(
        Some(&config),
        &crate::tool_config::HostLoadLeases::default(),
        &verdict(Tier::Clear, true),
        Ok((0, false)),
        false,
    );
    assert!(status.holders.is_empty());
    assert!(status.overflow.is_some(), "{:?}", status.error);
}

#[test]
fn an_overflow_build_drops_a_jobs_flag_that_would_beat_its_environment() {
    let words = |w: &[&str]| os(w);
    let strip = |w: &[&str]| {
        let (kept, dropped) = strip_jobs_flags(&words(w));
        (kept, dropped)
    };
    assert_eq!(
        strip(&["build", "-j", "8", "--release"]),
        (words(&["build", "--release"]), vec!["-j 8".to_string()])
    );
    assert_eq!(
        strip(&["test", "-j4", "--lib"]),
        (words(&["test", "--lib"]), vec!["-j4".to_string()])
    );
    assert_eq!(
        strip(&["build", "--jobs", "3"]),
        (words(&["build"]), vec!["--jobs 3".to_string()])
    );
    assert_eq!(
        strip(&["build", "--jobs=3"]),
        (words(&["build"]), vec!["--jobs=3".to_string()])
    );
    assert_eq!(
        strip(&["build", "-j"]),
        (words(&["build"]), vec!["-j".to_string()])
    );
    // What follows `--` belongs to the program under test.
    assert_eq!(
        strip(&["test", "--", "-j", "2"]),
        (words(&["test", "--", "-j", "2"]), Vec::new())
    );
    assert_eq!(
        strip(&["build", "--release"]),
        (words(&["build", "--release"]), Vec::new())
    );
}

#[test]
fn a_give_up_time_shorter_than_the_wait_is_raised_to_it() {
    let (_temp, dir) = dir();
    let mut ports = Fake::new(verdict(Tier::Severe, true));
    let mut skewed = policy();
    skewed.wait_max = Duration::from_secs(60);
    skewed.wait_hard = Duration::from_secs(10);
    let acquired = acquire(&dir, &mine(ports.now), &skewed, &mut ports).unwrap();
    let Acquired::GaveUp { waited } = acquired else {
        panic!("{acquired:?}")
    };
    assert!(
        waited >= Duration::from_secs(60),
        "a refused build waits at least the soft wait before giving up: {waited:?}"
    );
}
