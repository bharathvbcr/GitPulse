// The parsing frontend. Everything below the `parse` gate needs tree-sitter
// and its grammars; everything above it — the model types, language detection,
// go.mod parsing, the ignore rules — does not, and is what a *query* consumer
// actually uses.
pub mod androidmanifest;
pub mod cache;
pub mod clonesig;
#[cfg(feature = "parse")]
mod cmacro;
pub mod deref;
#[cfg(feature = "parse")]
mod entry_names;
// Pure text: the resolver reads Rust function headers with it, and has no tree.
#[cfg(feature = "parse")]
pub mod embedded;
pub mod fallback;
pub mod frameworks;
pub mod gofacts;
pub mod gomod;
pub mod gradle;
#[cfg(feature = "parse")]
pub mod heritage;
#[cfg(feature = "parse")]
pub mod langcalls;
#[cfg(feature = "parse")]
pub(crate) mod langdecl;
pub mod rustsig;
pub mod swifttargets;
// Takes a `tree_sitter::Node` for the same reason `langimports` does, and is
// called from the same seam.
#[cfg(feature = "parse")]
pub mod langfields;
// Every extractor here takes a `tree_sitter::Node`, and the only caller is
// `treesitter::extract_treesitter`, which is itself behind the gate.
#[cfg(feature = "parse")]
pub mod langimports;
pub mod languages;
/// Dedicated reader and Trusted Computing Base boundary auditor for Lean 4 (`.lean`).
pub mod lean;
/// The markup and stylesheet halves of a template, HTML or CSS file.
///
/// Ungated: its stylesheet and text scanners are pure string readers that the
/// `--no-default-features` query build can use, and only the one function that
/// walks a parse tree is behind `parse`.
pub mod markup;
pub mod model;

/// Which characters are escaped wherever outside text is shown to an agent or
/// a terminal. Ungated, and shared by the resolver and the query layer.
pub mod agent_text;

// Where state lives. Below the `parse` gate on purpose: a query-only consumer
// needs to find the store and the artifacts without linking a single grammar.
mod git_metadata;
pub mod paths;
#[cfg(windows)]
pub mod process;
pub mod progress;
pub mod safe_fs;
pub mod secret;
/// The bounded subprocess runner, re-exported at the path its callers have
/// always used by the kernel crates. The implementation lives in `dc-proc`
/// because nothing in this crate uses it, and `dc-verify` and `dc-regress`
/// need the same runner without depending on the kernel — a second copy is
/// the drift this module exists to prevent.
pub use dc_proc as subprocess;
pub use git_metadata::{git_metadata, GitMetadata};
// Needs the grammars: a notebook's cells are reconstructed and then handed to
// the real extractor, so this module is only meaningful with `parse` on.
#[cfg(feature = "parse")]
pub mod notebook;
#[cfg(feature = "parse")]
mod parent_index;
// Python modules loaded by file path. Walks a parse tree, and its one caller is
// `treesitter::extract_treesitter`.
#[cfg(feature = "parse")]
mod pyload;
// The return type a callable writes. Walks a parse tree; its one caller is
// `treesitter::extract_treesitter`.
#[cfg(feature = "parse")]
mod returns;
// The type a Rust local has where its own binder states it. Walks a parse
// tree; its one caller is `treesitter::collect_site_bindings`.
#[cfg(feature = "parse")]
mod literals;
// How a JS/TS module-scope object is built (spread, `Object.assign`, alias).
// Walks a parse tree; its one caller is `treesitter::extract_treesitter`.
#[cfg(feature = "parse")]
mod jsobjects;
// The JVM-family declaration facts (Kotlin, Java, Scala, C#). Walks a parse
// tree; its one caller is `treesitter::extract_treesitter`.
#[cfg(feature = "parse")]
mod jvmfacts;
// The Kotlin declarations the grammar reads as expressions: the loss detector
// and the recovery. Walks a parse tree; its callers are in
// `treesitter::extract_treesitter`.
#[cfg(feature = "parse")]
mod kotlinloss;
// The same-length `;` rewrite that lets a one-line Kotlin class body parse.
#[cfg(feature = "parse")]
mod kotlinsemi;
// The same-length letter rewrite that lets a bare `&` or `>` of a Svelte
// template's text parse, and Svelte 5 `{@attach}` attributes.
#[cfg(feature = "parse")]
mod sveltetext;
// Same-length grammar-quirk repairs for TypeScript/TSX, Rust, and Shell.
#[cfg(feature = "parse")]
mod parse_repair;
// Python-only facts (dynamic dispatch). Walks a parse tree; its one caller is
// `treesitter::extract_treesitter`.
#[cfg(feature = "parse")]
mod pyfacts;
pub mod pyproject;
#[cfg(feature = "parse")]
mod rustlocal;
// SQL relations a dialect ERROR swallowed. Reads the source text; its one
// caller is `extract_file_unfiltered`, after the grammar pass.
#[cfg(feature = "parse")]
mod sqlddl;
// The names a Swift callable binds and the types it writes for them. Walks a
// parse tree; its callers are `treesitter::collect_site_bindings` and
// `treesitter::collect_scope_locals`.
#[cfg(feature = "parse")]
mod swiftscope;
#[cfg(feature = "parse")]
pub mod treesitter;
pub mod tsconfig;
pub mod wiring;
pub mod workspaces;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

// Ungated: discovery reads the tree in parallel whether or not the parsing
// frontend is compiled in, so `scan_tree` needs rayon in both shapes.
use rayon::prelude::*;

pub use gomod::{
    collect_go_modules, collect_project_manifests, collect_project_manifests_cancellable,
    git_worktree_root, go_dirs_with_unindexed_files, is_resolution_input_name, owning_rust_crate,
    parse_cargo_crate_names, parse_go_mod, GoModule, GradleSettings, ProjectManifests,
    RustCrateManifest, RustDependency, RustDependencyPath,
};
pub use languages::{
    declared_language_ids, detect_language, is_default_index_excluded, is_ignored_path,
    is_indexable_source, is_test_path, PathPolicy, PathVerdict, DEFAULT_INDEX_EXCLUDE_PREFIXES,
    INDEX_EXCLUDES_ENV,
};
pub use model::*;
pub use paths::{
    code_graph_path, compact_code_graph_path, content_cache_path, csr_path_for_store,
    find_legacy_base_store_ref, main_checkout_of, plugin_dir, registered_common_git_dir,
    registered_worktrees_of_common_dir, repo_map_path, same_registered_repo, stack_delta_path,
    stack_lease_path, state_dir, store_path, workspace_path,
};
pub use swifttargets::SwiftTarget;
#[cfg(feature = "parse")]
pub use treesitter::{extract_treesitter, linked_grammar_count, linked_grammar_keys};

pub struct FileRef<'a> {
    pub path: &'a str,
    pub source: &'a str,
}

pub const MAX_SOURCE_BYTES: u64 = 1024 * 1024;

/// Marker file of the Cache Directory Tagging Standard.
pub const CACHEDIR_TAG_FILE: &str = "CACHEDIR.TAG";

/// The standard's mandatory first 43 bytes.
///
/// A directory is a cache directory if and only if it holds a `CACHEDIR.TAG`
/// whose content *begins* with exactly this. The signature is checked rather
/// than the filename alone so a source file that happens to be called
/// `CACHEDIR.TAG` cannot silently delete a subtree from the index.
pub const CACHEDIR_TAG_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// Whether `dir` is tagged as a cache directory.
///
/// K7: the ignore rules matched a fixed list of directory *names* — `target`,
/// `node_modules`, `dist`, `build` — so a cargo output directory named anything
/// else was walked as source. Measured in generation 779 of this repository's
/// store: 1,041 of 2,363 indexed files were `.fingerprint/*.json` and
/// `.rustc_info.json` under `rust/target-serve` and `target-store`, and
/// the daemon had queued 47,000 pending rows from them. Neither was gitignored;
/// neither was named `target`.
///
/// Both carried a `CACHEDIR.TAG`. That is the point of the standard: the tool
/// that created the cache says so, so nothing downstream has to guess a name.
/// cargo, pip, uv, ccache, tox, ruff and pytest all write one.
///
/// A directory this returns true for is skipped whole — not walked, not
/// indexed, not queued. That is safe because the tag is an explicit,
/// machine-written declaration by the tool that owns the directory, and it is
/// checked by signature rather than by filename.
///
/// This is **not** a replacement for [`is_ignored_path`]: many caches carry no
/// tag (this workspace's own long-lived `target/` has none), so the two are
/// complementary. Absence of a tag says nothing.
pub fn is_cache_directory(dir: &Path) -> std::io::Result<bool> {
    use std::io::{Error, ErrorKind, Read};

    let path = dir.join(CACHEDIR_TAG_FILE);
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Inspect reparse points themselves, including directory markers.
        options.custom_flags(0x00200000 | 0x02000000);
    }
    let mut file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(false)
        }
        Err(error) => return Err(error),
    };
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "cache marker is not a regular file",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if before.file_attributes() & 0x400 != 0 {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "cache marker is a reparse point",
            ));
        }
    }
    let mut head = [0u8; CACHEDIR_TAG_SIGNATURE.len()];
    match file.read_exact(&mut head) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => return Ok(false),
        Err(error) => return Err(error),
    }
    let current = fs::symlink_metadata(&path)?;
    if !current.is_file()
        || before.len() != current.len()
        || before.modified()? != current.modified()?
    {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "cache marker changed while being read",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != current.dev() || before.ino() != current.ino() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "cache marker was replaced while being read",
            ));
        }
    }
    Ok(head == CACHEDIR_TAG_SIGNATURE)
}

/// What [`CacheDirectoryCache::tagged_ancestor`] was able to determine.
///
/// Separate states because "I opened every ancestor and none carried a
/// tag" and "I was handed something that is not a repo-relative path, so I
/// never opened anything" are different answers. Collapsing them into `None`
/// let a path the walk could not evaluate read as one it evaluated and
/// cleared — and the caller acts on that by indexing the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheVerdict {
    /// The path lies inside this repo-relative tagged cache directory.
    Inside(String),
    /// Every ancestor was opened; none carried a `CACHEDIR.TAG`.
    Outside,
    /// The path is not repo-relative, so no ancestor was opened. The payload
    /// says which rule it broke, for the caller's refusal message.
    NotRepoRelative(&'static str),
    /// A marker could not be safely examined; this is not a cleared path.
    Unreadable { directory: String, reason: String },
}

/// Memoised ancestor lookup for [`is_cache_directory`].
///
/// One `open` per directory rather than per path. Reconciling the pending queue
/// asks this of every row — 51,136 of them on the live store — and a repository
/// is a few thousand directories deep in total, so the memo turns
/// O(rows x depth) syscalls into O(distinct directories).
///
/// The memo is scoped to one root at a time. It was keyed on the repo-relative
/// prefix alone while the root arrived as a per-call parameter, so a single
/// instance asked about two roots answered the second from the first's cache:
/// a `pkg/` that is a cargo output tree in one checkout made an ordinary
/// `pkg/` in another checkout read as a build cache, and a directory this
/// answers `Inside` for is skipped whole — not walked, not indexed. Every
/// construction site today pairs one instance with one root, so this was
/// latent rather than live; it is a property of the type now instead of an
/// unwritten rule its callers happened to keep.
#[derive(Debug, Default)]
pub struct CacheDirectoryCache {
    root: Option<std::path::PathBuf>,
    verdict: std::collections::HashMap<String, Result<bool, String>>,
}

