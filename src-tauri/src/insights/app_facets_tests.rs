use super::super::collision_memo::TTL as MEMO_TTL;
use super::*;
use crate::engine::process::spawn_log::spawns_in;
use crate::test_support::{git_in, git_repo};

/// A repository with one commit and `count` linked worktrees, each dirty in a
/// file of its own, and with `seed.txt` dirty in each too when `contended`.
/// Paths are canonical, which is what the spawn log keys on.
struct Farm {
    _repo: tempfile::TempDir,
    _linked: tempfile::TempDir,
    repo: String,
    dirs: Vec<std::path::PathBuf>,
}

fn farm(count: usize, contended: bool) -> Farm {
    let repo_dir = git_repo();
    let repo = repo_dir.path().canonicalize().expect("canonical repo");
    std::fs::write(repo.join("seed.txt"), "seed").expect("seed");
    git_in(&repo, &["add", "seed.txt"]);
    git_in(&repo, &["commit", "-m", "seed"]);
    let linked = tempfile::tempdir().expect("linked worktrees");
    let root = linked.path().canonicalize().expect("canonical root");
    let mut dirs = vec![repo.clone()];
    for n in 0..count {
        let wt = root.join(format!("wt-{n}"));
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                &format!("b{n}"),
                &wt.to_string_lossy(),
            ],
        );
        std::fs::write(wt.join(format!("own-{n}.txt")), "mine").expect("dirty");
        if contended {
            std::fs::write(wt.join("seed.txt"), format!("edit {n}")).expect("contend");
        }
        dirs.push(wt);
    }
    Farm {
        _repo: repo_dir,
        _linked: linked,
        repo: repo.to_string_lossy().into_owned(),
        dirs,
    }
}

fn marks(farm: &Farm) -> Vec<(usize, usize)> {
    use crate::engine::worktree::status_reads;
    farm.dirs
        .iter()
        .map(|dir| (spawns_in(dir).len(), status_reads::in_dir(dir).len()))
        .collect()
}

/// `(worktree list, status)` reads started in the farm since `marks` —
/// counting both git CLI spawns and in-process `gix` status reads without
/// double-counting CLI fallbacks.
fn spawned(farm: &Farm, marks: &[(usize, usize)]) -> (usize, usize) {
    use crate::engine::worktree::status_reads::{self, StatusBackend};
    let argvs: Vec<Vec<String>> = farm
        .dirs
        .iter()
        .zip(marks)
        .flat_map(|(dir, (spawn_mark, _))| spawns_in(dir)[*spawn_mark..].to_vec())
        .collect();
    let gix_statuses: usize = farm
        .dirs
        .iter()
        .zip(marks)
        .map(|(dir, (_, read_mark))| {
            status_reads::in_dir(dir)[*read_mark..]
                .iter()
                .filter(|(backend, _)| *backend == StatusBackend::Gix)
                .count()
        })
        .sum();
    let has = |argv: &[String], word: &str| argv.iter().any(|arg| arg == word);
    (
        argvs.iter().filter(|a| has(a, "worktree")).count(),
        argvs.iter().filter(|a| has(a, "status")).count() + gix_statuses,
    )
}

fn ask(farm: &Farm, memo: &CollisionMemo) -> AppFacets {
    serve_with(
        &farm.repo,
        &Vec::new(),
        memo,
        APP_TTL,
        APP_BUDGET,
        APP_BUDGET,
    )
}

#[test]
fn a_clean_farm_is_answered_whole_and_a_repeat_costs_no_git_child() {
    let farm = farm(3, false);
    let memo = CollisionMemo::new(MEMO_TTL);
    let first = ask(&farm, &memo);
    assert!(first.not_scanned.is_empty(), "{:?}", first.not_scanned);
    let worktrees = first.worktrees.as_ref().expect("worktrees scanned");
    assert_eq!(worktrees.count, 4);
    assert!(first.agents.is_some() && first.changes.is_some());
    assert_eq!(
        first
            .collisions
            .as_ref()
            .expect("scanned")
            .scanned_worktrees,
        4
    );

    let mark = marks(&farm);
    let again = ask(&farm, &memo);
    assert_eq!(
        spawned(&farm, &mark),
        (0, 0),
        "the second request re-read what the first had just read"
    );
    assert!(
        again.age_ms <= APP_TTL.as_millis() as u64 + 500,
        "{}",
        again.age_ms
    );
}

#[test]
fn a_positive_collision_is_read_again_where_it_was_found() {
    let farm = farm(3, true);
    let memo = CollisionMemo::new(MEMO_TTL);
    let first = ask(&farm, &memo);
    let found = first.collisions.as_ref().expect("scanned");
    assert!(found.overlapping_files >= 1, "{found:?}");

    let mark = marks(&farm);
    let again = ask(&farm, &memo);
    let (_, statuses) = spawned(&farm, &mark);
    assert!(
        statuses >= 3,
        "a positive was served from memory: {statuses} status reads for 3 parties"
    );
    assert!(again.age_ms < 1500, "{}", again.age_ms);
}

