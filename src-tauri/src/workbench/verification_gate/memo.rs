//! The newest verification record of each task, held between reads.
//!
//! `evidence` has no index on `task_id` (dc-store's schema, which GitPulse does
//! not own), so finding a task's newest `work.verify.task` row means walking the
//! table. The driver asks every three seconds and the board on every refresh,
//! and on a profile with 328,450 evidence rows that walk, repeated over a table
//! nobody had written to, kept one thread busy while the app was idle.
//!
//! What is held is exact, or it is not served. The memo owns one read-only
//! connection per store file and asks it `PRAGMA data_version` before every
//! answer (see `workbench::store_probe`): the counter moves whenever any
//! *other* connection commits, in this process or another, and the memo never
//! writes, so every commit to the file is another connection's. A held answer
//! is served only while the counter is the one it was read under:
//!
//! * the counter is read **before** the walk and again **after** it, and the
//!   answer is held only if the two are equal, so a commit that lands during the
//!   walk is never held under the counter it was not read at;
//! * a file **replaced** under the path (another device or inode) drops the
//!   connection and the answer, because a connection keeps reading the file it
//!   opened;
//! * a read that **fails** leaves nothing held, and the connection is reopened;
//! * a store with **no file** (in memory), or one the memo cannot open
//!   read-only, is read through the caller's own connection and never held.
//!
//! There is no age limit and no "recently written" rule: both existed to cover
//! a gap in a stamp of the files' sizes and times (a commit's frames reach the
//! log before the index that publishes them), and the counter has no such gap.
//! The connection holds no read transaction between calls, so it never pins the
//! write-ahead log against a checkpoint.
//!
//! The walk goes **newest first** and keeps the first row it sees for each task,
//! so a task's record is copied once and nothing is replaced, rowid order
//! backwards needs no sort, and a walk for particular tasks stops as soon as it
//! has found them all. A task that was never verified cannot be proven absent
//! without reading the whole table; once that is done the answer is held, and
//! so is the absence.
//!
//! What is held is bounded: one byte budget across every store this memo holds
//! ([`MAX_BYTES`], counting keys and per-entry overhead). A walk keeps the whole
//! table's newest records only while they fit in what the other stores have
//! left, and past that only the tasks asked about. If even those do not fit,
//! the stores asked longest ago give up what they hold, and if they still do
//! not fit (an answer bigger than the whole budget) nothing is held and each
//! call reads.
//!
//! A change is not applied incrementally. Rows above the highest id already
//! seen would be all that is new if `evidence` were append-only, and no writer
//! in DevCouncil, Manvi, Jarvis or this app deletes or rewrites one, but the
//! schema does not forbid it and no check short of reading the rows tells an
//! append from a rewrite. A held answer that can differ from a direct query is
//! not exact, so a change is read again.

use crate::workbench::store_probe::{ChangeProbe, FileId};
use dc_store::Store;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use super::{parse_record, Record};

/// Bytes of held answers across every store one memo holds. The target machine
/// has 8 GB; a verdict record is a few hundred bytes to a few kilobytes, so this
/// holds tens of thousands of tasks, far more than a profile has.
pub(crate) const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Store files one memo keeps a connection to.
const MAX_STORES: usize = 4;
/// What each held task costs beyond its text: the map slot, the owned strings'
/// headers and allocator slack.
const ENTRY_OVERHEAD: usize = 256;
/// How long the memo's connection waits on a lock another connection holds.
const BUSY: Duration = Duration::from_millis(250);

/// The newest `work.verify.task` row of the walk, read: a record, or why the
/// newest row could not be.
type Entry = Result<Record, String>;

/// Newest first, so the first row of a task is its newest. `id` is the rowid:
/// no sort.
pub(crate) const WALK_SQL: &str =
    "SELECT task_id, data_json FROM evidence WHERE type = ?1 ORDER BY id DESC";

/// What the walk found, and what it can vouch for.
struct Walked {
    known: HashMap<String, Entry>,
    /// Newest settled passing record per `(repository_identity, tree_oid)` for
    /// records carrying a validated full `tree_oid`.
    by_tree: HashMap<(String, String), Record>,
    /// Asked about, and proven to have no record. Empty unless the walk read
    /// the whole table.
    absent: HashSet<String>,
    /// `known` holds every task that has a record, so a task not in it has none.
    complete: bool,
    bytes: usize,
}