impl CacheDirectoryCache {
    /// The repo-relative tagged cache directory containing `relative`, if any.
    ///
    /// `relative` itself is checked too, so passing a directory answers for the
    /// directory. The repository root is deliberately **not** checked: a user
    /// who points `devmap build` at a tagged directory has asked for it, and
    /// refusing the whole tree would be a worse answer than indexing it.
    ///
    /// `relative` must be repo-relative and canonical. An absolute path or one
    /// carrying a `..` component is refused rather than walked, because
    /// `root.join(part)` is not a containment operation: `src/..` *is* the
    /// root, which defeats the exemption above, and `../sibling` leaves the
    /// repository entirely — both were reachable, and both returned the
    /// escaping string to the caller labelled as a repo-relative cache
    /// directory. `--affected` hands this raw command-line input, so the
    /// refusal is load-bearing rather than defensive.
    ///
    /// An empty component (`a//b`) is skipped and `.` is ignored, which leaves
    /// `""` and `"."` meaning the root itself: exempt, hence [`Outside`].
    ///
    /// [`Outside`]: CacheVerdict::Outside
    pub fn tagged_ancestor(&mut self, root: &Path, relative: &str) -> CacheVerdict {
        if relative.starts_with('/') {
            return CacheVerdict::NotRepoRelative("is an absolute path");
        }
        if self.root.as_deref() != Some(root) {
            self.verdict.clear();
            self.root = Some(root.to_path_buf());
        }
        let mut prefix = String::new();
        for part in relative.split('/') {
            if part.is_empty() || part == "." {
                continue;
            }
            if part == ".." {
                return CacheVerdict::NotRepoRelative("contains a `..` component");
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let tagged = match self.verdict.get(&prefix) {
                Some(known) => known.clone(),
                None => {
                    let known =
                        is_cache_directory(&root.join(&prefix)).map_err(|error| error.to_string());
                    self.verdict.insert(prefix.clone(), known.clone());
                    known
                }
            };
            match tagged {
                Ok(true) => return CacheVerdict::Inside(prefix),
                Ok(false) => {}
                Err(reason) => {
                    return CacheVerdict::Unreadable {
                        directory: prefix,
                        reason,
                    }
                }
            }
        }
        CacheVerdict::Outside
    }
}

/// The contents of a lock, whatever a panic elsewhere did to it.
///
/// E-8: the prune ledger below was read and written through
/// `if let Ok(guard) = lock.lock()`, which silently does *nothing* once the
/// mutex is poisoned — so a panic anywhere under the walk would erase every
/// pruned `CACHEDIR.TAG` subtree from `skipped_paths` and the report would then
/// describe a tree it had not walked, with nothing saying so. A ledger that
/// could not be read must not read as an empty ledger.
///
/// Recovering is right here rather than propagating: poisoning says a *writer*
/// panicked, not that the data is torn. `BTreeSet::insert` has no intermediate
/// state a panic can leave behind, so the set holds every directory recorded
/// before the panic, and reporting those is strictly better than reporting
/// none. The panic itself is not swallowed — it unwinds its own thread as
/// usual.
fn recover_lock<T>(lock: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod prune_ledger_tests {
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    /// E-8: a poisoned ledger must not read as an empty one.
    ///
    /// The pruned-directory set is shared with `filter_entry`, which the
    /// `ignore` crate requires to be `Fn + Send + Sync`, so a mutex is the
    /// honest way to get an answer back out of it. Both ends of that mutex were
    /// spelled `if let Ok(guard) = lock.lock()`, which does *nothing at all*
    /// once a panic has poisoned it: every pruned `CACHEDIR.TAG` subtree would
    /// vanish from `skipped_paths`, and the report would describe a tree it had
    /// not walked with nothing saying so. On this repository that is 1,041 of
    /// 2,363 candidate paths.
    ///
    /// No end-to-end reproduction is possible today and that is deliberate
    /// rather than an omission: `collect_sources_with_report` builds the serial
    /// `Walk`, so a panic inside the closure unwinds out of the function that
    /// owns the mutex and the report is never read. The trap is one edit away —
    /// `build_parallel` is the obvious next move for discovery, and it runs the
    /// same closure on worker threads where one panic poisons the ledger the
    /// survivors keep writing to. This pins the policy at the only level where
    /// it is observable: the guard, and both branches of it.
    #[test]
    fn a_poisoned_prune_ledger_is_recovered_rather_than_silently_dropped() {
        let ledger: Arc<Mutex<BTreeSet<String>>> = Arc::new(Mutex::new(BTreeSet::new()));
        super::recover_lock(&ledger).insert("rust/target-serve".to_string());

        let writer = Arc::clone(&ledger);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = writer.lock().unwrap();
            panic!("a walk callback panicked while holding the ledger");
        }));
        assert!(panicked.is_err(), "the fixture must actually panic");
        assert!(
            ledger.lock().is_err(),
            "precondition: the ledger is poisoned, which is the case the old \
             `if let Ok(..)` silently skipped"
        );

        let recovered = super::recover_lock(&ledger);
        assert_eq!(
            recovered.len(),
            1,
            "a directory recorded before the panic is still a directory that was \
             pruned, and the report has to say so"
        );
        assert!(recovered.contains("rust/target-serve"));
    }
}

/// Plain FNV-1a 64 over `bytes`: the one owner of the constants.
///
/// This is the hash a contract names, not a source identity. The daemon's IPC
/// endpoint (`ipc_identity_for`, mirrored by the Python client) and the
/// artifact stamp fingerprint use it as is. What an `Extraction` records, and
/// what every freshness comparison reads, is [`source_identity`], which folds
/// the length in on top of this value. (`clonesig` and the store's CSR
/// writer keep private FNV copies for their own, unrelated formats.)
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    bytes.iter().fold(FNV_OFFSET_BASIS, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

/// Folds a byte length into an FNV state: `(h ^ len * K) * P`, with `K` and
/// the FNV prime `P` both odd.
///
/// For a fixed `h`, `len -> fold_length(h, len)` is injective on `u64`: a
/// multiplication by an odd constant and an XOR with a fixed value are each a
/// bijection mod 2^64. So two inputs whose FNV-1a 64 agree and whose lengths
/// differ always get different identities. The `K` multiply keeps the fold from
/// reducing to "plain FNV of the bytes followed by a length byte", which would
/// let a pre-fold row alias a current identity.
fn fold_length(h: u64, len: u64) -> u64 {
    const FNV_PRIME: u64 = 0x100000001b3;
    const LENGTH_KEY: u64 = 0x9E3779B97F4A7C15;
    (h ^ len.wrapping_mul(LENGTH_KEY)).wrapping_mul(FNV_PRIME)
}

/// Canonical source-content identity shared by extraction, cache, and
/// connect-time freshness checks, over the raw bytes of a file.
///
/// It is FNV-1a 64 with the byte length folded in ([`fold_length`]), so a
/// collision of different lengths no longer reads as an unchanged file.
/// Equal-length collisions are not separated: no 64-bit value can be injective
/// over all inputs, and this one is a change detector, not a cryptographic
/// digest. Stored under the column and field name `content_hash`.
pub fn source_identity_bytes(bytes: &[u8]) -> u64 {
    fold_length(fnv1a64(bytes), bytes.len() as u64)
}

/// [`source_identity_bytes`] over the UTF-8 bytes of `source`.
pub fn source_identity(source: &str) -> u64 {
    source_identity_bytes(source.as_bytes())
}

/// The one configuration of the tree walk, and so the one statement of which
/// rule files decide "is this path excluded".
///
/// Every walk of the tree builds from this — the cold walk and the status
/// freshness walk ([`scan_tree`]) and the manifest walk
/// ([`collect_project_manifests`]) — and [`is_gitignored`], which the watcher
/// asks per event, evaluates exactly these sources with exactly this
/// precedence. Spelled out rather than left at the crate's defaults, because
/// the defaults were the problem: the walk honoured `.ignore` files and
/// `core.excludesFile` by default while the watcher, written against a
/// reading of "gitignore rules", honoured neither — so a file named in
/// `.ignore` was dropped by every `devmap build` and re-added by the next
/// watcher event, forever, and `status` never settled.
///
/// The decision is that **everyone honours all four**, in the walk's order:
///
/// 1. `.ignore` in the path's directory or any ancestor, deepest first — the
///    ripgrep/fd convention, read whether or not the tree is a git repository;
/// 2. `.gitignore` from the path's directory up to the git worktree root;
/// 3. the repository's `info/exclude` (the common directory's, in a worktree);
/// 4. git's global excludes file (`core.excludesFile`, honouring
///    `GIT_CONFIG_GLOBAL`, else `$XDG_CONFIG_HOME/git/ignore`).
///
/// The first kind with any match decides, whitelist or ignore. 2–4 apply only
/// inside a git repository, as git itself applies them. A directory a rule
/// excludes takes everything under it along. `.rgignore` and other
/// tool-specific files are honoured by no one.
fn base_walk_builder(root: &Path) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .hidden(false)
        .parents(true)
        .ignore(WALK_RULES.ignore)
        .git_ignore(WALK_RULES.git_ignore)
        .git_exclude(WALK_RULES.git_exclude)
        .git_global(WALK_RULES.git_global)
        .require_git(WALK_RULES.require_git)
        .current_dir(root);
    builder
}

pub fn walk_builder(root: &Path) -> ignore::WalkBuilder {
    let mut builder = base_walk_builder(root);
    let gitfile = GitfileExcludeFilter::new(None);
    builder.filter_entry(move |entry| gitfile.admits(entry));
    builder
}

/// Like [`walk_builder`], while composing `filter` after the built-in
/// `.git`-pointer exclude filter so callers can prune subtrees without
/// replacing `GitfileExcludeFilter`.
pub fn walk_builder_with_entry_filter<F>(root: &Path, filter: F) -> ignore::WalkBuilder
where
    F: Fn(&ignore::DirEntry) -> bool + Send + Sync + 'static,
{
    walk_builder_with_filter(root, None, filter)
}

pub(crate) fn walk_builder_with_filter<F>(
    root: &Path,
    problems: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
    filter: F,
) -> ignore::WalkBuilder
where
    F: Fn(&ignore::DirEntry) -> bool + Send + Sync + 'static,
{
    let mut builder = base_walk_builder(root);
    let gitfile = GitfileExcludeFilter::new(problems);
    builder.filter_entry(move |entry| gitfile.admits(entry) && filter(entry));
    builder
}

/// Which rule files the walk reads: the one statement [`walk_builder`] builds
/// from and [`is_gitignored`] evaluates against.
struct WalkRules {
    ignore: bool,
    git_ignore: bool,
    git_exclude: bool,
    git_global: bool,
    /// `.gitignore`, `info/exclude` and the global file apply only inside a
    /// repository (a `.git` or `.jj` in the entry's directory or an ancestor).
    require_git: bool,
}

const WALK_RULES: WalkRules = WalkRules {
    ignore: true,
    git_ignore: true,
    git_exclude: true,
    git_global: true,
    require_git: true,
};

#[derive(Clone)]
struct GitfileExcludeFilter {
    cache:
        std::sync::Arc<std::sync::Mutex<BTreeMap<PathBuf, Option<ignore::gitignore::Gitignore>>>>,
    problems: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
}

impl GitfileExcludeFilter {
    fn new(problems: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>) -> Self {
        Self {
            cache: std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            problems,
        }
    }

    fn admits(&self, entry: &ignore::DirEntry) -> bool {
        if !WALK_RULES.git_exclude || entry.depth() == 0 {
            return true;
        }
        let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
        let path = entry.path();
        let Some(parent) = path.parent() else {
            return true;
        };
        let Some(boundary) = nearest_vcs_boundary(parent, WALK_RULES.require_git) else {
            return true;
        };
        // Only `.git` pointer files need supplementing: `ignore` handles
        // `.git/` directories natively and `.jj` has no `info/exclude`.
        let git_marker = boundary.join(".git");
        if !fs::symlink_metadata(&git_marker).is_ok_and(|meta| meta.is_file()) {
            return true;
        }
        let matcher = {
            let mut cache = recover_lock(&self.cache);
            if let Some(cached) = cache.get(boundary) {
                cached.clone()
            } else {
                let compiled = self.compile_gitfile_exclude(boundary);
                cache.insert(boundary.to_path_buf(), compiled.clone());
                compiled
            }
        };
        let Some(matcher) = matcher else {
            return true;
        };
        match matcher.matched(path, is_dir) {
            ignore::Match::Ignore(_) => has_higher_precedence_whitelist(path, is_dir, boundary),
            ignore::Match::None | ignore::Match::Whitelist(_) => true,
        }
    }

