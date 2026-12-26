// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The command palette's file search.
//!
//! The palette used to receive a repository's whole file list over IPC and
//! rank it on the WebView's main thread at every keystroke. The list now stays
//! here, indexed, and a query answers one page of it.
//!
//! An index is named by the caller's `revision`, which changes when the
//! listing could have. A query never waits for a newer listing when an older
//! one is held: it answers from what there is and says `stale`, and the
//! palette asks [`warm`] for the new one alongside.

mod index;
mod matcher;
mod spelling;

pub use index::{FileIndex, PaletteContext, PaletteFileHit, PaletteFileReport};

use crate::engine::git_reader::GitReader;
use crate::ipc_error::CommandError;
use crate::lru_map::LruMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};

/// Repositories whose index is kept. Each is a few times its path text.
const MAX_INDEXES: usize = 4;
/// The palette's own cap is 256 UTF-16 units; this bounds any other caller.
const MAX_QUERY_BYTES: usize = 1024;

#[derive(Default)]
struct Slot {
    /// Held while listing, so callers that need the same index list once.
    building: Mutex<()>,
    index: RwLock<Option<Arc<FileIndex>>>,
}

impl Slot {
    fn held(&self) -> Option<Arc<FileIndex>> {
        self.index
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Lists and keeps a new index. The caller holds `building`.
    fn list(
        &self,
        repo: &str,
        revision: &str,
        list: Lister,
    ) -> Result<Arc<FileIndex>, CommandError> {
        let index = Arc::new(FileIndex::new(revision.to_string(), &list(repo)?));
        *self.index.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&index));
        Ok(index)
    }
}

pub struct Indexes {
    slots: Mutex<LruMap<String, Arc<Slot>>>,
}

impl Default for Indexes {
    fn default() -> Self {
        Self {
            slots: Mutex::new(LruMap::new(MAX_INDEXES)),
        }
    }
}

type Lister<'a> = &'a dyn Fn(&str) -> Result<Vec<String>, CommandError>;