/// What is held for one store, and the counter it was read under.
struct Held {
    version: i64,
    known: HashMap<String, Entry>,
    by_tree: HashMap<(String, String), Record>,
    absent: HashSet<String>,
    complete: bool,
    bytes: usize,
}

impl Held {
    /// The answer for `wanted`, when everything asked is known.
    fn answer(&self, wanted: &HashSet<&str>) -> Option<HashMap<String, Entry>> {
        let mut found = HashMap::new();
        for task in wanted {
            match self.known.get(*task) {
                Some(entry) => {
                    found.insert((*task).to_owned(), entry.clone());
                }
                None if self.complete || self.absent.contains(*task) => {}
                None => return None,
            }
        }
        Some(found)
    }
}

/// One store file: the connection that watches it and what it last answered.
struct Slot {
    probe: Option<ChangeProbe>,
    held: Option<Held>,
    /// Bytes of `held` charged to the memo's budget.
    charged: usize,
    used: Arc<AtomicUsize>,
    max_bytes: usize,
}

impl Slot {
    /// Replaces what is held, charging the memo's budget. When the memo's other
    /// stores leave too little room, `make_room` is asked to free the shortfall
    /// from the least recently used of them, and what still does not fit is not
    /// held (an answer bigger than the whole budget is never held).
    fn hold(&mut self, held: Held, make_room: &dyn Fn(usize)) {
        let new = held.bytes;
        let old = self.charged;
        let max = self.max_bytes;
        let charge = |slot: &Slot| {
            slot.used
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                    let others = used.saturating_sub(old);
                    (others + new <= max).then_some(others + new)
                })
                .is_ok()
        };
        let mut fits = new <= max && charge(self);
        if !fits && new <= max {
            let others = self.used.load(Ordering::SeqCst).saturating_sub(old);
            make_room((others + new).saturating_sub(max));
            fits = charge(self);
        }
        if fits {
            self.charged = new;
            self.held = Some(held);
        } else {
            self.release();
        }
    }

    /// Holds nothing and returns what was charged.
    fn release(&mut self) {
        self.used.fetch_sub(self.charged, Ordering::SeqCst);
        self.charged = 0;
        self.held = None;
    }

    fn reset(&mut self) {
        self.release();
        self.probe = None;
    }

    /// What is left of the memo's budget, the bytes this store holds counted as
    /// still held.
    fn room(&self) -> usize {
        self.max_bytes
            .saturating_sub(self.used.load(Ordering::SeqCst))
    }

    /// `wanted`'s newest records, read through the caller's own connection and
    /// held for nobody: the fallback for a store the memo cannot watch.
    fn read_direct(
        &mut self,
        store: &Store,
        wanted: &HashSet<&str>,
    ) -> Result<HashMap<String, Entry>, String> {
        self.reset();
        walk(store.connection(), wanted, None, self.max_bytes).map(|walked| walked.found(wanted))
    }

    fn read_direct_by_tree(
        &mut self,
        store: &Store,
        repository_identity: &str,
        tree_oid: &str,
    ) -> Result<Option<Record>, String> {
        self.reset();
        let empty = HashSet::new();
        walk(
            store.connection(),
            &empty,
            Some((repository_identity, tree_oid)),
            self.max_bytes,
        )
        .map(|mut walked| {
            walked
                .by_tree
                .remove(&(repository_identity.to_owned(), tree_oid.to_owned()))
        })
    }

    fn resolve_by_tree(
        &mut self,
        path: &Path,
        store: &Store,
        repository_identity: &str,
        tree_oid: &str,
        make_room: &dyn Fn(usize),
    ) -> Result<Option<Record>, String> {
        let Some(now) = FileId::at(path) else {
            return self.read_direct_by_tree(store, repository_identity, tree_oid);
        };
        if self
            .probe
            .as_ref()
            .is_some_and(|probe| probe.opened_as().replaced_by(&now))
        {
            self.reset();
        }
        if self.probe.is_none() {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            match ChangeProbe::open(path, flags, BUSY) {
                Ok(probe) => self.probe = Some(probe),
                Err(_) => return self.read_direct_by_tree(store, repository_identity, tree_oid),
            }
        }
        let before = match self.probe.as_ref().map(ChangeProbe::data_version) {
            Some(Ok(version)) => version,
            _ => return self.read_direct_by_tree(store, repository_identity, tree_oid),
        };
        if let Some(held) = &self.held {
            if held.version == before {
                if let Some(record) = held
                    .by_tree
                    .get(&(repository_identity.to_owned(), tree_oid.to_owned()))
                {
                    return Ok(Some(record.clone()));
                }
                if held.complete {
                    return Ok(None);
                }
            } else {
                self.release();
            }
        }
        let room = self.room();
        let empty = HashSet::new();
        let walked = match self.probe.as_ref().map(|probe| {
            walk(
                probe.connection(),
                &empty,
                Some((repository_identity, tree_oid)),
                room,
            )
        }) {
            Some(Ok(walked)) => walked,
            Some(Err(error)) => {
                self.reset();
                return Err(error);
            }
            None => return self.read_direct_by_tree(store, repository_identity, tree_oid),
        };
        let found = walked
            .by_tree
            .get(&(repository_identity.to_owned(), tree_oid.to_owned()))
            .cloned();
        let after = self
            .probe
            .as_ref()
            .and_then(|probe| probe.data_version().ok());
        if after != Some(before) {
            self.release();
            return Ok(found);
        }
        if walked.complete {
            let next = Held {
                version: before,
                known: walked.known,
                by_tree: walked.by_tree,
                absent: walked.absent,
                complete: true,
                bytes: walked.bytes,
            };
            self.hold(next, make_room);
        }
        Ok(found)
    }

    fn resolve(
        &mut self,
        path: &Path,
        store: &Store,
        wanted: &HashSet<&str>,
        make_room: &dyn Fn(usize),
    ) -> Result<HashMap<String, Entry>, String> {
        let Some(now) = FileId::at(path) else {
            return self.read_direct(store, wanted);
        };
        if self
            .probe
            .as_ref()
            .is_some_and(|probe| probe.opened_as().replaced_by(&now))
        {
            self.reset();
        }
        if self.probe.is_none() {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            match ChangeProbe::open(path, flags, BUSY) {
                Ok(probe) => self.probe = Some(probe),
                Err(_) => return self.read_direct(store, wanted),
            }
        }
        let before = match self.probe.as_ref().map(ChangeProbe::data_version) {
            Some(Ok(version)) => version,
            _ => return self.read_direct(store, wanted),
        };
        let served = match &self.held {
            Some(held) if held.version == before => held.answer(wanted),
            _ => None,
        };
        if let Some(found) = served {
            return Ok(found);
        }
        if self
            .held
            .as_ref()
            .is_some_and(|held| held.version != before)
        {
            self.release();
        }
        // The walk keeps every task only while that fits in what the memo has
        // left, whoever holds the rest: an answer that cannot be held would
        // have been walked for nothing.
        let room = self.room();
        let walked = match self
            .probe
            .as_ref()
            .map(|probe| walk(probe.connection(), wanted, None, room))
        {
            Some(Ok(walked)) => walked,
            Some(Err(error)) => {
                self.reset();
                return Err(error);
            }
            None => return self.read_direct(store, wanted),
        };
        let found = walked.found(wanted);
        let after = self
            .probe
            .as_ref()
            .and_then(|probe| probe.data_version().ok());
        if after != Some(before) {
            // Something committed while the walk ran. The answer is what the
            // walk read; it is not held under a counter it was not read at.
            self.release();
            return Ok(found);
        }
        let next = match self.held.take() {
            Some(mut held) if !walked.complete && held.version == before => {
                // The same version again: what both read is one state of the
                // store, so the two merge.
                held.known.extend(walked.known);
                for (key, record) in walked.by_tree {
                    held.by_tree.entry(key).or_insert(record);
                }
                held.absent.extend(walked.absent);
                held.bytes = held.bytes.saturating_add(walked.bytes);
                held
            }
            _ => Held {
                version: before,
                known: walked.known,
                by_tree: walked.by_tree,
                absent: walked.absent,
                complete: walked.complete,
                bytes: walked.bytes,
            },
        };
        self.hold(next, make_room);
        Ok(found)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.used.fetch_sub(self.charged, Ordering::SeqCst);
    }
}

