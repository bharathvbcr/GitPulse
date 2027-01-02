//! Recognising a store file whose pages are damaged.
//!
//! Damage inside the full-text index's shadow tables made every remedy the
//! store named fail with the same "database disk image is malformed", while a
//! plain `build` compared hashes, found nothing changed and exited 0 over a
//! store whose search errored. The store now reports it (`status`, through
//! [`Store::search_index_damage`]) and `build` refuses to write to it. Setting a
//! damaged file aside and building again was tried and parked: see
//! `docs/devmap/design/auto-quarantine-parked.md`.

use super::generation::FtsProbeTier;
use super::{FtsDamage, Store};
use rusqlite::Result;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// On-disk SQLite file header, WAL state, and main-file metadata snapshot used
/// to validate the generation-scoped FTS5 integrity watermark.
///
/// File-header counters, WAL headers/frame counts, and main-file metadata
/// detect external SQLite writes (including WAL checkpoints and rollbacks) and
/// file-level mutations. Silent raw-disk bit rot (in-place storage corruption
/// without file-header, WAL, or metadata changes) still requires `devmap doctor`
/// or `devmap repair`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct StoreFileWalSnapshot {
    pub(super) file_change_counter: u32,
    pub(super) db_page_count: u32,
    pub(super) is_wal_format: bool,
    pub(super) wal_checkpoint_seq: u32,
    pub(super) wal_salt1: u32,
    pub(super) wal_salt2: u32,
    pub(super) wal_mx_frame: u32,
    pub(super) wal_len: u64,
    pub(super) main_len: u64,
    pub(super) main_mtime_sec: i64,
    pub(super) main_mtime_nsec: u32,
}

impl StoreFileWalSnapshot {
    /// The state of `db_path`, as seen beside `conn`, a connection to it.
    ///
    /// Never opens the database or `-shm`: other connections of this process are
    /// usually at work here, and closing any descriptor of either file drops
    /// every SQLite lock the process holds on it. The header comes through
    /// `conn`'s own handle and size and time from `stat`. `-wal` carries no
    /// SQLite locks, so it is opened and read directly.
    ///
    /// `from_frame` is the WAL position to look for the last commit from, 0 for
    /// the start. That reads one frame header per frame, so a caller that does
    /// not need [`Self::wal_mx_frame`] passes `None` and gets 0 there.
    pub(super) fn read(
        conn: &rusqlite::Connection,
        db_path: &Path,
        from_frame: Option<u32>,
    ) -> Option<Self> {
        let main_meta = std::fs::metadata(db_path).ok()?;
        let main_len = main_meta.len();
        let mut header = [0u8; 100];
        if !Store::read_database_start(conn, &mut header).ok()? {
            return None;
        }
        let file_change_counter =
            u32::from_be_bytes([header[24], header[25], header[26], header[27]]);
        let db_page_count = u32::from_be_bytes([header[28], header[29], header[30], header[31]]);
        let is_wal_format = header[18] == 2 && header[19] == 2;
        let (main_mtime_sec, main_mtime_nsec) = system_time_parts(main_meta.modified().ok()?);

        let wal = WalFile::read(&crate::seed::sidecar(db_path, "-wal"), from_frame);

        Some(Self {
            file_change_counter,
            db_page_count,
            is_wal_format,
            wal_checkpoint_seq: wal.checkpoint_seq,
            wal_salt1: wal.salt1,
            wal_salt2: wal.salt2,
            wal_mx_frame: wal.last_commit,
            wal_len: wal.len,
            main_len,
            main_mtime_sec,
            main_mtime_nsec,
        })
    }
}

/// What the `-wal` file says about itself; all zero when it is absent or has no
/// whole header.
#[derive(Default)]
struct WalFile {
    checkpoint_seq: u32,
    salt1: u32,
    salt2: u32,
    len: u64,
    /// The last commit frame. SQLite publishes the same number in `-shm`, which
    /// must not be opened here; see [`StoreFileWalSnapshot::read`].
    last_commit: u32,
}

impl WalFile {
    const HEADER: u64 = 32;
    const FRAME_HEADER: u64 = 24;

