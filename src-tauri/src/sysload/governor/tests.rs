// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The verdict, tested over the replay path: a real `host-load.v1` record
//! written for a chosen sample, read back at a chosen age through the same
//! `report` every consumer uses, so the four sensor states and the
//! compressor flag arrive as they do in the app. Pure cases use hand-built
//! inputs.

use super::*;
use crate::sysload::sensor::{Compressor, HostSample, ReplaySensor, Sensor};
use crate::sysload::{
    snapshot, Clock, CompressorTrend, Reading, SnapshotWriter, WriterIdentity, SNAPSHOT_FILE_NAME,
};

const SECOND: Duration = Duration::from_secs(1);

fn clock(mono_s: u64) -> Clock {
    Clock {
        wall_ms: 1_700_000_000_000 + mono_s * 1000,
        mono_ns: mono_s * 1_000_000_000,
        boot_id: 0x5eed_b007,
    }
}

fn input(level: Level) -> Input {
    Input::test_pressure(level)
}

fn thrashing(level: Level) -> Input {
    Input {
        compressor_thrash: true,
        thrash_wakeups: Some(4),
        swapouts: Some(120),
        ..input(level)
    }
}

/// Feeds `samples` one tick (2 s) apart from `start`; returns the last
/// observation and the instant after it.
fn feed(
    governor: &mut Governor,
    start: Instant,
    samples: impl IntoIterator<Item = Input>,
) -> (Observation, Instant) {
    let mut now = start;
    let mut last = None;
    for sample in samples {
        last = Some(governor.observe(now, sample));
        now += 2 * SECOND;
    }
    (last.expect("at least one sample"), now)
}

/// Replays `samples` through the real sensor seam (`ReplaySensor`,
/// `CompressorTrend`), publishes the last into a temp record written at
/// monotonic second `written`, and reads it back at second `read`.
fn replay(counters: &[(u64, u64)], level: Level, written: u64, read: u64) -> Input {
    let dir = tempfile::tempdir().unwrap();
    let mut sensor = ReplaySensor::new(
        counters
            .iter()
            .map(|&(thrash, swapouts)| HostSample {
                pressure: Reading::Value(level),
                compressor: Reading::Value(Compressor {
                    thrashing_detected: thrash,
                    swapouts_pressure: swapouts,
                    ..Compressor::default()
                }),
                ..HostSample::default()
            })
            .collect(),
    );
    let mut trend = CompressorTrend::default();
    let mut snap = snapshot::Snapshot::empty(
        clock(written),
        WriterIdentity {
            pid: 1,
            start_us: 1,
            version: "test".into(),
            path: "/test".into(),
        },
        true,
    );
    snap.platform = Platform::Governed;
    for _ in counters {
        snap.host = sensor.sample();
        let (delta, thrash) = trend.observe(snap.host.compressor);
        snap.compressor_delta = delta;
        snap.compressor_thrash = thrash;
    }
    let mut writer = SnapshotWriter::elect(dir.path()).unwrap().unwrap();
    writer.publish(&snap).unwrap();
    // Read as a reader that has a sensor, on any host: this is the governor's
    // replay, not a test of what a sensorless platform's reader says.
    let (report, snap) = snapshot::report_on(
        Platform::Governed,
        &dir.path().join(SNAPSHOT_FILE_NAME),
        clock(read),
    );
    Input::from_report(&report, snap.as_ref(), true, Thresholds::default())
}

#[test]
fn the_never_gated_verbs_have_no_site() {
    let names: Vec<&str> = Site::ALL.iter().map(|s| s.name()).collect();
    assert_eq!(
        names,
        ["checkout_probe", "ensure_room", "pty_spawn", "agent_spawn"]
    );
    for verb in [
        "stop",
        "kill",
        "cancel",
        "save",
        "commit",
        "release",
        "reconcile",
    ] {
        assert!(
            !names.iter().any(|name| name.contains(verb)),
            "{verb} must never be a gated site"
        );
    }
}

#[test]
fn memory_pressure_critical_refuses_launches_and_sheds_both_classes_naming_the_value() {
    let mut governor = Governor::default();
    let (seen, _) = feed(
        &mut governor,
        Instant::now(),
        vec![input(Level::Critical); 3],
    );
    let v = seen.verdict;
    assert!(!v.admit);
    assert_eq!(v.reason, Reason::Pressure);
    assert_eq!(v.binding, Some(Binding::MemoryPressure));
    assert_eq!(
        v.shed,
        Shed {
            background: true,
            reactive: true,
            cause: Some(Binding::MemoryPressure)
        }
    );
    assert!(
        v.message.contains("critical (kernel level 4)"),
        "{}",
        v.message
    );
}

#[test]
fn memory_pressure_warn_sheds_background_only_and_still_admits() {
    let mut governor = Governor::default();
    let (seen, _) = feed(&mut governor, Instant::now(), vec![input(Level::Warn); 3]);
    let v = seen.verdict;
    assert!(v.admit);
    assert_eq!(v.reason, Reason::Elevated);
    assert_eq!(
        v.shed,
        Shed {
            background: true,
            reactive: false,
            cause: Some(Binding::MemoryPressure)
        }
    );
}

#[test]
fn thrash_with_normal_pressure_refuses_and_names_the_compressor() {
    // The 2026-10-07 shape: the level lagged while the compressor ran out.
    let mut governor = Governor::default();
    let (seen, _) = feed(
        &mut governor,
        Instant::now(),
        vec![thrashing(Level::Normal); 3],
    );
    let v = seen.verdict;
    assert!(!v.admit, "{v:?}");
    assert_eq!(v.binding, Some(Binding::CompressorThrash));
    assert!(v.shed.background && v.shed.reactive);
    assert!(
        v.message.contains("compressor is thrashing"),
        "{}",
        v.message
    );
    assert!(
        v.message.contains("+4 thrash wakeups") && v.message.contains("+120 pressure swapouts"),
        "the values travel with the reason: {}",
        v.message
    );
    assert!(v.message.contains("normal (kernel level 1)"));
}

#[test]
fn replayed_rising_counters_raise_thrash_and_the_verdict_refuses_on_it() {
    // Four rising samples: the sensor's own three-sample rule, then ours.
    let rising = [(0, 0), (1, 10), (2, 20), (3, 30)];
    let at = replay(&rising, Level::Normal, 100, 105);
    assert!(at.compressor_thrash, "the replay must raise the flag");
    let mut governor = Governor::default();
    let (seen, _) = feed(&mut governor, Instant::now(), vec![at; 3]);
    assert!(!seen.verdict.admit);
    assert_eq!(seen.verdict.binding, Some(Binding::CompressorThrash));
    // A quiet replay does not.
    let quiet = replay(&[(0, 0), (0, 0), (0, 0), (0, 0)], Level::Normal, 100, 105);
    assert!(!quiet.compressor_thrash);
    let (seen, _) = feed(&mut Governor::default(), Instant::now(), vec![quiet; 6]);
    assert!(seen.verdict.admit && seen.verdict.shed == Shed::default());
}

