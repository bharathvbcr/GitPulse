//! One owner for "has this store changed since I last looked".
//!
//! SQLite's `data_version` changes, on a connection, whenever *another*
//! connection commits, in this process or any other. Two things in the host
//! ask that question of the workbench profile: the external-change watcher
//! (to tell the window that an agent wrote a task) and the verdict memo (to
//! know whether the verdicts it holds are still the verdicts in the store).
//! Both hold a connection of their own that never writes, both read the counter
//! on it, and both must notice that the file under the path has been replaced,
//! because a connection keeps reading the file it opened. This is that
//! connection, its file identity and the counter read; what each does with the
//! answer (announce it, drop a held answer) is theirs.
//!
//! The counter is read in autocommit: the statement ends before the call
//! returns, so the connection never holds a read transaction between calls and
//! never pins the write-ahead log against a checkpoint.

use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A file written this recently when it was last looked at is read regardless
/// of whether its size and modification time moved: a second write inside the
/// filesystem's timestamp granularity would leave both as they were. The same
/// "racy" rule git applies to its index.
pub(crate) const RACY: Duration = Duration::from_secs(2);

/// Size and modification time of one file.
type Stamp = (u64, Option<SystemTime>);

/// The database and its write-ahead log, as `stat` sees them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Fingerprint {
    database: Stamp,
    wal: Option<Stamp>,
}

impl Fingerprint {
    pub(crate) fn of(database: &std::fs::Metadata, path: &Path) -> Self {
        let stamp = |meta: &std::fs::Metadata| (meta.len(), meta.modified().ok());
        Self {
            database: stamp(database),
            wal: std::fs::metadata(wal_of(path)).ok().as_ref().map(stamp),
        }
    }

    /// True when a file was written close enough to `looked_at` that an
    /// unchanged fingerprint proves nothing (see [`RACY`]). A file with no
    /// modification time, or one from the future, is always racy.
    pub(crate) fn racy(&self, looked_at: SystemTime) -> bool {
        [Some(self.database), self.wal]
            .into_iter()
            .flatten()
            .any(|(_, modified)| match modified {
                None => true,
                Some(at) => looked_at.duration_since(at).map_or(true, |age| age < RACY),
            })
    }
}

/// The write-ahead log beside `path`, which is where a WAL-mode commit lands.
pub(crate) fn wal_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push("-wal");
    name.into()
}

/// Outcome of one [`StoreWatcher::poll_status`] pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PollStatus {
    /// The database file does not exist and no connection was held.
    Missing,
    /// A previously watched database file disappeared from disk.
    Vanished,
    /// The watcher just opened the database file and recorded its baseline
    /// `data_version` (no prior version existed to compare against).
    Opened,
    /// Same file identity and no commit detected since the previous poll.
    Unchanged,
    /// The file was replaced on disk or another connection committed.
    Changed,
}

impl PollStatus {
    /// True when a consumer that keeps cached state should re-query the store
    /// (newly opened, replaced/committed, or vanished).
    pub(crate) fn should_refresh(self) -> bool {
        matches!(self, Self::Opened | Self::Changed | Self::Vanished)
    }
}

/// Reusable WAL-fingerprinted `PRAGMA data_version` watcher over a SQLite store.
///
/// Never opens with `SQLITE_OPEN_CREATE`, reads `PRAGMA data_version` in
/// autocommit mode so WAL checkpoints are never pinned, and detects inode
/// replacement via [`FileId::replaced_by`].
pub(crate) struct StoreWatcher {
    connection: Option<ChangeProbe>,
    opened_path: Option<PathBuf>,
    last: Option<i64>,
    /// What the files looked like when `last` was read, and when that was.
    seen: Option<(Fingerprint, SystemTime)>,
    flags: OpenFlags,
    busy: Duration,
    /// `PRAGMA data_version` reads, for tests to assert gating.
    reads: u64,
    /// `ChangeProbe::open` calls, for tests to assert connection reuse.
    opens: u64,
}

impl Default for StoreWatcher {
    fn default() -> Self {
        Self::read_write()
    }
}

impl StoreWatcher {
    /// Creates a watcher with the given SQLite open `flags` (with
    /// `SQLITE_OPEN_CREATE` stripped so idle polling never creates a profile)
    /// and `busy` timeout.
    pub(crate) fn new(flags: OpenFlags, busy: Duration) -> Self {
        Self {
            connection: None,
            opened_path: None,
            last: None,
            seen: None,
            flags: flags.difference(OpenFlags::SQLITE_OPEN_CREATE),
            busy,
            reads: 0,
            opens: 0,
        }
    }

