// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Bounded retention for the profile's append-only tables.
//!
//! dc-store's `store.compact` deletes expired receipts, events and revisions,
//! a bounded number per pass, and nothing else called it. This runs it from
//! the host, at most once per profile per day:
//!
//! * the last attempt is stamped in a file beside the profile, so a restart
//!   does not start another window, and two GitPulse processes share one;
//! * the stamp is written *before* the pass, so a failure is retried next
//!   window rather than on every tick, and is logged as a failure, never as a
//!   pass that deleted nothing;
//! * a pass runs on a thread of its own with a connection of its own, so the
//!   UI's store lock is never held for it, and a flag keeps it from running
//!   beside itself;
//! * it never creates a profile.
//!
//! The scheduler is the host's existing background loop
//! ([`super::external_changes`]); this adds no thread of its own beyond the
//! pass. There is no host-load signal on this branch to defer under: when one
//! lands, it belongs in [`Retention::tick`] beside the due check.

use super::WorkbenchState;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One pass per profile per this long.
pub(crate) const WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
/// How often the loop looks at the stamp. Far under the window, far over a poll.
const CHECK_EVERY: Duration = Duration::from_secs(10 * 60);
/// Most recent `evidence` rows retained in the profile store.
pub(crate) const EVIDENCE_KEEP_ROWS: i64 = 5_000;
/// Maximum `evidence` rows deleted in one retention pass so the write lock stays bounded.
pub(crate) const EVIDENCE_PRUNE_LIMIT: i64 = 50_000;
/// Minimum dead freelist pages before `retention` triggers a full `store.vacuum`
/// (~4 MiB at SQLite's default 4 KiB page size).
pub(crate) const VACUUM_MIN_FREE_PAGES: i64 = 1_024;
/// Minimum freelist ratio (`free_pages / page_count`) that triggers `store.vacuum`.
pub(crate) const VACUUM_MIN_FREE_RATIO_PCT: i64 = 30;

/// What one call did. `Failed` is never folded into `Skipped`.
#[derive(Debug, PartialEq)]
pub(crate) enum Outcome {
    NotDue,
    /// Another pass is running.
    Busy,
    /// There is no profile yet; none is created.
    NoProfile,
    Ran(String),
    Failed(String),
}

fn stamp_path(profile: &Path) -> PathBuf {
    let mut name = profile.as_os_str().to_owned();
    name.push(".compacted");
    PathBuf::from(name)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether a window has passed since the stamped attempt. A missing or
/// unreadable stamp is due; so is one from the future beyond a window (a clock
/// set back), which would otherwise never expire.
fn due(stamp: &Path, now: u64) -> bool {
    let Some(last) = std::fs::read_to_string(stamp)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
    else {
        return true;
    };
    now >= last.saturating_add(WINDOW.as_secs()) || last > now.saturating_add(WINDOW.as_secs())
}

fn write_stamp(stamp: &Path, now: u64) -> std::io::Result<()> {
    let temp = stamp.with_extension("compacted.tmp");
    std::fs::write(&temp, now.to_string())?;
    std::fs::rename(&temp, stamp)
}

/// Verifies that the workbench schema version stored in `work_meta` (when the
/// table exists) is supported by this build before retention reads or deletes
/// any rows. Refuses both newer (`> WORKBENCH_SCHEMA`) and un-upgraded older
/// (`< WORKBENCH_SCHEMA`) profiles so retention never mutates an incompatible
/// schema or triggers an unbacked-up upgrade.
fn verify_workbench_schema_compatible(conn: &rusqlite::Connection) -> Result<(), String> {
    let has_work_meta: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='work_meta')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("cannot inspect work_meta table: {e}"))?;
    if !has_work_meta {
        return Ok(());
    }
    let version: Option<i64> =
        match conn.query_row("SELECT version FROM work_meta WHERE id = 1", [], |r| {
            r.get(0)
        }) {
            Ok(v) => Some(v),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(format!("cannot read work_meta version: {e}")),
        };
    let Some(version) = version else {
        return Ok(());
    };
    if version > super::WORKBENCH_SCHEMA {
        return Err(format!(
            "profile workbench schema version {version} is newer than this build supports ({}); refusing retention",
            super::WORKBENCH_SCHEMA
        ));
    }
    if version < super::WORKBENCH_SCHEMA {
        return Err(format!(
            "profile workbench schema version {version} requires upgrade to {} before retention",
            super::WORKBENCH_SCHEMA
        ));
    }
    Ok(())
}

fn open_verified_profile_store(profile: &Path) -> Result<dc_store::Store, String> {
    // Pre-check core (`schema_version`) and workbench (`work_meta.version`)
    // schema compatibility strictly read-only BEFORE `Store::open_existing`
    // runs `Store::prepare` (WAL / auto_vacuum / core DDL).
    {
        let ro = dc_store::Store::open_readonly(profile)
            .map_err(|e| format!("cannot open profile for retention: {e}"))?;
        verify_workbench_schema_compatible(ro.connection())?;
    }
    let mut store = dc_store::Store::open_existing(profile)
        .map_err(|e| format!("cannot open profile for retention: {e}"))?;
    store.refuse_workbench_upgrades();
    verify_workbench_schema_compatible(store.connection())?;
    Ok(store)
}

