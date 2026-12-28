//! Taking out of a store what an earlier extractor put into it.
//!
//! An extraction rule that withholds more only reaches what is extracted after
//! it. The generations kept from before hold the text as it was, the shared
//! dictionaries hold it for as long as nobody sweeps them, the full-text
//! indexes can hold its words whatever is merged (see `full_text.rs`), and the file holds
//! its bytes in every page that was freed and not used again. So a store
//! written across such a change is cleaned once: everything but the latest
//! generation goes, the dictionaries are swept, the indexes made anew, and the
//! file is rewritten without its free space.
//!
//! Whether that has happened is a property of the file, not of the run that
//! noticed the change: a copy made for a new worktree and an unpacked archive
//! bring their past with them. It is kept in SQLite's `application_id`, which
//! this store used for nothing and every reader ignores, so it needs no schema
//! number of its own.

use super::{lock_conn, refusal, Store};
use rusqlite::{Connection, Result};
use std::path::Path;

/// The first extraction number that stores no text a later rule withholds.
/// Raise it together with `EXTRACTION_SCHEMA_VERSION` when a rule withholds
/// more than the one before.
///
/// The rules are those of 157. 158 was first given to a line of work without
/// them, so a payload that names it may hold what they withhold.
const CLEAN_SINCE_EXTRACTION: i32 = 159;

/// What a clean store is marked with: the number above, and in the last two
/// digits which clean-up it went through. Raise those when the clean-up itself
/// takes out more, so that a store that went through an earlier one is cleaned
/// again. The first one marked a store with the bare number.
const CLEAN_MARK: i32 = CLEAN_SINCE_EXTRACTION * 100 + 1;

/// What a build exports into the state directory.
const EXPORTS_OF_A_BUILD: [&str; 3] = [
    devmap_extract::paths::REPO_MAP_RELPATH,
    devmap_extract::paths::CODE_GRAPH_RELPATH,
    devmap_extract::paths::CODE_GRAPH_COMPACT_RELPATH,
];

/// What a command of its own exports into the state directory, by default.
pub const EXPORTS_ON_REQUEST: [&str; 3] = ["map.html", "graph.html", "graph.graphml"];

impl Store {
    const BEING_READ: &str = "another process is reading the store";

    /// Stamp a new store, unless files that were exported from an earlier one
    /// lie beside it: its first build then goes through the clean-up, which
    /// renews them.
    pub(super) fn stamp_new(conn: &Connection) -> Result<()> {
        let left_over = conn
            .path()
            .and_then(|path| Self::state_dir_of(Path::new(path)))
            .is_some_and(|state| {
                EXPORTS_OF_A_BUILD
                    .iter()
                    .chain(&EXPORTS_ON_REQUEST)
                    .any(|name| state.join(name).symlink_metadata().is_ok())
            });
        if left_over {
            return Ok(());
        }
        Self::stamp_clean(conn)
    }

    /// The state directory that `store` is the store of. A copy that is staged
    /// beside it, and a store at a path of its own, have none.
    fn state_dir_of(store: &Path) -> Option<&Path> {
        store
            .ends_with(Path::new("codeintel").join(crate::STORE_FILE_NAME))
            .then(|| store.parent().and_then(Path::parent))
            .flatten()
    }

    /// Stamp a store as holding nothing written before
    /// [`CLEAN_SINCE_EXTRACTION`].
    fn stamp_clean(conn: &Connection) -> Result<()> {
        conn.pragma_update(None, "application_id", CLEAN_MARK)
    }

    fn is_stamped_clean(conn: &Connection) -> Result<bool> {
        let stamp: i32 = conn.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        Ok(stamp >= CLEAN_MARK)
    }

    /// Whether this store may still hold text that an earlier extractor stored
    /// and the current one withholds.
    ///
    /// The stamp alone would vouch for a store that an earlier version wrote to
    /// after it was cleaned, so the payloads are asked too.
    pub fn may_hold_older_text(&self) -> Result<bool> {
        let conn = lock_conn(&self.conn)?;
        Ok(!Self::is_stamped_clean(&conn)?
            || Self::holds_payloads_of_an_older_extractor(&conn, false)?)
    }