#[test]
fn an_untrusted_or_unrelated_repository_is_refused_not_answered_empty() {
    let farm = farm(1, false);
    crate::repository_trust::revoke(&farm.repo).expect("revoke trust");
    assert!(
        serve(&farm.repo).is_err(),
        "an untrusted repository was read"
    );

    let elsewhere = tempfile::tempdir().expect("not a repository");
    assert!(
        serve(&elsewhere.path().to_string_lossy()).is_err(),
        "a directory that is no repository was read"
    );
    assert!(serve("relative/path").is_err());
}

#[test]
fn a_facet_the_app_could_not_read_is_absent_with_its_reason_and_refuses_the_snapshot() {
    let farm = farm(1, false);
    let mut facets = ask(&farm, &CollisionMemo::new(MEMO_TTL));
    facets.changes = None;
    facets.not_scanned.push(NotScanned {
        facet: "changes".into(),
        reason: "the status read failed".into(),
    });
    let refused = snapshot_from_app(&farm.repo, Instant::now(), facets)
        .expect_err("a snapshot was assembled around a gap");
    assert!(
        refused.contains("changes (the status read failed)"),
        "{refused}"
    );
}

/// Two live sessions in the main checkout, dirty or clean, and nothing
/// contended: the shape of this repository on a busy day when `dirty`.
fn busy_main(farm: &Farm, dirty: bool) -> live_sessions::Observation {
    if dirty {
        std::fs::write(Path::new(&farm.repo).join("scratch.txt"), "wip").expect("dirty main");
    }
    let session = |pid: u32| crate::insights::LiveSession {
        kind: "claude".into(),
        pid,
        entrypoint: "cli".into(),
        status: "busy".into(),
        cwd: farm.repo.clone(),
        tree: None,
        run_id: None,
        parent_pid: None,
        session_id: Some(format!("s{pid}")),
        proc_start: None,
        registry_cwd: None,
        start_us: None,
        is_caller: false,
        ide_hosted: false,
        terminal_session_id: None,
    };
    vec![live_sessions::KindObservation {
        kind: "claude".into(),
        ok: true,
        live: vec![session(1), session(2)],
        ..Default::default()
    }]
}

fn ask_observed(
    farm: &Farm,
    observation: &live_sessions::Observation,
    memo: &CollisionMemo,
) -> AppFacets {
    serve_with(
        &farm.repo,
        observation,
        memo,
        APP_TTL,
        APP_BUDGET,
        APP_BUDGET,
    )
}

/// A shared checkout that the kept read shows dirty is a positive: read again
/// on the ask, not served from memory. This repository is always this shape.
#[test]
fn a_dirty_shared_checkout_is_read_again_on_every_ask() {
    let farm = farm(2, false);
    let observation = busy_main(&farm, true);
    let memo = CollisionMemo::new(MEMO_TTL);
    let first = ask_observed(&farm, &observation, &memo);
    let risk = first.collisions.as_ref().expect("scanned");
    assert_eq!(risk.overlapping_files, 0, "nothing is contended: {risk:?}");
    assert!(risk.shared_worktree_files >= 1, "{risk:?}");

    let mark = marks(&farm);
    ask_observed(&farm, &observation, &memo);
    let (listings, statuses) = spawned(&farm, &mark);
    eprintln!("handler git children, dirty busy main checkout, second ask: worktree list {listings}, status {statuses}");
    assert_eq!(listings, 0);
    assert_eq!(statuses, 1, "the dirty shared checkout, and nothing else");
}

/// A shared checkout whose kept read is clean is not a positive: it costs no
/// git child on the second ask.
#[test]
fn a_clean_shared_checkout_is_not_read_again() {
    let farm = farm(2, false);
    let observation = busy_main(&farm, false);
    let memo = CollisionMemo::new(MEMO_TTL);
    let first = ask_observed(&farm, &observation, &memo);
    let risk = first.collisions.as_ref().expect("scanned");
    assert_eq!(risk.shared_worktree_files, 0, "{risk:?}");

    let mark = marks(&farm);
    ask_observed(&farm, &observation, &memo);
    let (listings, statuses) = spawned(&farm, &mark);
    eprintln!("handler git children, clean busy main checkout, second ask: worktree list {listings}, status {statuses}");
    assert_eq!((listings, statuses), (0, 0));
}

/// A positive that cannot be read again within the bound comes back not
/// scanned: never served from the read it was found in, and never read late.
///
/// A re-read that ran and failed (refused by the spawn gate, or git erroring)
/// says it failed and why. Calling it "did not finish in time" made a 0 ms
/// refusal read as a budget problem (2026-11-17).
#[test]
fn a_shared_checkout_whose_reread_fails_says_why_not_that_it_ran_late() {
    let farm = farm(1, false);
    let observation = busy_main(&farm, true);
    let memo = CollisionMemo::new(MEMO_TTL);
    let kept = ask_observed(&farm, &observation, &memo);
    assert!(kept.changes.is_some(), "{:?}", kept.not_scanned);

    // The kept read stays in the cell; the re-read of the positive fails.
    std::fs::write(Path::new(&farm.repo).join(".git/index"), b"not an index")
        .expect("corrupt the index");
    let failed = ask_observed(&farm, &observation, &memo);
    assert!(failed.changes.is_none(), "a failed re-read was served");
    let gap = failed
        .not_scanned
        .iter()
        .find(|gap| gap.facet == "changes")
        .expect("changes is named as not scanned");
    assert!(
        gap.reason.contains("re-read of this checkout failed"),
        "{}",
        gap.reason
    );
    assert!(!gap.reason.contains("in time"), "{}", gap.reason);
}