impl Indexes {
    fn slot(&self, repo: &str) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = slots.get(repo) {
            return Arc::clone(slot);
        }
        let slot = Arc::new(Slot::default());
        slots.insert(repo.to_string(), Arc::clone(&slot));
        slot
    }

    /// The index at `revision`, listing the repository unless it is held.
    fn at(&self, repo: &str, revision: &str, list: Lister) -> Result<Arc<FileIndex>, CommandError> {
        let slot = self.slot(repo);
        let current = |slot: &Slot| slot.held().filter(|index| index.revision == revision);
        if let Some(index) = current(&slot) {
            return Ok(index);
        }
        let _building = slot.building.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(index) = current(&slot) {
            return Ok(index);
        }
        slot.list(repo, revision, list)
    }

    /// Whatever index is held, at any revision; only the first query of a
    /// repository lists it, or waits for the listing already under way.
    fn any(
        &self,
        repo: &str,
        revision: &str,
        list: Lister,
    ) -> Result<Arc<FileIndex>, CommandError> {
        let slot = self.slot(repo);
        if let Some(index) = slot.held() {
            return Ok(index);
        }
        let _building = slot.building.lock().unwrap_or_else(PoisonError::into_inner);
        match slot.held() {
            Some(index) => Ok(index),
            None => slot.list(repo, revision, list),
        }
    }

    fn search(
        &self,
        repo: &str,
        revision: &str,
        text: &str,
        context: &PaletteContext,
        page: (usize, usize),
        list: Lister,
    ) -> Result<PaletteFileReport, CommandError> {
        if text.len() > MAX_QUERY_BYTES {
            return Err(format!("The search exceeds {MAX_QUERY_BYTES} bytes").into());
        }
        let index = self.any(repo, revision, list)?;
        let mut report = index.search(text, context, page.0, page.1);
        report.stale = index.revision != revision;
        Ok(report)
    }

    fn clear(&self) {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

static INDEXES: LazyLock<Indexes> = LazyLock::new(Indexes::default);

/// Lists and indexes the repository unless `revision` is already held.
/// Answers how many files that is.
pub fn warm(repo: &str, revision: &str) -> Result<usize, CommandError> {
    INDEXES
        .at(repo, revision, &|repo| GitReader::list_repo_files(repo))
        .map(|index| index.file_count())
}

/// `limit` files matching `text`, from `offset`, best first.
pub fn search(
    repo: &str,
    revision: &str,
    text: &str,
    context: &PaletteContext,
    offset: usize,
    limit: usize,
) -> Result<PaletteFileReport, CommandError> {
    INDEXES.search(repo, revision, text, context, (offset, limit), &|repo| {
        GitReader::list_repo_files(repo)
    })
}

/// Drops every index; the next palette lists again.
pub fn release() {
    INDEXES.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ask(
        indexes: &Indexes,
        repo: &str,
        revision: &str,
        list: Lister,
    ) -> Result<PaletteFileReport, CommandError> {
        indexes.search(
            repo,
            revision,
            "a",
            &PaletteContext::default(),
            (0, 10),
            list,
        )
    }

    #[test]
    fn a_held_index_answers_at_once_and_says_when_it_is_old() {
        let indexes = Indexes::default();
        let listings = AtomicUsize::new(0);
        let list = |_: &str| {
            listings.fetch_add(1, Ordering::SeqCst);
            Ok(vec!["a.ts".to_string()])
        };
        assert!(!ask(&indexes, "/r", "1", &list).unwrap().stale);
        assert!(!ask(&indexes, "/r", "1", &list).unwrap().stale);
        assert!(ask(&indexes, "/r", "2", &list).unwrap().stale);
        assert_eq!(listings.load(Ordering::SeqCst), 1);
        indexes.at("/r", "2", &list).unwrap();
        assert!(!ask(&indexes, "/r", "2", &list).unwrap().stale);
        assert_eq!(listings.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_query_during_the_first_listing_takes_it_at_any_revision() {
        let indexes = Indexes::default();
        let listings = AtomicUsize::new(0);
        let started = std::sync::Barrier::new(2);
        let slow = |_: &str| {
            listings.fetch_add(1, Ordering::SeqCst);
            started.wait();
            std::thread::sleep(std::time::Duration::from_millis(50));
            Ok(vec!["a.ts".to_string()])
        };
        std::thread::scope(|scope| {
            scope.spawn(|| indexes.at("/r", "1", &slow).unwrap());
            started.wait();
            let report = ask(&indexes, "/r", "2", &|_| panic!("listed again")).unwrap();
            assert!(report.stale);
            assert_eq!(report.total, 1);
        });
        assert_eq!(listings.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn callers_at_once_list_once() {
        let indexes = Indexes::default();
        let listings = AtomicUsize::new(0);
        let list = |_: &str| {
            listings.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(30));
            Ok(vec!["a.ts".to_string()])
        };
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| ask(&indexes, "/r", "1", &list).unwrap());
            }
        });
        assert_eq!(listings.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failed_listing_is_reported_and_not_kept() {
        let indexes = Indexes::default();
        assert!(ask(&indexes, "/r", "1", &|_| Err("no".into())).is_err());
        let found = ask(&indexes, "/r", "1", &|_| Ok(vec!["a.ts".into()])).unwrap();
        assert_eq!(found.total, 1);
        // With an index held, a failed refresh keeps answering from it.
        assert!(indexes.at("/r", "2", &|_| Err("no".into())).is_err());
        assert!(
            ask(&indexes, "/r", "2", &|_| Err("no".into()))
                .unwrap()
                .stale
        );
    }

    #[test]
    fn repositories_are_kept_apart_and_bounded() {
        let indexes = Indexes::default();
        for i in 0..MAX_INDEXES + 3 {
            let name = format!("a{i}.ts");
            let found = ask(&indexes, &format!("/r{i}"), "1", &|_| {
                Ok(vec![name.clone()])
            });
            assert_eq!(found.unwrap().hits[0].path, name);
        }
        assert_eq!(indexes.slots.lock().unwrap().len(), MAX_INDEXES);
        indexes.clear();
        assert!(indexes.slots.lock().unwrap().is_empty());
    }

    #[test]
    fn an_oversized_query_is_refused_before_any_listing() {
        let indexes = Indexes::default();
        let refused = indexes.search(
            "/r",
            "1",
            &"a".repeat(MAX_QUERY_BYTES + 1),
            &PaletteContext::default(),
            (0, 10),
            &|_| panic!("listed"),
        );
        assert!(refused.is_err());
    }
}
