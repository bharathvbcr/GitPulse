//! End-to-end extraction cache integration for the build path (RP2.5).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use devmap_extract::cache::{cache_admits, CacheKey};
use devmap_extract::{detect_language, extract_file, Extraction};
use rayon::prelude::*;

use crate::Store;

/// Extract all indexable sources under `root`, consulting `store` for cache hits
/// and admitting clean/partial outcomes after parse (closes X7 via `cache_admits`).
pub fn extract_tree_cached(store: &Store, root: &Path) -> anyhow::Result<Vec<Extraction>> {
    Ok(extract_tree_cached_with_report(store, root)?.0)
}

/// Extract a tree and return what discovery **refused**, alongside the results.
///
/// `extract_tree_cached` calls `collect_sources`, which throws the discovery
/// report away — so an oversized or unreadable file vanished from the build with
/// no record anywhere a consumer could reach. Measured on a fixture: a 60,000
/// function source and a binary file were both dropped, and `repo_map.json`
/// reported five files with nothing saying two more existed. A capped sample
/// that reads as complete coverage is the one outcome this codebase treats as
/// worse than a visible failure (PHASE1_CONTRACT.md), so the report is carried
/// out rather than discarded.
pub fn extract_tree_cached_with_report(
    store: &Store,
    root: &Path,
) -> anyhow::Result<(Vec<Extraction>, devmap_extract::model::DiscoveryReport)> {
    let scanned = devmap_extract::scan_tree(root)?;
    let extractions = extract_scanned_cached(store, &scanned)?;
    Ok((extractions, scanned.report))
}

/// Extract a tree that has already been scanned, consulting `store` for hits.
///
/// The split exists so a caller can decide *whether* to extract. Each lookup
/// holds the store connection only for its SELECT. The payload is parsed after
/// that guard is released, so cached files decode in parallel; the selects
/// themselves still queue on the one connection. A build that only needs to
/// know whether the tree moved gets that from
/// [`devmap_extract::ScannedTree::matches_file_hashes`] instead and never calls
/// this at all.
pub fn extract_scanned_cached(
    store: &Store,
    scanned: &devmap_extract::ScannedTree,
) -> anyhow::Result<Vec<Extraction>> {
    extract_scanned_cached_with_progress(store, scanned, None)
}

pub fn extract_scanned_cached_with_progress(
    store: &Store,
    scanned: &devmap_extract::ScannedTree,
    progress: Option<&devmap_extract::progress::FileProgress>,
) -> anyhow::Result<Vec<Extraction>> {
    extract_scanned_with_progress(
        store,
        scanned,
        progress,
        CacheAdmission::Immediate,
        BuildControl::default(),
    )
}

/// Reuse committed extraction payloads while preparing the next generation.
///
/// `save_generation` durably records every new payload in its transaction, and
/// `try_get_cached_extraction` already reads those rows. Writing misses into
/// `extraction_cache` first duplicated the entire corpus only to delete it at
/// commit, forcing extra WAL writes and vacuum work on every cold build.
/// An interrupted generation may repeat uncommitted extraction; it cannot lose
/// a published generation or acknowledge pending work before commit.
///
/// `cancel` is the build's one cancellation flag (callers hold a
/// `devmap_query::Cancel` and pass its `flag()`). It is read before each file
/// of the parallel pass and before each file of the serial budget retry. A
/// cancelled build returns [`devmap_extract::BuildCancelled`] (downcast the
/// `anyhow::Error`) instead of extractions, so nothing downstream can commit a
/// generation built from an incomplete set. A flag tripped after the last file
/// was handled is not an error: the extraction was complete.
pub fn extract_scanned_for_generation(
    store: &Store,
    scanned: &devmap_extract::ScannedTree,
    progress: Option<&devmap_extract::progress::FileProgress>,
    cancel: Option<&AtomicBool>,
) -> anyhow::Result<Vec<Extraction>> {
    extract_scanned_with_progress(
        store,
        scanned,
        progress,
        CacheAdmission::AtGenerationCommit,
        BuildControl {
            cancel,
            ..BuildControl::default()
        },
    )
}