fn prune_evidence_rows_on_conn(
    conn: &rusqlite::Connection,
    keep_rows: i64,
    limit: i64,
) -> Result<(i64, i64, bool), String> {
    let table_exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='evidence')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("cannot check evidence table: {e}"))?;
    if !table_exists {
        return Ok((0, 0, false));
    }
    let total: i64 = conn
        .query_row("SELECT count(*) FROM evidence", [], |r| r.get(0))
        .map_err(|e| format!("cannot count evidence rows: {e}"))?;
    let eligible = total.saturating_sub(keep_rows.max(0));
    if eligible <= 0 || limit <= 0 {
        return Ok((0, 0, false));
    }
    let to_delete = eligible.min(limit);
    let deleted = conn
        .execute(
            "DELETE FROM evidence WHERE id IN (SELECT id FROM evidence ORDER BY id ASC LIMIT ?1)",
            [to_delete],
        )
        .map_err(|e| format!("cannot prune evidence rows: {e}"))? as i64;
    Ok((deleted, eligible, eligible > deleted))
}

/// Prunes old rows from the `evidence` table in `profile`, retaining the newest
/// `keep_rows` rows and deleting at most `limit` rows per pass so the write lock
/// stays bounded. Returns `(deleted, eligible, truncated)`.
#[cfg(test)]
pub(crate) fn prune_evidence_rows(
    profile: &Path,
    keep_rows: i64,
    limit: i64,
) -> Result<(i64, i64, bool), String> {
    let store = open_verified_profile_store(profile)?;
    prune_evidence_rows_on_conn(store.connection(), keep_rows, limit)
}

fn freelist_needs_vacuum_on_conn(
    conn: &rusqlite::Connection,
) -> Result<(bool, i64, i64, i64), String> {
    let page_count: i64 = conn
        .query_row("PRAGMA page_count", [], |r| r.get(0))
        .map_err(|e| format!("PRAGMA page_count failed: {e}"))?;
    let free_pages: i64 = conn
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .map_err(|e| format!("PRAGMA freelist_count failed: {e}"))?;
    let auto_vacuum: i64 = conn
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .map_err(|e| format!("PRAGMA auto_vacuum failed: {e}"))?;
    let needs = page_count > 0
        && free_pages >= VACUUM_MIN_FREE_PAGES
        && (free_pages.saturating_mul(100) / page_count >= VACUUM_MIN_FREE_RATIO_PCT
            || auto_vacuum != 2);
    Ok((needs, page_count, free_pages, auto_vacuum))
}

/// Measures SQLite's `(page_count, freelist_count, auto_vacuum)` for `profile`
/// and returns whether `store.vacuum` should run to reclaim bloated pages.
#[cfg(test)]
pub(crate) fn freelist_needs_vacuum(profile: &Path) -> Result<(bool, i64, i64, i64), String> {
    let store = dc_store::Store::open_readonly(profile)
        .map_err(|e| format!("cannot open profile for freelist check: {e}"))?;
    verify_workbench_schema_compatible(store.connection())?;
    freelist_needs_vacuum_on_conn(store.connection())
}

/// Runs one full retention pass on `profile`:
/// 1. Opens the profile via `dc-store` (`open_existing` + `refuse_workbench_upgrades`)
///    and verifies core + workbench schema compatibility before any SQL runs.
/// 2. Prunes aged `evidence` rows (keeping the newest [`EVIDENCE_KEEP_ROWS`]).
/// 3. Runs `dc-store`'s `store.compact` (`receipts`, `events`, `revisions` + incremental vacuum).
/// 4. Runs `store.vacuum` when dead freelist pages remain high (or `auto_vacuum != INCREMENTAL`),
///    preventing multi-gigabyte freelist bloat.
pub(crate) fn compact_and_reclaim(profile: &Path) -> Result<Value, String> {
    let store = open_verified_profile_store(profile)?;
    let (ev_deleted, ev_eligible, ev_truncated) =
        prune_evidence_rows_on_conn(store.connection(), EVIDENCE_KEEP_ROWS, EVIDENCE_PRUNE_LIMIT)?;
    let mut report = super::query(&store, "store.compact", "{}").map_err(|e| e.message)?;
    if let Some(item) = report.get_mut("item").and_then(Value::as_object_mut) {
        item.insert(
            "evidence".to_string(),
            serde_json::json!({
                "deleted": ev_deleted,
                "eligible": ev_eligible,
                "truncated": ev_truncated,
            }),
        );
    }
    if let Ok((true, page_count, free_pages, auto_vacuum)) =
        freelist_needs_vacuum_on_conn(store.connection())
    {
        match super::query(&store, "store.vacuum", "{}") {
            Ok(vac) => {
                if let Some(item) = report.get_mut("item").and_then(Value::as_object_mut) {
                    item.insert("full_vacuum".to_string(), vac["item"].clone());
                }
            }
            Err(err) => {
                log::warn!(
                    target: "workbench",
                    "retention store.vacuum skipped/failed (pages={page_count}, free={free_pages}, auto_vacuum={auto_vacuum}): {}",
                    err.message
                );
            }
        }
    }
    Ok(report)
}