#[test]
fn a_dirty_shared_checkout_whose_reread_misses_the_bound_is_not_scanned() {
    let farm = farm(2, false);
    let observation = busy_main(&farm, true);
    let memo = CollisionMemo::new(MEMO_TTL);
    ask_observed(&farm, &observation, &memo);

    let missed = serve_with(
        &farm.repo,
        &observation,
        &memo,
        APP_TTL,
        APP_BUDGET,
        Duration::ZERO,
    );
    let risk = missed
        .collisions
        .as_ref()
        .expect("the facet is still there");
    assert!(risk.unscanned_worktrees >= 1, "{risk:?}");
    assert!(
        risk.shared_worktrees
            .iter()
            .all(|shared| shared.files.is_empty()),
        "a positive was served from the kept read: {risk:?}"
    );
    let main = missed
        .worktrees
        .as_ref()
        .expect("worktrees")
        .items
        .iter()
        .find(|item| item.is_main)
        .expect("main row");
    assert_eq!(main.dirty_files, None, "the kept dirty count was served");
    assert!(
        missed.changes.is_none(),
        "the kept `changes` of a checkout whose re-read missed the bound was served"
    );
    assert!(missed.deadline_expired);
    // Not a snapshot either way: `changes` is not scanned, and the rest is partial.
    assert!(
        snapshot_from_app(&farm.repo, Instant::now(), missed).is_err(),
        "the asker would have believed it"
    );
}

/// The age an answer can have is the promise, driven through the `ttl`
/// argument and not the wall clock: a promise of nothing re-reads everything,
/// a promise of an hour re-reads nothing.
#[test]
fn a_read_older_than_the_promised_age_is_read_again_and_a_younger_one_is_not() {
    let farm = farm(2, false);
    let memo = CollisionMemo::new(MEMO_TTL);
    let serve =
        |ttl: Duration| serve_with(&farm.repo, &Vec::new(), &memo, ttl, APP_BUDGET, APP_BUDGET);
    serve(Duration::from_secs(3600));

    // The kept reads are 50 ms old as far as the stamps are told: a young
    // answer is handed over and says so, within a tight range of that age.
    let known = Duration::from_millis(400);
    let mark = marks(&farm);
    let young = test_ages::with_ages(move |_| Some(known), || serve(Duration::from_secs(3600)));
    assert_eq!(spawned(&farm, &mark), (0, 0), "a young read was read again");
    assert_age_near(young.age_ms, known);

    // A promise of nothing refuses every kept read; the answer is as old as
    // the ask itself, whatever the cache says its reads' ages are.
    let mark = marks(&farm);
    let old = test_ages::with_ages(move |_| Some(known), || serve(Duration::ZERO));
    let (listings, statuses) = spawned(&farm, &mark);
    assert!(
        listings >= 1 && statuses >= 3,
        "an old answer was served from memory: {listings} listings, {statuses} statuses"
    );
    assert!(
        old.age_ms < slack().as_millis() as u64,
        "{} ms for an answer read for this ask",
        old.age_ms
    );
}

/// How far above its ingredient's age an answer's age may be: the time between
/// the stamp and the reply, scaled for a loaded host.
fn slack() -> Duration {
    crate::test_support::coverage_relaxed(Duration::from_millis(1000))
}

/// `age_ms` is at least `known` (the oldest ingredient's own age) and no more
/// than `slack()` above it.
fn assert_age_near(age_ms: u64, known: Duration) {
    let known_ms = known.as_millis() as u64;
    assert!(
        age_ms >= known_ms,
        "{age_ms} ms understates a {known_ms} ms read"
    );
    assert!(
        age_ms <= known_ms + slack().as_millis() as u64,
        "{age_ms} ms overstates a {known_ms} ms read"
    );
}

/// The age is the oldest read the answer stands on. The checkout that
/// `changes` describes is 1.5 s old as the stamps are told, while the
/// worktrees in a collision are read again just now: the answer is not
/// "fresh" for having re-read some.
#[test]
fn the_age_is_the_oldest_read_used_even_when_other_worktrees_were_just_read() {
    let farm = farm(3, true);
    let memo = CollisionMemo::new(MEMO_TTL);
    ask(&farm, &memo);
    let main = farm.repo.clone();
    let known = Duration::from_millis(1500);
    let answer = test_ages::with_ages(
        move |dir| {
            Some(if dir == Path::new(&main) {
                known
            } else {
                Duration::from_millis(100)
            })
        },
        || {
            serve_with(
                &farm.repo,
                &Vec::new(),
                &memo,
                Duration::from_secs(3600),
                APP_BUDGET,
                APP_BUDGET,
            )
        },
    );
    let risk = answer.collisions.as_ref().expect("scanned");
    assert!(
        risk.overlapping_files >= 1,
        "the siblings are in a collision: {risk:?}"
    );
    assert_age_near(answer.age_ms, known);
}

