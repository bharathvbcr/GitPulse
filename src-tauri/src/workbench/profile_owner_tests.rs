//! The desktop app owns the task profile's schema: it upgrades an older profile
//! once, after the store's own backup and before the first read, and says so
//! loudly when it cannot. Manvi's refusal to upgrade a shared profile reaches
//! a person as an instruction, not as a bare code.

use super::*;
use crate::harness::protocol::WireError;
use crate::harness::HarnessError;
use std::path::Path;

fn degraded_now(profile: &Path) -> Option<crate::supervisor::Degraded> {
    let name = profile_upgrade_subsystem(profile);
    crate::supervisor::degraded()
        .into_iter()
        .find(|d| d.subsystem == name)
}

fn version(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT version FROM work_meta WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap()
}

/// A profile as an older release left it: current tables, schema 11.
fn aged_profile(dir: &Path) -> PathBuf {
    let path = dir.join("workbench.sqlite");
    drop(Store::open(&path).unwrap());
    // `Store::open` only builds the profile; the workbench schema is created
    // by the first request, so make one before aging it.
    WorkbenchState::for_profile(&path)
        .board_request("items.list", "{}")
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE work_meta SET version = 11 WHERE id = 1", [])
        .unwrap();
    path
}

// The Diagnostics record is process-global but named for its profile, so other
// tests opening their own profiles in parallel cannot clear or fake it.
#[test]
fn the_app_upgrades_an_older_profile_once_and_reports_when_it_cannot() {
    let dir = tempfile::tempdir().unwrap();
    let path = aged_profile(dir.path());
    let backup = dir.path().join("workbench.sqlite.pre-schema-11.bak");
    let blocker = dir
        .path()
        .join("workbench.sqlite.pre-schema-11.bak.partial");

    // A backup that cannot be written refuses the upgrade, visibly: the error
    // reaches the caller, the profile stays at 11, and Diagnostics lists it.
    std::fs::create_dir(&blocker).unwrap();
    let host = WorkbenchState::for_profile(&path);
    let error = host
        .board_request("items.list", "{}")
        .expect_err("no backup, no upgrade");
    assert_eq!(error.code, "backup_failed", "{}", error.message);
    assert_eq!(version(&path), 11);
    let record = degraded_now(&path).expect("the failed upgrade is on the Diagnostics list");
    assert!(record.reason.contains("backup_failed"), "{record:?}");
    assert!(!record.stopped);

    // Fixed: the first read upgrades (never a read against the old schema),
    // takes the backup, and clears the record.
    std::fs::remove_dir(&blocker).unwrap();
    let listed = host.board_request("items.list", "{}").unwrap();
    assert!(listed["items"].is_array(), "{listed}");
    assert_eq!(version(&path), crate::workbench::WORKBENCH_SCHEMA);
    assert!(backup.exists(), "the pre-upgrade copy is kept");
    assert!(
        degraded_now(&path).is_none(),
        "recovered, so no longer listed"
    );

    // Manvi's worker refusing for the same reason is shown as what to do.
    let refused = worker_error(
        &path,
        HarnessError::Refused(WireError {
            code: "schema_upgrade_required".into(),
            message: "workbench schema 11 must be upgraded".into(),
            retryable: false,
        }),
    );
    assert_eq!(refused.code, "schema_upgrade_required");
    assert!(
        refused.message.contains("restart Waylode"),
        "{}",
        refused.message
    );
    assert!(
        refused.message.contains("schema 11"),
        "the worker's own words are kept"
    );
    assert!(degraded_now(&path).is_some(), "and it is on Diagnostics");
    crate::supervisor::note_recovered(&profile_upgrade_subsystem(&path));
    // Any other refusal keeps passing through unchanged.
    let other = worker_error(
        &path,
        HarnessError::Refused(WireError {
            code: "task_changed".into(),
            message: "moved".into(),
            retryable: false,
        }),
    );
    assert_eq!(
        (other.code.as_str(), other.message.as_str(), other.retryable),
        ("task_changed", "moved", false)
    );
    assert!(degraded_now(&path).is_none());
}

#[test]
fn worker_error_and_manvi_error_preserve_wire_retryable_flag() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.sqlite");

    // WireError with retryable: true -> WorkbenchError -> ManviError and JSON.
    let retryable = worker_error(
        &path,
        HarnessError::Refused(WireError {
            code: "E_HARNESS_BUSY".into(),
            message: "checkout held".into(),
            retryable: true,
        }),
    );
    assert_eq!(retryable.code, "E_HARNESS_BUSY");
    assert!(retryable.retryable);
    let serialized = serde_json::to_value(&retryable).unwrap();
    assert_eq!(serialized["retryable"], serde_json::json!(true));

    let manvi_retryable = crate::ai::ManviError {
        code: retryable.code,
        message: retryable.message,
        retryable: retryable.retryable,
    };
    assert!(manvi_retryable.retryable);

    // WireError with retryable: false -> WorkbenchError -> ManviError and JSON.
    let terminal = worker_error(
        &path,
        HarnessError::Refused(WireError {
            code: "closed".into(),
            message: "worker closed".into(),
            retryable: false,
        }),
    );
    assert_eq!(terminal.code, "closed");
    assert!(!terminal.retryable);
    let serialized_terminal = serde_json::to_value(&terminal).unwrap();
    assert_eq!(serialized_terminal["retryable"], serde_json::json!(false));

    let manvi_terminal = crate::ai::ManviError {
        code: terminal.code,
        message: terminal.message,
        retryable: terminal.retryable,
    };
    assert!(!manvi_terminal.retryable);

    // Transport-level errors map transient vs terminal retryability accurately.
    assert!(worker_error(&path, HarnessError::Busy("busy".into())).retryable);
    assert!(worker_error(&path, HarnessError::Timeout("timeout".into())).retryable);
    assert!(worker_error(&path, HarnessError::Unavailable("down".into())).retryable);
    assert!(!worker_error(&path, HarnessError::NotInstalled("missing".into())).retryable);
    assert!(!worker_error(&path, HarnessError::Protocol("bad json".into())).retryable);
}

/// A profile that opens cleanly never clears another profile's failed upgrade:
/// the record is process-global, and this is what keeps parallel hosts apart.
#[test]
fn one_profiles_clean_open_does_not_clear_anothers_failed_upgrade() {
    let broken_dir = tempfile::tempdir().unwrap();
    let broken = aged_profile(broken_dir.path());
    std::fs::create_dir(
        broken_dir
            .path()
            .join("workbench.sqlite.pre-schema-11.bak.partial"),
    )
    .unwrap();
    let broken_host = WorkbenchState::for_profile(&broken);
    broken_host
        .board_request("items.list", "{}")
        .expect_err("no backup, no upgrade");
    assert!(degraded_now(&broken).is_some());

    let healthy_dir = tempfile::tempdir().unwrap();
    let healthy = aged_profile(healthy_dir.path());
    WorkbenchState::for_profile(&healthy)
        .board_request("items.list", "{}")
        .unwrap();
    assert!(degraded_now(&healthy).is_none());
    assert!(
        degraded_now(&broken).is_some(),
        "another profile's success hid this profile's failure"
    );
    crate::supervisor::note_recovered(&profile_upgrade_subsystem(&broken));
}