    /// Standard read-write watcher (no `SQLITE_OPEN_CREATE`, 250ms busy timeout).
    pub(crate) fn read_write() -> Self {
        Self::new(
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            Duration::from_millis(250),
        )
    }

    /// Read-only watcher (no `SQLITE_OPEN_CREATE`), suitable for lightweight
    /// probes like `sysload::sampler`.
    pub(crate) fn read_only(busy: Duration) -> Self {
        Self::new(
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            busy,
        )
    }

    /// Drops any held connection and cached fingerprint/version state.
    pub(crate) fn reset(&mut self) {
        self.connection = None;
        self.opened_path = None;
        self.last = None;
        self.seen = None;
    }

    /// The underlying SQLite connection, if currently open.
    pub(crate) fn connection(&self) -> Option<&Connection> {
        self.connection.as_ref().map(ChangeProbe::connection)
    }

    /// Number of `PRAGMA data_version` statements executed by this watcher.
    #[cfg(test)]
    pub(crate) fn reads(&self) -> u64 {
        self.reads
    }

    /// Number of times this watcher opened a `ChangeProbe` connection.
    #[cfg(test)]
    pub(crate) fn opens(&self) -> u64 {
        self.opens
    }

    #[cfg(test)]
    pub(crate) fn clear_seen(&mut self) {
        self.seen = None;
    }

    #[cfg(test)]
    pub(crate) fn seen_fingerprint(&self) -> Option<Fingerprint> {
        self.seen.map(|(fp, _)| fp)
    }

    /// Polls `path` and returns whether another connection committed (or the
    /// file was replaced/vanished) since the previous poll. The first sight of
    /// a profile takes a baseline and returns `Ok(false)`.
    pub(crate) fn poll(&mut self, path: &Path) -> Result<bool, String> {
        Ok(matches!(
            self.poll_status(path)?,
            PollStatus::Changed | PollStatus::Vanished
        ))
    }

    /// Polls `path` and returns the detailed [`PollStatus`].
    pub(crate) fn poll_status(&mut self, path: &Path) -> Result<PollStatus, String> {
        if self.opened_path.as_deref().is_some_and(|p| p != path) {
            self.reset();
        }
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let had = self.connection.take().is_some();
                self.opened_path = None;
                self.last = None;
                self.seen = None;
                return Ok(if had {
                    PollStatus::Vanished
                } else {
                    PollStatus::Missing
                });
            }
            Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
        };
        let identity = FileId::of_metadata(&meta);
        let replaced = self
            .connection
            .as_ref()
            .is_some_and(|probe| probe.opened_as().replaced_by(&identity));
        if replaced {
            self.connection = None;
        }
        let just_opened = self.connection.is_none();
        if just_opened {
            self.connection = Some(ChangeProbe::open(path, self.flags, self.busy)?);
            self.opened_path = Some(path.to_path_buf());
            self.opens += 1;
            self.last = None;
            self.seen = None;
        }
        let fingerprint = Fingerprint::of(&meta, path);
        if let Some((before, looked_at)) = self.seen {
            if before == fingerprint && !fingerprint.racy(looked_at) {
                return Ok(PollStatus::Unchanged);
            }
        }
        let probe = self.connection.as_ref().expect("connection just ensured");
        self.reads += 1;
        let version = match probe.data_version() {
            Ok(version) => version,
            Err(error) => {
                self.connection = None;
                self.opened_path = None;
                self.seen = None;
                return Err(error);
            }
        };
        let status = if replaced || self.last.is_some_and(|last| last != version) {
            PollStatus::Changed
        } else if just_opened {
            PollStatus::Opened
        } else {
            PollStatus::Unchanged
        };
        self.last = Some(version);
        self.seen = Some((fingerprint, SystemTime::now()));
        Ok(status)
    }
}

/// Which file is at a path, as opposed to what is in it: another value means
/// the path now names a different file.
///
/// Windows cannot delete or replace a database another connection holds open,
/// so there the identity is unknown and nothing counts as replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileId(Option<(u64, u64)>);

impl FileId {
    pub(crate) fn of_metadata(metadata: &std::fs::Metadata) -> Self {
        Self(identity(metadata))
    }

