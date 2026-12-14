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
    let pending = host
        .board_request("items.list", "{}")
        .expect_err("unconfirmed upgrade must be refused");
    assert_eq!(
        pending.code, "schema_upgrade_confirmation_required",
        "{}",
        pending.message
    );
    assert_eq!(version(&path), 11);

    let error = host
        .board_request("profile.upgrade.confirm", "{}")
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
        (other.code.as_str(), other.message.as_str()),
        ("task_changed", "moved")
    );
    assert!(degraded_now(&path).is_none());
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
        .board_request("profile.upgrade.confirm", "{}")
        .expect_err("no backup, no upgrade");
    assert!(degraded_now(&broken).is_some());

    let healthy_dir = tempfile::tempdir().unwrap();
    let healthy = aged_profile(healthy_dir.path());
    let healthy_host = WorkbenchState::for_profile(&healthy);
    healthy_host
        .board_request("profile.upgrade.confirm", "{}")
        .unwrap();
    healthy_host
        .board_request("items.list", "{}")
        .unwrap();
    assert!(degraded_now(&healthy).is_none());
    assert!(
        degraded_now(&broken).is_some(),
        "another profile's success hid this profile's failure"
    );
    crate::supervisor::note_recovered(&profile_upgrade_subsystem(&broken));
}

#[test]
fn schema_17_to_18_requires_explicit_confirmation_and_decline_blocks_writes_and_manvi() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("workbench.sqlite");
    drop(Store::open(&path).unwrap());
    WorkbenchState::for_profile(&path)
        .board_request("items.list", "{}")
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("UPDATE work_meta SET version = 17 WHERE id = 1", [])
        .unwrap();

    let before_bytes = std::fs::read(&path).unwrap();
    let backup = dir.path().join("workbench.sqlite.pre-schema-17.bak");

    let host = WorkbenchState::for_profile(&path);
    let status = host.board_request("profile.upgrade.status", "{}").unwrap();
    assert_eq!(status["needs_upgrade"], true);
    assert_eq!(status["current_version"], 17);
    assert_eq!(status["target_version"], crate::workbench::WORKBENCH_SCHEMA);
    assert_eq!(status["consent"], "pending");

    // Unconfirmed store read and worker start are both refused without touching SQLite.
    let err = host
        .board_request("items.list", "{}")
        .expect_err("unconfirmed schema 17 profile must not auto-upgrade");
    assert_eq!(err.code, "schema_upgrade_confirmation_required");
    let worker_err = host
        .worker(None)
        .expect_err("unconfirmed schema 17 profile must not start Manvi");
    assert_eq!(worker_err.code, "schema_upgrade_confirmation_required");
    assert_eq!(version(&path), 17);
    assert!(!backup.exists());

    // Declining keeps SQLite completely untouched at schema 17 and blocks Manvi.
    let declined = host.board_request("profile.upgrade.decline", "{}").unwrap();
    assert_eq!(declined["declined"], true);
    assert_eq!(declined["current_version"], 17);

    let err = host
        .board_request("items.list", "{}")
        .expect_err("declined upgrade must refuse store access");
    assert_eq!(err.code, "schema_upgrade_declined");
    let worker_err = host
        .worker(None)
        .expect_err("declined upgrade must prevent Manvi from starting");
    assert_eq!(worker_err.code, "schema_upgrade_declined");
    assert_eq!(version(&path), 17);
    assert!(!backup.exists());
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before_bytes,
        "declining must leave the SQLite profile byte-for-byte untouched"
    );

    // Explicit confirmation writes the pre-schema-17 backup and upgrades to schema 18.
    let confirmed = host.board_request("profile.upgrade.confirm", "{}").unwrap();
    assert_eq!(confirmed["upgraded"], true);
    assert_eq!(confirmed["from"], 17);
    assert_eq!(confirmed["to"], crate::workbench::WORKBENCH_SCHEMA);
    assert!(backup.exists(), "pre-schema-17 backup must be written");
    assert_eq!(version(&path), crate::workbench::WORKBENCH_SCHEMA);
    let listed = host.board_request("items.list", "{}").unwrap();
    assert!(listed["items"].is_array());
}