#[test]
fn a_tier_is_entered_after_three_samples_and_left_after_five() {
    let mut governor = Governor::default();
    let t0 = Instant::now();
    let (two, t) = feed(&mut governor, t0, vec![input(Level::Critical); 2]);
    assert!(two.verdict.admit, "two samples are not sustained");
    let (three, t) = feed(&mut governor, t, vec![input(Level::Critical)]);
    assert!(!three.verdict.admit, "the third enters the tier");
    let (four_clear, t) = feed(&mut governor, t, vec![input(Level::Normal); 4]);
    assert!(
        !four_clear.verdict.admit,
        "four clear samples do not leave it"
    );
    let (fifth, _) = feed(&mut governor, t, vec![input(Level::Normal)]);
    assert!(fifth.verdict.admit && fifth.verdict.shed == Shed::default());
}

#[test]
fn a_level_flapping_at_the_threshold_neither_trips_nor_releases_the_verdict() {
    let t0 = Instant::now();
    // Flapping around critical from clear: never three in a row.
    let mut governor = Governor::default();
    let flap = (0..60).map(|i| {
        if i % 2 == 0 {
            input(Level::Critical)
        } else {
            input(Level::Normal)
        }
    });
    let (seen, _) = feed(&mut governor, t0, flap);
    assert!(
        seen.verdict.admit && seen.verdict.shed == Shed::default(),
        "{seen:?}"
    );

    // Flapping around warn from clear: no shedding either.
    let mut governor = Governor::default();
    let flap = (0..60).map(|i| {
        if i % 2 == 0 {
            input(Level::Warn)
        } else {
            input(Level::Normal)
        }
    });
    let (seen, _) = feed(&mut governor, t0, flap);
    assert!(seen.verdict.shed == Shed::default());

    // Once severe is held, a flap (critical / normal) does not release it.
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    let flap = (0..60).map(|i| {
        if i % 2 == 0 {
            input(Level::Normal)
        } else {
            input(Level::Critical)
        }
    });
    let (seen, _) = feed(&mut governor, t, flap);
    assert!(!seen.verdict.admit, "held across the flap");

    // Critical/warn alternating from clear enters elevated, never severe.
    let mut governor = Governor::default();
    let flap = (0..60).map(|i| {
        if i % 2 == 0 {
            input(Level::Warn)
        } else {
            input(Level::Critical)
        }
    });
    let (seen, _) = feed(&mut governor, t0, flap);
    assert_eq!(seen.verdict.tier, Tier::Elevated);
    assert!(seen.verdict.admit);
}

#[test]
fn stale_recent_governs_to_exactly_120_seconds_and_older_fails_open() {
    // Replayed: a critical, thrashing snapshot written at second 100.
    let rising = [(0, 0), (1, 10), (2, 20), (3, 30)];
    let t0 = Instant::now();
    let mut governor = Governor::default();
    let fresh = replay(&rising, Level::Critical, 100, 105);
    let (_, _) = feed(&mut governor, t0, vec![fresh; 3]);

    // Exactly 120 s old: stale-recent, still governing, with the warning.
    let at_120 = replay(&rising, Level::Critical, 100, 220);
    assert_eq!(at_120.state, SensorState::StaleRecent);
    let (seen, _) = feed(&mut governor, t0 + 10 * SECOND, vec![at_120.clone()]);
    assert!(!seen.verdict.admit, "{:?}", seen.verdict);
    assert!(
        seen.verdict
            .warnings
            .iter()
            .any(|w| w.starts_with("stale 120s")),
        "{:?}",
        seen.verdict.warnings
    );

    // 120.001 s is stale-old: admitted with a warning, nothing shed.
    let mut over = at_120.clone();
    over.age_ms = Some(120_001);
    over.state = SensorState::from_age_ms(120_001);
    let (seen, _) = feed(&mut governor, t0 + 12 * SECOND, vec![over]);
    assert!(seen.verdict.admit);
    assert_eq!(seen.verdict.reason, Reason::SensorUnavailable);
    assert_eq!(seen.verdict.shed, Shed::default());
    assert!(!seen.verdict.warnings.is_empty());

    // Dead (601 s) and a snapshot from before this boot: the same.
    let dead = replay(&rising, Level::Critical, 100, 701);
    assert_eq!(dead.state, SensorState::Dead);
    let (seen, _) = feed(&mut Governor::default(), t0, vec![dead; 4]);
    assert!(seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);
}

#[test]
fn a_sampler_that_stops_ticking_walks_the_verdict_out_of_governing() {
    let t0 = Instant::now();
    let mut governor = Governor::default();
    let (seen, last) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    assert!(!seen.verdict.admit);
    let last = last - 2 * SECOND;
    // 60 s on, no tick: stale-recent, still refusing, says so.
    let v = governor.verdict(last + 60 * SECOND);
    assert!(!v.admit);
    assert!(
        v.warnings.iter().any(|w| w.starts_with("stale 60s")),
        "{:?}",
        v.warnings
    );
    // 200 s on: stale-old, admitted with a warning.
    let v = governor.verdict(last + 200 * SECOND);
    assert!(v.admit && v.reason == Reason::SensorUnavailable, "{v:?}");
    // 700 s on: dead, still admitted.
    assert!(governor.verdict(last + 700 * SECOND).admit);
}

#[test]
fn the_clock_going_backwards_changes_nothing() {
    let t0 = Instant::now() + 100 * SECOND;
    let mut governor = Governor::default();
    let (_, next) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    // An observation dated before the previous one is clamped to it.
    let earlier = t0 - 50 * SECOND;
    let seen = governor.observe(earlier, input(Level::Critical));
    assert!(!seen.verdict.admit);
    assert!(governor.report(earlier).refusing_for_s.unwrap() < 5);
    // Asking the verdict at an earlier time ages nothing negative.
    let v = governor.verdict(earlier);
    assert_eq!(v.age_ms, Some(0));
    let _ = next;
    // A snapshot dated after now has no age, so the sensor is dead: fail open.
    let future = replay(&[(0, 0)], Level::Critical, 500, 100);
    assert_eq!(future.state, SensorState::Dead);
    assert!(
        Governor::instant(Instant::now(), future)
            .verdict(Instant::now())
            .admit
    );
}