/// Extract ONLY the files in `scanned.sources` whose path is in `target_paths`.
///
/// Unchanged files outside `target_paths` are never parsed and never
/// deserialized from SQLite. Budget refusals on the target subset are retried
/// serially with the same policy as [`extract_scanned_for_generation`].
pub fn extract_selective_for_generation(
    store: &Store,
    scanned: &devmap_extract::ScannedTree,
    target_paths: &std::collections::BTreeSet<String>,
    progress: Option<&devmap_extract::progress::FileProgress>,
    cancel: Option<&AtomicBool>,
) -> anyhow::Result<Vec<Extraction>> {
    let selected: Vec<(String, String)> = scanned
        .sources
        .iter()
        .filter(|(path, _)| target_paths.contains(path))
        .cloned()
        .collect();
    extract_selective_from_sources(store, &selected, progress, cancel)
}

/// Extract ONLY the pre-selected `(path, source)` pairs for a delta build,
/// without requiring unchanged files' source bytes to be loaded in memory.
pub fn extract_selective_from_sources(
    store: &Store,
    selected: &[(String, String)],
    progress: Option<&devmap_extract::progress::FileProgress>,
    cancel: Option<&AtomicBool>,
) -> anyhow::Result<Vec<Extraction>> {
    if let Some(progress) = progress {
        progress.start(selected.len());
    }
    let mut extractions = devmap_extract::par_map_largest_first(
        selected,
        |(_, src)| src.len(),
        |_, (path, src)| {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(anyhow::Error::new(devmap_extract::BuildCancelled));
            }
            let result = extract_one_cached_with(
                store,
                path,
                src,
                CacheAdmission::AtGenerationCommit,
                extract_file,
            );
            if let Some(progress) = progress {
                let withheld = result
                    .as_ref()
                    .is_ok_and(|(extraction, _)| extraction.is_budget_refusal());
                if !withheld {
                    finish_extraction_progress(progress, &result);
                }
            }
            result.map(|(extraction, _)| extraction)
        },
    )
    .into_iter()
    .collect::<anyhow::Result<Vec<_>>>()?;
    let files: Vec<devmap_extract::FileRef<'_>> = selected
        .iter()
        .map(|(path, src)| devmap_extract::FileRef {
            path: path.as_str(),
            source: src.as_str(),
        })
        .collect();
    let report = devmap_extract::retry_budget_refusals_observing(
        &files,
        &mut extractions,
        progress,
        devmap_extract::ParseBudgets::default(),
        cancel,
        &mut |_| {},
    );
    if report.was_cancelled() {
        return Err(anyhow::Error::new(devmap_extract::BuildCancelled));
    }
    Ok(extractions)
}

