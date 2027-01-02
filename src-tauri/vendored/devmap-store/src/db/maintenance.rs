use super::integrity::StoredSummary;
use super::interned::{literal_values_of, retire_literal_values};
use super::{
    lock_conn, refusal, PageSizeConversion, Store, VacuumAction, VacuumOutcome, WalCheckpointMode,
    WalCheckpointResult,
};
use rusqlite::OptionalExtension;
use rusqlite::{params, Connection, Result, TransactionBehavior};
use std::ops::{Deref, DerefMut};
use std::sync::MutexGuard;

/// Most index pages one prune merges in each full-text index.
const FULL_TEXT_MERGE_PAGES: i64 = 500;

/// Delete the labels that no dead row names.
pub(crate) const RETIRE_DEAD_LABELS: &str = "DELETE FROM dead_labels WHERE id NOT IN (
         SELECT exemption_reason_id FROM dead_reports WHERE exemption_reason_id IS NOT NULL
          UNION SELECT evidence_path_id FROM dead_reports WHERE evidence_path_id IS NOT NULL
          UNION SELECT test_reachability_id FROM dead_reports
          WHERE test_reachability_id IS NOT NULL)";

struct FtsSourceRow {
    payload_id: i64,
    ord: usize,
    name: String,
    qualified_name: String,
    path: String,
}

/// The store's connection with `foreign_keys` switched off, switched back on
/// by [`Self::restore`] on the way out and by `Drop` on every other way out.
///
/// The pragma is a no-op inside a transaction, so it is changed before the
/// prune opens its own and restored after that has committed or rolled back:
/// declare the guard before the transaction and the reverse drop order gives
/// exactly that on `?` and on a panic. A restore that fails leaves the one
/// connection every later write goes through unconstrained, so the explicit
/// path returns it as an error; `Drop` can only say so on stderr.
struct ForeignKeysOff<'a> {
    conn: MutexGuard<'a, Connection>,
    restored: bool,
}

impl<'a> ForeignKeysOff<'a> {
    fn new(conn: MutexGuard<'a, Connection>) -> Result<Self> {
        // Built first so that the checks below also restore on their way out.
        let guard = Self {
            conn,
            restored: false,
        };
        guard.conn.pragma_update(None, "foreign_keys", "OFF")?;
        if guard.foreign_keys()? != 0 {
            return Err(refusal(
                "could not switch foreign keys off for the prune: the pragma is ignored \
                 inside a transaction, and one is open on the store connection",
            ));
        }
        Ok(guard)
    }

    fn foreign_keys(&self) -> Result<i64> {
        self.conn
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
    }

    fn switch_on(&self) -> Result<()> {
        self.conn.pragma_update(None, "foreign_keys", "ON")?;
        if self.foreign_keys()? != 1 {
            return Err(refusal(
                "foreign keys did not come back on after the prune; refusing to leave the \
                 store connection unconstrained",
            ));
        }
        Ok(())
    }

    fn restore(&mut self) -> Result<()> {
        self.switch_on()?;
        self.restored = true;
        Ok(())
    }
}

impl Deref for ForeignKeysOff<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.conn
    }
}

impl DerefMut for ForeignKeysOff<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

impl Drop for ForeignKeysOff<'_> {
    fn drop(&mut self) {
        if !self.restored {
            if let Err(error) = self.switch_on() {
                eprintln!("devmap-store: {error}");
            }
        }
    }
}

/// Refuse, by naming the first offender, when any table's foreign key to
/// `parent` has a row whose parent no longer exists.
///
/// The prune runs with foreign keys off (see `prune_generations_except_latest`),
/// so this is what replaces the constraint's refusal of a retirement that left
/// something pointing at a deleted row. It asks only about `parent`: a
/// violation of some other key is not this prune's to report, and failing on it
/// would wedge the prune on a store it did not damage.
fn refuse_dangling_references(tx: &Connection, parent: &str) -> Result<()> {
    let children: Vec<String> = tx
        .prepare(
            "SELECT DISTINCT m.name FROM sqlite_master m, pragma_foreign_key_list(m.name) f
              WHERE m.type = 'table' AND f.\"table\" = ?1
              ORDER BY m.name",
        )?
        .query_map(params![parent], |row| row.get(0))?
        .collect::<Result<_>>()?;
    for child in children {
        let mut check = tx.prepare(&format!(
            "PRAGMA foreign_key_check(\"{}\")",
            child.replace('"', "\"\"")
        ))?;
        let mut rows = check.query([])?;
        while let Some(row) = rows.next()? {
            let violated: String = row.get("parent")?;
            if violated == parent {
                let rowid: Option<i64> = row.get("rowid")?;
                return Err(refusal(format!(
                    "foreign_key_check: retiring `{parent}` rows left `{child}` row {rowid:?} \
                     naming one that no longer exists; the prune is rolled back"
                )));
            }
        }
    }
    Ok(())
}

/// What [`Store::delete_payload_rows`] removed that a caller acts on.
pub(super) struct DeletedPayloadRows {
    pub(super) fts: usize,
    /// Dictionary texts that went with their last row: a [`TextIds`] that read
    /// them must forget.
    ///
    /// [`TextIds`]: super::interned::TextIds
    #[cfg(feature = "parse")]
    pub(super) literal_values: usize,
}

