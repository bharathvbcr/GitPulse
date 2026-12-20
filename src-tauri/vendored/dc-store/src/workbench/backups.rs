//! Retention for the `<profile>.pre-schema-<version>.bak` copies a schema
//! upgrade leaves beside the profile.
//!
//! Every upgrade writes a whole copy of the profile (`VACUUM INTO`) and, before
//! this module, nothing ever removed one: a profile that moved through four
//! schema versions held four extra copies of itself. The rules:
//!
//! * Pruning runs only right after this call wrote a new backup and verified it
//!   (see `backup_profile`). A plain open, a read, and the resumption of an
//!   interrupted upgrade (whose backup already exists) never delete anything.
//! * The newest `keep` backups are kept, ordered by the schema version in the
//!   name, numerically. The backup just written always counts and is never
//!   removed, so `keep` is at least one by construction.
//! * A backup that fails verification (cannot be opened read-only, fails
//!   `PRAGMA quick_check`, or holds a different schema version than its name
//!   says) never counts toward `keep`, and is left in place and reported rather
//!   than deleted: it may be the only evidence of what went wrong.
//! * Only `<profile>.pre-schema-<digits>.bak` regular files are candidates. The
//!   `pre-tasks-retire` copy, `*.partial` files and anything else are not.
//! * Each removal is named on stderr and in the returned [`PruneReport`].
//! * A file the upgrade moved aside because it did not verify, or verified but
//!   no longer matched the profile it was meant to protect
//!   (`<name>.bak.invalid-<unix seconds>[-n]`), is not a candidate: it is never
//!   counted and never removed. The upgrade names it in
//!   [`PruneReport::unverified`] as `...; moved aside to <path>`, and the
//!   tasks-retire path in `Retired::moved_aside`. At most [`MAX_MOVED_ASIDE`]
//!   may sit beside one backup name: past that the upgrade fails closed rather
//!   than move another, and [`moved_aside_copies`] lists them for an operator.

use rusqlite::{Connection, OpenFlags};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

/// Environment variable that sets the retention for every handle opened by this
/// process: a positive integer (keep that many) or `all` (keep every backup).
pub const KEEP_BACKUPS_ENV: &str = "DC_STORE_KEEP_BACKUPS";

/// How many `pre-schema` backups are kept when nothing says otherwise.
pub const DEFAULT_KEPT_BACKUPS: usize = 2;

/// How many `pre-schema` backups survive an upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupRetention {
    /// Keep the newest `n` verified backups, the one just written among them.
    Keep(NonZeroUsize),
    /// Never remove a backup.
    KeepAll,
}

impl Default for BackupRetention {
    fn default() -> Self {
        Self::Keep(NonZeroUsize::new(DEFAULT_KEPT_BACKUPS).expect("the default is positive"))
    }
}

impl BackupRetention {
    /// Keep the newest `n`; `None` for zero, which would delete the backup an
    /// upgrade has only just made.
    pub fn keep(n: usize) -> Option<Self> {
        NonZeroUsize::new(n).map(Self::Keep)
    }

    /// Reads a setting: `all` (any case) or a positive integer.
    pub fn parse(setting: &str) -> Result<Self, String> {
        let setting = setting.trim();
        if setting.eq_ignore_ascii_case("all") {
            return Ok(Self::KeepAll);
        }
        // Digits only: `usize::parse` would also take a leading `+`.
        let digits = !setting.is_empty() && setting.bytes().all(|b| b.is_ascii_digit());
        match setting.parse::<usize>().ok().filter(|_| digits) {
            Some(n) => Self::keep(n).ok_or_else(|| {
                "0 would delete the backup an upgrade has just made; use a positive number or \"all\""
                    .to_string()
            }),
            None => Err(format!(
                "{setting:?} is neither a positive number nor \"all\""
            )),
        }
    }