    /// The file at `path`; `None` when there is none or it cannot be read.
    pub(crate) fn at(path: &Path) -> Option<Self> {
        std::fs::metadata(path)
            .ok()
            .map(|metadata| Self::of_metadata(&metadata))
    }

    /// True when `self` is a known file and `now` is another one.
    pub(crate) fn replaced_by(&self, now: &Self) -> bool {
        self.0.is_some() && self != now
    }
}

#[cfg(unix)]
fn identity(metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn identity(_metadata: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// A connection to a store file that only asks whether the file changed.
pub(crate) struct ChangeProbe {
    connection: Connection,
    opened_as: FileId,
}

impl ChangeProbe {
    /// Opens `path` with `flags` (never with `SQLITE_OPEN_CREATE`: asking about
    /// a store must not create one).
    pub(crate) fn open(path: &Path, flags: OpenFlags, busy: Duration) -> Result<Self, String> {
        let opened_as = FileId::at(path)
            .ok_or_else(|| format!("cannot open {}: it is not there", path.display()))?;
        let connection = Connection::open_with_flags(path, flags)
            .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
        connection
            .busy_timeout(busy)
            .map_err(|e| format!("cannot configure the change watcher: {e}"))?;
        Ok(Self {
            connection,
            opened_as,
        })
    }

    /// The file this connection was opened on.
    pub(crate) fn opened_as(&self) -> FileId {
        self.opened_as
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    /// `PRAGMA data_version` on this connection.
    pub(crate) fn data_version(&self) -> Result<i64, String> {
        self.connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(|error| format!("cannot read the profile's change counter: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_wal(path: &Path, value: i64) {
        let connection = Connection::open(path).unwrap();
        connection
            .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS t(v INTEGER);")
            .unwrap();
        connection
            .execute("INSERT INTO t(v) VALUES (?1)", [value])
            .unwrap();
    }

    fn settle(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(3600);
        for candidate in [path.to_path_buf(), wal_of(path)] {
            if let Ok(file) = std::fs::OpenOptions::new().write(true).open(&candidate) {
                file.set_modified(old).unwrap();
            }
        }
    }

    #[test]
    fn skips_data_version_when_fingerprints_unchanged_outside_racy_window() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        write_wal(&path, 1);

        let mut watcher = StoreWatcher::read_write();
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Opened);
        settle(&path);
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Unchanged);
        let reads_after_settle = watcher.reads();
        for _ in 0..8 {
            assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Unchanged);
        }
        assert_eq!(
            watcher.reads(),
            reads_after_settle,
            "PRAGMA data_version must be skipped when DB and -wal fingerprints are unchanged outside the 2s RACY window"
        );
        assert_eq!(watcher.opens(), 1);

        // External commit is still detected after settling.
        write_wal(&path, 2);
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Changed);
        assert_eq!(watcher.reads(), reads_after_settle + 1);
    }

    #[test]
    fn rereads_within_racy_window_and_never_creates_missing_db() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");

        let mut watcher = StoreWatcher::new(
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            Duration::from_millis(250),
        );
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Missing);
        assert!(
            !path.exists(),
            "StoreWatcher must strip SQLITE_OPEN_CREATE and never create missing DB"
        );

        write_wal(&path, 1);
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Opened);
        for _ in 0..2 {
            assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Unchanged);
        }
        assert_eq!(
            watcher.reads(),
            3,
            "files modified inside the 2s RACY window must still read PRAGMA data_version"
        );
    }

    #[cfg(unix)]
    #[test]
    fn reopens_cleanly_after_file_replacement_and_detects_vanished() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workbench.sqlite");
        write_wal(&path, 1);

        let mut watcher = StoreWatcher::read_write();
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Opened);
        assert_eq!(watcher.opens(), 1);

        let staged = dir.path().join("staged.sqlite");
        write_wal(&staged, 9);
        std::fs::rename(&staged, &path).unwrap();

        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Changed);
        assert_eq!(
            watcher.opens(),
            2,
            "replaced inode must trigger a clean reopen"
        );

        write_wal(&path, 10);
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Changed);

        std::fs::remove_file(&path).unwrap();
        assert_eq!(watcher.poll_status(&path).unwrap(), PollStatus::Vanished);
        assert!(watcher.connection().is_none());
    }
}