#[test]
fn refusal_raises_its_notice_at_thirty_minutes_and_not_at_twenty_nine_fifty_nine() {
    let t0 = Instant::now();
    let mut governor = Governor::default();
    let (_, _) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    // The third sample (t0 + 4 s) is the first refusing one.
    let since = t0 + 4 * SECOND;
    let just_under = governor.observe(
        since + REFUSAL_NOTICE_AFTER - SECOND,
        input(Level::Critical),
    );
    assert!(!just_under.notice_raised, "29:59");
    assert!(
        !governor
            .report(since + REFUSAL_NOTICE_AFTER - SECOND)
            .notice
    );
    let exactly = governor.observe(since + REFUSAL_NOTICE_AFTER, input(Level::Critical));
    assert!(exactly.notice_raised, "30:00");
    let again = governor.observe(
        since + REFUSAL_NOTICE_AFTER + 2 * SECOND,
        input(Level::Critical),
    );
    assert!(!again.notice_raised, "raised once per run");
    assert!(
        governor
            .report(since + REFUSAL_NOTICE_AFTER + 2 * SECOND)
            .notice
    );
}

#[test]
fn a_refusal_never_silently_becomes_an_allow() {
    let t0 = Instant::now();
    let mut governor = Governor::default();
    let (_, _) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    // Four hours of continuous pressure, observed every minute: every
    // verdict refuses, and the notice stays up from minute 30.
    for minute in 1..=240u64 {
        let now = t0 + 4 * SECOND + Duration::from_secs(60 * minute);
        let seen = governor.observe(now, input(Level::Critical));
        assert!(!seen.verdict.admit, "minute {minute} became an allow");
        let report = governor.report(now);
        assert_eq!(report.notice, minute >= 30, "minute {minute}");
        assert!(
            admit_on(Site::PtySpawn, &report).is_err(),
            "minute {minute}"
        );
    }
    // Pressure clearing for five samples ends the run and the notice.
    let now = t0 + Duration::from_secs(60 * 241);
    let (released, _) = feed(&mut governor, now, vec![input(Level::Normal); 5]);
    assert!(released.verdict.admit);
    assert!(!governor.report(now + 10 * SECOND).notice);
    // A sensor that goes away mid-run admits, and says why — it is not the
    // quiet kind of allow.
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    let lost = Input {
        state: SensorState::Dead,
        age_ms: Some(700_000),
        ..input(Level::Critical)
    };
    let (seen, _) = feed(&mut governor, t, vec![lost]);
    assert!(seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);
    assert!(!seen.verdict.warnings.is_empty());
}

#[test]
fn only_a_person_admits_what_pressure_refuses_and_only_for_the_window() {
    let t0 = Instant::now();
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    let refused = admit_on(Site::CheckoutProbe, &governor.report(t)).unwrap_err();
    assert_eq!(refused.site, Site::CheckoutProbe);
    assert!(refused.message().contains("Admit anyway"));
    governor.grant_override(t);
    // The sensor keeps ticking while the override lives, as it does in the app.
    let tick = |governor: &mut Governor, at: Instant| {
        governor.observe(at, input(Level::Critical));
        governor.report(at)
    };
    let live = tick(&mut governor, t + 119 * SECOND);
    let admitted = admit_on(Site::PtySpawn, &live).unwrap();
    assert!(admitted.overridden);
    // The override does not stop shedding: it is for the launch, not the load.
    assert!(live.verdict.shed.reactive);
    let expired = tick(&mut governor, t + OVERRIDE_WINDOW);
    assert!(admit_on(Site::PtySpawn, &expired).is_err());
}

/// The app's "Admit anyway": a No, or a dialog that cannot be drawn, leaves
/// launches refused, and the question names what is binding.
#[test]
fn admit_anyway_changes_nothing_without_a_yes() {
    let _pressed = crate::sysload::inject_governor(input(Level::Critical));
    let asked = std::cell::RefCell::new(Vec::new());
    let answer = admit_anyway(&|title, question| {
        asked.borrow_mut().push(format!("{title} {question}"));
        false
    });
    assert!(
        answer.as_ref().is_err_and(|e| e.contains("Not admitted")),
        "{answer:?}"
    );
    let asked = asked.into_inner();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].contains("critical"), "{asked:?}");
    assert!(admit(Site::PtySpawn, "/nonexistent").is_err());
}

#[test]
fn switching_launch_refusal_off_admits_but_keeps_shedding_and_says_so() {
    let mut governor = Governor::default();
    let ungated = Input {
        govern_launches: false,
        ..input(Level::Critical)
    };
    let (seen, _) = feed(&mut governor, Instant::now(), vec![ungated; 3]);
    assert!(seen.verdict.admit);
    assert_eq!(seen.verdict.reason, Reason::LaunchGateOff);
    assert!(seen.verdict.shed.reactive && seen.verdict.shed.background);
    assert!(seen
        .verdict
        .warnings
        .iter()
        .any(|w| w.contains("switched off")));
}

#[test]
fn an_ungoverned_process_platform_or_switch_admits_without_shedding() {
    let off = Input {
        enabled: false,
        ..input(Level::Critical)
    };
    let (seen, _) = feed(&mut Governor::default(), Instant::now(), vec![off; 4]);
    assert!(seen.verdict.admit && seen.verdict.reason == Reason::SwitchedOff);
    assert_eq!(seen.verdict.shed, Shed::default());

    let linux = Input {
        platform: Platform::Advise,
        ..input(Level::Critical)
    };
    let (seen, _) = feed(&mut Governor::default(), Instant::now(), vec![linux; 4]);
    assert!(seen.verdict.admit && seen.verdict.reason == Reason::NotGoverned);

    let unreadable = Input {
        level: None,
        ..input(Level::Critical)
    };
    let (seen, _) = feed(
        &mut Governor::default(),
        Instant::now(),
        vec![unreadable; 4],
    );
    assert!(seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);

    // No sample yet: fail open. Where this platform is governed (macOS) the
    // sensor that has not run is said so, with a warning; Linux is advised on
    // and never governed (`Platform::Advise`), so there it admits as not
    // governed, with nothing to warn about, exactly like the input above.
    let v = Governor::default().verdict(Instant::now());
    if Platform::current() == Platform::Governed {
        assert!(
            v.admit && v.reason == Reason::SensorUnavailable && !v.warnings.is_empty(),
            "{v:?}"
        );
    } else {
        assert!(v.admit && v.reason == Reason::NotGoverned, "{v:?}");
    }
    // This test process runs no governor at all.
    assert_eq!(report().verdict.reason, Reason::NotGoverned);
    assert_eq!(shed(), Shed::default());
}

#[test]
fn concurrent_admits_each_agree_with_the_verdict_they_read() {
    let governor = Arc::new(Mutex::new(Governor::default()));
    let t0 = Instant::now();
    feed(
        &mut governor.lock().unwrap(),
        t0,
        vec![input(Level::Critical); 3],
    );
    let feeder = {
        let governor = governor.clone();
        std::thread::spawn(move || {
            for i in 0..400u64 {
                governor
                    .lock()
                    .unwrap()
                    .observe(t0 + Duration::from_millis(10 * i), input(Level::Critical));
            }
        })
    };
    let admitters: Vec<_> = (0..8)
        .map(|_| {
            let governor = governor.clone();
            std::thread::spawn(move || {
                let mut refused = 0;
                for _ in 0..400 {
                    let report = governor.lock().unwrap().report(Instant::now());
                    let decision = admit_on(Site::PtySpawn, &report);
                    assert_eq!(decision.is_ok(), report.verdict.admit);
                    refused += usize::from(decision.is_err());
                }
                refused
            })
        })
        .collect();
    feeder.join().unwrap();
    let refused: usize = admitters.into_iter().map(|t| t.join().unwrap()).sum();
    assert_eq!(refused, 8 * 400, "sustained pressure admitted a launch");
}