    fn compile_gitfile_exclude(&self, boundary: &Path) -> Option<ignore::gitignore::Gitignore> {
        let meta = match crate::git_metadata(boundary) {
            Ok(Some(meta)) => meta,
            Ok(None) | Err(_) => return None,
        };
        let exclude = meta.common_dir.join("info/exclude");
        if !exclude.is_file() {
            return None;
        }
        let mut builder = ignore::gitignore::GitignoreBuilder::new(boundary);
        if let Some(err) = builder.add(&exclude) {
            if let Some(problems) = &self.problems {
                push_ignore_error(&mut recover_lock(problems), &err, Some(&exclude));
            }
        }
        match builder.build() {
            Ok(matcher) => Some(matcher),
            Err(err) => {
                if let Some(problems) = &self.problems {
                    push_ignore_error(&mut recover_lock(problems), &err, Some(&exclude));
                }
                None
            }
        }
    }
}

fn dir_has_vcs_boundary(dir: &Path, require_git: bool) -> bool {
    if require_git {
        fs::symlink_metadata(dir.join(".git")).is_ok() || dir.join(".jj").exists()
    } else {
        fs::symlink_metadata(dir.join(".git")).is_ok()
    }
}

fn nearest_vcs_boundary(start_dir: &Path, require_git: bool) -> Option<&Path> {
    start_dir
        .ancestors()
        .find(|dir| dir_has_vcs_boundary(dir, require_git))
}

fn has_higher_precedence_whitelist(path: &Path, is_dir: bool, boundary: &Path) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    if WALK_RULES.ignore {
        for dir in parent.ancestors() {
            let ignore_file = dir.join(".ignore");
            if ignore_file.is_file() {
                let mut builder = ignore::gitignore::GitignoreBuilder::new(dir);
                let _ = builder.add(&ignore_file);
                if let Ok(matcher) = builder.build() {
                    match matcher.matched(path, is_dir) {
                        ignore::Match::Whitelist(_) => return true,
                        ignore::Match::Ignore(_) => return false,
                        ignore::Match::None => {}
                    }
                }
            }
        }
    }
    if WALK_RULES.git_ignore {
        for dir in parent.ancestors() {
            let gitignore_file = dir.join(".gitignore");
            if gitignore_file.is_file() {
                let mut builder = ignore::gitignore::GitignoreBuilder::new(dir);
                let _ = builder.add(&gitignore_file);
                if let Ok(matcher) = builder.build() {
                    match matcher.matched(path, is_dir) {
                        ignore::Match::Whitelist(_) => return true,
                        ignore::Match::Ignore(_) => return false,
                        ignore::Match::None => {}
                    }
                }
            }
            if dir == boundary {
                break;
            }
        }
    }
    false
}

/// Evaluate the ignore rules the same way [`walk_builder`]'s walk does.
///
/// Uses [`walk_builder`] itself (restricted via `filter_entry` to the path's
/// ancestor chain), so the cold walk and the watcher share one owner —
/// including `.ignore`, `.gitignore`, `<gitdir>/info/exclude` behind relative
/// `gitdir:` pointers, global excludes, nested `.git`/`.jj` boundaries, and
/// partial-error tolerance.
pub fn is_gitignored(root: &Path, path: &Path, is_dir: bool) -> anyhow::Result<bool> {
    Ok(is_gitignored_reporting(root, path, is_dir)?.0)
}

/// [`is_gitignored`], plus one diagnostic per rule line that could not be
/// compiled.
///
/// The verdict is computed from the lines that *did* compile, exactly as the
/// cold walker does. The diagnostics exist so a watcher can say which line of
/// which file it is not applying. Empty for a well-formed tree, so a caller
/// pays nothing to carry it.
pub fn is_gitignored_reporting(
    root: &Path,
    path: &Path,
    is_dir: bool,
) -> anyhow::Result<(bool, Vec<String>)> {
    is_gitignored_observed(root, path, is_dir, &mut |_| {})
}

/// Where in [`is_gitignored_observed`] a probe is being called. A test uses it
/// to change the tree at exactly the moments a concurrent editor can.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WalkPhase {
    BeforeWalk,
    AfterWalk,
}

/// How many times an existing path's walk is repeated before the answer is
/// given up as undecidable. Two consecutive misses over an entry that did not
/// move are what an *ignored* verdict needs, so three attempts tolerate one
/// disturbed observation.
const IGNORE_WALK_ATTEMPTS: usize = 3;

/// What identifies one directory entry across a walk. [`EntryStamp::moved_since`]
/// reads it to tell an entry that left its directory, which a walk can miss,
/// from one whose contents were written in place, which no walk misses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime: (i64, i64),
}

/// The stamp of `path`, or `None` when nothing is there. Any other failure
/// is an error: "I could not look" is not "it is absent".
fn entry_stamp(path: &Path) -> anyhow::Result<Option<EntryStamp>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(unix)]
            let stamp = {
                use std::os::unix::fs::MetadataExt;
                EntryStamp {
                    len: meta.len(),
                    modified: meta.modified().ok(),
                    ino: meta.ino(),
                    ctime: (meta.ctime(), meta.ctime_nsec()),
                }
            };
            #[cfg(not(unix))]
            let stamp = EntryStamp {
                len: meta.len(),
                modified: meta.modified().ok(),
            };
            Ok(Some(stamp))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(anyhow::Error::new(error)
            .context(format!("cannot stat {path:?} to evaluate its ignore rules"))),
    }
}

impl EntryStamp {
    /// Whether the entry may have left its directory between the two stamps:
    /// replaced by another file (a new inode, as an atomic save does) or renamed
    /// away and back (the status-change time moved while the contents did not).
    /// A write in place moves the modification time with it and leaves the
    /// entry where a directory read finds it, so it is not a move: an ignored
    /// log appended to during every walk is still missed by every walk for
    /// the right reason. Windows exposes neither an inode nor a status-change
    /// time through the standard library, so there a rename away and back is
    /// not seen, and the verdict rests on two consecutive misses alone.
    fn moved_since(&self, before: &EntryStamp) -> bool {
        #[cfg(unix)]
        {
            self.ino != before.ino
                || (self.ctime != before.ctime && self.modified == before.modified)
        }
        #[cfg(not(unix))]
        {
            let _ = before;
            false
        }
    }
}

fn is_gitignored_observed(
    root: &Path,
    path: &Path,
    _is_dir: bool,
    probe: &mut dyn FnMut(WalkPhase),
) -> anyhow::Result<(bool, Vec<String>)> {
    let root_abs = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let target_abs = resolve_target_under_root(root, &root_abs, path)?;
    if target_abs == root_abs {
        return Ok((false, Vec::new()));
    }

    // "Ignored" is a *negative* observation: the walk never yielded the entry.
    // A walk that reads a directory while an editor renames or replaces the
    // entry can fail to yield it just as it does for an ignored one, and the
    // watcher caches this verdict per path until a rule file changes. One
    // missed read therefore silently dropped every later edit to the file (the
    // 128-worktree capacity run lost an editor's new symbol this way). So an
    // existing entry is called ignored only after two consecutive walks both
    // missed it with the entry staying in its directory across them. An entry
    // whose contents were written meanwhile has not moved (an ignored log or
    // build output is written all the time, and must still be cached as
    // ignored rather than failing open on every event). An entry that moved is
    // walked again, and one that keeps moving is undecidable (an error, which
    // the watcher fails open on and does not cache).
    let mut misses = 0;
    for _ in 0..IGNORE_WALK_ATTEMPTS {
        let Some(before) = entry_stamp(&target_abs)? else {
            return absent_entry_verdict(&root_abs, &target_abs);
        };
        probe(WalkPhase::BeforeWalk);
        let (admitted, problems) = walk_target_chain(&root_abs, &target_abs)?;
        probe(WalkPhase::AfterWalk);
        if admitted {
            return Ok((false, problems));
        }
        match entry_stamp(&target_abs)? {
            None => return absent_entry_verdict(&root_abs, &target_abs),
            Some(after) if after.moved_since(&before) => misses = 0,
            Some(_) => {
                misses += 1;
                if misses == 2 {
                    return Ok((true, problems));
                }
            }
        }
    }
    anyhow::bail!(
        "{target_abs:?} kept moving while its ignore rules were evaluated, so whether it is \
         ignored cannot be told"
    )
}

/// The verdict for a path with nothing at it.
///
/// Deleted / absent path: `WalkBuilder` only visits entries that exist on
/// disk, so check the deepest existing ancestor through `walk_builder`
/// first. If an existing ancestor directory is ignored, the deleted path
/// under it is ignored; otherwise fail open so deletion reconciliation can
/// reconcile any previously indexed row.
fn absent_entry_verdict(root_abs: &Path, target_abs: &Path) -> anyhow::Result<(bool, Vec<String>)> {
    let deepest_existing = target_abs
        .ancestors()
        .find(|ancestor| ancestor.starts_with(root_abs) && fs::symlink_metadata(ancestor).is_ok())
        .unwrap_or(root_abs);
    if deepest_existing != root_abs {
        let (admitted, problems) = walk_target_chain(root_abs, deepest_existing)?;
        return Ok((!admitted, problems));
    }
    Ok((false, Vec::new()))
}

fn walk_target_chain(root_abs: &Path, target_abs: &Path) -> anyhow::Result<(bool, Vec<String>)> {
    let problems = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let walk_root = root_abs.to_path_buf();
    let walk_target = target_abs.to_path_buf();
    let walker = walk_builder_with_filter(
        root_abs,
        Some(std::sync::Arc::clone(&problems)),
        move |entry| {
            let p = entry.path();
            p == walk_root
                || p == walk_target
                || (walk_target.starts_with(p)
                    && entry.file_type().is_some_and(|kind| kind.is_dir()))
        },
    )
    .build();

    let mut admitted = false;
    for result in walker {
        match result {
            Ok(entry) => {
                if let Some(err) = entry.error() {
                    push_ignore_error(&mut recover_lock(&problems), err, None);
                }
                if entry.path() == target_abs {
                    admitted = true;
                    break;
                }
            }
            Err(err) => {
                if err.is_io() && walk_error_path(&err).is_none_or(|path| path == root_abs) {
                    return Err(err.into());
                }
                push_ignore_error(&mut recover_lock(&problems), &err, None);
            }
        }
    }
    let mut deduped = Vec::new();
    for msg in recover_lock(&problems).iter() {
        if !deduped.contains(msg) {
            deduped.push(msg.clone());
        }
    }
    Ok((admitted, deduped))
}

fn push_ignore_error(
    problems: &mut Vec<String>,
    err: &ignore::Error,
    fallback_path: Option<&Path>,
) {
    match err {
        ignore::Error::Partial(errors) => {
            for inner in errors {
                push_ignore_error(problems, inner, fallback_path);
            }
        }
        other => {
            if other.is_io() {
                return;
            }
            let path = walk_error_path(other).or(fallback_path);
            let msg = match path {
                Some(path) => format!(
                    "ignore rules {:?} are partly unusable and those lines are not \
                     being applied: {other}",
                    path
                ),
                None => format!(
                    "ignore rules are partly unusable and those lines are not \
                     being applied: {other}"
                ),
            };
            problems.push(msg);
        }
    }
}

