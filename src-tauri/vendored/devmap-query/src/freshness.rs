//! The three freshness digests a repo map carries, computed by the kernel.
//!
//! `generated_head`, `indexed_hash` and `content_fingerprint` are the fields
//! `RepoMapper.map_is_stale` compares to decide whether `dev map` needs to run
//! again. They used to be computed in Python and handed to `devmap manifest` as
//! flags, which cost a `git ls-files` pass and a `stat` walk in the interpreter
//! on every hook invocation — the second time the same tree had just been
//! enumerated, because the build in front of it had already walked it.
//!
//! This module is a deliberate transcription of the Python
//! `RepoMapper.get_git_files` / `_files_fingerprint` / `_content_fingerprint`
//! and `indexing.graph.build.content_fingerprint`, down to the `\0` separator,
//! the `c2:` scheme prefix and the `(size, mtime_ns, ctime_ns)` memo key. The
//! Python package is retired, so the kernel is the only producer and the only
//! reader: `tests/freshness_parity.rs`, which compared the two over a real tree
//! and printed SKIPPED (passing) once no interpreter could import `devcouncil`,
//! was deleted rather than left to report ok without running. The scheme is
//! pinned by `digest.rs`'s published test vectors and by the inventory tests.
//!
//! **Only the git path is implemented.** Python falls back to an `os.walk` when
//! git cannot answer, and that fallback stays the Python side's: a second
//! transcription of a *different* enumeration is where the two would silently
//! disagree, and the case it serves — a project that is not a git repository —
//! has no performance problem to solve. When git cannot answer, this module
//! reports `InventorySource::Unavailable` and computes nothing, and the caller
//! leaves the stamping to Python exactly as before.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use devmap_extract::subprocess::{self, run_bounded, Bounds};
use serde::{Deserialize, Serialize};

use crate::digest::sha1_hex;
use crate::stat_memo::{read_bounded, stat_key};

/// Bumped whenever the digest algorithm changes: a fingerprint stamped under an
/// older scheme must never compare equal to one computed under a newer one, and
/// `load_content_cache` ignores memos written under older schemes (such as
/// legacy `"c2"` BLAKE2b caches).
pub const CONTENT_SCHEME: &str = "c3";

/// Ceiling on the memo this module will read back.
///
/// One entry is a repository-relative path, a `size:mtime:ctime` key and a
/// 32-character digest — call it 150 bytes, so this admits roughly 450,000
/// files against an [`InventoryLimits::max_indexed_files`] default of 50,000.
/// The two have to stay in that order: a ceiling below what the writer can
/// produce is a memo that writes files it will not read, which never hits and
/// never says why. Past the ceiling the memo reads as absent, which costs a
/// rehash and never a wrong answer. Unbounded, a memo something else had grown
/// would be read into memory whole on a path whose entire purpose is cheapness.
const MAX_CONTENT_CACHE_BYTES: u64 = 64 << 20;

/// `(include_untracked, max_indexed_files)` — `RepoMapper._inventory_limits`.
///
/// Supplied by the caller rather than read from `.devcouncil/config.yaml`: the
/// two values live in a YAML document with the project's whole configuration in
/// it, and a hand-rolled reader for two scalars would be a second, weaker parser
/// whose disagreements with the real one show up as a silently different file
/// set. The defaults are the same defaults `_inventory_limits` falls back to
/// when the config cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InventoryLimits {
    pub include_untracked: bool,
    pub max_indexed_files: usize,
}

impl Default for InventoryLimits {
    fn default() -> Self {
        Self {
            include_untracked: true,
            max_indexed_files: 50_000,
        }
    }
}

/// Where an inventory came from, so a caller can tell "git said this" from
/// "git could not be asked".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InventorySource {
    Git,
    /// git is absent, failed, or this is not a repository. The reason travels
    /// with it: a caller that cannot enumerate must say why, not answer with an
    /// empty list.
    Unavailable(String),
}