    fn read(path: &Path, from_frame: Option<u32>) -> Self {
        let Ok(file) = std::fs::File::open(path) else {
            return Self::default();
        };
        let len = file.metadata().map_or(0, |meta| meta.len());
        let mut header = [0u8; Self::HEADER as usize];
        if !read_exactly_at(&file, &mut header, 0) {
            return Self {
                len,
                ..Self::default()
            };
        }
        let word = |at: usize| {
            u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        let (page_size, salt1, salt2) = (word(8), word(16), word(20));
        Self {
            checkpoint_seq: word(12),
            salt1,
            salt2,
            len,
            last_commit: from_frame.map_or(0, |from| {
                Self::last_commit(&file, page_size, (salt1, salt2), from)
            }),
        }
    }

    /// The last commit at or after `known_frame`, or 0 when that frame is not a
    /// commit of this log (`known_frame` 0 starts at the beginning).
    ///
    /// A log restarts with new salts, so frames left from before carry others
    /// and end the walk. Frames of an open or rolled-back transaction have this
    /// log's salts but no commit mark, and are passed over: SQLite does not
    /// count them either.
    fn last_commit(
        file: &std::fs::File,
        page_size: u32,
        salts: (u32, u32),
        known_frame: u32,
    ) -> u32 {
        if !(512..=65_536).contains(&page_size) || !page_size.is_power_of_two() {
            return 0;
        }
        // `Some(is_commit)` for a frame of this log, `None` for anything else.
        let commit_mark = |frame: u32| -> Option<bool> {
            let offset =
                Self::HEADER + u64::from(frame - 1) * (Self::FRAME_HEADER + u64::from(page_size));
            let mut header = [0u8; Self::FRAME_HEADER as usize];
            if !read_exactly_at(file, &mut header, offset) {
                return None;
            }
            let word = |at: usize| {
                u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
            };
            ((word(8), word(12)) == salts).then(|| word(4) != 0)
        };
        if known_frame != 0 && commit_mark(known_frame) != Some(true) {
            return 0;
        }
        let (mut last, mut frame) = (known_frame, known_frame);
        while let Some(is_commit) = frame.checked_add(1).and_then(commit_mark) {
            frame += 1;
            if is_commit {
                last = frame;
            }
        }
        last
    }
}

fn read_exactly_at(file: &std::fs::File, buf: &mut [u8], offset: u64) -> bool {
    let mut filled = 0;
    while filled < buf.len() {
        match crate::seed::read_file_at(file, &mut buf[filled..], offset + filled as u64) {
            Ok(0) => return false,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    true
}

fn system_time_parts(time: SystemTime) -> (i64, u32) {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => (
            i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            d.subsec_nanos(),
        ),
        Err(e) => {
            let d = e.duration();
            (
                -(i64::try_from(d.as_secs()).unwrap_or(i64::MAX)),
                d.subsec_nanos(),
            )
        }
    }
}

static WATERMARK_TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_watermark_token() -> i64 {
    let seq = WATERMARK_TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mixed = now ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(std::process::id());
    mixed as i64
}

fn read_watermark_sidecar(db_path: &Path) -> Option<(i64, u64, i64, u32)> {
    let sidecar_path = crate::seed::sidecar(db_path, ".fts-watermark");
    let raw = std::fs::read_to_string(&sidecar_path).ok()?;
    let mut parts = raw.split_whitespace();
    if parts.next()? != "v1" {
        return None;
    }
    let token: i64 = parts.next()?.parse().ok()?;
    let main_len: u64 = parts.next()?.parse().ok()?;
    let mtime_sec: i64 = parts.next()?.parse().ok()?;
    let mtime_nsec: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((token, main_len, mtime_sec, mtime_nsec))
}

fn write_watermark_sidecar(db_path: &Path, token: i64, snap: &StoreFileWalSnapshot) {
    let sidecar_path = crate::seed::sidecar(db_path, ".fts-watermark");
    let tmp_path = crate::seed::sidecar(
        db_path,
        &format!(".fts-watermark.tmp.{}", std::process::id()),
    );
    let payload = format!(
        "v1 {token} {} {} {}\n",
        snap.main_len, snap.main_mtime_sec, snap.main_mtime_nsec
    );
    if std::fs::write(&tmp_path, payload).is_ok()
        && std::fs::rename(&tmp_path, &sidecar_path).is_err()
    {
        let _ = std::fs::remove_file(&tmp_path);
    }
}

fn remove_watermark_sidecar(db_path: &Path) {
    let sidecar_path = crate::seed::sidecar(db_path, ".fts-watermark");
    let _ = std::fs::remove_file(&sidecar_path);
}

struct StoredWatermarkRow {
    generation_id: i64,
    file_change_counter: i64,
    db_page_count: i64,
    wal_checkpoint_seq: i64,
    wal_salt1: i64,
    wal_salt2: i64,
    wal_mx_frame: i64,
    wal_len: i64,
    whole_verified: i64,
    watermark_token: i64,
}

/// What a writing handle knows about the full-text index.
///
/// A write appends to the index without reading what it already holds, so it
/// may stamp the result verified only if the index was verified before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FtsVouch {
    /// Not looked at yet: the first write checks it.
    Unasked,
    /// Whole at `generation`, as long as `PRAGMA data_version` still reads
    /// `data_version`: a change there is another connection's commit.
    Whole { generation: u32, data_version: i64 },
    /// Not known to be whole. A reader's own deep check decides.
    Unknown,
}

/// What a stamp does with the generation's `generation_analysis_meta` row.
///
/// A stamp also tells readers that no one has touched the store since that
/// summary was written, so whoever stamps answers for the row as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StoredSummary {
    /// The stamping handle wrote it, or knows no one has changed it.
    Keep,
    /// The stamping handle only looked at the index: it cannot know.
    Drop,
}

/// Where a test can commit from another connection while a stamp is made.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StampStep {
    /// The index is known to be whole, and nothing has been stamped.
    Checked,
    /// The row is committed, and not yet confirmed.
    RowWritten,
}