/// A concurrent asker refreshing the cache between the derive and the reply
/// cannot lower the age: the cache is asked once, before the reads, and never
/// again. (The probe answers 1.5 s the first time a path is asked and nothing
/// after: an age taken from the cache afterwards would be 0.)
#[test]
fn a_refresh_of_the_cache_after_the_reads_does_not_lower_the_age() {
    use std::cell::RefCell;
    use std::collections::HashSet;
    let farm = farm(2, false);
    let memo = CollisionMemo::new(MEMO_TTL);
    ask(&farm, &memo);
    let asked_once = RefCell::new(HashSet::new());
    let known = Duration::from_millis(1500);
    let answer = test_ages::with_ages(
        move |dir| {
            let first = asked_once.borrow_mut().insert(dir.to_path_buf());
            Some(if first { known } else { Duration::ZERO })
        },
        || {
            serve_with(
                &farm.repo,
                &Vec::new(),
                &memo,
                Duration::from_secs(3600),
                APP_BUDGET,
                APP_BUDGET,
            )
        },
    );
    assert_age_near(answer.age_ms, known);
}

/// The checkout `changes` describes is read again when it is a positive, so its
/// row and the facet are one moment (before, `changes` kept the older read).
#[test]
fn a_reread_main_checkout_and_the_changes_facet_agree() {
    let farm = farm(2, false);
    let observation = busy_main(&farm, true);
    let memo = CollisionMemo::new(MEMO_TTL);
    let first = ask_observed(&farm, &observation, &memo);
    assert_eq!(first.changes.as_ref().expect("changes").files, 1);

    std::fs::write(Path::new(&farm.repo).join("scratch2.txt"), "more wip").expect("dirty again");
    let second = ask_observed(&farm, &observation, &memo);
    let main = second
        .worktrees
        .as_ref()
        .expect("worktrees")
        .items
        .iter()
        .find(|item| item.is_main)
        .expect("main row");
    let changes = second.changes.as_ref().expect("changes");
    assert_eq!(main.dirty_files, Some(2), "the re-read saw the new file");
    assert_eq!(
        main.dirty_files,
        Some(changes.files),
        "the row and `changes` describe different moments"
    );
}

/// A hung read cannot hold the handler: past its wait every facet is
/// answered not scanned, and the number of abandoned readings is bounded.
/// The readings end when the test releases them, not after a sleep.
#[test]
fn a_read_that_cannot_finish_in_time_is_abandoned_and_every_facet_is_not_scanned() {
    use std::sync::atomic::AtomicBool;
    // Its own counts: the app's is shared with every test that asks it.
    static MINE: AtomicUsize = AtomicUsize::new(0);
    static RELEASED: AtomicBool = AtomicBool::new(false);
    let reading = || {
        crate::test_support::env::wait_until(Duration::from_secs(60), || {
            RELEASED.load(Ordering::Acquire)
        });
        unscanned("/r".into(), "stand-in")
    };
    let wait = crate::test_support::coverage_relaxed(Duration::from_millis(100));
    let gave_up = serve_bounded_in(&MINE, "/r".into(), wait, reading)
        .expect("an abandoned read is still an answer");
    assert!(
        !RELEASED.load(Ordering::Acquire),
        "the handler waited for the read"
    );
    assert!(gave_up.worktrees.is_none() && gave_up.collisions.is_none());
    assert!(gave_up.deadline_expired);
    assert_eq!(gave_up.not_scanned.len(), 4);
    assert!(gave_up.not_scanned[0].reason.contains("did not finish"));

    // Past the bound, new asks are refused until the abandoned readings end.
    for _ in 1..MAX_ABANDONED {
        serve_bounded_in(&MINE, "/r".into(), wait, reading).expect("answered");
    }
    let refused = serve_bounded_in(&MINE, "/r".into(), wait, reading);
    assert!(refused.unwrap_err().contains("still running"));
    RELEASED.store(true, Ordering::Release);
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            MINE.load(Ordering::Acquire) == 0
        }),
        "abandoned reads never ended"
    );
    let patient = crate::test_support::coverage_relaxed(Duration::from_secs(2));
    let after = serve_bounded_in(&MINE, "/r".into(), patient, || unscanned("/r".into(), "ok"));
    assert!(after.is_ok());
}

/// An abandoned reading that panics still gives its slot back, and the panic is
/// recorded under the supervisor instead of leaking the count forever.
#[test]
fn an_abandoned_read_that_panics_gives_its_slot_back() {
    use std::sync::atomic::AtomicBool;
    static MINE: AtomicUsize = AtomicUsize::new(0);
    static RELEASED: AtomicBool = AtomicBool::new(false);
    let wait = crate::test_support::coverage_relaxed(Duration::from_millis(100));
    let gave_up = serve_bounded_in(&MINE, "/p".into(), wait, || {
        crate::test_support::env::wait_until(Duration::from_secs(60), || {
            RELEASED.load(Ordering::Acquire)
        });
        panic!("a stand-in read that fails");
    })
    .expect("an abandoned read is still an answer");
    assert!(gave_up.deadline_expired);
    assert_eq!(MINE.load(Ordering::Acquire), 1);
    RELEASED.store(true, Ordering::Release);
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            MINE.load(Ordering::Acquire) == 0
        }),
        "a panicked read kept its slot"
    );
}