/// Deserialize cached [`Extraction`] payloads from SQLite ONLY for `paths`
/// using their known `content_hashes` (without requiring raw source text).
///
/// Returns `Ok(None)` if any requested path is missing from the store cache
/// (the caller should fall back to a full extraction).
pub fn load_cached_extractions_by_hash(
    store: &Store,
    paths: &[String],
    content_hashes: &std::collections::BTreeMap<String, u64>,
) -> anyhow::Result<Option<Vec<Extraction>>> {
    if paths.is_empty() {
        return Ok(Some(Vec::new()));
    }
    let loaded: Vec<Option<Extraction>> = paths
        .par_iter()
        .map(|path| -> anyhow::Result<Option<Extraction>> {
            let Some(&hash) = content_hashes.get(path) else {
                return Ok(None);
            };
            let language = detect_language(Path::new(path));
            let key = CacheKey::for_content_hash(language, hash);
            let cached = store.try_get_cached_extraction_for_path(path, &key)?;
            Ok(cached.filter(|ext| ext.file_path == *path))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(loaded.len());
    for item in loaded {
        match item {
            Some(ext) => out.push(ext),
            None => return Ok(None),
        }
    }
    Ok(Some(out))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheAdmission {
    Immediate,
    AtGenerationCommit,
}

/// What a build run is told beyond the files: the cancellation flag, and the
/// extractor, budgets and retry observer that production leaves at their
/// defaults and the unit tests replace to force a budget refusal on a chosen
/// file without waiting on a real parse budget.
struct BuildControl<'a> {
    cancel: Option<&'a AtomicBool>,
    extractor: fn(&str, &str) -> Extraction,
    budgets: devmap_extract::ParseBudgets,
    after_retry: &'a (dyn Fn(usize) + Sync),
}

impl Default for BuildControl<'_> {
    fn default() -> Self {
        Self {
            cancel: None,
            extractor: extract_file,
            budgets: devmap_extract::ParseBudgets::default(),
            after_retry: &|_| {},
        }
    }
}

fn extract_scanned_with_progress(
    store: &Store,
    scanned: &devmap_extract::ScannedTree,
    progress: Option<&devmap_extract::progress::FileProgress>,
    admission: CacheAdmission,
    control: BuildControl<'_>,
) -> anyhow::Result<Vec<Extraction>> {
    let BuildControl {
        cancel,
        extractor,
        budgets,
        after_retry,
    } = control;
    if let Some(progress) = progress {
        progress.start(scanned.sources.len());
    }
    let mut extractions = scanned
        .sources
        .par_iter()
        .map(|(path, src)| {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(anyhow::Error::new(devmap_extract::BuildCancelled));
            }
            let result = extract_one_cached_with(store, path, src, admission, extractor);
            if let Some(progress) = progress {
                // A budget refusal is not final until the serial retry below
                // has run, which then counts it.
                let withheld = result
                    .as_ref()
                    .is_ok_and(|(extraction, _)| extraction.is_budget_refusal());
                if !withheld {
                    finish_extraction_progress(progress, &result);
                }
            }
            result.map(|(extraction, _)| extraction)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let files: Vec<devmap_extract::FileRef<'_>> = scanned
        .sources
        .iter()
        .map(|(path, src)| devmap_extract::FileRef {
            path: path.as_str(),
            source: src.as_str(),
        })
        .collect();
    let report = devmap_extract::retry_budget_refusals_observing(
        &files,
        &mut extractions,
        progress,
        budgets,
        cancel,
        &mut |index| after_retry(index),
    );
    if report.was_cancelled() {
        return Err(anyhow::Error::new(devmap_extract::BuildCancelled));
    }
    Ok(extractions)
}

fn finish_extraction_progress(
    progress: &devmap_extract::progress::FileProgress,
    result: &anyhow::Result<(Extraction, bool)>,
) {
    let cached = result.as_ref().is_ok_and(|(_, cached)| *cached);
    let failed = result
        .as_ref()
        .map_or(true, |(extraction, _)| extraction.is_parse_failure());
    progress.finish_file(cached, failed);
}

fn extract_one_cached_with(
    store: &Store,
    path: &str,
    src: &str,
    admission: CacheAdmission,
    extractor: impl FnOnce(&str, &str) -> Extraction,
) -> anyhow::Result<(Extraction, bool)> {
    let language = detect_language(Path::new(path));
    let key = CacheKey::for_source(language, src);
    if let Some(cached) = store.try_get_cached_extraction_for_path(path, &key)? {
        // The current cache payload includes path-derived qualified names,
        // wiring, and file identity. A content key may be shared by many files;
        // never reuse a path-bound payload for a different path.
        if cached.file_path == path {
            return Ok((cached, true));
        }
    }
    let ext = extractor(path, src);
    if admission == CacheAdmission::Immediate && cache_admits(&ext.parse_outcome) {
        store.admit_cached_extraction(&key, &ext)?;
    }
    Ok((ext, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_extract::model::ParseOutcome;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn progress_preserves_extractions_across_cache_collisions_and_parse_failures() {
        let mut scanned = devmap_extract::ScannedTree::default();
        for index in 0..64 {
            scanned.sources.push((
                format!("copy_{index}.py"),
                "def shared(): return 42\n".into(),
            ));
        }
        scanned
            .sources
            .push(("invalid.py".into(), "def ((( invalid\n".into()));
        scanned.sources.push(("empty.py".into(), String::new()));
        scanned
            .sources
            .push(("failed.ipynb".into(), "not json".into()));
        let refs: Vec<_> = scanned
            .sources
            .iter()
            .map(|(path, source)| devmap_extract::FileRef { path, source })
            .collect();
        let expected = devmap_extract::extract_all(&refs);
        let store = Store::open_in_memory().unwrap();
        for _ in 0..3 {
            let progress = devmap_extract::progress::FileProgress::default();
            let observed =
                extract_scanned_cached_with_progress(&store, &scanned, Some(&progress)).unwrap();
            let snapshot = progress.snapshot();
            assert!(snapshot.valid);
            assert_eq!(snapshot.total, Some(67));
            assert_eq!(snapshot.completed, 67);
            assert!(snapshot.failed > 0, "fixture must exercise a failed parse");
            assert_eq!(observed.len(), expected.len());
            let mut stripped_sources = 0;
            for (actual, expected) in observed.iter().zip(&expected) {
                // The cache's canonical admission path intentionally strips
                // source_code. Every graph-bearing field must still agree.
                let mut expected = expected.clone();
                if actual.source_code.is_none() && expected.source_code.is_some() {
                    stripped_sources += 1;
                    expected.source_code = None;
                }
                assert_eq!(
                    serde_json::to_value(actual).unwrap(),
                    serde_json::to_value(expected).unwrap(),
                    "{}",
                    actual.file_path
                );
            }
            assert_eq!(stripped_sources, snapshot.cache_hits);
            assert!(snapshot.cache_hits <= snapshot.completed - snapshot.failed);
            assert_eq!(
                snapshot.failed,
                observed
                    .iter()
                    .filter(|extraction| extraction.is_parse_failure())
                    .count()
            );
        }
    }

    #[test]
    fn progress_counts_only_genuine_parse_failures_for_cold_files() {
        let mut scanned = devmap_extract::ScannedTree::default();
        scanned
            .sources
            .push(("guide.md".into(), "# prose\n".into()));
        scanned
            .sources
            .push(("broken.ipynb".into(), "not json".into()));

        let store = Store::open_in_memory().unwrap();
        let cold_progress = devmap_extract::progress::FileProgress::default();
        let cold =
            extract_scanned_cached_with_progress(&store, &scanned, Some(&cold_progress)).unwrap();
        assert!(!cold[0].is_parse_failure());
        assert!(cold[1].is_parse_failure());
        let cold_snapshot = cold_progress.snapshot();
        assert!(cold_snapshot.valid);
        assert_eq!(cold_snapshot.completed, 2);
        assert_eq!(cold_snapshot.cache_hits, 0);
        assert_eq!(cold_snapshot.failed, 1);
    }

    #[test]
    fn progress_counts_a_cached_not_applicable_file_as_successful_work() {
        // Old stores may contain a NotApplicable payload admitted by an older
        // cache policy. A hit is still successful work and must not invalidate
        // progress merely because its wire outcome is the legacy `Failed`.
        let prose = devmap_extract::extract_file("guide.md", "# prose\n");
        let cached_progress = devmap_extract::progress::FileProgress::default();
        cached_progress.start(2);
        finish_extraction_progress(&cached_progress, &Ok((prose.clone(), true)));
        let broken = devmap_extract::extract_file("broken.ipynb", "not json");
        finish_extraction_progress(&cached_progress, &Ok((broken.clone(), false)));
        assert!(!prose.is_parse_failure());
        assert!(broken.is_parse_failure());
        let cached_snapshot = cached_progress.snapshot();
        assert!(cached_snapshot.valid);
        assert_eq!(cached_snapshot.completed, 2);
        assert_eq!(cached_snapshot.cache_hits, 1);
        assert_eq!(cached_snapshot.failed, 1);
    }

    #[test]
    fn test_cache_admission_end_to_end() {
        // closes X7 — Failed never cached; second pass hits cache for Clean
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("devmap-cache-e2e-{stamp}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(root.join("pkg/good.py"), "def good(): pass\n").unwrap();
        fs::write(root.join("pkg/bad.py"), "def ((( invalid\n").unwrap();

        let store = Store::open_in_memory().unwrap();
        let first = extract_tree_cached(&store, &root).unwrap();
        assert_eq!(first.len(), 2);

        let bad = first
            .iter()
            .find(|e| e.file_path.ends_with("bad.py"))
            .unwrap();
        if matches!(bad.parse_outcome, ParseOutcome::Failed { .. }) {
            let key = CacheKey::for_extraction(bad);
            assert!(store.try_get_cached_extraction(&key).unwrap().is_none());
        }

        let second = extract_tree_cached(&store, &root).unwrap();
        assert_eq!(second.len(), 2);

        let good = second
            .iter()
            .find(|e| e.file_path.ends_with("good.py"))
            .unwrap();
        let key = CacheKey::for_extraction(good);
        assert!(
            store.try_get_cached_extraction(&key).unwrap().is_some(),
            "clean extraction must be cache-admitted"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn identical_content_never_aliases_file_identity_through_cache() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("devmap-cache-identity-{stamp}"));
        fs::create_dir_all(&root).unwrap();
        for index in 0..64 {
            fs::write(
                root.join(format!("module_{index}.py")),
                "def identical():\n    return 1\n",
            )
            .unwrap();
        }
        let store = Store::open_in_memory().unwrap();
        for _ in 0..2 {
            let extractions = extract_tree_cached(&store, &root).unwrap();
            let paths: std::collections::BTreeSet<_> = extractions
                .iter()
                .map(|extraction| extraction.file_path.as_str())
                .collect();
            assert_eq!(extractions.len(), 64);
            assert_eq!(paths.len(), 64, "cache must preserve every file identity");
        }
        let _ = fs::remove_dir_all(&root);
    }

    /// The unchanged verdict a scan reaches is the one extraction would reach.
    ///
    /// This is the equivalence the no-op fast path rests on: the build now
    /// compares `ScannedTree`'s `(path, content_hash)` pairs against the stored
    /// generation instead of extracting every file and comparing the
    /// extractions' own `file_path`/`content_hash`. The two must agree over
    /// every case the corpus can produce — a clean parse, a parse that FAILED
    /// (never cache-admitted, so it takes the re-parse arm every time), a file
    /// whose content is shared with another path (a cache key collision the
    /// path guard rejects), and an empty file.
    #[test]
    fn scan_hashes_agree_with_extraction_hashes_over_every_outcome() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("devmap-scan-agree-{stamp}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("clean.py"), "def clean():\n    return 1\n").unwrap();
        fs::write(root.join("broken.py"), "def ((( invalid\n").unwrap();
        // Byte-identical to clean.py: one content hash, two file identities.
        fs::write(root.join("twin.py"), "def clean():\n    return 1\n").unwrap();
        fs::write(root.join("empty.py"), "").unwrap();
        fs::write(root.join("notes.md"), "# not a source file\n").unwrap();

        let store = Store::open_in_memory().unwrap();
        // Twice: once cold (every file re-parsed) and once warm (cache hits),
        // because the two arms of `extract_one_cached` build `content_hash`
        // differently — one from the parser, one from a stored payload.
        for pass in 0..2 {
            let scanned = devmap_extract::scan_tree(&root).unwrap();
            let extractions = extract_scanned_cached(&store, &scanned).unwrap();

            let from_scan: std::collections::BTreeMap<&str, u64> =
                scanned.file_hashes().into_iter().collect();
            let from_extraction: std::collections::BTreeMap<&str, u64> = extractions
                .iter()
                .map(|e| (e.file_path.as_str(), e.content_hash))
                .collect();
            assert_eq!(
                from_scan, from_extraction,
                "pass {pass}: scan and extraction must agree on every (path, hash)"
            );

            // And the verdict built on them agrees too, in both directions.
            let previous: std::collections::BTreeMap<String, u64> = from_extraction
                .iter()
                .map(|(path, hash)| ((*path).to_string(), *hash))
                .collect();
            assert!(
                scanned.matches_file_hashes(&previous),
                "pass {pass}: an identical tree must match"
            );
            let mut moved = previous.clone();
            moved.insert("clean.py".to_string(), 0);
            assert!(
                !scanned.matches_file_hashes(&moved),
                "pass {pass}: one differing hash must not match"
            );
            let mut renamed = previous.clone();
            let hash = renamed.remove("twin.py").unwrap();
            renamed.insert("renamed.py".to_string(), hash);
            assert!(
                !scanned.matches_file_hashes(&renamed),
                "pass {pass}: a rename with identical content must not match"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cache_hit_returns_before_invoking_the_parser() {
        let store = Store::open_in_memory().unwrap();
        let source = "def cached():\n    return 1\n";
        let first = extract_one_cached_with(
            &store,
            "cached.py",
            source,
            CacheAdmission::Immediate,
            extract_file,
        )
        .unwrap();
        assert_eq!(first.0.file_path, "cached.py");
        assert!(!first.1);

        let second = extract_one_cached_with(
            &store,
            "cached.py",
            source,
            CacheAdmission::Immediate,
            |_, _| panic!("parser must not run on a cache hit"),
        )
        .unwrap();
        assert_eq!(second.0.file_path, "cached.py");
        assert!(second.1);
    }

    fn refused_first_pass(path: &str, source: &str) -> Extraction {
        devmap_extract::extract_file_with_budget(path, source, std::time::Duration::ZERO)
    }

    fn five_python_files() -> devmap_extract::ScannedTree {
        let mut scanned = devmap_extract::ScannedTree::default();
        for index in 0..5 {
            scanned.sources.push((
                format!("f{index}.py"),
                format!("def f{index}():\n    return {index}\n"),
            ));
        }
        scanned
    }

    /// Every file is refused by the first pass and would be recovered by the
    /// retry, so a cancel tripped after the second recovered file leaves three
    /// unretried: the build must say it was cancelled, not hand back a result
    /// with three refusals in it as if it were finished.
    #[test]
    fn a_cancel_mid_retry_returns_build_cancelled_not_a_partial_result() {
        let store = Store::open_in_memory().unwrap();
        let cancel = AtomicBool::new(false);
        let retried = std::sync::atomic::AtomicUsize::new(0);
        let trip = |_: usize| {
            if retried.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                cancel.store(true, Ordering::SeqCst);
                // A second cancel while the first is pending changes nothing.
                cancel.store(true, Ordering::SeqCst);
            }
        };
        let outcome = extract_scanned_with_progress(
            &store,
            &five_python_files(),
            None,
            CacheAdmission::AtGenerationCommit,
            BuildControl {
                cancel: Some(&cancel),
                extractor: refused_first_pass,
                budgets: devmap_extract::ParseBudgets {
                    first_pass: std::time::Duration::ZERO,
                    retry: std::time::Duration::from_secs(60),
                    retry_total: devmap_extract::treesitter::RETRY_PHASE_DEADLINE,
                },
                after_retry: &trip,
            },
        );
        let error = outcome.expect_err("a cancelled build must not return extractions");
        assert!(error.is::<devmap_extract::BuildCancelled>(), "{error:#}");
        assert_eq!(
            retried.load(Ordering::SeqCst),
            2,
            "no file after the cancel"
        );
    }

    /// A flag that trips only after the last retried file changes nothing: the
    /// extraction was complete.
    #[test]
    fn a_cancel_after_the_last_file_is_a_complete_build() {
        let store = Store::open_in_memory().unwrap();
        let cancel = AtomicBool::new(false);
        let retried = std::sync::atomic::AtomicUsize::new(0);
        let trip = |_: usize| {
            if retried.fetch_add(1, Ordering::SeqCst) + 1 == 5 {
                cancel.store(true, Ordering::SeqCst);
            }
        };
        let extractions = extract_scanned_with_progress(
            &store,
            &five_python_files(),
            None,
            CacheAdmission::AtGenerationCommit,
            BuildControl {
                cancel: Some(&cancel),
                extractor: refused_first_pass,
                budgets: devmap_extract::ParseBudgets {
                    first_pass: std::time::Duration::ZERO,
                    retry: std::time::Duration::from_secs(60),
                    retry_total: devmap_extract::treesitter::RETRY_PHASE_DEADLINE,
                },
                after_retry: &trip,
            },
        )
        .expect("a cancel after the last file must not discard a finished build");
        assert_eq!(extractions.len(), 5);
        assert!(extractions.iter().all(|e| !e.is_parse_failure()));
    }

    /// Cancelled before the first file: the parallel pass stops without
    /// extracting anything.
    #[test]
    fn a_cancel_before_the_first_file_extracts_nothing() {
        let store = Store::open_in_memory().unwrap();
        let cancel = AtomicBool::new(true);
        let error =
            extract_scanned_for_generation(&store, &five_python_files(), None, Some(&cancel))
                .expect_err("a pre-cancelled build must not return extractions");
        assert!(error.is::<devmap_extract::BuildCancelled>(), "{error:#}");
    }

    static WORKERS: std::sync::Mutex<Vec<std::thread::ThreadId>> =
        std::sync::Mutex::new(Vec::new());

    /// An extractor that takes long enough for every idle worker to join in,
    /// and records which threads ran it.
    fn slow_recording_extractor(path: &str, source: &str) -> Extraction {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let id = std::thread::current().id();
        let mut seen = WORKERS.lock().unwrap();
        if !seen.contains(&id) {
            seen.push(id);
        }
        drop(seen);
        extract_file(path, source)
    }

    /// PLAN B12 and N9: the extraction pass runs on a pool sized from the
    /// host's cores, with no fixed ceiling. The Python capped it at
    /// `min(4, cpu_count() // 2)`, so a 12-core host used four.
    ///
    /// The whole extraction pass is rayon's global pool, so two facts pin it:
    /// the pool is as wide as the host (N9), and a build over enough slow files
    /// actually runs them on that many distinct workers (B12). Scaling is
    /// observed as worker threads reached, not as wall time, which load on a
    /// shared machine would turn into noise.
    #[test]
    fn b12_n9_extraction_saturates_every_core_with_no_fixed_ceiling() {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let configured = std::env::var("RAYON_NUM_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|threads| *threads > 0);
        let expected = configured.unwrap_or(cores);

        WORKERS.lock().unwrap().clear();
        let mut scanned = devmap_extract::ScannedTree::default();
        for index in 0..(expected * 8).max(32) {
            scanned.sources.push((
                format!("f{index}.py"),
                format!("def f{index}():\n    return {index}\n"),
            ));
        }
        let store = Store::open_in_memory().unwrap();
        extract_scanned_with_progress(
            &store,
            &scanned,
            None,
            CacheAdmission::AtGenerationCommit,
            BuildControl {
                extractor: slow_recording_extractor,
                ..BuildControl::default()
            },
        )
        .expect("extraction");
        // Asked after the build: querying the global pool first would create it
        // at the default width and hide anything the build itself configures.
        assert_eq!(
            rayon::current_num_threads(),
            expected,
            "the extraction pool must be as wide as the host: no ceiling below {expected}"
        );
        let used = WORKERS.lock().unwrap().len();
        assert_eq!(
            used,
            expected,
            "{} files ran on {used} workers of a {expected}-wide pool",
            scanned.sources.len()
        );

        // The pass builds extractions for the generation to commit; it must not
        // admit them to the cache first (that is the generation's own write).
        for (path, source) in scanned.sources.iter().take(4) {
            let key = CacheKey::for_source(detect_language(Path::new(path)), source);
            assert!(
                store.try_get_cached_extraction(&key).unwrap().is_none(),
                "{path} was admitted to the cache before its generation committed"
            );
        }

        // The production entry point is that same pass: one extraction per
        // scanned file, in scan order, for every file.
        let produced = extract_scanned_for_generation(&store, &scanned, None, None)
            .expect("the generation entry point extracts");
        let produced_paths: Vec<&str> = produced.iter().map(|e| e.file_path.as_str()).collect();
        let scanned_paths: Vec<&str> = scanned.sources.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(produced_paths, scanned_paths);
    }

    fn save_extractions(store: &Store, extractions: &[Extraction]) {
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(extractions);
        let resolution = resolver.resolve_all(extractions).expect("resolve");
        let analysis = devmap_analyze::analyze(extractions, &resolution);
        store
            .save_generation(extractions, &resolution, &analysis)
            .expect("save generation");
    }

    #[test]
    fn prose_and_data_files_hit_cache_on_warm_builds_while_unavailable_failures_miss() {
        let mut scanned = devmap_extract::ScannedTree::default();
        scanned
            .sources
            .push(("README.md".into(), "# Guide\n\nDetails.\n".into()));
        scanned
            .sources
            .push(("config.json".into(), "{\"enabled\": true}\n".into()));
        scanned
            .sources
            .push(("settings.yaml".into(), "enabled: true\n".into()));
        scanned
            .sources
            .push(("Cargo.toml".into(), "[package]\nname = \"demo\"\n".into()));
        scanned
            .sources
            .push(("broken.ipynb".into(), "not json".into()));

        // Production AtGenerationCommit path: cold build -> save_generation -> warm build.
        let store = Store::open_in_memory().unwrap();
        let cold_progress = devmap_extract::progress::FileProgress::default();
        let cold = extract_scanned_for_generation(&store, &scanned, Some(&cold_progress), None)
            .expect("cold extraction");
        let cold_snapshot = cold_progress.snapshot();
        assert_eq!(cold_snapshot.cache_hits, 0);
        assert_eq!(cold_snapshot.failed, 1);
        for ext in &cold[..4] {
            assert!(
                matches!(
                    ext.engine,
                    devmap_extract::model::ExtractionEngine::NotApplicable { .. }
                ),
                "{} expected NotApplicable engine, got {:?}",
                ext.file_path,
                ext.engine
            );
            assert!(
                matches!(ext.parse_outcome, ParseOutcome::Skipped { .. }),
                "{} expected Skipped outcome, got {:?}",
                ext.file_path,
                ext.parse_outcome
            );
        }
        assert!(matches!(
            cold[4].engine,
            devmap_extract::model::ExtractionEngine::Unavailable { .. }
        ));
        assert!(matches!(cold[4].parse_outcome, ParseOutcome::Failed { .. }));

        save_extractions(&store, &cold);

        let warm_progress = devmap_extract::progress::FileProgress::default();
        let warm = extract_scanned_for_generation(&store, &scanned, Some(&warm_progress), None)
            .expect("warm extraction");
        let warm_snapshot = warm_progress.snapshot();
        assert!(warm_snapshot.valid);
        assert_eq!(warm_snapshot.completed, 5);
        assert_eq!(
            warm_snapshot.cache_hits, 4,
            "all four prose/data files must hit cache on warm build"
        );
        assert_eq!(
            warm_snapshot.failed, 1,
            "malformed notebook must still miss cache and count as failed"
        );
        assert_eq!(warm.len(), 5);

        // Immediate cache admission path also admits prose/data files and rejects Failed.
        let immediate_store = Store::open_in_memory().unwrap();
        let first_progress = devmap_extract::progress::FileProgress::default();
        extract_scanned_cached_with_progress(&immediate_store, &scanned, Some(&first_progress))
            .expect("first immediate pass");
        assert_eq!(first_progress.snapshot().cache_hits, 0);

        let second_progress = devmap_extract::progress::FileProgress::default();
        extract_scanned_cached_with_progress(&immediate_store, &scanned, Some(&second_progress))
            .expect("second immediate pass");
        let second_snapshot = second_progress.snapshot();
        assert_eq!(second_snapshot.cache_hits, 4);
        assert_eq!(second_snapshot.failed, 1);
    }

    #[test]
    fn byte_identical_twins_both_hit_cache_after_generation_commit() {
        let mut scanned = devmap_extract::ScannedTree::default();
        let shared_py = "def shared():\n    return 42\n";
        let shared_md = "# Shared README\n";
        scanned
            .sources
            .push(("pkg/alpha.py".into(), shared_py.into()));
        scanned
            .sources
            .push(("pkg/beta.py".into(), shared_py.into()));
        scanned.sources.push(("docs/a.md".into(), shared_md.into()));
        scanned.sources.push(("docs/b.md".into(), shared_md.into()));

        let store = Store::open_in_memory().unwrap();
        let cold =
            extract_scanned_for_generation(&store, &scanned, None, None).expect("cold extraction");
        save_extractions(&store, &cold);

        let warm_progress = devmap_extract::progress::FileProgress::default();
        let warm = extract_scanned_with_progress(
            &store,
            &scanned,
            Some(&warm_progress),
            CacheAdmission::AtGenerationCommit,
            BuildControl {
                extractor: |path, _| panic!("twin {path} must hit cache without re-extracting"),
                ..BuildControl::default()
            },
        )
        .expect("warm extraction");

        let snapshot = warm_progress.snapshot();
        assert!(snapshot.valid);
        assert_eq!(snapshot.completed, 4);
        assert_eq!(snapshot.cache_hits, 4);
        assert_eq!(snapshot.failed, 0);
        let paths: Vec<&str> = warm.iter().map(|e| e.file_path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["pkg/alpha.py", "pkg/beta.py", "docs/a.md", "docs/b.md"]
        );
    }
}