#[cfg(test)]
thread_local! {
    pub(super) static STAMP_INTERLEAVE: std::cell::Cell<Option<fn(StampStep)>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn fire_stamp_interleave(step: StampStep) {
    if let Some(hook) = STAMP_INTERLEAVE.with(std::cell::Cell::get) {
        hook(step);
    }
}

impl Store {
    fn set_fts_vouch(&self, vouch: FtsVouch) {
        *self.fts_vouch.lock().unwrap_or_else(|e| e.into_inner()) = vouch;
    }

    fn fts_vouch(&self) -> FtsVouch {
        *self.fts_vouch.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn holds_fts_vouch(&self, generation: u32, data_version: i64) -> bool {
        self.fts_vouch()
            == FtsVouch::Whole {
                generation,
                data_version,
            }
    }

    /// The `PRAGMA data_version` at which the index a write is about to add to
    /// was known to be whole, or `None` if it is not.
    ///
    /// The handle's own knowledge, else the stamp on disk, else, once per
    /// handle, the deep check itself. After that a commit by another
    /// connection leaves it unknown rather than paying for the check on every
    /// drain of a long-lived writer.
    pub(super) fn fts_whole_before_write(
        &self,
        conn: &rusqlite::Connection,
    ) -> Result<Option<i64>> {
        if self.db_path.is_none() {
            return Ok(None);
        }
        // Before anything is read, so that a commit from here on counts as later.
        let stamp = Self::connection_stamp(conn)?;
        let whole = Some(stamp.data_version);
        let Some(generation) = Self::latest_generation_id_locked(conn)? else {
            let empty: bool = conn.query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM file_payloads)",
                [],
                |row| row.get(0),
            )?;
            return Ok(whole.filter(|_| empty));
        };
        if self.holds_fts_vouch(generation, stamp.data_version)
            || Self::fts_watermark_matches(conn, self.db_path.as_deref(), generation, true)?
        {
            return Ok(whole);
        }
        if self.fts_vouch() != FtsVouch::Unasked {
            return Ok(None);
        }
        let snapshot = conn.unchecked_transaction()?;
        let symbols = self.generation_counts_locked(&snapshot, generation)?.0;
        let (damage, verified) = self.fts_health_locked(
            &snapshot,
            generation,
            stamp,
            symbols,
            FtsProbeTier::Deep {
                whole: true,
                bypass_watermark: false,
            },
        )?;
        Ok(whole.filter(|_| damage.is_none() && verified))
    }

    /// Stamp the index verified at `generation`, and remember that it is.
    ///
    /// `seen` is the `PRAGMA data_version` it was known to be whole at. If
    /// another connection has committed since, nothing is stamped, and what is
    /// remembered no longer holds.
    pub(super) fn vouch_for_fts(
        &self,
        conn: &rusqlite::Connection,
        generation: u32,
        seen: i64,
        summary: StoredSummary,
    ) -> Result<()> {
        Self::record_fts_watermark(
            conn,
            self.db_path.as_deref(),
            generation,
            true,
            seen,
            summary,
        )?;
        self.set_fts_vouch(FtsVouch::Whole {
            generation,
            data_version: seen,
        });
        Ok(())
    }

    /// Check the index a migration left, and stamp it if it is whole. Nothing
    /// else would until the next build, and every read before then would repeat
    /// the check.
    pub(super) fn vouch_for_a_migrated_index(&self) -> Result<()> {
        if self.full_text_damage.is_some() {
            return Ok(());
        }
        let conn = super::lock_conn(&self.conn)?;
        let Some(generation) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(());
        };
        let Some(seen) = self.fts_whole_before_write(&conn)? else {
            self.withhold_fts_vouch();
            return Ok(());
        };
        #[cfg(test)]
        fire_stamp_interleave(StampStep::Checked);
        self.vouch_for_fts(&conn, generation, seen, StoredSummary::Drop)
    }

    /// Record that a write went into an index nothing vouches for.
    pub(super) fn withhold_fts_vouch(&self) {
        self.set_fts_vouch(FtsVouch::Unknown);
    }

    /// Move the stamp a save made past what this handle wrote after it (prunes,
    /// the vacuum, the build's own history row). The stamp names the file's size
    /// and time, so without this every reader and the next build would read the
    /// whole index again.
    ///
    /// Call under the writer lock, after the last write. Does nothing unless
    /// this handle knows the latest generation's index is whole and no other
    /// connection has committed since.
    pub fn renew_fts_watermark(&self) -> Result<()> {
        let conn = super::lock_conn(&self.conn)?;
        if let Some(latest) = Self::latest_generation_id_locked(&conn)? {
            let seen = Self::connection_stamp(&conn)?.data_version;
            if self.holds_fts_vouch(latest, seen) {
                self.vouch_for_fts(&conn, latest, seen, StoredSummary::Keep)?;
            }
        }
        Ok(())
    }

    /// Number of deep [`Self::check_full_text_index_integrity`] scans executed
    /// on this handle (incremented whenever the FTS5 watermark is absent or
    /// invalidated).
    pub fn fts_deep_check_calls(&self) -> u64 {
        self.fts_deep_check_calls.load(Ordering::Relaxed)
    }

    /// Whether the persisted FTS5 integrity watermark matches `generation_id`
    /// and the current on-disk SQLite file header + WAL/file state.
    ///
    /// Strictly read-only: never writes to the database or filesystem.
    pub(super) fn fts_watermark_matches(
        conn: &rusqlite::Connection,
        db_path: Option<&Path>,
        generation_id: u32,
        require_whole: bool,
    ) -> rusqlite::Result<bool> {
        use rusqlite::OptionalExtension;

        let Some(db_path) = db_path else {
            return Ok(false);
        };
        if !Self::relation_is_table(conn, "fts_integrity_watermark")? {
            return Ok(false);
        }
        let row = conn
            .query_row(
                "SELECT generation_id, file_change_counter, db_page_count,
                        wal_checkpoint_seq, wal_salt1, wal_salt2, wal_mx_frame,
                        wal_len, whole_verified, watermark_token
                   FROM fts_integrity_watermark
                  WHERE singleton = 1",
                [],
                |row| {
                    Ok(StoredWatermarkRow {
                        generation_id: row.get(0)?,
                        file_change_counter: row.get(1)?,
                        db_page_count: row.get(2)?,
                        wal_checkpoint_seq: row.get(3)?,
                        wal_salt1: row.get(4)?,
                        wal_salt2: row.get(5)?,
                        wal_mx_frame: row.get(6)?,
                        wal_len: row.get(7)?,
                        whole_verified: row.get(8)?,
                        watermark_token: row.get(9)?,
                    })
                },
            )
            .optional()?;
        let Some(StoredWatermarkRow {
            generation_id: stored_gen,
            file_change_counter: stored_cc,
            db_page_count: stored_pages,
            wal_checkpoint_seq: stored_ckpt_seq,
            wal_salt1: stored_salt1,
            wal_salt2: stored_salt2,
            wal_mx_frame: stored_mx_frame,
            wal_len: stored_wal_len,
            whole_verified: stored_whole,
            watermark_token: stored_token,
        }) = row
        else {
            return Ok(false);
        };
        if stored_gen != i64::from(generation_id) {
            return Ok(false);
        }
        if require_whole && stored_whole == 0 {
            return Ok(false);
        }
        // A record made over an empty WAL (position 0) is refused by the length
        // below when there is one now, without looking through it.
        let from_frame = u32::try_from(stored_mx_frame).ok().filter(|at| *at != 0);
        let Some(snap) = StoreFileWalSnapshot::read(conn, db_path, from_frame) else {
            return Ok(false);
        };
        let header_and_wal_match = stored_cc == i64::from(snap.file_change_counter)
            && stored_pages == i64::from(snap.db_page_count)
            && stored_ckpt_seq == i64::from(snap.wal_checkpoint_seq)
            && stored_salt1 == i64::from(snap.wal_salt1)
            && stored_salt2 == i64::from(snap.wal_salt2)
            && stored_mx_frame == i64::from(snap.wal_mx_frame)
            && stored_wal_len == i64::try_from(snap.wal_len).unwrap_or(-1);
        if !header_and_wal_match {
            return Ok(false);
        }
        if snap.wal_len != 0 {
            // The token says that the writer saw this position come true.
            return Ok(read_watermark_sidecar(db_path)
                .is_some_and(|(side_token, ..)| side_token == stored_token));
        }
        if snap.is_wal_format {
            // In WAL mode, SQLite does not increment `file_change_counter` on
            // ordinary data-page updates followed by a clean close checkpoint.
            // Require the companion `.fts-watermark` metadata token to match
            // main-file size and mtime so any external WAL write + close
            // invalidates the watermark automatically.
            let Some((side_token, side_len, side_sec, side_nsec)) = read_watermark_sidecar(db_path)
            else {
                return Ok(false);
            };
            return Ok(side_token == stored_token
                && side_len == snap.main_len
                && side_sec == snap.main_mtime_sec
                && side_nsec == snap.main_mtime_nsec);
        }
        // Rollback journal mode increments `file_change_counter` on every
        // SQLite write. If a companion sidecar is present, require it to
        // agree as well; if absent (e.g. a sealed immutable 0444 snapshot),
        // the header counters suffice.
        if let Some((side_token, side_len, side_sec, side_nsec)) = read_watermark_sidecar(db_path) {
            return Ok(side_token == stored_token
                && side_len == snap.main_len
                && side_sec == snap.main_mtime_sec
                && side_nsec == snap.main_mtime_nsec);
        }
        Ok(true)
    }

    /// Persist a verified FTS5 integrity watermark for `generation_id` on
    /// writable connections. Strictly a no-op for in-memory, read-only, or
    /// immutable connections.
    ///
    /// The stamp names the file as it is now, and `seen` is the `PRAGMA
    /// data_version` the index was read at. If another connection has committed
    /// in between, what it did was not looked at, and this handle stamps nothing.
    /// It writes nothing either: that commit may have been another handle's stamp
    /// of the same index, and a write here would end it.
    pub(super) fn record_fts_watermark(
        conn: &rusqlite::Connection,
        db_path: Option<&Path>,
        generation_id: u32,
        whole_verified: bool,
        seen: i64,
        summary: StoredSummary,
    ) -> rusqlite::Result<()> {
        let Some(db_path) = db_path else {
            return Ok(());
        };
        if conn.is_readonly(rusqlite::MAIN_DB)? {
            return Ok(());
        }
        let token = next_watermark_token();
        let confirmed = Self::write_fts_watermark(
            conn,
            db_path,
            (generation_id, whole_verified, token),
            seen,
            summary,
        );
        if !matches!(confirmed, Ok(true)) {
            // A row of this call's holds a prediction that did not come true, and
            // a later write could reach it, or it covers a commit nobody read. If
            // this fails too, or the process dies first, a WAL store's row stays
            // but is refused: nothing wrote its token to the sidecar. A
            // rollback-journal store may lack the sidecar, but there the row is
            // written only for a store nobody else had changed, the prediction
            // is only ever too low, and the counter it names only rises.
            //
            // Any other row is another handle's, and not this one's to judge.
            let _ = conn.execute(
                "DELETE FROM fts_integrity_watermark WHERE watermark_token = ?1",
                [token],
            );
        }
        confirmed.map(|_| ())
    }

    /// Write the row and check that it describes the store it is now part of.
    /// `Ok(true)` only when it does; the sidecar is written only then.
    ///
    /// Writing the row moves the position it has to name, so the position is
    /// predicted. The prediction is too high when the log holds a commit that
    /// SQLite never published, left by a writer that was killed.
    fn write_fts_watermark(
        conn: &rusqlite::Connection,
        db_path: &Path,
        (generation_id, whole_verified, token): (u32, bool, i64),
        seen: i64,
        summary: StoredSummary,
    ) -> rusqlite::Result<bool> {
        if !Self::relation_is_table(conn, "fts_integrity_watermark")? {
            conn.execute_batch(crate::schema::FTS_INTEGRITY_WATERMARK_TABLE)?;
        }
        let whole_int = i64::from(whole_verified);
        let journal_mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        let unmoved =
            || -> rusqlite::Result<bool> { Ok(Self::connection_stamp(conn)?.data_version == seen) };
        // Asked after `after` was read: a foreign commit before that read has
        // moved `data_version`, and one after it leaves the file unlike `after`.
        let confirm = |after: &StoreFileWalSnapshot| -> rusqlite::Result<bool> {
            if !unmoved()? {
                return Ok(false);
            }
            write_watermark_sidecar(db_path, token, after);
            Ok(true)
        };

        // One transaction, so that no other connection commits between the question
        // and the row. `false`, with nothing written, if one already had.
        let upsert = |cc: u32,
                      pages: u32,
                      ckpt_seq: u32,
                      salt1: u32,
                      salt2: u32,
                      mx_frame: u32,
                      wal_len: u64|
         -> rusqlite::Result<bool> {
            let tx = rusqlite::Transaction::new_unchecked(
                conn,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            if !unmoved()? {
                return Ok(false);
            }
            if summary == StoredSummary::Drop
                && Self::relation_is_table(&tx, "generation_analysis_meta")?
            {
                tx.execute(
                    "DELETE FROM generation_analysis_meta WHERE generation_id = ?1",
                    [generation_id],
                )?;
            }
            tx.execute(
                "INSERT INTO fts_integrity_watermark
                    (singleton, generation_id, file_change_counter, db_page_count,
                     wal_checkpoint_seq, wal_salt1, wal_salt2, wal_mx_frame,
                     wal_len, whole_verified, watermark_token)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(singleton) DO UPDATE SET
                     generation_id = excluded.generation_id,
                     file_change_counter = excluded.file_change_counter,
                     db_page_count = excluded.db_page_count,
                     wal_checkpoint_seq = excluded.wal_checkpoint_seq,
                     wal_salt1 = excluded.wal_salt1,
                     wal_salt2 = excluded.wal_salt2,
                     wal_mx_frame = excluded.wal_mx_frame,
                     wal_len = excluded.wal_len,
                     whole_verified = excluded.whole_verified,
                     watermark_token = excluded.watermark_token",
                rusqlite::params![
                    i64::from(generation_id),
                    i64::from(cc),
                    i64::from(pages),
                    i64::from(ckpt_seq),
                    i64::from(salt1),
                    i64::from(salt2),
                    i64::from(mx_frame),
                    i64::try_from(wal_len).unwrap_or(0),
                    whole_int,
                    token,
                ],
            )?;
            tx.commit()?;
            #[cfg(test)]
            fire_stamp_interleave(StampStep::RowWritten);
            Ok(true)
        };

        if journal_mode.eq_ignore_ascii_case("wal") {
            let mut checkpoint_busy = false;
            for _attempt in 0..2 {
                let Some(before) = StoreFileWalSnapshot::read(conn, db_path, None) else {
                    return Ok(false);
                };
                if !upsert(
                    before.file_change_counter,
                    before.db_page_count,
                    0,
                    0,
                    0,
                    0,
                    0,
                )? {
                    return Ok(false);
                }
                // No wait: a reader holds the WAL for as long as it reads, and
                // that case is handled below.
                let (busy, _, _) = Self::truncate_wal(conn, std::time::Duration::ZERO)?;
                if busy != 0 {
                    checkpoint_busy = true;
                    break;
                }
                let Some(after) = StoreFileWalSnapshot::read(conn, db_path, None) else {
                    return Ok(false);
                };
                if after.wal_len == 0
                    && after.file_change_counter == before.file_change_counter
                    && after.db_page_count == before.db_page_count
                {
                    return confirm(&after);
                }
            }
            if checkpoint_busy {
                // Another reader held the WAL so TRUNCATE could not empty it.
                // Record the exact active WAL frame state with autocheckpoint
                // paused so subsequent readers still match until another write
                // advances the WAL.
                remove_watermark_sidecar(db_path);
                let prev_autockpt: i64 =
                    conn.query_row("PRAGMA wal_autocheckpoint", [], |r| r.get(0))?;
                let page_size: u64 =
                    conn.query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))? as u64;
                let _ = conn.query_row("PRAGMA wal_autocheckpoint = 0", [], |_| Ok(()));
                struct AutoCkptGuard<'a>(&'a rusqlite::Connection, i64);
                impl Drop for AutoCkptGuard<'_> {
                    fn drop(&mut self) {
                        let _ = self.0.query_row(
                            &format!("PRAGMA wal_autocheckpoint = {}", self.1),
                            [],
                            |_| Ok(()),
                        );
                    }
                }
                let _guard = AutoCkptGuard(conn, prev_autockpt);
                for _attempt in 0..2 {
                    let Some(before) = StoreFileWalSnapshot::read(conn, db_path, Some(0)) else {
                        break;
                    };
                    let pred_mx = before.wal_mx_frame.saturating_add(1);
                    let pred_len = before
                        .wal_len
                        .max(32 + u64::from(pred_mx) * (24 + page_size));
                    if !upsert(
                        before.file_change_counter,
                        before.db_page_count,
                        before.wal_checkpoint_seq,
                        before.wal_salt1,
                        before.wal_salt2,
                        pred_mx,
                        pred_len,
                    )? {
                        return Ok(false);
                    }
                    let Some(after) = StoreFileWalSnapshot::read(conn, db_path, Some(pred_mx))
                    else {
                        break;
                    };
                    if after.file_change_counter == before.file_change_counter
                        && after.db_page_count == before.db_page_count
                        && after.wal_checkpoint_seq == before.wal_checkpoint_seq
                        && after.wal_salt1 == before.wal_salt1
                        && after.wal_salt2 == before.wal_salt2
                        && after.wal_mx_frame == pred_mx
                        && after.wal_len == pred_len
                    {
                        return confirm(&after);
                    }
                }
            }
            return Ok(false);
        }

        // Rollback journal mode: each commit increments `file_change_counter` by 1.
        for _attempt in 0..2 {
            let Some(before) = StoreFileWalSnapshot::read(conn, db_path, None) else {
                return Ok(false);
            };
            // The row can pass here without a sidecar. A commit that follows it
            // takes the counter past the prediction.
            let pred_cc = before.file_change_counter.wrapping_add(1);
            if !upsert(pred_cc, before.db_page_count, 0, 0, 0, 0, 0)? {
                return Ok(false);
            }
            let Some(after) = StoreFileWalSnapshot::read(conn, db_path, None) else {
                return Ok(false);
            };
            if after.file_change_counter == pred_cc && after.db_page_count == before.db_page_count {
                return confirm(&after);
            }
        }
        Ok(false)
    }
    /// SQLite's targeted check of one table: its b-tree, cells and overflow.
    fn table_damage(conn: &rusqlite::Connection, table: &str) -> rusqlite::Result<Option<String>> {
        let mut stmt = conn.prepare(&format!("PRAGMA integrity_check(\"{table}\")"))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let message: String = row.get(0)?;
            if !message.eq_ignore_ascii_case("ok") {
                return Ok(Some(format!("`{table}` failed integrity check: {message}")));
            }
        }
        Ok(None)
    }

    /// Whether `error`, or anything it wraps, is SQLite's `SQLITE_CORRUPT`.
    ///
    /// By error *code*, never by message: `fts_failure` and `refusal` re-wrap
    /// an error into text, and a substring match on that text would call a
    /// refusal that merely quotes the words "database disk image is malformed"
    /// a damaged file. `SQLITE_NOTADB` is deliberately not included: a file
    /// that is not a database at all may be a file the caller pointed `--db`
    /// at by mistake, and calling that damage is not this function's call.
    pub fn is_database_corrupt(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| {
            cause
                .downcast_ref::<rusqlite::Error>()
                .is_some_and(Self::sqlite_error_is_corrupt)
        })
    }

    /// Whether the damage is confined to the full-text index: the error is the
    /// re-worded read of `nodes_fts` (see [`FtsDamage`]). A store with this
    /// damage still answers every question that does not read the index, so a
    /// caller must not treat the whole file as lost.
    pub fn is_full_text_damage(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| {
            cause
                .downcast_ref::<rusqlite::Error>()
                .is_some_and(Self::sqlite_error_is_full_text_damage)
        })
    }

    /// [`Self::is_full_text_damage`] for an error not yet wrapped, such as the
    /// one a failed open returns.
    pub fn sqlite_error_is_full_text_damage(error: &rusqlite::Error) -> bool {
        matches!(
            error,
            rusqlite::Error::ToSqlConversionFailure(inner)
                if inner.downcast_ref::<FtsDamage>().is_some()
        )
    }

    /// The exact five FTS5 shadow tables backing `nodes_fts`.
    ///
    /// Shared by integrity probing and clean-clone repair so neither can drift
    /// or accidentally match the `nodes_fts_map` view/table.
    pub(super) const FTS_SHADOW_TABLES: [&str; 5] = [
        "nodes_fts_data",
        "nodes_fts_idx",
        "nodes_fts_content",
        "nodes_fts_docsize",
        "nodes_fts_config",
    ];

    /// The five FTS5 shadow tables backing `ask_fts` (schema v32), the BM25
    /// seeding index. Checked and rebuilt alongside `nodes_fts` when present.
    pub(super) const ASK_FTS_SHADOW_TABLES: [&str; 5] = [
        "ask_fts_data",
        "ask_fts_idx",
        "ask_fts_content",
        "ask_fts_docsize",
        "ask_fts_config",
    ];

    /// The five FTS5 shadow tables backing `ask_body_fts` (schema v45), the
    /// bounded symbol body-token BM25 seeding index. Checked and rebuilt
    /// alongside `nodes_fts` and `ask_fts` when present.
    pub(super) const ASK_BODY_FTS_SHADOW_TABLES: [&str; 5] = [
        "ask_body_fts_data",
        "ask_body_fts_idx",
        "ask_body_fts_content",
        "ask_body_fts_docsize",
        "ask_body_fts_config",
    ];

    /// Whether `conn`'s schema has the `ask_fts` index (schema v32 and later).
    pub(super) fn has_ask_fts(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ask_fts'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
    }

    /// Whether `conn`'s schema has the `ask_body_fts` index (schema v45 and later).
    pub(super) fn has_ask_body_fts(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ask_body_fts'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
    }

    /// Deep, read-only integrity check of `nodes_fts` and all five shadow tables,
    /// and of `ask_fts` and its shadow tables when the schema has them.
    ///
    /// Returns `Ok(None)` when healthy, `Ok(Some(detail))` when FTS5 corruption
    /// is detected (B-tree / overflow page damage, unreadable `nodes_fts_config`,
    /// or corrupt non-structure `nodes_fts_data` segment blocks), and `Err(e)`
    /// for non-corruption SQLite errors (such as `SQLITE_BUSY` or `SQLITE_IOERR`).
    ///
    /// Targeted to the full-text indexes and their shadow tables only (never a
    /// full database `PRAGMA integrity_check`), and strictly read-only on `main` so
    /// it works on read-only and immutable connections alike.
    pub(super) fn check_full_text_index_integrity(
        conn: &rusqlite::Connection,
    ) -> rusqlite::Result<Option<String>> {
        use rusqlite::OptionalExtension;

        let is_corrupt = |error: &rusqlite::Error| {
            error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt)
        };

        // 1. Construct the virtual table (reads `nodes_fts_config`) and scan its
        //    row count.
        match conn.query_row("SELECT COUNT(*) FROM nodes_fts", [], |row| {
            row.get::<_, i64>(0)
        }) {
            Ok(_) => {}
            Err(error) if is_corrupt(&error) => {
                return Ok(Some(format!("`nodes_fts` could not be read: {error}")));
            }
            Err(error) => return Err(error),
        }
        let has_ask_fts = Self::has_ask_fts(conn)?;
        if has_ask_fts {
            match conn.query_row("SELECT COUNT(*) FROM ask_fts", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(_) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!("`ask_fts` could not be read: {error}")));
                }
                Err(error) => return Err(error),
            }
        }
        let has_ask_body_fts = Self::has_ask_body_fts(conn)?;
        if has_ask_body_fts {
            match conn.query_row("SELECT COUNT(*) FROM ask_body_fts", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(_) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!("`ask_body_fts` could not be read: {error}")));
                }
                Err(error) => return Err(error),
            }
        }

        // 2. Verify B-tree structure, cell payloads, and overflow pages on each
        //    present shadow table using SQLite's targeted per-table integrity check.
        for table in Self::FTS_SHADOW_TABLES
            .iter()
            .chain(Self::ASK_FTS_SHADOW_TABLES.iter())
            .chain(Self::ASK_BODY_FTS_SHADOW_TABLES.iter())
        {
            let present = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            if present.is_none() {
                continue;
            }
            match Self::table_damage(conn, table) {
                Ok(Some(detail)) => return Ok(Some(detail)),
                Ok(None) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!("`{table}` could not be read: {error}")));
                }
                Err(error) => return Err(error),
            }
        }

        // 3. Walk every FTS5 inverted-index segment block (`id > 10` in
        //    `nodes_fts_data` and `nodes_fts_idx`) via a temporary `fts5vocab`
        //    virtual table. Logical corruption inside a non-structure block
        //    leaves SQLite's B-tree intact so `PRAGMA integrity_check` returns
        //    "ok", whereas `fts5vocab` decodes every segment leaf page and
        //    surfaces `SQLITE_CORRUPT` on read-only and immutable connections.
        struct TempVocabGuard<'a>(&'a rusqlite::Connection);
        impl Drop for TempVocabGuard<'_> {
            fn drop(&mut self) {
                let _ = self
                    .0
                    .execute_batch("DROP TABLE IF EXISTS temp._devmap_fts5_probe");
            }
        }
        let _vocab_guard = TempVocabGuard(conn);
        let mut indexes = vec!["nodes_fts"];
        if has_ask_fts {
            indexes.push("ask_fts");
        }
        if has_ask_body_fts {
            indexes.push("ask_body_fts");
        }
        for index in indexes {
            let vocab_probe = (|| -> rusqlite::Result<()> {
                conn.execute_batch("DROP TABLE IF EXISTS temp._devmap_fts5_probe")?;
                conn.execute_batch(&format!(
                    "CREATE VIRTUAL TABLE temp._devmap_fts5_probe \
                     USING fts5vocab(main, {index}, row)"
                ))?;
                let _: i64 =
                    conn.query_row("SELECT COUNT(*) FROM temp._devmap_fts5_probe", [], |row| {
                        row.get(0)
                    })?;
                Ok(())
            })();
            match vocab_probe {
                Ok(()) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!(
                        "`{index}` segment blocks could not be read: {error}"
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    /// Whether reading the full-text index ALONE fails with `SQLITE_CORRUPT` or
    /// fails targeted per-table / segment-block integrity verification across
    /// `nodes_fts`, `ask_fts` when present, and their shadow tables.
    ///
    /// This is the evidence a corrupt error needs before it may be called
    /// index damage. A statement that reads the index also reads other tables
    /// (`payload_nodes`, `file_rows`, `paths`), so its failure says nothing about
    /// which of them is damaged; a probe that touches only the index does.
    pub(super) fn full_text_index_unreadable(conn: &rusqlite::Connection) -> bool {
        matches!(Self::check_full_text_index_integrity(conn), Ok(Some(_)))
    }

    /// The verdict on a corrupt error from a statement that reads `nodes_fts`
    /// among other tables: index damage (typed, with the repair) only if the
    /// index alone cannot be read, otherwise the error unchanged, which is
    /// damage to the file as a whole. Any error that is not corruption passes
    /// through.
    pub(super) fn fts_verdict(
        conn: &rusqlite::Connection,
        error: rusqlite::Error,
    ) -> rusqlite::Error {
        if error.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseCorrupt) {
            return error;
        }
        if Self::full_text_index_unreadable(conn) {
            super::fts_failure(error)
        } else {
            error
        }
    }

    /// Validate the schema of a connection just opened, telling a store whose
    /// only fault is its full-text index from every other fault.
    ///
    /// `Ok(None)`: valid. `Ok(Some(typed))`: invalid, and the damage is the
    /// index's alone (the index cannot be read, and every other check passes
    /// without it); `typed` is the full-text error a caller can recognise with
    /// [`Self::is_full_text_damage`]. `Err`: anything else, including corruption
    /// the index does not account for; never served.
    pub(super) fn validate_schema_naming_index_damage(
        conn: &rusqlite::Connection,
    ) -> rusqlite::Result<Option<rusqlite::Error>> {
        match Self::validate_schema(conn) {
            Ok(()) => Ok(None),
            Err(error)
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt) =>
            {
                if Self::full_text_index_unreadable(conn)
                    && Self::validate_schema_without_full_text(conn).is_ok()
                {
                    Ok(Some(super::fts_failure(error)))
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// [`Self::is_database_corrupt`] for an error not yet wrapped.
    ///
    /// A corrupt read of the full-text index arrives re-worded as a
    /// [`FtsDamage`] that keeps the SQLite error as its source; it is damage
    /// by construction, so it answers here too.
    pub fn sqlite_error_is_corrupt(error: &rusqlite::Error) -> bool {
        error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt)
            || matches!(
                error,
                rusqlite::Error::ToSqlConversionFailure(inner)
                    if inner.downcast_ref::<FtsDamage>().is_some()
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corruption_is_recognised_by_code_and_not_by_the_words() {
        let corrupt = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            Some("database disk image is malformed".into()),
        );
        assert!(Store::is_database_corrupt(
            &anyhow::Error::from(corrupt).context("while building")
        ));
        // A refusal that merely quotes the message is not damage.
        let quoted = anyhow::anyhow!("note: database disk image is malformed (quoted from a log)");
        assert!(!Store::is_database_corrupt(&quoted));
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        assert!(!Store::is_database_corrupt(&anyhow::Error::from(busy)));
        // A corrupt read of the full-text index is re-worded for the reader and
        // is still damage, through the anyhow chain a tool call carries.
        let corrupt = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            Some("database disk image is malformed".into()),
        );
        let reworded = crate::db::fts_failure(corrupt);
        assert!(Store::sqlite_error_is_corrupt(&reworded));
        assert!(Store::is_database_corrupt(
            &anyhow::Error::from(reworded).context("devmap_search")
        ));
        // Any other error passes through fts_failure unchanged and is not damage.
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        assert!(!Store::sqlite_error_is_corrupt(&crate::db::fts_failure(
            busy
        )));
        // A file that is not a database at all is not called damage on this evidence.
        let not_a_db = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
            None,
        );
        assert!(!Store::is_database_corrupt(&anyhow::Error::from(not_a_db)));
    }
}