impl Store {
    /// Every file indexed by one named generation.
    ///
    /// Refuses a generation the store does not hold, rather than answering
    /// `[]`. This is the only reader that takes its generation id from the
    /// caller, and every caller resolves that id in a *separate* call —
    /// `devmap-query`'s `savings` does `latest_generation_id()` and then this,
    /// with a prune-capable writer free to commit twice in between. Measured
    /// against the pre-refusal code, all three of these returned the same
    /// `Ok([])`: a live generation holding one file, that same generation once
    /// `prune_generations_except_latest` had removed it, and generation 9999,
    /// which was never written.
    ///
    /// So a lost generation reached `savings` as `corpus_bytes: 0,
    /// corpus_files_unreadable: 0` — a repository with nothing in it — and the
    /// report whose own documentation refuses to count an unreadable file as
    /// zero bytes did exactly that one level up. "Not in this store" and
    /// "indexed no files" are different facts and only one of them is an
    /// answer.
    ///
    /// The existence check and the select are one deferred snapshot
    /// ([`Self::generation_snapshot`]): a prune that commits between them,
    /// from another connection, is invisible to the select, so a generation
    /// the check found is listed with the files it had, never as `[]`.
    ///
    /// A caller that wants "the latest generation's files" must not resolve the
    /// id in a separate call and pass it here: a prune between the two is a
    /// refusal for a store that is not empty. [`Self::latest_generation_paths`]
    /// is that read in one snapshot.
    pub fn list_generation_paths(&self, generation_id: u32) -> Result<Vec<String>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation_id)? else {
            return Err(refusal(format!(
                "generation {generation_id} is not in this store — it was pruned \
                 or never written — so the files it indexed are unknown, not none; \
                 re-read the latest generation id and ask again"
            )));
        };
        Self::generation_paths_in(&snapshot, generation_id)
    }

    /// The latest generation and every file it indexed, read in one snapshot.
    ///
    /// `None` when the store holds no generation. The id and the files cannot
    /// disagree: a prune that commits after the snapshot is taken is invisible
    /// to the select, so the answer is the generation as it was when it was
    /// pinned — never a refusal for a store that was only being pruned, which
    /// is what `latest_generation_id()` followed by
    /// [`Self::list_generation_paths`] returned when a prune landed between the
    /// two calls.
    pub fn latest_generation_paths(&self) -> Result<Option<(u32, Vec<String>)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        Ok(Some((
            generation,
            Self::generation_paths_in(&snapshot, generation)?,
        )))
    }

    fn generation_paths_in(
        snapshot: &rusqlite::Connection,
        generation_id: u32,
    ) -> Result<Vec<String>> {
        let mut stmt = snapshot.prepare(
            "SELECT DISTINCT p.path FROM generation_nodes n
             JOIN paths p ON p.id = n.file_id
             WHERE n.generation_id = ?1",
        )?;
        let rows = stmt.query_map(params![generation_id], |row| row.get(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Fraction of the database that must be free before a full `VACUUM` earns
    /// its exclusive lock and whole-file rewrite.
    pub const VACUUM_FREELIST_RATIO: f64 = 0.05;

    /// Absolute free-byte floor above which incremental vacuum runs even when
    /// `freelist_count / page_count` is still below [`Self::VACUUM_FREELIST_RATIO`].
    ///
    /// On large stores (> 1 GiB), a 5% ratio leaves > 50 MiB of dead pages
    /// unreclaimed. Bounding the freelist at 16 MiB keeps steady-state waste
    /// small without triggering vacuum on tiny churn.
    pub const VACUUM_FREELIST_MIN_BYTES: i64 = 16 * 1024 * 1024;

    /// Whether the current page accounting justifies a `VACUUM`.
    ///
    /// Split out from [`Store::vacuum_if_needed`] because the decision and the
    /// effect are separately wrong-able and only the decision is cheaply
    /// observable. Mutation testing replaced this predicate's `&&` with `||`
    /// and its `/` with `*` and `%` without any test failing: every surviving
    /// mutant still vacuumed in the one scenario under test, and below the
    /// threshold "declined to vacuum" and "vacuumed but reclaimed nothing" are
    /// indistinguishable from page counts alone. Exposed as a pure function so
    /// the policy can be asserted directly instead of inferred from a side
    /// effect it does not reliably produce.
    pub fn should_vacuum(freelist_count: i64, page_count: i64) -> bool {
        page_count > 0 && (freelist_count as f64 / page_count as f64) > Self::VACUUM_FREELIST_RATIO
    }

    /// Whether the current page accounting justifies reclaiming free pages,
    /// considering both [`Self::VACUUM_FREELIST_RATIO`] and the absolute byte
    /// floor [`Self::VACUUM_FREELIST_MIN_BYTES`].
    pub fn should_vacuum_with_page_size(
        freelist_count: i64,
        page_count: i64,
        page_size: i64,
    ) -> bool {
        if page_count <= 0 || freelist_count <= 0 {
            return false;
        }
        if Self::should_vacuum(freelist_count, page_count) {
            return true;
        }
        page_size > 0 && freelist_count.saturating_mul(page_size) >= Self::VACUUM_FREELIST_MIN_BYTES
    }

    /// Return the current number of rows in `generations` without opening a
    /// write transaction.
    pub fn generation_count(&self) -> Result<usize> {
        let conn = lock_conn(&self.conn)?;
        let count: i64 =
            conn.query_row("SELECT COUNT(*) FROM generations", [], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Check `PRAGMA freelist_count`, `PRAGMA page_count`, and `PRAGMA page_size`
    /// against [`Self::should_vacuum_with_page_size`] without running a WAL
    /// checkpoint.
    ///
    /// Used on narrow delta builds that skipped pruning to avoid paying a
    /// full WAL checkpoint when no pages were freed. A store that still has
    /// older text to take out needs one whatever its freelist.
    pub fn freelist_needs_vacuum_without_checkpoint(&self) -> Result<bool> {
        if self.may_hold_older_text()? {
            return Ok(true);
        }
        let conn = lock_conn(&self.conn)?;
        let freelist_count: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(Self::should_vacuum_with_page_size(
            freelist_count,
            page_count,
            page_size,
        ))
    }

    /// Rewrite an existing store at [`Self::PAGE_SIZE`].
    ///
    /// Page size is fixed when a database first gets content, so a store
    /// written before the default was raised keeps its old one for life — the
    /// pragma in `configure_connection` is accepted and ignored, and the daemon
    /// reopens whatever it finds, so nothing in the normal course of running
    /// ever converts one. This is the supported way, and it is deliberately an
    /// operator action: the rewrite takes an exclusive lock and leaves WAL for
    /// its duration.
    ///
    /// `VACUUM` alone will not do it. SQLite refuses to change `page_size` on a
    /// WAL database and reports no error when it refuses, so the journal mode
    /// has to come down for the rewrite and go back up after. Measured on a
    /// 299 MB store: 2 s, 299 MB -> 296 MB.
    ///
    /// WAL is restored on the failure path too. A store left in DELETE mode
    /// still works but blocks readers behind every writer, which is a
    /// performance cliff nobody would attribute to a repair that errored.
    pub fn convert_page_size(&self) -> anyhow::Result<PageSizeConversion> {
        let _writer = self.lock_writer(Self::WRITER_LOCK_WAIT)?;
        let conn = lock_conn(&self.conn)?;
        let before: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        if before == Self::PAGE_SIZE {
            return Ok(PageSizeConversion {
                before,
                after: before,
                converted: false,
            });
        }

        let rewrite = (|| -> rusqlite::Result<()> {
            conn.pragma_update(None, "journal_mode", "DELETE")?;
            conn.pragma_update(None, "page_size", Self::PAGE_SIZE)?;
            conn.execute_batch("VACUUM")?;
            Ok(())
        })();
        // Back to WAL whether or not the rewrite worked.
        let restored = conn.pragma_update(None, "journal_mode", "WAL");
        rewrite?;
        restored?;

        let after: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        if after != Self::PAGE_SIZE {
            anyhow::bail!(
                "page size is still {after} after the rewrite; expected {}. The database was \
                 not converted and is unchanged.",
                Self::PAGE_SIZE
            );
        }
        Ok(PageSizeConversion {
            before,
            after,
            converted: true,
        })
    }

    /// Free pages one `vacuum_if_needed` will reclaim at most.
    ///
    /// Incremental vacuum costs time proportional to the pages it moves, so
    /// this bounds a single build's reclaim rather than the database's size.
    /// 65,536 pages is 256 MiB at the default 4 KiB page size — far above the
    /// per-build churn measured here (a prune frees on the order of 5% of the
    /// file), so the steady state reclaims everything in one pass and the cap
    /// only bites when a long-neglected store has accumulated a backlog. That
    /// backlog then drains over consecutive builds instead of stalling one.
    /// Expressed in bytes, then converted to pages against the page size the
    /// database actually has.
    ///
    /// This bound is on *time*, and the doc above says why: incremental vacuum
    /// costs time proportional to the pages it moves. Pages are not a fixed
    /// amount of work — a page is 4 KiB in a store written before the page size
    /// was raised and 16 KiB in one written after, so a constant expressed in
    /// pages means four times the bytes, and four times the stall, depending on
    /// which store it is applied to. It was 65,536 pages, calibrated at 4 KiB;
    /// 256 MiB is that same budget stated in the unit the cost is actually
    /// proportional to.
    pub(super) const INCREMENTAL_VACUUM_MAX_BYTES: i64 = 256 * 1024 * 1024;

    /// The cap above in pages, for a database with `page_size`-byte pages.
    ///
    /// Never zero: a page size larger than the whole budget would otherwise
    /// request a reclaim of nothing and report it as a bounded one, which is a
    /// check that could not run reporting as a check that passed.
    pub fn incremental_vacuum_max_pages(page_size: i64) -> i64 {
        if page_size <= 0 {
            return 1;
        }
        (Self::INCREMENTAL_VACUUM_MAX_BYTES / page_size).max(1)
    }

    /// How long a TRUNCATE checkpoint waits for a reader before falling back to
    /// PASSIVE. See [`Store::checkpoint_wal`] for why it is not zero.
    pub(super) const CHECKPOINT_BUSY_TIMEOUT: std::time::Duration =
        std::time::Duration::from_millis(250);

    /// Reclaim free pages, cheaply where the database allows it.
    ///
    /// **Why not a plain `VACUUM`.** `VACUUM` rebuilds the entire database into
    /// a new file: its cost is proportional to the *database*, not to the waste
    /// being reclaimed, and it takes an exclusive lock for the duration. Because
    /// every build prunes a generation, the freelist crosses
    /// [`Self::VACUUM_FREELIST_RATIO`] on essentially every build — so the
    /// whole-file rewrite ran nearly every time. Measured on DevCouncil's own
    /// store: 937 ms of a 3.40 s incremental build, 28% of the wall time, to
    /// reclaim a few percent of the file.
    ///
    /// `PRAGMA incremental_vacuum(N)` moves only free pages to the end and
    /// truncates, costing what the waste costs. It requires the database to
    /// have been created with `auto_vacuum = INCREMENTAL`; a database in mode
    /// NONE cannot be switched without a full rewrite, so those keep the old
    /// path. That is the honest fallback — an incremental vacuum on a mode-NONE
    /// database is a silent no-op, and a reclaim that quietly reclaims nothing
    /// is exactly the failure `vacuum_returns_freed_pages_to_the_filesystem`
    /// exists to catch.
    ///
    /// **The trade this makes, stated plainly.** A full `VACUUM` compacted the
    /// file to its live size every build; this does not. Measured over 15
    /// consecutive incremental builds of DevCouncil, the store settles at
    /// 295 MB against ~197 MB of live data and *stays there* — the free pages
    /// left by each prune are reused by the next generation's write instead of
    /// being returned to the filesystem and immediately re-allocated. So the
    /// cost is a bounded ~50% space overhead, not unbounded growth, and the
    /// bound is what makes it acceptable: the file did not move off 295 MB
    /// across those 15 builds, and the WAL stayed truncated. Reclaim time went
    /// from 937 ms to 2 ms over the same window.
    pub fn vacuum_if_needed(&self) -> Result<VacuumOutcome> {
        self.vacuum_if_needed_after(&mut || Ok(()))
    }

    /// [`Self::vacuum_if_needed`] for a store that files were exported from.
    /// `renew_exports` runs before older text is taken out, see
    /// [`Self::take_out_older_text_after`].
    pub fn vacuum_if_needed_after(
        &self,
        renew_exports: &mut dyn FnMut() -> std::result::Result<(), String>,
    ) -> Result<VacuumOutcome> {
        // Checkpoint before reading the page accounting.
        //
        // In WAL mode `PRAGMA freelist_count` reports the *main database file*.
        // Pages freed by the two prunes that run immediately before this live
        // in the WAL until a checkpoint folds them back, so the freelist read
        // here was reporting the state before this build's pruning — and it
        // read *below* the threshold while a third of the file was in fact
        // free. Measured on this repository: eight consecutive builds each
        // declined to reclaim in 0 ms while the freelist sat at 33.2% and the
        // store stayed pinned at 295 MB; a manual `incremental_vacuum` on the
        // same file immediately took it to 0.4% and 50,684 pages.
        //
        // A reclaim policy reading stale accounting does not merely reclaim
        // late — it reports "nothing to reclaim" with perfect confidence, which
        // is the failure mode that hides indefinitely. A checkpoint failure is
        // not fatal here: the decision is then made on the same stale numbers
        // as before, so this can only improve the accuracy of the answer, and
        // refusing to reclaim because bookkeeping was unavailable would be
        // worse than reclaiming on a conservative estimate.
        let checkpoint_before = self.checkpoint_wal().ok();

        if self.may_hold_older_text()? {
            let (freelist_before, page_count_before) = {
                let conn = lock_conn(&self.conn)?;
                (
                    conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?,
                    conn.query_row("PRAGMA page_count", [], |row| row.get(0))?,
                )
            };
            // The generation is written by now; a clean-up that fails is one
            // that waits, not a build that failed.
            let waits = self
                .take_out_older_text_after(renew_exports)
                .unwrap_or_else(|error| Some(error.to_string()));
            match waits {
                None => {
                    let conn = lock_conn(&self.conn)?;
                    let page_count: i64 =
                        conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
                    return Ok(VacuumOutcome {
                        freelist_before,
                        page_count_before,
                        action: VacuumAction::CleanedOlderText,
                        checkpoint: checkpoint_before,
                        pages_freed: (page_count_before - page_count).max(0),
                    });
                }
                Some(why) => eprintln!(
                    "devmap-store: this index may still hold text that earlier versions \
                     stored and this one withholds. Taking it out waits for a later build: {why}"
                ),
            }
        }

        let conn = lock_conn(&self.conn)?;
        let freelist_count: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let page_count: i64 = conn.query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        if !Self::should_vacuum_with_page_size(freelist_count, page_count, page_size) {
            return Ok(VacuumOutcome {
                freelist_before: freelist_count,
                page_count_before: page_count,
                action: VacuumAction::Declined,
                // Nothing was reclaimed, so the checkpoint that matters is the
                // one taken above to make the accounting current.
                checkpoint: checkpoint_before,
                pages_freed: 0,
            });
        }
        // 0 = NONE, 1 = FULL, 2 = INCREMENTAL. Only 2 supports the pragma.
        let auto_vacuum: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
        if auto_vacuum == 2 {
            let requested = freelist_count.min(Self::incremental_vacuum_max_pages(page_size));
            // Step the pragma to exhaustion, and count what it moved.
            //
            // `PRAGMA incremental_vacuum(N)` is not a statement that does its
            // work on the first step and then reports: it frees **one page per
            // row stepped**, up to N. Neither `execute` nor `execute_batch`
            // does that. `execute` refuses a statement that returns rows
            // outright (`ExecuteReturnedResults`), and `execute_batch` — the
            // workaround that was here — steps once and moves to the next
            // statement in the batch (rusqlite 0.31 `lib.rs::execute_batch`).
            // So the reclaim freed exactly one page per build, for as long as
            // this code has existed, while printing the number it had asked
            // for. Measured on the live store: 1 ms, one page, four builds in a
            // row, 701 MB unchanged at a 67.7% freelist.
            //
            // A PRAGMA argument cannot be bound as a parameter; `requested` is
            // derived from `PRAGMA freelist_count` and a compile-time constant,
            // never from a caller.
            let pages_freed = {
                let mut stmt = conn.prepare(&format!("PRAGMA incremental_vacuum({requested})"))?;
                let mut rows = stmt.query([])?;
                let mut freed: i64 = 0;
                while rows.next()?.is_some() {
                    freed += 1;
                }
                freed
            };
            // Checkpoint *after* the reclaim, not only before it. The
            // truncation the pragma just performed is a WAL frame; without this
            // it never reaches the main file, and the store reports pages
            // reclaimed while its size does not move. See
            // `VacuumOutcome::checkpoint`.
            drop(conn);
            let checkpoint = self.checkpoint_wal().ok();
            return Ok(VacuumOutcome {
                freelist_before: freelist_count,
                page_count_before: page_count,
                action: VacuumAction::Incremental { requested },
                checkpoint,
                pages_freed,
            });
        }

        // A store already in mode NONE is converted here rather than at open.
        // Switching `auto_vacuum` on a populated database only takes effect on
        // the next full rewrite — and this branch is that rewrite. The
        // conversion is therefore free: this build was going to pay for a
        // `VACUUM` either way, and every build after it takes the bounded path
        // above. Doing it in `open` instead would put a whole-file rewrite in
        // front of read commands like `devmap status`, which must stay cheap.
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        conn.execute("VACUUM", [])?;
        drop(conn);
        let checkpoint = self.checkpoint_wal().ok();
        Ok(VacuumOutcome {
            freelist_before: freelist_count,
            page_count_before: page_count,
            action: VacuumAction::FullConverting,
            checkpoint,
            // A full `VACUUM` rewrites the file without its free pages, so
            // every page that was free is gone.
            pages_freed: freelist_count,
        })
    }

    /// Attempt to truncate the WAL and explicitly fall back to a non-blocking
    /// passive checkpoint when an active reader prevents truncation (S18).
    pub fn checkpoint_wal(&self) -> Result<WalCheckpointResult> {
        let conn = lock_conn(&self.conn)?;
        let (busy, log_frames, checkpointed_frames) =
            Self::truncate_wal(&conn, Self::CHECKPOINT_BUSY_TIMEOUT)?;
        if busy == 0 {
            return Ok(WalCheckpointResult {
                mode: WalCheckpointMode::Truncate,
                busy,
                log_frames,
                checkpointed_frames,
            });
        }
        let (busy, log_frames, checkpointed_frames) =
            conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        Ok(WalCheckpointResult {
            mode: WalCheckpointMode::Passive,
            busy,
            log_frames,
            checkpointed_frames,
        })
    }

    /// `PRAGMA wal_checkpoint(TRUNCATE)` with a bounded wait: `(busy, frames in
    /// the log, frames checkpointed)`.
    ///
    /// TRUNCATE honors busy_timeout and could otherwise monopolize the store
    /// mutex for seconds while a reader holds a snapshot. Bound the wait instead
    /// of removing it; the caller falls back on what does not block. Only the
    /// watermark passes zero: it can record a WAL it could not empty.
    ///
    /// K2: `checkpoint_wal`'s bound used to be zero, which is not a short wait — it is no wait
    /// at all, and it loses to any reader that happens to hold the WAL at that
    /// instant. PASSIVE then runs, and PASSIVE *cannot truncate*, so the pages
    /// an incremental vacuum just freed stayed in a WAL that grew to 109 MB
    /// while the main file never moved. A quarter of a second is long enough to
    /// outlast a transient reader and short enough that no build notices it.
    pub(super) fn truncate_wal(
        conn: &Connection,
        wait: std::time::Duration,
    ) -> Result<(i64, i64, i64)> {
        let previous_ms: i64 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        let previous_ms = u64::try_from(previous_ms)
            .map_err(|_| refusal("SQLite returned a negative busy_timeout".to_string()))?;
        conn.busy_timeout(wait)?;
        let checkpoint = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        });
        conn.busy_timeout(std::time::Duration::from_millis(previous_ms))?;
        checkpoint
    }

    /// Populate `nodes_fts` from every retained payload's symbols in `tx`.
    ///
    /// Separated so in-place repair and the clean-clone fallback share the
    /// exact same symbol query and rowid encoding.
    fn populate_fts_in_tx(tx: &Connection) -> Result<()> {
        let collected = Self::read_fts_source_rows(tx)?;
        Self::insert_fts_rows(tx, &collected)
    }

    fn read_fts_source_rows(conn: &Connection) -> Result<Vec<FtsSourceRow>> {
        let mut stmt = conn.prepare(
            "SELECT n.payload_id, n.ord_in_file, n.name, n.qualified_name, p.path
             FROM payload_nodes n
             JOIN file_payloads fp ON fp.payload_id = n.payload_id
             JOIN paths p ON p.id = fp.file_id
             ORDER BY n.payload_id, n.ord_in_file",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(FtsSourceRow {
                payload_id: row.get::<_, i64>(0)?,
                ord: row.get::<_, u32>(1)? as usize,
                name: row.get::<_, String>(2)?,
                qualified_name: row.get::<_, String>(3)?,
                path: row.get::<_, String>(4)?,
            })
        })?;
        rows.collect::<Result<Vec<_>>>()
    }

    fn insert_fts_rows(tx: &Connection, rows: &[FtsSourceRow]) -> Result<()> {
        for row in rows {
            let fts_rowid = Self::fts_rowid(row.payload_id, row.ord)?;
            tx.prepare_cached(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path) VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![fts_rowid, row.name, row.qualified_name, row.path])?;
        }
        Ok(())
    }

    /// Rebuild the full-text index from every retained payload's symbol rows.
    ///
    /// First attempts an in-place `DROP TABLE nodes_fts`, recreate, and
    /// repopulate. When a shadow table's B-tree pages are damaged, SQLite
    /// fails `DROP TABLE nodes_fts` itself with `SQLITE_CORRUPT`; in that case
    /// this falls back to cloning all healthy non-FTS tables into a clean
    /// sibling file, rebuilding `nodes_fts`, verifying integrity, and
    /// atomically swapping the store file under the writer lock.
    ///
    /// If canonical non-FTS tables (such as `payload_nodes`) are also
    /// unreadable, repair aborts without modifying the original store file.
    pub fn repair_fts(&self) -> Result<()> {
        let _writer = if let Some(db_path) = self.db_path.as_deref() {
            let lock_path = Self::writer_lock_path(db_path);
            let held_here = super::held_writer_locks()
                .as_ref()
                .and_then(|held| held.get(&lock_path))
                .is_some_and(|holder| *holder == std::thread::current().id());
            if held_here {
                None
            } else {
                Some(
                    self.lock_writer(Self::WRITER_LOCK_WAIT)
                        .map_err(|error| refusal(format!("{error:#}")))?,
                )
            }
        } else {
            None
        };

        let mut conn = lock_conn(&self.conn)?;
        let definition: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'nodes_fts'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| {
                refusal(
                    "this store has no `nodes_fts` table to repair; it is not a current \
                     DevMap store — run `devmap build`",
                )
            })?;

        let is_corrupt = |error: &rusqlite::Error| {
            error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt)
        };

        // Attempt in-place drop + rebuild first. Keep canonical table reads
        // distinct from FTS5 mutations so a corrupt `payload_nodes` table
        // rolls back immediately instead of triggering a pointless clone.
        enum InPlaceOutcome {
            /// `seen`: the `PRAGMA data_version` the index was rebuilt at.
            Repaired {
                seen: i64,
            },
            NeedsCleanClone(rusqlite::Error),
        }

        // `ask_fts` (schema v32) and `ask_body_fts` (schema v45) are rebuilt
        // alongside `nodes_fts` when the schema has them, in place and in the
        // clean clone alike.
        let ask_definition: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'ask_fts'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let ask_body_definition: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'ask_body_fts'",
                [],
                |row| row.get(0),
            )
            .optional()?;

        let in_place = (|| -> Result<InPlaceOutcome> {
            let tx = conn.transaction()?;
            if let Err(error) = tx.execute_batch("DROP TABLE nodes_fts") {
                return if is_corrupt(&error) {
                    Ok(InPlaceOutcome::NeedsCleanClone(error))
                } else {
                    Err(error)
                };
            }
            if let Err(error) = tx.execute_batch(&definition) {
                return if is_corrupt(&error) {
                    Ok(InPlaceOutcome::NeedsCleanClone(error))
                } else {
                    Err(error)
                };
            }
            // Canonical tables: if these fail with SQLITE_CORRUPT, roll back
            // and return the error directly.
            let collected = Self::read_fts_source_rows(&tx)?;
            if let Err(error) = Self::insert_fts_rows(&tx, &collected) {
                return if is_corrupt(&error) {
                    Ok(InPlaceOutcome::NeedsCleanClone(error))
                } else {
                    Err(error)
                };
            }
            if let Some(ask_def) = ask_definition.as_deref() {
                let rebuilt = tx
                    .execute_batch("DROP TABLE ask_fts")
                    .and_then(|()| tx.execute_batch(ask_def))
                    .and_then(|()| Self::backfill_ask_fts(&tx));
                if let Err(error) = rebuilt {
                    return if is_corrupt(&error) {
                        Ok(InPlaceOutcome::NeedsCleanClone(error))
                    } else {
                        Err(error)
                    };
                }
            }
            if let Some(ask_body_def) = ask_body_definition.as_deref() {
                let rebuilt = tx
                    .execute_batch("DROP TABLE ask_body_fts")
                    .and_then(|()| tx.execute_batch(ask_body_def))
                    .and_then(|()| Self::backfill_ask_body_fts(&tx));
                if let Err(error) = rebuilt {
                    return if is_corrupt(&error) {
                        Ok(InPlaceOutcome::NeedsCleanClone(error))
                    } else {
                        Err(error)
                    };
                }
            }
            // Nothing else can commit until this has, and after it a commit by
            // another connection moves this.
            let seen = Self::connection_stamp(&tx)?.data_version;
            if let Err(error) = tx.commit() {
                return if is_corrupt(&error) {
                    Ok(InPlaceOutcome::NeedsCleanClone(error))
                } else {
                    Err(error)
                };
            }
            if let Some(detail) = Self::check_full_text_index_integrity(&conn)? {
                return Ok(InPlaceOutcome::NeedsCleanClone(refusal(format!(
                    "in-place FTS5 rebuild left index damaged: {detail}"
                ))));
            }
            Ok(InPlaceOutcome::Repaired { seen })
        })()?;

        let seen = match in_place {
            InPlaceOutcome::Repaired { seen } => seen,
            InPlaceOutcome::NeedsCleanClone(corrupt_err) => {
                let Some(db_path) = self.db_path.as_deref() else {
                    return Err(corrupt_err);
                };
                self.repair_fts_by_clean_clone(
                    &mut conn,
                    db_path,
                    &definition,
                    ask_definition.as_deref(),
                    ask_body_definition.as_deref(),
                )?;
                Self::connection_stamp(&conn)?.data_version
            }
        };

        // The memos described the index/file this just replaced.
        if let Ok(mut cache) = self.fts_reachable.lock() {
            *cache = None;
        }
        if let Ok(mut cache) = self.generation_counts.lock() {
            *cache = None;
        }
        if let Ok(mut cache) = self.edge_index.lock() {
            *cache = None;
        }
        if let Ok(mut cache) = self.generation_analysis_status.lock() {
            *cache = None;
        }
        if let Ok(mut cache) = self.store_health_cache.lock() {
            *cache = None;
        }
        if let Some(generation) = Self::latest_generation_id_locked(&conn)? {
            #[cfg(test)]
            super::integrity::fire_stamp_interleave(super::integrity::StampStep::Checked);
            self.vouch_for_fts(&conn, generation, seen, StoredSummary::Drop)?;
        }
        Ok(())
    }

    /// Clean-clone fallback for [`Store::repair_fts`]: copy every non-FTS
    /// table, index, view, and `sqlite_sequence` entry into a clean sibling
    /// file, rebuild `nodes_fts` (and `ask_fts` when the schema has it),
    /// verify integrity, and atomically swap the
    /// file under the writer lock.
    fn repair_fts_by_clean_clone(
        &self,
        conn: &mut Connection,
        db_path: &std::path::Path,
        fts_definition: &str,
        ask_fts_definition: Option<&str>,
        ask_body_fts_definition: Option<&str>,
    ) -> Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};

        // Ownership-first rule: prove the owner record is still readable
        // before creating or swapping any file.
        Self::refuse_writes_when_owner_unreadable(db_path)?;

        static CLONE_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = CLONE_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut tmp_name = db_path.as_os_str().to_os_string();
        tmp_name.push(format!(".fts-repair-{}-{seq}.tmp", std::process::id()));
        let tmp_path = std::path::PathBuf::from(tmp_name);

        struct TempCloneGuard {
            path: std::path::PathBuf,
            armed: bool,
        }
        impl Drop for TempCloneGuard {
            fn drop(&mut self) {
                if self.armed {
                    crate::seed::discard_staged(&self.path);
                }
            }
        }
        let mut guard = TempCloneGuard {
            path: tmp_path.clone(),
            armed: true,
        };

        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        let user_version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

        let is_fts_object = |name: &str| -> bool {
            name == "nodes_fts"
                || Self::FTS_SHADOW_TABLES.contains(&name)
                || name == "ask_fts"
                || Self::ASK_FTS_SHADOW_TABLES.contains(&name)
                || name == "ask_body_fts"
                || Self::ASK_BODY_FTS_SHADOW_TABLES.contains(&name)
        };

        // Read schema definitions from source `sqlite_master`.
        let mut tables: Vec<(String, String)> = Vec::new();
        let mut indexes: Vec<String> = Vec::new();
        let mut views: Vec<String> = Vec::new();
        let mut has_sqlite_sequence = false;
        {
            let mut stmt = conn.prepare(
                "SELECT type, name, tbl_name, sql
                 FROM sqlite_master
                 WHERE sql IS NOT NULL
                 ORDER BY rowid",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?;
            for entry in rows {
                let (kind, name, tbl_name, sql) = entry?;
                if name == "sqlite_sequence" {
                    has_sqlite_sequence = true;
                    continue;
                }
                if is_fts_object(&name) || is_fts_object(&tbl_name) {
                    continue;
                }
                match kind.as_str() {
                    "table" => tables.push((name, sql)),
                    "index" => indexes.push(sql),
                    "view" => views.push(sql),
                    _ => {}
                }
            }
        }

        // Build and verify the clean sibling database.
        {
            let mut tmp_conn = Connection::open(&tmp_path)?;
            Self::harden_connection(&tmp_conn)?;
            tmp_conn.pragma_update(None, "page_size", page_size)?;
            tmp_conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
            tmp_conn.pragma_update(None, "synchronous", "NORMAL")?;
            tmp_conn.pragma_update(None, "temp_store", "MEMORY")?;
            tmp_conn.pragma_update(None, "foreign_keys", "OFF")?;
            Self::enable_wal(&tmp_conn)?;

            let tmp_tx = tmp_conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (name, create_sql) in &tables {
                tmp_tx.execute_batch(create_sql)?;
                let escaped = name.replace('"', "\"\"");
                let columns: Vec<String> = {
                    let mut col_stmt =
                        conn.prepare(&format!("PRAGMA table_info(\"{escaped}\")"))?;
                    let mapped = col_stmt.query_map([], |row| row.get::<_, String>(1))?;
                    mapped.collect::<Result<Vec<_>>>()?
                };
                if columns.is_empty() {
                    continue;
                }
                let col_list: String = columns
                    .iter()
                    .map(|c| format!("\"{}\"", c.replace('"', "\"\"")))
                    .collect::<Vec<_>>()
                    .join(", ");
                let placeholders: String = (1..=columns.len())
                    .map(|idx| format!("?{idx}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let select_sql = format!("SELECT {col_list} FROM \"{escaped}\"");
                let insert_sql =
                    format!("INSERT INTO \"{escaped}\" ({col_list}) VALUES ({placeholders})");

                let mut src_stmt = conn.prepare(&select_sql)?;
                let mut dst_stmt = tmp_tx.prepare(&insert_sql)?;
                let mut src_rows = src_stmt.query([])?;
                while let Some(row) = src_rows.next()? {
                    let mut values = Vec::with_capacity(columns.len());
                    for idx in 0..columns.len() {
                        values.push(row.get::<_, rusqlite::types::Value>(idx)?);
                    }
                    dst_stmt.execute(rusqlite::params_from_iter(values.iter()))?;
                }
            }

            if has_sqlite_sequence {
                let seq_rows: Vec<(String, i64)> = {
                    let mut stmt = conn.prepare("SELECT name, seq FROM sqlite_sequence")?;
                    let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
                    mapped.collect::<Result<Vec<_>>>()?
                };
                tmp_tx.execute("DELETE FROM sqlite_sequence", [])?;
                for (name, seq_val) in seq_rows {
                    if !is_fts_object(&name) {
                        tmp_tx.execute(
                            "INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)",
                            params![name, seq_val],
                        )?;
                    }
                }
            }

            for sql in &indexes {
                tmp_tx.execute_batch(sql)?;
            }
            for sql in &views {
                tmp_tx.execute_batch(sql)?;
            }

            tmp_tx.execute_batch(fts_definition)?;
            Self::populate_fts_in_tx(&tmp_tx)?;
            if let Some(ask_def) = ask_fts_definition {
                tmp_tx.execute_batch(ask_def)?;
                Self::backfill_ask_fts(&tmp_tx)?;
            }
            if let Some(ask_body_def) = ask_body_fts_definition {
                tmp_tx.execute_batch(ask_body_def)?;
                Self::backfill_ask_body_fts(&tmp_tx)?;
            }
            tmp_tx.pragma_update(None, "user_version", user_version)?;
            tmp_tx.commit()?;

            tmp_conn.pragma_update(None, "foreign_keys", "ON")?;
            Self::validate_schema(&tmp_conn)?;
            if let Some(detail) = Self::check_full_text_index_integrity(&tmp_conn)? {
                return Err(refusal(format!(
                    "rebuilt full-text index failed integrity verification: {detail}"
                )));
            }
            let quick: String = tmp_conn.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
            if !quick.eq_ignore_ascii_case("ok") {
                return Err(refusal(format!(
                    "rebuilt store failed PRAGMA quick_check: {quick}"
                )));
            }
            let _ = tmp_conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        }

        // Remove any lingering temp sidecars before swapping.
        for suffix in crate::seed::SQLITE_SIDECARS {
            let _ = std::fs::remove_file(crate::seed::sidecar(&tmp_path, suffix));
        }

        // Close the open file handle to `db_path` before removing its sidecars
        // and atomically replacing it with the clean clone.
        *conn = Connection::open_in_memory()?;

        for suffix in crate::seed::SQLITE_SIDECARS {
            let sidecar = crate::seed::sidecar(db_path, suffix);
            if let Err(error) = crate::seed::remove_file_if_present(&sidecar) {
                let _ = Self::reopen_repaired_connection(conn, db_path);
                return Err(refusal(format!(
                    "could not remove stale sidecar {} before swapping repaired store: {error:#}",
                    sidecar.display()
                )));
            }
        }

        if let Err(error) = std::fs::rename(&tmp_path, db_path) {
            let _ = Self::reopen_repaired_connection(conn, db_path);
            return Err(refusal(format!(
                "could not swap repaired store into {}: {error}",
                db_path.display()
            )));
        }
        guard.armed = false;

        Self::reopen_repaired_connection(conn, db_path)
    }

    fn reopen_repaired_connection(conn: &mut Connection, db_path: &std::path::Path) -> Result<()> {
        let fresh = Connection::open(db_path)?;
        Self::harden_connection(&fresh)?;
        Self::configure_connection(&fresh)?;
        Self::enable_wal(&fresh)?;
        *conn = fresh;
        Ok(())
    }

    /// Removes the rows derived from one payload: its symbols' full-text
    /// entries first, then its symbols and its literals. The payload row itself
    /// is the caller's to keep or delete.
    ///
    /// The one owner of "what depends on a payload", called by the in-place
    /// replacement of a budget refusal, by the reconciliation of a reused
    /// payload whose symbols no longer match the extraction in hand, and --
    /// through [`Store::delete_unreferenced_payloads`] -- by retention.
    pub(super) fn delete_payload_rows(
        tx: &Connection,
        payload_id: i64,
    ) -> Result<DeletedPayloadRows> {
        let low = payload_id << crate::schema::NODE_ORD_BITS;
        let high = low + i64::from(crate::schema::MAX_NODES_PER_PAYLOAD);
        let fts = tx
            .prepare_cached("DELETE FROM nodes_fts WHERE rowid >= ?1 AND rowid < ?2")?
            .execute(params![low, high])?;
        tx.prepare_cached("DELETE FROM ask_fts WHERE rowid >= ?1 AND rowid < ?2")?
            .execute(params![low, high])?;
        tx.prepare_cached("DELETE FROM ask_body_fts WHERE rowid >= ?1 AND rowid < ?2")?
            .execute(params![low, high])?;
        tx.prepare_cached("DELETE FROM payload_nodes WHERE payload_id = ?1")?
            .execute(params![payload_id])?;
        tx.prepare_cached("DELETE FROM clone_block_rows WHERE payload_id = ?1")?
            .execute(params![payload_id])?;
        let values = literal_values_of(tx, "payload_id = ?1", &[&payload_id])?;
        tx.prepare_cached("DELETE FROM literal_rows WHERE payload_id = ?1")?
            .execute(params![payload_id])?;
        let _literal_values = retire_literal_values(tx, &values)?;
        tx.prepare_cached("DELETE FROM payload_routes WHERE payload_id = ?1")?
            .execute(params![payload_id])?;
        tx.prepare_cached("DELETE FROM payload_route_sites WHERE payload_id = ?1")?
            .execute(params![payload_id])?;
        Ok(DeletedPayloadRows {
            fts,
            #[cfg(feature = "parse")]
            literal_values: _literal_values,
        })
    }

    /// The identity of one symbol: its payload and its place in that payload,
    /// packed as `payload_id << NODE_ORD_BITS | ord_in_file`.
    ///
    /// It is the symbol's `nodes_fts` rowid and the `ordinal` the
    /// `generation_nodes` view reports, and nothing about it names a
    /// generation, which is what lets the rows be written once per payload.
    /// The one owner of the encoding: the readers decode with
    /// [`FTS_PAYLOAD_SQL`](super::FTS_PAYLOAD_SQL) and
    /// [`FTS_ORD_SQL`](super::FTS_ORD_SQL), which a test holds to the same
    /// constant. Refuses an `ord_in_file` that would spill into the payload's
    /// bits, and a payload id that would not fit a rowid, rather than wrapping
    /// into another symbol's identity.
    pub(super) fn fts_rowid(payload_id: i64, ord_in_file: usize) -> Result<i64> {
        let ord = u32::try_from(ord_in_file)
            .ok()
            .filter(|ord| *ord < crate::schema::MAX_NODES_PER_PAYLOAD)
            .ok_or_else(|| {
                refusal(format!(
                    "payload {payload_id} holds more than {} symbols, which a symbol's \
                     identity cannot address; refusing to wrap into another symbol's rowid",
                    crate::schema::MAX_NODES_PER_PAYLOAD
                ))
            })?;
        if payload_id <= 0 || payload_id >= (1i64 << (62 - crate::schema::NODE_ORD_BITS)) {
            return Err(refusal(format!(
                "payload id {payload_id} does not fit a symbol identity"
            )));
        }
        Ok((payload_id << crate::schema::NODE_ORD_BITS) | i64::from(ord))
    }

    /// Deletes every payload no `file_rows` range names, with the rows derived
    /// from it, and returns how many full-text rows that removed.
    ///
    /// The one place a payload is retired. Run after the closed ranges have been
    /// deleted, in the retention transaction.
    pub(super) fn delete_unreferenced_payloads(tx: &Connection) -> Result<usize> {
        let orphans: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT payload_id FROM file_payloads
                  WHERE payload_id NOT IN (SELECT payload_id FROM file_rows)",
            )?;
            let ids = stmt
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<_>>>()?;
            ids
        };
        if !orphans.is_empty()
            && Self::relation_is_table(tx, "delta_resolver_patches")?
            && Self::relation_is_table(tx, "delta_patch_prior_payloads")?
        {
            let patch_jsons: Vec<String> = {
                let mut stmt =
                    tx.prepare("SELECT prior_hashes_json FROM delta_resolver_patches")?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>>>()?
            };
            if !patch_jsons.is_empty() {
                let mut needed: std::collections::HashSet<(String, i64)> =
                    std::collections::HashSet::new();
                for json in &patch_jsons {
                    if let Ok(map) =
                        serde_json::from_str::<std::collections::BTreeMap<String, u64>>(json)
                    {
                        for (path, hash) in map {
                            needed.insert((path, hash as i64));
                        }
                    }
                }
                if !needed.is_empty() {
                    let mut lookup = tx.prepare_cached(
                        "SELECT p.path, fp.content_hash, fp.extraction_json
                           FROM file_payloads fp
                           JOIN paths p ON p.id = fp.file_id
                          WHERE fp.payload_id = ?1",
                    )?;
                    let mut archive = tx.prepare_cached(
                        "INSERT OR IGNORE INTO delta_patch_prior_payloads
                            (path, content_hash, extraction_blob)
                         VALUES (?1, ?2, ?3)",
                    )?;
                    for payload_id in &orphans {
                        if let Some((path, content_hash, extraction_blob)) = lookup
                            .query_row(params![payload_id], |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, i64>(1)?,
                                    row.get::<_, rusqlite::types::Value>(2)?,
                                ))
                            })
                            .optional()?
                        {
                            if needed.contains(&(path.clone(), content_hash)) {
                                archive.execute(params![path, content_hash, extraction_blob])?;
                            }
                        }
                    }
                }
            }
        }
        let mut fts_rows = 0;
        for payload_id in &orphans {
            fts_rows += Self::delete_payload_rows(tx, *payload_id)?.fts;
            tx.prepare_cached("DELETE FROM file_payloads WHERE payload_id = ?1")?
                .execute(params![payload_id])?;
        }
        Ok(fts_rows)
    }

    pub fn prune_generations_except_latest(&self, keep_generations: usize) -> Result<usize> {
        self.prune_generations_keeping(keep_generations, &[])
    }

    /// Prune old generations while retaining:
    /// 1. The latest `keep_generations.max(1)` generations by `id DESC`, and
    /// 2. Up to [`crate::schema::MAX_PINNED_BASELINE_GENERATIONS`] additional
    ///    generations matching the newest generation for each commit SHA in
    ///    `pinned_head_shas` (used to retain base-branch snapshots for
    ///    `--since <base> --delta` regression queries).
    pub fn prune_generations_keeping(
        &self,
        keep_generations: usize,
        pinned_head_shas: &[&str],
    ) -> Result<usize> {
        self.prune_generations(keep_generations, pinned_head_shas, false)
    }

    /// [`Self::prune_generations_keeping`]; `thorough` also takes out the
    /// dictionary texts that a prune leaves for later because nothing reads
    /// them, when there is no generation to delete, too. The full-text indexes
    /// are left to its caller, who makes them anew.
    pub(super) fn prune_generations(
        &self,
        keep_generations: usize,
        pinned_head_shas: &[&str],
        thorough: bool,
    ) -> Result<usize> {
        // Foreign keys are off for this transaction and on again after it.
        //
        // `unresolved_rows` declares `source_file_id`, `reason_id` and
        // `classification_id` as foreign keys and indexes none of them as a
        // leading column, so with the constraint on, every `paths` or
        // `unresolved_texts` row retired below makes SQLite scan the whole
        // ledger to prove nothing names it: K orphans, K full scans. That is
        // what a rename or a branch switch turns into minutes. An index on each
        // column would answer it, at the per-row write cost v21 removed; so the
        // constraint steps aside for the one transaction whose own anti-joins
        // already decide what is unreferenced, and `refuse_dangling_references`
        // asks the question once per child table before the commit.
        let mut conn = ForeignKeysOff::new(lock_conn(&self.conn)?)?;

        // Always retain the latest generation; the method name promises that
        // older generations are pruned while the current one remains usable.
        let keep_generations = keep_generations.max(1);

        // The candidate list is read inside the write transaction. Choosing the
        // rows to delete and deleting them is one decision: a DEFERRED
        // transaction would let a concurrent writer commit a new generation
        // between the SELECT and the DELETEs, so the stale list could prune a
        // generation that is now within the retention window.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::withdraw_a_stamp_that_is_wrong(&tx)?;

        let gen_rows: Vec<(u32, String)> = {
            let mut stmt = tx.prepare("SELECT id, head_sha FROM generations ORDER BY id DESC")?;
            let rows = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>>>()?;
            rows
        };

        if gen_rows.is_empty() || (gen_rows.len() <= keep_generations && !thorough) {
            drop(tx);
            conn.restore()?;
            return Ok(0);
        }

        let mut retained: std::collections::HashSet<u32> = gen_rows
            .iter()
            .take(keep_generations)
            .map(|(id, _)| *id)
            .collect();

        let mut extra_pinned = 0usize;
        for &sha in pinned_head_shas {
            if extra_pinned >= crate::schema::MAX_PINNED_BASELINE_GENERATIONS {
                break;
            }
            if sha.is_empty() {
                continue;
            }
            if let Some((id, _)) = gen_rows.iter().find(|(_, head)| head == sha) {
                if retained.insert(*id) {
                    extra_pinned += 1;
                }
            }
        }

        let to_prune: Vec<u32> = gen_rows
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| !retained.contains(id))
            .collect();

        if to_prune.is_empty() && !thorough {
            drop(tx);
            conn.restore()?;
            return Ok(0);
        }

        let mut pruned_count = 0;

        for &old_gen in &to_prune {
            tx.execute(
                "DELETE FROM generation_coverage_gaps WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM dead_lists WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_edge_snapshots WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_summary_snapshots WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_intel_meta WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_god_nodes WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_import_cycles WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_file_coupling WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_analysis_meta WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_status_summary WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_layers WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_subsystems WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_file_subsystems WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_subsystem_edges WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_package_deps WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_package_members WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute(
                "DELETE FROM generation_packages WHERE generation_id = ?1",
                params![old_gen],
            )?;
            tx.execute("DELETE FROM generations WHERE id = ?1", params![old_gen])?;
            pruned_count += 1;
        }

        // Since v28 a file's membership and its digests are ranges, like the
        // edges below, and the symbols, literals and full-text rows belong to
        // payloads. Nothing of them is keyed by the generation just deleted:
        // what becomes unreachable is a range that had ended by the oldest
        // retained generation, and then a payload no remaining range names.
        // Edges and unresolved calls are not deleted per generation: since v18
        // one row covers the whole range of generations it was valid for, and
        // deleting it because *one* of them went away would take it from the
        // retained ones too.
        //
        // What becomes unreachable instead is any row whose validity had already
        // ended by the oldest generation still retained — `valid_to <= cutoff`
        // is exactly "no retained generation can see this". Rows still open, and
        // rows closed later than the cutoff, are untouched.
        //
        // `idx_edge_rows_closed` and `idx_unresolved_rows_closed` make this a
        // scan of the closed rows rather than of the whole table. They are the
        // only partial indexes v18 keeps: the matching `valid_to IS NULL` half
        // made SQLite plan every *read* as a MULTI-INDEX OR over 102,083 rowid
        // lookups and cost a cold `impact` 40 ms — see `VALIDITY_RANGE_TABLES`.
        let cutoff = *retained.iter().min().expect("retained is non-empty");
        tx.execute(
            "DELETE FROM edge_facts WHERE valid_to IS NOT NULL AND valid_to <= ?1",
            params![cutoff],
        )?;
        let ledger_rows_deleted = tx.execute(
            "DELETE FROM ledger_rows WHERE valid_to IS NOT NULL AND valid_to <= ?1",
            params![cutoff],
        )?;

        tx.execute(
            "DELETE FROM file_rows WHERE valid_to IS NOT NULL AND valid_to <= ?1",
            params![cutoff],
        )?;
        tx.execute(
            "DELETE FROM digest_rows WHERE valid_to IS NOT NULL AND valid_to <= ?1",
            params![cutoff],
        )?;
        // Not by the cutoff: a pinned baseline holds that still for as long as it
        // is pinned, and every build in between closes a few runs that neither the
        // baseline nor the latest generations can see. `generations` holds only
        // the retained ones by now.
        tx.execute(
            "DELETE FROM attribution_chunks
              WHERE valid_to IS NOT NULL
                AND NOT EXISTS (SELECT 1 FROM generations g
                                 WHERE g.id >= valid_from AND g.id < valid_to)",
            [],
        )?;
        // A dead list outlives the generation that wrote it for as long as a
        // retained one still points at it, and a label for as long as a list
        // names it.
        let dead_rows_deleted = tx.execute(
            "DELETE FROM dead_reports WHERE list_id NOT IN (SELECT list_id FROM dead_lists)",
            [],
        )?;
        if dead_rows_deleted > 0 || thorough {
            tx.execute(RETIRE_DEAD_LABELS, [])?;
        }

        // A payload outlives its generations only for as long as some range
        // still names it. Closing and deleting the ranges above frees nothing on
        // its own -- the bytes are in `file_payloads`, and since v17 that is
        // where most of this store lives -- so the orphans go too, with the rows
        // derived from them: full-text entries first, because their rowids are
        // read out of `payload_nodes`, then symbols and literals, then the
        // payload. With foreign keys on, the payload's delete would be refused
        // while any of them remained; they are off for this transaction, so that
        // order is pinned instead by
        // `b10_every_child_of_file_payloads_is_cleared_before_the_payload_row`,
        // which reads the children from the schema.
        //
        // Deferred to after the loop rather than run per generation: a payload
        // shared by two pruned generations would otherwise be probed twice, and
        // the anti-join is one index scan either way.
        let fts_rows_removed = Self::delete_unreferenced_payloads(&tx)?;

        // The ledger's interning pool, retired because nothing else
        // would. Since v22 `reason` and `classification` are ids into
        // `unresolved_texts`, and a reason text names the file and symbol it is
        // about — so the pool churns as the tree does and would grow for the
        // life of the store if nothing retired it.
        //
        // `NOT IN` over the two id columns, not a probe per candidate: SQLite
        // materialises each subquery once, so this is two scans of
        // `unresolved_rows` and one of the pool, and no sort of their union. A
        // probe per candidate is what the foreign keys would have made of it
        // with the constraint on: an index on `reason_id` would answer it, at
        // exactly the per-row write amplification v21 removed, to serve a
        // statement that runs once a prune. That is why foreign keys are off for
        // this transaction instead. Both columns are `NOT NULL`, so `NOT IN` has
        // no NULL trap.
        //
        // After the deletes above, so the rows whose texts this is deciding
        // about are already gone, and only when one of them was deleted: a text
        // becomes unreferenced only when a row naming it goes (`reason_id` and
        // `classification_id` are written once, at insert, and never updated in
        // place), so a prune that deleted no ledger row has nothing to retire
        // here and does not pay for two scans of the ledger to learn that. A
        // text interned by a write whose row was then deduplicated waits for the
        // next prune that does delete ledger rows, which bounds it; the early
        // return above already gives a prune that drops no generation the same
        // contract.
        let texts_retired = if ledger_rows_deleted > 0 || thorough {
            tx.execute(
                "DELETE FROM ledger_texts WHERE id NOT IN (SELECT reason_id FROM ledger_rows)
                    AND id NOT IN (SELECT classification_id FROM ledger_rows)",
                [],
            )?
        } else {
            0
        };

        // Interned paths are shared by every retained generation and by edge
        // endpoints that need not have an extraction payload. Retire an id
        // only after every persisted reference has gone. Otherwise repeated
        // renames grow this table forever, and PathRanks reads and sorts the
        // entire history on every edge load. A reason text names its path by
        // id too, so this follows the pool's retirement. Keep this inside the same
        // transaction so a failed retirement also rolls back the prune.
        //
        // One `NOT IN` per relation, ANDed, not one over a `UNION` of them: the
        // union makes SQLite build and sort a de-duplicated temp b-tree of every
        // id in every relation before it can answer the first membership test,
        // where separate tests each probe an ephemeral index that is filled the
        // first time it is consulted, so a path the earlier tests already keep
        // never reaches the later ones. `file_payloads` goes first because
        // nearly every live path is named there. Every column is `NOT NULL`
        // (`file_id` and the edge endpoints by their declarations, the ledger's
        // `source_file_id` by v22's), so `NOT IN` has no NULL trap. The lazy
        // filling is planner behaviour the A/B in `benchmarks/` measures; the
        // plan can only show that the sort is gone.
        let paths_retired = tx.execute(
            "DELETE FROM paths WHERE id NOT IN (SELECT file_id FROM file_payloads)
                AND id NOT IN (SELECT file_id FROM file_rows)
                AND id NOT IN (SELECT file_id FROM digest_rows)
                AND id NOT IN (SELECT source_file_id FROM edge_facts)
                AND id NOT IN (SELECT target_file_id FROM edge_facts)
                AND id NOT IN (SELECT source_file_id FROM ledger_rows)
                AND id NOT IN (SELECT file_id FROM ledger_texts)
                AND id NOT IN (SELECT file_id FROM dead_reports)",
            [],
        )?;

        // Foreign keys are off, so nothing has refused a retirement that left a
        // row pointing at what it deleted: ask, once, before committing. Only
        // for a parent this prune actually deleted from, and only for the keys
        // that name it. A drifted anti-join must fail here and roll the prune
        // back, never dangle `source_file_id` (see the note on
        // `MIGRATION_V21_TO_V22`).
        if paths_retired > 0 {
            refuse_dangling_references(&tx, "paths")?;
        }
        if texts_retired > 0 {
            refuse_dangling_references(&tx, "ledger_texts")?;
            tx.execute(
                "DELETE FROM ledger_text_shapes WHERE id NOT IN (SELECT shape_id FROM ledger_texts)",
                [],
            )?;
            refuse_dangling_references(&tx, "ledger_text_shapes")?;
        }

        Self::retire_symbol_texts(&tx, thorough)?;

        // FTS5 deletes only tombstone their postings; without a merge the freed
        // space stays inside the index and the prune reclaims nothing there.
        //
        // Only when this prune removed full-text rows: a prune that deleted
        // nothing from the indexes owes them nothing.
        //
        // After a thorough prune the indexes are made anew: a merge can keep the
        // words, see `full_text.rs`.
        if fts_rows_removed > 0 && !thorough {
            Self::compact_full_text(&tx, fts_rows_removed)?;
        }

        tx.commit()?;
        conn.restore()?;
        Ok(pruned_count)
    }

    /// Give back the space `removed` deleted full-text rows still hold.
    ///
    /// `optimize` rewrites every segment of an index, which a one-file edit
    /// must not pay for: it retires one payload's rows. So the indexes get a
    /// `merge` of at most [`FULL_TEXT_MERGE_PAGES`] pages, which keeps their
    /// segments few, and are rewritten only once the rows deleted since the
    /// last rewrite come to a quarter of the rows they hold. `merge` alone is
    /// not enough: it never reaches a large old segment, and an index churned
    /// a few percent at a time grew to three times its content.
    ///
    /// `nodes_fts` is counted for all three, which are keyed alike.
    fn compact_full_text(tx: &Connection, removed: usize) -> Result<()> {
        const INDEXES: [&str; 3] = ["nodes_fts", "ask_fts", "ask_body_fts"];
        let held: i64 = tx.query_row("SELECT COUNT(*) FROM nodes_fts_docsize", [], |row| {
            row.get(0)
        })?;
        let deleted: i64 = tx
            .query_row(
                "SELECT rows_deleted FROM full_text_compaction WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0_i64)
            .saturating_add(removed as i64);
        let rewrite = deleted.saturating_mul(4) >= held;
        for index in INDEXES {
            if rewrite {
                tx.execute(
                    &format!("INSERT INTO {index}({index}) VALUES('optimize')"),
                    [],
                )?;
            } else {
                tx.execute(
                    &format!("INSERT INTO {index}({index}, rank) VALUES('merge', ?1)"),
                    params![FULL_TEXT_MERGE_PAGES],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO full_text_compaction (singleton, rows_deleted) VALUES (1, ?1)
             ON CONFLICT (singleton) DO UPDATE SET rows_deleted = excluded.rows_deleted",
            params![if rewrite { 0 } else { deleted }],
        )?;
        Ok(())
    }

    /// Drop cached extractions no retained generation can still use (SC7).
    ///
    /// `extraction_cache` is keyed by content hash, so every edit to a file
    /// adds a row for the new content and leaves the old one behind forever —
    /// nothing ever deleted from this table. Measured: five edits to one file
    /// leave five rows, and on a 4,742-file repository the table reached
    /// 198 MiB of a 525 MiB database. An always-on watcher would grow it
    /// without bound.
    ///
    /// Eviction is by reachability, not recency. Recency is actively wrong
    /// here: a file untouched for months has an old `accessed_at` but its
    /// cached entry is precisely the one the next build needs, while the rows
    /// worth dropping are the superseded versions of files being edited right
    /// now. Keying on "is this content still referenced by a generation we
    /// kept" bounds the cache to the retained working set.
    ///
    /// A row is kept only when it is the *only* thing that can answer a lookup
    /// for its content: reachable from a retained generation, and not already
    /// answerable from that generation's own payload.
    ///
    /// S-4: the rule used to be stated as two clauses — drop what no generation
    /// references, and drop what a generation holds under the *same* full
    /// identity — and between them sat the rows an extraction-schema bump
    /// creates. A file cached under `(hash, python, g1, a1)` and re-extracted
    /// after a bump into `(hash, python, g2, a2)` kept its `(hash, python)`
    /// reachability, so clause one spared it, and its identity no longer
    /// matched, so clause two could not touch it — while the *servable* copy
    /// was evicted as a duplicate. Nothing could serve it and nothing could
    /// evict it, so every bump added a full extra copy of every payload to a
    /// table the paragraph above calls bounded.
    ///
    /// Stated as reachability instead: if a retained generation records a
    /// usable identity for this content, [`Self::try_get_cached_extraction`]
    /// answers from that generation, so no cache copy of it is reachable —
    /// whether its identity matches (the generation serves it) or not (nothing
    /// can). Only content whose generation rows carry NULL identity — written
    /// before schema v8, and deliberately never eligible for the fallback —
    /// still needs its cache row, and that row survives.
    ///
    /// Must run *after* `prune_generations_except_latest`, so `generation_files`
    /// already describes only retained generations.
    pub fn prune_extraction_cache(&self) -> Result<usize> {
        let mut conn = lock_conn(&self.conn)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::withdraw_a_stamp_that_is_wrong(&tx)?;
        let removed = tx.execute(
            "DELETE FROM extraction_cache
             WHERE (content_hash, language) NOT IN
                   (SELECT content_hash, language FROM generation_files)
                OR EXISTS (SELECT 1 FROM generation_files g
                            WHERE g.content_hash = extraction_cache.content_hash
                              AND g.language     = extraction_cache.language
                              AND g.grammar_version  IS NOT NULL
                              AND g.analyzer_version IS NOT NULL)",
            [],
        )?;
        tx.commit()?;
        Ok(removed)
    }

    #[cfg(feature = "parse")]
    pub fn try_get_cached_extraction(
        &self,
        key: &devmap_extract::cache::CacheKey,
    ) -> Result<Option<devmap_extract::model::Extraction>> {
        self.try_get_cached_extraction_with(key, parse_stored_extraction)
    }

    #[cfg(feature = "parse")]
    pub fn try_get_cached_extraction_for_path(
        &self,
        path: &str,
        key: &devmap_extract::cache::CacheKey,
    ) -> Result<Option<devmap_extract::model::Extraction>> {
        self.try_get_cached_extraction_for_path_with(Some(path), key, parse_stored_extraction)
    }

    /// Read one cached extraction, parsing with `parse`.
    ///
    /// The connection guard covers the SELECT only. `parse` runs after that
    /// guard is released, so two cached reads can decode at the same time.
    /// The identity gate is unchanged, and a payload that will not parse is
    /// still a store fault rather than a cache miss.
    #[cfg(feature = "parse")]
    pub(crate) fn try_get_cached_extraction_with<E>(
        &self,
        key: &devmap_extract::cache::CacheKey,
        parse: impl FnOnce(&str) -> std::result::Result<devmap_extract::model::Extraction, E>,
    ) -> Result<Option<devmap_extract::model::Extraction>>
    where
        E: std::fmt::Display,
    {
        let mut parse = Some(parse);
        self.try_get_cached_extraction_for_path_with(None, key, |json| {
            parse
                .take()
                .expect("unfiltered lookup parses at most one payload")(json)
        })
    }

    #[cfg(feature = "parse")]
    fn query_generation_files_fallback(
        conn: &rusqlite::Connection,
        path: Option<&str>,
        key: &devmap_extract::cache::CacheKey,
        what: &str,
    ) -> Result<Option<crate::payload_codec::StoredDocument>> {
        match path {
            Some(path) => conn
                .query_row(
                    "SELECT extraction_json FROM generation_files
                     WHERE content_hash = ?1 AND language = ?2
                       AND grammar_version = ?3 AND analyzer_version = ?4
                       AND file_id = (SELECT id FROM paths WHERE path = ?5)
                       AND (parse_outcome_json NOT LIKE '{\"Failed\":%'
                            OR engine_json LIKE '{\"NotApplicable\":%')
                     ORDER BY generation_id DESC
                     LIMIT 1",
                    params![
                        key.content_hash as i64,
                        key.language,
                        key.grammar_version,
                        key.analyzer_version,
                        path
                    ],
                    |row| crate::payload_codec::StoredDocument::from_value(row.get_ref(0)?, what),
                )
                .optional(),
            None => conn
                .query_row(
                    "SELECT extraction_json FROM generation_files
                     WHERE content_hash = ?1 AND language = ?2
                       AND grammar_version = ?3 AND analyzer_version = ?4
                       AND (parse_outcome_json NOT LIKE '{\"Failed\":%'
                            OR engine_json LIKE '{\"NotApplicable\":%')
                     ORDER BY generation_id DESC
                     LIMIT 1",
                    params![
                        key.content_hash as i64,
                        key.language,
                        key.grammar_version,
                        key.analyzer_version
                    ],
                    |row| crate::payload_codec::StoredDocument::from_value(row.get_ref(0)?, what),
                )
                .optional(),
        }
    }

    #[cfg(feature = "parse")]
    fn decode_cached_payload<E>(
        table: &str,
        document: crate::payload_codec::StoredDocument,
        key: &devmap_extract::cache::CacheKey,
        parse: &mut impl FnMut(&str) -> std::result::Result<devmap_extract::model::Extraction, E>,
    ) -> Result<devmap_extract::model::Extraction>
    where
        E: std::fmt::Display,
    {
        let what = format!("{table} content {:#018x}", key.content_hash);
        let json = document.into_json(&what)?;
        parse(&json).map_err(|error| {
            refusal(format!(
                "stored extraction payload in {table} for content \
                 {hash:#018x} ({language}, grammar {grammar}, analyzer \
                 {analyzer}) is invalid: {error}",
                hash = key.content_hash,
                language = key.language,
                grammar = key.grammar_version,
                analyzer = key.analyzer_version,
            ))
        })
    }

    #[cfg(feature = "parse")]
    fn try_get_cached_extraction_for_path_with<E>(
        &self,
        path: Option<&str>,
        key: &devmap_extract::cache::CacheKey,
        mut parse: impl FnMut(&str) -> std::result::Result<devmap_extract::model::Extraction, E>,
    ) -> Result<Option<devmap_extract::model::Extraction>>
    where
        E: std::fmt::Display,
    {
        let what = format!("content {:#018x}", key.content_hash);
        // The guard ends with this block. `parse` must not run while it is
        // held: the incremental extraction pass reloads every cached file on
        // rayon, and decoding under the mutex makes that pass serial.
        let payload = {
            let conn = lock_conn(&self.conn)?;
            let payload: Option<crate::payload_codec::StoredDocument> = conn
                .query_row(
                    "SELECT payload_json FROM extraction_cache
                     WHERE content_hash = ?1 AND language = ?2
                       AND grammar_version = ?3 AND analyzer_version = ?4",
                    params![
                        key.content_hash as i64,
                        key.language,
                        key.grammar_version,
                        key.analyzer_version
                    ],
                    |row| crate::payload_codec::StoredDocument::from_value(row.get_ref(0)?, &what),
                )
                .optional()?;

            // Fall back to a retained generation's copy (SC8).
            //
            // `generation_files` holds a byte-identical payload for the same
            // content, so keeping both was storing every extraction twice — 198 MiB
            // of a 525 MiB database on one corpus. The fallback matches on the FULL
            // cache identity, including grammar and analyzer version, so it cannot
            // serve a payload produced by older extraction semantics; rows written
            // before schema v8 carry NULL there and are therefore never eligible.
            // Absence of a recorded identity is not proof of a matching one.
            //
            // One identity can name several payloads since v28 (another output
            // for the same version strings is another payload), so the newest
            // generation's is the one served, and a failed parse is never
            // served: the cache does not admit one (`cache_admits`), and a
            // generation built under a wall-clock refusal would otherwise
            // hand it back as a hit for bytes that parse. Legacy `NotApplicable`
            // rows (prose/data) are still admitted so existing stores hit cache
            // immediately.
            match payload {
                Some(found) => Some(("extraction_cache", found)),
                None => Self::query_generation_files_fallback(&conn, path, key, &what)?
                    .map(|json| ("generation_files", json)),
            }
        };
        // S-5: a stored payload that will not parse is a store fault, not a
        // cache miss. `.ok()` here re-extracted the file on every build for
        // ever and threw away the only evidence that a row was corrupt — the
        // one JSON read in this file that stayed quiet while every other names
        // what it could not read.
        // A frame is decompressed here, after the guard: the incremental pass
        // reloads every cached file on rayon, and decompression must not make
        // it serial any more than parsing may.
        let Some((table, document)) = payload else {
            return Ok(None);
        };
        let parsed = Self::decode_cached_payload(table, document, key, &mut parse)?;
        if table == "extraction_cache" {
            if let Some(expected_path) = path {
                if parsed.file_path != expected_path {
                    // `extraction_cache` is keyed without `file_path`, so a
                    // byte-identical twin may occupy that slot. Fall back to
                    // the path-filtered `generation_files` lookup instead of
                    // returning a miss.
                    let fallback = {
                        let conn = lock_conn(&self.conn)?;
                        Self::query_generation_files_fallback(
                            &conn,
                            Some(expected_path),
                            key,
                            &what,
                        )?
                    };
                    return fallback
                        .map(|doc| {
                            Self::decode_cached_payload("generation_files", doc, key, &mut parse)
                        })
                        .transpose();
                }
            }
        }
        Ok(Some(parsed))
    }

    #[cfg(feature = "parse")]
    pub fn admit_cached_extraction(
        &self,
        key: &devmap_extract::cache::CacheKey,
        ext: &devmap_extract::model::Extraction,
    ) -> Result<()> {
        if !devmap_extract::cache::cache_admits(&ext.parse_outcome) {
            return self.record_extraction_retry(key, "ParseOutcome::Failed");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let mut cached = ext.for_durable_store();
        // Source text is already identified by the content hash and remains on
        // disk; duplicating it in both cache and generation rows bloats the DB.
        cached.source_code = None;
        let payload = serde_json::to_string(&cached)
            .map_err(|err| refusal(format!("cache serialize failed: {err}")))?;
        let conn = lock_conn(&self.conn)?;
        conn.execute(
            "INSERT INTO extraction_cache (content_hash, language, grammar_version, analyzer_version, payload_json, accessed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(content_hash, language, grammar_version, analyzer_version)
             DO UPDATE SET payload_json = excluded.payload_json, accessed_at = excluded.accessed_at",
            params![
                key.content_hash as i64,
                key.language,
                key.grammar_version,
                key.analyzer_version,
                payload,
                now
            ],
        )?;
        Ok(())
    }

    #[cfg(feature = "parse")]
    pub fn record_extraction_retry(
        &self,
        key: &devmap_extract::cache::CacheKey,
        reason: &str,
    ) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let conn = lock_conn(&self.conn)?;
        conn.execute(
            "INSERT INTO extraction_retry (content_hash, language, attempts, last_reason, updated_at)
             VALUES (?1, ?2, 1, ?3, ?4)
             ON CONFLICT(content_hash) DO UPDATE SET
               attempts = attempts + 1,
               last_reason = excluded.last_reason,
               updated_at = excluded.updated_at",
            params![key.content_hash as i64, key.language, reason, now],
        )?;
        Ok(())
    }

    pub fn extraction_retry_count(&self, content_hash: u64) -> Result<u32> {
        let conn = lock_conn(&self.conn)?;
        conn.query_row(
            "SELECT attempts FROM extraction_retry WHERE content_hash = ?1",
            params![content_hash as i64],
            |row| row.get(0),
        )
        .optional()
        .map(|opt| opt.unwrap_or(0))
    }
}

/// `serde_json::from_str` as a function item is not higher-ranked, so the
/// production call cannot pass it directly. This wrapper is.
#[cfg(feature = "parse")]
fn parse_stored_extraction(json: &str) -> serde_json::Result<devmap_extract::model::Extraction> {
    serde_json::from_str(json)
}

#[cfg(all(test, feature = "parse"))]
mod cached_read_tests {
    use super::super::lock_conn;
    use super::*;
    use devmap_extract::cache::CacheKey;
    use devmap_extract::extract_file;
    use rusqlite::params;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::{Duration, Instant};

    fn admit(store: &Store, path: &str, source: &str) -> CacheKey {
        let extraction = extract_file(path, source);
        let key = CacheKey::for_extraction(&extraction);
        store
            .admit_cached_extraction(&key, &extraction)
            .expect("admit");
        key
    }

    #[test]
    fn two_cached_reads_parse_at_the_same_time() {
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let keys = [
            admit(&store, "a.py", "def a():\n    return 1\n"),
            admit(&store, "b.py", "def b():\n    return 2\n"),
        ];
        let entered = Arc::new(AtomicUsize::new(0));
        let mut joins = Vec::new();
        for key in keys {
            let store = Arc::clone(&store);
            let entered = Arc::clone(&entered);
            joins.push(thread::spawn(move || {
                store.try_get_cached_extraction_with(&key, |json| {
                    // Probe only once every parser has entered. A sibling can
                    // still be inside its SELECT before that, and the probe
                    // itself must not be held or it blocks the others.
                    let ordinal = entered.fetch_add(1, Ordering::SeqCst) + 1;
                    let start = Instant::now();
                    while entered.load(Ordering::SeqCst) < 2
                        && start.elapsed() < Duration::from_secs(2)
                    {
                        thread::yield_now();
                    }
                    assert!(
                        entered.load(Ordering::SeqCst) >= 2,
                        "the other cached read never entered the parser"
                    );
                    if ordinal == 2 {
                        assert!(
                            store.conn.try_lock().is_ok(),
                            "connection guard is held across JSON parse"
                        );
                    }
                    serde_json::from_str(json)
                })
            }));
        }
        let mut paths = Vec::new();
        for join in joins {
            let parsed = join.join().expect("parser thread");
            let extraction = parsed.expect("cached read").expect("a stored row");
            paths.push(extraction.file_path);
        }
        paths.sort();
        assert_eq!(paths, ["a.py".to_string(), "b.py".to_string()]);
    }

    #[test]
    fn a_cache_miss_does_not_parse() {
        let store = Store::open_in_memory().expect("store");
        let key = CacheKey::for_source("python", "def untouched():\n    return 0\n");
        let parsed = store.try_get_cached_extraction_with(
            &key,
            |_json| -> std::result::Result<devmap_extract::model::Extraction, String> {
                panic!("a miss has no payload to parse");
            },
        );
        assert!(parsed.expect("miss is not a fault").is_none());
    }

    #[test]
    fn an_unparseable_cached_payload_is_a_refusal_naming_the_table() {
        let store = Store::open_in_memory().expect("store");
        let key = admit(&store, "c.py", "def c():\n    return 3\n");
        {
            let conn = lock_conn(&store.conn).expect("connection");
            conn.execute(
                "UPDATE extraction_cache SET payload_json = '{'
                  WHERE content_hash = ?1",
                params![key.content_hash as i64],
            )
            .expect("corrupt the stored payload");
        }
        let error = store
            .try_get_cached_extraction(&key)
            .expect_err("corrupt JSON is a store fault");
        let text = error.to_string();
        assert!(
            text.contains("stored extraction payload in extraction_cache"),
            "{text}"
        );
        assert!(text.contains("is invalid:"), "{text}");
        assert!(!text.contains("cache miss"), "{text}");
        assert!(
            text.contains("EOF while parsing"),
            "the serde error must stay in the refusal: {text}"
        );
        assert!(
            !text.contains("{"),
            "the refusal must name the fault, not quote the payload: {text}"
        );
    }

    #[test]
    fn a_different_analyzer_is_still_a_miss_and_is_not_parsed() {
        let store = Store::open_in_memory().expect("store");
        let key = admit(&store, "e.py", "def e():\n    return 5\n");
        let stale = CacheKey {
            analyzer_version: format!("{}-stale", key.analyzer_version),
            ..key
        };
        let parsed = store.try_get_cached_extraction_with(
            &stale,
            |_json| -> std::result::Result<devmap_extract::model::Extraction, String> {
                panic!("a stale analyzer must not parse");
            },
        );
        assert!(parsed.expect("stale identity is a miss").is_none());
    }

    #[test]
    fn the_parser_receives_the_stored_bytes() {
        let store = Store::open_in_memory().expect("store");
        let key = admit(&store, "f.py", "def f():\n    return 6\n");
        let stored: String = {
            let conn = lock_conn(&store.conn).expect("connection");
            conn.query_row(
                "SELECT payload_json FROM extraction_cache WHERE content_hash = ?1",
                params![key.content_hash as i64],
                |row| row.get(0),
            )
            .expect("stored payload")
        };
        let found = store
            .try_get_cached_extraction_with(&key, |json| {
                assert_eq!(json, stored, "parse must see the stored bytes");
                serde_json::from_str(json)
            })
            .expect("read")
            .expect("row");
        assert_eq!(found.file_path, "f.py");
    }

    #[test]
    fn an_unparseable_generation_payload_names_generation_files() {
        let store = Store::open_in_memory().expect("store");
        let source = "def helper():\n    return 1\n";
        let extraction = extract_file("src/helper.py", source);
        let key = CacheKey::for_source(&extraction.language, source);
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(std::slice::from_ref(&extraction));
        let resolution = resolver
            .resolve_all(std::slice::from_ref(&extraction))
            .expect("resolve");
        let analysis = devmap_analyze::analyze(std::slice::from_ref(&extraction), &resolution);
        store
            .save_generation(std::slice::from_ref(&extraction), &resolution, &analysis)
            .expect("generation");
        {
            let conn = lock_conn(&store.conn).expect("connection");
            conn.execute("UPDATE file_payloads SET extraction_json = '{'", [])
                .expect("corrupt the generation payload");
        }
        let text = store
            .try_get_cached_extraction(&key)
            .expect_err("corrupt generation JSON is a store fault")
            .to_string();
        assert!(
            text.contains("stored extraction payload in generation_files"),
            "{text}"
        );
        assert!(text.contains("is invalid:"), "{text}");
        assert!(text.contains("EOF while parsing"), "{text}");
    }

    #[test]
    fn a_generation_fallback_parses_without_the_connection_guard() {
        let store = Store::open_in_memory().expect("store");
        let source = "def helper():\n    return 1\n";
        let extraction = extract_file("src/helper.py", source);
        let key = CacheKey::for_source(&extraction.language, source);
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(std::slice::from_ref(&extraction));
        let resolution = resolver
            .resolve_all(std::slice::from_ref(&extraction))
            .expect("resolve");
        let analysis = devmap_analyze::analyze(std::slice::from_ref(&extraction), &resolution);
        store
            .save_generation(std::slice::from_ref(&extraction), &resolution, &analysis)
            .expect("generation");
        {
            let conn = lock_conn(&store.conn).expect("connection");
            let cached: i64 = conn
                .query_row("SELECT COUNT(*) FROM extraction_cache", [], |row| {
                    row.get(0)
                })
                .expect("count");
            assert_eq!(cached, 0, "the hit must come from generation_files");
        }
        let found = store
            .try_get_cached_extraction_with(&key, |json| {
                assert!(
                    store.conn.try_lock().is_ok(),
                    "generation fallback holds the connection guard across parse"
                );
                serde_json::from_str(json)
            })
            .expect("fallback read")
            .expect("generation row");
        assert_eq!(found.file_path, "src/helper.py");
    }

    #[test]
    fn a_parser_panic_does_not_poison_the_store() {
        let store = Store::open_in_memory().expect("store");
        let key = admit(&store, "d.py", "def d():\n    return 4\n");
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = store.try_get_cached_extraction_with(
                &key,
                |_json| -> std::result::Result<devmap_extract::model::Extraction, String> {
                    panic!("parser blew up");
                },
            );
        }));
        assert!(panicked.is_err(), "the parser panic must surface");
        let read = store
            .try_get_cached_extraction(&key)
            .expect("the store mutex must still lock after a parser panic");
        assert_eq!(read.expect("row").file_path, "d.py");
    }

    /// Same-thread re-entry deadlocks `std::sync::Mutex`. Bound the wait and
    /// exit the process on timeout: a blocked worker would otherwise keep the
    /// test binary alive after the assertion gave up.
    fn run_bounded<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let _ = tx.send(outcome);
        });
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(value)) => value,
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                eprintln!("cached-read stress deadlocked");
                std::process::exit(101);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                panic!("cached-read stress worker disappeared");
            }
        }
    }

    fn save_one(store: &Store, path: &str, source: &str) -> CacheKey {
        let extraction = extract_file(path, source);
        let key = CacheKey::for_source(&extraction.language, source);
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(std::slice::from_ref(&extraction));
        let resolution = resolver
            .resolve_all(std::slice::from_ref(&extraction))
            .expect("resolve");
        let analysis = devmap_analyze::analyze(std::slice::from_ref(&extraction), &resolution);
        store
            .save_generation(std::slice::from_ref(&extraction), &resolution, &analysis)
            .expect("generation");
        key
    }

    #[test]
    fn eight_cached_reads_parse_at_the_same_time() {
        const N: usize = 8;
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let keys: Vec<_> = (0..N)
            .map(|index| {
                admit(
                    &store,
                    &format!("n{index}.py"),
                    &format!("def n{index}():\n    return {index}\n"),
                )
            })
            .collect();
        let entered = Arc::new(AtomicUsize::new(0));
        let mut joins = Vec::new();
        for key in keys {
            let store = Arc::clone(&store);
            let entered = Arc::clone(&entered);
            joins.push(thread::spawn(move || {
                store.try_get_cached_extraction_with(&key, |json| {
                    let ordinal = entered.fetch_add(1, Ordering::SeqCst) + 1;
                    let start = Instant::now();
                    while entered.load(Ordering::SeqCst) < N
                        && start.elapsed() < Duration::from_secs(5)
                    {
                        thread::yield_now();
                    }
                    assert!(
                        entered.load(Ordering::SeqCst) >= N,
                        "a cached read never entered the parser"
                    );
                    if ordinal == N {
                        assert!(
                            store.conn.try_lock().is_ok(),
                            "connection guard is held across JSON parse"
                        );
                    }
                    serde_json::from_str(json)
                })
            }));
        }
        let mut paths = Vec::new();
        for join in joins {
            let extraction = join
                .join()
                .expect("parser thread")
                .expect("cached read")
                .expect("a stored row");
            paths.push(extraction.file_path);
        }
        paths.sort();
        let expected: Vec<_> = (0..N).map(|index| format!("n{index}.py")).collect();
        assert_eq!(paths, expected);
    }

    #[test]
    fn the_parser_reenters_admits_and_prunes_without_deadlock() {
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let key = admit(&store, "outer.py", "def outer():\n    return 1\n");
        let store_for_read = Arc::clone(&store);
        let key_for_read = key.clone();
        let found = run_bounded(move || {
            store_for_read.try_get_cached_extraction_with(&key_for_read, |json| {
                let again = store_for_read
                    .try_get_cached_extraction(&key_for_read)
                    .expect("re-entering the same key must not deadlock");
                assert_eq!(again.expect("row").file_path, "outer.py");
                let extra = admit(
                    &store_for_read,
                    "during.py",
                    "def during():\n    return 2\n",
                );
                let admitted = store_for_read
                    .try_get_cached_extraction(&extra)
                    .expect("admit during parse");
                assert_eq!(admitted.expect("row").file_path, "during.py");
                store_for_read
                    .prune_extraction_cache()
                    .expect("prune during parse");
                serde_json::from_str::<devmap_extract::model::Extraction>(json)
            })
        });
        assert_eq!(found.expect("read").expect("row").file_path, "outer.py");
        let after = store
            .try_get_cached_extraction(&key)
            .expect("store still locks");
        assert!(
            after.is_none(),
            "prune committed while the snapshot was still parsing"
        );
    }

    #[test]
    fn a_writer_replaces_the_row_while_the_snapshot_parses() {
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let key = admit(&store, "snap.py", "def snap():\n    return 1\n");
        let entered = Arc::new(AtomicBool::new(false));
        let replaced = Arc::new(AtomicBool::new(false));
        let store_for_read = Arc::clone(&store);
        let entered_for_read = Arc::clone(&entered);
        let replaced_for_read = Arc::clone(&replaced);
        let key_for_read = key.clone();
        let reader = thread::spawn(move || {
            store_for_read.try_get_cached_extraction_with(&key_for_read, |json| {
                entered_for_read.store(true, Ordering::SeqCst);
                let start = Instant::now();
                while !replaced_for_read.load(Ordering::SeqCst)
                    && start.elapsed() < Duration::from_secs(2)
                {
                    thread::yield_now();
                }
                assert!(
                    replaced_for_read.load(Ordering::SeqCst),
                    "writer could not commit while the snapshot was parsing"
                );
                assert_ne!(json, "{", "parse must see the bytes copied at SELECT");
                serde_json::from_str::<devmap_extract::model::Extraction>(json)
            })
        });
        let start = Instant::now();
        while !entered.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(2) {
            thread::yield_now();
        }
        assert!(entered.load(Ordering::SeqCst), "parser never started");
        {
            let conn = lock_conn(&store.conn).expect("writer lock");
            conn.execute(
                "UPDATE extraction_cache SET payload_json = '{' WHERE content_hash = ?1",
                params![key.content_hash as i64],
            )
            .expect("replace the stored payload");
        }
        replaced.store(true, Ordering::SeqCst);
        let parsed = reader.join().expect("reader").expect("snapshot read");
        assert_eq!(parsed.expect("row").file_path, "snap.py");
        let text = store
            .try_get_cached_extraction(&key)
            .expect_err("the replaced row is a fault")
            .to_string();
        assert!(
            text.contains("stored extraction payload in extraction_cache"),
            "{text}"
        );
    }

    #[test]
    fn readers_never_observe_a_torn_payload() {
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let left = admit(&store, "left.py", "def left():\n    return 1\n");
        let right = admit(&store, "right.py", "def right():\n    return 2\n");
        let payload = |key: &CacheKey| -> String {
            let conn = lock_conn(&store.conn).expect("connection");
            conn.query_row(
                "SELECT payload_json FROM extraction_cache WHERE content_hash = ?1",
                params![key.content_hash as i64],
                |row| row.get(0),
            )
            .expect("payload")
        };
        let left_json = payload(&left);
        let right_json = payload(&right);
        let stop = Arc::new(AtomicBool::new(false));
        let faults = Arc::new(AtomicUsize::new(0));
        let mut readers = Vec::new();
        for _ in 0..8 {
            let store = Arc::clone(&store);
            let key = left.clone();
            let stop = Arc::clone(&stop);
            let faults = Arc::clone(&faults);
            readers.push(thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match store.try_get_cached_extraction(&key) {
                        Ok(Some(ext))
                            if ext.file_path == "left.py" || ext.file_path == "right.py" => {}
                        _ => {
                            faults.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            }));
        }
        let start = Instant::now();
        let mut flip = false;
        while start.elapsed() < Duration::from_millis(250) {
            flip.toggle();
            let json = if flip { &left_json } else { &right_json };
            let conn = lock_conn(&store.conn).expect("writer");
            conn.execute(
                "UPDATE extraction_cache SET payload_json = ?1 WHERE content_hash = ?2",
                params![json, left.content_hash as i64],
            )
            .expect("swap payload");
        }
        stop.store(true, Ordering::SeqCst);
        for reader in readers {
            reader.join().expect("reader");
        }
        assert_eq!(
            faults.load(Ordering::SeqCst),
            0,
            "a reader saw a torn payload"
        );
    }

    #[test]
    fn hostile_cached_payloads_are_refusals_that_name_the_table() {
        let store = Store::open_in_memory().expect("store");
        let key = admit(&store, "bad.py", "def bad():\n    return 1\n");
        let mut deep = "[".repeat(200);
        deep.push_str(&"]".repeat(200));
        let mut huge = String::from("{");
        huge.extend(std::iter::repeat_n(' ', 256 * 1024));
        let samples = [
            "",
            "{",
            "null",
            "[]",
            "0",
            "\"nope\"",
            "   ",
            "{}",
            "{\"file_path\":",
            deep.as_str(),
            huge.as_str(),
        ];
        for sample in samples {
            {
                let conn = lock_conn(&store.conn).expect("connection");
                conn.execute(
                    "UPDATE extraction_cache SET payload_json = ?1 WHERE content_hash = ?2",
                    params![sample, key.content_hash as i64],
                )
                .expect("plant a hostile payload");
            }
            let text = store
                .try_get_cached_extraction(&key)
                .expect_err("hostile JSON is a store fault")
                .to_string();
            assert!(
                text.contains("stored extraction payload in extraction_cache"),
                "{sample:?} -> {text}"
            );
            assert!(text.contains("is invalid:"), "{sample:?} -> {text}");
            assert!(!text.contains("cache miss"), "{sample:?} -> {text}");
            let detail = text.split("is invalid:").nth(1).unwrap_or("");
            assert!(
                !detail.trim().is_empty(),
                "{sample:?} dropped the parser error"
            );
        }
    }

    #[test]
    fn a_corrupt_cache_row_does_not_fall_through_to_a_valid_generation() {
        let store = Store::open_in_memory().expect("store");
        let source = "def both():\n    return 1\n";
        let key = save_one(&store, "both.py", source);
        let admitted = admit(&store, "both.py", source);
        assert_eq!(
            admitted.content_hash, key.content_hash,
            "the cache row and the generation row must share an identity"
        );
        {
            let conn = lock_conn(&store.conn).expect("connection");
            let generations: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM generation_files
                     WHERE content_hash = ?1 AND language = ?2
                       AND grammar_version = ?3 AND analyzer_version = ?4",
                    params![
                        key.content_hash as i64,
                        key.language,
                        key.grammar_version,
                        key.analyzer_version
                    ],
                    |row| row.get(0),
                )
                .expect("generation count");
            assert!(generations >= 1, "the fall-through row has to exist");
            conn.execute(
                "UPDATE extraction_cache SET payload_json = '{' WHERE content_hash = ?1",
                params![key.content_hash as i64],
            )
            .expect("corrupt only the cache row");
        }
        let text = store
            .try_get_cached_extraction(&key)
            .expect_err("the cache row wins, and it is a fault")
            .to_string();
        assert!(
            text.contains("stored extraction payload in extraction_cache"),
            "{text}"
        );
        assert!(!text.contains("generation_files"), "{text}");
    }

    #[test]
    fn a_null_generation_identity_is_a_miss_and_is_not_parsed() {
        let store = Store::open_in_memory().expect("store");
        let key = save_one(&store, "old.py", "def old():\n    return 1\n");
        {
            let conn = lock_conn(&store.conn).expect("connection");
            conn.execute(
                "UPDATE file_payloads SET grammar_version = NULL, analyzer_version = NULL",
                [],
            )
            .expect("clear the stored identity");
        }
        let parsed = store.try_get_cached_extraction_with(
            &key,
            |_json| -> std::result::Result<devmap_extract::model::Extraction, String> {
                panic!("a NULL generation identity must not parse");
            },
        );
        assert!(parsed.expect("NULL identity is a miss").is_none());
    }

    #[test]
    fn a_high_bit_content_hash_round_trips_and_does_not_alias() {
        let store = Store::open_in_memory().expect("store");
        let low = admit(&store, "low.py", "def low():\n    return 1\n");
        let high_payload = {
            let donor = admit(&store, "high.py", "def high():\n    return 2\n");
            let conn = lock_conn(&store.conn).expect("connection");
            let payload: String = conn
                .query_row(
                    "SELECT payload_json FROM extraction_cache WHERE content_hash = ?1",
                    params![donor.content_hash as i64],
                    |row| row.get(0),
                )
                .expect("donor payload");
            payload
        };
        for hash in [1u64 << 63, u64::MAX] {
            let key = CacheKey {
                content_hash: hash,
                ..low.clone()
            };
            {
                let conn = lock_conn(&store.conn).expect("connection");
                conn.execute(
                    "INSERT INTO extraction_cache
                        (content_hash, language, grammar_version, analyzer_version, payload_json, accessed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 0)",
                    params![
                        key.content_hash as i64,
                        key.language,
                        key.grammar_version,
                        key.analyzer_version,
                        high_payload
                    ],
                )
                .expect("insert a high-bit identity");
            }
            let found = store
                .try_get_cached_extraction(&key)
                .expect("high-bit read")
                .expect("high-bit row");
            assert_eq!(found.file_path, "high.py");
        }
        let still_low = store
            .try_get_cached_extraction(&low)
            .expect("low read")
            .expect("low row");
        assert_eq!(still_low.file_path, "low.py");
    }

    #[test]
    fn a_language_with_sql_metacharacters_matches_only_itself() {
        let store = Store::open_in_memory().expect("store");
        let key = admit(&store, "q.py", "def q():\n    return 1\n");
        let hostile = "python' OR language <> 'python";
        {
            let conn = lock_conn(&store.conn).expect("connection");
            conn.execute(
                "UPDATE extraction_cache SET language = ?1 WHERE content_hash = ?2",
                params![hostile, key.content_hash as i64],
            )
            .expect("rename the language");
        }
        let exact = CacheKey {
            language: hostile.to_string(),
            ..key.clone()
        };
        let found = store
            .try_get_cached_extraction(&exact)
            .expect("exact language")
            .expect("row");
        assert_eq!(found.file_path, "q.py");
        let python = CacheKey {
            language: "python".to_string(),
            ..key
        };
        let parsed = store.try_get_cached_extraction_with(
            &python,
            |_json| -> std::result::Result<devmap_extract::model::Extraction, String> {
                panic!("a different language must not parse");
            },
        );
        assert!(parsed.expect("other language is a miss").is_none());
    }

    #[test]
    fn a_poisoned_store_mutex_is_still_a_refusal() {
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let key = admit(&store, "poison.py", "def poison():\n    return 1\n");
        let doomed = Arc::clone(&store);
        let joined = thread::spawn(move || {
            let _guard = lock_conn(&doomed.conn).expect("lock");
            panic!("poison the store");
        })
        .join();
        assert!(joined.is_err(), "the poisoning thread must panic");
        for _ in 0..2 {
            let text = store
                .try_get_cached_extraction(&key)
                .expect_err("poison refuses")
                .to_string();
            assert!(
                text.contains("store mutex poisoned — refusing to continue (fail-closed)"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_cache_hit_and_a_generation_fallback_parse_together() {
        let store = Arc::new(Store::open_in_memory().expect("store"));
        let cached = admit(&store, "hit.py", "def hit():\n    return 1\n");
        let generated = save_one(&store, "miss.py", "def miss():\n    return 2\n");
        let entered = Arc::new(AtomicUsize::new(0));
        let mut joins = Vec::new();
        for key in [cached, generated] {
            let store = Arc::clone(&store);
            let entered = Arc::clone(&entered);
            joins.push(thread::spawn(move || {
                store.try_get_cached_extraction_with(&key, |json| {
                    let ordinal = entered.fetch_add(1, Ordering::SeqCst) + 1;
                    let start = Instant::now();
                    while entered.load(Ordering::SeqCst) < 2
                        && start.elapsed() < Duration::from_secs(2)
                    {
                        thread::yield_now();
                    }
                    assert!(entered.load(Ordering::SeqCst) >= 2);
                    if ordinal == 2 {
                        assert!(
                            store.conn.try_lock().is_ok(),
                            "connection guard is held across JSON parse"
                        );
                    }
                    serde_json::from_str(json)
                })
            }));
        }
        let mut paths = Vec::new();
        for join in joins {
            paths.push(
                join.join()
                    .expect("parser thread")
                    .expect("read")
                    .expect("row")
                    .file_path,
            );
        }
        paths.sort();
        assert_eq!(paths, ["hit.py".to_string(), "miss.py".to_string()]);
    }

    #[test]
    fn moving_a_large_payload_out_is_the_select_allocation() {
        let mut source = String::new();
        for index in 0..400 {
            source.push_str(&format!("def f{index}(x):\n    return x + {index}\n"));
        }
        let store = Store::open_in_memory().expect("store");
        let key = admit(&store, "big.py", &source);
        let mut copy_ns = Vec::new();
        let mut parse_ns = Vec::new();
        let mut payload_bytes = 0usize;
        for _ in 0..5 {
            let started = Instant::now();
            let copied: String = {
                let conn = lock_conn(&store.conn).expect("connection");
                conn.query_row(
                    "SELECT payload_json FROM extraction_cache
                     WHERE content_hash = ?1 AND language = ?2
                       AND grammar_version = ?3 AND analyzer_version = ?4",
                    params![
                        key.content_hash as i64,
                        key.language,
                        key.grammar_version,
                        key.analyzer_version
                    ],
                    |row| row.get(0),
                )
                .expect("payload")
            };
            copy_ns.push(started.elapsed().as_nanos());
            payload_bytes = copied.len();
            let started = Instant::now();
            let parsed: devmap_extract::model::Extraction =
                serde_json::from_str(&copied).expect("parse");
            parse_ns.push(started.elapsed().as_nanos());
            assert_eq!(parsed.file_path, "big.py");
            assert!(copied.len() > 10_000, "payload was {} bytes", copied.len());
        }
        copy_ns.sort_unstable();
        parse_ns.sort_unstable();
        eprintln!(
            "large-payload bytes={} copy_ns_min={} parse_ns_min={}",
            payload_bytes, copy_ns[0], parse_ns[0]
        );
        let via = store
            .try_get_cached_extraction(&key)
            .expect("cached read")
            .expect("row");
        assert_eq!(via.file_path, "big.py");
    }

    fn save_batch(store: &Store, extractions: &[devmap_extract::model::Extraction]) {
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(extractions);
        let resolution = resolver.resolve_all(extractions).expect("resolve");
        let analysis = devmap_analyze::analyze(extractions, &resolution);
        store
            .save_generation(extractions, &resolution, &analysis)
            .expect("save generation");
    }

    #[test]
    fn try_get_cached_extraction_for_path_resolves_twins_and_falls_back_from_extraction_cache() {
        let store = Store::open_in_memory().expect("store");
        let source = "def identical():\n    return 7\n";
        let twin_a = extract_file("src/twin_a.py", source);
        let twin_b = extract_file("src/twin_b.py", source);
        let key = CacheKey::for_source(&twin_a.language, source);

        save_batch(&store, &[twin_a.clone(), twin_b.clone()]);

        let hit_a = store
            .try_get_cached_extraction_for_path("src/twin_a.py", &key)
            .expect("read twin_a")
            .expect("twin_a hit");
        assert_eq!(hit_a.file_path, "src/twin_a.py");

        let hit_b = store
            .try_get_cached_extraction_for_path("src/twin_b.py", &key)
            .expect("read twin_b")
            .expect("twin_b hit");
        assert_eq!(hit_b.file_path, "src/twin_b.py");

        assert!(
            store
                .try_get_cached_extraction_for_path("src/missing.py", &key)
                .expect("read missing")
                .is_none(),
            "unknown path with identical bytes must miss"
        );

        // Now populate `extraction_cache` with `twin_a`. Looking up `twin_b`
        // sees `twin_a` in `extraction_cache` and must fall back to the
        // path-filtered `generation_files` query instead of returning a miss.
        store
            .admit_cached_extraction(&key, &twin_a)
            .expect("admit twin_a");

        let hit_b_after_cache = store
            .try_get_cached_extraction_for_path("src/twin_b.py", &key)
            .expect("read twin_b after cache admit")
            .expect("twin_b must fall back to generation_files");
        assert_eq!(hit_b_after_cache.file_path, "src/twin_b.py");

        assert!(
            store
                .try_get_cached_extraction_for_path("src/missing.py", &key)
                .expect("read missing after cache admit")
                .is_none(),
            "unknown path must still miss after extraction_cache mismatch"
        );
    }

    #[test]
    fn generation_files_fallback_admits_legacy_not_applicable_failed_but_rejects_unavailable() {
        let store = Store::open_in_memory().expect("store");
        let prose = extract_file("docs/notes.md", "# Notes\n");
        let broken = extract_file("notebooks/broken.ipynb", "not json");
        let prose_key = CacheKey::for_extraction(&prose);
        let broken_key = CacheKey::for_extraction(&broken);

        save_batch(&store, &[prose, broken]);

        // Simulate a legacy store written before prose emitted `ParseOutcome::Skipped`:
        // `parse_outcome_json` is `{"Failed":...}` while `engine_json` is `{"NotApplicable":...}`.
        {
            let conn = lock_conn(&store.conn).expect("conn");
            let updated = conn
                .execute(
                    "UPDATE file_payloads
                     SET parse_outcome_json = '{\"Failed\":{\"reason\":\"legacy prose\"}}'
                     WHERE engine_json LIKE '{\"NotApplicable\":%'",
                    [],
                )
                .expect("rewrite prose outcome to legacy Failed");
            assert_eq!(updated, 1);
        }

        let prose_hit = store
            .try_get_cached_extraction_for_path("docs/notes.md", &prose_key)
            .expect("read legacy prose")
            .expect("legacy NotApplicable row must hit cache");
        assert_eq!(prose_hit.file_path, "docs/notes.md");

        assert!(
            store
                .try_get_cached_extraction_for_path("notebooks/broken.ipynb", &broken_key)
                .expect("read broken notebook")
                .is_none(),
            "genuine Unavailable+Failed parse must still miss cache"
        );
    }
}