/// Every read is of the canonical path validation returned: asked through a
/// link, the app reads (and names) the real repository. Creating a link needs a
/// privilege on Windows, so this runs on Unix hosts.
#[cfg(unix)]
#[test]
fn a_repository_asked_for_through_a_link_is_read_at_its_canonical_path() {
    let farm = farm(1, false);
    let links = tempfile::tempdir().expect("link dir");
    let link = links.path().join("alias");
    std::os::unix::fs::symlink(&farm.repo, &link).expect("symlink");
    let mark = marks(&farm);
    let answer = serve(&link.to_string_lossy()).expect("trusted through the link");
    assert_eq!(answer.repo, farm.repo);
    let (listings, statuses) = spawned(&farm, &mark);
    assert!(
        listings + statuses > 0,
        "no read was made in the repository itself"
    );
}

/// The app runs an agent's read in the Reactive class (never Background, so
/// background memory shedding and the background reserve do not starve it, and
/// never Interactive).
#[test]
fn the_apps_reads_for_an_mcp_process_run_in_the_reactive_class() {
    use crate::engine::process::spawn_log::classed_spawns_in;
    use crate::engine::worktree::status_reads::{self, StatusBackend};
    let farm = farm(2, false);
    let answer = serve(&farm.repo).expect("the app reads");
    assert!(answer.worktrees.is_some());
    let worktree_classes: Vec<_> = farm
        .dirs
        .iter()
        .flat_map(|dir| classed_spawns_in(dir))
        .filter(|(argv, _)| argv.iter().any(|arg| arg == "worktree"))
        .collect();
    assert!(
        !worktree_classes.is_empty(),
        "no worktree listing was recorded"
    );
    for (argv, class) in worktree_classes {
        assert_eq!(
            class,
            crate::engine::process::Admission::Reactive,
            "{argv:?} ran in wrong admission class"
        );
    }
    let status_spawns: Vec<_> = farm
        .dirs
        .iter()
        .flat_map(|dir| classed_spawns_in(dir))
        .filter(|(argv, _)| argv.iter().any(|arg| arg == "status"))
        .collect();
    assert!(
        status_spawns.is_empty(),
        "happy path must use in-process gix status: {status_spawns:?}"
    );
    let in_process: Vec<_> = farm
        .dirs
        .iter()
        .flat_map(|dir| status_reads::in_dir(dir))
        .collect();
    assert!(
        !in_process.is_empty(),
        "no in-process status read was recorded"
    );
    for (backend, class) in in_process {
        assert_eq!(backend, StatusBackend::Gix);
        assert_eq!(
            class,
            crate::engine::process::Admission::Reactive,
            "in-process status read ran in wrong admission class"
        );
    }
}

#[test]
fn tracked_abandoned_slots_recover_when_stale_and_clean_cache_serves_during_saturation() {
    use std::sync::atomic::AtomicBool;
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    static TRACKER: AbandonedTracker = AbandonedTracker::new(&COUNT);
    static RELEASED: AtomicBool = AtomicBool::new(false);

    let wait = crate::test_support::coverage_relaxed(Duration::from_millis(50));
    for _ in 0..MAX_ABANDONED {
        serve_bounded_with_tracker(&TRACKER, Duration::from_secs(60), "/r".into(), wait, || {
            crate::test_support::env::wait_until(Duration::from_secs(30), || {
                RELEASED.load(Ordering::Acquire)
            });
            unscanned("/r".into(), "stand-in")
        })
        .expect("timed-out read returns unscanned");
    }
    assert_eq!(COUNT.load(Ordering::Acquire), MAX_ABANDONED);

    // Before stale_after elapses, a 5th request is refused.
    let refused =
        serve_bounded_with_tracker(&TRACKER, Duration::from_secs(60), "/r".into(), wait, || {
            unscanned("/r".into(), "ok")
        });
    assert!(refused.is_err());

    // Once stale_after elapses (Duration::ZERO in test), stale slots are reclaimed and the
    // tracker recovers without underflowing when the old threads later exit.
    let recovered = serve_bounded_with_tracker(
        &TRACKER,
        Duration::ZERO,
        "/r".into(),
        Duration::from_secs(2),
        || unscanned("/r".into(), "recovered"),
    )
    .expect("stale abandoned slots must reclaim and recover");
    assert!(recovered.not_scanned[0].reason.contains("recovered"));

    RELEASED.store(true, Ordering::Release);
    assert!(
        crate::test_support::env::wait_until(Duration::from_secs(10), || {
            TRACKER.slots.lock().unwrap().is_empty() && COUNT.load(Ordering::Acquire) == 0
        }),
        "abandoned count must settle cleanly to 0 without underflow"
    );

    // Verify clean cached facets are served when fresh, and positives are never cached.
    let farm = farm(1, false);
    let clean = ask(&farm, &CollisionMemo::new(MEMO_TTL));
    remember_clean_facets(&farm.repo, &clean);
    let cached = cached_clean_facets(&farm.repo, APP_TTL).expect("clean facets cached");
    assert_eq!(cached.repo, farm.repo);
}

/// Status reads (subprocesses or in-process `gix`) started anywhere in the
/// farm, on any thread: both logs are process-wide and keyed by directory.
fn statuses_started(farm: &Farm) -> Vec<(std::path::PathBuf, String)> {
    use crate::engine::worktree::status_reads;
    let mut started: Vec<(std::path::PathBuf, String)> = farm
        .dirs
        .iter()
        .flat_map(|dir| {
            spawns_in(dir)
                .into_iter()
                .filter(|argv| argv.iter().any(|arg| arg == "status"))
                .map(|argv| (dir.clone(), format!("cli:{argv:?}")))
        })
        .collect();
    started.extend(farm.dirs.iter().flat_map(|dir| {
        status_reads::in_dir(dir)
            .into_iter()
            .map(|(backend, _)| (dir.clone(), format!("{backend:?}")))
    }));
    started
}