    /// The process-wide setting from [`KEEP_BACKUPS_ENV`]. An unset variable is
    /// the default. A value that cannot be read keeps every backup, loudly: a
    /// retention setting nobody can parse must not become permission to delete.
    pub(crate) fn from_environment() -> Self {
        match std::env::var(KEEP_BACKUPS_ENV) {
            Err(std::env::VarError::NotPresent) => Self::default(),
            Err(std::env::VarError::NotUnicode(_)) => {
                eprintln!("dc-store: {KEEP_BACKUPS_ENV} is not valid UTF-8; keeping every backup");
                Self::KeepAll
            }
            Ok(value) => Self::parse(&value).unwrap_or_else(|reason| {
                eprintln!("dc-store: {KEEP_BACKUPS_ENV}: {reason}; keeping every backup");
                Self::KeepAll
            }),
        }
    }
}

/// How many moved-aside copies (`<backup name>.invalid-*`) may sit beside one
/// backup name. The upgrade never deletes one, because it may be the only copy
/// of something; past this many it refuses to move another aside and fails
/// closed, so a profile that keeps meeting unusable or out-of-date backups is
/// surfaced to an operator instead of filling the disk with profile-sized files.
pub const MAX_MOVED_ASIDE: usize = 8;

/// What a prune pass did, for the host to log and for `store.upgrade` to report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Full paths of the backups removed.
    pub removed: Vec<String>,
    /// Older backups that failed verification: not counted, not removed. When
    /// the upgrade itself found an unusable file at the name of the backup it
    /// needed, an entry reading `<path>: <reason>; moved aside to <path>` is
    /// added too: that file was renamed (never deleted) and a fresh copy written.
    pub unverified: Vec<String>,
    /// Backups that should have been removed and could not be.
    pub errors: Vec<String>,
}

/// A copy is readable when it opens read-only, passes `PRAGMA quick_check`,
/// and (when the schema it should hold is known) reads back that version from
/// `work_meta`, so a truncated, empty or mislabelled file is not a backup.
pub(super) fn verify(path: &Path, expected_version: Option<i64>) -> Result<(), String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("it cannot be opened: {error}"))?;
    let verdict: String = conn
        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
        .map_err(|error| format!("it cannot be read: {error}"))?;
    if verdict != "ok" {
        return Err(format!("it fails PRAGMA quick_check: {verdict}"));
    }
    if let Some(expected) = expected_version {
        let found: i64 = conn
            .query_row("SELECT version FROM work_meta WHERE id=1", [], |row| {
                row.get(0)
            })
            .map_err(|error| format!("its schema version cannot be read: {error}"))?;
        if found != expected {
            return Err(format!(
                "it holds schema {found}, not the {expected} its name says"
            ));
        }
    }
    Ok(())
}

/// Whether `conn`'s database has a table called `table`.
pub(super) fn table_present(conn: &Connection, table: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [table],
        |row| row.get(0),
    )
}

/// A copy of a store that is about to lose `table` is a backup of it only when
/// the copy holds that table and its rows read back. The `pre-tasks-retire`
/// copy has no workbench version to compare, so this is its expectation.
pub(super) fn verify_holds_table(path: &Path, table: &str) -> Result<(), String> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| format!("it cannot be opened: {error}"))?;
    if !table_present(&conn, table).map_err(|error| format!("it cannot be read: {error}"))? {
        return Err(format!("it holds no `{table}` table"));
    }
    let quoted = table.replace('"', "\"\"");
    conn.query_row(&format!("SELECT count(*) FROM \"{quoted}\""), [], |row| {
        row.get::<_, i64>(0)
    })
    .map(|_| ())
    .map_err(|error| format!("its `{table}` rows cannot be read: {error}"))
}