/// The indexed file inventory, plus what it had to drop to stay bounded.
#[derive(Debug, Clone)]
pub struct Inventory {
    /// Sorted, repository-relative, forward-slashed.
    pub files: Vec<String>,
    pub source: InventorySource,
    /// `Some(total_before_cap)` when `max_indexed_files` bit. Carried rather
    /// than logged away: a capped inventory fingerprints a subset of the tree,
    /// and a caller comparing that fingerprint deserves to know it is one.
    pub capped_from: Option<usize>,
}

impl Inventory {
    pub fn is_available(&self) -> bool {
        matches!(self.source, InventorySource::Git)
    }
}

/// The three digests, each `None` when it could not be computed.
///
/// `None` is not `""`: an empty `indexed_hash` written as though it were a
/// result is exactly the confusion the artifacts' `unavailable` markers exist to
/// prevent, and `map_is_stale` treats an empty stamp as "no check performed".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshnessDigests {
    pub generated_head: Option<String>,
    pub indexed_hash: Option<String>,
    pub content_fingerprint: Option<String>,
    /// When the inventory exceeded `max_indexed_files`, the uncapped file
    /// count. Any capped digest is incomplete and must never be read as fresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inventory_capped_from: Option<usize>,
    /// Why the digests are absent, or why a capped inventory cannot prove freshness.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unavailable_reason: String,
}

/// `git rev-parse HEAD`, or the empty string when it cannot be answered.
///
/// Empty rather than an error, matching `RepoMapper._git_head`: a repository
/// with no commits still gets a usable map, and staleness then rests on the two
/// fingerprints.
pub fn git_head(root: &Path) -> String {
    git_head_with_program(OsStr::new("git"), root)
}

/// Wall clock allowed for `git rev-parse HEAD`: the same constant the store
/// applies to its own `HEAD` sentinel, re-exported so the two cannot drift.
pub use devmap_extract::subprocess::GIT_HEAD_DEADLINE;

/// Wall clock allowed for one `git ls-files` pass. Generous: the listing is
/// the whole tracked tree, and a monorepo's is seconds, not milliseconds.
pub const GIT_LS_FILES_DEADLINE: Duration = Duration::from_secs(30);

/// Bytes of `git ls-files -z` output kept. A listing past this is refused as
/// incomplete rather than hashed as if it were the tree — a fingerprint of a
/// prefix would report a stale map fresh.
pub const GIT_LS_FILES_OUTPUT_CAP: usize = 64 * 1024 * 1024;

/// [`git_head`] with the program named, so a test can stand a script in for it.
#[doc(hidden)]
pub fn git_head_with_program(program: &OsStr, root: &Path) -> String {
    let Ok(mut command) = subprocess::git_with_program(program, root, ["rev-parse", "HEAD"]) else {
        // No git this process may run against root: "cannot be answered".
        return String::new();
    };
    let bounds = Bounds {
        deadline: GIT_HEAD_DEADLINE,
        stdout_cap: 4096,
        stderr_cap: 4096,
    };
    match run_bounded(&mut command, bounds) {
        Ok(captured) if captured.status.success() && !captured.stdout_truncated => {
            captured.stdout_lossy().trim().to_string()
        }
        // Not a repository, no commits, no git, or a git that stalled past
        // the deadline: all "cannot be answered", per the contract above.
        Ok(_) | Err(_) => String::new(),
    }
}

/// Whether `path` is excluded from the indexable inventory.
///
/// Delegates directly to `devmap_extract::repo_relative_key` and
/// `devmap_extract::languages::is_indexable_source` so freshness and discovery
/// cannot drift on `vendor/`, `tmp`/`temp`, generated suffixes, or state dirs.
pub fn is_runtime_or_generated_file(path: &str) -> bool {
    let Ok(normalized) = devmap_extract::repo_relative_key(path) else {
        return true;
    };
    !devmap_extract::languages::is_indexable_source(&normalized)
}