impl Walked {
    /// What was asked about that has a record.
    fn found(&self, wanted: &HashSet<&str>) -> HashMap<String, Entry> {
        wanted
            .iter()
            .filter_map(|task| {
                self.known
                    .get(*task)
                    .map(|entry| ((*task).to_owned(), entry.clone()))
            })
            .collect()
    }
}

/// The verdicts of the tasks of the workbench profiles it has been asked
/// about. The host has one ([`Memo::shared`]); a test builds its own.
pub(crate) struct Memo {
    slots: Mutex<Vec<(PathBuf, Arc<Mutex<Slot>>)>>,
    used: Arc<AtomicUsize>,
    max_bytes: usize,
}

impl Memo {
    pub(crate) fn new() -> Self {
        Self::with_budget(MAX_BYTES)
    }

    pub(crate) fn with_budget(max_bytes: usize) -> Self {
        Self {
            slots: Mutex::new(Vec::new()),
            used: Arc::new(AtomicUsize::new(0)),
            max_bytes,
        }
    }

    /// The host's memo: the driver, the board and the gate share it.
    pub(crate) fn shared() -> &'static Memo {
        static SHARED: OnceLock<Memo> = OnceLock::new();
        SHARED.get_or_init(Memo::new)
    }

    /// Bytes held across every store.
    #[cfg(test)]
    pub(crate) fn held_bytes(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }

    /// Each of `item_ids`' newest verification record, absent for a task that
    /// has none. One snapshot answers every id. An unreadable newest record is
    /// an error for the whole call, as a verdict nobody could read is not the
    /// older one before it.
    pub(crate) fn latest_many(
        &self,
        store: &Store,
        item_ids: &[String],
    ) -> Result<HashMap<String, Record>, String> {
        if item_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let wanted: HashSet<&str> = item_ids.iter().map(String::as_str).collect();
        let mut records = HashMap::new();
        for (task, entry) in self.resolve(store, &wanted)? {
            records.insert(task, entry?);
        }
        Ok(records)
    }

    /// One task's newest verification record.
    pub(crate) fn latest(&self, store: &Store, item_id: &str) -> Result<Option<Record>, String> {
        let wanted: HashSet<&str> = std::iter::once(item_id).collect();
        self.resolve(store, &wanted)?.remove(item_id).transpose()
    }

    /// Newest settled passing verification record across all tasks whose
    /// repository identity and validated full `tree_oid` match.
    pub(crate) fn latest_by_tree(
        &self,
        store: &Store,
        repository_identity: &str,
        tree_oid: &str,
    ) -> Result<Option<Record>, String> {
        if !super::is_full_commit_id(tree_oid) {
            return Ok(None);
        }
        let Some(path) = file_of(store) else {
            let empty = HashSet::new();
            return walk(
                store.connection(),
                &empty,
                Some((repository_identity, tree_oid)),
                self.max_bytes,
            )
            .map(|mut walked| {
                walked
                    .by_tree
                    .remove(&(repository_identity.to_owned(), tree_oid.to_owned()))
            });
        };
        let slot = self.slot_for(path);
        let mut slot = crate::supervisor::lock_or_recover(&slot);
        slot.resolve_by_tree(path, store, repository_identity, tree_oid, &|need| {
            self.make_room(need)
        })
    }

    fn resolve(
        &self,
        store: &Store,
        wanted: &HashSet<&str>,
    ) -> Result<HashMap<String, Entry>, String> {
        let Some(path) = file_of(store) else {
            return walk(store.connection(), wanted, None, self.max_bytes)
                .map(|walked| walked.found(wanted));
        };
        let slot = self.slot_for(path);
        let mut slot = crate::supervisor::lock_or_recover(&slot);
        slot.resolve(path, store, wanted, &|need| self.make_room(need))
    }

    /// Frees at least `need` bytes of the budget, if it can, from the stores
    /// that were asked longest ago (the registry is oldest first). A store
    /// somebody is reading right now is not waited for: the caller already holds
    /// its own store's lock, so waiting on another's could deadlock, and a busy
    /// store is the most recently used by definition.
    fn make_room(&self, need: usize) {
        let slots = crate::supervisor::lock_or_recover(&self.slots);
        let mut freed = 0usize;
        for (_, slot) in slots.iter() {
            if freed >= need {
                break;
            }
            if let Ok(mut slot) = slot.try_lock() {
                freed += slot.charged;
                slot.release();
            }
        }
    }

    fn slot_for(&self, path: &Path) -> Arc<Mutex<Slot>> {
        let mut slots = crate::supervisor::lock_or_recover(&self.slots);
        if let Some(at) = slots.iter().position(|(held, _)| held == path) {
            let entry = slots.remove(at);
            let slot = Arc::clone(&entry.1);
            slots.push(entry);
            return slot;
        }
        if slots.len() >= MAX_STORES {
            slots.remove(0);
        }
        let slot = Arc::new(Mutex::new(Slot {
            probe: None,
            held: None,
            charged: 0,
            used: Arc::clone(&self.used),
            max_bytes: self.max_bytes,
        }));
        slots.push((path.to_path_buf(), Arc::clone(&slot)));
        slot
    }
}