/// Files in `dir` that were moved aside from a backup name and whose file name
/// starts with `prefix`. A directory that cannot be listed is an error, never
/// "none": the bound on moved-aside copies must not fail open.
fn moved_aside_in(dir: &Path, prefix: &str) -> std::io::Result<Vec<PathBuf>> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(prefix) && name.contains(".bak.invalid-"))
        {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// Every copy an upgrade moved aside beside `profile`
/// (`<profile>.pre-*.bak.invalid-*`), for an operator deciding which to keep.
/// The upgrade itself never removes one.
pub fn moved_aside_copies(profile: &Path) -> std::io::Result<Vec<PathBuf>> {
    let Some(name) = profile.file_name().and_then(|name| name.to_str()) else {
        return Ok(Vec::new());
    };
    moved_aside_in(
        profile.parent().unwrap_or(Path::new(".")),
        &format!("{name}.pre-"),
    )
}

/// The copies already moved aside from the backup name `backup`.
pub(super) fn moved_aside_from(backup: &Path) -> std::io::Result<Vec<PathBuf>> {
    let Some(name) = backup.file_name().and_then(|name| name.to_str()) else {
        return Ok(Vec::new());
    };
    moved_aside_in(
        backup.parent().unwrap_or(Path::new(".")),
        &format!("{name}.invalid-"),
    )
}

/// A digest of the rows of `only` (or of every table, when `None`), independent
/// of row order, because `VACUUM INTO` may renumber rowids. Two databases with
/// the same digest hold the same rows in those tables.
pub(super) fn content_digest(conn: &Connection, only: Option<&str>) -> rusqlite::Result<u64> {
    use rusqlite::types::ValueRef;
    use std::hash::{DefaultHasher, Hash, Hasher};
    let tables: Vec<String> = match only {
        Some(table) => vec![table.to_string()],
        None => conn
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type='table' AND substr(name,1,7)<>'sqlite_' ORDER BY name",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?,
    };
    let mut digest = DefaultHasher::new();
    for table in tables {
        let quoted = table.replace('"', "\"\"");
        let mut stmt = conn.prepare(&format!("SELECT * FROM \"{quoted}\""))?;
        let columns = stmt.column_count();
        let mut rows = stmt.query([])?;
        let (mut count, mut sum) = (0u64, 0u64);
        while let Some(row) = rows.next()? {
            let mut row_hash = DefaultHasher::new();
            for column in 0..columns {
                match row.get_ref(column)? {
                    ValueRef::Null => 0u8.hash(&mut row_hash),
                    ValueRef::Integer(v) => (1u8, v).hash(&mut row_hash),
                    ValueRef::Real(v) => (2u8, v.to_bits()).hash(&mut row_hash),
                    ValueRef::Text(v) => (3u8, v).hash(&mut row_hash),
                    ValueRef::Blob(v) => (4u8, v).hash(&mut row_hash),
                }
            }
            count += 1;
            sum = sum.wrapping_add(row_hash.finish());
        }
        (table, count, sum).hash(&mut digest);
    }
    Ok(digest.finish())
}

/// The schema version in `<profile>.pre-schema-<version>.bak`, and only that
/// exact shape: no sign, no padding, no suffix after `.bak`.
fn version_of(profile_name: &str, file_name: &str) -> Option<i64> {
    let rest = file_name
        .strip_prefix(profile_name)?
        .strip_prefix(".pre-schema-")?
        .strip_suffix(".bak")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Sets `0o600` permissions on a database or snapshot file on Unix so user
/// profile data is never group- or world-readable.
pub(super) fn set_private_file_permissions(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Outcome of automatically archiving a newer-schema workbench profile and
/// restoring the highest compatible verified pre-migration snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DowngradeRestoreReport {
    /// Schema version found in the newer database that was archived.
    pub from_version: i64,
    /// Schema version of the verified snapshot that was restored.
    pub restored_version: i64,
    /// Timestamped archive path where the newer database was moved.
    pub archived_path: PathBuf,
    /// Verified pre-migration snapshot that was copied back into place.
    pub snapshot_path: PathBuf,
}

fn next_downgrade_archive_path(profile: &Path, found_version: i64) -> PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let base = format!("{}.downgrade-v{found_version}-{now}.bak", profile.display());
    let first = PathBuf::from(&base);
    if std::fs::symlink_metadata(&first).is_err() {
        return first;
    }
    for n in 1usize..10_000 {
        let candidate = PathBuf::from(format!(
            "{}.downgrade-v{found_version}-{now}-{n}.bak",
            profile.display()
        ));
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    first
}

/// Archives `profile` (and any `-wal`/`-shm` companion files) to a timestamped
/// path and restores the highest verified `<profile>.pre-schema-<v>.bak`
/// snapshot with `1 <= v <= max_compatible_version`.
///
/// Returns `Ok(None)` without modifying `profile` when no verified compatible
/// snapshot exists.
pub(super) fn restore_downgrade_snapshot(
    profile: &Path,
    found_version: i64,
    min_compatible_version: i64,
    max_compatible_version: i64,
) -> std::result::Result<Option<DowngradeRestoreReport>, String> {
    let mut best: Option<(i64, PathBuf)> = None;
    for (version, path) in candidates(profile) {
        if version < min_compatible_version || version > max_compatible_version {
            continue;
        }
        if verify(&path, Some(version)).is_ok() {
            best = Some((version, path));
            break;
        }
    }
    let Some((restored_version, snapshot_path)) = best else {
        return Ok(None);
    };

    // Copy and verify into a sibling partial file BEFORE archiving the active
    // database so a disk-full or I/O error never leaves the profile missing.
    let partial = PathBuf::from(format!("{}.restore.partial", profile.display()));
    let _ = std::fs::remove_file(&partial);
    std::fs::copy(&snapshot_path, &partial).map_err(|error| {
        let _ = std::fs::remove_file(&partial);
        format!(
            "could not stage downgrade snapshot {} for restore: {error}",
            snapshot_path.display()
        )
    })?;
    if let Err(error) = set_private_file_permissions(&partial) {
        let _ = std::fs::remove_file(&partial);
        return Err(format!(
            "could not set 0600 permissions on staged restore {}: {error}",
            partial.display()
        ));
    }
    if let Err(reason) = verify(&partial, Some(restored_version)) {
        let _ = std::fs::remove_file(&partial);
        return Err(format!(
            "staged downgrade restore {} failed verification: {reason}",
            partial.display()
        ));
    }

    let archived_path = next_downgrade_archive_path(profile, found_version);
    std::fs::rename(profile, &archived_path).map_err(|error| {
        let _ = std::fs::remove_file(&partial);
        format!(
            "could not archive newer workbench profile {} to {}: {error}",
            profile.display(),
            archived_path.display()
        )
    })?;
    let _ = set_private_file_permissions(&archived_path);

    // Move SQLite WAL/SHM companions alongside the archived newer database so
    // stale WAL frames from the newer schema are never replayed on the restored
    // snapshot and the archived database stays recoverable.
    for suffix in ["-wal", "-shm"] {
        let src_comp = PathBuf::from(format!("{}{suffix}", profile.display()));
        if std::fs::symlink_metadata(&src_comp).is_ok() {
            let dst_comp = PathBuf::from(format!("{}{suffix}", archived_path.display()));
            if let Err(error) = std::fs::rename(&src_comp, &dst_comp) {
                eprintln!(
                    "dc-store: could not archive companion {} to {}: {error}",
                    src_comp.display(),
                    dst_comp.display()
                );
                let _ = std::fs::remove_file(&src_comp);
            } else {
                let _ = set_private_file_permissions(&dst_comp);
            }
        }
    }

    if let Err(error) = std::fs::rename(&partial, profile) {
        // Attempt to put the archived database back if final rename failed.
        let _ = std::fs::rename(&archived_path, profile);
        let _ = std::fs::remove_file(&partial);
        return Err(format!(
            "could not move restored snapshot into {}: {error}",
            profile.display()
        ));
    }
    let _ = set_private_file_permissions(profile);

    eprintln!(
        "dc-store: workbench profile {} was at schema {found_version} (newer than {max_compatible_version}); archived to {} and restored schema {restored_version} snapshot {}",
        profile.display(),
        archived_path.display(),
        snapshot_path.display()
    );

    Ok(Some(DowngradeRestoreReport {
        from_version: found_version,
        restored_version,
        archived_path,
        snapshot_path,
    }))
}

/// Every `pre-schema` backup beside `profile`, newest schema first. An
/// unreadable directory is no candidates: nothing is removed on a listing that
/// could not be made.
pub(super) fn candidates(profile: &Path) -> Vec<(i64, PathBuf)> {
    let (Some(dir), Some(name)) = (
        profile.parent().map(|dir| {
            if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir
            }
        }),
        profile.file_name().and_then(|name| name.to_str()),
    ) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(i64, PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let file_name = entry.file_name();
            let version = version_of(name, file_name.to_str()?)?;
            // A symlink or directory with this name is not ours to delete.
            let regular = std::fs::symlink_metadata(entry.path())
                .map(|meta| meta.file_type().is_file())
                .unwrap_or(false);
            regular.then(|| (version, entry.path()))
        })
        .collect();
    found.sort_by_key(|candidate| std::cmp::Reverse(candidate.0));
    found
}