#[test]
fn a_decision_is_recorded_in_the_ledger_with_its_binding_and_value() {
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path().to_str().unwrap();
    {
        let _pressed = inject(input(Level::Critical));
        let refused = admit(Site::CheckoutProbe, path).unwrap_err();
        assert!(refused
            .verdict
            .message
            .contains("critical (kernel level 4)"));
    }
    {
        let _quiet = inject(input(Level::Normal));
        admit(Site::PtySpawn, path).unwrap();
    }
    {
        let _blind = inject(Input {
            state: SensorState::Dead,
            age_ms: Some(900_000),
            ..input(Level::Critical)
        });
        let admitted = admit(Site::EnsureRoom, path).unwrap();
        assert!(admitted.warning.is_some());
    }
    let events = crate::ledger::tail(path, 0, 20).unwrap();
    let actions: Vec<&str> = events.iter().map(|e| e.action.as_str()).collect();
    assert_eq!(
        actions,
        [
            "host_load.refuse",
            "host_load.admit",
            "host_load.sensor_unavailable"
        ]
    );
    let refusal = &events[0];
    assert_eq!(refusal.outcome, "blocked");
    let detail = refusal.detail_json.as_deref().unwrap();
    assert!(
        detail.contains("memory_pressure") && detail.contains("checkout_probe"),
        "{detail}"
    );
}

/// A reader whose writer stalled rereads one record every tick. One critical
/// sample read many times is still one sample: it must not enter the tier
/// three samples enter, and the stale walk still fails it open.
#[test]
fn one_sample_reread_never_trips_the_hysteresis() {
    let t0 = Instant::now();
    let mut governor = Governor::default();
    governor.observe(t0, input(Level::Critical));
    for tick in 1..=10u64 {
        let reread = Input {
            state: SensorState::StaleRecent,
            age_ms: Some(tick * 2000),
            ..input(Level::Critical)
        };
        let seen = governor.observe_repeat(t0 + SECOND * (2 * tick) as u32, reread);
        assert!(seen.verdict.admit, "tick {tick}: {:?}", seen.verdict);
        assert_eq!(seen.verdict.tier, Tier::Clear, "tick {tick}");
    }
    // Two genuinely new critical samples make three: entered.
    let (seen, _) = feed(
        &mut governor,
        t0 + 30 * SECOND,
        vec![input(Level::Critical); 2],
    );
    assert!(!seen.verdict.admit, "{:?}", seen.verdict);
    // While refusing, a reread keeps the tier and the refusal clock running.
    let reread = governor.observe_repeat(t0 + 40 * SECOND, input(Level::Critical));
    assert!(!reread.verdict.admit);
    assert!(governor.report(t0 + 40 * SECOND).refusing_for_s.is_some());
    // And a reread the stale walk made ungovernable fails open.
    let old = Input {
        state: SensorState::StaleOld,
        age_ms: Some(130_000),
        ..input(Level::Critical)
    };
    let seen = governor.observe_repeat(t0 + 170 * SECOND, old);
    assert!(seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);
}

/// A sampler that stops ticking mid-refusal walks the verdict to "sensor
/// unavailable": the report must not keep saying launches have been refused
/// for ever-longer, nor keep the 30-minute notice up beside an admit.
#[test]
fn a_stopped_sampler_ends_the_refusal_run_in_the_report() {
    let t0 = Instant::now();
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    let later = t + REFUSAL_NOTICE_AFTER;
    assert!(
        governor
            .observe(later, input(Level::Critical))
            .notice_raised
    );
    assert!(governor.report(later).notice);
    let quiet = governor.report(later + 200 * SECOND);
    assert!(quiet.verdict.admit, "{:?}", quiet.verdict);
    assert_eq!(quiet.refusing_for_s, None);
    assert!(!quiet.notice);
}

/// Hysteresis is symmetric: a run enters the lowest tier it held throughout
/// and leaves to the highest. Leaving severe on four warn samples and a clear
/// one lands on elevated (background still shed), not on clear; and the tier
/// entered carries the binding of the sample that set it.
#[test]
fn a_run_leaves_to_the_highest_tier_it_held_and_enters_with_its_binding() {
    let t0 = Instant::now();
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    let mut run = vec![input(Level::Warn); 4];
    run.push(input(Level::Normal));
    let (seen, _) = feed(&mut governor, t, run);
    assert!(seen.verdict.admit);
    assert_eq!(seen.verdict.tier, Tier::Elevated, "{:?}", seen.verdict);
    assert!(seen.verdict.shed.background && !seen.verdict.shed.reactive);

    // Warn, critical, thrash: the run enters elevated, bound by the pressure
    // level that put it there — not by the compressor of the last sample.
    let mut governor = Governor::default();
    let (seen, _) = feed(
        &mut governor,
        t0,
        vec![
            input(Level::Warn),
            input(Level::Critical),
            thrashing(Level::Normal),
        ],
    );
    assert_eq!(seen.verdict.tier, Tier::Elevated);
    assert_eq!(seen.verdict.binding, Some(Binding::MemoryPressure));
}

/// The low-disk advisory (a skipped build-cache copy) is still only advice:
/// with one held, every gated site is admitted, the verdict is the healthy
/// one, and no deny binding names disk. Since owner instruction 2026-11-14 the
/// separate `disk` setting may refuse a launch, but only in `refuse` mode and
/// only below its severe threshold; `off` and `shed` keep the 2026-10-21
/// behaviour of never refusing on disk. The owner decision of 2026-10-21 is
/// recorded in `disk.rs` beside the new one.
#[test]
fn low_disk_advice_never_refuses_and_the_disk_setting_does_only_in_refuse_mode() {
    let repo = tempfile::tempdir().unwrap();
    let repo_path = repo.path().to_str().unwrap();
    let low = Advisory::LowDisk(LowDisk {
        cause: crate::sysload::LowDiskCause::BelowFloor,
        free_bytes: Some(1 << 30),
        floor_bytes: crate::sysload::LOW_DISK_FLOOR,
        cap_bytes: None,
        skipped: vec!["node_modules".to_string()],
    });
    note_launch_advisory(repo_path, Some(low.clone()));
    let report = report();
    assert_eq!(report.advisory, Some(low));
    for site in Site::ALL {
        let admitted = admit_on(site, &report);
        assert!(admitted.is_ok(), "low disk refused {}", site.name());
    }
    assert!(report.verdict.admit);
    assert_eq!(report.verdict.binding, None);
    // A pressure deny is unchanged beside it: compressor_thrash still refuses.
    let mut governor = Governor::default();
    let (seen, _) = feed(
        &mut governor,
        Instant::now(),
        vec![thrashing(Level::Normal); 3],
    );
    assert!(!seen.verdict.admit);
    assert_eq!(seen.verdict.binding, Some(Binding::CompressorThrash));
    note_launch_advisory(repo_path, None);
    assert_eq!(crate::sysload::governor_report().advisory, None);

    // The disk setting: 1 GiB free is below the default severe threshold.
    use crate::sysload::InputMode;
    let starved = |mode| {
        let mut input = input(Level::Normal);
        input.readings.free_disk = Reading::Value(1 << 30);
        input.thresholds.disk.mode = mode;
        let mut governor = Governor::default();
        feed(&mut governor, Instant::now(), vec![input; 3])
            .0
            .verdict
    };
    for mode in [InputMode::Off, InputMode::Shed] {
        let verdict = starved(mode);
        for site in Site::ALL {
            let report = GovernorReport {
                verdict: verdict.clone(),
                ..GovernorReport::ungoverned()
            };
            assert!(
                admit_on(site, &report).is_ok(),
                "{mode:?} refused {}",
                site.name()
            );
        }
    }
    let refused = starved(InputMode::Refuse);
    assert!(!refused.admit);
    assert_eq!(refused.binding, Some(Binding::LowDisk));
}