/// Runs `ask` as a request whose asker leaves the moment the first status read
/// of the farm is about to start: the flag is set there, so any worker that
/// does not run under it spawns, and one that does is refused before it can.
fn ask_whose_asker_leaves_at_the_first_status<T>(farm: &Farm, ask: impl FnOnce() -> T) -> T {
    use crate::engine::process::read_cancel::{enter, ReadCancel};
    let cancel = ReadCancel::new();
    let leaves = cancel.clone();
    crate::engine::worktree::status_probes::with_probe(
        &farm.dirs,
        move |_| leaves.cancel(),
        || {
            let _scope = enter(Some(&cancel));
            ask()
        },
    )
}

/// The asker of a collision scan that leaves mid-scan stops the scan on the
/// pool's threads too: the scope is thread-local, and the scan fans out over
/// rayon.
#[test]
fn a_collision_scan_whose_asker_left_starts_no_status_on_any_thread() {
    let farm = farm(10, true);
    assert!(statuses_started(&farm).is_empty(), "a fresh farm");
    ask_whose_asker_leaves_at_the_first_status(&farm, || {
        crate::insights::collision_for_path_memoized(&farm.repo, "seed.txt")
    });
    let started = statuses_started(&farm);
    assert!(
        started.is_empty(),
        "{} status children started after the asker left: {started:?}",
        started.len()
    );
}

/// The same for an insights read, which runs on a thread of its own and then
/// scans the worktrees on scoped threads and rayon's pool.
#[test]
fn an_insights_read_whose_asker_left_starts_no_status_on_any_thread() {
    let farm = farm(10, true);
    assert!(statuses_started(&farm).is_empty(), "a fresh farm");
    let _ = ask_whose_asker_leaves_at_the_first_status(&farm, || serve(&farm.repo));
    let started = statuses_started(&farm);
    assert!(
        started.is_empty(),
        "{} status children started after the asker left: {started:?}",
        started.len()
    );
}

/// An answer that is partial is not one the asker may build a snapshot on.
#[test]
fn a_partial_answer_is_not_a_snapshot() {
    let farm = farm(1, false);
    let whole = ask(&farm, &CollisionMemo::new(MEMO_TTL));
    assert!(snapshot_from_app(&farm.repo, Instant::now(), whole.clone()).is_ok());
    let edits: [fn(&mut AppFacets); 4] = [
        |f| f.deadline_expired = true,
        |f| f.collisions.as_mut().expect("scanned").unscanned_worktrees = 2,
        |f| f.collisions.as_mut().expect("scanned").failed_worktrees = 1,
        |f| f.worktrees.as_mut().expect("scanned").dirty_unknown = 1,
    ];
    for edit in edits {
        let mut partial = whole.clone();
        edit(&mut partial);
        let refused = snapshot_from_app(&farm.repo, Instant::now(), partial)
            .expect_err("a partial answer was believed");
        assert!(refused.contains("partial"), "{refused}");
    }
}

/// One uncancelled scan of the contended file, on a memo of its own: the verdict
/// the farm really has, for the cancelled runs below to be read against.
fn baseline_collision(farm: &Farm) -> crate::insights::MemoizedCollision {
    let answer = CollisionMemo::new(MEMO_TTL).risk_for_path(
        &farm.repo,
        "seed.txt",
        &crate::insights::live_sessions::observe(),
    );
    assert!(answer.risk.ok, "{:?}", answer.risk.error);
    assert_eq!(answer.risk.failed_worktrees, 0);
    assert_eq!(answer.risk.scanned_worktrees as usize, farm.dirs.len());
    let words = serde_json::to_string(&answer.risk).expect("encodes");
    assert!(
        !words.contains("cancelled") && !words.contains("untracked"),
        "the baseline already says it: {words}"
    );
    answer
}

fn seed_verdict(
    answer: &crate::insights::MemoizedCollision,
) -> Option<crate::insights::EntityCollisionVerdict> {
    answer
        .risk
        .items
        .iter()
        .find(|item| item.path == "seed.txt")
        .and_then(|item| item.entity.clone())
}

fn ls_files_started(farm: &Farm) -> usize {
    farm.dirs
        .iter()
        .map(|dir| {
            spawns_in(dir)
                .iter()
                .filter(|argv| argv.iter().any(|arg| arg == "ls-files"))
                .count()
        })
        .sum()
}