    /// Withdraw the stamp of a store that holds a payload of an earlier
    /// extractor. Asked before anything is deleted from it: once those rows are
    /// gone, only the stamp can say that their bytes may still be in the file.
    pub(super) fn withdraw_a_stamp_that_is_wrong(conn: &Connection) -> Result<()> {
        if Self::is_stamped_clean(conn)? && Self::holds_payloads_of_an_older_extractor(conn, false)?
        {
            conn.pragma_update(None, "application_id", 0)?;
        }
        Ok(())
    }

    /// Why a build could not take out older text now, as far as reading tells:
    /// the latest generation is older text itself, or there is no room for the
    /// rewrite. `None` when the next build can.
    pub fn older_text_waits_for(&self) -> Result<Option<String>> {
        let conn = lock_conn(&self.conn)?;
        if Self::holds_payloads_of_an_older_extractor(&conn, true)? {
            return Ok(Some(
                "the latest index was made by an earlier extractor".to_string(),
            ));
        }
        let size: i64 = conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
            [],
            |row| row.get(0),
        )?;
        let size = size.unsigned_abs();
        let store = self.db_path.as_deref().and_then(Path::parent);
        let copy = crate::disk_space::sqlite_temp_dir();
        for (what, dir, need) in [
            ("the store", store, crate::disk_space::rewrite_needs(size)),
            (
                "temporary files",
                Some(copy.as_path()),
                crate::disk_space::upgrade_needs(size),
            ),
        ] {
            let free = dir.and_then(crate::disk_space::free_bytes);
            if let Some(free) = free.filter(|free| *free < need) {
                return Ok(Some(format!(
                    "rewriting the store asks for {} MiB of free space on the disk of {what}; \
                     {} MiB are free",
                    need.div_ceil(1 << 20),
                    free >> 20
                )));
            }
        }
        Ok(None)
    }

    /// Take out what earlier extractors stored, or say why that has to wait.
    ///
    /// The caller holds the writer lock. The store is stamped clean after the
    /// last step, and loses a stamp it had before the first, so a run that
    /// stops partway is repeated by the next build.
    pub fn take_out_older_text(&self) -> Result<Option<String>> {
        self.take_out_older_text_after(&mut || Ok(()))
    }

    /// [`Self::take_out_older_text`] for a store that files were exported from.
    ///
    /// They repeat what its rows said. `renew_exports` writes them again before
    /// anything is deleted, because nobody looks for them once the store is
    /// stamped; the reason it gives for failing is why the clean-up waits.
    pub fn take_out_older_text_after(
        &self,
        renew_exports: &mut dyn FnMut() -> std::result::Result<(), String>,
    ) -> Result<Option<String>> {
        {
            let conn = lock_conn(&self.conn)?;
            Self::withdraw_a_stamp_that_is_wrong(&conn)?;
        }
        if let Some(why) = self.older_text_waits_for()? {
            return Ok(Some(why));
        }
        // Asked before the rewrite too, which would be for nothing.
        if !self.log_is_empty()? {
            return Ok(Some(Self::BEING_READ.to_string()));
        }
        if let Err(why) = renew_exports() {
            return Ok(Some(why));
        }
        // First, so that a directory that cannot be removed does not have the
        // store rewritten by every build for nothing.
        if let Some(path) = &self.db_path {
            Self::remove_resolver_caches(path).map_err(|error| {
                refusal(format!("a resolver cache could not be removed: {error}"))
            })?;
        }
        self.prune_generations(1, &[], true)?;
        {
            let mut conn = lock_conn(&self.conn)?;
            let tx = conn.transaction()?;
            crate::strip::empty_what_outlives_its_generation(&tx)?;
            // The last change before the rewrite, and made whether or not the
            // prune found something to delete.
            crate::full_text::rebuild(&tx)?;
            tx.commit()?;
        }
        interruption::point("the rows are gone")?;
        self.rewrite_file()?;
        interruption::point("the file is rewritten")?;
        // Until the log is folded in, the file on disk is still the old one.
        if !self.log_is_empty()? {
            return Ok(Some(Self::BEING_READ.to_string()));
        }
        interruption::point("the log is empty")?;
        #[cfg(feature = "parse")]
        if let Some(dir) = self.db_path.as_deref().and_then(Path::parent) {
            super::sweep_orphaned_build_temps(dir);
        }
        let conn = lock_conn(&self.conn)?;
        for index in crate::full_text::INDEXES {
            if !crate::full_text::words_of_deleted_rows(&conn, index)?.is_empty() {
                return Ok(Some(format!("`{index}` still holds words of deleted rows")));
            }
        }
        Self::stamp_clean(&conn)?;
        Ok(None)
    }

    fn log_is_empty(&self) -> Result<bool> {
        let conn = lock_conn(&self.conn)?;
        Ok(Self::truncate_wal(&conn, Self::CHECKPOINT_BUSY_TIMEOUT)?.0 == 0)
    }

    /// `VACUUM`, with SQLite's copy of the store in a temporary file. Every
    /// connection keeps such things in memory otherwise, and this one is as
    /// large as the store.
    fn rewrite_file(&self) -> Result<()> {
        let conn = lock_conn(&self.conn)?;
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        conn.pragma_update(None, "temp_store", "FILE")?;
        let rewritten = conn.execute_batch("VACUUM");
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        rewritten
    }

    /// The directories beside the store in which a resolver keeps what it read
    /// of each file. The next build that wants one makes it again.
    fn remove_resolver_caches(store: &Path) -> std::io::Result<()> {
        let Some(state) = Self::state_dir_of(store) else {
            return Ok(());
        };
        for entry in std::fs::read_dir(state)? {
            let entry = entry?;
            let name = entry.file_name();
            let is_cache = ["resolution-reuse-", "resolution-delta-", "lsp-reuse-"]
                .iter()
                .any(|kind| name.to_string_lossy().starts_with(kind));
            if is_cache && entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    /// Whether the latest generation came from an archive without literals, so
    /// that nothing can be resolved from its documents without loss.
    pub fn latest_generation_was_stripped(&self) -> Result<bool> {
        lock_conn(&self.conn)?.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM file_rows r JOIN file_payloads p ON p.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL
                    AND substr(p.analyzer_version, -length(?1)) = ?1)",
            [crate::strip::STRIPPED],
            |row| row.get(0),
        )
    }

    /// Whether a stored file, or with `latest_only` one of the latest
    /// generation, was extracted before [`CLEAN_SINCE_EXTRACTION`]. An identity
    /// that names no number is older.
    fn holds_payloads_of_an_older_extractor(conn: &Connection, latest_only: bool) -> Result<bool> {
        let mut identities = conn.prepare(if latest_only {
            "SELECT DISTINCT p.analyzer_version FROM file_rows r
               JOIN file_payloads p ON p.payload_id = r.payload_id
              WHERE r.valid_to IS NULL"
        } else {
            // A build that died before its commit left only the cache.
            "SELECT DISTINCT analyzer_version FROM file_payloads
             UNION SELECT DISTINCT analyzer_version FROM extraction_cache"
        })?;
        let mut rows = identities.query([])?;
        while let Some(row) = rows.next()? {
            let number = row.get::<_, Option<String>>(0)?.and_then(|identity| {
                let identity = identity
                    .strip_suffix(crate::strip::STRIPPED)
                    .unwrap_or(&identity);
                let (_, number) = identity.rsplit_once(":extract-v")?;
                number.parse::<i32>().ok()
            });
            if number.is_none_or(|number| number < CLEAN_SINCE_EXTRACTION) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Where a test stops the clean-up.
pub mod interruption {
    use rusqlite::Result;

    /// What stopping means.
    #[cfg(any(test, feature = "test-hooks"))]
    #[derive(Clone, Copy)]
    pub enum Stop {
        /// The step fails, as on a full disk.
        Fail,
        /// The process ends without unwinding, as when it is killed.
        Abort,
    }

    #[cfg(any(test, feature = "test-hooks"))]
    thread_local! {
        static AT: std::cell::Cell<Option<(&'static str, Stop)>> =
            const { std::cell::Cell::new(None) };
    }

    /// Run `run` on this thread and stop the clean-up once it is `at`.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn stopping<T>(at: &'static str, stop: Stop, run: impl FnOnce() -> T) -> T {
        AT.set(Some((at, stop)));
        let result = run();
        AT.set(None);
        result
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub(super) fn point(here: &str) -> Result<()> {
        match AT.get() {
            Some((at, Stop::Fail)) if at == here => {
                Err(super::refusal(format!("stopped when {here}")))
            }
            Some((at, Stop::Abort)) if at == here => std::process::abort(),
            _ => Ok(()),
        }
    }

    #[cfg(not(any(test, feature = "test-hooks")))]
    pub(super) fn point(_: &str) -> Result<()> {
        Ok(())
    }
}
