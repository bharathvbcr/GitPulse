use super::*;
use crate::sysload::lease::{Load, Priority, MAX_SLOTS};
use crate::sysload::lease_broker::{
    acquire_via_ipc, query_status, start_with_ports, AcquirePolicy, BrokerAcquireOutcome,
    BrokerPorts, DEFAULT_HANDSHAKE_TIMEOUT, DEFAULT_STATUS_TIMEOUT,
};
use crate::sysload::{Binding, PublishedVerdict, Tier};
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

struct FakeBrokerPorts {
    load: Mutex<Load>,
    slots: Mutex<u32>,
    steward: Mutex<Option<String>>,
}

impl FakeBrokerPorts {
    fn new(load: Load, slots: u32) -> Arc<Self> {
        Arc::new(Self {
            load: Mutex::new(load),
            slots: Mutex::new(slots),
            steward: Mutex::new(None),
        })
    }
}

impl BrokerPorts for FakeBrokerPorts {
    fn load(&self) -> Load {
        self.load.lock().unwrap().clone()
    }

    fn configured_slots(&self) -> u32 {
        *self.slots.lock().unwrap()
    }

    fn steward_refusal(&self, _cwd: &str) -> Option<String> {
        self.steward.lock().unwrap().clone()
    }

    fn now_ns(&self) -> u64 {
        crate::sysload::Clock::now().mono_ns
    }
}

fn test_config() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::Builder::new()
        .prefix("lw")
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
        announce_ms: 80,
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

#[test]
fn it_runs_as_any_linked_tool_or_as_the_lease_subcommand_and_as_nothing_else() {
    assert_eq!(
        invocation(&os(&["cargo", "build", "--release"])),
        Some(("cargo".into(), os(&["build", "--release"])))
    );
    assert_eq!(
        invocation(&os(&["/x/lease-bin/go", "test", "./..."])),
        Some(("go".into(), os(&["test", "./..."])))
    );
    assert_eq!(
        invocation(&os(&["/x/lease-bin/npm.cmd", "run", "build"])),
        Some(("npm".into(), os(&["run", "build"])))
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
fn polyglot_is_leased_command_and_build_is_leased_share_one_classifier() {
    let leased = [
        ("cargo", &["build", "--release"][..]),
        ("/opt/homebrew/bin/cargo", &["+nightly", "test"][..]),
        ("cargo.exe", &["clippy"][..]),
        ("go", &["test", "./..."][..]),
        ("npm.cmd", &["run", "build"][..]),
        ("pnpm", &["typecheck"][..]),
        ("yarn", &["test"][..]),
        ("bun", &["build"][..]),
        ("make", &["all"][..]),
        ("cmake", &["--build", "build"][..]),
        ("ninja", &["-C", "out"][..]),
        ("xcodebuild", &["build"][..]),
    ];
    for (prog, args) in leased {
        assert!(
            is_leased_command(prog, &os(args)),
            "expected leased: {prog} {args:?}"
        );
        let mut argv = vec![prog.to_string()];
        argv.extend(args.iter().map(|s| (*s).to_string()));
        assert!(
            crate::hooks::build_is_leased(&argv),
            "build_is_leased must match is_leased_command for {argv:?}"
        );
    }

    let not_leased = [
        ("cargo", &["fmt", "--check"][..]),
        ("cargo", &["--version"][..]),
        ("cargo", &["run"][..]),
        ("go", &["version"][..]),
        ("npm", &["install"][..]),
        ("npm", &["--version"][..]),
        ("cmake", &["--version"][..]),
        ("git", &["status"][..]),
    ];
    for (prog, args) in not_leased {
        assert!(
            !is_leased_command(prog, &os(args)),
            "expected not leased: {prog} {args:?}"
        );
        let mut argv = vec![prog.to_string()];
        argv.extend(args.iter().map(|s| (*s).to_string()));
        assert!(
            !crate::hooks::build_is_leased(&argv),
            "build_is_leased must match is_leased_command for {argv:?}"
        );
    }
}

#[cfg(unix)]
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
    let (_dir, config) = test_config();
    let ports = FakeBrokerPorts::new(verdict(Tier::Clear, true), 2);
    let _broker = start_with_ports(&config, ports).unwrap();
    let mut said = Vec::new();
    let outcome = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(2, 5_000, 10_000),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |line| said.push(line.to_string()),
    )
    .unwrap();
    let BrokerAcquireOutcome::Granted(grant) = outcome else {
        panic!("a free slot is granted");
    };
    assert_eq!(
        (grant.slot, grant.overflow, grant.capacity.slots),
        (1, false, 2)
    );
    assert!(said.is_empty(), "granted at once: nothing to announce");

    let snap = query_status(&config, DEFAULT_STATUS_TIMEOUT).unwrap();
    assert_eq!(snap.holders.len(), 1);
    assert!(snap.waiters.is_empty());
    let rec = snap.holders[0].record.as_ref().unwrap();
    assert_eq!(rec.tier_at_grant, Some(Tier::Clear));
    assert!(rec.granted_mono_ns.is_some());
    assert!(!rec.overflow);
    drop(grant);
}