/// Asker B is whole and says what an uncancelled scan says, whatever happened
/// to asker A, and nothing cancelled was kept for the next caller.
fn assert_b_is_unaffected(
    farm: &Farm,
    memo: &CollisionMemo,
    baseline: &crate::insights::MemoizedCollision,
    b: &crate::insights::MemoizedCollision,
) {
    let expected = seed_verdict(baseline).expect("the baseline classified the file");
    assert!(b.risk.ok, "{:?}", b.risk.error);
    assert_eq!(b.risk.failed_worktrees, 0, "{:?}", b.risk.error);
    assert_eq!(b.risk.scanned_worktrees as usize, farm.dirs.len());
    assert_eq!(seed_verdict(b).as_ref(), Some(&expected));
    let words = serde_json::to_string(&b.risk).expect("encodes");
    assert!(
        !words.contains("cancelled") && !words.contains("untracked"),
        "B was handed what A's cancellation left: {words}"
    );
    let later = memo.risk_for_path(
        &farm.repo,
        "seed.txt",
        &crate::insights::live_sessions::observe(),
    );
    assert_eq!(
        seed_verdict(&later).as_ref(),
        Some(&expected),
        "a later caller within the TTL was served a cancelled verdict"
    );
}

/// Runs asker A (under `cancel`) and asker B (under no scope) at once against
/// one memo, and gives B's answer. `release_b` is set by whatever cancels A.
fn two_askers(
    farm: &Farm,
    memo: &CollisionMemo,
    cancel: &crate::engine::process::read_cancel::ReadCancel,
    release_b: &std::sync::atomic::AtomicBool,
) -> crate::insights::MemoizedCollision {
    use std::sync::atomic::Ordering;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _asker = crate::engine::process::read_cancel::enter(Some(cancel));
            memo.risk_for_path(
                &farm.repo,
                "seed.txt",
                &crate::insights::live_sessions::observe(),
            )
        });
        scope
            .spawn(|| {
                let _ = crate::test_support::env::wait_until(Duration::from_secs(30), || {
                    release_b.load(Ordering::Acquire)
                });
                memo.risk_for_path(
                    &farm.repo,
                    "seed.txt",
                    &crate::insights::live_sessions::observe(),
                )
            })
            .join()
            .expect("B answers")
    })
}

/// A asks and leaves at the first status read it makes. B asks for the same file and is
/// answered from the repository, not from what A's cancelled reads left.
#[test]
fn an_asker_that_leaves_at_its_first_status_read_leaves_another_ask_whole() {
    let farm = farm(3, true);
    let baseline = baseline_collision(&farm);
    let memo = CollisionMemo::new(MEMO_TTL);
    let cancel = crate::engine::process::read_cancel::ReadCancel::new();
    let release_b = std::sync::atomic::AtomicBool::new(true);
    let leaves = cancel.clone();
    let b = crate::engine::worktree::status_probes::with_probe(
        &farm.dirs,
        move |_| leaves.cancel(),
        || two_askers(&farm, &memo, &cancel, &release_b),
    );
    assert_b_is_unaffected(&farm, &memo, &baseline, &b);
}

/// A asks and leaves while its verdict is being classified (its first
/// `ls-files` is the mark). B, which arrives then, must not be served the
/// verdict A's refused reads formed.
#[test]
fn an_asker_that_leaves_while_the_verdict_is_classified_leaves_another_ask_whole() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let farm = farm(3, true);
    let baseline = baseline_collision(&farm);
    let memo = CollisionMemo::new(MEMO_TTL);
    let cancel = crate::engine::process::read_cancel::ReadCancel::new();
    let release_b = AtomicBool::new(false);
    let seen = ls_files_started(&farm);
    let done = AtomicBool::new(false);
    let b = std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = crate::test_support::env::wait_until(Duration::from_secs(30), || {
                ls_files_started(&farm) > seen
            });
            cancel.cancel();
            release_b.store(true, Ordering::Release);
            done.store(true, Ordering::Release);
        });
        two_askers(&farm, &memo, &cancel, &release_b)
    });
    assert!(done.load(Ordering::Acquire), "A never reached its verdict");
    assert_b_is_unaffected(&farm, &memo, &baseline, &b);
}

#[test]
fn partial_app_facets_reuse_healthy_facets_and_scan_only_missing() {
    let farm = farm(2, false);
    let whole = ask(&farm, &CollisionMemo::new(MEMO_TTL));

    // Case 1: `changes` missed in app while `worktrees`, `agents`, and `collisions`
    // are healthy -> reuse linked worktrees/collisions (0 linked status reads)
    // and scan only `main` for `changes`.
    let mut missing_changes = whole.clone();
    missing_changes.changes = None;
    missing_changes.not_scanned.push(NotScanned {
        facet: "changes".into(),
        reason: "status failed".into(),
    });
    let mark = marks(&farm);
    let merged = snapshot_from_app_partial(
        &farm.repo,
        Instant::now(),
        Duration::from_secs(5),
        missing_changes,
    )
    .expect("partial facets with missing changes should merge");
    assert!(merged.worktrees.ok && merged.collisions.ok && merged.changes.ok);
    assert!(merged.stages_ms.main_status.is_some());
    assert!(merged.stages_ms.worktree_status.is_none());
    let linked_reads: usize = farm.dirs[1..]
        .iter()
        .zip(&mark[1..])
        .map(|(dir, (sp, sr))| {
            spawns_in(dir).len() - sp + crate::engine::worktree::status_reads::in_dir(dir).len()
                - sr
        })
        .sum();
    assert_eq!(
        linked_reads, 0,
        "healthy worktree/collision facets should not re-scan linked worktrees"
    );

    // Case 2: `changes` is healthy while `collisions` missed -> keep `changes`
    // (no main_status re-read) and scan worktrees/collisions locally.
    let mut missing_collisions = whole.clone();
    missing_collisions.collisions = None;
    missing_collisions.not_scanned.push(NotScanned {
        facet: "collisions".into(),
        reason: "app budget".into(),
    });
    let merged_co = snapshot_from_app_partial(
        &farm.repo,
        Instant::now(),
        Duration::from_secs(5),
        missing_collisions,
    )
    .expect("partial facets with missing collisions should merge");
    assert!(merged_co.changes.ok && merged_co.collisions.ok);
    assert!(merged_co.stages_ms.main_status.is_none());
    assert!(merged_co.stages_ms.worktree_status.is_some());

    // Case 3: all four facets missing -> returns Err so caller falls back whole.
    let none_scanned = super::unscanned(farm.repo.clone(), "timed out");
    assert!(snapshot_from_app_partial(
        &farm.repo,
        Instant::now(),
        Duration::from_secs(5),
        none_scanned,
    )
    .is_err());

    // Case 4: missing `changes` with expired local deadline stays `ok: false`
    // (never reads as clean).
    let mut expired_changes = whole;
    expired_changes.changes = None;
    let expired =
        snapshot_from_app_partial(&farm.repo, Instant::now(), Duration::ZERO, expired_changes)
            .expect("healthy worktrees still surface alongside expired changes");
    assert!(!expired.changes.ok, "{:?}", expired.changes);
    assert!(expired.deadline_expired);
}