pub(crate) fn ls_files(
    program: &OsStr,
    root: &Path,
    flags: &[&str],
) -> Result<Vec<String>, String> {
    let args = ["ls-files", "-z"].iter().chain(flags);
    let mut command = subprocess::git_with_program(program, root, args)
        .map_err(|failure| format!("git ls-files {}: {failure}", flags.join(" ")))?;
    let bounds = Bounds {
        deadline: GIT_LS_FILES_DEADLINE,
        stdout_cap: GIT_LS_FILES_OUTPUT_CAP,
        stderr_cap: 4096,
    };
    let captured = run_bounded(&mut command, bounds)
        .map_err(|failure| format!("git ls-files {}: {failure}", flags.join(" ")))?;
    if !captured.status.success() {
        return Err(format!(
            "git ls-files {} exited {}: {}",
            flags.join(" "),
            captured.status.code().unwrap_or(-1),
            captured.stderr_trimmed()
        ));
    }
    if captured.stdout_truncated {
        // A prefix of the tree fingerprints as a different tree, and a map
        // compared against it would read stale as fresh. Refused by name.
        return Err(format!(
            "git ls-files {} produced more than {} bytes; the listing is \
             incomplete and was not fingerprinted",
            flags.join(" "),
            GIT_LS_FILES_OUTPUT_CAP
        ));
    }
    // `-z` so non-ASCII paths arrive unquoted; lossy decoding matches the
    // Python reader's `errors="replace"`, so a path neither side can decode
    // still hashes to the same string on both.
    //
    // Entries are git's own spelling, which is `/`-separated on every host,
    // and are passed through verbatim. Folding `\` here turned a Unix name
    // `src/a\b.py` into the real `src/a/b.py`, so the inventory listed that
    // path twice; whether such a name is keyable is decided once, by
    // `devmap_extract::repo_relative_key` in `is_runtime_or_generated_file`.
    Ok(captured
        .stdout_lossy()
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect())
}

/// `RepoMapper._keep`: the paths git listed that the map can actually cover.
///
/// Three filters, cheapest first, and the order is only about cost — each one
/// excludes, so the set they leave is the same whichever way round they run.
///
/// The middle one is the one that has to be here rather than in
/// `is_runtime_or_generated_file`: that predicate is a pure function of a path
/// string, and whether a directory carries a `CACHEDIR.TAG` can only be answered
/// by opening it. Discovery already prunes tagged directories whole
/// (`devmap_extract::collect_sources_with_report`), so a file inside one is
/// never indexed, never queued, and can never affect an answer the map gives —
/// while counting it here moved `content_fingerprint` on every write a build
/// made into its own cache, and the map then read stale on files it had
/// deliberately declined to index. `--if-stale`, `--watch` and `verify` rebuilt
/// forever without converging.
///
/// A cache that *is* gitignored never reaches this: `git ls-files` does not list
/// it. The gap is a tagged cache no ignore rule happens to cover — measured on
/// this workspace, `rust/.gitignore` carries `/target/`, which does not
/// match the `target-lane*` directories beside it, and 8,252 of the 9,654 paths
/// the old rule kept came from them. Dropping them took `inventory()` on this
/// repository from 2.33s to 0.75s, because a path ruled out here never pays for
/// its `stat`.
///
/// [`NotRepoRelative`] excludes too. `git ls-files` run at the root of a work
/// tree cannot emit an absolute path or one carrying `..`, so this is a
/// contract, not a live branch — but a path no ancestor of which could be
/// opened is a path that was *not* evaluated, and letting it through would make
/// it indistinguishable from one that was evaluated and cleared. Discovery
/// cannot index a path outside the root either way.
///
/// [`NotRepoRelative`]: devmap_extract::CacheVerdict::NotRepoRelative
fn keep_indexable(
    root: &Path,
    policy: &devmap_extract::PathPolicy,
    caches: &mut devmap_extract::CacheDirectoryCache,
    paths: Vec<String>,
) -> Result<Vec<String>, String> {
    let mut kept = Vec::new();
    for path in paths {
        let Ok(normalized) = devmap_extract::repo_relative_key(&path) else {
            continue;
        };
        if !policy.evaluate(&normalized).is_indexable() {
            continue;
        }
        match caches.tagged_ancestor(root, &path) {
            devmap_extract::CacheVerdict::Unreadable { directory, reason } => {
                return Err(format!("cannot examine {directory}/CACHEDIR.TAG: {reason}"))
            }
            devmap_extract::CacheVerdict::Outside => {}
            _ => continue,
        }
        kept.push(path);
    }
    Ok(kept
        .into_iter()
        .filter(|path| {
            // A tracked symlink whose target resolves outside the repository is
            // the second shape of the disagreement this function exists to
            // close. `git ls-files` lists it — it is an ordinary mode-120000
            // entry — and the `is_file()` below follows it, so the inventory
            // counted a path discovery refuses (`DiscoverySkipReason::
            // EscapesRoot`) and hashed bytes the map does not describe.
            // Measured before this line: editing a file *outside* the
            // repository, through an in-tree symlink, moved the repository's
            // content fingerprint from `c2:496ee980…` to `c2:8bcb1a2b…` while
            // `devmap build` reported `files_indexed: 1,
            // discovery_refused_files: 1`.
            //
            // Through `devmap_extract::escapes_root` rather than a second
            // containment test here, for the reason the cache check above is
            // shared: two implementations of one rule is how the two walks come
            // to disagree again.
            if devmap_extract::escapes_root(root, &root.join(path)).is_some() {
                return false;
            }
            // Index entries whose working-tree file was deleted but not staged
            // are skipped, exactly as `_keep` does. Last because it is a `stat`
            // per surviving path, and the filters above have already dropped the
            // bulk of a tree whose build output is not ignored.
            root.join(path).is_file()
        })
        .collect())
}

