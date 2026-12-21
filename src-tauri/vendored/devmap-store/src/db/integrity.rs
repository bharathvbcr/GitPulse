//! Recognising a store file whose pages are damaged.
//!
//! Damage inside the full-text index's shadow tables made every remedy the
//! store named fail with the same "database disk image is malformed", while a
//! plain `build` compared hashes, found nothing changed and exited 0 over a
//! store whose search errored. The store now reports it (`status`, through
//! [`Store::search_index_damage`]) and `build` refuses to write to it. Setting a
//! damaged file aside and building again was tried and parked: see
//! `docs/devmap/design/auto-quarantine-parked.md`.

use super::{FtsDamage, Store};
use std::io::Read;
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
    pub(super) fn read(db_path: &Path) -> Option<Self> {
        let mut main_file = std::fs::File::open(db_path).ok()?;
        let main_meta = main_file.metadata().ok()?;
        let main_len = main_meta.len();
        let mut header = [0u8; 100];
        main_file.read_exact(&mut header).ok()?;
        let file_change_counter =
            u32::from_be_bytes([header[24], header[25], header[26], header[27]]);
        let db_page_count = u32::from_be_bytes([header[28], header[29], header[30], header[31]]);
        let is_wal_format = header[18] == 2 && header[19] == 2;
        let (main_mtime_sec, main_mtime_nsec) = system_time_parts(main_meta.modified().ok()?);

        let wal_path = crate::seed::sidecar(db_path, "-wal");
        let (wal_checkpoint_seq, wal_salt1, wal_salt2, wal_len) =
            match std::fs::File::open(&wal_path) {
                Ok(mut wal_file) => {
                    let len = wal_file.metadata().ok().map_or(0, |m| m.len());
                    if len >= 32 {
                        let mut wal_hdr = [0u8; 32];
                        if wal_file.read_exact(&mut wal_hdr).is_ok() {
                            (
                                u32::from_be_bytes([
                                    wal_hdr[12],
                                    wal_hdr[13],
                                    wal_hdr[14],
                                    wal_hdr[15],
                                ]),
                                u32::from_be_bytes([
                                    wal_hdr[16],
                                    wal_hdr[17],
                                    wal_hdr[18],
                                    wal_hdr[19],
                                ]),
                                u32::from_be_bytes([
                                    wal_hdr[20],
                                    wal_hdr[21],
                                    wal_hdr[22],
                                    wal_hdr[23],
                                ]),
                                len,
                            )
                        } else {
                            (0, 0, 0, len)
                        }
                    } else {
                        (0, 0, 0, len)
                    }
                }
                Err(_) => (0, 0, 0, 0),
            };

        let wal_mx_frame = if wal_len >= 32 {
            let shm_path = crate::seed::sidecar(db_path, "-shm");
            match std::fs::File::open(&shm_path) {
                Ok(mut shm_file) => {
                    let mut shm_hdr = [0u8; 48];
                    if shm_file.read_exact(&mut shm_hdr).is_ok() {
                        u32::from_le_bytes([shm_hdr[16], shm_hdr[17], shm_hdr[18], shm_hdr[19]])
                    } else {
                        0
                    }
                }
                Err(_) => 0,
            }
        } else {
            0
        };

        Some(Self {
            file_change_counter,
            db_page_count,
            is_wal_format,
            wal_checkpoint_seq,
            wal_salt1,
            wal_salt2,
            wal_mx_frame,
            wal_len,
            main_len,
            main_mtime_sec,
            main_mtime_nsec,
        })
    }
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