/// Every rule file [`is_gitignored`] reads for `path`, existing or not.
///
/// Watcher cache stamps use this list, so an edit to any of them — a parent
/// `.gitignore`, a `.ignore`, `info/exclude`, `.git`/`.jj` boundary markers,
/// or the global excludes file — invalidates the verdicts it backed.
pub fn ignore_rule_files(root: &Path, path: &Path, _is_dir: bool) -> anyhow::Result<Vec<PathBuf>> {
    let root_abs = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let target_abs = resolve_target_under_root(root, &root_abs, path)?;
    let directories: Vec<&Path> = target_abs
        .parent()
        .map(|parent| parent.ancestors().collect())
        .unwrap_or_default();
    let nearest_boundary = if WALK_RULES.require_git {
        directories
            .iter()
            .position(|dir| dir_has_vcs_boundary(dir, true))
    } else {
        directories
            .iter()
            .position(|dir| dir_has_vcs_boundary(dir, false))
    };
    let in_repository = nearest_boundary.is_some() || !WALK_RULES.require_git;
    let repository_scope = &directories[..nearest_boundary.map_or(directories.len(), |at| at + 1)];

    let mut files: Vec<PathBuf> = Vec::new();
    let mut push = |candidate: PathBuf| {
        if !files.contains(&candidate) {
            files.push(candidate);
        }
    };
    if WALK_RULES.ignore {
        for dir in &directories {
            push(dir.join(".ignore"));
        }
    }
    if WALK_RULES.git_ignore || WALK_RULES.git_exclude || WALK_RULES.git_global {
        for dir in repository_scope {
            push(dir.join(".git"));
            push(dir.join(".jj"));
        }
    }
    if WALK_RULES.git_ignore && in_repository {
        for dir in repository_scope {
            push(dir.join(".gitignore"));
        }
    }
    if WALK_RULES.git_exclude && in_repository {
        for dir in repository_scope {
            let git_marker = dir.join(".git");
            if fs::symlink_metadata(&git_marker).is_ok_and(|meta| meta.is_file()) {
                if let Ok(Some(meta)) = crate::git_metadata(dir) {
                    push(meta.common_dir.join("info/exclude"));
                }
            } else {
                push(git_marker.join("info/exclude"));
            }
        }
    }
    if WALK_RULES.git_global && in_repository {
        if let Some(global) = ignore::gitignore::gitconfig_excludes_path() {
            push(global);
        }
    }
    Ok(files)
}

/// Path to git's configured global excludes file, if any.
pub fn global_excludes_path() -> Option<PathBuf> {
    ignore::gitignore::gitconfig_excludes_path()
}

/// Whether `path` names a rule or boundary file [`walk_builder`]'s walk reads:
/// a `.gitignore`, `.ignore`, `.git`, `.jj`, `info/exclude`, or the global
/// excludes file. What the watcher clears its verdict cache on.
pub fn is_ignore_rule_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name == ".gitignore" || name == ".ignore" || name == ".git" || name == ".jj"
    }) || path.ends_with("info/exclude")
        || global_excludes_path().is_some_and(|global| global == path)
}

fn resolve_target_under_root(root: &Path, root_abs: &Path, path: &Path) -> anyhow::Result<PathBuf> {
    let candidate = if path.is_absolute() {
        if let Ok(rel) = path.strip_prefix(root_abs) {
            root_abs.join(rel)
        } else if let Ok(rel) = path.strip_prefix(root) {
            root_abs.join(rel)
        } else {
            canonicalize_preserving_tail(path)
        }
    } else {
        root_abs.join(path)
    };
    let clean = clean_lexical_path(&candidate);
    clean
        .strip_prefix(root_abs)
        .map_err(|_| anyhow::anyhow!("watch path {clean:?} is outside root {root_abs:?}"))?;
    Ok(clean)
}

fn canonicalize_preserving_tail(path: &Path) -> PathBuf {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(canon) = cur.canonicalize() {
            let mut out = canon;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = cur.file_name().map(std::ffi::OsStr::to_os_string) else {
            return path.to_path_buf();
        };
        tail.push(name);
        if !cur.pop() {
            return path.to_path_buf();
        }
    }
}

fn clean_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Extracts one file, with the values of a secret file withheld.
///
/// Every engine below — refusal, notebook, tree-sitter and its fallbacks —
/// returns through here, so [`secret::withhold_secret_values`] runs once on
/// whatever came back, before the extraction reaches the cache, the store or
/// a query.
#[cfg(feature = "parse")]
pub fn extract_file(path: &str, source: &str) -> Extraction {
    extract_file_with_budget(path, source, treesitter::DEFAULT_PARSE_BUDGET)
}

/// [`extract_file`] under an explicit per-file parse budget.
///
/// The one place the budget enters the whole-file path, so the parallel pass
/// and the serial retry of [`retry_budget_refusals`] differ only in the value
/// they pass here.
#[cfg(feature = "parse")]
pub fn extract_file_with_budget(
    path: &str,
    source: &str,
    budget: std::time::Duration,
) -> Extraction {
    let mut extraction = extract_file_unfiltered(path, source, budget);
    secret::withhold_secret_values(&mut extraction);
    extraction
}

#[cfg(feature = "parse")]
fn extract_file_unfiltered(path: &str, source: &str, budget: std::time::Duration) -> Extraction {
    if source.len() as u64 > MAX_SOURCE_BYTES {
        return treesitter::refused_extraction(
            path,
            detect_language(Path::new(path)),
            source,
            format!(
                "source has {} bytes, over the {} byte input limit",
                source.len(),
                MAX_SOURCE_BYTES
            ),
        );
    }
    // An Android manifest is data the framework reads, not source: the
    // components it names are entry points, and a manifest the reader cannot
    // read is a recorded failure, not "no components" (which would silently
    // un-exempt every one of them).
    if androidmanifest::is_android_manifest(path) {
        return match androidmanifest::parse_components(source) {
            Ok(_) => treesitter::skipped_extraction(
                path,
                "config",
                source,
                "not parsed as source: an Android manifest, read for the components it declares"
                    .to_string(),
            ),
            Err(reason) => treesitter::refused_extraction(
                path,
                "config",
                source,
                format!("AndroidManifest.xml could not be read: {reason}"),
            ),
        };
    }
    // Notebooks divert here rather than inside `extract_treesitter`, because
    // what they need is not a different grammar but a different *source*: the
    // code has to be reconstructed out of the JSON before any grammar sees it,
    // and the resulting spans relocated back into the raw file. Handing the
    // reconstructed buffer straight to the extractor would produce symbols
    // whose spans index a string that exists only in memory.
    if notebook::is_notebook(path) {
        return notebook::extract_notebook_bounded(path, source, budget);
    }
    let lang = detect_language(Path::new(path));
    // The grammar pass disarms its own clock when it returns, so recovery is
    // handed the same instant the file's budget ends.
    let deadline = std::time::Instant::now() + budget;
    let mut extraction = treesitter::extract_treesitter_with_budget(path, lang, source, budget);
    sqlddl::recover_lost_relations(&mut extraction, source, deadline);
    if std::time::Instant::now() >= deadline
        && !matches!(
            extraction.parse_outcome,
            ParseOutcome::Failed { .. } | ParseOutcome::Skipped { .. }
        )
    {
        return treesitter::refused_extraction(
            path,
            lang,
            source,
            treesitter::budget_refusal_reason(format!(
                "extraction and relation recovery exceeded the {budget:?} budget; no symbols are claimed for this file"
            )),
        );
    }
    extraction
}

#[cfg(feature = "parse")]
pub fn extract_all(files: &[FileRef]) -> Vec<Extraction> {
    extract_all_with_progress(files, None)
}

#[cfg(feature = "parse")]
pub fn extract_all_with_progress(
    files: &[FileRef],
    progress: Option<&progress::FileProgress>,
) -> Vec<Extraction> {
    extract_all_with_budgets(files, progress, ParseBudgets::default(), None).0
}

/// The parse budgets of a build: the wall-clock bound each file gets in the
/// parallel pass, the larger one a budget-refused file gets when it is re-run
/// serially, and the deadline for the whole serial retry phase.
#[cfg(feature = "parse")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseBudgets {
    pub first_pass: std::time::Duration,
    pub retry: std::time::Duration,
    /// How long the serial retry phase may run, from its first file; see
    /// [`treesitter::RETRY_PHASE_DEADLINE`]. Files still waiting when it has
    /// elapsed stay refused and are counted as `not_retried`; a file running
    /// when it elapses is cut short, its budget capped at the time left.
    pub retry_total: std::time::Duration,
}

#[cfg(feature = "parse")]
impl Default for ParseBudgets {
    fn default() -> Self {
        let first_pass = treesitter::DEFAULT_PARSE_BUDGET;
        Self {
            first_pass,
            retry: first_pass.saturating_mul(treesitter::RETRY_BUDGET_FACTOR),
            retry_total: treesitter::RETRY_PHASE_DEADLINE,
        }
    }
}

/// Most refused paths a [`BudgetRetryReport`] names. The total is carried
/// beside the list, so a capped list is never read as the whole set.
#[cfg(feature = "parse")]
pub const MAX_NAMED_BUDGET_REFUSALS: usize = 50;

/// What the serial budget retry did.
///
/// Counts are of files, not of paths: two inputs with one path are two files.
/// `devmap status` reaches the same files through the `parse_failed` gap
/// inventory, whose reason for each still-refused file begins with
/// [`model::BUDGET_REFUSAL_PREFIX`] and states the retry budget it overran.
#[cfg(feature = "parse")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BudgetRetryReport {
    /// Files the parallel pass refused for budget.
    pub first_pass_refused: usize,
    /// Of those, files the serial retry actually re-ran.
    pub retried: usize,
    /// Of those retried, files that parsed (cleanly or partially).
    pub recovered: usize,
    /// Refused files never re-run: the retry phase passed its
    /// [`ParseBudgets::retry_total`] deadline, or the retry was cancelled
    /// first. They stay refused.
    pub not_retried: usize,
    /// Of `not_retried`, files skipped because the build was cancelled, not
    /// because the retry deadline had passed. Non-zero means the result is
    /// incomplete at the caller's own request and must not be committed as a
    /// finished build; see [`BuildCancelled`].
    pub cancelled: usize,
    /// Files refused for budget in the final result: `first_pass_refused -
    /// recovered`. The number to alarm on.
    pub still_refused_total: usize,
    /// At most [`MAX_NAMED_BUDGET_REFUSALS`] of their paths, in input order.
    pub still_refused: Vec<String>,
}

#[cfg(feature = "parse")]
impl BudgetRetryReport {
    /// Whether the retry stopped early because the build was cancelled.
    pub fn was_cancelled(&self) -> bool {
        self.cancelled > 0
    }

    /// Whether `still_refused` names every still-refused file.
    pub fn names_all(&self) -> bool {
        self.still_refused.len() == self.still_refused_total
    }
}

/// A build stopped because its caller cancelled it (Ctrl-C, daemon shutdown).
///
/// The extractions of a cancelled build are incomplete, so a caller that sees
/// this must not persist a generation from them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildCancelled;

impl std::fmt::Display for BuildCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "build was cancelled before extraction finished; no generation was written"
        )
    }
}

impl std::error::Error for BuildCancelled {}

/// A bounded scan ([`scan_tree_bounded`]) stopped because the tree's source
/// text is larger than the caller allowed it to hold in memory. It carries no
/// tree: a partial one compared with stored hashes would read as deletions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanBudgetExceeded {
    pub limit_bytes: u64,
}

impl std::fmt::Display for ScanBudgetExceeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the tree's source text is larger than the {} byte limit this scan may hold in memory",
            self.limit_bytes
        )
    }
}

impl std::error::Error for ScanBudgetExceeded {}

