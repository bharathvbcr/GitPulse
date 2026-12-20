// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Adversarial tests for `RunError` and slot-wait/timeout refusal diagnostics.

use super::*;
use std::process::Command;
use std::time::Duration;

// ---- RunError ---------------------------------------------------------------

#[test]
fn run_error_message_shapes() {
    let slot = format!("devmap{TIMEOUT_MARKER}0.5{SLOT_WAIT_SUFFIX}");
    let ran = format!("devmap{TIMEOUT_MARKER}30s");
    let deferred = refusal_message(
        "devmap build",
        Refusal::Refused {
            waited: Duration::from_millis(500),
        },
    );
    // raw, coded, doubly coded
    assert_eq!(RunError::classify(&ran), RunError::Timeout);
    assert_eq!(RunError::classify(&format!("[a] {ran}")), RunError::Timeout);
    assert_eq!(
        RunError::classify(&format!("[a] [b] {ran}")),
        RunError::Other,
        "one code prefix is stripped, for every anchored check alike"
    );
    assert_eq!(
        RunError::classify(&format!(
            "[a] [b] {deferred}",
            deferred = deferred.message()
        )),
        RunError::Other,
        "nested code prefix is not stripped by is_deferred_under_load"
    );
    // a label that spells "deferred"
    assert_eq!(
        RunError::classify(&format!("devmap deferred{TIMEOUT_MARKER}1s")),
        RunError::Timeout
    );
    // a path containing the timeout phrase is only a timeout if the message is
    // the runner's: an exit-status failure that names such a path is not.
    assert_eq!(
        RunError::classify("devmap exited with status 2: /tmp/job timed out after 3 retries/x"),
        RunError::Other,
        "exit-failure text that merely contains the marker is not the runner's deadline"
    );
    assert_eq!(RunError::classify(&slot), RunError::SlotWaitTimeout);
    assert_eq!(RunError::classify(deferred.message()), RunError::Deferred);
}

/// BREAK: a caller-prefixed spawn failure whose program path spells the timeout
/// phrase still reads as a timeout: the `Failed to spawn` check is anchored at
/// the start of the message, so any prefix (a `[code]` or a caller wrapper)
/// defeats the precedence the doc comment promises.
#[test]
fn prefixed_spawn_failure_with_hostile_path_is_not_a_timeout() {
    let hostile =
        format!("Failed to spawn /Users/x/devmap{TIMEOUT_MARKER}1s/devmap: permission denied");
    assert!(!is_run_timeout(&format!("[spawn_failed] {hostile}")));
    assert!(!is_run_timeout(&format!("Install failed: {hostile}")));
}

/// BREAK: a child's own stderr relayed through a failure message that happens
/// to carry " timed out after " (curl and cargo print "Operation timed out
/// after 30001 milliseconds") reads as the runner's deadline.
#[test]
fn a_relayed_child_timeout_is_not_a_runner_timeout() {
    assert!(!is_run_timeout(
        "git fetch failed: fatal: unable to access 'https://h/r.git/': Operation timed out after 30001 milliseconds with 0 bytes received"
    ));
}

/// A real runner timeout, from a real slow child and a tiny deadline, through
/// the exact runners devmap::cli (`run_observed`) and tool_install
/// (`run_bounded`) use, is still `Timeout`.
#[cfg(unix)]
#[test]
fn a_real_slow_child_is_classified_as_a_timeout_by_both_runners() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().unwrap();
    let bin = dir.path().join("devmap");
    std::fs::write(&bin, "#!/bin/sh\nsleep 5\n").unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let err = run_bounded(
        Command::new(&bin),
        "devmap",
        Duration::from_millis(200),
        None,
    )
    .expect_err("slow child must time out");
    assert!(is_run_timeout(err.message()), "{err}", err = err.message());
    assert_eq!(
        RunError::classify(err.message()),
        RunError::Timeout,
        "{err}",
        err = err.message()
    );

    let mut cmd = Command::new(&bin);
    let err = run_observed(
        &mut cmd,
        "devmap",
        Duration::from_millis(200),
        None,
        MAX_OUTPUT_BYTES,
        &mut (),
    )
    .expect_err("slow child must time out");
    assert!(is_run_timeout(err.message()), "{err}", err = err.message());

    let missing = run_bounded(
        Command::new(dir.path().join("nope")),
        "devmap",
        Duration::from_secs(5),
        None,
    )
    .expect_err("missing binary");
    assert_eq!(
        RunError::classify(missing.message()),
        RunError::SpawnNotFound,
        "{missing}",
        missing = missing.message()
    );
}