impl Store {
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
        let Some(snap) = StoreFileWalSnapshot::read(db_path) else {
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
        if snap.wal_len == 0 && snap.is_wal_format {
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
        if snap.wal_len == 0 && !snap.is_wal_format {
            // Rollback journal mode increments `file_change_counter` on every
            // SQLite write. If a companion sidecar is present, require it to
            // agree as well; if absent (e.g. a sealed immutable 0444 snapshot),
            // the header counters suffice.
            if let Some((side_token, side_len, side_sec, side_nsec)) =
                read_watermark_sidecar(db_path)
            {
                return Ok(side_token == stored_token
                    && side_len == snap.main_len
                    && side_sec == snap.main_mtime_sec
                    && side_nsec == snap.main_mtime_nsec);
            }
        }
        Ok(true)
    }

    /// Persist a verified FTS5 integrity watermark for `generation_id` on
    /// writable connections. Strictly a no-op for in-memory, read-only, or
    /// immutable connections.
    pub(super) fn record_fts_watermark(
        conn: &rusqlite::Connection,
        db_path: Option<&Path>,
        generation_id: u32,
        whole_verified: bool,
    ) -> rusqlite::Result<()> {
        let Some(db_path) = db_path else {
            return Ok(());
        };
        if conn.is_readonly(rusqlite::MAIN_DB)? {
            return Ok(());
        }
        if !Self::relation_is_table(conn, "fts_integrity_watermark")? {
            conn.execute_batch(crate::schema::FTS_INTEGRITY_WATERMARK_TABLE)?;
        }
        let whole_int = i64::from(whole_verified);
        let token = next_watermark_token();
        let journal_mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;

        let upsert = |cc: u32,
                      pages: u32,
                      ckpt_seq: u32,
                      salt1: u32,
                      salt2: u32,
                      mx_frame: u32,
                      wal_len: u64|
         -> rusqlite::Result<()> {
            conn.execute(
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
            Ok(())
        };

        if journal_mode.eq_ignore_ascii_case("wal") {
            let mut checkpoint_busy = false;
            for _attempt in 0..2 {
                let Some(before) = StoreFileWalSnapshot::read(db_path) else {
                    return Ok(());
                };
                upsert(
                    before.file_change_counter,
                    before.db_page_count,
                    0,
                    0,
                    0,
                    0,
                    0,
                )?;
                let busy: i64 =
                    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
                if busy != 0 {
                    checkpoint_busy = true;
                    break;
                }
                let Some(after) = StoreFileWalSnapshot::read(db_path) else {
                    return Ok(());
                };
                if after.wal_len == 0
                    && after.file_change_counter == before.file_change_counter
                    && after.db_page_count == before.db_page_count
                {
                    write_watermark_sidecar(db_path, token, &after);
                    return Ok(());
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
                    let Some(before) = StoreFileWalSnapshot::read(db_path) else {
                        break;
                    };
                    let pred_mx = before.wal_mx_frame.saturating_add(1);
                    let pred_len = before
                        .wal_len
                        .max(32 + u64::from(pred_mx) * (24 + page_size));
                    upsert(
                        before.file_change_counter,
                        before.db_page_count,
                        before.wal_checkpoint_seq,
                        before.wal_salt1,
                        before.wal_salt2,
                        pred_mx,
                        pred_len,
                    )?;
                    let Some(after) = StoreFileWalSnapshot::read(db_path) else {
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
                        break;
                    }
                }
            }
            return Ok(());
        }

        // Rollback journal mode: each commit increments `file_change_counter` by 1.
        for _attempt in 0..2 {
            let Some(before) = StoreFileWalSnapshot::read(db_path) else {
                return Ok(());
            };
            let pred_cc = before.file_change_counter.wrapping_add(1);
            upsert(pred_cc, before.db_page_count, 0, 0, 0, 0, 0)?;
            let Some(after) = StoreFileWalSnapshot::read(db_path) else {
                return Ok(());
            };
            if after.file_change_counter == pred_cc && after.db_page_count == before.db_page_count {
                write_watermark_sidecar(db_path, token, &after);
                return Ok(());
            }
        }
        Ok(())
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
            let check = (|| -> rusqlite::Result<Option<String>> {
                let mut stmt = conn.prepare(&format!("PRAGMA integrity_check(\"{table}\")"))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let message: String = row.get(0)?;
                    if !message.eq_ignore_ascii_case("ok") {
                        return Ok(Some(format!("`{table}` failed integrity check: {message}")));
                    }
                }
                Ok(None)
            })();
            match check {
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