/// [`extract_all_with_progress`] with explicit budgets, a cancellation flag
/// for the retry, and the retry's report.
///
/// Only the serial retry observes `cancel`: the parallel pass runs every file
/// regardless, each bounded by `budgets.first_pass`, so its worst case is that
/// budget times the files per core rather than the retry's serial sum.
///
/// Pass one is the parallel extraction under `budgets.first_pass`. Pass two,
/// [`retry_budget_refusals`], re-runs serially every file pass one refused for
/// budget. Output order is the input order, so the result is independent of
/// scheduling.
#[cfg(feature = "parse")]
pub fn extract_all_with_budgets(
    files: &[FileRef],
    progress: Option<&progress::FileProgress>,
    budgets: ParseBudgets,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> (Vec<Extraction>, BudgetRetryReport) {
    if let Some(progress) = progress {
        progress.start(files.len());
    }
    let mut extractions: Vec<Extraction> = files
        .par_iter()
        .map(|f| {
            let extraction = extract_file_with_budget(f.path, f.source, budgets.first_pass);
            // A budget refusal is not final yet; the retry reports it.
            if let Some(progress) = progress {
                if !extraction.is_budget_refusal() {
                    progress.finish_file(false, extraction.is_parse_failure());
                }
            }
            extraction
        })
        .collect();
    let report = retry_budget_refusals(files, &mut extractions, progress, budgets, cancel);
    (extractions, report)
}

/// [`retry_budget_refusals`] with a callback after each re-run file, given its
/// index. The seam lets a caller (or a test) act at a deterministic point of
/// the serial retry, such as tripping `cancel` after the Nth file, without
/// racing a real parse's wall time.
///
/// Re-run, serially and under `budgets.retry`, every file whose extraction was
/// refused for budget, replacing that extraction in place.
///
/// Serial because the refusal is usually self-inflicted: the parallel pass runs
/// one file per core, and under machine load a legitimate large file's wall
/// time stretches past the budget. Alone, it does not. Files are retried until
/// `budgets.retry_total` has elapsed since the first one; the rest stay
/// refused and are counted as `not_retried`. A file that starts with less than
/// `budgets.retry` of that time left gets only what is left, so the phase ends
/// at `retry_total` plus the budget's check granularity, never plus a whole
/// `retry`; one cut short that way is counted as retried and, being refused
/// again, as still refused. `cancel` is checked before each.
/// Only budget refusals are retried: a grammar fault, a depth
/// refusal or a malformed notebook fails the same way at any budget, and is
/// left exactly as the first pass reported it.
///
/// `extractions[i]` must be the first-pass result for `files[i]`. When
/// `progress` is given, every budget-refused file is counted here (the first
/// pass withholds it), as failed only if it is still refused.
#[cfg(feature = "parse")]
pub fn retry_budget_refusals_observing(
    files: &[FileRef],
    extractions: &mut [Extraction],
    progress: Option<&progress::FileProgress>,
    budgets: ParseBudgets,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    after_retry: &mut dyn FnMut(usize),
) -> BudgetRetryReport {
    debug_assert_eq!(files.len(), extractions.len());
    let refused: Vec<usize> = extractions
        .iter()
        .enumerate()
        .filter(|(_, extraction)| extraction.is_budget_refusal())
        .map(|(index, _)| index)
        .collect();
    let mut report = BudgetRetryReport {
        first_pass_refused: refused.len(),
        ..BudgetRetryReport::default()
    };
    // The deadline runs from the first file of the retry phase, not from the
    // first pass: the first pass is the work being repaired, and charging it
    // here would starve the repair exactly when the host is slowest.
    let phase_started = std::time::Instant::now();
    for index in refused {
        let cancelled = cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
        // What the final reason says happened after the first pass, so a
        // reader of `parse_failed` can tell the three refusals apart.
        // The deadline is decided first: a file past it was never going to be
        // retried, so a cancel arriving after it passed must not turn it into
        // a cancelled file and discard a finished build.
        let remaining = budgets.retry_total.saturating_sub(phase_started.elapsed());
        let verdict = if remaining.is_zero() {
            report.not_retried += 1;
            format!(
                "; not retried: the serial retry phase passed its {:?} deadline",
                budgets.retry_total
            )
        } else if cancelled {
            report.not_retried += 1;
            report.cancelled += 1;
            "; not retried: the build was cancelled before the serial retry reached this file"
                .to_string()
        } else {
            report.retried += 1;
            let file = &files[index];
            // The deadline bounds the phase, not only the gap between files: a
            // file that starts with time left gets no more than that time, so
            // the phase ends at `retry_total` plus the budget's check
            // granularity rather than plus a whole `retry`.
            let budget = budgets.retry.min(remaining);
            extractions[index] = extract_file_with_budget(file.path, file.source, budget);
            after_retry(index);
            if !extractions[index].is_budget_refusal() {
                report.recovered += 1;
            }
            if budget < budgets.retry {
                format!(
                    "; refused again by the serial retry: cut short at the {budget:?} left of \
                     its {:?} phase deadline, under a {:?} retry budget",
                    budgets.retry_total, budgets.retry
                )
            } else {
                format!(
                    "; refused again by the serial retry at the {:?} budget",
                    budgets.retry
                )
            }
        };
        if extractions[index].is_budget_refusal() {
            if let model::ParseOutcome::Failed { reason } = &mut extractions[index].parse_outcome {
                reason.push_str(&verdict);
            }
        }
        let still_refused = extractions[index].is_budget_refusal();
        if still_refused {
            report.still_refused_total += 1;
            if report.still_refused.len() < MAX_NAMED_BUDGET_REFUSALS {
                report.still_refused.push(files[index].path.to_string());
            }
        }
        if let Some(progress) = progress {
            progress.finish_file(false, extractions[index].is_parse_failure());
        }
    }
    if let Some(progress) = progress {
        progress.record_budget_retry(progress::BudgetRetryCounts {
            refused: report.first_pass_refused,
            retried: report.retried,
            recovered: report.recovered,
            not_retried: report.not_retried,
            still_refused: report.still_refused_total,
        });
    }
    report
}

/// Re-run, serially and under `budgets.retry`, every budget-refused file; see
/// [`retry_budget_refusals_observing`] for the semantics.
#[cfg(feature = "parse")]
pub fn retry_budget_refusals(
    files: &[FileRef],
    extractions: &mut [Extraction],
    progress: Option<&progress::FileProgress>,
    budgets: ParseBudgets,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> BudgetRetryReport {
    retry_budget_refusals_observing(files, extractions, progress, budgets, cancel, &mut |_| {})
}

#[cfg(test)]
mod content_hash_tests {
    use super::{fnv1a64, fold_length, source_identity, source_identity_bytes};

    #[test]
    fn fnv1a64_is_pinned() {
        assert_eq!(fnv1a64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a64(b"hello"), 0xa430d84680aabd0b);
    }

    /// Computed by an independent implementation of the same formula
    /// (`fold_length(fnv1a64(x), len(x))`), not by this crate.
    #[test]
    fn source_identity_is_pinned_and_is_not_plain_fnv() {
        assert_eq!(source_identity(""), 0xaf63bd4c8601b7df);
        assert_eq!(source_identity("hello"), 0x47ea7c68ae9dc986);
        assert_ne!(source_identity(""), fnv1a64(b""));
        assert_ne!(source_identity("hello"), fnv1a64(b"hello"));
        assert_eq!(
            source_identity("hello"),
            source_identity_bytes(b"hello"),
            "the &str entry point is the byte entry point"
        );
    }

    /// `d5 6b b9 53 42 87 08 36` hashes to 0 under FNV-1a 64 (the zero-hash
    /// input from the FNV reference material; the citation is not re-fetched
    /// here, the value is recomputed). State 0 is sticky under a `0x00` byte, so
    /// appending one gives a second, longer input with the same FNV.
    ///
    /// The input is not valid UTF-8, so it cannot be reached through `&str` and
    /// a real indexed file never holds it (discovery drops non-UTF-8 files).
    /// The test is byte-level because the guarantee under test is the
    /// function's, not the walker's.
    #[test]
    fn two_inputs_with_one_fnv_and_different_lengths_get_different_identities() {
        let x: [u8; 8] = [0xd5, 0x6b, 0xb9, 0x53, 0x42, 0x87, 0x08, 0x36];
        let mut x0 = x.to_vec();
        x0.push(0);
        let mut xs = x.to_vec();
        xs.push(b'x');
        let mut x0s = x.to_vec();
        x0s.extend_from_slice(&[0, b'x']);

        for (short, long) in [(x.to_vec(), x0), (xs, x0s)] {
            assert_eq!(
                fnv1a64(&short),
                fnv1a64(&long),
                "control: the pair is a real FNV-1a 64 collision"
            );
            assert_ne!(short.len(), long.len());
            assert_ne!(
                source_identity_bytes(&short),
                source_identity_bytes(&long),
                "length must separate a collision of different lengths"
            );
        }
        assert_eq!(fnv1a64(&x), 0);
    }

    /// For one fixed FNV state the fold is injective in the length (XOR with a
    /// fixed value and multiplication by an odd constant are bijections mod
    /// 2^64), which is the exact guarantee the doc states.
    #[test]
    fn the_fold_separates_every_length_for_a_fixed_state() {
        let states = [
            0,
            1,
            1 << 63,
            u64::MAX,
            0xcbf29ce484222325,
            0xa430d84680aabd0b,
        ];
        let lens: [u64; 8] = [0, 1, 2, 255, 256, 1 << 20, (1 << 20) + 1, u64::MAX];
        for h in states {
            let seen: std::collections::BTreeSet<u64> =
                lens.iter().map(|len| fold_length(h, *len)).collect();
            assert_eq!(seen.len(), lens.len(), "state {h:#x} aliased two lengths");
        }
    }

    /// The fold is not "plain FNV of the bytes plus one length byte": that
    /// structure would let a v99 row of `x ‖ [len]` alias the v100 identity of
    /// `x`. It holds for every non-empty input; the empty input is the one
    /// structural alias (`0 * K == 0`, so it equals plain FNV of a lone `0x00`
    /// byte), which the `:extract-v100` analyzer string, not the value, keeps
    /// away from a v99 row.
    #[test]
    fn the_fold_does_not_alias_an_appended_length_byte() {
        assert_eq!(
            source_identity(""),
            fnv1a64(&[0]),
            "the documented exception"
        );
        for src in ["a", "hello", "fn main() {}\n"] {
            let mut appended = src.as_bytes().to_vec();
            appended.push(src.len() as u8);
            assert_ne!(source_identity(src), fnv1a64(&appended), "{src:?}");
        }
    }
}

/// Collect indexable source files under `root` as owned `(relative_path, source)` pairs.
/// Skips non-source paths and unreadable / non-UTF8 files (fail-closed: omit, do not invent).
/// The key a repo-relative path is stored under: `/`-separated, spelled the
/// same on every host.
///
/// On Windows `\` is the separator and is folded to `/`. Everywhere else it is
/// an ordinary byte of a file name, and folding it there made `src/a\b.py` and
/// `src/a/b.py` one key: discovery yielded both, so whichever was written last
/// owned the row and the other file silently vanished from the graph. A key
/// cannot spell that name without colliding, so it is refused, with the reason
/// — a hole a reader can see, as `NonUtf8Path` is for a name UTF-8 cannot
/// spell.
pub fn repo_relative_key(relative: &str) -> Result<String, DiscoverySkipReason> {
    if cfg!(windows) {
        return Ok(relative.replace('\\', "/"));
    }
    if relative.contains('\\') {
        return Err(DiscoverySkipReason::Unreadable {
            reason: "a backslash in a file name is a path separator on Windows, so this \
                     name cannot be stored without colliding with a real path; refused"
                .to_string(),
        });
    }
    Ok(relative.to_string())
}

pub fn collect_sources(root: &Path) -> anyhow::Result<Vec<(String, String)>> {
    let (sources, _) = collect_sources_with_report(root)?;
    Ok(sources)
}

/// The path a walker error is *about*, when it is about one.
///
/// `ignore::Error` wraps the underlying failure in `WithPath`/`WithDepth`/
/// `WithLineNumber` layers and exposes no accessor for the path, so this
/// unwraps them. `Loop` names two paths — the ancestor and the child that
/// points back at it — and the child is the entry the walk actually stopped
/// on, which is the one to record.
///
/// `None` means the failure names no path at all, and the caller must not
/// treat it as an entry it can step over.
pub(crate) fn walk_error_path(error: &ignore::Error) -> Option<&Path> {
    match error {
        ignore::Error::WithPath { path, .. } => Some(path),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            walk_error_path(err)
        }
        ignore::Error::Loop { child, .. } => Some(child),
        ignore::Error::Partial(errors) => errors.iter().find_map(walk_error_path),
        _ => None,
    }
}

/// Where a symlinked candidate actually points, when that is outside `root`.
///
/// Public because the *freshness inventory* has to ask the same question and
/// get the same answer. `freshness::keep_indexable` and this walk each decide
/// what the map covers; two implementations of "does this path leave the
/// repository" is how they come to disagree, and a disagreement there makes a
/// map permanently stale on a file it deliberately never indexed.
///
/// `None` for anything that is not a symlink — the ordinary case, and one stat
/// — and for a symlink whose target resolves inside the repository, which is
/// the monorepo's shared config or vendored header and whose bytes the walk
/// reaches under their real name regardless.
///
/// Both roots are canonicalised before the comparison. A lexical prefix test
/// answers "inside" for `../../elsewhere/secret.py` and for any root reached
/// through a symlink of its own, which on macOS is every path under
/// `std::env::temp_dir()`.
///
/// A dangling link answers `Some`: its target is definitely not there, which is
/// a fact about the link. A link that will not resolve for any *other* reason —
/// a loop, a parent that lost `+x`, a stale mount — answers `None` here,
/// because containment is then unknown rather than disproven, and [`candidate_kind`]
/// reports it as `Undecidable` so the caller can decide what unknown costs it.
/// A caller that needs "not indexable" rather than "proven outside" must still
/// test the path itself; `freshness::keep_indexable`'s trailing `is_file()`
/// does exactly that.
pub fn escapes_root(root: &Path, path: &Path) -> Option<String> {
    match candidate_kind(root, path) {
        CandidateKind::Refused(DiscoverySkipReason::EscapesRoot { target }) => Some(target),
        _ => None,
    }
}

/// What discovery makes of one path, before anything reads its bytes.
///
/// The variants a caller must not collapse into each other are the point:
/// "refused", "absent" and "the stat could not run" have three different
/// consequences, and every place that answered them with one `bool` got at
/// least one of them wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateKind {
    /// A regular file, or a symlink to one that stays inside the repository.
    /// An ordinary source candidate under its own name.
    ///
    /// `bytes` is the size of the bytes that would actually be read — the
    /// *target's* through a link. `ignore::DirEntry::metadata()` reports the
    /// link's own size instead (a path length, tens of bytes), which is how a
    /// 30 MB file reached `read_to_string` under a symlink whose stat said it
    /// was nowhere near `MAX_SOURCE_BYTES`.
    File { bytes: u64 },
    /// A real directory. The walk descends it; the drain expands it.
    Directory,
    /// A symlink to a directory inside the repository. Neither path descends a
    /// link, and the files under the target are reached under their real names,
    /// so this path is not itself work.
    LinkedDirectory,
    /// A socket, fifo or device — or a link to one. Never a source.
    Other,
    /// The path leaves the repository, or will not resolve to say either way.
    /// Carries the reason discovery records, so both callers report one thing.
    Refused(DiscoverySkipReason),
    /// Nothing is there. The *only* verdict that may be read as a deletion.
    Absent,
    /// The filesystem could not answer. Containment is unknown, and unknown is
    /// not absence: ELOOP, EACCES on a parent, ESTALE on a mount all land here.
    Undecidable(String),
}

