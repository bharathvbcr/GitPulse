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
    assert_eq!(names, ["checkout_probe", "ensure_room", "pty_spawn"]);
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

    // 120.001 s is stale-old: conservatively defers launches by default, nothing shed.
    let mut over = at_120.clone();
    over.age_ms = Some(120_001);
    over.state = SensorState::from_age_ms(120_001);
    let (seen, _) = feed(&mut governor, t0 + 12 * SECOND, vec![over.clone()]);
    assert!(!seen.verdict.admit);
    assert_eq!(seen.verdict.reason, Reason::SensorUnavailable);
    assert_eq!(seen.verdict.shed, Shed::default());
    assert!(!seen.verdict.warnings.is_empty());

    // Explicit opt-out (`FailOpen`) admits with a warning.
    let over_fail_open = over.with_sensor_degradation(SensorDegradationMode::FailOpen);
    let (seen, _) = feed(&mut governor, t0 + 14 * SECOND, vec![over_fail_open]);
    assert!(seen.verdict.admit);
    assert_eq!(seen.verdict.reason, Reason::SensorUnavailable);
    assert_eq!(seen.verdict.shed, Shed::default());

    // Dead (601 s) and a snapshot from before this boot: defer by default, admit on FailOpen.
    let dead = replay(&rising, Level::Critical, 100, 701);
    assert_eq!(dead.state, SensorState::Dead);
    let (seen, _) = feed(&mut Governor::default(), t0, vec![dead.clone(); 4]);
    assert!(!seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);
    let dead_fail_open = dead.with_sensor_degradation(SensorDegradationMode::FailOpen);
    let (seen, _) = feed(&mut Governor::default(), t0, vec![dead_fail_open; 4]);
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
    // 200 s on: stale-old, conservatively defers launches by default with a warning.
    let v = governor.verdict(last + 200 * SECOND);
    assert!(!v.admit && v.reason == Reason::SensorUnavailable, "{v:?}");
    assert_eq!(v.shed, Shed::default());
    // 700 s on: dead, still conservatively defers launches by default.
    let v = governor.verdict(last + 700 * SECOND);
    assert!(!v.admit && v.reason == Reason::SensorUnavailable, "{v:?}");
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
    // A snapshot dated after now has no age, so the sensor is dead: defers by default,
    // and fails open when explicitly configured.
    let future = replay(&[(0, 0)], Level::Critical, 500, 100);
    assert_eq!(future.state, SensorState::Dead);
    assert!(
        !Governor::instant(Instant::now(), future.clone())
            .verdict(Instant::now())
            .admit
    );
    assert!(
        Governor::instant(
            Instant::now(),
            future.with_sensor_degradation(SensorDegradationMode::FailOpen),
        )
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
    // A sensor that goes away mid-run defers launches by default and says why.
    let mut governor = Governor::default();
    let (_, t) = feed(&mut governor, t0, vec![input(Level::Critical); 3]);
    let lost = Input {
        state: SensorState::Dead,
        age_ms: Some(700_000),
        ..input(Level::Critical)
    };
    let (seen, _) = feed(&mut governor, t, vec![lost]);
    assert!(!seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);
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
        vec![unreadable.clone(); 4],
    );
    assert!(!seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);
    let unreadable_fail_open = unreadable.with_sensor_degradation(SensorDegradationMode::FailOpen);
    let (seen, _) = feed(
        &mut Governor::default(),
        Instant::now(),
        vec![unreadable_fail_open; 4],
    );
    assert!(seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);

    // No sample yet: on a governed platform the sensor that has not run defers
    // launches by default with a warning; on an advise/unavailable platform it
    // admits as NotGoverned.
    let v = Governor::default().verdict(Instant::now());
    if Platform::current() == Platform::Governed {
        assert!(
            !v.admit && v.reason == Reason::SensorUnavailable && !v.warnings.is_empty(),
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
        let refused = admit(Site::EnsureRoom, path).unwrap_err();
        assert_eq!(refused.verdict.reason, Reason::SensorUnavailable);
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
    // And a reread the stale walk made ungovernable conservatively defers launches
    // by default (and sheds nothing), while FailOpen admits.
    let old = Input {
        state: SensorState::StaleOld,
        age_ms: Some(130_000),
        ..input(Level::Critical)
    };
    let seen = governor.observe_repeat(t0 + 170 * SECOND, old.clone());
    assert!(!seen.verdict.admit && seen.verdict.reason == Reason::SensorUnavailable);
    assert_eq!(seen.verdict.shed, Shed::default());
    let seen_open = governor.observe_repeat(
        t0 + 172 * SECOND,
        old.with_sensor_degradation(SensorDegradationMode::FailOpen),
    );
    assert!(seen_open.verdict.admit && seen_open.verdict.reason == Reason::SensorUnavailable);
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
    assert!(!quiet.verdict.admit, "{:?}", quiet.verdict);
    assert_eq!(quiet.verdict.reason, Reason::SensorUnavailable);
    assert_eq!(quiet.refusing_for_s, None);
    assert!(!quiet.notice);

    // Explicit FailOpen opt-out admits while still ending the refusal run.
    let mut open_governor = Governor::default();
    let (_, t_open) = feed(
        &mut open_governor,
        t0,
        vec![input(Level::Critical).with_sensor_degradation(SensorDegradationMode::FailOpen); 3],
    );
    let later_open = t_open + REFUSAL_NOTICE_AFTER;
    assert!(
        open_governor
            .observe(
                later_open,
                input(Level::Critical).with_sensor_degradation(SensorDegradationMode::FailOpen),
            )
            .notice_raised
    );
    let quiet_open = open_governor.report(later_open + 200 * SECOND);
    assert!(quiet_open.verdict.admit, "{:?}", quiet_open.verdict);
    assert_eq!(quiet_open.refusing_for_s, None);
    assert!(!quiet_open.notice);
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
fn the_session_caps_default_to_36_48_and_24() {
    let caps = HostLoadSessions::default();
    assert_eq!(
        (caps.warn_at, caps.refuse_at, caps.elevated_refuse_above),
        (36, 48, 24)
    );
}

#[test]
fn thirty_six_sessions_warn_and_forty_eight_refuse_a_new_launch() {
    let report = clear_report();
    let mut none = false;
    let below = launch(&report, 35, &mut none).unwrap();
    assert_eq!(below.warning, None);
    let warned = launch(&report, 36, &mut none).unwrap();
    assert!(
        warned
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("36 live agent sessions")),
        "{warned:?}"
    );
    assert!(launch(&report, 47, &mut none).is_ok());

    let refused = launch(&report, 48, &mut none).unwrap_err();
    assert_eq!(refused.verdict.reason, Reason::SessionCap);
    assert!(!refused.verdict.admit);
    let message = refused.message();
    assert!(message.contains("48 live agent sessions"), "{message}");
    assert!(message.contains("limit of 48"), "{message}");
    assert!(message.contains("Admit anyway"), "{message}");
}

#[test]
fn more_than_24_sessions_are_refused_once_memory_is_elevated() {
    let elevated = elevated_report();
    let mut none = false;
    assert!(launch(&elevated, 24, &mut none).is_ok());
    let refused = launch(&elevated, 25, &mut none).unwrap_err();
    let message = refused.message();
    assert!(message.contains("25 live agent sessions"), "{message}");
    assert!(message.contains("above 24"), "{message}");
    assert!(message.contains("memory"), "{message}");
    // The same 25 on a healthy host are not refused.
    assert!(launch(&clear_report(), 25, &mut none).is_ok());
}

#[test]
fn a_persons_session_override_admits_exactly_one_launch() {
    let report = clear_report();
    let mut token = true;
    let first = launch(&report, 50, &mut token).unwrap();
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
        launch(&report, 50, &mut token).is_err(),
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
    assert!(launch(&report, 60, &mut none).is_err());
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
fn a_dead_sensor_defers_by_default_and_fail_open_still_applies_session_cap() {
    let mut governor = Governor::default();
    let lost = Input {
        state: SensorState::Dead,
        age_ms: Some(700_000),
        ..input(Level::Critical)
    };
    let (seen, _) = feed(&mut governor, Instant::now(), vec![lost.clone(); 3]);
    assert!(!seen.verdict.admit, "default DeferLaunches defers on Dead");
    assert_eq!(seen.verdict.reason, Reason::SensorUnavailable);
    assert_eq!(seen.verdict.shed, Shed::default());

    let mut governor_open = Governor::default();
    let lost_open = lost.with_sensor_degradation(SensorDegradationMode::FailOpen);
    let (seen, t) = feed(&mut governor_open, Instant::now(), vec![lost_open; 3]);
    assert!(seen.verdict.admit);
    let report = governor_open.report(t);
    let mut none = false;
    assert!(
        launch(&report, 10, &mut none).is_ok(),
        "fail open on the sensor when opted out"
    );
    assert!(
        launch(&report, 48, &mut none).is_err(),
        "the count is read by the process scan, not the sensor"
    );
    assert!(
        launch(&report, 30, &mut none).is_ok(),
        "no memory reading, so no memory-tier rule"
    );
}

#[test]
fn sensor_degradation_respects_govern_launches_off_and_override() {
    let t0 = Instant::now();
    let ungated_dead = Input {
        state: SensorState::Dead,
        age_ms: Some(900_000),
        govern_launches: false,
        ..input(Level::Normal)
    };
    let mut gov = Governor::default();
    let (seen, _) = feed(&mut gov, t0, vec![ungated_dead]);
    assert!(
        seen.verdict.admit,
        "switching govern_launches off admits even when sensor is dead"
    );
    assert_eq!(seen.verdict.reason, Reason::SensorUnavailable);

    // Override ("Admit anyway") admits launches even when sensor is unavailable.
    let mut gov2 = Governor::default();
    let dead = Input {
        state: SensorState::Dead,
        age_ms: Some(900_000),
        ..input(Level::Normal)
    };
    let (_, t1) = feed(&mut gov2, t0, vec![dead]);
    assert!(admit_on(Site::PtySpawn, &gov2.report(t1)).is_err());
    gov2.grant_override(t1);
    let admitted = admit_on(Site::PtySpawn, &gov2.report(t1)).unwrap();
    assert!(admitted.overridden);
}

#[test]
fn cross_platform_windows_pressure_and_priority_helpers_behave_deterministically() {
    use crate::sysload::probe::classify_windows_memory_pressure;
    use crate::sysload::procscan::windows_priority_transition;

    assert_eq!(
        classify_windows_memory_pressure(50, 8 << 30, 16 << 30),
        Level::Normal
    );
    assert_eq!(
        classify_windows_memory_pressure(82, 3 << 30, 16 << 30),
        Level::Warn
    );
    assert_eq!(
        classify_windows_memory_pressure(93, 1 << 30, 16 << 30),
        Level::Critical
    );
    // Low available physical memory triggers Critical even if memory_load lags.
    assert_eq!(
        classify_windows_memory_pressure(70, 1 << 30, 32 << 30),
        Level::Critical
    );

    const NORMAL: u32 = 0x0000_0020;
    const IDLE: u32 = 0x0000_0040;
    const BELOW_NORMAL: u32 = 0x0000_4000;
    assert_eq!(
        windows_priority_transition(NORMAL, true, None),
        Some(BELOW_NORMAL)
    );
    assert_eq!(windows_priority_transition(BELOW_NORMAL, true, None), None);
    assert_eq!(windows_priority_transition(IDLE, true, None), None);
    assert_eq!(
        windows_priority_transition(BELOW_NORMAL, false, Some(NORMAL)),
        Some(NORMAL)
    );
    assert_eq!(
        windows_priority_transition(NORMAL, false, Some(NORMAL)),
        None
    );
}

#[test]
fn linux_native_sensor_detection_reads_psi_and_cgroup_files() {
    use crate::sysload::probe::linux_pressure::has_native_pressure_sensor_in;

    let tmp = tempfile::tempdir().unwrap();
    let proc_root = tmp.path().join("proc");
    let cgroup_root = tmp.path().join("cgroup");
    std::fs::create_dir_all(&proc_root).unwrap();
    std::fs::create_dir_all(&cgroup_root).unwrap();
    assert!(!has_native_pressure_sensor_in(&proc_root, &cgroup_root));

    // Host PSI present -> sensor available.
    std::fs::create_dir_all(proc_root.join("pressure")).unwrap();
    std::fs::write(
        proc_root.join("pressure/memory"),
        "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
    )
    .unwrap();
    assert!(has_native_pressure_sensor_in(&proc_root, &cgroup_root));

    // Remove host PSI, add bounded cgroup v2 memory files -> sensor available.
    std::fs::remove_file(proc_root.join("pressure/memory")).unwrap();
    std::fs::create_dir_all(proc_root.join("self")).unwrap();
    std::fs::write(proc_root.join("self/cgroup"), "0::/my.slice\n").unwrap();
    let cg = cgroup_root.join("my.slice");
    std::fs::create_dir_all(&cg).unwrap();
    std::fs::write(cg.join("memory.max"), "4294967296\n").unwrap();
    std::fs::write(cg.join("memory.current"), "1073741824\n").unwrap();
    assert!(has_native_pressure_sensor_in(&proc_root, &cgroup_root));
}

#[test]
fn stored_session_caps_keep_defaults_for_what_is_missing_or_unusable() {
    let caps = HostLoadSessions::from_stored(serde_json::json!({"refuse_at": 60}));
    assert_eq!(
        (caps.warn_at, caps.refuse_at, caps.elevated_refuse_above),
        (36, 60, 24)
    );
    let bad = HostLoadSessions::from_stored(serde_json::json!({"warn_at": "many", "refuse_at": 0}));
    assert_eq!(bad, HostLoadSessions::default());
    let crossed =
        HostLoadSessions::from_stored(serde_json::json!({"warn_at": 90, "refuse_at": 40}));
    assert!(crossed.warn_at <= crossed.refuse_at, "{crossed:?}");
}