/// The file a store was opened on, when it has one.
fn file_of(store: &Store) -> Option<&Path> {
    store
        .connection()
        .path()
        .filter(|path| !path.is_empty())
        .map(Path::new)
}

/// What `entry` and its key cost to hold.
fn weight(task: &str, entry: &Entry) -> usize {
    ENTRY_OVERHEAD
        + task.len()
        + match entry {
            Ok(record) => record.heap_bytes(),
            Err(why) => why.len(),
        }
}

/// What a `(repository_identity, tree_oid)` index entry costs to hold.
fn tree_weight(repo_id: &str, tree_oid: &str, record: &Record) -> usize {
    ENTRY_OVERHEAD + repo_id.len() + tree_oid.len() + record.heap_bytes()
}

/// One pass over the verification rows, newest first, keeping the first row
/// seen for each task. The record text is read, and parsed, only for a row that
/// is kept.
///
/// It keeps every task while that fits in `max_bytes`, so the answer can say
/// that a task not in it has none; past that it keeps only the tasks in
/// `wanted` (and any `wanted_tree` match). It stops as soon as every task in
/// `wanted` is found.
fn walk(
    conn: &Connection,
    wanted: &HashSet<&str>,
    wanted_tree: Option<(&str, &str)>,
    max_bytes: usize,
) -> Result<Walked, String> {
    #[cfg(test)]
    seam::walked(conn);
    let unreadable =
        |e: rusqlite::Error| format!("the verification evidence could not be read: {e}");
    let mut statement = conn.prepare(WALK_SQL).map_err(unreadable)?;
    let mut rows = statement
        .query(rusqlite::params![super::EVIDENCE_TYPE])
        .map_err(unreadable)?;
    let mut known: HashMap<String, Entry> = HashMap::new();
    let mut by_tree: HashMap<(String, String), Record> = HashMap::new();
    let mut repo_identities: HashMap<String, Option<String>> = HashMap::new();
    let mut bytes = 0usize;
    let mut keep_all = true;
    let mut found_wanted = 0usize;
    let mut stopped_early = false;
    #[cfg(test)]
    let (mut looked_at, mut copied) = (0usize, 0usize);
    while let Some(row) = rows.next().map_err(unreadable)? {
        #[cfg(test)]
        {
            looked_at += 1;
        }
        let ValueRef::Text(task) = row.get_ref(0).map_err(unreadable)? else {
            continue;
        };
        let task = std::str::from_utf8(task)
            .map_err(|e| format!("the verification evidence could not be read: {e}"))?;
        if known.contains_key(task) {
            continue;
        }
        let is_wanted = wanted.contains(task);
        if !keep_all && !is_wanted && wanted_tree.is_none() {
            continue;
        }
        let data = row
            .get_ref(1)
            .map_err(unreadable)?
            .as_str()
            .map_err(|e| format!("the verification evidence could not be read: {e}"))?;
        let entry = parse_record(data);
        #[cfg(test)]
        {
            copied += 1;
        }
        if let Ok(ref record) = entry {
            if record.state == "settled"
                && record.outcome == "passed"
                && !record.worktree.trim().is_empty()
            {
                if let Some(tree_oid) = record
                    .tree_oid
                    .as_deref()
                    .filter(|t| super::is_full_commit_id(t))
                {
                    let identity = repo_identities
                        .entry(record.worktree.clone())
                        .or_insert_with(|| {
                            super::resolve(&record.worktree)
                                .ok()
                                .map(|local| local.identity)
                        })
                        .clone();
                    if let Some(identity) = identity {
                        let matches_wanted_tree =
                            wanted_tree == Some((identity.as_str(), tree_oid));
                        if keep_all || matches_wanted_tree {
                            let key = (identity, tree_oid.to_owned());
                            if let std::collections::hash_map::Entry::Vacant(slot) =
                                by_tree.entry(key)
                            {
                                let w = tree_weight(&slot.key().0, &slot.key().1, record);
                                bytes = bytes.saturating_add(w);
                                slot.insert(record.clone());
                            }
                        }
                    }
                }
            }
        }
        if keep_all || is_wanted {
            bytes = bytes.saturating_add(weight(task, &entry));
            known.insert(task.to_owned(), entry);
        }
        if is_wanted {
            found_wanted += 1;
            if !wanted.is_empty() && found_wanted == wanted.len() {
                stopped_early = true;
                break;
            }
        }
        if !keep_all && wanted.is_empty() {
            if let Some((target_repo, target_tree)) = wanted_tree {
                if by_tree
                    .keys()
                    .any(|(r, t)| r == target_repo && t == target_tree)
                {
                    stopped_early = true;
                    break;
                }
            }
        }
        if keep_all && bytes > max_bytes {
            keep_all = false;
            known.retain(|task, _| wanted.contains(task.as_str()));
            by_tree.retain(|(r, t), _| wanted_tree == Some((r.as_str(), t.as_str())));
            bytes = known
                .iter()
                .map(|(task, entry)| weight(task, entry))
                .sum::<usize>()
                .saturating_add(
                    by_tree
                        .iter()
                        .map(|((r, t), record)| tree_weight(r, t, record))
                        .sum(),
                );
        }
    }
    drop(rows);
    drop(statement);
    #[cfg(test)]
    seam::finished(conn, looked_at, copied);
    let absent = if stopped_early {
        HashSet::new()
    } else {
        wanted
            .iter()
            .filter(|task| !known.contains_key(**task))
            .map(|task| (*task).to_owned())
            .collect()
    };
    bytes = bytes.saturating_add(absent.iter().map(|task| task.len() + ENTRY_OVERHEAD).sum());
    Ok(Walked {
        known,
        by_tree,
        absent,
        complete: keep_all && !stopped_early,
        bytes,
    })
}