#[test]
fn no_verdict_still_grants_and_records_why_it_was_not_load_checked() {
    let (_dir, config) = test_config();
    let ports = FakeBrokerPorts::new(Load::Unknown("no readable host-load snapshot".into()), 2);
    let _broker = start_with_ports(&config, ports).unwrap();
    let outcome = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(2, 5_000, 10_000),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |_| {},
    )
    .unwrap();
    let BrokerAcquireOutcome::Granted(grant) = outcome else {
        panic!("an unreadable verdict is not a refusal");
    };
    assert_eq!(grant.capacity.slots, 2);
    let snap = query_status(&config, DEFAULT_STATUS_TIMEOUT).unwrap();
    let rec = snap.holders[0].record.as_ref().unwrap();
    assert_eq!(rec.tier_at_grant, None);
    assert_eq!(
        rec.verdict_unavailable_reason.as_deref(),
        Some("no readable host-load snapshot")
    );
    drop(grant);
}

#[test]
fn a_severe_verdict_keeps_a_build_waiting_until_the_hard_limit_and_builds_nothing() {
    let (_dir, config) = test_config();
    let ports = FakeBrokerPorts::new(verdict(Tier::Severe, true), 2);
    let _broker = start_with_ports(&config, ports).unwrap();
    let mut said = Vec::new();
    let outcome = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(2, 120, 350),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |line| said.push(line.to_string()),
    )
    .unwrap();
    let BrokerAcquireOutcome::GaveUp { waited } = outcome else {
        panic!("a refusing verdict gives up, it does not overflow");
    };
    assert!(waited >= Duration::from_millis(300), "{waited:?}");
    assert!(!said.is_empty(), "expected waiting announcement");
    assert!(said[0].contains("1st of 1 in line"), "{}", said[0]);
    assert!(said[0].contains("severe"), "{}", said[0]);

    let snap = query_status(&config, DEFAULT_STATUS_TIMEOUT).unwrap();
    assert!(snap.holders.is_empty());
    assert!(snap.overflow.is_none());
    assert!(snap.waiters.is_empty());
}

#[test]
fn an_elevated_verdict_halves_the_slots_a_build_may_take() {
    let (_dir, config) = test_config();
    let ports = FakeBrokerPorts::new(verdict(Tier::Elevated, true), 2);
    let _broker = start_with_ports(&config, ports).unwrap();
    let outcome = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(2, 5_000, 10_000),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |_| {},
    )
    .unwrap();
    let BrokerAcquireOutcome::Granted(grant) = &outcome else {
        panic!("one slot of two still builds");
    };
    assert_eq!(grant.capacity.slots, 1);
    assert!(grant.capacity.note.as_deref().unwrap().contains("halved"));
    assert_eq!(slots_in_force(Some(&grant.capacity), 2), 1);
    assert_eq!(jobs_for(18, slots_in_force(Some(&grant.capacity), 2)), 18);
    assert_eq!(slots_in_force(None, 3), 3);
}

#[test]
fn offline_broker_fails_open_within_200ms() {
    let (_dir, config) = test_config();
    let started = Instant::now();
    let err = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(2, 5_000, 10_000),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |_| {},
    )
    .err()
    .expect("offline broker must fail open");
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "offline broker fail-open took {:?}: {err}",
        started.elapsed()
    );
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

#[cfg(unix)]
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
    let launched_alone = route_session("sess-4", None, Some(&config), true);
    assert!(
        matches!(&launched_alone, Route::Skipped(w) if w.contains("cannot be verified")),
        "{launched_alone:?}"
    );
    assert!(!session_has_path(&config, "sess-4"));
    // A folder that cannot be quoted safely is refused, not escaped.
    let hostile = temp.path().join("we\"ird$dir");
    lease::ensure_links(&hostile, &hook).unwrap();
    let route = route_session("sess-5", Some(env_file.as_os_str()), Some(&hostile), false);
    assert!(
        matches!(&route, Route::Skipped(w) if w.contains("quoted")),
        "{route:?}"
    );
}

#[cfg(unix)]
fn routed(temp: &tempfile::TempDir) -> (PathBuf, PathBuf) {
    let config = temp.path().join("config");
    let hook = temp.path().join("waylode-hook");
    crate::test_support::fake_lease_hook(&hook);
    lease::ensure_links(&config, &hook).unwrap();
    (config, temp.path().join("env"))
}

#[cfg(unix)]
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