/// `RepoMapper.get_git_files`, git path only.
pub fn inventory(root: &Path, limits: InventoryLimits) -> Inventory {
    inventory_with_program(OsStr::new("git"), root, limits)
}

/// [`inventory`] with the program named, so a test can stand a script in for it.
#[doc(hidden)]
pub fn inventory_with_program(program: &OsStr, root: &Path, limits: InventoryLimits) -> Inventory {
    // One memo for both `ls-files` passes: the tagged-ancestor lookup costs one
    // `open` per *distinct directory* rather than one per path, and it stops at
    // the first tagged prefix — so a cache directory holding 50,000 files is
    // opened once and its contents are never probed at all.
    let policy = devmap_extract::PathPolicy::for_root(root);
    let mut caches = devmap_extract::CacheDirectoryCache::default();
    let mut keep = |paths: Vec<String>| keep_indexable(root, &policy, &mut caches, paths);

    let tracked = match ls_files(program, root, &["--cached"]).and_then(&mut keep) {
        Ok(paths) => paths,
        Err(reason) => {
            return Inventory {
                files: Vec::new(),
                source: InventorySource::Unavailable(reason),
                capped_from: None,
            }
        }
    };
    let untracked = if limits.include_untracked {
        match ls_files(program, root, &["--others", "--exclude-standard"]).and_then(&mut keep) {
            Ok(paths) => {
                let tracked_set: std::collections::HashSet<&str> =
                    tracked.iter().map(String::as_str).collect();
                paths
                    .into_iter()
                    .filter(|path| !tracked_set.contains(path.as_str()))
                    .collect()
            }
            Err(reason) => {
                return Inventory {
                    files: Vec::new(),
                    source: InventorySource::Unavailable(reason),
                    capped_from: None,
                }
            }
        }
    } else {
        Vec::new()
    };

    let (files, capped_from) = cap_inventory(tracked, untracked, limits.max_indexed_files);
    Inventory {
        files,
        source: InventorySource::Git,
        capped_from,
    }
}

