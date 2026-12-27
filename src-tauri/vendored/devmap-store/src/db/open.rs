use super::{
    integrity::FtsVouch, refusal, sidecar_links, GenerationChecks, LazyWalk, ReaderMemory,
    SidecarLinks, Store, WriterLock, WriterLockWait,
};
use crate::schema::CURRENT_SCHEMA_VERSION;
use rusqlite::{Connection, Result, TransactionBehavior};
use std::path::Path;
use std::sync::Mutex;

impl Store {
    /// Make a connection safe to point at a file this process did not write.
    ///
    /// `trusted_schema = OFF` stops SQL stored in the schema (views, triggers,
    /// generated and CHECK expressions) from calling functions with side
    /// effects. It is set before the first statement runs, because the schema
    /// is parsed on first use. Refusing triggers outright is
    /// [`Self::reject_triggers`]; this is the second layer under it.
    pub(super) fn harden_connection(conn: &Connection) -> Result<()> {
        conn.pragma_update(None, "trusted_schema", "OFF")?;
        super::install_sql_statement_tracer(conn);
        Ok(())
    }

    pub(super) fn configure_connection(conn: &Connection) -> Result<()> {
        conn.busy_timeout(Self::BUSY_TIMEOUT)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        // `synchronous = NORMAL`, not the `FULL` default.
        //
        // This is a durability trade and worth stating plainly. Under WAL,
        // NORMAL stops fsync-ing on every commit and syncs at checkpoints
        // instead. The documented consequence is that a power loss or OS crash
        // (**not** a process crash — WAL still recovers from that) can lose the
        // most recent transactions. It cannot corrupt the database; that is the
        // difference between NORMAL and OFF, and why OFF is not used here.
        //
        // Losing the most recent transaction here costs a rebuild, not data.
        // Every row in this store is derived from files in the working tree: a
        // generation that vanishes is recomputed by the next `devmap build`,
        // which is exactly what happens today whenever the extraction schema
        // changes. Paying an fsync per commit to durably persist a cache of
        // something already durable on disk buys nothing.
        // 16 KiB pages, against SQLite's 4 KiB default.
        //
        // `extraction_json` averages 54 KB per file in this repository, which
        // is an overflow chain however it is stored — but the chain is ~14
        // pages at 4 KiB and ~4 at 16 KiB, and every page is a WAL frame that
        // has to be written and then checkpointed back into the database.
        //
        // That is where the write actually goes. A `sample` of the persist
        // phase puts it in `pwrite` (433 samples), WAL checkpoint (392) and
        // `fsync` (207), against `sqlite3BtreeInsert` (131): the cost is pages
        // reaching the disk, not rows being inserted. Fewer, larger pages move
        // the same bytes in fewer frames.
        //
        // Measured on this repository (1,533 files), interleaved, n=7, minimum
        // reported — page size is the only variable:
        //
        //            4 KiB     8 KiB    16 KiB    32 KiB
        //   cold     3.23 s    2.78 s    2.70 s    2.60 s
        //   incr     1.84 s    1.56 s    1.49 s    1.48 s
        //   write    1.02 s    0.81 s    0.74 s    0.79 s
        //   store     285 MB    290 MB    296 MB    312 MB
        //
        // 16 KiB is the knee: 32 KiB buys no more time and costs 9% more
        // store, and the 4% this one costs over the default is paid back in a
        // quarter of the write time.
        //
        // Like `auto_vacuum` below, this only takes on a database with no
        // tables yet — which is why it sits here, before `enable_wal` and
        // `migrate`. An existing 4 KiB store accepts the statement, ignores it,
        // and keeps 4 KiB;
        // `an_existing_small_page_store_opens_and_reads` pins that this is not
        // an error.
        //
        // It does **not** share auto_vacuum's conversion path, and an earlier
        // version of this comment claimed it did. `VACUUM` adopts a pending
        // `auto_vacuum`, but it cannot change `page_size` on a WAL database —
        // SQLite silently leaves the page size alone, which is exactly what
        // makes the wrong claim survive a test that only checks the store still
        // works. Measured: `PRAGMA page_size=16384; VACUUM;` on a 299 MB WAL
        // store returned page_size 4096.
        //
        // Converting an existing store means leaving WAL for the rewrite:
        //
        //     PRAGMA journal_mode=DELETE;
        //     PRAGMA page_size=16384;
        //     VACUUM;
        //     PRAGMA journal_mode=WAL;
        //
        // (2 s on that same store, 299 MB -> 296 MB.) That is deliberately not
        // done automatically: it takes an exclusive lock and drops the database
        // out of WAL for the duration, which is not something to do to somebody
        // else's store as a side effect of opening it. Existing stores keep
        // 4 KiB and keep working; new ones get 16 KiB.
        // `a_plain_vacuum_does_not_convert_an_existing_page_size` pins the
        // half that is easy to get wrong.
        conn.pragma_update(None, "page_size", Self::PAGE_SIZE)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "cache_size", Self::CACHE_SIZE_KIB)?;
        // Pruning and vacuuming sort large intermediate result sets. On disk
        // those spill to temp files in the filesystem's temp directory, which
        // on this platform is neither the database's filesystem nor necessarily
        // fast.
        conn.pragma_update(None, "temp_store", "MEMORY")?;