// ---- adversarial W4-L3 (adv-w4l3) ----

fn adv_low() -> Advisory {
    Advisory::LowDisk(LowDisk {
        cause: crate::sysload::LowDiskCause::BelowFloor,
        free_bytes: Some(1 << 30),
        floor_bytes: crate::sysload::LOW_DISK_FLOOR,
        cap_bytes: None,
        skipped: vec!["node_modules".to_string()],
    })
}

fn adv_advisory_events(path: &str) -> usize {
    crate::ledger::tail(path, 0, 5000)
        .unwrap()
        .iter()
        .filter(|e| e.action == "host_load.advisory")
        .count()
}

/// Attack 5: a low launch followed by a fine one clears the live advisory,
/// but the ledger keeps the low one.
#[test]
fn adv_a_cleared_advisory_is_still_in_the_ledger() {
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path().to_str().unwrap();
    note_launch_advisory(path, Some(adv_low()));
    note_launch_advisory(path, None);
    assert_eq!(report().advisory, None);
    assert_eq!(adv_advisory_events(path), 1);
}

/// Attack 5: the advisory slot is one for the process, not per repository, so
/// a fine launch in repository B hides repository A's low disk.
#[test]
fn adv_one_repos_clean_launch_does_not_hide_anothers_advisory() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    note_launch_advisory(a.path().to_str().unwrap(), Some(adv_low()));
    note_launch_advisory(b.path().to_str().unwrap(), None);
    assert!(
        report().advisory.is_some(),
        "repository B's clean launch cleared repository A's advisory"
    );
}

/// Attack 5: 1000 launches at low disk give a bounded number of events.
#[test]
fn adv_a_thousand_low_disk_launches_do_not_write_a_thousand_events() {
    let repo = tempfile::tempdir().unwrap();
    let path = repo.path().to_str().unwrap();
    for _ in 0..1000 {
        note_launch_advisory(path, Some(adv_low()));
    }
    let events = adv_advisory_events(path);
    assert!(
        events <= 100,
        "{events} host_load.advisory events for 1000 identical launches"
    );
}

// ── The session cap: a launch is refused on how many agents already run. ──

use crate::tool_config::HostLoadSessions;

fn clear_report() -> GovernorReport {
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, Instant::now(), vec![input(Level::Normal); 3]);
    governor.report(t)
}

fn elevated_report() -> GovernorReport {
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, Instant::now(), vec![input(Level::Warn); 3]);
    let report = governor.report(t);
    assert_eq!(report.verdict.tier, Tier::Elevated, "{:?}", report.verdict);
    assert!(report.verdict.admit);
    report
}

fn critical_report() -> GovernorReport {
    let mut governor = Governor::default();
    let (_, t) = feed(
        &mut governor,
        Instant::now(),
        vec![input(Level::Critical); 3],
    );
    governor.report(t)
}

fn launch(report: &GovernorReport, sessions: u32, token: &mut bool) -> Result<Admitted, Refused> {
    admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        report,
        &SessionReading::Count(sessions),
        &HostLoadSessions::default(),
        &mut |_, _| std::mem::take(token),
    )
}

#[test]
fn the_session_caps_default_to_96_128_and_48() {
    let caps = HostLoadSessions::default();
    assert_eq!(
        (caps.warn_at, caps.refuse_at, caps.elevated_refuse_above),
        (96, 128, 48)
    );
}

#[test]
fn fifty_and_hundred_sessions_admit_under_normal_load_while_128_refuses() {
    let report = clear_report();
    let mut none = false;
    let at_50 = launch(&report, 50, &mut none).unwrap();
    assert_eq!(at_50.warning, None);
    let below = launch(&report, 95, &mut none).unwrap();
    assert_eq!(below.warning, None);
    let warned = launch(&report, 96, &mut none).unwrap();
    assert!(
        warned
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("96 live agent sessions")),
        "{warned:?}"
    );
    let at_100 = launch(&report, 100, &mut none).unwrap();
    assert!(
        at_100
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("100 live agent sessions")),
        "{at_100:?}"
    );
    assert!(launch(&report, 127, &mut none).is_ok());

    let refused = launch(&report, 128, &mut none).unwrap_err();
    assert_eq!(refused.verdict.reason, Reason::SessionCap);
    assert!(!refused.verdict.admit);
    let message = refused.message();
    assert!(message.contains("128 live agent sessions"), "{message}");
    assert!(message.contains("limit of 128"), "{message}");
    assert!(message.contains("Admit anyway"), "{message}");
}

#[test]
fn more_than_48_sessions_are_refused_once_memory_is_elevated() {
    let elevated = elevated_report();
    let mut none = false;
    assert!(launch(&elevated, 48, &mut none).is_ok());
    let refused = launch(&elevated, 49, &mut none).unwrap_err();
    let message = refused.message();
    assert!(message.contains("49 live agent sessions"), "{message}");
    assert!(message.contains("above 48"), "{message}");
    assert!(message.contains("memory"), "{message}");
    // The same 49 on a healthy host are not refused.
    assert!(launch(&clear_report(), 49, &mut none).is_ok());
}

#[test]
fn a_persons_session_override_admits_exactly_one_launch() {
    let report = clear_report();
    let mut token = true;
    let first = launch(&report, 130, &mut token).unwrap();
    assert!(first.overridden);
    assert!(
        first
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("override")),
        "{first:?}"
    );
    assert!(!token, "the override was consumed");
    assert!(
        launch(&report, 130, &mut token).is_err(),
        "the next launch is refused again"
    );
}