/// `RepoMapper._cap_inventory`: bound the inventory, dropping untracked first.
///
/// git lists both sets in path order and UTF-8 byte order agrees with code-point
/// order, so truncating before the sort cuts the same entries Python's
/// `sorted(tracked[:max])` cuts.
fn cap_inventory(
    tracked: Vec<String>,
    untracked: Vec<String>,
    max_indexed_files: usize,
) -> (Vec<String>, Option<usize>) {
    let max_files = max_indexed_files.max(1);
    let total = tracked.len() + untracked.len();
    if total <= max_files {
        let mut files = tracked;
        files.extend(untracked);
        files.sort();
        return (files, None);
    }
    if tracked.len() >= max_files {
        let mut files = tracked;
        files.truncate(max_files);
        files.sort();
        return (files, Some(total));
    }
    let room = max_files - tracked.len();
    let mut files = tracked;
    files.extend(untracked.into_iter().take(room));
    files.sort();
    (files, Some(total))
}

/// `RepoMapper._files_fingerprint`: SHA-1 over the sorted paths, newline joined.
pub fn files_fingerprint(files: &[String]) -> String {
    let mut sorted: Vec<&str> = files.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    sha1_hex(sorted.join("\n").as_bytes())
}

/// One memo entry: `[stat key, digest]`, the shape Python persists.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ContentCache {
    scheme: String,
    entries: BTreeMap<String, Vec<String>>,
}

/// Where the content-hash memo lives for `root`.
///
/// Resolved through `devmap_extract::paths` rather than hardcoded, so it lands
/// in the *same* state directory as the store this build writes. Two memos of
/// one computation — one under `.devcouncil/`, one under `.devmap/` — is how the
/// two implementations come to disagree about which digest belongs to which stat
/// key. It stays advisory in both directions: an absent, unreadable or
/// foreign-scheme cache costs a rehash and nothing else.
fn content_cache_path(root: &Path) -> PathBuf {
    devmap_extract::paths::content_cache_path(root)
}

fn load_content_cache(root: &Path) -> BTreeMap<String, Vec<String>> {
    let Some(text) = read_bounded(&content_cache_path(root), MAX_CONTENT_CACHE_BYTES) else {
        return BTreeMap::new();
    };
    let Ok(cache) = serde_json::from_str::<ContentCache>(&text) else {
        return BTreeMap::new();
    };
    if cache.scheme != CONTENT_SCHEME {
        return BTreeMap::new();
    }
    cache.entries
}

fn save_content_cache(root: &Path, entries: &BTreeMap<String, Vec<String>>) {
    let path = content_cache_path(root);
    let payload = ContentCache {
        scheme: CONTENT_SCHEME.to_string(),
        entries: entries.clone(),
    };
    // Python appends a trailing newline; matching it keeps the file
    // byte-identical whichever side last wrote it, which is one less spurious
    // diff for anyone looking at the tree.
    let Ok(mut text) = serde_json::to_string(&payload) else {
        return;
    };
    text.push('\n');
    if std::fs::create_dir_all(path.parent().unwrap_or(Path::new("."))).is_err() {
        return;
    }
    // Through the artifact writer so a crashed process cannot leave a partial
    // memo for the next run to read as authoritative.
    let _ = crate::artifacts::write_atomic(&path, text.as_bytes());
}

fn file_digest(path: &Path) -> std::io::Result<String> {
    let file = std::fs::File::open(path)?;
    let hash = devmap_extract::source_identity_reader(file)?;
    Ok(format!("{hash:016x}"))
}

/// `"c3:" + sha1` over sorted `"{rel}\0{digest}"` lines, where each per-file
/// digest is the 16-hex 64-bit `source_identity` hash memoised behind a stat
/// key.
///
/// `persist_cache=false` reads the memo and never writes it, for callers that
/// must not modify the project.
pub fn content_fingerprint(root: &Path, files: &[String], persist_cache: bool) -> String {
    let cache = load_content_cache(root);
    let mut entries: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut lines: Vec<String> = Vec::with_capacity(files.len());
    let mut recomputed = false;

    let mut sorted: Vec<&str> = files.iter().map(String::as_str).collect();
    sorted.sort_unstable();

    for rel in sorted {
        let path = root.join(rel);
        let Ok(meta) = std::fs::metadata(&path) else {
            // Distinct from every real digest, and stable while it stays gone.
            lines.push(format!("{rel}\0-"));
            continue;
        };
        let key = stat_key(&meta);
        let digest = match cache.get(rel) {
            Some(cached) if cached.len() == 2 && cached[0] == key => cached[1].clone(),
            _ => match file_digest(&path) {
                Ok(digest) => {
                    recomputed = true;
                    digest
                }
                Err(_) => {
                    lines.push(format!("{rel}\0-"));
                    continue;
                }
            },
        };
        entries.insert(rel.to_string(), vec![key, digest.clone()]);
        lines.push(format!("{rel}\0{digest}"));
    }

    if persist_cache && (recomputed || entries.keys().ne(cache.keys())) {
        save_content_cache(root, &entries);
    }
    format!("{CONTENT_SCHEME}:{}", sha1_hex(lines.join("\n").as_bytes()))
}