/// A child that never started because no process slot came free inside its
/// deadline is not a run that timed out: `run_captured` hands it back as the
/// gate's error, which classifies as `SlotWaitTimeout`.
#[cfg(unix)]
#[test]
fn run_captured_reports_a_slot_wait_as_an_error_not_a_timed_out_run() {
    use std::time::Instant;
    let gate = leak_gate(SpawnGate::new(1));
    let permit = gate
        .acquire(Instant::now() + Duration::from_secs(10))
        .expect("slot");
    let out = with_gate_for_test(gate, || {
        run_captured(
            "/usr/bin/true",
            &[],
            None,
            Duration::from_millis(50),
            &[],
            MAX_OUTPUT_BYTES,
        )
    });
    drop(permit);
    match out {
        Err(e) => assert_eq!(
            RunError::classify(e.message()),
            RunError::SlotWaitTimeout,
            "{}",
            e.message()
        ),
        Ok(outcome) => panic!("a slot wait came back as an outcome: {outcome:?}"),
    }
}

/// The slot-wait check is anchored at the message's end: a program whose path
/// spells the phrase and which really ran out of time is still a timed-out run.
#[cfg(unix)]
#[test]
fn run_captured_keeps_a_real_timeout_when_the_program_path_spells_the_slot_phrase() {
    let dir = tempfile::tempdir().unwrap();
    let hostile = dir
        .path()
        .join(format!("x{TIMEOUT_MARKER}1{SLOT_WAIT_SUFFIX}"));
    std::fs::create_dir(&hostile).unwrap();
    let program = hostile.join("sleep");
    std::os::unix::fs::symlink("/bin/sleep", &program).unwrap();
    let out = run_captured(
        program.to_str().unwrap(),
        &["5"],
        None,
        Duration::from_secs(1),
        &[],
        MAX_OUTPUT_BYTES,
    )
    .expect("a real timeout is an outcome");
    assert!(
        matches!(out, RunOutcome::TimedOut(d) if d == Duration::from_secs(1)),
        "{out:?}"
    );
}

// ---- The runner's deadline text, whatever the program path holds -------------

/// Labels the runner really writes: a program spelled as the path it was
/// resolved to. Each was read as `Other` while the label had to be ASCII
/// letters, digits and ` -_./`, so a real deadline hit at one of these paths
/// was reported as a failure that was not a timeout.
const PATH_LABELS: [(&str, &str); 7] = [
    (
        "Homebrew versioned formula",
        "/opt/homebrew/opt/node@20/bin/node",
    ),
    ("plus sign", "/usr/local/bin/g++"),
    ("non-ASCII home", "/Users/bjørn/.cargo/bin/devmap"),
    ("parenthesis", "/Users/x/Tools (beta)/devmap"),
    ("Windows drive", r"C:\Program Files (x86)\Git\cmd\git.exe"),
    (
        "Windows drive, forward slashes",
        "C:/Program Files/Git/cmd/git.exe",
    ),
    (
        "path that spells the marker",
        "/tmp/x timed out after 1s/devmap",
    ),
];

#[test]
fn a_runner_deadline_is_a_timeout_whatever_the_program_path_holds() {
    for (shape, label) in PATH_LABELS {
        for seconds in ["30", "0.2", "1.5"] {
            let ran_out = format!("{label}{TIMEOUT_MARKER}{seconds}s");
            assert_eq!(
                RunError::classify(&ran_out),
                RunError::Timeout,
                "{shape}: {ran_out}"
            );
            assert!(is_run_timeout(&ran_out), "{shape}: {ran_out}");
            assert_eq!(
                RunError::classify(&format!("[some_code] {ran_out}")),
                RunError::Timeout,
                "{shape}, coded: {ran_out}"
            );
        }
    }
}