#[test]
fn the_session_override_is_one_launch_each_site_passing_once_within_a_minute() {
    let t = Instant::now();
    let mut governor = Governor::default();
    assert!(
        !governor.take_session_override(Site::CheckoutProbe, "/a", t),
        "nothing was granted"
    );
    governor.grant_session_override(t);
    assert!(governor.take_session_override(Site::CheckoutProbe, "/a", t));
    assert!(governor.take_session_override(Site::EnsureRoom, "/a", t + SECOND));
    assert!(governor.take_session_override(Site::PtySpawn, "/a", t + 2 * SECOND));
    assert!(governor.take_session_override(Site::AgentSpawn, "/a", t + 2 * SECOND));
    // One launch asks each site once: a second ask is another launch.
    for site in Site::ALL {
        assert!(
            !governor.take_session_override(site, "/a", t + 3 * SECOND),
            "{site:?} passed twice"
        );
    }
}

#[test]
fn the_session_override_is_for_one_repository_and_ends_a_minute_after_it_was_used() {
    let t = Instant::now();
    let mut governor = Governor::default();
    governor.grant_session_override(t);
    assert!(governor.take_session_override(Site::CheckoutProbe, "/a", t));
    assert!(
        !governor.take_session_override(Site::EnsureRoom, "/b", t + SECOND),
        "another repository is another launch"
    );
    assert!(
        !governor.take_session_override(Site::EnsureRoom, "/a", t + SESSION_LAUNCH_GRACE + SECOND),
        "the launch's steps are not unbounded in time"
    );
}

// Reaches the repository through a Unix symlink.
#[cfg(unix)]
#[test]
fn the_session_override_names_a_repository_by_its_real_path() {
    let temp = tempfile::tempdir().unwrap();
    let real = temp.path().join("repo");
    std::fs::create_dir(&real).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let t = Instant::now();
    let mut governor = Governor::default();
    governor.grant_session_override(t);
    let real_text = real.to_string_lossy().into_owned();
    assert!(governor.take_session_override(Site::CheckoutProbe, &real_text, t));
    assert!(
        governor.take_session_override(Site::EnsureRoom, &link.to_string_lossy(), t),
        "a symlink to it is the same repository"
    );
    assert!(
        governor.take_session_override(Site::PtySpawn, &format!("{real_text}/"), t),
        "a trailing slash is the same repository"
    );

    // A path that cannot be resolved falls back to its trimmed spelling.
    let mut governor = Governor::default();
    governor.grant_session_override(t);
    assert!(governor.take_session_override(Site::CheckoutProbe, "/no/such/repo/", t));
    assert!(governor.take_session_override(Site::EnsureRoom, "/no/such/repo", t));
    assert!(!governor.take_session_override(Site::PtySpawn, "/no/such/other", t));
}

#[test]
fn an_override_nobody_used_expires() {
    let t = Instant::now();
    let mut governor = Governor::default();
    governor.grant_session_override(t);
    assert!(
        !governor.take_session_override(Site::CheckoutProbe, "/a", t + SESSION_OVERRIDE_EXPIRY),
        "a click with no launch does not linger"
    );
    governor.grant_session_override(t);
    assert!(governor.take_session_override(
        Site::CheckoutProbe,
        "/a",
        t + SESSION_OVERRIDE_EXPIRY - SECOND
    ));
}

#[test]
fn the_session_count_is_scanned_once_for_the_calls_of_one_launch() {
    let t = Instant::now();
    let mut cache = None;
    let scans = std::cell::Cell::new(0);
    let mut scan = || {
        scans.set(scans.get() + 1);
        SessionReading::Count(40 + scans.get())
    };
    assert_eq!(
        read_sessions_cached(&mut cache, t, &mut scan),
        SessionReading::Count(41)
    );
    assert_eq!(
        read_sessions_cached(&mut cache, t + 2 * SECOND, &mut scan),
        SessionReading::Count(41),
        "the second and third admit of a launch reuse the count"
    );
    assert_eq!(scans.get(), 1);
    assert_eq!(
        read_sessions_cached(&mut cache, t + SESSION_COUNT_TTL, &mut scan),
        SessionReading::Count(42),
        "a later launch counts again"
    );
}

#[test]
fn an_unreadable_session_count_is_not_cached() {
    let t = Instant::now();
    let mut cache = None;
    let scans = std::cell::Cell::new(0);
    let mut scan = || {
        scans.set(scans.get() + 1);
        if scans.get() == 1 {
            SessionReading::Unreadable("no process table".into())
        } else {
            SessionReading::Count(3)
        }
    };
    assert!(matches!(
        read_sessions_cached(&mut cache, t, &mut scan),
        SessionReading::Unreadable(_)
    ));
    assert_eq!(
        read_sessions_cached(&mut cache, t, &mut scan),
        SessionReading::Count(3)
    );
}

#[test]
fn the_real_counting_function_counts_every_session_and_reports_a_failed_scan() {
    assert_eq!(count_sessions(Ok(vec![(); 56])), SessionReading::Count(56));
    assert_eq!(
        count_sessions::<()>(Ok(Vec::new())),
        SessionReading::Count(0)
    );
    assert_eq!(
        count_sessions::<()>(Err("table unreadable".into())),
        SessionReading::Unreadable("table unreadable".into())
    );
}

#[test]
fn the_session_override_does_not_admit_what_pressure_refuses_and_pressure_overrides_do_not_admit_sessions(
) {
    let mut token = true;
    assert!(
        launch(&critical_report(), 5, &mut token).is_err(),
        "pressure still refuses"
    );
    assert!(token, "and the override was not spent on it");

    // "Admit anyway" for pressure does not lift the session cap.
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, Instant::now(), vec![input(Level::Normal); 3]);
    governor.grant_override(t);
    let report = governor.report(t);
    assert!(report.override_remaining_s.is_some());
    let mut none = false;
    assert!(launch(&report, 140, &mut none).is_err());
}

#[test]
fn an_unreadable_session_count_does_not_refuse_on_count_and_says_so() {
    let admitted = admit_with_sessions(
        Site::PtySpawn,
        "/repo",
        &clear_report(),
        &SessionReading::Unreadable("the process table could not be read".into()),
        &HostLoadSessions::default(),
        &mut |_, _| false,
    )
    .unwrap();
    let warning = admitted.warning.expect("said");
    assert!(warning.contains("could not be read"), "{warning}");
    assert!(warning.contains("not refused on count"), "{warning}");
    // Pressure is still judged on its own.
    assert!(admit_with_sessions(
        Site::PtySpawn,
        "/repo",
        &critical_report(),
        &SessionReading::Unreadable("x".into()),
        &HostLoadSessions::default(),
        &mut |_, _| false,
    )
    .is_err());
}