/// Content fingerprint computed directly from a persisted generation's stored
/// `(path, content_hash)` table (`generation_files JOIN paths`).
pub fn generation_content_fingerprint(file_hashes: &BTreeMap<String, u64>) -> String {
    let lines: Vec<String> = file_hashes
        .iter()
        .map(|(rel, hash)| format!("{rel}\0{hash:016x}"))
        .collect();
    format!("{CONTENT_SCHEME}:{}", sha1_hex(lines.join("\n").as_bytes()))
}

/// All three digests from one snapshot of the tree.
///
/// One snapshot on purpose: a field written by one rule and read by another is
/// worse than none at all, because it can read fresh when it is not.
/// A capped inventory records `inventory_capped_from` and a non-empty
/// `unavailable_reason` so a partial snapshot is never reported as fresh.
pub fn compute(root: &Path, limits: InventoryLimits, persist_cache: bool) -> FreshnessDigests {
    let inventory = inventory(root, limits);
    match &inventory.source {
        InventorySource::Unavailable(reason) => FreshnessDigests {
            unavailable_reason: format!("git file inventory unavailable: {reason}"),
            ..Default::default()
        },
        InventorySource::Git => {
            let unavailable_reason = inventory
                .capped_from
                .map(|total| {
                    format!(
                        "inventory capped at {} of {total} files; a partial fingerprint is never fresh",
                        inventory.files.len()
                    )
                })
                .unwrap_or_default();
            FreshnessDigests {
                generated_head: Some(git_head(root)).filter(|head| !head.is_empty()),
                indexed_hash: Some(files_fingerprint(&inventory.files)),
                content_fingerprint: Some(content_fingerprint(
                    root,
                    &inventory.files,
                    persist_cache,
                )),
                inventory_capped_from: inventory.capped_from,
                unavailable_reason,
            }
        }
    }
}