#[cfg(unix)]
#[test]
fn the_env_file_line_is_written_once_however_often_the_session_starts() {
    let temp = tempfile::tempdir().unwrap();
    let (config, env_file) = routed(&temp);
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

#[cfg(unix)]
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

#[cfg(unix)]
#[test]
fn a_dangling_link_is_not_a_link() {
    let temp = tempfile::tempdir().unwrap();
    let (config, env_file) = routed(&temp);
    let bin = lease::bin_dir(&config);
    assert_eq!(lease::links_problem(&bin, None), None);
    std::fs::remove_file(temp.path().join("waylode-hook")).unwrap();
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

#[cfg(unix)]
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
fn steward_critical_slowdown_gates_builds_even_when_leases_off_or_verdict_admits() {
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

    // Steward stays active past `wait_hard` even with `Load::Unknown` -> `GaveUp`.
    let (_dir, config) = test_config();
    let ports = FakeBrokerPorts::new(Load::Unknown("govern_launches switched off".into()), 2);
    *ports.steward.lock().unwrap() =
        Some("Manvi system steward critical slowdown is active (severe load: swap)".into());
    let _broker = start_with_ports(&config, ports).unwrap();
    let mut said = Vec::new();
    let gave_up = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(2, 100, 300),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |line| said.push(line.to_string()),
    )
    .unwrap();
    assert!(
        matches!(gave_up, BrokerAcquireOutcome::GaveUp { waited } if waited >= Duration::from_millis(250)),
        "expected GaveUp at wait_hard under persistent steward critical slowdown"
    );
    assert!(said
        .iter()
        .any(|line| line.contains("Manvi system steward critical slowdown is active")));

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
    assert_eq!(
        agent_ancestor_among(30, (20, 400), &links, &sessions),
        Some((10, 100))
    );
    assert_eq!(agent_ancestor_among(31, (70, 200), &links, &sessions), None);
    assert_eq!(agent_ancestor_among(32, (1, 500), &links, &[(1, 10)]), None);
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
    record_scratch_owner(&target, &worktree_a.to_string_lossy(), "s-a2");
    assert_eq!(read(&target).session_id.as_deref(), Some("s-a"));
    record_scratch_owner(&target, &worktree_b.to_string_lossy(), "s-b");
    let now = read(&target);
    assert!(now.worktree.ends_with("worktree-b"), "{now:?}");
    assert_eq!(now.session_id.as_deref(), Some("s-b"));
}

#[test]
fn after_the_wait_a_build_takes_the_single_overflow_slot_and_second_gives_up() {
    let (_dir, config) = test_config();
    let ports = FakeBrokerPorts::new(verdict(Tier::Clear, true), 1);
    let _broker = start_with_ports(&config, ports).unwrap();

    // First build holds slot 1.
    let BrokerAcquireOutcome::Granted(held1) = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(1, 200, 1_000),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |_| {},
    )
    .unwrap() else {
        panic!("expected slot 1");
    };
    assert_eq!((held1.slot, held1.overflow), (1, false));

    // Second build waits past wait_max (150 ms) and takes the single overflow slot.
    let BrokerAcquireOutcome::Granted(overflow_held) = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(1, 150, 1_000),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |_| {},
    )
    .unwrap() else {
        panic!("expected overflow grant");
    };
    assert_eq!((overflow_held.slot, overflow_held.overflow), (0, true));
    assert!(
        overflow_held.waited >= Duration::from_millis(120),
        "{:?}",
        overflow_held.waited
    );

    // Health status reports the overflow holder beside the normal holder.
    let status = crate::sysload::lease::status(
        Some(&config),
        &crate::tool_config::HostLoadLeases::default(),
        &verdict(Tier::Clear, true),
        Ok((0, false)),
        false,
    );
    assert_eq!(status.holders.len(), 1);
    let ov = status
        .overflow
        .as_ref()
        .expect("overflow reported in status");
    assert_eq!(ov.slot, 0);
    assert!(ov.record.as_ref().unwrap().overflow);

    // Third build cannot take a second overflow and gives up at wait_hard.
    let third = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(1, 100, 280),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |_| {},
    )
    .unwrap();
    assert!(matches!(third, BrokerAcquireOutcome::GaveUp { .. }));
    drop(overflow_held);
    drop(held1);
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
    let (_dir, config) = test_config();
    let ports = FakeBrokerPorts::new(verdict(Tier::Severe, true), 2);
    let _broker = start_with_ports(&config, ports).unwrap();
    // wait_hard_ms (50) < wait_max_ms (250): must wait at least wait_max_ms.
    let outcome = acquire_via_ipc(
        &config,
        &mine(crate::sysload::Clock::now().mono_ns),
        &policy(2, 250, 50),
        DEFAULT_HANDSHAKE_TIMEOUT,
        |_| {},
    )
    .unwrap();
    let BrokerAcquireOutcome::GaveUp { waited } = outcome else {
        panic!("expected GaveUp");
    };
    assert!(
        waited >= Duration::from_millis(200),
        "a refused build waits at least the soft wait before giving up: {waited:?}"
    );
}