#[test]
fn cached_observation_age_is_folded_into_app_facets_and_positives_re_verify() {
    let clean_farm = farm(2, false);
    let memo = CollisionMemo::new(MEMO_TTL);
    // Warm listing & status caches.
    ask(&clean_farm, &memo);

    // 1. Clean farm with a cached observation reports age_ms >= obs_age and
    //    does not call fresh_obs.
    let obs_age = Duration::from_millis(800);
    let fresh_calls = std::cell::Cell::new(0usize);
    let clean = serve_with_observer(
        &clean_farm.repo,
        |ttl| {
            assert_eq!(ttl, APP_TTL);
            (Vec::new(), obs_age)
        },
        || {
            fresh_calls.set(fresh_calls.get() + 1);
            Vec::new()
        },
        &memo,
        APP_TTL,
        APP_BUDGET,
        APP_BUDGET,
    );
    assert_eq!(fresh_calls.get(), 0, "clean ask must not re-scan sessions");
    assert!(
        clean.age_ms >= obs_age.as_millis() as u64,
        "age_ms {} understated observation age {}",
        clean.age_ms,
        obs_age.as_millis()
    );

    // 2. Dirty shared checkout (positive party) must call fresh_obs and clear
    //    the stale shared-worktree positive when the second session has exited.
    let dirty_farm = farm(2, false);
    let dirty_memo = CollisionMemo::new(MEMO_TTL);
    let stale_two = busy_main(&dirty_farm, true);
    ask_observed(&dirty_farm, &stale_two, &dirty_memo);
    let mut fresh_one = stale_two.clone();
    fresh_one[0].live.truncate(1);
    let fresh_calls = std::cell::Cell::new(0usize);
    let verified = serve_with_observer(
        &dirty_farm.repo,
        |_| (stale_two.clone(), Duration::from_millis(600)),
        || {
            fresh_calls.set(fresh_calls.get() + 1);
            fresh_one.clone()
        },
        &dirty_memo,
        APP_TTL,
        APP_BUDGET,
        APP_BUDGET,
    );
    assert_eq!(
        fresh_calls.get(),
        1,
        "positive shared worktree must trigger observe_fresh()"
    );
    let risk = verified.collisions.as_ref().expect("collisions scanned");
    assert_eq!(
        risk.shared_worktree_files, 0,
        "stale shared worktree positive should clear after fresh re-verification: {risk:?}"
    );
}

#[test]
fn refreshed_observation_newly_shared_worktree_gets_status_reread() {
    let farm = farm(1, false);
    let memo = CollisionMemo::new(MEMO_TTL);
    let wt0 = farm.dirs[1].to_string_lossy().into_owned();

    // Warm the caches: wt-0 has `own-0.txt` dirty in memory, main is clean.
    ask(&farm, &memo);

    // Clean wt-0 on disk so its cached dirty status in memory is now stale.
    std::fs::remove_file(farm.dirs[1].join("own-0.txt")).expect("clean wt-0");

    // Cached observation reports two sessions in clean main (triggering a
    // fresh observation refresh) and zero in wt-0. The fresh observation
    // reveals two sessions in wt-0 instead.
    let cached_main_shared = busy_main(&farm, false);
    let mut fresh_wt0_shared = cached_main_shared.clone();
    for session in &mut fresh_wt0_shared[0].live {
        session.cwd = wt0.clone();
    }

    let verified = serve_with_observer(
        &farm.repo,
        |_| (cached_main_shared.clone(), Duration::from_millis(500)),
        || fresh_wt0_shared.clone(),
        &memo,
        APP_TTL,
        APP_BUDGET,
        APP_BUDGET,
    );
    let risk = verified.collisions.as_ref().expect("collisions scanned");
    assert_eq!(
        risk.shared_worktree_files, 0,
        "wt-0 must be re-read from disk after fresh_obs() discovers it is shared: {risk:?}"
    );
}