#[test]
fn a_dead_sensor_still_admits_and_the_session_cap_still_applies() {
    let mut governor = Governor::default();
    let lost = Input {
        state: SensorState::Dead,
        age_ms: Some(700_000),
        ..input(Level::Critical)
    };
    let (seen, t) = feed(&mut governor, Instant::now(), vec![lost; 3]);
    assert!(seen.verdict.admit);
    let report = governor.report(t);
    let mut none = false;
    assert!(
        launch(&report, 10, &mut none).is_ok(),
        "fail open on the sensor, as before"
    );
    assert!(
        launch(&report, 128, &mut none).is_err(),
        "the count is read by the process scan, not the sensor"
    );
    assert!(
        launch(&report, 60, &mut none).is_ok(),
        "no memory reading, so no memory-tier rule"
    );
}

#[test]
fn stored_session_caps_keep_defaults_for_what_is_missing_or_unusable() {
    let caps = HostLoadSessions::from_stored(serde_json::json!({"refuse_at": 160}));
    assert_eq!(
        (caps.warn_at, caps.refuse_at, caps.elevated_refuse_above),
        (96, 160, 48)
    );
    let bad = HostLoadSessions::from_stored(serde_json::json!({"warn_at": "many", "refuse_at": 0}));
    assert_eq!(bad, HostLoadSessions::default());
    let crossed =
        HostLoadSessions::from_stored(serde_json::json!({"warn_at": 190, "refuse_at": 40}));
    assert!(crossed.warn_at <= crossed.refuse_at, "{crossed:?}");
    // Custom lower caps enforce stricter limits for smaller laptops.
    let small_laptop = HostLoadSessions::from_stored(serde_json::json!({
        "warn_at": 16,
        "refuse_at": 24,
        "elevated_refuse_above": 12
    }));
    let report = clear_report();
    assert!(admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &report,
        &SessionReading::Count(24),
        &small_laptop,
        &mut |_, _| false,
    )
    .is_err());
}

#[test]
fn dynamic_telemetry_ceilings_admit_50_and_100_sessions_on_high_memory_hosts() {
    use crate::sysload::{derive_profile, ProfileChoice};
    use crate::tool_config::{resolve_host_load_sessions, MAX_DYNAMIC_SESSION_REFUSE_AT};

    const GIB: u64 = 1 << 30;
    let workstation = derive_profile(Reading::Value(64 * GIB), Some(16), ProfileChoice::Auto);
    let caps = resolve_host_load_sessions(&HostLoadSessions::default(), &workstation);
    assert_eq!(
        (caps.warn_at, caps.refuse_at, caps.elevated_refuse_above),
        (96, MAX_DYNAMIC_SESSION_REFUSE_AT, 64)
    );

    let clear = clear_report();
    let elevated = elevated_report();
    let mut none = false;

    // High-memory workstation admits 50 (no warning) and 100 (warning) sessions,
    // and still enforces the 128 hard ceiling and the 64 elevated-pressure cap.
    let at_50 = admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &clear,
        &SessionReading::Count(50),
        &caps,
        &mut |_, _| std::mem::take(&mut none),
    )
    .expect("64 GiB host should admit 50 sessions");
    assert_eq!(at_50.warning, None);

    let at_100 = admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &clear,
        &SessionReading::Count(100),
        &caps,
        &mut |_, _| std::mem::take(&mut none),
    )
    .expect("64 GiB host should admit 100 sessions");
    assert!(
        at_100
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("100 live agent sessions")),
        "{at_100:?}"
    );

    let at_128 = admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &clear,
        &SessionReading::Count(128),
        &caps,
        &mut |_, _| std::mem::take(&mut none),
    )
    .expect_err("128 sessions must be refused at the dynamic ceiling");
    assert_eq!(at_128.verdict.reason, Reason::SessionCap);

    // Under elevated memory pressure, >64 sessions are refused immediately.
    assert!(admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &elevated,
        &SessionReading::Count(64),
        &caps,
        &mut |_, _| std::mem::take(&mut none),
    )
    .is_ok());
    assert!(admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &elevated,
        &SessionReading::Count(65),
        &caps,
        &mut |_, _| std::mem::take(&mut none),
    )
    .is_err());

    // Even a 256 GiB / 64-core host is clamped at 128.
    let huge = derive_profile(Reading::Value(256 * GIB), Some(64), ProfileChoice::Auto);
    let huge_caps = HostLoadSessions::for_profile(&huge);
    assert_eq!(huge_caps.refuse_at, MAX_DYNAMIC_SESSION_REFUSE_AT);
}

#[test]
fn dynamic_telemetry_ceilings_stay_conservative_on_compact_standard_low_cpu_and_unreadable_hosts() {
    use crate::sysload::{derive_profile, ProfileChoice};
    use crate::tool_config::resolve_host_load_sessions;

    const GIB: u64 = 1 << 30;
    let clear = clear_report();
    let elevated = elevated_report();

    // Compact 8 GiB laptop: refuse at 16, elevated refuse above 8.
    let compact = derive_profile(Reading::Value(8 * GIB), Some(8), ProfileChoice::Auto);
    let compact_caps = HostLoadSessions::for_profile(&compact);
    assert_eq!(
        (
            compact_caps.warn_at,
            compact_caps.refuse_at,
            compact_caps.elevated_refuse_above
        ),
        (12, 16, 8)
    );
    assert!(admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &clear,
        &SessionReading::Count(16),
        &compact_caps,
        &mut |_, _| false,
    )
    .is_err());
    assert!(admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &elevated,
        &SessionReading::Count(9),
        &compact_caps,
        &mut |_, _| false,
    )
    .is_err());

    // Standard 16 GiB laptop: refuse at 32, elevated refuse above 16.
    let standard = derive_profile(Reading::Value(16 * GIB), Some(8), ProfileChoice::Auto);
    let standard_caps = HostLoadSessions::for_profile(&standard);
    assert_eq!(
        (
            standard_caps.warn_at,
            standard_caps.refuse_at,
            standard_caps.elevated_refuse_above
        ),
        (24, 32, 16)
    );
    assert!(admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &clear,
        &SessionReading::Count(50),
        &standard_caps,
        &mut |_, _| false,
    )
    .is_err());

    // 64 GiB host with only 4 logical cores is bounded by cores * 8 = 32.
    let low_cpu = derive_profile(Reading::Value(64 * GIB), Some(4), ProfileChoice::Auto);
    let low_cpu_caps = HostLoadSessions::for_profile(&low_cpu);
    assert_eq!(low_cpu_caps.refuse_at, 32);

    // Unreadable physical memory fails closed to conservative default (36 / 48 / 24).
    let unreadable = derive_profile(
        Reading::Unavailable(crate::sysload::Why::Failed),
        Some(16),
        ProfileChoice::Auto,
    );
    let unreadable_caps = HostLoadSessions::for_profile(&unreadable);
    assert_eq!(unreadable_caps, HostLoadSessions::conservative_fallback());
    assert!(admit_with_sessions(
        Site::CheckoutProbe,
        "/repo",
        &clear,
        &SessionReading::Count(48),
        &unreadable_caps,
        &mut |_, _| false,
    )
    .is_err());

    // Explicit user override in tools.json takes precedence over host telemetry.
    let workstation = derive_profile(Reading::Value(64 * GIB), Some(16), ProfileChoice::Auto);
    let user_override = HostLoadSessions::from_stored(serde_json::json!({"refuse_at": 60}));
    let resolved = resolve_host_load_sessions(&user_override, &workstation);
    assert_eq!(resolved, user_override);
}