/// Removes the `pre-schema` backups beyond the newest `retention` keeps.
/// `written` is the backup this call has just made and verified; it is counted
/// first and never removed.
pub(super) fn prune(profile: &Path, written: &Path, retention: BackupRetention) -> PruneReport {
    let mut report = PruneReport::default();
    let BackupRetention::Keep(keep) = retention else {
        return report;
    };
    let mut counted = 1usize;
    for (version, path) in candidates(profile) {
        if path == written {
            continue;
        }
        if counted >= keep.get() {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    eprintln!(
                        "dc-store: removed superseded workbench backup {} (keeping the newest {keep})",
                        path.display()
                    );
                    report.removed.push(path.display().to_string());
                }
                Err(error) => report.errors.push(format!("{}: {error}", path.display())),
            }
        } else {
            match verify(&path, Some(version)) {
                Ok(()) => counted += 1,
                Err(reason) => {
                    eprintln!(
                        "dc-store: workbench backup {} is not counted and was left in place: {reason}",
                        path.display()
                    );
                    report
                        .unverified
                        .push(format!("{}: {reason}", path.display()));
                }
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_directory_is_an_error_not_no_moved_aside_copies() {
        let missing = Path::new("/nonexistent-dc-store-dir/profile.sqlite.pre-schema-1.bak");
        assert!(moved_aside_from(missing).is_err());
        assert!(moved_aside_copies(Path::new("/nonexistent-dc-store-dir/profile.sqlite")).is_err());
    }

    #[test]
    fn settings_parse_to_a_count_or_all_and_zero_is_refused() {
        assert_eq!(
            BackupRetention::parse("2"),
            Ok(BackupRetention::keep(2).unwrap())
        );
        assert_eq!(
            BackupRetention::parse(" 7 "),
            Ok(BackupRetention::keep(7).unwrap())
        );
        assert_eq!(BackupRetention::parse("all"), Ok(BackupRetention::KeepAll));
        assert_eq!(BackupRetention::parse("ALL"), Ok(BackupRetention::KeepAll));
        for bad in ["0", "", "-1", "two", "2.5", "+3"] {
            assert!(BackupRetention::parse(bad).is_err(), "{bad:?} was accepted");
        }
        assert_eq!(
            BackupRetention::default(),
            BackupRetention::keep(2).unwrap()
        );
    }

    #[test]
    fn only_the_exact_pre_schema_shape_is_a_backup() {
        let profile = "workbench.sqlite";
        let version = |name: &str| version_of(profile, name);
        assert_eq!(version("workbench.sqlite.pre-schema-9.bak"), Some(9));
        assert_eq!(version("workbench.sqlite.pre-schema-16.bak"), Some(16));
        for other in [
            "workbench.sqlite.pre-schema-16.bak.partial",
            "workbench.sqlite.pre-tasks-retire.bak",
            "workbench.sqlite.pre-schema-.bak",
            "workbench.sqlite.pre-schema-+3.bak",
            "workbench.sqlite.pre-schema-1x.bak",
            "other.sqlite.pre-schema-3.bak",
            "workbench.sqlite.compacted",
            "workbench.sqlite",
        ] {
            assert_eq!(version(other), None, "{other}");
        }
    }

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "dc-store-backups-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn downgrade_restore_archives_newer_db_and_restores_highest_compatible_snapshot() {
        let dir = TempDir::new("downgrade-restore");
        let profile = dir.path().join("workbench.sqlite");
        // Seed a valid profile at WORKBENCH_SCHEMA via Store::open + workbench_request.
        {
            let store = crate::Store::open(&profile).expect("open");
            store
                .workbench_request("items.list", r#"{"limit":1}"#)
                .expect("init workbench");
        }
        let target = crate::workbench::WORKBENCH_SCHEMA;
        let newer = target + 1;

        // Create two verified snapshots: target-1 and target.
        let snap_older = dir
            .path()
            .join(format!("workbench.sqlite.pre-schema-{}.bak", target - 1));
        let snap_match = dir
            .path()
            .join(format!("workbench.sqlite.pre-schema-{target}.bak"));
        {
            let conn = Connection::open(&profile).expect("open raw");
            conn.execute("VACUUM INTO ?1", [snap_match.to_str().unwrap()])
                .expect("vacuum match");
            conn.execute("VACUUM INTO ?1", [snap_older.to_str().unwrap()])
                .expect("vacuum older");
        }
        // Stamp snap_older at target - 1 so it verifies at target - 1.
        Connection::open(&snap_older)
            .expect("open older")
            .execute("UPDATE work_meta SET version=?1 WHERE id=1", [target - 1])
            .expect("stamp older");

        // Bump active profile to newer version (`WORKBENCH_SCHEMA + 1`) and create a dummy -wal.
        Connection::open(&profile)
            .expect("open active")
            .execute("UPDATE work_meta SET version=?1 WHERE id=1", [newer])
            .expect("stamp newer");
        let wal = dir.path().join("workbench.sqlite-wal");
        std::fs::write(&wal, b"newer-wal-bytes").expect("write wal");

        // Opening via Store::open must archive newer DB (and -wal) and restore `target` snapshot.
        let store = crate::Store::open(&profile).expect("open after downgrade");
        store
            .workbench_request("items.list", r#"{"limit":1}"#)
            .expect("items.list must succeed after downgrade restore");

        // Active profile must now be at `target`.
        let active_version: i64 = Connection::open(&profile)
            .unwrap()
            .query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(active_version, target);

        // Newer DB must be archived (not deleted), and its -wal companion archived alongside it.
        let archived: Vec<PathBuf> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    n.starts_with(&format!("workbench.sqlite.downgrade-v{newer}-"))
                        && n.ends_with(".bak")
                })
            })
            .collect();
        assert_eq!(archived.len(), 1, "expected exactly one archived newer db");
        let archived_version: i64 = Connection::open_with_flags(
            &archived[0],
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap()
        .query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))
        .unwrap();
        assert_eq!(archived_version, newer);
        let archived_wal = PathBuf::from(format!("{}-wal", archived[0].display()));
        assert!(
            archived_wal.is_file(),
            "WAL companion must be archived beside newer DB"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&profile).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o600,
                "restored workbench.sqlite must have 0o600 permissions"
            );
            let arch_mode = std::fs::metadata(&archived[0])
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                arch_mode, 0o600,
                "archived workbench.sqlite must have 0o600 permissions"
            );
        }
    }

    #[test]
    fn downgrade_without_compatible_snapshot_leaves_newer_db_untouched() {
        let dir = TempDir::new("downgrade-no-snap");
        let profile = dir.path().join("workbench.sqlite");
        {
            let store = crate::Store::open(&profile).expect("open");
            store
                .workbench_request("items.list", r#"{"limit":1}"#)
                .expect("init workbench");
        }
        let newer = crate::workbench::WORKBENCH_SCHEMA + 1;
        Connection::open(&profile)
            .unwrap()
            .execute("UPDATE work_meta SET version=?1 WHERE id=1", [newer])
            .unwrap();

        let store = crate::Store::open(&profile).expect("open");
        let err = store
            .workbench_request("items.list", r#"{"limit":1}"#)
            .expect_err("must still refuse schema_unsupported when no snapshot exists");
        assert_eq!(err.code, "schema_unsupported");
        let active_version: i64 = Connection::open(&profile)
            .unwrap()
            .query_row("SELECT version FROM work_meta WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(active_version, newer);
    }
}