/// The numbers of one pass: what was deleted, what was eligible, and whether
/// the pass stopped at its bound with more left.
fn summary(report: &Value) -> Result<String, String> {
    let item = &report["item"];
    let mut parts = Vec::new();
    for table in ["receipts", "events", "revisions"] {
        let row = &item[table];
        let (Some(deleted), Some(eligible), Some(truncated)) = (
            row["deleted"].as_i64(),
            row["eligible"].as_i64(),
            row["truncated"].as_bool(),
        ) else {
            return Err(format!("store.compact answered without {table} counts"));
        };
        parts.push(format!(
            "{table} deleted={deleted} eligible={eligible} truncated={truncated}"
        ));
    }
    if let Some(row) = item.get("evidence") {
        if let (Some(deleted), Some(eligible), Some(truncated)) = (
            row["deleted"].as_i64(),
            row["eligible"].as_i64(),
            row["truncated"].as_bool(),
        ) {
            parts.push(format!(
                "evidence deleted={deleted} eligible={eligible} truncated={truncated}"
            ));
        }
    }
    if let Some(vac) = item.get("full_vacuum") {
        if let Some(outcome) = vac["outcome"].as_str() {
            parts.push(format!("vacuum={outcome}"));
        }
    }
    Ok(parts.join("; "))
}

/// Run one pass if the window has passed and none is running. `pass` does the
/// compaction and returns the store's answer; it is called at most once.
pub(crate) fn run_once(
    profile: &Path,
    running: &AtomicBool,
    now: u64,
    pass: impl FnOnce() -> Result<Value, String>,
) -> Outcome {
    if running
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Outcome::Busy;
    }
    let outcome = (|| {
        if !profile.exists() {
            return Outcome::NoProfile;
        }
        let stamp = stamp_path(profile);
        if !due(&stamp, now) {
            return Outcome::NotDue;
        }
        if let Err(error) = write_stamp(&stamp, now) {
            // Without a stamp every tick would be another pass.
            return Outcome::Failed(format!("cannot record the attempt: {error}"));
        }
        match pass().and_then(|report| summary(&report)) {
            Ok(text) => Outcome::Ran(text),
            Err(error) => Outcome::Failed(error),
        }
    })();
    running.store(false, Ordering::Release);
    outcome
}

fn log_outcome(outcome: &Outcome) {
    match outcome {
        Outcome::Ran(text) => log::info!(target: "workbench", "retention: {text}"),
        Outcome::Failed(error) => log::warn!(
            target: "workbench",
            "retention failed and will be retried next window: {error}"
        ),
        Outcome::NotDue | Outcome::Busy | Outcome::NoProfile => {}
    }
}

/// The loop's side: looks at the stamp every [`CHECK_EVERY`] and hands a due
/// pass to a thread.
pub(crate) struct Retention {
    running: Arc<AtomicBool>,
    checked: Option<Instant>,
}

impl Retention {
    pub(crate) fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            checked: None,
        }
    }

    /// Whether the stamp is due a look at `now`; when it is, records the look.
    pub(crate) fn due_to_check(&mut self, now: Instant) -> bool {
        if self
            .checked
            .is_some_and(|at| now.saturating_duration_since(at) < CHECK_EVERY)
        {
            return false;
        }
        self.checked = Some(now);
        true
    }

    /// How long until [`Retention::due_to_check`] next says yes: nothing for a
    /// loop that has not looked yet, then what is left of [`CHECK_EVERY`].
    pub(crate) fn next_check_in(&self, now: Instant) -> Duration {
        self.checked.map_or(Duration::ZERO, |at| {
            CHECK_EVERY.saturating_sub(now.saturating_duration_since(at))
        })
    }

    pub(crate) fn tick(&mut self, host: &WorkbenchState) {
        self.tick_with_shed(host, crate::sysload::shed);
    }

    pub(crate) fn tick_with_shed(
        &mut self,
        host: &WorkbenchState,
        shed_fn: impl FnOnce() -> crate::sysload::Shed,
    ) {
        if !self.due_to_check(Instant::now()) {
            return;
        }
        if shed_fn().background {
            log::debug!(
                target: "workbench",
                "retention deferred under host load; will retry next check"
            );
            return;
        }
        let Ok(profile) = host.profile_path() else {
            return;
        };
        if self.running.load(Ordering::Acquire) || !due(&stamp_path(&profile), now_secs()) {
            return;
        }
        let running = Arc::clone(&self.running);
        let host = host.clone();
        if let Err(error) =
            crate::supervisor::spawn_once("workbench-retention", "workbench retention", move || {
                let outcome = run_once(&profile, &running, now_secs(), || {
                    host.ensure_existing_profile_upgraded()
                        .map_err(|e| e.message)?;
                    compact_and_reclaim(&profile)
                });
                log_outcome(&outcome);
            })
        {
            log::warn!(target: "workbench", "retention did not start: {error}");
        }
    }
}

#[cfg(test)]
#[path = "retention_tests.rs"]
mod tests;