/// What the tests count: how often a store file's evidence was walked, how many
/// rows a walk looked at and how many of them it copied out.
#[cfg(test)]
pub(crate) mod seam {
    use super::*;

    /// macOS names a temp directory `/private/var` through one door and `/var`
    /// through another.
    fn key(path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
    }

    static COUNTS: Mutex<Option<HashMap<(PathBuf, &'static str), usize>>> = Mutex::new(None);

    fn bump(conn: &Connection, what: &'static str, by: usize) {
        if let Some(path) = conn.path().filter(|path| !path.is_empty()) {
            *crate::supervisor::lock_or_recover(&COUNTS)
                .get_or_insert_with(HashMap::new)
                .entry((key(Path::new(path)), what))
                .or_default() += by;
        }
    }

    pub(super) fn walked(conn: &Connection) {
        bump(conn, "walks", 1);
    }

    /// Once per walk, not once per row: a per-row count would cost more than
    /// the walk and distort a measurement of it.
    pub(super) fn finished(conn: &Connection, rows: usize, kept: usize) {
        bump(conn, "rows", rows);
        bump(conn, "kept", kept);
    }

    fn count(path: &Path, what: &'static str) -> usize {
        crate::supervisor::lock_or_recover(&COUNTS)
            .as_ref()
            .and_then(|counts| counts.get(&(key(path), what)).copied())
            .unwrap_or(0)
    }

    /// Walks of `path`'s evidence table so far.
    pub(crate) fn walks(path: &Path) -> usize {
        count(path, "walks")
    }

    /// Rows those walks looked at.
    pub(crate) fn rows(path: &Path) -> usize {
        count(path, "rows")
    }

    /// Rows those walks copied out of SQLite.
    pub(crate) fn kept_rows(path: &Path) -> usize {
        count(path, "kept")
    }
}