        // Incremental auto-vacuum, so reclaim costs what the waste costs rather
        // than what the database costs. See [`Self::vacuum_if_needed`].
        //
        // This only takes effect on a database with no tables yet, which is why
        // it sits in `configure_connection` — called before `migrate` creates
        // the schema. On an existing mode-NONE store the statement is accepted
        // and ignored; that store is converted on its next full vacuum instead.
        // Read before set. Setting `auto_vacuum` rewrites the database header
        // even when the mode is already the one being set — measured with the
        // sqlite3 shell on a `chmod 444` store: every other pragma here is
        // silent, this one fails with "attempt to write a readonly database
        // (8)". A store this process can only read must not be refused by its
        // own open, so the write happens only when the mode actually differs;
        // and a read-only store whose mode differs keeps its mode, because
        // reclaim is the only thing that mode serves and reclaim is a write.
        const INCREMENTAL: i64 = 2;
        let auto_vacuum: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
        if auto_vacuum != INCREMENTAL && !conn.is_readonly(rusqlite::MAIN_DB)? {
            conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        }
        Ok(())
    }

    /// Put the database into WAL mode, tolerating a concurrent opener (SC28).
    ///
    /// Changing the journal mode needs an exclusive lock, and SQLite returns
    /// `SQLITE_BUSY` for it **without consulting the busy handler** — so the
    /// 5-second `busy_timeout` configured above does not cover this one
    /// statement. Several processes opening a brand-new store at once is
    /// exactly when that happens, and it surfaced as a bare "database is
    /// locked" from four racing builds.
    ///
    /// Losing the race is not an error: the winner sets WAL for everyone. So a
    /// busy result re-reads the mode, and succeeds if the database is already
    /// where it needs to be. Retries are bounded and the final failure is
    /// propagated — falling back to journal mode silently would leave readers
    /// blocking on every write, which is a performance cliff nobody would
    /// attribute to this.
    pub(super) fn enable_wal(conn: &Connection) -> Result<()> {
        const ATTEMPTS: usize = 10;
        // Switching the journal mode is a write. A read-only store is read in
        // whatever mode it was left in — WAL if the writer finished cleanly,
        // rollback-journal otherwise — and both serve reads; retrying the
        // switch would spend the whole back-off below to report a mode this
        // process could never change.
        if conn.is_readonly(rusqlite::MAIN_DB)? {
            return Ok(());
        }
        let mut last: Option<rusqlite::Error> = None;
        for attempt in 0..ATTEMPTS {
            match conn.query_row("PRAGMA journal_mode=WAL", [], |row| row.get::<_, String>(0)) {
                Ok(mode) if mode.eq_ignore_ascii_case("wal") => return Ok(()),
                Ok(mode) => {
                    last = Some(refusal(format!("journal_mode is {mode}, not wal")));
                }
                Err(error) => last = Some(error),
            }
            // Another connection may have set it already while this one lost
            // the lock race.
            if let Ok(mode) =
                conn.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
            {
                if mode.eq_ignore_ascii_case("wal") {
                    return Ok(());
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20 * (attempt as u64 + 1)));
        }
        Err(last.unwrap_or_else(|| refusal("could not enable WAL mode".to_string())))
    }

    fn validate_database_file(path: &Path) -> Result<()> {
        let metadata = match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(refusal(format!(
                    "cannot inspect database {}: {error}",
                    path.display()
                )))
            }
            Ok(_) => std::fs::metadata(path).map_err(|error| {
                refusal(format!(
                    "cannot resolve database {}: {error}",
                    path.display()
                ))
            })?,
        };
        if !metadata.is_file() {
            return Err(refusal(format!(
                "database {} is not a regular file",
                path.display()
            )));
        }
        #[cfg(unix)]
        let links = {
            use std::os::unix::fs::MetadataExt;
            metadata.nlink()
        };
        #[cfg(windows)]
        let links = devmap_extract::safe_fs::file_link_count(
            &std::fs::File::open(path).map_err(|error| refusal(error.to_string()))?,
        )
        .map_err(|error| {
            refusal(format!(
                "cannot inspect database hard links at {}: {error}",
                path.display()
            ))
        })?;
        #[cfg(any(unix, windows))]
        if links > 1 {
            return Err(refusal(format!("database {} has multiple hard links; use an independent store or SQLite backup so WAL and writer ownership cannot diverge", path.display())));
        }
        Ok(())
    }

    /// Open an existing, current-schema store for an embedding reader.
    ///
    /// Unlike `open`, this cannot create, migrate, repair indexes, switch the
    /// journal mode, or repair permissions. SQLite enforces the read boundary
    /// even when the application has write access to the file. A writer must
    /// upgrade an older store explicitly before an advisory reader can use it.
    pub fn open_read_only<P: AsRef<Path>>(db_path: P) -> Result<Self> {
        Self::open_read_only_with(db_path, ReaderMemory::CURRENT)
    }

    /// [`Self::open_read_only`] with the connection's page cache and file
    /// mapping set to `memory` instead of [`ReaderMemory::CURRENT`].
    pub fn open_read_only_with<P: AsRef<Path>>(db_path: P, memory: ReaderMemory) -> Result<Self> {
        Self::retrying_lost_races(|| Self::open_read_only_once(db_path.as_ref(), memory, false))
    }

    /// Open an existing, current-schema store for a one-shot read-only probe
    /// (such as `devmap doctor`) without creating `-wal` or `-shm` sidecars
    /// when no `-wal` is already present.
    ///
    /// Unlike [`Self::open_read_only_with`], a checkpointed WAL store with no
    /// `-wal` sidecar is opened via [`Self::open_owner_peek`] (immutable), so
    /// probing never leaves sidecar files behind. When a `-wal` sidecar is
    /// already present, a normal read-only connection is opened so uncheckpointed
    /// frames are still visible.
    pub fn open_read_only_probe<P: AsRef<Path>>(db_path: P, memory: ReaderMemory) -> Result<Self> {
        Self::retrying_lost_races(|| Self::open_read_only_once(db_path.as_ref(), memory, true))
    }

    fn set_reader_memory(conn: &Connection, memory: ReaderMemory) -> Result<()> {
        conn.pragma_update(None, "cache_size", -i64::from(memory.cache_kib))?;
        if memory.mmap_bytes != 0 {
            conn.pragma_update(None, "mmap_size", memory.mmap_bytes as i64)?;
        }
        Ok(())
    }

    /// Change this connection's page cache and file mapping after it was opened,
    /// for a store handed back by an opener that does not take
    /// [`ReaderMemory`] (a stacked lane's immutable base).
    pub fn apply_reader_memory(&self, memory: ReaderMemory) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::set_reader_memory(&conn, memory)
    }

    /// The page cache and file mapping this connection is using now, read back
    /// from SQLite rather than from what was asked for.
    pub fn memory_settings(&self) -> Result<ReaderMemory> {
        let conn = self
            .conn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cache: i64 = conn.query_row("PRAGMA cache_size", [], |row| row.get(0))?;
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        let mmap: i64 = conn.query_row("PRAGMA mmap_size", [], |row| row.get(0))?;
        // A negative cache_size is KiB; a positive one is pages.
        let cache_kib = if cache < 0 {
            cache.unsigned_abs()
        } else {
            cache as u64 * page_size as u64 / 1024
        };
        Ok(ReaderMemory {
            cache_kib: u32::try_from(cache_kib).unwrap_or(u32::MAX),
            mmap_bytes: mmap.max(0) as u64,
            tolerate_full_text_damage: self.full_text_damage.is_some(),
        })
    }

    fn open_read_only_once(db_path: &Path, memory: ReaderMemory, probe_only: bool) -> Result<Self> {
        let resolved = devmap_extract::safe_fs::resolve_file_alias(db_path)
            .map_err(|error| refusal(error.to_string()))?;
        let path = resolved.as_path();
        Self::validate_database_file(path)?;
        let metadata = std::fs::metadata(path).map_err(|error| {
            refusal(format!(
                "cannot inspect devmap store {}: {error}",
                path.display()
            ))
        })?;
        if !metadata.is_file() {
            return Err(refusal(format!(
                "devmap store {} is not a regular file",
                path.display()
            )));
        }
        let _sidecars = Self::checked_sidecars(path)?;
        // Admit through a short-lived immutable peek that closes here, so a
        // schema this reader cannot use is refused before any connection can
        // create `-wal`/`-shm`.
        Self::admit_store_for_read(path)?;
        let setup_lock = super::connection_setup_for(path);
        let setup = setup_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        // The `Store` returned here is held by long-lived readers (the MCP
        // cache keeps one per path), so it is a plain read-only connection that
        // takes locks and follows a writer committing in place. `?immutable=1`
        // disables change detection and must never back such a reader. One-shot
        // probes (`probe_only == true`, such as `devmap doctor`) use
        // `open_owner_peek` so they never leave `-wal`/`-shm` sidecars behind
        // on a checkpointed WAL store.
        let mut conn = if probe_only {
            Self::open_owner_peek(path)?
        } else {
            Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?
        };
        Self::harden_connection(&conn)?;
        conn.busy_timeout(Self::BUSY_TIMEOUT)?;
        let first_read = conn.query_row("PRAGMA user_version", [], |row| row.get(0));
        drop(setup);
        let stamped: i32 = match first_read {
            Ok(version) => version,
            Err(error) if path.is_file() && Self::directory_refused_the_wal(&error) => {
                // The one case that still hands out an immutable reader: the
                // directory cannot hold `-wal`/`-shm`, so a live reader is
                // impossible. It will not see a later write; say so.
                eprintln!(
                    "devmap-store: {} is in a directory that cannot hold WAL sidecars; \
                     opened immutable, so this reader will not see later writes",
                    path.display()
                );
                conn = Self::open_immutable(path)?;
                conn.busy_timeout(Self::BUSY_TIMEOUT)?;
                conn.query_row("PRAGMA user_version", [], |row| row.get(0))?
            }
            Err(error) => return Err(error),
        };
        Self::admit_reader_schema(&conn, &path.display().to_string(), stamped)?;
        Self::reject_triggers(&conn)?;
        Self::configure_connection(&conn)?;
        Self::set_reader_memory(&conn, memory)?;
        // A store whose full-text index alone is damaged comes back as that
        // typed error, so a caller can tell it from every other refusal. A
        // reader that asked to tolerate it opens the store degraded instead:
        // the index is the only thing wrong, so nothing else is.
        let full_text_damage = match Self::validate_schema_naming_index_damage(&conn)? {
            None => None,
            Some(damage) if memory.tolerate_full_text_damage => Some(damage.to_string()),
            Some(damage) => return Err(damage),
        };
        Ok(Self {
            conn: Mutex::new(conn),
            edge_index: Mutex::new(None),
            summary_snapshot: Mutex::new(None),
            scoped_attribution_cache: Mutex::new(None),
            docstrings_cache: Mutex::new(None),
            generation_counts: Mutex::new(None),
            fts_reachable: Mutex::new(None),
            generation_analysis_status: Mutex::new(None),
            generation_checks: Mutex::new(GenerationChecks::default()),
            store_health_cache: Mutex::new(None),
            source_freshness_cache: std::sync::Arc::new(Mutex::new(None)),
            source_freshness_watcher_live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
            lazy_source_verification: std::sync::atomic::AtomicBool::new(false),
            lazy_walk: Mutex::new(LazyWalk::default()),
            db_path: Some(path.to_path_buf()),
            read_only: true,
            full_text_damage,
            repo_root_override: None,
            latest_extraction_for_path_calls: std::sync::atomic::AtomicU64::new(0),
            fts_deep_check_calls: std::sync::atomic::AtomicU64::new(0),
            fts_vouch: Mutex::new(FtsVouch::Unasked),
            store_health_probe_calls: std::sync::atomic::AtomicU64::new(0),
            last_persist_stats: Mutex::new(None),
            trust_affected_resolution_scope: std::sync::atomic::AtomicBool::new(false),
            scoped_resolution_slice: std::sync::atomic::AtomicBool::new(false),
            delta_file_state_rows_decoded: std::sync::atomic::AtomicU64::new(0),
            latest_extractions_rows_decoded: std::sync::atomic::AtomicU64::new(0),
        })
    }

    /// Diagnostics from the most recent `save_generation_*` call on this handle.
    pub fn last_persist_stats(&self) -> Option<crate::db::PersistFastPathStats> {
        self.last_persist_stats
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Hint to the next `save_generation_*` call that the caller's resolution
    /// pass reused cached blobs for all unaffected files, so digest computation
    /// can be scoped to affected and deleted files after verifying global live
    /// row counts. Consumed and reset automatically by `save_generation_*`.
    pub fn set_trust_affected_resolution_scope(&self, trust: bool) {
        self.trust_affected_resolution_scope
            .store(trust, std::sync::atomic::Ordering::Release);
    }

    /// Hint to the next `save_generation_*` call that `resolution` contains
    /// only the affected-file slice (plus all `WiredTo` edges) rather than the
    /// full corpus. Consumed and reset automatically by `save_generation_*`.
    pub fn set_scoped_resolution_slice(&self, scoped: bool) {
        self.scoped_resolution_slice
            .store(scoped, std::sync::atomic::Ordering::Release);
    }

    /// Whether the open per-file digests count exactly the live edge and
    /// unresolved rows. A write scoped to the files a build re-resolved carries
    /// every other row on that count, and refuses without it.
    ///
    /// Counts the tables, not the `edge_rows` and `unresolved_rows` views: those
    /// look up two texts for every row, and this runs on each incremental build.
    pub fn digests_account_for_live_rows(&self) -> Result<bool> {
        let conn = super::lock_conn(&self.conn)?;
        conn.query_row(
            "SELECT edges = (SELECT COUNT(*) FROM edge_facts)
                          - (SELECT COUNT(*) FROM edge_facts WHERE valid_to IS NOT NULL)
                AND unresolved = (SELECT COUNT(*) FROM ledger_rows)
                          - (SELECT COUNT(*) FROM ledger_rows WHERE valid_to IS NOT NULL)
               FROM (SELECT COALESCE(SUM(edge_rows), 0) AS edges,
                            COALESCE(SUM(unresolved_rows), 0) AS unresolved
                       FROM digest_rows WHERE valid_to IS NULL)",
            [],
            |row| row.get(0),
        )
    }

    /// Number of `delta_file_state` rows decoded on this handle.
    pub fn delta_file_state_rows_decoded(&self) -> u64 {
        self.delta_file_state_rows_decoded
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Number of `file_payloads.extraction_json` rows decoded via full-corpus
    /// `latest_extractions_until` on this handle.
    pub fn latest_extractions_rows_decoded(&self) -> u64 {
        self.latest_extractions_rows_decoded
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// The file path this store was opened from, or `None` for an in-memory store.
    pub fn db_path(&self) -> Option<&std::path::Path> {
        self.db_path.as_deref()
    }

    /// Why the full-text index was found damaged when this store was opened
    /// degraded ([`ReaderMemory::tolerate_full_text_damage`]); `None` for a
    /// store that opened strictly. Searches on a store with this set refuse
    /// with the typed full-text error while the index stays unreadable; every
    /// other question is answered.
    pub fn full_text_damage(&self) -> Option<&str> {
        self.full_text_damage.as_deref()
    }

    /// Whether a read-only open may read a store stamped `stamped`.
    ///
    /// The current schema always. An older one never: a reader cannot migrate,
    /// and the columns it selects may not exist yet. A *newer* one only when
    /// the writer that stamped it recorded a reader floor at or below this
    /// binary's schema — the writer is the one party that knows whether its
    /// bump is safe for an older reader (see [`MIN_READER_SCHEMA_VERSION`]).
    /// No floor recorded means exact match, which is what every store written
    /// before the floor existed was read under.
    ///
    /// Admission is not the last word: `validate_schema` still runs, so a
    /// floor that claims compatibility over a store missing a column this
    /// binary selects is refused there rather than failing a later query.
    ///
    /// [`MIN_READER_SCHEMA_VERSION`]: crate::schema::MIN_READER_SCHEMA_VERSION
    pub(super) fn admit_reader_schema(conn: &Connection, store: &str, stamped: i32) -> Result<()> {
        if stamped == CURRENT_SCHEMA_VERSION {
            return Ok(());
        }
        if stamped < CURRENT_SCHEMA_VERSION {
            return Err(Self::unsupported_schema(store, stamped));
        }
        match Self::recorded_reader_floor(conn, stamped)? {
            Some(floor) if floor <= CURRENT_SCHEMA_VERSION => Ok(()),
            Some(floor) => Err(refusal(format!(
                "devmap store {store}: schema version {stamped} can be read only by a reader at \
                 schema {floor} or newer, and this one reads schema {CURRENT_SCHEMA_VERSION}; \
                 update the binary that embeds devmap-store (re-vendor or rebuild it)"
            ))),
            None => Err(Self::unsupported_schema(store, stamped)),
        }
    }

    /// How long [`Store::open`] keeps retrying `SQLITE_PROTOCOL`.
    ///
    /// SQLite returns it when a WAL-index lock race outlasts its own internal
    /// retries, which concurrent openers of one store can provoke; it is a lost
    /// race, not a damaged file, and the docs' remedy is to try again. On
    /// Windows eight threads opening one legacy store all lost it
    /// (`concurrent_openers_of_a_legacy_store_all_reach_the_current_schema`).
    /// Opening is safe to repeat from the top: `migrate` re-reads the schema
    /// version under the write lock, so a step another opener finished is not
    /// run twice.
    const PROTOCOL_RETRY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

    fn lost_a_locking_race(error: &rusqlite::Error) -> bool {
        matches!(
            error,
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.code == rusqlite::ErrorCode::FileLockingProtocolFailed
        )
    }

    /// Run an open, retrying `SQLITE_PROTOCOL` within
    /// [`Store::PROTOCOL_RETRY_DEADLINE`]. Shared by every entry point that
    /// opens a connection: read-only opens lost the same race on Windows
    /// (`concurrent_readers_cannot_enqueue_writer_work`).
    fn retrying_lost_races(open: impl Fn() -> Result<Self>) -> Result<Self> {
        let deadline = std::time::Instant::now() + Self::PROTOCOL_RETRY_DEADLINE;
        let mut pause = std::time::Duration::from_millis(10);
        loop {
            match open() {
                Err(error)
                    if Self::lost_a_locking_race(&error)
                        && std::time::Instant::now() + pause < deadline =>
                {
                    std::thread::sleep(pause);
                    pause = (pause * 2).min(std::time::Duration::from_millis(500));
                }
                outcome => return outcome,
            }
        }
    }

    pub fn open<P: AsRef<Path>>(db_path: P) -> Result<Self> {
        Self::retrying_lost_races(|| Self::open_once(db_path.as_ref(), false))
    }

    /// Open a store read-write while tolerating corruption confined to the
    /// full-text index (`nodes_fts` / `nodes_fts_config`).
    ///
    /// Used by `devmap repair --fts` after worktree ownership has been proven:
    /// a damaged `nodes_fts_config` page causes strict `validate_schema` to fail
    /// inside `PRAGMA table_info("nodes_fts")`, which would otherwise abort
    /// before [`Store::repair_fts`] can run. Non-FTS schema corruption and
    /// unreadable ownership records are still refused.
    pub fn open_tolerating_full_text_damage<P: AsRef<Path>>(db_path: P) -> Result<Self> {
        Self::retrying_lost_races(|| Self::open_once(db_path.as_ref(), true))
    }

    fn open_once(db_path: &Path, tolerate_full_text_damage: bool) -> Result<Self> {
        let resolved = devmap_extract::safe_fs::resolve_file_alias(db_path)
            .map_err(|error| refusal(error.to_string()))?;
        let path = resolved.as_path();
        Self::validate_database_file(path)?;
        // Before any sidecar repair, WAL switch, or migration. An unreadable
        // owner is not ours, and same-version heals are writes.
        Self::refuse_writes_when_owner_unreadable(path)?;
        // Before the connection exists: SQLite maps the `-shm` sidecar as it
        // opens a WAL database, with whatever mode the sidecar has, so a
        // repair after `Connection::open` is a repair the connection never
        // sees. See `repair_sidecar_modes`.
        Self::repair_sidecar_modes(path)?;
        // If a store is being created at `path`, the consumer sidecars beside it
        // (`.csr`, `.artifacts.json`) were written by an earlier store at this
        // path, never by this one, and each describes the store it sat beside.
        // Readers accept a CSR on its generation number alone, so an orphan
        // stamped with the new store's generation would be served as its graph.
        // The writer lock is taken for every creation, not only when an orphan
        // is there to sweep, and held to the end of this open: it is what keeps
        // a seed from placing its sidecars or its store between the sweep and
        // the creation. Taken before `CONNECTION_SETUP`, which it must not be
        // waited on under.
        let _creation_lock = Self::lock_creation_and_sweep(path)?;
        // Held to the end of this open; see `CONNECTION_SETUP`.
        let setup_lock = super::connection_setup_for(path);
        let _setup = setup_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut conn = Connection::open(path)?;
        Self::harden_connection(&conn)?;
        let store = path.display().to_string();

        // Decide whether this binary may touch the file *before* touching it.
        //
        // `enable_wal` used to run first, so pointing any devmap command at a
        // store this kernel cannot read — the Python engine's `index.sqlite` at
        // `user_version = 2` is the live instance PLAN.md §3.1 Class D names —
        // rewrote its header into WAL mode and left `-wal`/`-shm` beside it,
        // and only then printed the refusal. "Refuses rather than degrades on
        // mismatch" is not satisfied by a refusal that has already written.
        //
        // This can only refuse, never admit: `migrate` re-reads the version
        // itself, under the write lock, so a store migrated by another process
        // between these two reads is still handled there.
        let stamped: i32 = match conn.query_row("PRAGMA user_version", [], |row| row.get(0)) {
            Ok(stamped) => stamped,
            // A WAL-mode store in a directory this process cannot write has no
            // `-shm` and no way to create one, so even the first read fails
            // with `SQLITE_READONLY_DIRECTORY`. SQLite's documented answer for
            // that shape is an *immutable* read-only open: nothing can be
            // writing a file in a directory nobody can write to, so the shared
            // memory the WAL index needs can live in this process alone. Only
            // taken for a file that exists — a missing store in a read-only
            // directory is a missing store, and creating one is impossible
            // rather than immutable.
            Err(error) if path.is_file() && Self::directory_refused_the_wal(&error) => {
                conn = Self::open_immutable(path)?;
                conn.query_row("PRAGMA user_version", [], |row| row.get(0))?
            }
            Err(error) => return Err(error),
        };
        if !Self::schema_is_migratable(stamped) {
            return Err(Self::unsupported_schema(&store, stamped));
        }
        // Before WAL, before migration: a trigger runs on the first write.
        Self::reject_triggers(&conn)?;
        let read_only = conn.is_readonly(rusqlite::MAIN_DB)?;
        if read_only && stamped != CURRENT_SCHEMA_VERSION {
            // Migration is a write. A read-only store at an older schema can
            // neither be migrated nor, with the columns this kernel reads
            // missing, be answered from; say which, rather than letting the
            // first `ALTER TABLE` report a bare SQLite code.
            return Err(refusal(format!(
                "devmap store {store} is read-only and at schema {stamped}, which this kernel \
                 (schema {CURRENT_SCHEMA_VERSION}) would have to migrate before reading; make \
                 it writable and run `devmap build`, or rebuild it elsewhere"
            )));
        }

        if !read_only {
            Self::refuse_an_upgrade_without_room(&conn, &store, stamped)?;
        }

        Self::configure_connection(&conn)?;
        Self::enable_wal(&conn)?;
        let full_text_damage = if !read_only {
            if tolerate_full_text_damage {
                Self::migrate_tolerating_full_text_damage(&mut conn, &store)?
            } else {
                Self::migrate(&mut conn, &store)?;
                None
            }
        } else if tolerate_full_text_damage {
            Self::validate_schema_naming_index_damage(&conn)?.map(|damage| damage.to_string())
        } else {
            Self::validate_schema(&conn)?;
            None
        };
        let store = Self {
            conn: Mutex::new(conn),
            edge_index: Mutex::new(None),
            summary_snapshot: Mutex::new(None),
            scoped_attribution_cache: Mutex::new(None),
            docstrings_cache: Mutex::new(None),
            generation_counts: Mutex::new(None),
            fts_reachable: Mutex::new(None),
            generation_analysis_status: Mutex::new(None),
            generation_checks: Mutex::new(GenerationChecks::default()),
            store_health_cache: Mutex::new(None),
            source_freshness_cache: std::sync::Arc::new(Mutex::new(None)),
            source_freshness_watcher_live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
            lazy_source_verification: std::sync::atomic::AtomicBool::new(false),
            lazy_walk: Mutex::new(LazyWalk::default()),
            db_path: Some(path.to_path_buf()),
            read_only,
            full_text_damage,
            repo_root_override: None,
            latest_extraction_for_path_calls: std::sync::atomic::AtomicU64::new(0),
            fts_deep_check_calls: std::sync::atomic::AtomicU64::new(0),
            fts_vouch: Mutex::new(FtsVouch::Unasked),
            store_health_probe_calls: std::sync::atomic::AtomicU64::new(0),
            last_persist_stats: Mutex::new(None),
            trust_affected_resolution_scope: std::sync::atomic::AtomicBool::new(false),
            scoped_resolution_slice: std::sync::atomic::AtomicBool::new(false),
            delta_file_state_rows_decoded: std::sync::atomic::AtomicU64::new(0),
            latest_extractions_rows_decoded: std::sync::atomic::AtomicU64::new(0),
        };
        if !read_only && stamped != 0 && stamped != CURRENT_SCHEMA_VERSION {
            // The migration has committed. A check that could not run leaves the
            // index unvouched for, which the next reader or build looks into.
            if let Err(error) = store.vouch_for_a_migrated_index() {
                store.withhold_fts_vouch();
                eprintln!(
                    "devmap-store: could not check the search index after migrating: {error}"
                );
            }
        }
        Ok(store)
    }

    /// Take the store's writer lock for the creation of a store that does not
    /// exist yet, and sweep the consumer sidecars an earlier store left beside
    /// it while holding it. Returns the guard so the caller holds it through
    /// the creation; `None` when the store already exists (nothing is created,
    /// nothing is swept) or its directory does not (the open reports that).
    ///
    /// `CONNECTION_SETUP` serialises one process only. A seed in another
    /// process places a store's sidecars first and its store last, under this
    /// same lock, so a creation that did not take it could delete the sidecars
    /// a seed had just placed, or create an empty store the seed's final
    /// placement then replaced. The store's absence is checked again under the
    /// lock: a seed that finished while this waited has left a store, and its
    /// sidecars are its own. The lock is taken whenever the store is absent,
    /// orphans or not, because the second harm needs no orphan.
    ///
    /// A caller that already holds the lock on this thread (`devmap build`
    /// takes it, then opens the store it is about to create) is not asked for
    /// it a second time: that would wait on itself. See [`Store::lock_writer_at`]
    /// for what "the same lock" means.
    fn lock_creation_and_sweep(db_path: &Path) -> Result<Option<WriterLock>> {
        let absent = |path: &Path| {
            matches!(
                std::fs::symlink_metadata(path),
                Err(ref error) if error.kind() == std::io::ErrorKind::NotFound
            )
        };
        let parent_exists = db_path
            .parent()
            .is_none_or(|parent| parent.as_os_str().is_empty() || parent.is_dir());
        if !absent(db_path) || !parent_exists {
            return Ok(None);
        }
        let lock_path = Self::writer_lock_path(db_path);
        let held_here = super::held_writer_locks()
            .as_ref()
            .and_then(|held| held.get(&lock_path))
            .is_some_and(|holder| *holder == std::thread::current().id());
        let guard = if held_here {
            None
        } else {
            Some(
                Self::lock_file_at(&lock_path, Self::WRITER_LOCK_WAIT).map_err(|error| {
                    refusal(format!(
                        "a new devmap store at {} could not be created: the writer lock that \
                         keeps a seed's placement and this creation apart could not be taken: \
                         {error:#}",
                        db_path.display()
                    ))
                })?,
            )
        };
        if absent(db_path) {
            Self::remove_foreign_sidecars(db_path)?;
        }
        Ok(guard)
    }

    /// Unlink each consumer sidecar of the not-yet-created store `db_path`. A
    /// symlink is unlinked, never followed; an absent sidecar is fine and any
    /// other failure is returned, because a store created beside an orphan it
    /// could not remove would be served the orphan.
    fn remove_foreign_sidecars(db_path: &Path) -> Result<()> {
        for suffix in crate::seed::STORE_SIDECARS {
            let sidecar = crate::seed::sidecar(db_path, suffix);
            crate::seed::remove_file_if_present(&sidecar).map_err(|error| {
                refusal(format!(
                    "a new devmap store at {} would sit beside {}, which an earlier store left \
                     and which describes that store, not this one; it could not be removed: \
                     {error:#}",
                    db_path.display(),
                    sidecar.display()
                ))
            })?;
        }
        Ok(())
    }

    /// `SQLITE_READONLY_DIRECTORY`: the database is read-only because the
    /// directory holding it is, so the `-shm` a WAL read needs cannot be made.
    /// Spelled out because `libsqlite3-sys` exposes the extended codes as bare
    /// integers, and this is the one [`Store::open`] must tell apart from every
    /// other read-only failure.
    const SQLITE_READONLY_DIRECTORY: i32 = 1544;

    pub(super) fn directory_refused_the_wal(error: &rusqlite::Error) -> bool {
        matches!(
            error,
            rusqlite::Error::SqliteFailure(failure, _)
                if failure.extended_code == Self::SQLITE_READONLY_DIRECTORY
        )
    }

    /// Open `path` read-only and immutable, for a store in a directory this
    /// process cannot write, and for a peek that must not create `-wal` or
    /// `-shm`. See the fallback in [`Store::open`].
    pub(super) fn open_immutable(path: &Path) -> Result<Connection> {
        // A URI filename. Every byte that is not an unreserved character or a
        // path separator is percent-encoded, including the UTF-8 bytes of a
        // non-ASCII path. Encoding only `%`, `?` and `#` leaves those bytes as
        // the wrong characters, and the peek then opens a path that is not the
        // store.
        let mut encoded = String::with_capacity(path.as_os_str().len() * 3 + 8);
        for byte in path.to_string_lossy().bytes() {
            match byte {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'.'
                | b'_'
                | b'~'
                | b'/'
                | b'\\' => encoded.push(byte as char),
                other => {
                    const HEX: &[u8; 16] = b"0123456789ABCDEF";
                    encoded.push('%');
                    encoded.push(char::from(HEX[(other >> 4) as usize]));
                    encoded.push(char::from(HEX[(other & 0x0F) as usize]));
                }
            }
        }
        let conn = Connection::open_with_flags(
            format!("file:{encoded}?immutable=1"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                | rusqlite::OpenFlags::SQLITE_OPEN_URI
                | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        Self::harden_connection(&conn)?;
        Ok(conn)
    }

    /// A connection that can read the owner and the schema stamp.
    ///
    /// A WAL database (header byte 18 is 2) with no `-wal` yet is opened
    /// immutable: a read-only open of that file creates `-wal` and `-shm`.
    /// A rollback-journal database, and a WAL database whose sidecar is
    /// already there, is opened read-only. That open takes the shared lock
    /// and waits out `busy_timeout`. An immutable open does not, so a
    /// momentary exclusive lock would look like an uncontended read.
    pub(super) fn open_owner_peek(path: &Path) -> Result<Connection> {
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        let wal_present = std::path::Path::new(&wal).is_file();
        if !wal_present {
            // Immutable, so asking creates no sidecar and takes no lock, and it
            // is already the answer when the store is a WAL database.
            let peek = Self::open_immutable(path).map_err(|error| {
                refusal(format!(
                    "cannot inspect devmap store {}: {error}",
                    path.display()
                ))
            })?;
            if Self::header_is_wal(&peek, path)? {
                return Ok(peek);
            }
        }
        let locked_read = || {
            Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
        };
        match locked_read() {
            Ok(conn) if Self::awaits_rollback(&conn) => {
                drop(conn);
                Self::roll_back_a_killed_first_write(path)?;
                locked_read()
            }
            Ok(conn) => Ok(conn),
            Err(error) if Self::directory_refused_the_wal(&error) => Self::open_immutable(path),
            Err(error) => Err(error),
        }
    }

    /// `SQLITE_READONLY_ROLLBACK`: a writer died inside a transaction, its
    /// rollback journal is still beside the store, and this connection may not
    /// write what the journal holds back into it. Spelled out for the reason
    /// `SQLITE_READONLY_DIRECTORY` is.
    const SQLITE_READONLY_ROLLBACK: i32 = 776;

    fn awaits_rollback(conn: &Connection) -> bool {
        matches!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0)),
            Err(rusqlite::Error::SqliteFailure(failure, _))
                if failure.extended_code == Self::SQLITE_READONLY_ROLLBACK
        )
    }

    /// Return a store whose first build was killed while it wrote its rows to
    /// the empty store it began with.
    ///
    /// Only that write uses a rollback journal
    /// (`try_enter_cold_rollback_journal`), and until it is played back no
    /// reader can say anything about the file. SQLite plays it back on the
    /// first read of any connection that may write, under its own locks, and
    /// leaves the journal of a writer that is still alive alone.
    fn roll_back_a_killed_first_write(path: &Path) -> Result<()> {
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Self::BUSY_TIMEOUT)?;
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))
            .map(drop)
    }

    /// Run `peek`, a read of the store at `path` through
    /// [`Self::open_owner_peek`], and repeat it when it fails over a file that
    /// changed while it ran.
    ///
    /// An immutable peek takes no lock. An opener that migrates the store
    /// meanwhile rewrites its pages under the peek, which then reports a whole
    /// store as malformed. That says nothing about the file, so the answer is
    /// asked for again: the writer's `-wal` is there by then, and with it the
    /// peek is a locked read. A file that did not change is reported as it was
    /// read.
    pub(super) fn peek_a_still_file<T>(path: &Path, peek: impl Fn() -> Result<T>) -> Result<T> {
        const ATTEMPTS: u32 = 5;
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        let state = || {
            let main = std::fs::metadata(path)
                .ok()
                .map(|meta| (meta.len(), meta.modified().ok()));
            (main, Path::new(&wal).is_file())
        };
        let mut before = state();
        for _ in 1..ATTEMPTS {
            let answer = peek();
            if answer.is_ok() {
                return answer;
            }
            let now = state();
            if now == before {
                return answer;
            }
            before = now;
        }
        peek()
    }

    /// Whether `conn`'s database, at `path`, is a WAL database, from the
    /// write-version byte.
    ///
    /// A short header is not WAL. The open that follows reports a file that
    /// is not a database. A header that cannot be read is an error: guessing
    /// either creates a sidecar or skips the lock wait.
    fn header_is_wal(conn: &Connection, path: &Path) -> Result<bool> {
        let mut header = [0u8; 20];
        match Self::read_database_start(conn, &mut header) {
            Ok(whole) => Ok(whole && header[18] == 2),
            Err(error) => Err(refusal(format!(
                "cannot read devmap store header {}: {error}",
                path.display()
            ))),
        }
    }

    /// Fill `buf` with the first bytes of `conn`'s database file; `Ok(false)`
    /// when the file is shorter.
    ///
    /// The bytes on disk, not the connection's view: pages still in the WAL are
    /// not seen. Read through SQLite's own handle, because opening the file here
    /// and closing it again would drop every POSIX lock this process holds on
    /// it, under any connection it has open ("How To Corrupt An SQLite Database
    /// File", 2.2).
    pub(super) fn read_database_start(conn: &Connection, buf: &mut [u8]) -> Result<bool> {
        use rusqlite::ffi;
        let failure = |code| rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
        let len = i32::try_from(buf.len()).map_err(|_| failure(ffi::SQLITE_TOOBIG))?;
        let mut file: *mut ffi::sqlite3_file = std::ptr::null_mut();
        // SAFETY: `conn` is open and borrowed for this whole function, and a
        // `Connection` is not shared between threads, so nothing closes it or
        // uses its file meanwhile. `FILE_POINTER` writes one `sqlite3_file *`
        // to the pointer it is given. That object belongs to SQLite and lives as
        // long as the connection; its method table is checked for null (an
        // in-memory database has none) before `xRead`, which writes at most
        // `len` bytes, the length of `buf`.
        let code = unsafe {
            let code = ffi::sqlite3_file_control(
                conn.handle(),
                c"main".as_ptr(),
                ffi::SQLITE_FCNTL_FILE_POINTER,
                std::ptr::addr_of_mut!(file).cast(),
            );
            if code != ffi::SQLITE_OK {
                return Err(failure(code));
            }
            let methods = file.as_ref().and_then(|file| file.pMethods.as_ref());
            let Some(read) = methods.and_then(|methods| methods.xRead) else {
                return Err(failure(ffi::SQLITE_IOERR_READ));
            };
            read(file, buf.as_mut_ptr().cast(), len, 0)
        };
        match code {
            ffi::SQLITE_OK => Ok(true),
            ffi::SQLITE_IOERR_SHORT_READ => Ok(false),
            code => Err(failure(code)),
        }
    }

    /// Refuse to write when an existing store's owner record cannot be read.
    ///
    /// Same-version heals and migration are writes. An owner that cannot be
    /// read is not proof that the store is ours, at the current schema as well
    /// as an older one. A missing file is not a store yet, and a peek that
    /// fails for a reason other than a proven unreadable owner lets
    /// [`Store::open`] report that file in its own words. A corrupt page is
    /// that proof, and it is returned as SQLite's corruption error so the
    /// caller can say the store was left where it is.
    pub(super) fn refuse_writes_when_owner_unreadable(path: &Path) -> Result<()> {
        Self::peek_a_still_file(path, || Self::owner_is_readable(path))
    }

    fn owner_is_readable(path: &Path) -> Result<()> {
        if !path.is_file() {
            return Ok(());
        }
        let conn = match Self::open_owner_peek(path) {
            Ok(conn) => conn,
            Err(error) if Self::sqlite_error_is_corrupt(&error) => return Err(error),
            Err(_) => return Ok(()),
        };
        conn.execute_batch("PRAGMA trusted_schema = OFF;")?;
        let stamped: i32 = match conn.query_row("PRAGMA user_version", [], |row| row.get(0)) {
            Ok(stamped) => stamped,
            Err(error) if Self::sqlite_error_is_corrupt(&error) => return Err(error),
            Err(_) => return Ok(()),
        };
        // Schema 7 is the first that records an owner. Older than that, and a
        // version this kernel cannot migrate, are reported by the open itself.
        // Stamp 0 is read for whatever owner record the file already holds.
        if (stamped != 0 && stamped < 7) || !Self::schema_is_migratable(stamped) {
            return Ok(());
        }
        let owner_schema = match Self::owner_schema_of(&conn, stamped) {
            Ok(Some(schema)) => schema,
            Ok(None) => return Ok(()),
            Err(error) if Self::sqlite_error_is_corrupt(&error) => return Err(error),
            Err(_) => return Ok(()),
        };
        match Self::stored_repo_root(&conn, owner_schema) {
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Admit `path` for a reader without creating a sidecar.
    ///
    /// [`Store::open_read_only`] opens before it checks the stamp, and that
    /// open creates `-wal`/`-shm` for a WAL store whose sidecars were removed.
    /// A schema this reader cannot use must fail here, where the connection
    /// cannot create them.
    fn admit_store_for_read(path: &Path) -> Result<()> {
        let resolved = devmap_extract::safe_fs::resolve_file_alias(path)
            .map_err(|error| refusal(error.to_string()))?;
        let path = resolved.as_path();
        Self::peek_a_still_file(path, || {
            let conn = Self::open_owner_peek(path)?;
            conn.execute_batch("PRAGMA trusted_schema = OFF;")?;
            let stamped: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            Self::admit_reader_schema(&conn, &path.display().to_string(), stamped)
        })
    }

    /// Whether this store can only be read. See the `read_only` field.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Give a writable store's WAL sidecars the write bit the store has.
    ///
    /// SQLite creates `-wal` and `-shm` with the *database file's* mode. A
    /// read of a `chmod 444` store therefore leaves 444 sidecars behind, and
    /// when the operator later restores the store's write bit the sidecars
    /// keep theirs off — so the next build fails with "attempt to write a
    /// readonly database" against a file that is, by every check the
    /// operator would make, writable. Measured on 2026-09-06: a 444 store
    /// read once, `chmod 644`, then `devmap build` — code 8, `user_version`
    /// unchanged. The sidecars are this kernel's, so their mode is this
    /// kernel's to keep consistent. Best-effort and owner-only: a sidecar
    /// another user owns is left for that user, and the write that follows
    /// reports it.
    /// Validate both WAL sidecars and report the ones present.
    ///
    /// Inspected through their directory entries, never opened: this runs on
    /// every open, in processes that already hold connections to this store,
    /// and closing a descriptor on `-shm` releases every SQLite lock the
    /// process holds on it. See `safe_fs::inspect_regular` and
    /// `tests/a_second_open_keeps_the_first_connections_locks.rs`.
    fn checked_sidecars(
        db_path: &Path,
    ) -> Result<Vec<(std::path::PathBuf, devmap_extract::safe_fs::EntryStatus)>> {
        // Validate both siblings before SQLite or permission repair touches
        // either. A missing sibling is normal; an unsafe one is a refusal.
        let mut sidecars = Vec::new();
        for suffix in ["-wal", "-shm"] {
            let mut name = db_path.as_os_str().to_os_string();
            name.push(suffix);
            let path = std::path::PathBuf::from(name);
            match devmap_extract::safe_fs::inspect_regular(&path) {
                Ok(entry) => {
                    match sidecar_links(entry.links) {
                        SidecarLinks::Single => sidecars.push((path, entry)),
                        // A directory entry never reports zero links — a
                        // sidecar SQLite deleted between the lookup and the
                        // stat arrives as `NotFound` below — but the count is
                        // the classifier's to read, and an unlinked file is the
                        // missing-sibling case, not an alias.
                        SidecarLinks::Unlinked => {}
                        SidecarLinks::Aliased => {
                            return Err(refusal(format!(
                                "sidecar {} has multiple hard links",
                                path.display()
                            )));
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(refusal(format!(
                        "cannot safely inspect sidecar {}: {error}",
                        path.display()
                    )))
                }
            }
        }
        Ok(sidecars)
    }

    fn repair_sidecar_modes(db_path: &Path) -> Result<()> {
        #[cfg(unix)]
        {
            use devmap_extract::safe_fs::{grant_owner_write, inspect_regular, EntryStatus};
            let sidecars = Self::checked_sidecars(db_path)?;
            const OWNER_WRITE: u32 = 0o200;
            // Decided from directory entries, with no descriptor on the store:
            // this runs before every writable open, usually in a process that
            // already holds a connection to this store, and closing a handle on
            // it would release that connection's locks. See `checked_sidecars`.
            let own = match inspect_regular(db_path) {
                Ok(entry) => entry,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(refusal(error.to_string())),
            };
            // Only our own writable database authorizes repairing our sidecars.
            if own.mode & OWNER_WRITE == 0 || !own.is_owned_by_current_user() {
                return Ok(());
            }
            let needing: Vec<(std::path::PathBuf, EntryStatus)> = sidecars
                .into_iter()
                .filter(|(_, entry)| entry.uid == own.uid && entry.mode & OWNER_WRITE == 0)
                .collect();
            if needing.is_empty() {
                return Ok(());
            }
            // An immutable read cannot modify the database or its sidecars.
            // Reject unrelated/unsupported databases before any fchmod. The
            // ordinary open rechecks the live WAL view before migrating.
            let probe = Self::open_immutable(db_path)?;
            let stamped: i32 = probe.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if !Self::schema_is_migratable(stamped) {
                return Err(Self::unsupported_schema(
                    &db_path.display().to_string(),
                    stamped,
                ));
            }
            if stamped == CURRENT_SCHEMA_VERSION {
                Self::validate_schema(&probe)?;
            } else if stamped == 0 {
                let objects: i64 = probe.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
                    [],
                    |row| row.get(0),
                )?;
                if objects != 0 {
                    return Err(refusal(
                        "cannot repair sidecar permissions for an unrecognized unstamped database",
                    ));
                }
            } else {
                // Historical stores need migration before full current-schema
                // validation. Confirm their original identity without writes.
                let (table, column) = if stamped == 3 {
                    ("extraction_cache", "content_hash")
                } else {
                    ("generations", "analysis_json")
                };
                if !Self::relation_is_table(&probe, table)?
                    || !Self::has_column(&probe, table, column)?
                {
                    return Err(refusal(
                        "cannot repair sidecar permissions without a recognized DevMap schema",
                    ));
                }
            }
            drop(probe);
            let now = inspect_regular(db_path).map_err(|error| refusal(error.to_string()))?;
            if !now.is_same_file(&own) {
                return Err(refusal(format!(
                    "database {} was replaced while its sidecars were being examined",
                    db_path.display()
                )));
            }
            for (path, entry) in needing {
                // Only owner-write is restored, never the database's group or
                // other bits. By name in the pinned directory, not through a
                // handle: closing one on `-shm` would drop the locks above.
                match grant_owner_write(&path, &entry) {
                    Ok(()) => {}
                    // Deleted by SQLite since it was inspected: nothing to repair.
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(refusal(format!(
                            "cannot make sidecar {} writable: {error}",
                            path.display()
                        )))
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = db_path;
        }
        Ok(())
    }

    /// The one place a write against a read-only store is refused, so the
    /// refusal is the same sentence from every writer and names the store
    /// rather than an SQLite error code.
    pub(super) fn refuse_if_read_only(&self) -> Result<()> {
        if !self.read_only {
            return Ok(());
        }
        let store = self
            .db_path
            .as_deref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| ":memory:".to_string());
        Err(refusal(format!(
            "devmap store {store} is read-only: the file or its directory is not writable by \
             this process, so it can be queried but not rebuilt"
        )))
    }

    /// The file this store was opened from, or `None` for an in-memory store.
    ///
    /// `None` is a fact, not a failure: an in-memory database has no path that
    /// could be deleted, moved or locked, so a caller asking "is my store still
    /// there" has its answer.
    pub fn path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    /// Longest a writer waits for another process's writer lock before giving
    /// up and naming the holder.
    ///
    /// A full build of a large repository takes seconds, not minutes, so a
    /// minute is generous headroom rather than a guess. Bounded because an
    /// unbounded wait turns a crashed-but-not-dead holder into a hang with no
    /// diagnostic, which is strictly worse than a refusal that names a pid.
    pub const WRITER_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    /// Poll interval while waiting for the writer lock. Short enough that a
    /// released lock is picked up promptly, long enough not to spin a core.
    const WRITER_LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(25);

    /// Transaction behaviour for a generation write.
    ///
    /// K13: `Immediate`, matching the prunes, which already use it and document
    /// why — the write lock is taken at `BEGIN` rather than at whichever
    /// statement first needs it, so two writers queue on the busy handler
    /// instead of discovering the conflict partway through and failing an
    /// upgrade that SQLite does not retry.
    ///
    /// Exposed as a named constant because the effect is not observable: SQLite
    /// offers no way to read a transaction's behaviour back, so the policy is
    /// asserted directly rather than inferred from a race that reproduces only
    /// sometimes. The same reason `should_vacuum` and
    /// `should_retire_for_new_binary` are pure functions.
    pub const GENERATION_TX_BEHAVIOR: TransactionBehavior = TransactionBehavior::Immediate;

    /// Path of the advisory writer lock guarding `db_path`.
    pub fn writer_lock_path(db_path: &Path) -> std::path::PathBuf {
        let canonical = db_path.canonicalize().ok();
        let db_path = canonical.as_deref().unwrap_or(db_path);
        let mut name = db_path.file_name().map_or_else(
            || std::ffi::OsString::from("devmap-store"),
            |name| name.to_os_string(),
        );
        name.push(".writer.lock");
        match db_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
            _ => std::path::PathBuf::from(name),
        }
    }

    /// Path of the zero-copy mmap CSR graph sidecar (`<db_path>.csr`) accompanying `db_path`.
    pub fn csr_sidecar_path(db_path: &Path) -> std::path::PathBuf {
        let canonical = db_path.canonicalize().ok();
        let db_path = canonical.as_deref().unwrap_or(db_path);
        let mut name = db_path.file_name().map_or_else(
            || std::ffi::OsString::from("devmap-store"),
            |name| name.to_os_string(),
        );
        name.push(".csr");
        match db_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
            _ => std::path::PathBuf::from(name),
        }
    }

    /// Take the cross-process writer lock for the store at `db_path` (K13).
    ///
    /// There was no such lock. Two `devmap build` processes — or a build and
    /// the daemon's drain — raced on SQLite's five-second `busy_timeout` alone,
    /// and the loser surfaced `database is locked` after having already paid
    /// for a full extraction and resolution. That is the worst possible place
    /// to fail: all of the cost, none of the result, and an error message that
    /// names neither the other writer nor anything the caller can do.
    ///
    /// An `flock`, mirroring `protocol::lock_ipc_endpoint`: the kernel releases
    /// it when the holder dies, so no stale-lock cleanup exists to go wrong.
    /// `try_lock` in a bounded poll rather than the blocking `lock`, because a
    /// blocking wait cannot be given a deadline and a writer that hangs forever
    /// behind a wedged peer is not an improvement on one that fails.
    ///
    /// The holder writes its pid into the file, so the timeout can say who.
    ///
    /// The process also records which thread holds each lock, by lock-file
    /// path as spelled after alias resolution, so that `Store::open` creating
    /// a store under a lock its own thread holds does not wait on itself.
    /// That contract is per thread and per spelling: the same store reached
    /// through a different spelling (a symlinked parent that did not exist when
    /// the lock was taken) or opened from another thread is not recognised and
    /// waits on the lock like any other process would.
    pub fn lock_writer_at(db_path: &Path, wait: std::time::Duration) -> anyhow::Result<WriterLock> {
        Self::lock_writer_at_watched(db_path, wait, &mut |_| std::ops::ControlFlow::Continue(()))
    }

    /// [`Store::lock_writer_at`] that shows the wait to `watch` while another
    /// holder has the lock, and ends it when `watch` breaks. The one lock
    /// implementation: the unwatched calls pass a watch that never breaks.
    pub fn lock_writer_at_watched(
        db_path: &Path,
        wait: std::time::Duration,
        watch: &mut dyn FnMut(&WriterLockWait<'_>) -> std::ops::ControlFlow<()>,
    ) -> anyhow::Result<WriterLock> {
        let db_path = devmap_extract::safe_fs::resolve_file_alias(db_path)?;
        Self::validate_database_file(&db_path)?;
        let lock_path = Self::writer_lock_path(&db_path);
        Self::lock_file_watched(&lock_path, wait, watch)
    }

    /// The bounded, pid-recording exclusive `flock` behind
    /// [`Store::lock_writer_at`], for a lock file that is not a database's
    /// (the shared bases directory's `.lock`). One owner for the poll policy:
    /// contention waits, a failed check is reported as such, and the timeout
    /// names the holder's pid.
    pub fn lock_file_at(lock_path: &Path, wait: std::time::Duration) -> anyhow::Result<WriterLock> {
        Self::lock_file_watched(
            lock_path,
            wait,
            &mut |_| std::ops::ControlFlow::Continue(()),
        )
    }

    fn lock_file_watched(
        lock_path: &Path,
        wait: std::time::Duration,
        watch: &mut dyn FnMut(&WriterLockWait<'_>) -> std::ops::ControlFlow<()>,
    ) -> anyhow::Result<WriterLock> {
        use devmap_extract::safe_fs::{Access, Creation, SafeFile};
        let lock_path = lock_path.to_path_buf();
        let mut file = SafeFile::open(&lock_path, Access::ReadWrite, Creation::IfMissing).map_err(
            |error| {
                anyhow::anyhow!(
                    "cannot safely open writer lock {}: {error}",
                    lock_path.display()
                )
            },
        )?;

        Self::poll_writer_lock_watched(
            || file.try_lock(),
            wait,
            Self::WRITER_LOCK_POLL,
            &lock_path,
            watch,
        )?;

        // The prior holder may have updated its pid while this caller waited.
        // After taking the lock, validate ownership of the actual descriptor
        // and replace its diagnostic record without a stale content snapshot.
        use std::io::{Seek, Write};
        file.require_owned()?;
        file.rewind()?;
        file.set_len(0)?;
        file.write_all(std::process::id().to_string().as_bytes())?;
        file.flush()?;
        // Windows byte-range locks prohibit diagnostic reads of the locked
        // bytes. The separate owner file follows the same checked-write rule.
        #[cfg(windows)]
        devmap_extract::safe_fs::write(
            &lock_path.with_extension("lock.owner"),
            std::process::id().to_string().as_bytes(),
        )?;
        super::held_writer_locks()
            .get_or_insert_with(Default::default)
            .insert(lock_path.clone(), std::thread::current().id());
        Ok(WriterLock {
            file: Some(file),
            path: Some(lock_path),
        })
    }

    /// The bounded `try_lock` poll behind [`Store::lock_writer_at`].
    ///
    /// Contention and a failed check are different events and must not share
    /// an answer. `Err(_busy)` matched both `TryLockError::WouldBlock` — some
    /// other process holds it, so wait — and `TryLockError::Error` — the lock
    /// call itself failed, so nothing at all is known about ownership. On a
    /// filesystem that does not implement `flock` (ENOLCK, EOPNOTSUPP) the
    /// second is what *every* attempt returns, so a build polled the full
    /// `wait` and then failed with "another devmap writer holds … (pid
    /// unknown)": a definite claim about a process that does not exist, made
    /// by a check that never ran, after a minute spent waiting for it.
    /// `protocol::lock_ipc_endpoint` refuses that collapse for the IPC
    /// endpoint; this is the same policy for the store's writer lock.
    ///
    /// The attempt arrives as a closure so this decision has exactly one
    /// owner and can be driven by a test — no filesystem refuses `flock` on
    /// demand, and an untestable policy is how the collapse survived here
    /// while being explicitly rejected one crate away.
    #[cfg(test)]
    pub(super) fn poll_writer_lock<F>(
        attempt: F,
        wait: std::time::Duration,
        poll: std::time::Duration,
        lock_path: &Path,
    ) -> anyhow::Result<()>
    where
        F: FnMut() -> std::result::Result<(), std::fs::TryLockError>,
    {
        Self::poll_writer_lock_watched(attempt, wait, poll, lock_path, &mut |_| {
            std::ops::ControlFlow::Continue(())
        })
    }

    /// The unwatched poll that calls `watch` after each refused attempt
    /// with how long the wait has run; `Break` ends it with a refusal that says
    /// it was cancelled, not that the bound passed.
    pub(super) fn poll_writer_lock_watched<F>(
        mut attempt: F,
        wait: std::time::Duration,
        poll: std::time::Duration,
        lock_path: &Path,
        watch: &mut dyn FnMut(&WriterLockWait<'_>) -> std::ops::ControlFlow<()>,
    ) -> anyhow::Result<()>
    where
        F: FnMut() -> std::result::Result<(), std::fs::TryLockError>,
    {
        let started = std::time::Instant::now();
        let deadline = started + wait;
        loop {
            match attempt() {
                Ok(()) => return Ok(()),
                Err(std::fs::TryLockError::WouldBlock) => {
                    let waited = started.elapsed();
                    if watch(&WriterLockWait {
                        lock_path,
                        waited,
                        bound: wait,
                    })
                    .is_break()
                    {
                        anyhow::bail!(
                            "waiting for the devmap writer lock {lock_path:?} was cancelled \
                             after {waited:?}"
                        );
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(anyhow::Error::new(super::WriterLockHeld {
                            lock_path: lock_path.to_path_buf(),
                            holder_pid: Self::writer_lock_holder(lock_path),
                            waited: wait,
                        }));
                    }
                    std::thread::sleep(poll);
                }
                Err(std::fs::TryLockError::Error(error)) => anyhow::bail!(
                    "the devmap writer lock {lock_path:?} could not be taken: {error}; \
                     ownership is unknown, so no claim is made about another writer"
                ),
            }
        }
    }

    /// The pid a lock holder recorded in its lock file, or `"unknown"`.
    ///
    /// Diagnostic only: the lock is the `flock`, not the file's contents, so
    /// every failure here degrades the message rather than the exclusion.
    pub(super) fn writer_lock_holder(lock_path: &Path) -> String {
        use devmap_extract::safe_fs::{Access, Creation, SafeFile};

        #[cfg(windows)]
        let owner_path = lock_path.with_extension("lock.owner");
        #[cfg(not(windows))]
        let owner_path = lock_path.to_path_buf();
        SafeFile::open(&owner_path, Access::Read, Creation::Never)
            .and_then(|mut handle| handle.read_text(64))
            .ok()
            .map(|holder| holder.trim().to_string())
            .filter(|pid| pid.parse::<u32>().is_ok_and(|pid| pid > 0))
            .unwrap_or_else(|| "unknown".to_string())
    }

    /// [`Store::lock_writer_at`] for the file this store was opened from.
    ///
    /// An in-memory store returns an unheld guard — see [`WriterLock`]: it is
    /// private to this process and this `Store`, whose mutex already serialises
    /// its writers, so there is no second writer to exclude.
    pub fn lock_writer(&self, wait: std::time::Duration) -> anyhow::Result<WriterLock> {
        self.refuse_if_read_only()?;
        match &self.db_path {
            Some(path) => Self::lock_writer_at(path, wait),
            None => Ok(WriterLock {
                file: None,
                path: None,
            }),
        }
    }

    /// Open a store **without creating one**, for read commands.
    ///
    /// `Store::open` uses `Connection::open`, which creates the file — so every
    /// read was also a write. `devmap status` against a repository with no
    /// store left an empty database behind, and that file is what let
    /// `DevMapClient._start_daemon` spawn `devmap serve` on the *next* call,
    /// which built a generation in the background. An identical command then
    /// failed on the first invocation and succeeded on the second: "unavailable"
    /// was a race, not a state.
    ///
    /// A read answers from what exists, or reports that nothing is there. It
    /// does not create the thing it is reading, and it does not migrate, heal,
    /// or switch the journal mode of a store some other repository owns.
    /// An older schema is an error from [`Store::admit_reader_schema`], not a
    /// migration: the caller records the store as unreadable.
    pub fn open_existing<P: AsRef<Path>>(db_path: P) -> Result<Option<Self>> {
        let path = db_path.as_ref();
        if !path.is_file() {
            return Ok(None);
        }
        Self::admit_store_for_read(path)?;
        Ok(Some(Self::open_read_only(path)?))
    }

    /// Open a sealed immutable base snapshot (`chmod 0444`, rollback journal,
    /// zero `-wal`/`-shm` sidecars) with `?immutable=1` and an optional worktree
    /// `repo_root_override`.
    ///
    /// Fails closed if `db_path` has any write permission bit set or has
    /// `-wal`/`-shm` sidecars so live mutable `devmap.sqlite` files can never
    /// be opened with `?immutable=1` (`SQLITE_CORRUPT` hazard under concurrent
    /// writers).
    pub fn open_immutable_snapshot<P: AsRef<Path>>(
        db_path: P,
        repo_root_override: Option<String>,
    ) -> Result<Self> {
        use devmap_extract::safe_fs::{Access, Creation, SafeFile};
        let resolved = devmap_extract::safe_fs::resolve_file_alias(db_path.as_ref())
            .map_err(|error| refusal(error.to_string()))?;
        let file = SafeFile::open(&resolved, Access::Read, Creation::Never).map_err(|error| {
            refusal(format!(
                "cannot open immutable snapshot {}: {error}",
                resolved.display()
            ))
        })?;
        Self::open_immutable_snapshot_file(&file, &resolved, repo_root_override)
    }

    /// [`Self::open_immutable_snapshot`] for a file the caller already holds.
    ///
    /// On macOS the connection is bound to `file`'s descriptor (`/dev/fd/N`,
    /// which is not a symlink there), so renaming, replacing or deleting the name
    /// `label` before or after the open cannot change what the store reads. On
    /// Linux `/dev/fd/N` is a symlink into `/proc/self/fd`, which SQLite resolves
    /// to a name, so the open is path-bound there: callers rely on that name
    /// being inside a directory only the owner writes (the lane's own `stack/`).
    /// `label` is the name the store reports and where its sidecars would sit.
    /// Elsewhere the connection opens `label`.
    pub fn open_immutable_snapshot_file(
        file: &std::fs::File,
        label: &Path,
        repo_root_override: Option<String>,
    ) -> Result<Self> {
        let path = label;
        let metadata = file.metadata().map_err(|error| {
            refusal(format!(
                "cannot inspect immutable snapshot {}: {error}",
                path.display()
            ))
        })?;
        if !metadata.is_file() {
            return Err(refusal(format!(
                "immutable snapshot {} is not a regular file",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = metadata.mode();
            if mode & 0o222 != 0 {
                return Err(refusal(format!(
                    "immutable snapshot {} is writable (mode {:04o}); refusing ?immutable=1 open on mutable database",
                    path.display(),
                    mode & 0o7777
                )));
            }
        }
        #[cfg(not(unix))]
        {
            if !metadata.permissions().readonly() {
                return Err(refusal(format!(
                    "immutable snapshot {} is writable; refusing ?immutable=1 open on mutable database",
                    path.display()
                )));
            }
        }
        for suffix in crate::seed::SQLITE_SIDECARS {
            let sidecar = crate::seed::sidecar(path, suffix);
            let sidecar_path = sidecar.as_path();
            match std::fs::symlink_metadata(sidecar_path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Ok(_) => {
                    return Err(refusal(format!(
                        "immutable snapshot {} has active sidecar {}; refusing ?immutable=1 open",
                        path.display(),
                        sidecar_path.display()
                    )));
                }
                Err(error) => {
                    return Err(refusal(format!(
                        "cannot inspect sidecar {} for immutable snapshot {}: {error}",
                        sidecar_path.display(),
                        path.display()
                    )));
                }
            }
        }

        let setup_lock = super::connection_setup_for(path);
        let setup = setup_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        #[cfg(unix)]
        let conn = {
            use std::os::fd::AsRawFd;
            Self::open_immutable(Path::new(&format!("/dev/fd/{}", file.as_raw_fd())))?
        };
        #[cfg(not(unix))]
        let conn = Self::open_immutable(path)?;
        conn.busy_timeout(Self::BUSY_TIMEOUT)?;
        let stamped: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        drop(setup);

        let store_label = path.display().to_string();
        Self::admit_reader_schema(&conn, &store_label, stamped)?;
        Self::reject_triggers(&conn)?;
        Self::configure_connection(&conn)?;
        Self::validate_schema(&conn)?;

        Ok(Self {
            conn: Mutex::new(conn),
            edge_index: Mutex::new(None),
            summary_snapshot: Mutex::new(None),
            scoped_attribution_cache: Mutex::new(None),
            docstrings_cache: Mutex::new(None),
            generation_counts: Mutex::new(None),
            fts_reachable: Mutex::new(None),
            generation_analysis_status: Mutex::new(None),
            generation_checks: Mutex::new(GenerationChecks::default()),
            store_health_cache: Mutex::new(None),
            source_freshness_cache: std::sync::Arc::new(Mutex::new(None)),
            source_freshness_watcher_live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
            lazy_source_verification: std::sync::atomic::AtomicBool::new(false),
            lazy_walk: Mutex::new(LazyWalk::default()),
            db_path: Some(path.to_path_buf()),
            read_only: true,
            full_text_damage: None,
            repo_root_override,
            latest_extraction_for_path_calls: std::sync::atomic::AtomicU64::new(0),
            fts_deep_check_calls: std::sync::atomic::AtomicU64::new(0),
            fts_vouch: Mutex::new(FtsVouch::Unasked),
            store_health_probe_calls: std::sync::atomic::AtomicU64::new(0),
            last_persist_stats: Mutex::new(None),
            trust_affected_resolution_scope: std::sync::atomic::AtomicBool::new(false),
            scoped_resolution_slice: std::sync::atomic::AtomicBool::new(false),
            delta_file_state_rows_decoded: std::sync::atomic::AtomicU64::new(0),
            latest_extractions_rows_decoded: std::sync::atomic::AtomicU64::new(0),
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        Self::harden_connection(&conn)?;
        Self::configure_connection(&conn)?;
        Self::migrate(&mut conn, ":memory:")?;
        Ok(Self {
            conn: Mutex::new(conn),
            edge_index: Mutex::new(None),
            summary_snapshot: Mutex::new(None),
            scoped_attribution_cache: Mutex::new(None),
            docstrings_cache: Mutex::new(None),
            generation_counts: Mutex::new(None),
            fts_reachable: Mutex::new(None),
            generation_analysis_status: Mutex::new(None),
            generation_checks: Mutex::new(GenerationChecks::default()),
            store_health_cache: Mutex::new(None),
            source_freshness_cache: std::sync::Arc::new(Mutex::new(None)),
            source_freshness_watcher_live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
            lazy_source_verification: std::sync::atomic::AtomicBool::new(false),
            lazy_walk: Mutex::new(LazyWalk::default()),
            db_path: None,
            read_only: false,
            full_text_damage: None,
            repo_root_override: None,
            latest_extraction_for_path_calls: std::sync::atomic::AtomicU64::new(0),
            fts_deep_check_calls: std::sync::atomic::AtomicU64::new(0),
            fts_vouch: Mutex::new(FtsVouch::Unasked),
            store_health_probe_calls: std::sync::atomic::AtomicU64::new(0),
            last_persist_stats: Mutex::new(None),
            trust_affected_resolution_scope: std::sync::atomic::AtomicBool::new(false),
            scoped_resolution_slice: std::sync::atomic::AtomicBool::new(false),
            delta_file_state_rows_decoded: std::sync::atomic::AtomicU64::new(0),
            latest_extractions_rows_decoded: std::sync::atomic::AtomicU64::new(0),
        })
    }
}