/// A test that is slow keeps the machine it injected: a cleanup it starts late must
/// not be held back because the full disk it was told of has gone stale.
#[test]
fn what_a_test_injects_holds_however_long_the_test_takes() {
    let full = Input {
        readings: crate::sysload::Readings {
            free_disk: Reading::Value(3 << 30),
            ..crate::sysload::Readings::calm()
        },
        ..input(Level::Critical)
    };
    let _full = inject(full);
    assert!(disk_remedy_due());
    let shed = shed();

    // As if the test had been slow for a minute.
    INJECTED.with(|slot| {
        let mut slot = slot.borrow_mut();
        let (at, _) = slot.as_mut().unwrap().1.last.as_mut().unwrap();
        *at -= 60 * SECOND;
        let late = Instant::now();
        assert!(!slot.as_ref().unwrap().1.disk_remedy_due(late));
    });
    assert!(disk_remedy_due());
    assert_eq!(super::shed(), shed);
}

/// A process with no governor repeats the verdict the app published, and only
/// while the hook would act on it; its own admission and shedding stay as they
/// were.
#[test]
fn a_process_without_a_governor_reports_the_published_verdict() {
    use crate::sysload::{PublishedVerdict, Why};
    let sensor = |state, level| SensorReport {
        state,
        age_ms: Some(30_000),
        level,
        enabled: Some(true),
        reason: None,
    };
    let snapshot = |tier, admit| {
        let mut snap = Snapshot::empty(clock(100), WriterIdentity::default(), true);
        snap.platform = Platform::Governed;
        snap.largest_foreign = Reading::Value(7);
        snap.verdict = Reading::Value(PublishedVerdict {
            tier,
            binding: (tier != Tier::Clear).then_some(Binding::Swap),
            admit,
            shed_background: tier != Tier::Clear,
            shed_reactive: tier == Tier::Severe,
        });
        snap
    };
    let fresh = sensor(SensorState::Fresh, Some(Level::Normal));

    for (tier, admit, reason) in [
        (Tier::Severe, false, Reason::Pressure),
        (Tier::Severe, true, Reason::LaunchGateOff),
        (Tier::Elevated, true, Reason::Elevated),
        (Tier::Clear, true, Reason::Healthy),
    ] {
        let snap = snapshot(tier, admit);
        let report = report_beside(&fresh, Some(&snap));
        let verdict = &report.verdict;
        assert_eq!(
            (verdict.tier, verdict.admit, verdict.reason),
            (tier, admit, reason)
        );
        assert_eq!(verdict.sensor, SensorState::Fresh);
        assert_eq!(verdict.shed.background, tier != Tier::Clear);
        assert_eq!(verdict.shed.reactive, tier == Tier::Severe);
        assert_eq!(verdict.shed.cause, verdict.binding);
        assert!(verdict.warnings.is_empty(), "{:?}", verdict.warnings);
        assert_eq!(report.largest_foreign, Some(7));
    }

    let severe = snapshot(Tier::Severe, false);
    let stale = sensor(SensorState::StaleRecent, Some(Level::Critical));
    let verdict = report_beside(&stale, Some(&severe)).verdict;
    assert_eq!(verdict.reason, Reason::Pressure);
    assert!(verdict.warnings[0].contains("stale 30s"), "{verdict:?}");

    // Clear beside a level nobody could read is unknown, not healthy.
    let unreadable = sensor(SensorState::Fresh, None);
    let verdict = report_beside(&unreadable, Some(&snapshot(Tier::Clear, true))).verdict;
    assert_eq!(verdict.reason, Reason::SensorUnavailable);

    // Nothing to act on is still "not governed".
    let mut off = severe.clone();
    off.enabled = false;
    let mut pending = severe.clone();
    pending.verdict = Reading::Unavailable(Why::NotYet);
    let mut advised = snapshot(Tier::Clear, true);
    advised.platform = Platform::Advise;
    let old = sensor(SensorState::StaleOld, Some(Level::Critical));
    let dead = sensor(SensorState::Dead, None);
    for (name, sensor, snap) in [
        ("stale-old", &old, Some(&severe)),
        ("dead", &dead, Some(&severe)),
        ("no snapshot", &fresh, None),
        ("switched off", &fresh, Some(&off)),
        ("no verdict yet", &fresh, Some(&pending)),
        ("a platform nothing governs", &fresh, Some(&advised)),
    ] {
        let verdict = report_beside(sensor, snap).verdict;
        assert_eq!(verdict.reason, Reason::NotGoverned, "{name}");
        assert!(verdict.admit && verdict.tier == Tier::Clear, "{name}");
    }

    // This process still refuses and sheds nothing of its own.
    assert_eq!(report().verdict.reason, Reason::NotGoverned);
    assert_eq!(shed(), Shed::default());

    // Its own governor, when it has one, is asked first.
    let _own = inject(input(Level::Normal));
    let verdict = report_beside(&fresh, Some(&severe)).verdict;
    assert_eq!(verdict.reason, Reason::Healthy);
}

#[test]
fn admit_refuses_launches_above_configured_live_session_cap() {
    let serial = crate::test_support::env::env_serial();
    let cfg_dir = tempfile::tempdir().unwrap();
    let repo_dir = tempfile::tempdir().unwrap();
    let repo_str = repo_dir.path().to_string_lossy().into_owned();
    let tools_json = cfg_dir.path().join("tools.json");
    std::fs::write(
        &tools_json,
        r#"{"version":1,"host_load_sessions":{"warn_at":2,"refuse_at":4,"elevated_refuse_above":2}}"#,
    )
    .unwrap();
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &tools_json)
        .invalidating(crate::tool_config::invalidate_cache);

    let _pressure = inject(input(Level::Normal));

    // At the configured cap (4 live sessions), the real admit() call refuses.
    {
        let _sessions = override_session_reader(|| SessionReading::Count(4));
        let err = admit(Site::PtySpawn, &repo_str)
            .expect_err("admit must refuse when live sessions reach refuse_at");
        assert!(
            err.verdict.message.contains("4 live agent sessions"),
            "refusal should name the live session count: {}",
            err.verdict.message
        );
    }

    // Once the override drops, the test default (0 sessions) admits again.
    let admitted = admit(Site::PtySpawn, &repo_str)
        .expect("admit must succeed once live sessions drop back to default 0");
    assert!(admitted.warning.is_none(), "{admitted:?}");
}