/// The other side of widening the label: only text that ENDS in the seconds
/// is the runner's deadline. Each of these carries the marker and was never a
/// child that ran out of time.
#[test]
fn text_that_goes_on_after_the_seconds_is_not_a_runner_deadline() {
    for (shape, label) in PATH_LABELS {
        for not_a_deadline in [
            // The up-front rejection of a zero deadline: the child never ran.
            format!("{label}{TIMEOUT_MARKER}0s: deadline must be positive and at most 600s"),
            // A gate refusal for a slot that never came free.
            format!("{label}{TIMEOUT_MARKER}0.500{SLOT_WAIT_SUFFIX}"),
            // A path that spells the marker, inside some other failure.
            format!("{label} exited with status 2: /tmp/job{TIMEOUT_MARKER}3s/x"),
        ] {
            assert_ne!(
                RunError::classify(&not_a_deadline),
                RunError::Timeout,
                "{shape}: {not_a_deadline}"
            );
            assert!(
                !is_run_timeout(&not_a_deadline),
                "{shape}: {not_a_deadline}"
            );
        }
    }
    // A child's own timeout relayed in a caller's failure text. The unit rules
    // out curl's milliseconds; the `: ` a caller and a child write before
    // their own words rules out the rest.
    for relayed in [
        "git fetch failed: fatal: unable to access 'https://h/r.git/': Operation timed out after 30001 milliseconds with 0 bytes received",
        "git fetch failed: ssh: connect to host h port 22: Operation timed out after 30s",
        "cargo install failed: error: download timed out after 30s",
        "devmap timed out after 30s\nand then printed more",
    ] {
        assert_ne!(RunError::classify(relayed), RunError::Timeout, "{relayed}");
        assert!(!is_run_timeout(relayed), "{relayed}");
    }
}

/// The real deadline text, produced by the real runner for a real slow child
/// whose path holds `@`, `+`, `(` and a non-ASCII letter, is a timeout to the
/// shared classifier every caller outside `run_captured` reads (tool install,
/// the devmap build outcome, object quarantine, gh mutations).
#[cfg(unix)]
#[test]
fn a_real_deadline_hit_at_an_odd_path_is_classified_as_a_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let odd = dir.path().join("node@20 é (beta)+");
    std::fs::create_dir(&odd).unwrap();
    let program = odd.join("sleep");
    std::os::unix::fs::symlink("/bin/sleep", &program).unwrap();
    let label = program.to_str().unwrap();
    let mut cmd = Command::new(&program);
    cmd.arg("5");
    let err = run_bounded(cmd, label, Duration::from_millis(300), None)
        .expect_err("a five-second child at a 300 ms deadline");
    assert_eq!(
        RunError::classify(err.message()),
        RunError::Timeout,
        "{}",
        err.message()
    );
    assert!(is_run_timeout(err.message()), "{}", err.message());
}

/// The shared classifier, like `run_captured`, keeps a real deadline at a path
/// that spells the slot-wait phrase a timeout, and the slot-wait refusal for
/// that same program a refusal.
#[test]
fn a_deadline_at_a_path_spelling_the_slot_phrase_is_still_a_timeout() {
    let label = format!("/tmp/x{TIMEOUT_MARKER}1{SLOT_WAIT_SUFFIX}/sleep");
    let ran_out = format!("{label}{TIMEOUT_MARKER}1s");
    assert_eq!(RunError::classify(&ran_out), RunError::Timeout, "{ran_out}");
    assert!(is_run_timeout(&ran_out), "{ran_out}");
    let refused = format!("{label}{TIMEOUT_MARKER}1.000{SLOT_WAIT_SUFFIX}");
    assert_eq!(
        RunError::classify(&refused),
        RunError::SlotWaitTimeout,
        "{refused}"
    );
}

/// A real zero deadline is refused before anything spawns, in text that holds
/// the marker; it must not read as a run that timed out.
#[test]
fn a_rejected_zero_deadline_is_not_a_timeout() {
    let err = run_bounded(Command::new("/bin/sleep"), "sleep", Duration::ZERO, None)
        .expect_err("a zero deadline is refused");
    assert!(err.message().contains(TIMEOUT_MARKER), "{}", err.message());
    assert_ne!(
        RunError::classify(err.message()),
        RunError::Timeout,
        "{}",
        err.message()
    );
    assert!(!is_run_timeout(err.message()), "{}", err.message());
}
