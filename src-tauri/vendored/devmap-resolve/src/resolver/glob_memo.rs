//! What a glob publishes, worked out once while one file is resolved.
//!
//! [`Resolver::rust_glob_published`](super::Resolver) walks the whole chain of
//! globs behind a `use m::*;` and lists every name it finds. A site asks it for
//! one name, so a file with thousands of sites walked the same chain thousands
//! of times: a test module of this repository under `use super::*;` took 5.7 s
//! of a 43 s cold build alone, on one core.
//!
//! The answers live as long as [`GlobMemoGuard`], which
//! `Resolver::resolve_single_file` holds. The index does not change while a
//! file is resolved, so an answer cannot go stale, and memory is bounded by one
//! file's globs. Outside a guard nothing is remembered.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::deps;

/// Each name with the one file declaring it, or `None` where two do, and
/// whether the chain is known to publish nothing else.
pub(super) type GlobNames = (BTreeMap<String, Option<String>>, bool);

/// `(importing file, offset of the glob, globbed file)`.
type Question = (String, usize, String);

struct Answer {
    names: Arc<GlobNames>,
    /// The buckets the walk read, recorded again for whoever asks next.
    deps: Vec<u64>,
}

thread_local! {
    static MEMO: RefCell<Option<HashMap<Question, Answer>>> = const { RefCell::new(None) };
}

/// Remembers answers on this thread until it is dropped, then puts back what
/// was remembered before: another file's resolution can start on this thread
/// while this one waits, and it may belong to another resolver.
pub(super) struct GlobMemoGuard(Option<HashMap<Question, Answer>>);

impl GlobMemoGuard {
    pub(super) fn open() -> Self {
        Self(MEMO.replace(Some(HashMap::new())))
    }
}

impl Drop for GlobMemoGuard {
    fn drop(&mut self) {
        MEMO.replace(self.0.take());
    }
}

pub(super) fn get_or_compute(
    importer: &str,
    at: usize,
    file: &str,
    compute: impl FnOnce() -> GlobNames,
) -> Arc<GlobNames> {
    if MEMO.with_borrow(Option::is_none) {
        return Arc::new(compute());
    }
    let question = (importer.to_string(), at, file.to_string());
    let known = MEMO.with_borrow(|memo| {
        memo.as_ref()?.get(&question).map(|answer| {
            deps::record_buckets(&answer.deps);
            Arc::clone(&answer.names)
        })
    });
    if let Some(names) = known {
        return names;
    }
    let recorded = deps::DepRecordGuard::push();
    let names = Arc::new(compute());
    let deps = recorded.finish_sorted();
    MEMO.with_borrow_mut(|memo| {
        if let Some(memo) = memo {
            let names = Arc::clone(&names);
            memo.insert(question, Answer { names, deps });
        }
    });
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(name: &str) -> GlobNames {
        let declared = Some("m.rs".to_string());
        (BTreeMap::from([(name.to_string(), declared)]), true)
    }

    /// Asks one question twice in two recording frames. The second frame must
    /// hold what the first read, or a file whose answer came from the memo would
    /// not be resolved again when the index under that answer changes.
    #[test]
    fn a_remembered_answer_is_computed_once_and_records_its_reads_each_time() {
        let _memo = GlobMemoGuard::open();
        let mut computed = 0;
        let mut ask = || {
            let frame = deps::DepRecordGuard::push();
            let answer = get_or_compute("a.rs", 7, "m.rs", || {
                computed += 1;
                deps::record_buckets(&[3, 9]);
                names("one")
            });
            (answer, frame.finish_sorted())
        };
        let (first, second) = (ask(), ask());
        assert_eq!(first, second);
        assert_eq!(first.1, [3, 9]);
        assert_eq!(computed, 1);
        // The offset and both files are part of the question.
        for (importer, at, file) in [
            ("b.rs", 7, "m.rs"),
            ("a.rs", 8, "m.rs"),
            ("a.rs", 7, "n.rs"),
        ] {
            assert_eq!(
                *get_or_compute(importer, at, file, || names("two")),
                names("two")
            );
        }
    }

    #[test]
    fn answers_end_with_their_guard_and_an_inner_guard_sees_none_of_them() {
        let ask = |name: &str| get_or_compute("a.rs", 0, "m.rs", || names(name)).0.clone();
        assert_eq!(ask("before"), names("before").0);
        assert_eq!(ask("unremembered"), names("unremembered").0);
        let outer = GlobMemoGuard::open();
        assert_eq!(ask("outer"), names("outer").0);
        {
            let _inner = GlobMemoGuard::open();
            assert_eq!(ask("inner"), names("inner").0);
        }
        assert_eq!(ask("again"), names("outer").0);
        drop(outer);
        assert_eq!(ask("after"), names("after").0);
    }
}