/// Freshness digests derived from the generation's own persisted file table
/// (`stored path + content_hash`), rather than re-walking git with independent
/// exclusion rules.
pub fn compute_from_generation(
    root: &Path,
    file_hashes: &BTreeMap<String, u64>,
    limits: InventoryLimits,
) -> FreshnessDigests {
    let max_files = limits.max_indexed_files.max(1);
    let total = file_hashes.len();
    let inventory_capped_from = (total > max_files).then_some(total);
    let kept: BTreeMap<String, u64> = file_hashes
        .iter()
        .take(max_files)
        .map(|(path, hash)| (path.clone(), *hash))
        .collect();
    let paths: Vec<String> = kept.keys().cloned().collect();
    let unavailable_reason = inventory_capped_from
        .map(|uncapped| {
            format!(
                "inventory capped at {} of {uncapped} files; a partial fingerprint is never fresh",
                paths.len()
            )
        })
        .unwrap_or_default();
    FreshnessDigests {
        generated_head: Some(git_head(root)).filter(|head| !head.is_empty()),
        indexed_hash: Some(files_fingerprint(&paths)),
        content_fingerprint: Some(generation_content_fingerprint(&kept)),
        inventory_capped_from,
        unavailable_reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_paths_delegate_to_discovery_indexability() {
        for path in [
            "src/__pycache__/x.pyc",
            "a/b.pyc",
            "node_modules/left-pad/index.js",
            ".venv/lib/python3.12/site.py",
            "dist/bundle.js",
            "build/out.o",
            "target/release/devmap",
            "vendor/grammars/cobol/parser.c",
            "vendor/blob.bin",
            "assets/logo.PNG",
            ".devmap/codeintel/devmap.sqlite",
            ".devcouncil/repo_map.json",
            "src/graph/build/x.py",
        ] {
            assert!(
                is_runtime_or_generated_file(path),
                "{path} must be excluded"
            );
        }
        for path in [
            "src/devcouncil/indexing/graph/build.py",
            "rust/devmap-query/src/freshness.rs",
            "vendor/lib.go",
            "src/tmpfile.py",
            "src/temp_thing.py",
        ] {
            assert!(!is_runtime_or_generated_file(path), "{path} must be kept");
        }
    }

    #[test]
    fn compute_from_generation_uses_file_table_and_marks_capped_inventory_not_fresh() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-gen-freshness-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let mut table = BTreeMap::new();
        table.insert("src/a.py".to_string(), 101u64);
        table.insert("vendor/lib.go".to_string(), 202u64);

        let base = compute_from_generation(&dir, &table, InventoryLimits::default());
        assert_eq!(base.inventory_capped_from, None);
        assert!(base.unavailable_reason.is_empty());

        let mut modified_vendor = table.clone();
        modified_vendor.insert("vendor/lib.go".to_string(), 303u64);
        let moved = compute_from_generation(&dir, &modified_vendor, InventoryLimits::default());
        assert_eq!(moved.indexed_hash, base.indexed_hash);
        assert_ne!(moved.content_fingerprint, base.content_fingerprint);

        let capped = compute_from_generation(
            &dir,
            &table,
            InventoryLimits {
                include_untracked: true,
                max_indexed_files: 1,
            },
        );
        assert_eq!(capped.inventory_capped_from, Some(2));
        assert!(
            capped.unavailable_reason.contains("capped"),
            "{}",
            capped.unavailable_reason
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// On Unix `\` is a byte of a name, so `src\a.py` is one file at the root
    /// that discovery refuses (`devmap_extract::repo_relative_key`). Folded, it
    /// read as `src/a.py` and was kept as indexable source.
    #[cfg(unix)]
    #[test]
    fn a_name_discovery_refuses_is_never_part_of_the_inventory() {
        assert!(
            is_runtime_or_generated_file("src\\a.py"),
            "a backslash name is refused by discovery, so the inventory excludes it"
        );
        assert!(!is_runtime_or_generated_file("src/a.py"));
    }

    #[test]
    fn the_inventory_cap_drops_untracked_first_and_says_it_capped() {
        let tracked: Vec<String> = (0..5).map(|index| format!("t{index}.py")).collect();
        let untracked: Vec<String> = (0..5).map(|index| format!("u{index}.py")).collect();

        let (all, capped) = cap_inventory(tracked.clone(), untracked.clone(), 10);
        assert_eq!(all.len(), 10);
        assert_eq!(capped, None);

        let (partial, capped) = cap_inventory(tracked.clone(), untracked.clone(), 7);
        assert_eq!(capped, Some(10));
        assert!(partial
            .iter()
            .all(|path| path.starts_with('t') || ["u0.py", "u1.py"].contains(&path.as_str())));
        assert_eq!(partial.len(), 7);

        let (tracked_only, capped) = cap_inventory(tracked, untracked, 3);
        assert_eq!(capped, Some(10));
        assert_eq!(tracked_only, vec!["t0.py", "t1.py", "t2.py"]);

        // `max(1)`, as Python does: a zero cap must still return something
        // rather than fingerprint an empty tree as though it were the whole one.
        let (one, _) = cap_inventory(vec!["a.py".into()], vec!["b.py".into()], 0);
        assert_eq!(one, vec!["a.py"]);
    }

    #[test]
    fn the_files_fingerprint_is_sha1_over_the_sorted_newline_joined_paths() {
        let files = vec!["b.py".to_string(), "a.py".to_string()];
        assert_eq!(files_fingerprint(&files), sha1_hex(b"a.py\nb.py"));
        // Order of the input must not reach the digest.
        let reversed = vec!["a.py".to_string(), "b.py".to_string()];
        assert_eq!(files_fingerprint(&files), files_fingerprint(&reversed));
    }

    #[test]
    fn a_missing_file_fingerprints_as_a_dash_and_stays_stable() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-freshness-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("present.py"), b"x = 1\n").unwrap();
        let files = vec!["present.py".to_string(), "gone.py".to_string()];

        let first = content_fingerprint(&dir, &files, false);
        let second = content_fingerprint(&dir, &files, false);
        assert_eq!(first, second, "an absent file must not move the digest");
        assert!(first.starts_with("c3:"), "{first}");

        // The digest is over bytes, so a byte-identical rewrite must not move
        // it even though it moves mtime and ctime.
        std::fs::write(dir.join("present.py"), b"x = 1\n").unwrap();
        assert_eq!(content_fingerprint(&dir, &files, false), first);
        std::fs::write(dir.join("present.py"), b"x = 2\n").unwrap();
        assert_ne!(content_fingerprint(&dir, &files, false), first);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unavailable_inventory_computes_no_digest_and_says_why() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-freshness-nogit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // A directory that is not a work tree. `git ls-files` exits non-zero
        // there, and the answer must be "could not be computed", never an empty
        // inventory fingerprinted as though the repository held no files.
        let digests = compute(&dir, InventoryLimits::default(), false);
        if digests.unavailable_reason.is_empty() {
            // A developer machine whose temp directory happens to sit inside a
            // repository would make this vacuous; skip rather than assert a
            // condition the environment decides.
            eprintln!("skipped: {} is inside a git work tree", dir.display());
        } else {
            assert_eq!(digests.indexed_hash, None);
            assert_eq!(digests.content_fingerprint, None);
            assert!(
                digests.unavailable_reason.contains("git file inventory"),
                "{}",
                digests.unavailable_reason
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_fingerprint_matches_generation_content_fingerprint_and_ignores_legacy_c2_cache() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-freshness-parity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let a_bytes = b"def alpha():\n    return 1\n";
        let b_bytes = b"def beta():\n    return 2\n";
        std::fs::write(dir.join("src/a.py"), a_bytes).unwrap();
        std::fs::write(dir.join("src/b.py"), b_bytes).unwrap();

        // Seed a legacy c2 cache entry with bogus 32-hex Blake2b digests and
        // matching stat keys; load_content_cache must ignore it under c3.
        let cache_path = content_cache_path(&dir);
        std::fs::create_dir_all(cache_path.parent().unwrap()).unwrap();
        let a_key = stat_key(&std::fs::metadata(dir.join("src/a.py")).unwrap());
        let b_key = stat_key(&std::fs::metadata(dir.join("src/b.py")).unwrap());
        let legacy = serde_json::json!({
            "scheme": "c2",
            "entries": {
                "src/a.py": [a_key, "00000000000000000000000000000000"],
                "src/b.py": [b_key, "ffffffffffffffffffffffffffffffff"],
            }
        });
        std::fs::write(&cache_path, serde_json::to_string(&legacy).unwrap()).unwrap();

        let files = vec!["src/a.py".to_string(), "src/b.py".to_string()];
        let from_disk = content_fingerprint(&dir, &files, false);

        let mut file_hashes = BTreeMap::new();
        file_hashes.insert(
            "src/a.py".to_string(),
            devmap_extract::source_identity_bytes(a_bytes),
        );
        file_hashes.insert(
            "src/b.py".to_string(),
            devmap_extract::source_identity_bytes(b_bytes),
        );
        let from_generation = generation_content_fingerprint(&file_hashes);

        assert!(from_disk.starts_with("c3:"), "{from_disk}");
        assert_eq!(
            from_disk, from_generation,
            "content_fingerprint and generation_content_fingerprint must agree on the same bytes"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