/// The one owner of "is this path something this repository contains, and what
/// is it?" — for the cold walk in [`collect_sources_with_report`] and for the
/// drain's `classify_pending_entry` alike.
///
/// The two used to answer it separately and disagreed about exactly one shape.
/// The cold walk kept a symlinked file whose target resolves inside the root
/// (a monorepo's shared config, a vendored header: the bytes are the
/// repository's either way) and refused only one that escapes it. The drain
/// refused **every** symlink, as "not a regular file or directory". Measured:
/// a cold build indexed `src/util.py -> shared/util.py`, and the next drain of
/// that path deleted the queued row as structurally unprocessable — so the
/// edit was dropped, the stored extraction went stale, and `status` went on
/// reporting fresh. The cold walk's rule is the one that survives, and it is
/// stated here once.
///
/// One `symlink_metadata` for the ordinary case, which is what `is_file()`
/// cost before — and unlike `is_file()` it does not collapse a dangling link,
/// a link loop and a link to a directory into the same silent `false`.
pub fn candidate_kind(root: &Path, path: &Path) -> CandidateKind {
    let link = match fs::symlink_metadata(path) {
        Ok(link) => link,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return CandidateKind::Absent,
        Err(error) => return CandidateKind::Undecidable(error.to_string()),
    };
    if !link.file_type().is_symlink() {
        return kind_of(&link);
    }
    // Both roots are canonicalised before the comparison. A lexical prefix test
    // answers "inside" for `../../elsewhere/secret.py` and for any root reached
    // through a symlink of its own, which on macOS is every path under
    // `std::env::temp_dir()`.
    //
    // Fail-closed when the target will not resolve. Containment is then
    // *unknown*, and unknown must not be recorded as proven-inside — but which
    // kind of unknown decides what the drain may do about it, so the two are
    // kept apart here rather than collapsed into one refusal.
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let target = match path.canonicalize() {
        Ok(target) => target,
        // The link dangles. That is a fact about the link, not about this
        // attempt: the target is not there, a full build writes no rows for the
        // path, and the drain may remove any it already wrote.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return CandidateKind::Refused(DiscoverySkipReason::EscapesRoot {
                target: format!("target could not be resolved: {error}"),
            })
        }
        // Every other resolution failure — a loop, a parent that lost `+x`, a
        // stale handle on a mount — is a question that could not be answered.
        // The walk records it as a refusal (below) because it read nothing; the
        // drain retries it, because *its* verdict deletes the file's rows and a
        // wrongly-dropped row is a symbol the dead-code pass is then free to
        // call unreferenced.
        Err(error) => return CandidateKind::Undecidable(error.to_string()),
    };
    if !target.starts_with(&canonical_root) {
        return CandidateKind::Refused(DiscoverySkipReason::EscapesRoot {
            target: target.to_string_lossy().into_owned(),
        });
    }
    match fs::metadata(&target) {
        // Inside the repository, so the link is transparent — except for a
        // directory, which neither path descends through a link.
        Ok(metadata) if metadata.is_dir() => CandidateKind::LinkedDirectory,
        Ok(metadata) => kind_of(&metadata),
        // `canonicalize` resolved it a syscall ago, so this is a race or a mode
        // change, not proof the target was never there.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CandidateKind::Absent,
        Err(error) => CandidateKind::Undecidable(error.to_string()),
    }
}

fn kind_of(metadata: &fs::Metadata) -> CandidateKind {
    if metadata.is_dir() {
        CandidateKind::Directory
    } else if metadata.is_file() {
        CandidateKind::File {
            bytes: metadata.len(),
        }
    } else {
        CandidateKind::Other
    }
}

/// A discovered tree: every source discovery admitted, and what it refused.
///
/// Discovery and extraction used to be a single step, so the only way to learn
/// what a tree *contains* was to extract it — and the unchanged check, which
/// needs nothing but `(path, content_hash)`, paid a full extraction round-trip
/// per file to get it. Measured on this repository (1,311 files): 213–254 ms of
/// a ~300 ms no-op scan went into cache lookups and JSON deserialization whose
/// entire result was then discarded. Splitting discovery from extraction lets a
/// caller reach the same verdict from hashes alone.
#[derive(Debug, Default)]
pub struct ScannedTree {
    /// `(repo-relative path, source)` for every admitted file, sorted by path.
    pub sources: Vec<(String, String)>,
    /// Every candidate discovery admitted or refused.
    pub report: DiscoveryReport,
}

impl ScannedTree {
    /// `(path, content_hash)` for every admitted file.
    ///
    /// This is exactly the identity an `Extraction` carries. Every construction
    /// site sets `content_hash: source_identity(source)` over the same bytes
    /// discovery read (`treesitter.rs` — the parsed, refused and unavailable
    /// arms alike; `notebook.rs` builds on the same base), and `file_path` is
    /// the discovery path. A cached payload is only ever returned for a key
    /// built from those same bytes, and only when its `file_path` matches. So a
    /// caller comparing these pairs against a stored generation reaches the
    /// verdict extraction would have produced, without extracting.
    pub fn file_hashes(&self) -> Vec<(&str, u64)> {
        self.sources
            .par_iter()
            .map(|(path, source)| (path.as_str(), source_identity(source)))
            .collect()
    }

    /// Whether this tree is, file for file, the one `previous` describes.
    ///
    /// Fails closed on any disagreement in either direction: a differing file
    /// count, a path only one side holds, or a single differing hash. The
    /// comparison is per path rather than over a multiset of hashes because a
    /// rename with byte-identical content leaves the count and every hash
    /// intact while changing the graph.
    pub fn matches_file_hashes(&self, previous: &BTreeMap<String, u64>) -> bool {
        previous.len() == self.sources.len() && self.file_delta(previous).is_unchanged()
    }

    pub fn file_delta(&self, previous: &BTreeMap<String, u64>) -> progress::FileDelta {
        self.file_delta_with_samples(previous, 0).0
    }

    /// Like [`Self::file_delta`], and collect up to `sample_cap` differing paths
    /// (added, then changed, then removed or over the limit) so a status
    /// surface can name them.
    pub fn file_delta_with_samples(
        &self,
        previous: &BTreeMap<String, u64>,
        sample_cap: usize,
    ) -> (progress::FileDelta, Vec<String>) {
        let mut delta = progress::FileDelta::default();
        let mut samples = Vec::new();
        let mut push = |path: &str| {
            if samples.len() < sample_cap {
                samples.push(path.to_string());
            }
        };
        let current: BTreeMap<&str, u64> = self.file_hashes().into_iter().collect();
        for (path, hash) in &current {
            match previous.get(*path) {
                None => {
                    delta.added += 1;
                    push(path);
                }
                Some(stored) if stored == hash => delta.unchanged += 1,
                Some(_) => {
                    delta.changed += 1;
                    push(path);
                }
            }
        }
        let over_limit: std::collections::BTreeSet<&str> = self
            .report
            .over_limit()
            .map(|(path, _, _)| path.as_str())
            .collect();
        for path in previous.keys() {
            if !current.contains_key(path.as_str()) {
                if over_limit.contains(path.as_str()) {
                    delta.over_limit += 1;
                } else {
                    delta.removed += 1;
                }
                push(path);
            }
        }
        (delta, samples)
    }
}

/// Collect source files and report each admitted or rejected candidate.
/// Gitignored paths are rejected by the walker before they become candidates.
pub fn collect_sources_with_report(
    root: &Path,
) -> anyhow::Result<(Vec<(String, String)>, DiscoveryReport)> {
    let scanned = scan_tree(root)?;
    Ok((scanned.sources, scanned.report))
}

/// Walk `root` and read every admitted source.
///
/// The walk is sequential — it is one `readdir` chain, and the gitignore
/// matcher it drives is stateful — but the reads are not, and doing them inline
/// in the walk loop made discovery single-threaded over the whole corpus.
/// Splitting the two costs one `PathBuf` per candidate and buys the read
/// parallelism. Ordering is not at stake: both outputs are sorted by path
/// before this returns, exactly as they were when the reads were inline.
/// Read one discovered source. The reader is shared with source verification.
pub fn read_source(path: &Path) -> std::io::Result<String> {
    read_source_with_limit(path, MAX_SOURCE_BYTES)
}

/// Read a regular UTF-8 file with a caller's tighter byte ceiling. The source
/// ceiling remains an upper bound; source and manifest readers share the same
/// nonblocking open, descriptor checks and replacement detection.
pub fn read_source_with_limit(path: &Path, byte_limit: u64) -> std::io::Result<String> {
    use std::io::Read;
    let byte_limit = byte_limit.min(MAX_SOURCE_BYTES);
    let refused = |reason| std::io::Error::new(std::io::ErrorKind::InvalidData, reason);
    let mut options = fs::OpenOptions::new();
    options.read(true);
    // A candidate replaced with a FIFO must not hang before metadata can be
    // checked. Nonblocking mode has no effect on regular files.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options.open(path)?;
    let before = file.metadata()?;
    if !before.is_file() {
        return Err(refused("source is not a regular file"));
    }
    if before.len() > byte_limit {
        return Err(refused(&format!(
            "source changed or exceeds the {byte_limit} byte read ceiling"
        )));
    }
    let modified = before.modified()?;
    let mut bytes = Vec::with_capacity(before.len() as usize);
    file.by_ref().take(byte_limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > byte_limit {
        return Err(refused(&format!(
            "source changed or exceeds the {byte_limit} byte read ceiling"
        )));
    }
    let after = file.metadata()?;
    let current = fs::metadata(path)?;
    if !current.is_file()
        || before.len() != after.len()
        || after.len() != bytes.len() as u64
        || modified != after.modified()?
        || modified != current.modified()?
        || before.len() != current.len()
    {
        return Err(refused("source changed while being read"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != current.dev() || before.ino() != current.ino() {
            return Err(refused("source was replaced while being read"));
        }
    }
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

pub fn scan_tree(root: &Path) -> anyhow::Result<ScannedTree> {
    scan_tree_with_progress(root, None)
}

pub fn scan_tree_with_progress(
    root: &Path,
    progress: Option<&progress::FileProgress>,
) -> anyhow::Result<ScannedTree> {
    scan_tree_inner(root, progress, None, None)
}

/// [`scan_tree`] that stops when `cancel` is set, returning [`BuildCancelled`]
/// (downcastable from the error) instead of a partial tree.
///
/// The flag is read once per directory entry during the walk and once per file
/// during the read, so a tree of any size stops within one entry of the flag
/// being set. A cancelled scan returns nothing a caller could mistake for the
/// tree: an incomplete inventory compared with stored hashes would read as a
/// mass deletion.
pub fn scan_tree_cancellable(
    root: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> anyhow::Result<ScannedTree> {
    scan_tree_inner(root, None, Some(cancel), None)
}

/// [`scan_tree_cancellable`] that also refuses a tree whose source text exceeds
/// `max_source_bytes`, returning [`ScanBudgetExceeded`] (downcastable from the
/// error). A scan holds every source it reads in memory, so a caller that runs
/// beside a long-lived process (the MCP server's lazy freshness walk) bounds it.
/// Reading stops once the total passes the limit; the overshoot is at most one
/// file ([`MAX_SOURCE_BYTES`]) per reading thread.
pub fn scan_tree_bounded(
    root: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    max_source_bytes: u64,
) -> anyhow::Result<ScannedTree> {
    scan_tree_inner(root, None, Some(cancel), Some(max_source_bytes))
}

fn scan_tree_inner(
    root: &Path,
    progress: Option<&progress::FileProgress>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    max_source_bytes: Option<u64>,
) -> anyhow::Result<ScannedTree> {
    let cancelled = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    let (candidates, mut report) = walk_candidates(root, cancel)?;
    if let Some(progress) = progress {
        progress.start(candidates.len());
    }

    let held = std::sync::atomic::AtomicU64::new(0);
    let over_budget = || {
        max_source_bytes
            .is_some_and(|limit| held.load(std::sync::atomic::Ordering::Relaxed) > limit)
    };
    let read: Vec<Result<(String, String), (String, DiscoverySkipReason)>> = candidates
        .into_par_iter()
        .map(|(relative, absolute)| {
            if cancelled() || over_budget() {
                return Err((
                    relative,
                    DiscoverySkipReason::Unreadable {
                        reason: "scan cancelled".to_string(),
                    },
                ));
            }
            let result = match read_source(&absolute) {
                Ok(source) => {
                    held.fetch_add(source.len() as u64, std::sync::atomic::Ordering::Relaxed);
                    Ok((relative, source))
                }
                Err(error) => Err((
                    relative,
                    DiscoverySkipReason::Unreadable {
                        reason: error.to_string(),
                    },
                )),
            };
            if let Some(progress) = progress {
                progress.finish_file(false, result.is_err());
            }
            result
        })
        .collect();
    if cancelled() {
        return Err(BuildCancelled.into());
    }
    if let Some(limit_bytes) = max_source_bytes.filter(|_| over_budget()) {
        return Err(ScanBudgetExceeded { limit_bytes }.into());
    }

    let mut sources = Vec::with_capacity(read.len());
    for outcome in read {
        match outcome {
            Ok((relative, source)) => {
                report.yielded_paths.push(relative.clone());
                sources.push((relative, source));
            }
            Err(skip) => report.skipped_paths.push(skip),
        }
    }

    sources.sort_by(|left, right| left.0.cmp(&right.0));
    report.yielded_paths.sort();
    report
        .skipped_paths
        .sort_by(|left, right| left.0.cmp(&right.0));
    Ok(ScannedTree { sources, report })
}

/// The walk half of [`scan_tree`]: every candidate that survived the ignore
/// rules, the extension test and the size ceiling, as `(relative, absolute)`.
fn walk_candidates(
    root: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<(Vec<(String, PathBuf)>, DiscoveryReport)> {
    // A root that exists and is not a directory was never examined. `ignore`
    // walks a file root by yielding the file itself, so a build pointed at a
    // regular file "ran" with zero candidates and wrote a generation that read
    // as an empty repository — the check-that-could-not-run reporting as one
    // that ran, in the exact shape the fatal-root rule below refuses for a root
    // it cannot open. Measured through the release binary: `devmap build
    // <file>` exited 0 with `files_indexed: 0`; `devmap build <missing>` exited
    // 1. A missing root is left to the walker, whose error already names it;
    // `metadata` follows links, so a link to a directory is a directory.
    if let Ok(metadata) = fs::metadata(root) {
        if !metadata.is_dir() {
            anyhow::bail!(
                "{}: not a directory; a build root must be a directory",
                root.display()
            );
        }
    }

    let mut out = Vec::new();
    let mut report = DiscoveryReport::default();

    // K7: prune tagged cache directories at the directory, not per file.
    //
    // `filter_entry` returning false for a directory stops the walk descending
    // into it, so a cargo output tree costs one `open` instead of a stat and an
    // extension test for each of its tens of thousands of files. Doing it here
    // rather than in `is_indexable_source` is deliberate: that predicate is a
    // pure function of a path string, and this question can only be answered by
    // reading the filesystem.
    //
    // The pruned directories are recorded so the report can say what was
    // skipped wholesale. `Arc<Mutex<_>>` because `filter_entry` takes a
    // `Fn + Send + Sync + 'static`, and this is the honest way to get an answer
    // back out of it.
    let policy = std::sync::Arc::new(PathPolicy::for_root(root));
    let policy_filter = std::sync::Arc::clone(&policy);
    let pruned: std::sync::Arc<std::sync::Mutex<BTreeMap<String, DiscoverySkipReason>>> =
        std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let unreadable = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let unreadable_writer = std::sync::Arc::clone(&unreadable);
    let walk_root = root.to_path_buf();
    let pruned_writer = std::sync::Arc::clone(&pruned);
    let walker = walk_builder_with_filter(root, None, move |entry| {
        if !entry.file_type().is_some_and(|kind| kind.is_dir()) {
            return true;
        }
        // Never prune the root the caller asked for: pointing devmap at a
        // tagged directory is a request, not an accident.
        if entry.path() == walk_root {
            return true;
        }
        if let Ok(relative) = entry.path().strip_prefix(&walk_root) {
            if let Some(rel_str) = relative.to_str() {
                if let Ok(rel_key) = repo_relative_key(rel_str) {
                    if let Some(reason) = policy_filter.evaluate_dir(&rel_key) {
                        recover_lock(&pruned_writer).insert(rel_key, reason);
                        return false;
                    }
                }
            }
        }
        match is_cache_directory(entry.path()) {
            Ok(false) => return true,
            Ok(true) => {}
            Err(error) => {
                if let Ok(relative) = entry.path().strip_prefix(&walk_root) {
                    recover_lock(&unreadable_writer).insert(
                        relative.to_string_lossy().replace('\\', "/"),
                        error.to_string(),
                    );
                }
                return false;
            }
        }
        if let Ok(relative) = entry.path().strip_prefix(&walk_root) {
            recover_lock(&pruned_writer).insert(
                relative.to_string_lossy().replace('\\', "/"),
                DiscoverySkipReason::NonSource,
            );
        }
        false
    })
    .build();

    for result in walker {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(BuildCancelled.into());
        }
        let entry = match result {
            Ok(entry) => entry,
            // A path below the root that the walker could not descend into or
            // stat. Recorded and stepped over, not fatal.
            //
            // The `?` that used to be here made one `chmod 000` directory cost
            // the entire map: measured on a tree of eight ordinary sources plus
            // one unreadable directory, `devmap build` exited 1 with a single
            // JSON error and `status` then reported `node_count: 0`, "nothing
            // has been indexed yet". An unreadable *file* three lines below is
            // recorded as `Unreadable` and skipped, and the build describes the
            // rest of the repository — two spellings of "this indexer could not
            // read that path", one a hole and one a dead build. A root-owned
            // build directory, an object pack with odd modes or a mount that
            // lost `+x` are ordinary; none of them is a reason to refuse to
            // describe everything else.
            //
            // The root itself stays fatal, below: a root that could not be
            // opened was never examined, and answering "no sources here" for
            // one is a check that could not run reporting as a check that ran.
            Err(error) => {
                let named = walk_error_path(&error)
                    .and_then(|path| path.strip_prefix(root).ok().map(Path::to_path_buf))
                    .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                    .filter(|relative| !relative.is_empty());
                match named {
                    Some(relative) => report.skipped_paths.push((
                        relative,
                        DiscoverySkipReason::Unreadable {
                            reason: error.to_string(),
                        },
                    )),
                    // Either the error names the root, or it names nothing at
                    // all — a `.gitignore` this walk could not read, say. Both
                    // are about the pass as a whole rather than about one entry
                    // under it, and neither can be stepped over.
                    None => return Err(error.into()),
                }
                continue;
            }
        };
        let p = entry.path();
        // What this path is, at the one owner the drain also asks
        // ([`candidate_kind`]) — and asked *before* anything follows the link.
        // `is_file()` follows it and answers `false` for a dangling link, a
        // link loop and a link to a directory alike, so the report said nothing
        // at all about a `src/x.py -> /nowhere`: not indexed, not refused, not
        // mentioned.
        let candidate = match candidate_kind(root, p) {
            // The candidate, sized by the bytes that would actually be read.
            CandidateKind::File { bytes } => Ok(bytes),
            // Recorded under the link's own name, once past the source gate.
            CandidateKind::Refused(reason) => Err(reason),
            // A path this walk was pointed at and could not read is the same
            // hole as one it was refused, whatever the errno: `Unreadable` is
            // what the walker's own errors are already recorded as.
            CandidateKind::Undecidable(reason) => Err(DiscoverySkipReason::Unreadable { reason }),
            // Stepped over without a word, exactly as `!is_file()` did: a real
            // directory (the walk descends it itself), a link to one (neither
            // path descends a link, and its files are reached under their real
            // names), a socket, and a path that vanished between the walker
            // naming it and this stat.
            CandidateKind::Directory
            | CandidateKind::LinkedDirectory
            | CandidateKind::Other
            | CandidateKind::Absent => continue,
        };
        let Ok(rel) = p.strip_prefix(root) else {
            continue;
        };
        let Some(rel_str) = rel.to_str() else {
            report.skipped_paths.push((
                rel.to_string_lossy().into_owned(),
                DiscoverySkipReason::NonUtf8Path,
            ));
            continue;
        };
        let rel_str = match repo_relative_key(rel_str) {
            Ok(key) => key,
            // A hole only where a source file was lost: `notes\todo.txt` is
            // passed over like any other non-source name, or every repository
            // holding one would read as permanently degraded.
            Err(reason) => {
                let reason = match policy.evaluate(rel_str) {
                    PathVerdict::Indexable => reason,
                    PathVerdict::NotSource => DiscoverySkipReason::NonSource,
                    PathVerdict::ExcludedByPolicy { rule } => {
                        DiscoverySkipReason::ExcludedByPolicy { rule }
                    }
                };
                report.skipped_paths.push((rel_str.to_string(), reason));
                continue;
            }
        };
        if let Err(reason @ DiscoverySkipReason::EscapesRoot { .. }) = &candidate {
            if !policy.is_excluded(&rel_str) && fs::metadata(p).is_ok_and(|target| target.is_dir())
            {
                report.skipped_paths.push((rel_str, reason.clone()));
                continue;
            }
        }
        match policy.evaluate(&rel_str) {
            PathVerdict::Indexable => {}
            PathVerdict::NotSource => {
                report
                    .skipped_paths
                    .push((rel_str, DiscoverySkipReason::NonSource));
                continue;
            }
            PathVerdict::ExcludedByPolicy { rule } => {
                report
                    .skipped_paths
                    .push((rel_str, DiscoverySkipReason::ExcludedByPolicy { rule }));
                continue;
            }
        }
        // Containment, from the verdict already taken above.
        //
        // `preview` refuses a `--file` that "resolves outside the indexed
        // repository root". This walk enforced nothing: `WalkBuilder` is
        // configured not to *descend* through symlinks, so a symlinked
        // directory was never a way out — but `Path::is_file` and
        // `fs::read_to_string` both follow a link, so a single symlinked file
        // was read through without anyone asking where it pointed.
        //
        // Measured: a repository holding `src/creds.py -> <outside>/credentials.py`
        // indexed that file's symbols, reported `discovery_refused_files: 0`,
        // and `preview --file src/creds.py` then refused to show the very
        // symbols the build had just written — the two halves of one tool
        // disagreeing about where the repository ends, with the half that reads
        // the bytes being the permissive one.
        //
        // Recorded after the `is_indexable_source` gate above, deliberately: a
        // `node_modules -> /shared/node_modules` is not a source file, and
        // charging every repository that has one with permanent coverage loss
        // would make the marker useless.
        let bytes = match candidate {
            Ok(bytes) => bytes,
            Err(reason) => {
                report.skipped_paths.push((rel_str, reason));
                continue;
            }
        };
        if bytes > MAX_SOURCE_BYTES {
            report.skipped_paths.push((
                rel_str,
                DiscoverySkipReason::Oversized {
                    bytes,
                    limit: MAX_SOURCE_BYTES,
                },
            ));
            continue;
        }
        out.push((rel_str, p.to_path_buf()));
    }
    // Record each pruned cache directory once, as `NonSource`: a build cache is
    // the ordinary case, like a README beside the code, not a gap in coverage.
    // Recording it at all is what keeps the report honest about the subtree it
    // did not walk.
    for (directory, reason) in recover_lock(&pruned).iter() {
        report
            .skipped_paths
            .push((directory.clone(), reason.clone()));
    }

    for (directory, reason) in recover_lock(&unreadable).iter() {
        report.skipped_paths.push((
            directory.clone(),
            DiscoverySkipReason::Unreadable {
                reason: format!("CACHEDIR.TAG could not be examined: {reason}"),
            },
        ));
    }

    // Not sorted here: `scan_tree` sorts both outputs once the reads are in,
    // and the candidate order does not reach a caller.
    Ok((out, report))
}

/// Extract every indexable file under `root` (owned paths — no leaks).
#[cfg(feature = "parse")]
pub fn extract_tree(root: &Path) -> anyhow::Result<Vec<Extraction>> {
    Ok(extract_tree_with_report(root)?.0)
}

/// [`extract_tree`], keeping the discovery report it walked.
///
/// The one owner of the uncached whole-tree extraction. `devmap build --full`
/// wrote the walk, the `FileRef` mapping and the `extract_all` call out for
/// itself only because `extract_tree` dropped the report and the build needs it
/// to say what discovery refused — so the same three steps existed twice, and
/// the copy that was not this one was the one running in production. There is
/// now one, and the CLI calls it.
///
/// The report is returned rather than folded in: which skips are coverage loss
/// is [`crate::model::DiscoverySkipReason::is_refusal`]'s decision and the
/// caller's to act on, and this function has no business deciding what a
/// refusal costs a particular build.
#[cfg(feature = "parse")]
pub fn extract_tree_with_report(
    root: &Path,
) -> anyhow::Result<(Vec<Extraction>, crate::model::DiscoveryReport)> {
    let (sources, report) = collect_sources_with_report(root)?;
    let refs: Vec<FileRef> = sources
        .iter()
        .map(|(path, src)| FileRef {
            path: path.as_str(),
            source: src.as_str(),
        })
        .collect();
    Ok((extract_all(&refs), report))
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn uncached_progress_does_not_call_data_files_parse_failures() {
        let files = [
            FileRef {
                path: "notes.md",
                source: "# Notes",
            },
            FileRef {
                path: "data.json",
                source: "{}",
            },
            FileRef {
                path: "broken.ipynb",
                source: "not JSON",
            },
        ];
        let progress = progress::FileProgress::default();
        let extracted = extract_all_with_progress(&files, Some(&progress));
        assert_eq!(
            extracted
                .iter()
                .filter(|file| file.is_parse_failure())
                .count(),
            1
        );
        assert_eq!(progress.snapshot().failed, 1);
        assert_eq!(progress.snapshot().completed, 3);
    }

    #[test]
    fn extract_tree_skips_non_source_and_finds_py() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("devmap-extract-{}", stamp));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("pkg")).unwrap();
        fs::write(root.join("pkg/mod.py"), "def foo():\n    return 1\n").unwrap();
        fs::write(root.join("pkg/notes.bin"), b"\x00\x01\x02\xff").unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::write(root.join("target/debug/x.rs"), "fn ignored() {}\n").unwrap();

        let exts = extract_tree(&root).unwrap();
        assert_eq!(exts.len(), 1);
        assert_eq!(exts[0].file_path, "pkg/mod.py");
        assert!(exts[0].symbols.iter().any(|s| s.name == "foo"));

        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod discovery_bound_tests {
    use super::*;

    /// The source size limit is exclusive and is its declared value.
    ///
    /// `metadata.len() > MAX_SOURCE_BYTES` was mutable to `>=`, and the
    /// constant `1024 * 1024` to `1024 + 1024`. The limit is what stops a
    /// generated multi-megabyte file from being parsed and stored; shrunk to
    /// 2 KiB it silently skips most real sources, and every skip is recorded as
    /// `Oversized` rather than failing, so the map just gets quietly smaller.
    #[test]
    fn the_source_size_limit_is_its_declared_value_and_exclusive() {
        assert_eq!(MAX_SOURCE_BYTES, 1_048_576, "1 MiB source ceiling");

        let dir = std::env::temp_dir().join(format!(
            "devmap-size-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // Exactly at the limit is admitted.
        let at = dir.join("at.py");
        std::fs::write(&at, "#".repeat(MAX_SOURCE_BYTES as usize)).unwrap();
        // One byte past is skipped as oversized.
        let over = dir.join("over.py");
        std::fs::write(&over, "#".repeat(MAX_SOURCE_BYTES as usize + 1)).unwrap();

        let (sources, report) = collect_sources_with_report(&dir).unwrap();
        assert!(
            sources.iter().any(|(path, _)| path.ends_with("at.py")),
            "a source exactly at the limit must be admitted"
        );
        assert!(
            !sources.iter().any(|(path, _)| path.ends_with("over.py")),
            "a source past the limit must not be admitted"
        );
        assert!(
            report.skipped_paths.iter().any(|(path, reason)| {
                path.ends_with("over.py") && matches!(reason, DiscoverySkipReason::Oversized { .. })
            }),
            "the skip must be recorded as Oversized, not silently dropped: {:?}",
            report.skipped_paths
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, feature = "parse"))]
mod direct_input_bounds {
    #[test]
    fn direct_extraction_obeys_the_same_byte_ceiling_as_discovery() {
        let source = format!(
            "def oversized_probe():\n    return 1\n#{}",
            "x".repeat(super::MAX_SOURCE_BYTES as usize)
        );
        let extraction = super::extract_file("large.py", &source);
        assert!(
            matches!(extraction.parse_outcome, super::model::ParseOutcome::Failed { ref reason } if reason.contains("byte") && reason.contains("limit")),
            "{:?}",
            extraction.parse_outcome
        );
        assert_eq!(
            extraction.symbols.len(),
            1,
            "only the File node survives refusal"
        );
        assert!(extraction.calls.is_empty());
        let at_limit = "#".repeat(super::MAX_SOURCE_BYTES as usize);
        assert!(!super::extract_file("boundary.py", &at_limit).is_parse_failure());
    }
}

#[cfg(test)]
mod ignore_walk_stability_tests {
    use super::{is_gitignored_observed, WalkPhase};
    use std::path::{Path, PathBuf};

    fn scratch_repo(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "devmap-ignore-stability-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.py\n").unwrap();
        std::fs::write(root.join("agent.py"), "def owner(): pass\n").unwrap();
        std::fs::write(root.join("ignored.py"), "x = 1\n").unwrap();
        root.canonicalize().unwrap()
    }

    fn away(root: &Path) -> PathBuf {
        root.join("agent.away")
    }

    /// An editor's rename-away-and-back, landing around the walk.
    fn hide_during_walk(root: &Path, phase: WalkPhase) {
        match phase {
            WalkPhase::BeforeWalk => std::fs::rename(root.join("agent.py"), away(root)).unwrap(),
            WalkPhase::AfterWalk => std::fs::rename(away(root), root.join("agent.py")).unwrap(),
        }
    }

    /// The walk missed a source file because it was renamed away while the
    /// walk read its directory, and it was back by the time anyone looked. That
    /// is not an ignore verdict.
    #[test]
    fn a_walk_that_missed_a_moving_file_is_walked_again_not_called_ignored() {
        let root = scratch_repo("missed-once");
        let mut calls = 0;
        let (ignored, _) =
            is_gitignored_observed(&root, &root.join("agent.py"), false, &mut |phase| {
                if calls < 2 {
                    hide_during_walk(&root, phase);
                }
                calls += 1;
            })
            .unwrap();
        assert!(
            !ignored,
            "a source file that no rule names was called ignored because one walk missed it"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file gone when the walk ends is the absent-path case: fail open.
    #[test]
    fn a_file_that_vanished_under_the_walk_is_not_called_ignored() {
        let root = scratch_repo("vanished");
        let mut calls = 0;
        let (ignored, _) =
            is_gitignored_observed(&root, &root.join("agent.py"), false, &mut |phase| {
                if calls == 0 {
                    assert_eq!(phase, WalkPhase::BeforeWalk);
                    std::fs::remove_file(root.join("agent.py")).unwrap();
                }
                calls += 1;
            })
            .unwrap();
        assert!(!ignored);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An entry that will not hold still across any attempt is undecidable, and
    /// says so: the watcher fails open on an error and caches nothing. Unix
    /// only: Windows has no status-change time to see a rename away and back.
    #[cfg(unix)]
    #[test]
    fn an_entry_that_never_holds_still_is_undecidable_not_ignored() {
        let root = scratch_repo("churning");
        let verdict = is_gitignored_observed(&root, &root.join("agent.py"), false, &mut |phase| {
            hide_during_walk(&root, phase);
        });
        assert!(
            verdict.is_err(),
            "a path whose every walk was disturbed got a verdict: {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two walks in a row disturbed by a rename away and back, then a clean
    /// one: two misses alone are not a verdict when the entry moved under them.
    /// Unix only, for the reason above.
    #[cfg(unix)]
    #[test]
    fn two_disturbed_walks_then_a_clean_one_is_not_ignored() {
        let root = scratch_repo("twice");
        let mut calls = 0;
        let (ignored, _) =
            is_gitignored_observed(&root, &root.join("agent.py"), false, &mut |phase| {
                if calls < 4 {
                    hide_during_walk(&root, phase);
                }
                calls += 1;
            })
            .unwrap();
        assert!(
            !ignored,
            "two walks disturbed by a moving file were taken as two ignore misses"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An ignored file written to during every walk, as a log or build output
    /// is, keeps its verdict: a write in place is not a move, so it must not
    /// fall through to the undecidable error the watcher would fail open on.
    #[test]
    fn an_ignored_file_written_during_every_walk_is_still_ignored() {
        use std::io::Write;
        let root = scratch_repo("written");
        let target = root.join("ignored.py");
        let mut writes = 0u32;
        let verdict = is_gitignored_observed(&root, &target, false, &mut |_| {
            writes += 1;
            let mut log = std::fs::OpenOptions::new()
                .append(true)
                .open(&target)
                .unwrap();
            writeln!(log, "x = {writes}").unwrap();
            // Give the modification time a tick to move on coarse clocks.
            std::thread::sleep(std::time::Duration::from_millis(5));
        });
        assert!(
            matches!(verdict, Ok((true, _))),
            "an ignored file being written to was not called ignored: {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Positive control: a rule that names the file still ignores it, and an
    /// unnamed one still is not, with nothing moving.
    #[test]
    fn a_stable_file_keeps_its_ignore_verdict() {
        let root = scratch_repo("stable");
        let verdict = |name: &str| {
            is_gitignored_observed(&root, &root.join(name), false, &mut |_| {})
                .unwrap()
                .0
        };
        assert!(verdict("ignored.py"));
        assert!(!verdict("agent.py"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
