// The parsing frontend. Everything below the `parse` gate needs tree-sitter
// and its grammars; everything above it — the model types, language detection,
// go.mod parsing, the ignore rules — does not, and is what a *query* consumer
// actually uses.
pub mod androidmanifest;
pub mod buildfiles;
pub mod cache;
pub mod clonesig;
#[cfg(feature = "parse")]
mod cmacro;
pub mod composer;
pub mod csproj;
pub mod deref;
#[cfg(feature = "parse")]
mod entry_names;
// Pure text: the resolver reads Rust function headers with it, and has no tree.
#[cfg(feature = "parse")]
pub mod embedded;
pub mod fallback;
pub mod framework_registry;
pub mod frameworks;
pub mod gofacts;
pub mod gomod;
pub mod gradle;
#[cfg(feature = "parse")]
pub mod heritage;
pub mod intern;
#[cfg(feature = "parse")]
pub mod langcalls;
#[cfg(feature = "parse")]
pub(crate) mod langdecl;
pub mod rustsig;
pub mod swifttargets;
// Takes a `crate::syntax::Node` for the same reason `langimports` does, and is
// called from the same seam.
#[cfg(feature = "parse")]
pub mod langfields;
// Every extractor here takes a `crate::syntax::Node`, and the only caller is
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
pub mod quoted;
pub mod route_sites;

/// Which characters are escaped wherever outside text is shown to an agent or
/// a terminal. Ungated, and shared by the resolver and the query layer.
pub mod agent_text;

// Where state lives. Below the `parse` gate on purpose: a query-only consumer
// needs to find the store and the artifacts without linking a single grammar.
mod git_metadata;
pub mod packages;
pub mod paths;
#[cfg(windows)]
pub mod process;
pub mod progress;
pub mod safe_fs;
pub mod seams;
pub mod secret;
/// The bounded subprocess runner, re-exported at the path its callers have
/// always used by the kernel crates. The implementation lives in `dc-proc`
/// because nothing in this crate uses it, and `dc-verify` and `dc-regress`
/// need the same runner without depending on the kernel — a second copy is
/// the drift this module exists to prevent.
pub use dc_proc as subprocess;
pub use git_metadata::{git_metadata, GitMetadata};
pub mod stat_identity;
pub use stat_identity::{KnownHashes, StatIdentity};
// Needs the grammars: a notebook's cells are reconstructed and then handed to
// the real extractor, so this module is only meaningful with `parse` on.
#[cfg(feature = "parse")]
pub mod notebook;
#[cfg(feature = "parse")]
pub mod syntax;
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
// Structural object-shape facts for JS/TS/TSX/Svelte (factory return shapes,
// local initializers, structural type aliases, and JSX context providers).
#[cfg(feature = "parse")]
mod structural;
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
// Svelte store payload type extraction (`Readable<T>`, `Writable<T>`,
// `writable<T>`, `readable<T>`, `derived`, and custom store factories).
#[cfg(feature = "parse")]
mod sveltestores;
// Same-length grammar-quirk repairs for TypeScript/TSX, Rust, and Shell.
#[cfg(feature = "parse")]
mod parse_repair;
// Python-only facts (dynamic dispatch). Walks a parse tree; its one caller is
// `treesitter::extract_treesitter`.
pub mod contracts;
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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

// Ungated: discovery reads the tree in parallel whether or not the parsing
// frontend is compiled in, so `scan_tree` needs rayon in both shapes.
use rayon::prelude::*;

pub use composer::{ComposerAutoloadEntry, ComposerAutoloadStandard, ComposerManifest};
pub use contracts::{is_contract_artifact_path, ContractArtifact};
pub use csproj::{
    associate_csharp_projects, is_csproj_name, nearest_csharp_project_dir, parse_csproj,
    CSharpProjectManifest,
};
pub use gomod::{
    collect_go_modules, collect_project_manifests, collect_project_manifests_cancellable,
    collect_project_manifests_with_policy, git_worktree_root, go_dirs_with_unindexed_files,
    is_resolution_input_name, owning_rust_crate, parse_cargo_crate_names, parse_go_mod,
    AssetBundleMapping, GoModule, GradleSettings, ProjectManifests, RustCrateManifest,
    RustDependency, RustDependencyPath, WorkspaceBinary,
};
pub use languages::{
    declared_language_ids, detect_language, is_default_index_excluded, is_ignored_path,
    is_indexable_source, is_test_path, AreaClass, PathPolicy, PathVerdict,
    DEFAULT_INDEX_EXCLUDE_PREFIXES, INDEX_EXCLUDES_ENV,
};
pub use model::*;
pub use packages::{PackageBoundary, PackageDependency, PackageManifestSet};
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

/// Streaming equivalent of [`source_identity_bytes`]: updates FNV-1a 64 across
/// chunks from `reader` and applies [`fold_length`] at EOF without buffering
/// the whole file in memory.
pub fn source_identity_reader<R: std::io::Read>(mut reader: R) -> std::io::Result<u64> {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    const CHUNK_SIZE: usize = 16 * 1024;

    let mut hash = FNV_OFFSET_BASIS;
    let mut len: u64 = 0;
    let mut buffer = [0u8; CHUNK_SIZE];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for &byte in &buffer[..read] {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
                }
                len = len.wrapping_add(read as u64);
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(fold_length(hash, len))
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VcsMarkerKind {
    GitFile,
    GitDirOrOther,
    Jj,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedVcsBoundary {
    boundary: PathBuf,
    kind: VcsMarkerKind,
}

fn recover_read_lock<T>(lock: &std::sync::RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn recover_write_lock<T>(lock: &std::sync::RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone)]
struct GitfileExcludeFilter {
    boundary_cache: std::sync::Arc<
        std::sync::RwLock<std::collections::HashMap<PathBuf, Option<ResolvedVcsBoundary>>>,
    >,
    cache: std::sync::Arc<
        std::sync::RwLock<std::collections::HashMap<PathBuf, Option<ignore::gitignore::Gitignore>>>,
    >,
    problems: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>,
    #[cfg(test)]
    probe_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl GitfileExcludeFilter {
    fn new(problems: Option<std::sync::Arc<std::sync::Mutex<Vec<String>>>>) -> Self {
        Self {
            boundary_cache: std::sync::Arc::new(std::sync::RwLock::new(
                std::collections::HashMap::new(),
            )),
            cache: std::sync::Arc::new(std::sync::RwLock::new(std::collections::HashMap::new())),
            problems,
            #[cfg(test)]
            probe_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn probe_dir_vcs_marker(&self, dir: &Path, require_git: bool) -> Option<VcsMarkerKind> {
        #[cfg(test)]
        self.probe_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        probe_dir_vcs_marker_uncached(dir, require_git)
    }

    /// Resolve the nearest VCS boundary for `start_dir`, stopping as soon as an
    /// already-cached ancestor is reached. Returns `Some(boundary)` only when
    /// the nearest boundary is a `.git` pointer file (the only kind `admits`
    /// needs to supplement with `info/exclude`).
    fn nearest_gitfile_boundary(&self, start_dir: &Path, require_git: bool) -> Option<PathBuf> {
        // Hot path: shared read lock, zero allocations when the nearest
        // boundary is absent, a `.git/` directory, or `.jj`.
        {
            let cache = recover_read_lock(&self.boundary_cache);
            if let Some(cached) = cache.get(start_dir) {
                return match cached {
                    Some(resolved) if resolved.kind == VcsMarkerKind::GitFile => {
                        Some(resolved.boundary.clone())
                    }
                    _ => None,
                };
            }
        }

        // Cache miss: find the deepest cached ancestor under a brief read lock,
        // then probe only the uncached directories below it.
        let mut uncached: Vec<&Path> = Vec::new();
        let mut inherited: Option<ResolvedVcsBoundary> = None;
        {
            let cache = recover_read_lock(&self.boundary_cache);
            for dir in start_dir.ancestors() {
                if let Some(cached) = cache.get(dir) {
                    inherited = cached.clone();
                    break;
                }
                uncached.push(dir);
            }
        }

        let mut probed_count = 0usize;
        let mut resolved = inherited;
        for dir in &uncached {
            probed_count += 1;
            if let Some(kind) = self.probe_dir_vcs_marker(dir, require_git) {
                resolved = Some(ResolvedVcsBoundary {
                    boundary: (*dir).to_path_buf(),
                    kind,
                });
                break;
            }
        }

        {
            let mut cache = recover_write_lock(&self.boundary_cache);
            for dir in &uncached[..probed_count] {
                cache
                    .entry((*dir).to_path_buf())
                    .or_insert_with(|| resolved.clone());
            }
        }

        match resolved {
            Some(found) if found.kind == VcsMarkerKind::GitFile => Some(found.boundary),
            _ => None,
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
        // Only `.git` pointer files need supplementing: `ignore` handles
        // `.git/` directories natively and `.jj` has no `info/exclude`.
        let Some(boundary) = self.nearest_gitfile_boundary(parent, WALK_RULES.require_git) else {
            return true;
        };
        let matcher = {
            let cache = recover_read_lock(&self.cache);
            cache.get(&boundary).cloned()
        };
        let matcher = match matcher {
            Some(cached) => cached,
            None => {
                let compiled = self.compile_gitfile_exclude(&boundary);
                let mut cache = recover_write_lock(&self.cache);
                cache
                    .entry(boundary.clone())
                    .or_insert_with(|| compiled)
                    .clone()
            }
        };
        let Some(matcher) = matcher else {
            return true;
        };
        match matcher.matched(path, is_dir) {
            ignore::Match::Ignore(_) => has_higher_precedence_whitelist(path, is_dir, &boundary),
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

fn probe_dir_vcs_marker_uncached(dir: &Path, require_git: bool) -> Option<VcsMarkerKind> {
    if let Ok(meta) = fs::symlink_metadata(dir.join(".git")) {
        if meta.is_file() {
            return Some(VcsMarkerKind::GitFile);
        }
        return Some(VcsMarkerKind::GitDirOrOther);
    }
    if require_git && dir.join(".jj").exists() {
        return Some(VcsMarkerKind::Jj);
    }
    None
}

fn dir_has_vcs_boundary(dir: &Path, require_git: bool) -> bool {
    probe_dir_vcs_marker_uncached(dir, require_git).is_some()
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
///
/// The plain answer to [`ignore_verdict`]: a path with nothing at it gets its
/// fail-open answer, and one whose entry would not hold still is an error.
/// A caller that keeps verdicts must use [`ignore_verdict`], which says which
/// answers may be kept.
pub fn is_gitignored(root: &Path, path: &Path, is_dir: bool) -> anyhow::Result<bool> {
    match ignore_verdict(root, path, is_dir)? {
        IgnoreVerdict::Settled { ignored, .. } | IgnoreVerdict::Absent { ignored, .. } => {
            Ok(ignored)
        }
        IgnoreVerdict::Unsettled => anyhow::bail!(
            "{path:?} kept moving while its ignore rules were evaluated, so whether it is \
             ignored cannot be told"
        ),
    }
}

/// What [`ignore_verdict`] found, and so whether the answer may be kept.
///
/// The variants are the reasons an answer is or is not reusable, not shades of
/// "ignored". A watcher caches verdicts per path until a rule file changes;
/// only a [`Settled`](IgnoreVerdict::Settled) one is a fact about the path and
/// its rules alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IgnoreVerdict {
    /// Decided from the entry on disk, which held still in its directory
    /// across the walks that decided it. Ignore rules match on the path, so
    /// this holds until a rule file changes and may be cached until then.
    Settled {
        ignored: bool,
        /// One diagnostic per rule line that could not be compiled. The verdict
        /// is computed from the lines that *did* compile, exactly as the cold
        /// walker does. Empty for a well-formed tree.
        problems: Vec<String>,
    },
    /// Nothing was at the path, or it vanished between walks. `ignored` is
    /// true only when an existing ancestor directory is ignored; otherwise the
    /// answer fails open so deletion reconciliation can reach a previously
    /// indexed row. Either way it describes one instant, and the next file
    /// created at the path is judged afresh: never cache it. Caching it handed
    /// "not ignored" to an ignored file deleted and then recreated.
    Absent {
        ignored: bool,
        problems: Vec<String>,
    },
    /// The entry, or the directory the walk read it from, moved during every
    /// attempt, so no verdict was reached. Neither "ignored" nor "not ignored":
    /// ask again later.
    Unsettled,
}

impl IgnoreVerdict {
    /// The answer, or `None` when there is none yet.
    pub fn ignored(&self) -> Option<bool> {
        match self {
            Self::Settled { ignored, .. } | Self::Absent { ignored, .. } => Some(*ignored),
            Self::Unsettled => None,
        }
    }

    /// The rule lines this verdict was computed without.
    pub fn problems(&self) -> &[String] {
        match self {
            Self::Settled { problems, .. } | Self::Absent { problems, .. } => problems,
            Self::Unsettled => &[],
        }
    }
}

/// [`is_gitignored`], saying how the verdict was reached and carrying one
/// diagnostic per rule line that could not be compiled, so a watcher can say
/// which line of which file it is not applying.
///
/// `Err` means the check could not run (a rule file or directory that cannot
/// be read); that is a different answer from [`IgnoreVerdict::Unsettled`],
/// where every check ran and the tree would not hold still for it.
pub fn ignore_verdict(root: &Path, path: &Path, is_dir: bool) -> anyhow::Result<IgnoreVerdict> {
    ignore_verdict_with(root, path, is_dir, SiblingChurn::Disturbs)
}

/// What a change to the listing of the directory a walk read means to
/// [`ignore_verdict_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiblingChurn {
    /// Any change to that directory's status-change time is a disturbance.
    /// It is how an entry renamed away, written and renamed back is seen,
    /// since the entry's own stamp cannot tell that from a write in place; it
    /// also counts siblings created or removed meanwhile. The answer to keep.
    Disturbs,
    /// Siblings created or removed in that directory are tolerated: only a
    /// move of the entry itself, or a rename of a directory above it, is a
    /// disturbance. Blind to rename-away-write-back, so it is the last answer
    /// for a path [`SiblingChurn::Disturbs`] left unsettled — an ignored file
    /// in a directory codegen keeps writing to — and never one to cache.
    Tolerated,
}

/// [`ignore_verdict`], with how sibling churn is read chosen by the caller.
pub fn ignore_verdict_with(
    root: &Path,
    path: &Path,
    is_dir: bool,
    churn: SiblingChurn,
) -> anyhow::Result<IgnoreVerdict> {
    is_gitignored_observed(root, path, is_dir, churn, &mut |_| {})
}

/// [`ignore_verdict_with`] for many paths at once, one answer per path in
/// the order given.
///
/// The same verdicts, by the same code: a single path is a batch of one. What
/// a batch saves is the walking. Every walk lists each directory on the way to
/// every path once, so its cost follows the number of distinct directories,
/// not the number of paths, and every path still gets its own stamps, its own
/// two-walk stability count and its own absent or unsettled answer. The outer
/// `Err` is a walk that could not start (the root itself unreadable); an inner
/// one is a question about that path alone that could not be answered.
pub fn ignore_verdicts_with(
    root: &Path,
    paths: &[PathBuf],
    churn: SiblingChurn,
) -> anyhow::Result<Vec<anyhow::Result<IgnoreVerdict>>> {
    ignore_verdicts_observed(root, paths, churn, &mut |_| {})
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

/// What identifies one directory entry across a walk.
///
/// [`EntryStamp::moved_since`] reads it to tell an entry that left its
/// directory, which a walk can miss, from one whose contents were written in
/// place, which no walk misses; [`EntryStamp::listing_changed_since`] reads it
/// for the directory the walk listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryStamp {
    modified: Option<std::time::SystemTime>,
    /// When this file was created. A rename keeps it; a delete and recreate
    /// does not, even under a reused inode number. `None` where the platform
    /// or filesystem does not record it (`statx` without `STATX_BTIME`).
    born: Option<std::time::SystemTime>,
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
                    modified: meta.modified().ok(),
                    born: meta.created().ok(),
                    ino: meta.ino(),
                    ctime: (meta.ctime(), meta.ctime_nsec()),
                }
            };
            #[cfg(not(unix))]
            let stamp = EntryStamp {
                modified: meta.modified().ok(),
                born: meta.created().ok(),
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
    /// replaced by another file (a new inode, as an atomic save does, or a new
    /// birth time under a reused inode, as a delete and recreate on ext4 or
    /// tmpfs can be) or renamed away and back (the status-change time moved
    /// while the contents did not). A write in place moves the modification
    /// time with it and leaves the entry where a directory read finds it, so
    /// it is not a move: an ignored log appended to during every walk is still
    /// missed by every walk for the right reason. A rename away, a write and a
    /// rename back looks exactly like that write from here; the directory's
    /// own stamp ([`Self::listing_changed_since`]) is what sees it.
    ///
    /// Two blind spots remain. On Linux the status-change time may come from
    /// a coarse clock (ticks of a few milliseconds): always before 6.13, and
    /// after it on any filesystem that has not opted in to fine-grained
    /// timestamps. A rename within one tick of the entry's previous change
    /// then leaves every time where it was, and only the next walk's stamps
    /// can see a later move. And Windows exposes neither an inode nor a
    /// status-change time through the standard library, so there only a new
    /// birth time is seen — and not even that for a file deleted and
    /// recreated under the same name within about 15 seconds, because NTFS
    /// tunneling hands the new file the old one's creation time.
    fn moved_since(&self, before: &EntryStamp) -> bool {
        self.born != before.born || self.identity_moved_since(before)
    }

    /// The part of [`Self::moved_since`] only Unix can see: a replaced inode (an
    /// atomic save), or a status-change time that moved while the contents did
    /// not.
    #[cfg(unix)]
    fn identity_moved_since(&self, before: &EntryStamp) -> bool {
        self.ino != before.ino || (self.ctime != before.ctime && self.modified == before.modified)
    }

    /// Windows exposes neither an inode nor a status-change time through the
    /// standard library, so only the birth time in [`Self::moved_since`] counts.
    #[cfg(not(unix))]
    fn identity_moved_since(&self, _before: &EntryStamp) -> bool {
        false
    }

    /// Whether a directory's listing may have changed between the two stamps,
    /// or the directory itself was replaced or renamed away and back. Any
    /// change to the status-change time counts: an entry renamed out of the
    /// directory and back moves it even when the entry's own stamp cannot tell
    /// that rename from a write. It also moves for an unrelated sibling created
    /// or removed meanwhile, which is indistinguishable from here and costs
    /// one more walk. On Windows the modification time stands in for it.
    fn listing_changed_since(&self, before: &EntryStamp) -> bool {
        if self.born != before.born {
            return true;
        }
        #[cfg(unix)]
        {
            self.ino != before.ino || self.ctime != before.ctime
        }
        #[cfg(not(unix))]
        {
            self.modified != before.modified
        }
    }
}

/// Whether anything the walk actually read moved between the two stamps of
/// `chain`, for a walk whose deepest yielded entry was `chain[reached]`.
///
/// The walk missed `chain[reached + 1]` while listing `chain[reached]`, so
/// three things can explain the miss: the missed entry moved, the listing it
/// was read from changed (read per `churn`), or a directory between the root
/// and that listing was renamed away and back under the walk, which fails the
/// read below it. Those directories are compared with
/// [`EntryStamp::moved_since`] — a rename moves the status-change time and not
/// the contents — so files created and removed inside them do not count.
/// Nothing below the missed entry was read at all: comparing it would make a
/// busy ignored tree — a `target/` the compiler writes into, below the
/// `target/` the walk prunes — look like it was always moving, and never let
/// it settle as ignored.
fn walk_was_disturbed(
    before: &[Option<EntryStamp>],
    after: &[Option<EntryStamp>],
    reached: usize,
    churn: SiblingChurn,
) -> bool {
    let stamps = |index: usize| match (before.get(index), after.get(index)) {
        (Some(Some(before)), Some(Some(after))) => Some((before, after)),
        _ => None,
    };
    let moved =
        |index: usize| stamps(index).is_none_or(|(before, after)| after.moved_since(before));
    let ancestor_moved = (1..reached).any(moved);
    let listing_changed = stamps(reached).is_none_or(|(before, after)| match churn {
        SiblingChurn::Disturbs => after.listing_changed_since(before),
        SiblingChurn::Tolerated => after.moved_since(before),
    });
    ancestor_moved || listing_changed || moved(reached + 1)
}

/// The root, every directory between, and `target_abs`: index `d` is the
/// entry a walk from the root yields at depth `d`.
fn chain_to(root_abs: &Path, target_abs: &Path) -> Vec<PathBuf> {
    let mut chain: Vec<PathBuf> = target_abs
        .ancestors()
        .take_while(|ancestor| ancestor.starts_with(root_abs))
        .map(Path::to_path_buf)
        .collect();
    chain.reverse();
    chain
}

fn is_gitignored_observed(
    root: &Path,
    path: &Path,
    _is_dir: bool,
    churn: SiblingChurn,
    probe: &mut dyn FnMut(WalkPhase),
) -> anyhow::Result<IgnoreVerdict> {
    ignore_verdicts_observed(root, &[path.to_path_buf()], churn, probe)?
        .pop()
        .expect("one verdict per path asked")
}

/// One path [`ignore_verdicts_observed`] is deciding.
struct Target {
    abs: PathBuf,
    /// [`chain_to`] the target: index `d` is what the walk yields at depth `d`.
    chain: Vec<PathBuf>,
}

/// The stamp of every distinct entry on the chains of `targets`. A stat that
/// could not run is kept as its message, for the targets whose chain it is on.
fn stamp_chains(targets: &[&Target]) -> HashMap<PathBuf, Result<Option<EntryStamp>, String>> {
    let mut stamps = HashMap::new();
    for target in targets {
        for entry in &target.chain {
            if !stamps.contains_key(entry) {
                let stamp = entry_stamp(entry).map_err(|error| format!("{error:#}"));
                stamps.insert(entry.clone(), stamp);
            }
        }
    }
    stamps
}

/// `target`'s chain stamps, in chain order, or the first stat that failed.
fn target_stamps(
    stamps: &HashMap<PathBuf, Result<Option<EntryStamp>, String>>,
    target: &Target,
) -> anyhow::Result<Vec<Option<EntryStamp>>> {
    target
        .chain
        .iter()
        .map(|entry| match stamps.get(entry) {
            Some(Ok(stamp)) => Ok(*stamp),
            Some(Err(message)) => Err(anyhow::anyhow!("{message}")),
            None => Err(anyhow::anyhow!("{entry:?} was not stamped")),
        })
        .collect()
}

fn ignore_verdicts_observed(
    root: &Path,
    paths: &[PathBuf],
    churn: SiblingChurn,
    probe: &mut dyn FnMut(WalkPhase),
) -> anyhow::Result<Vec<anyhow::Result<IgnoreVerdict>>> {
    let root_abs = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut results: Vec<Option<anyhow::Result<IgnoreVerdict>>> =
        paths.iter().map(|_| None).collect();
    let mut targets: Vec<(usize, Target)> = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        match resolve_target_under_root(root, &root_abs, path) {
            Err(error) => results[index] = Some(Err(error)),
            Ok(abs) if abs == root_abs => {
                results[index] = Some(Ok(IgnoreVerdict::Settled {
                    ignored: false,
                    problems: Vec::new(),
                }))
            }
            Ok(abs) => targets.push((
                index,
                Target {
                    chain: chain_to(&root_abs, &abs),
                    abs,
                },
            )),
        }
    }
    // Siblings share their deepest existing ancestor, so the absent answer is
    // walked once per directory however many paths in it are gone.
    let mut absent: HashMap<PathBuf, IgnoreVerdict> = HashMap::new();
    let mut absent_verdict = |target: &Target| -> anyhow::Result<IgnoreVerdict> {
        let key = target.abs.parent().unwrap_or(&root_abs).to_path_buf();
        if let Some(verdict) = absent.get(&key) {
            return Ok(verdict.clone());
        }
        let verdict = absent_entry_verdict(&root_abs, &target.abs)?;
        absent.insert(key, verdict.clone());
        Ok(verdict)
    };

    // "Ignored" is a *negative* observation: the walk never yielded the entry.
    // A walk that reads a directory while an editor renames or replaces the
    // entry — or the directory above it — can fail to yield it just as it does
    // for an ignored one, and the watcher caches this verdict per path until a
    // rule file changes. One missed read therefore silently dropped every later
    // edit to the file (the 128-worktree capacity run lost an editor's new
    // symbol this way). So an existing entry is called ignored only after two
    // consecutive walks both missed it with nothing the walk read moving
    // across them ([`walk_was_disturbed`]). An entry whose contents were
    // written meanwhile has not moved (an ignored log or build output is
    // written all the time, and must still be settled as ignored rather than
    // left undecided on every event). A disturbed walk is walked again, and an
    // entry that keeps moving is [`IgnoreVerdict::Unsettled`]. Each path keeps
    // its own count; one walk serves every path still undecided.
    let mut misses = vec![0u8; targets.len()];
    let mut pending: Vec<usize> = (0..targets.len()).collect();
    for _ in 0..IGNORE_WALK_ATTEMPTS {
        let walking: Vec<&Target> = pending.iter().map(|&at| &targets[at].1).collect();
        let before = stamp_chains(&walking);
        pending.retain(|&at| {
            let (index, target) = &targets[at];
            let settled = match target_stamps(&before, target) {
                Err(error) => Some(Err(error)),
                Ok(stamps) if stamps.last().is_none_or(Option::is_none) => {
                    Some(absent_verdict(target))
                }
                Ok(_) => None,
            };
            let undecided = settled.is_none();
            if let Some(verdict) = settled {
                results[*index] = Some(verdict);
            }
            undecided
        });
        if pending.is_empty() {
            break;
        }
        probe(WalkPhase::BeforeWalk);
        let walking: Vec<&Target> = pending.iter().map(|&at| &targets[at].1).collect();
        let walk = walk_chains(&root_abs, &walking)?;
        probe(WalkPhase::AfterWalk);
        let after = stamp_chains(&walking);
        pending.retain(|&at| {
            let (index, target) = &targets[at];
            let settled = if walk.yielded.contains(&target.abs) {
                Some(Ok(IgnoreVerdict::Settled {
                    ignored: false,
                    problems: walk.problems.clone(),
                }))
            } else if let Some(error) = walk.unlistable_on(target) {
                Some(Err(error))
            } else {
                match (
                    target_stamps(&before, target),
                    target_stamps(&after, target),
                ) {
                    (Err(error), _) | (_, Err(error)) => Some(Err(error)),
                    (Ok(_), Ok(stamps)) if stamps.last().is_none_or(Option::is_none) => {
                        Some(absent_verdict(target))
                    }
                    (Ok(before), Ok(after)) => {
                        let reached = walk.reached(&target.chain);
                        if walk.vanished_on(&target.chain)
                            || walk_was_disturbed(&before, &after, reached, churn)
                        {
                            misses[at] = 0;
                            None
                        } else {
                            misses[at] += 1;
                            (misses[at] == 2).then(|| {
                                Ok(IgnoreVerdict::Settled {
                                    ignored: true,
                                    problems: walk.problems.clone(),
                                })
                            })
                        }
                    }
                }
            };
            let undecided = settled.is_none();
            if let Some(verdict) = settled {
                results[*index] = Some(verdict);
            }
            undecided
        });
    }
    Ok(results
        .into_iter()
        .map(|verdict| verdict.unwrap_or(Ok(IgnoreVerdict::Unsettled)))
        .collect())
}

/// The verdict for a path with nothing at it.
///
/// Deleted / absent path: `WalkBuilder` only visits entries that exist on
/// disk, so check the deepest existing ancestor through `walk_builder`
/// first. If an existing ancestor directory is ignored, the deleted path
/// under it is ignored; otherwise fail open so deletion reconciliation can
/// reconcile any previously indexed row. Either way it is
/// [`IgnoreVerdict::Absent`]: an answer about this instant, never kept.
fn absent_entry_verdict(root_abs: &Path, target_abs: &Path) -> anyhow::Result<IgnoreVerdict> {
    let deepest_existing = target_abs
        .ancestors()
        .find(|ancestor| ancestor.starts_with(root_abs) && fs::symlink_metadata(ancestor).is_ok())
        .unwrap_or(root_abs);
    if deepest_existing != root_abs {
        let existing = Target {
            abs: deepest_existing.to_path_buf(),
            chain: chain_to(root_abs, deepest_existing),
        };
        let walk = walk_chains(root_abs, &[&existing])?;
        if let Some(error) = walk.unlistable_on(&existing) {
            return Err(error);
        }
        return Ok(IgnoreVerdict::Absent {
            // A chain entry that vanished under this walk is not evidence of
            // a rule: fail open, as for a path with no ignored ancestor.
            ignored: !walk.yielded.contains(&existing.abs) && !walk.vanished_on(&existing.chain),
            problems: walk.problems,
        });
    }
    Ok(IgnoreVerdict::Absent {
        ignored: false,
        problems: Vec::new(),
    })
}

/// What one walk restricted to some targets' ancestor chains saw.
struct ChainsWalk {
    /// Every chain entry and target the walk yielded.
    yielded: HashSet<PathBuf>,
    /// Directories above a target that were not there to list: moved away
    /// under the walk, so a miss below them is not an observation of the rules.
    vanished: HashSet<PathBuf>,
    /// Directories above a target the walk could not list, and why.
    unlistable: HashMap<PathBuf, String>,
    /// Rule lines that could not be compiled, once each.
    problems: Vec<String>,
}

impl ChainsWalk {
    /// The depth of the deepest entry of `chain` the walk yielded; the root is
    /// 0. Membership by path is membership at that depth, since `chain[d]` is
    /// the one entry a walk from the root yields there under that name.
    fn reached(&self, chain: &[PathBuf]) -> usize {
        chain
            .iter()
            .rposition(|entry| self.yielded.contains(entry))
            .unwrap_or(0)
    }

    fn vanished_on(&self, chain: &[PathBuf]) -> bool {
        chain.iter().any(|entry| self.vanished.contains(entry))
    }

    fn unlistable_on(&self, target: &Target) -> Option<anyhow::Error> {
        target.chain.iter().find_map(|entry| {
            self.unlistable.get(entry).map(|why| {
                anyhow::anyhow!(
                    "cannot list {entry:?} to evaluate the ignore rules for {:?}: {why}",
                    target.abs
                )
            })
        })
    }
}

/// One walk from `root_abs` restricted to the chains of `targets`: each
/// directory on any of them is listed once, and nothing else is descended.
///
/// Only rule files that cannot be compiled are tolerated, as the cold walk
/// tolerates them. A directory above a target the walk could not list is a
/// walk that did not run for that target, not one that missed it, so the
/// target's answer is an error; one that was not there to list moved under the
/// walk. Neither may be counted as the miss an ignored file causes. A failure
/// at the root fails the whole walk.
fn walk_chains(root_abs: &Path, targets: &[&Target]) -> anyhow::Result<ChainsWalk> {
    let mut above: HashSet<PathBuf> = HashSet::new();
    let mut wanted: HashSet<PathBuf> = HashSet::new();
    for target in targets {
        wanted.insert(target.abs.clone());
        above.extend(
            target.chain[..target.chain.len().saturating_sub(1)]
                .iter()
                .cloned(),
        );
    }
    let above = std::sync::Arc::new(above);
    let wanted = std::sync::Arc::new(wanted);
    let problems = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let walker = {
        let (walk_root, above, wanted) = (
            root_abs.to_path_buf(),
            std::sync::Arc::clone(&above),
            std::sync::Arc::clone(&wanted),
        );
        walk_builder_with_filter(
            root_abs,
            Some(std::sync::Arc::clone(&problems)),
            move |entry| {
                let p = entry.path();
                p == walk_root
                    || wanted.contains(p)
                    || (above.contains(p) && entry.file_type().is_some_and(|kind| kind.is_dir()))
            },
        )
        .build()
    };

    let mut walk = ChainsWalk {
        yielded: HashSet::new(),
        vanished: HashSet::new(),
        unlistable: HashMap::new(),
        problems: Vec::new(),
    };
    for result in walker {
        match result {
            Ok(entry) => {
                if let Some(err) = entry.error() {
                    push_ignore_error(&mut recover_lock(&problems), err, None);
                }
                walk.yielded.insert(entry.path().to_path_buf());
            }
            Err(err) => {
                let failed_at = walk_error_path(&err);
                if err.is_io() && failed_at.is_none_or(|path| path == root_abs) {
                    return Err(err.into());
                }
                if let (Some(io), Some(path)) = (err.io_error(), failed_at) {
                    if above.contains(path) {
                        if io.kind() == std::io::ErrorKind::NotFound {
                            walk.vanished.insert(path.to_path_buf());
                        } else {
                            walk.unlistable.insert(path.to_path_buf(), err.to_string());
                        }
                        continue;
                    }
                }
                push_ignore_error(&mut recover_lock(&problems), &err, None);
            }
        }
    }
    for msg in recover_lock(&problems).iter() {
        if !walk.problems.contains(msg) {
            walk.problems.push(msg.clone());
        }
    }
    Ok(walk)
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

/// Computes a comment-immune, whitespace-immune Type-1 exact AST hash over the
/// entire parsed file when a tree-sitter grammar exists for `path` and the file
/// parses cleanly with zero syntax errors. Returns `None` for unsupported
/// languages, oversized files, or files with parse errors.
#[cfg(feature = "parse")]
pub fn file_exact_hash(path: &str, source: &str) -> Option<u64> {
    if source.len() as u64 > MAX_SOURCE_BYTES {
        return None;
    }
    let lang = detect_language(Path::new(path));
    let (_, ts_lang) = treesitter::grammar_for(lang)?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&ts_lang).ok()?;
    let tree = syntax::Tree::new(parser.parse(source, None)?);
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    Some(clonesig::exact_hash_of_node(root, source))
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
    secret::withhold_secret_values(&mut extraction, Some(source));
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

/// [`Extraction::into_index_projection`] for a whole batch. In parallel because
/// what it mostly does is free what the projection leaves out.
pub fn into_index_projections(extractions: Vec<Extraction>) -> Vec<Extraction> {
    extractions
        .into_par_iter()
        .map(Extraction::into_index_projection)
        .collect()
}

/// `work` over every item in parallel, the items of largest `size` started
/// first, the results in item order.
///
/// One file can cost as much as the rest of its batch together. Started last,
/// it runs alone while the other workers wait for the batch to end.
pub fn par_map_largest_first<T: Sync, R: Send>(
    items: &[T],
    size: impl Fn(&T) -> usize,
    work: impl Fn(usize, &T) -> R + Sync,
) -> Vec<R> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&index| std::cmp::Reverse(size(&items[index])));
    let next = AtomicUsize::new(0);
    let done: Vec<Vec<(usize, R)>> = (0..rayon::current_num_threads().min(items.len()))
        .into_par_iter()
        .with_max_len(1)
        .map(|_| {
            let mut done = Vec::new();
            while let Some(&index) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                done.push((index, work(index, &items[index])));
            }
            done
        })
        .collect();
    let mut results: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    for (index, result) in done.into_iter().flatten() {
        results[index] = Some(result);
    }
    results
        .into_iter()
        .map(|result| result.expect("every index is claimed once"))
        .collect()
}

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
pub fn extract_chunk_first_pass(
    files: &[FileRef],
    progress: Option<&progress::FileProgress>,
    first_pass_budget: std::time::Duration,
) -> Vec<Extraction> {
    par_map_largest_first(
        files,
        |f| f.source.len(),
        |_, f| {
            let extraction = extract_file_with_budget(f.path, f.source, first_pass_budget);
            // A budget refusal is not final yet; the retry reports it.
            if let Some(progress) = progress {
                if !extraction.is_budget_refusal() {
                    progress.finish_file(false, extraction.is_parse_failure());
                }
            }
            extraction
        },
    )
}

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
    let mut extractions = extract_chunk_first_pass(files, progress, budgets.first_pass);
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
mod par_map_tests {
    use super::par_map_largest_first;

    #[test]
    fn results_keep_item_order_and_the_largest_item_starts_first() {
        let items = [3usize, 50, 1, 7, 50, 0];
        let started = std::sync::Mutex::new(Vec::new());
        let doubled = par_map_largest_first(
            &items,
            |&n| n,
            |index, &n| {
                started.lock().unwrap().push(index);
                (index, n * 2)
            },
        );
        assert_eq!(
            doubled,
            [(0, 6), (1, 100), (2, 2), (3, 14), (4, 100), (5, 0)]
        );
        let mut started = started.into_inner().unwrap();
        started.sort_unstable();
        assert_eq!(started, [0, 1, 2, 3, 4, 5]);

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let order = std::sync::Mutex::new(Vec::new());
        pool.install(|| {
            par_map_largest_first(&items, |&n| n, |index, _| order.lock().unwrap().push(index))
        });
        assert_eq!(order.into_inner().unwrap(), [1, 4, 3, 0, 2, 5]);
        assert!(par_map_largest_first(&[] as &[u8], |_| 0, |_, _| ()).is_empty());
    }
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

/// Whether `path`, as git's listing names it, is a symlink that discovery does
/// not index: one that points outside `root`, or at a secret file.
///
/// Public because the *freshness inventory* has to ask the same question and
/// get the same answer. `freshness::keep_indexable` and this walk each decide
/// what the map covers; two implementations of "does this path leave the
/// repository" is how they come to disagree, and a disagreement there makes a
/// map permanently stale on a file it deliberately never indexed.
///
/// `false` for anything that is not a symlink — the ordinary case, and one stat
/// — and for a symlink to any other file inside the repository, which is
/// the monorepo's shared config or vendored header and whose bytes the walk
/// reaches under their real name regardless.
///
/// Both roots are canonicalised before the comparison. A lexical prefix test
/// answers "inside" for `../../elsewhere/secret.py` and for any root reached
/// through a symlink of its own, which on macOS is every path under
/// `std::env::temp_dir()`.
///
/// A dangling link answers `true`: its target is definitely not there, which is
/// a fact about the link. A link that will not resolve for any *other* reason —
/// a loop, a parent that lost `+x`, a stale mount — answers `false` here,
/// because containment is then unknown rather than disproven, and [`candidate_kind`]
/// reports it as `Undecidable` so the caller can decide what unknown costs it.
/// A caller that needs "not indexable" rather than "proven outside" must still
/// test the path itself; `freshness::keep_indexable`'s trailing `is_file()`
/// does exactly that.
pub fn is_unindexed_link(root: &Path, path: &Path) -> bool {
    matches!(
        identified_candidate_kind(root, path).0,
        CandidateKind::Refused(
            DiscoverySkipReason::EscapesRoot { .. } | DiscoverySkipReason::LinksToSecret
        )
    )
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
    /// A name that goes through a linked directory. The walk never descends one,
    /// so no build has rows under it; a file in the repository has its own name.
    NotUnderThisName,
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
    if goes_through_a_link(root, path) {
        return CandidateKind::NotUnderThisName;
    }
    identified_candidate_kind(root, path).0
}

/// Whether a directory between `root` and `path` is a symlink. A path the walk
/// or git's listing names has none, so only a path from elsewhere is asked.
fn goes_through_a_link(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|inside| {
        inside.ancestors().skip(1).any(|directory| {
            !directory.as_os_str().is_empty()
                && fs::symlink_metadata(root.join(directory))
                    .is_ok_and(|entry| entry.file_type().is_symlink())
        })
    })
}

/// [`candidate_kind`], with the identity its one `lstat` read when the path is
/// itself a regular file. A symlink has none: what it names can change without
/// the link changing, so a file reached through one is always read.
fn identified_candidate_kind(root: &Path, path: &Path) -> (CandidateKind, Option<StatIdentity>) {
    match fs::symlink_metadata(path) {
        Ok(link) if link.file_type().is_symlink() => (linked_candidate_kind(root, path), None),
        Ok(entry) => {
            let identity = entry.is_file().then(|| StatIdentity::of(&entry));
            (kind_of(&entry), identity)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (CandidateKind::Absent, None),
        Err(error) => (CandidateKind::Undecidable(error.to_string()), None),
    }
}

fn linked_candidate_kind(root: &Path, path: &Path) -> CandidateKind {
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
        Ok(_)
            if path.strip_prefix(root).map_or(true, |name| {
                hides_a_secret_file(&canonical_root, &target, name)
            }) =>
        {
            CandidateKind::Refused(DiscoverySkipReason::LinksToSecret)
        }
        Ok(metadata) => kind_of(&metadata),
        // `canonicalize` resolved it a syscall ago, so this is a race or a mode
        // change, not proof the target was never there.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => CandidateKind::Absent,
        Err(error) => CandidateKind::Undecidable(error.to_string()),
    }
}

/// Whether `target`, a path without links, is a secret file of the repository at
/// `canonical_root` and `name`, relative to it, does not say so.
pub fn hides_a_secret_file(canonical_root: &Path, target: &Path, name: &Path) -> bool {
    let secret = |path: &Path| secret::is_secret_path(&path.to_string_lossy().replace('\\', "/"));
    target.strip_prefix(canonical_root).is_ok_and(secret) && !secret(name)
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
        file_delta_from_hashes(
            self.file_hashes().into_iter(),
            &self.report,
            previous,
            sample_cap,
        )
    }
}

/// Discovery output carrying only `(path, content_hash)` pairs instead of
/// retaining every file's source text in memory.
///
/// Used by freshness checks (`Store::status`) that only need content hashes
/// and discovery refusals, dropping each file's bytes immediately after
/// hashing so memory stays bounded regardless of corpus size.
#[derive(Debug, Default)]
pub struct ScannedTreeHashes {
    /// `(repo-relative path, content_hash)` for every admitted file, sorted by path.
    pub hashes: Vec<(String, u64)>,
    /// Every candidate discovery admitted or refused.
    pub report: DiscoveryReport,
    /// For each row of `hashes`, the identity that file had while the hash was
    /// true of it. `None` for a symlinked source and for a file that moved
    /// under the read.
    pub identities: Vec<Option<StatIdentity>>,
    /// Files whose bytes this scan read and hashed; the rest of `hashes` came
    /// from the caller's [`KnownHashes`].
    pub files_hashed: usize,
    /// The wall clock before the scan's first `stat`: what `identities` must be
    /// older than to be evidence later ([`StatIdentity::settled_before`]).
    pub started: Option<stat_identity::FileTime>,
}

impl ScannedTreeHashes {
    pub fn matches_file_hashes(&self, previous: &BTreeMap<String, u64>) -> bool {
        previous.len() == self.hashes.len() && self.file_delta(previous).is_unchanged()
    }

    pub fn file_delta(&self, previous: &BTreeMap<String, u64>) -> progress::FileDelta {
        self.file_delta_with_samples(previous, 0).0
    }

    pub fn file_delta_with_samples(
        &self,
        previous: &BTreeMap<String, u64>,
        sample_cap: usize,
    ) -> (progress::FileDelta, Vec<String>) {
        file_delta_from_hashes(
            self.hashes
                .iter()
                .map(|(path, hash)| (path.as_str(), *hash)),
            &self.report,
            previous,
            sample_cap,
        )
    }

    /// Materialize a [`ScannedTree`] by reading the source text for every
    /// admitted path in `self.hashes` from `root`.
    ///
    /// Called only after the caller determines that files actually changed (or
    /// `--full` / `--lsp` was requested), keeping unchanged builds in O(files)
    /// memory.
    pub fn materialize_tree(self, root: &Path) -> anyhow::Result<ScannedTree> {
        let mut report = self.report;
        let read: Vec<Result<(String, String), (String, DiscoverySkipReason)>> = self
            .hashes
            .into_par_iter()
            .map(
                |(relative, _hash)| match read_listed_source(root, &relative) {
                    Ok(source) => Ok((relative, source)),
                    Err(error) => Err((
                        relative,
                        DiscoverySkipReason::Unreadable {
                            reason: error.to_string(),
                        },
                    )),
                },
            )
            .collect();
        let mut sources = Vec::with_capacity(read.len());
        for outcome in read {
            match outcome {
                Ok((relative, source)) => sources.push((relative, source)),
                Err(skip) => report.skipped_paths.push(skip),
            }
        }
        sources.sort_by(|left, right| left.0.cmp(&right.0));
        report
            .skipped_paths
            .sort_by(|left, right| left.0.cmp(&right.0));
        Ok(ScannedTree { sources, report })
    }
}

/// Read the file that a walk, a queue or git's listing named `relative`, with
/// `read`. A link on the way can have been redirected since, so what the name
/// stands for is asked again once its content is there.
pub fn read_listed_with<T>(
    root: &Path,
    relative: &str,
    read: impl FnOnce(&Path) -> std::io::Result<T>,
) -> std::io::Result<T> {
    use std::io::{Error, ErrorKind};
    let absolute = root.join(relative);
    let content = read(&absolute)?;
    Err(match candidate_kind(root, &absolute) {
        CandidateKind::File { .. } => return Ok(content),
        CandidateKind::Absent => Error::from(ErrorKind::NotFound),
        CandidateKind::Refused(reason) => Error::new(ErrorKind::InvalidData, reason.to_string()),
        _ => Error::new(
            ErrorKind::InvalidData,
            "it is no longer a file under this name",
        ),
    })
}

/// [`read_listed_with`] for source text.
pub fn read_listed_source(root: &Path, relative: &str) -> std::io::Result<String> {
    read_listed_with(root, relative, read_source)
}

/// Read source bytes from `root` only for the requested repo-relative paths.
pub fn read_sources_for_paths(
    root: &Path,
    relative_paths: &[String],
) -> anyhow::Result<Vec<(String, String)>> {
    let mut sources: Vec<(String, String)> = relative_paths
        .par_iter()
        .map(|relative| {
            let source = read_listed_source(root, relative)
                .map_err(|error| anyhow::anyhow!("cannot read source {relative}: {error}"))?;
            Ok((relative.clone(), source))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(sources)
}

/// The name the CLI daemon-routing change gave the same hash-only walk; one
/// type, so both names describe one result.
pub type ScannedHashes = ScannedTreeHashes;

fn file_delta_from_hashes<'a>(
    current_hashes: impl Iterator<Item = (&'a str, u64)>,
    report: &DiscoveryReport,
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
    let current: BTreeMap<&'a str, u64> = current_hashes.collect();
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
    let over_limit: std::collections::BTreeSet<&str> = report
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

/// Stream a regular UTF-8 source file through a fixed stack buffer to compute
/// `(source_identity, byte_len)` without retaining the file's contents in RAM.
///
/// Applies the exact same nonblocking open, regular-file check, size ceiling,
/// UTF-8 validation, and replacement detection as [`read_source`].
pub fn hash_source_streaming(path: &Path) -> std::io::Result<(u64, u64)> {
    hash_source_streaming_with_limit(path, MAX_SOURCE_BYTES)
}

/// [`hash_source_streaming`] with a caller's tighter byte ceiling.
pub fn hash_source_streaming_with_limit(
    path: &Path,
    byte_limit: u64,
) -> std::io::Result<(u64, u64)> {
    hash_source_identified(path, byte_limit).map(|(hash, bytes, _)| (hash, bytes))
}

/// [`hash_source_streaming_with_limit`], and the identity the file had from
/// before its first byte was read until after its last. `None` when the two
/// differ: the hash stands as it always did, but no identity names it.
fn hash_source_identified(
    path: &Path,
    byte_limit: u64,
) -> std::io::Result<(u64, u64, Option<StatIdentity>)> {
    use std::io::Read;

    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    const CHUNK_BYTES: usize = 64 * 1024;

    let byte_limit = byte_limit.min(MAX_SOURCE_BYTES);
    let refused = |reason: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, reason);
    let mut options = fs::OpenOptions::new();
    options.read(true);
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

    let mut hash = FNV_OFFSET_BASIS;
    let mut total_bytes: u64 = 0;
    // Extra 4 bytes carry an incomplete trailing UTF-8 sequence across chunks.
    let mut buf = [0u8; CHUNK_BYTES + 4];
    let mut pending_len: usize = 0;
    let mut limited = file.by_ref().take(byte_limit + 1);

    loop {
        let read = limited.read(&mut buf[pending_len..pending_len + CHUNK_BYTES])?;
        if read == 0 {
            break;
        }
        let fresh = &buf[pending_len..pending_len + read];
        for &byte in fresh {
            hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
        total_bytes = total_bytes.saturating_add(read as u64);
        if total_bytes > byte_limit {
            return Err(refused(&format!(
                "source changed or exceeds the {byte_limit} byte read ceiling"
            )));
        }

        let valid_window = pending_len + read;
        match std::str::from_utf8(&buf[..valid_window]) {
            Ok(_) => {
                pending_len = 0;
            }
            Err(error) => {
                if error.error_len().is_some() {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, error));
                }
                let start = error.valid_up_to();
                let tail_len = valid_window - start;
                buf.copy_within(start..valid_window, 0);
                pending_len = tail_len;
            }
        }
    }

    if pending_len > 0 {
        return Err(refused("stream did not contain valid UTF-8"));
    }

    let after = file.metadata()?;
    let current = fs::metadata(path)?;
    if !current.is_file()
        || before.len() != after.len()
        || after.len() != total_bytes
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

    let identity = StatIdentity::of(&before);
    let held = (identity == StatIdentity::of(&current)).then_some(identity);
    Ok((fold_length(hash, total_bytes), total_bytes, held))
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

/// Hash-only counterpart of [`scan_tree`]: streams each admitted file to compute
/// its [`source_identity`] without retaining the file contents so memory
/// usage stays O(number of files) instead of O(total corpus bytes).
pub fn scan_tree_hashes(root: &Path) -> anyhow::Result<ScannedTreeHashes> {
    scan_tree_hashes_inner(root, None, None)
}

/// Cancellable hash-only tree walk ([`scan_tree_hashes`]).
pub fn scan_tree_hashes_cancellable(
    root: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> anyhow::Result<ScannedTreeHashes> {
    scan_tree_hashes_inner(root, Some(cancel), None)
}

/// Cancellable and byte-bounded hash-only tree walk ([`scan_tree_hashes`]).
pub fn scan_tree_hashes_bounded(
    root: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    max_source_bytes: u64,
) -> anyhow::Result<ScannedTreeHashes> {
    scan_tree_hashes_inner(root, Some(cancel), Some(max_source_bytes))
}

/// Result of a single-pass traversal that collects both source file hashes and
/// project manifests under the same ignore and `CACHEDIR.TAG` rules.
pub struct ScannedTreeHashesAndManifests {
    pub hashes: ScannedTreeHashes,
    pub manifests: ProjectManifests,
}

/// Single-pass combined counterpart of [`scan_tree_hashes`] and
/// [`collect_project_manifests`].
pub fn scan_tree_hashes_and_manifests(
    root: &Path,
) -> anyhow::Result<ScannedTreeHashesAndManifests> {
    scan_tree_hashes_and_manifests_with(root, HashScanOptions::default())
}

/// What a caller of [`scan_tree_hashes_and_manifests_with`] adds to the plain
/// scan.
#[derive(Clone, Copy, Default)]
pub struct HashScanOptions<'a> {
    pub progress: Option<&'a progress::FileProgress>,
    /// Checked per entry and per file; set, the scan is [`BuildCancelled`].
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
    /// Refuses with [`ScanBudgetExceeded`] once more source than this was read.
    pub max_source_bytes: Option<u64>,
    /// Hashes to use instead of reading a file that still has its identity.
    /// Every path is still walked, classified and `stat`ed.
    pub known: Option<&'a KnownHashes>,
}

/// [`scan_tree_hashes_and_manifests`] with [`HashScanOptions`].
pub fn scan_tree_hashes_and_manifests_with(
    root: &Path,
    options: HashScanOptions<'_>,
) -> anyhow::Result<ScannedTreeHashesAndManifests> {
    let started = stat_identity::wall_clock();
    let (candidates, report, manifests) = walk_candidates_and_manifests(root, options.cancel)?;
    let mut hashes = hash_candidates(candidates, report, options)?;
    hashes.started = started;
    Ok(ScannedTreeHashesAndManifests { hashes, manifests })
}

/// A source the walk admitted, and its identity when the path is itself a
/// regular file.
struct Candidate {
    relative: String,
    absolute: PathBuf,
    identity: Option<StatIdentity>,
}

type HashedCandidate = (String, u64, Option<StatIdentity>);

fn hash_candidates(
    candidates: Vec<Candidate>,
    mut report: DiscoveryReport,
    options: HashScanOptions<'_>,
) -> anyhow::Result<ScannedTreeHashes> {
    let HashScanOptions {
        progress,
        cancel,
        max_source_bytes,
        known,
    } = options;
    if let Some(progress) = progress {
        progress.start(candidates.len());
    }
    let mut hashed: Vec<HashedCandidate> = Vec::with_capacity(candidates.len());
    let mut unknown = Vec::new();
    for candidate in candidates {
        let recorded = known
            .zip(candidate.identity.as_ref())
            .and_then(|(known, identity)| known.get(&candidate.relative, identity));
        match recorded {
            Some(hash) => {
                hashed.push((candidate.relative, hash, candidate.identity));
                if let Some(progress) = progress {
                    progress.finish_file(true, false);
                }
            }
            None => unknown.push(candidate),
        }
    }

    let cancelled = || cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed));
    let bytes_read = std::sync::atomic::AtomicU64::new(0);
    let over_budget = || {
        max_source_bytes
            .is_some_and(|limit| bytes_read.load(std::sync::atomic::Ordering::Relaxed) > limit)
    };
    let files_hashed = unknown.len();
    let read: Vec<Result<HashedCandidate, (String, DiscoverySkipReason)>> = unknown
        .into_par_iter()
        .map(|candidate| {
            let Candidate {
                relative,
                absolute,
                identity: walked,
            } = candidate;
            if cancelled() || over_budget() {
                return Err((
                    relative,
                    DiscoverySkipReason::Unreadable {
                        reason: "scan cancelled".to_string(),
                    },
                ));
            }
            // Streamed through a fixed buffer: the same checks as
            // `read_source`, without ever holding the file's text.
            let result = match hash_source_identified(&absolute, MAX_SOURCE_BYTES) {
                Ok((hash, bytes, read)) => {
                    bytes_read.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
                    // Only an identity that held from the walk to the end of
                    // the read names these bytes.
                    let identity = read.filter(|read| walked.as_ref() == Some(read));
                    Ok((relative, hash, identity))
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
    for outcome in read {
        match outcome {
            Ok(row) => hashed.push(row),
            Err(skip) => report.skipped_paths.push(skip),
        }
    }

    hashed.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hashes = Vec::with_capacity(hashed.len());
    let mut identities = Vec::with_capacity(hashed.len());
    for (relative, hash, identity) in hashed {
        report.yielded_paths.push(relative.clone());
        hashes.push((relative, hash));
        identities.push(identity);
    }
    report
        .skipped_paths
        .sort_by(|left, right| left.0.cmp(&right.0));
    Ok(ScannedTreeHashes {
        hashes,
        report,
        identities,
        files_hashed,
        started: None,
    })
}

fn scan_tree_hashes_inner(
    root: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    max_source_bytes: Option<u64>,
) -> anyhow::Result<ScannedTreeHashes> {
    let started = stat_identity::wall_clock();
    let (candidates, report) = walk_candidates(root, cancel)?;
    let candidates = candidates
        .into_iter()
        .map(|(relative, absolute)| Candidate {
            relative,
            absolute,
            identity: None,
        })
        .collect();
    let mut hashes = hash_candidates(
        candidates,
        report,
        HashScanOptions {
            cancel,
            max_source_bytes,
            ..HashScanOptions::default()
        },
    )?;
    hashes.started = started;
    Ok(hashes)
}

type WalkedCandidatesAndManifests = (Vec<Candidate>, DiscoveryReport, ProjectManifests);

fn walk_candidates_and_manifests(
    root: &Path,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> anyhow::Result<WalkedCandidatesAndManifests> {
    if let Ok(metadata) = fs::metadata(root) {
        if !metadata.is_dir() {
            anyhow::bail!(
                "{}: not a directory; a build root must be a directory",
                root.display()
            );
        }
    }

    let policy = std::sync::Arc::new(PathPolicy::for_root(root));
    let policy_filter = std::sync::Arc::clone(&policy);
    let pruned: std::sync::Arc<std::sync::Mutex<BTreeMap<String, DiscoverySkipReason>>> =
        std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    let unreadable = std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::<String, String>::new()));
    let marker_errors =
        std::sync::Arc::new(std::sync::Mutex::new(BTreeMap::<String, String>::new()));
    let walk_root = root.to_path_buf();
    let pruned_writer = std::sync::Arc::clone(&pruned);
    let unreadable_writer = std::sync::Arc::clone(&unreadable);
    let marker_error_writer = std::sync::Arc::clone(&marker_errors);

    let walker = walk_builder_with_filter(root, None, move |entry| {
        if !entry.file_type().is_some_and(|kind| kind.is_dir()) {
            return true;
        }
        if entry.path() == walk_root {
            return true;
        }
        let policy_reason = entry
            .path()
            .strip_prefix(&walk_root)
            .ok()
            .and_then(Path::to_str)
            .and_then(|rel_str| repo_relative_key(rel_str).ok())
            .and_then(|rel_key| {
                policy_filter
                    .evaluate_dir(&rel_key)
                    .map(|reason| (rel_key, reason))
            });

        // A policy-excluded directory (VCS and DevMap state, `testdata/`,
        // `vendor/grammars`, untracked build output, `DEVMAP_INDEX_EXCLUDES`)
        // is pruned whole, for sources and manifests alike, as
        // `walk_candidates` and `collect_project_manifests` prune it: a package
        // whose sources are never indexed must not be reported as a project
        // package. Not descending is what records it once, at the shallowest
        // excluded ancestor.
        if let Some((rel_key, reason)) = policy_reason {
            recover_lock(&pruned_writer).insert(rel_key, reason);
            return false;
        }

        match is_cache_directory(entry.path()) {
            Ok(false) => true,
            Ok(true) => {
                if let Ok(relative) = entry.path().strip_prefix(&walk_root) {
                    recover_lock(&pruned_writer).insert(
                        relative.to_string_lossy().replace('\\', "/"),
                        DiscoverySkipReason::NonSource,
                    );
                }
                false
            }
            Err(error) => {
                if let Ok(relative) = entry.path().strip_prefix(&walk_root) {
                    let rel = relative.to_string_lossy().replace('\\', "/");
                    recover_lock(&unreadable_writer).insert(rel.clone(), error.to_string());
                    if fs::read_dir(entry.path()).is_ok() {
                        recover_lock(&marker_error_writer)
                            .insert(rel, format!("CACHEDIR.TAG could not be examined: {error}"));
                    }
                }
                false
            }
        }
    })
    .build_parallel();

    struct SharedWalkState {
        candidates: Vec<Candidate>,
        skipped_paths: Vec<(String, DiscoverySkipReason)>,
        fatal: Option<ignore::Error>,
    }

    let shared = std::sync::Mutex::new(SharedWalkState {
        candidates: Vec::new(),
        skipped_paths: Vec::new(),
        fatal: None,
    });
    let found = std::sync::Mutex::new(crate::gomod::Found::default());

    let repo = safe_fs::RepoReader::new(root);
    walker.run(|| {
        let policy = std::sync::Arc::clone(&policy);
        let shared = &shared;
        let found = &found;
        let repo = &repo;
        Box::new(move |result| {
            if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
                return ignore::WalkState::Quit;
            }
            let entry = match result {
                Ok(entry) => entry,
                Err(error) => {
                    let named = walk_error_path(&error)
                        .and_then(|path| path.strip_prefix(root).ok().map(Path::to_path_buf))
                        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
                        .filter(|relative| !relative.is_empty());
                    match named {
                        Some(relative) => {
                            if !policy.is_excluded(&relative) {
                                recover_lock(shared).skipped_paths.push((
                                    relative,
                                    DiscoverySkipReason::Unreadable {
                                        reason: error.to_string(),
                                    },
                                ));
                            }
                            return ignore::WalkState::Continue;
                        }
                        None => {
                            recover_lock(shared).fatal.get_or_insert(error);
                            return ignore::WalkState::Quit;
                        }
                    }
                }
            };

            // Collect project manifests on the same pass.
            crate::gomod::visit_manifest_entry(repo, &entry, found);

            // Real directories are never source candidates; skip `candidate_kind`.
            if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                return ignore::WalkState::Continue;
            }

            let p = entry.path();
            let Ok(rel) = p.strip_prefix(root) else {
                return ignore::WalkState::Continue;
            };
            let (kind, identity) = identified_candidate_kind(root, p);
            let candidate = match kind {
                CandidateKind::File { bytes } => Ok(bytes),
                CandidateKind::Refused(reason) => Err(reason),
                CandidateKind::Undecidable(reason) => {
                    Err(DiscoverySkipReason::Unreadable { reason })
                }
                CandidateKind::Directory
                | CandidateKind::LinkedDirectory
                | CandidateKind::NotUnderThisName
                | CandidateKind::Other
                | CandidateKind::Absent => return ignore::WalkState::Continue,
            };

            let Some(rel_str) = rel.to_str() else {
                recover_lock(shared).skipped_paths.push((
                    rel.to_string_lossy().into_owned(),
                    DiscoverySkipReason::NonUtf8Path,
                ));
                return ignore::WalkState::Continue;
            };
            let rel_str = match repo_relative_key(rel_str) {
                Ok(key) => key,
                Err(reason) => {
                    let reason = match policy.evaluate(rel_str) {
                        PathVerdict::Indexable => reason,
                        PathVerdict::NotSource => DiscoverySkipReason::NonSource,
                        PathVerdict::ExcludedByPolicy { rule } => {
                            DiscoverySkipReason::ExcludedByPolicy { rule }
                        }
                    };
                    recover_lock(shared)
                        .skipped_paths
                        .push((rel_str.to_string(), reason));
                    return ignore::WalkState::Continue;
                }
            };
            if let Err(reason @ DiscoverySkipReason::EscapesRoot { .. }) = &candidate {
                if !policy.is_excluded(&rel_str)
                    && fs::metadata(p).is_ok_and(|target| target.is_dir())
                {
                    recover_lock(shared)
                        .skipped_paths
                        .push((rel_str, reason.clone()));
                    return ignore::WalkState::Continue;
                }
            }
            match policy.evaluate(&rel_str) {
                PathVerdict::Indexable => {}
                PathVerdict::NotSource => {
                    recover_lock(shared)
                        .skipped_paths
                        .push((rel_str, DiscoverySkipReason::NonSource));
                    return ignore::WalkState::Continue;
                }
                PathVerdict::ExcludedByPolicy { rule } => {
                    recover_lock(shared)
                        .skipped_paths
                        .push((rel_str, DiscoverySkipReason::ExcludedByPolicy { rule }));
                    return ignore::WalkState::Continue;
                }
            }
            let bytes = match candidate {
                Ok(bytes) => bytes,
                Err(reason) => {
                    recover_lock(shared).skipped_paths.push((rel_str, reason));
                    return ignore::WalkState::Continue;
                }
            };
            if bytes > MAX_SOURCE_BYTES {
                recover_lock(shared).skipped_paths.push((
                    rel_str,
                    DiscoverySkipReason::Oversized {
                        bytes,
                        limit: MAX_SOURCE_BYTES,
                    },
                ));
                return ignore::WalkState::Continue;
            }
            recover_lock(shared).candidates.push(Candidate {
                relative: rel_str,
                absolute: p.to_path_buf(),
                identity,
            });
            ignore::WalkState::Continue
        })
    });

    if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err(BuildCancelled.into());
    }

    let SharedWalkState {
        candidates,
        mut skipped_paths,
        fatal,
    } = shared
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(error) = fatal {
        return Err(error.into());
    }

    for (directory, reason) in recover_lock(&pruned).iter() {
        skipped_paths.push((directory.clone(), reason.clone()));
    }
    for (directory, reason) in recover_lock(&unreadable).iter() {
        skipped_paths.push((
            directory.clone(),
            DiscoverySkipReason::Unreadable {
                reason: format!("CACHEDIR.TAG could not be examined: {reason}"),
            },
        ));
    }

    let found = found
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let marker_errors = std::mem::take(&mut *recover_lock(&marker_errors));
    let manifests = crate::gomod::finalize_project_manifests(&repo, &policy, found, marker_errors)?;

    let report = DiscoveryReport {
        yielded_paths: Vec::new(),
        skipped_paths,
    };
    Ok((candidates, report, manifests))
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
        .map(|(relative, _)| {
            if cancelled() || over_budget() {
                return Err((
                    relative,
                    DiscoverySkipReason::Unreadable {
                        reason: "scan cancelled".to_string(),
                    },
                ));
            }
            let result = match read_listed_source(root, &relative) {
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
        let candidate = match identified_candidate_kind(root, p).0 {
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
            | CandidateKind::NotUnderThisName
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
    use super::{is_gitignored_observed, IgnoreVerdict, SiblingChurn, WalkPhase};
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

    /// Linux may stamp ctime from a coarse clock — always before 6.13, and
    /// after it on a filesystem that has not opted in to fine-grained
    /// timestamps — so a rename within one tick of the previous change leaves
    /// ctime where it was and the disturbance is invisible to a stamp. Each
    /// disturbance waits past the tick first, so these tests assert what a
    /// stamp can see rather than racing the clock. (Production has no such
    /// wait: see [`super::EntryStamp::moved_since`] for that blind spot.)
    fn past_ctime_tick() {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    /// An editor's rename-away-and-back, landing around the walk.
    fn hide_during_walk(root: &Path, phase: WalkPhase) {
        past_ctime_tick();
        match phase {
            WalkPhase::BeforeWalk => std::fs::rename(root.join("agent.py"), away(root)).unwrap(),
            WalkPhase::AfterWalk => std::fs::rename(away(root), root.join("agent.py")).unwrap(),
        }
    }

    fn settled(ignored: bool) -> impl Fn(&anyhow::Result<IgnoreVerdict>) -> bool {
        move |verdict| matches!(verdict, Ok(IgnoreVerdict::Settled { ignored: found, .. }) if *found == ignored)
    }

    /// The walk missed a source file because it was renamed away while the
    /// walk read its directory, and it was back by the time anyone looked. That
    /// is not an ignore verdict.
    #[test]
    fn a_walk_that_missed_a_moving_file_is_walked_again_not_called_ignored() {
        let root = scratch_repo("missed-once");
        let mut calls = 0;
        let verdict = is_gitignored_observed(
            &root,
            &root.join("agent.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |phase| {
                if calls < 2 {
                    hide_during_walk(&root, phase);
                }
                calls += 1;
            },
        );
        assert!(
            settled(false)(&verdict),
            "a source file that no rule names was called ignored because one walk missed it: \
             {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A file gone when the walk ends is the absent-path case: fail open, and
    /// say the answer came from nothing being there, so no caller keeps it.
    #[test]
    fn a_file_that_vanished_under_the_walk_is_not_called_ignored() {
        let root = scratch_repo("vanished");
        let mut calls = 0;
        let verdict = is_gitignored_observed(
            &root,
            &root.join("agent.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |phase| {
                if calls == 0 {
                    assert_eq!(phase, WalkPhase::BeforeWalk);
                    std::fs::remove_file(root.join("agent.py")).unwrap();
                }
                calls += 1;
            },
        );
        assert!(
            matches!(verdict, Ok(IgnoreVerdict::Absent { ignored: false, .. })),
            "a file that vanished mid-walk must fail open as an absent-path answer: {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A path with nothing at it, under no ignored directory, fails open, and
    /// the answer says it came from absence. Under an ignored directory it is
    /// ignored, and still an absent-path answer.
    #[test]
    fn an_absent_path_is_answered_as_absent_not_settled() {
        let root = scratch_repo("absent");
        std::fs::write(root.join(".gitignore"), "ignored.py\nbuild/\n").unwrap();
        std::fs::create_dir_all(root.join("build")).unwrap();
        let verdict = |relative: &str| {
            is_gitignored_observed(
                &root,
                &root.join(relative),
                false,
                SiblingChurn::Disturbs,
                &mut |_| {},
            )
            .unwrap()
        };
        assert!(matches!(
            verdict("gone.py"),
            IgnoreVerdict::Absent { ignored: false, .. }
        ));
        assert!(
            matches!(
                verdict("ignored.py"),
                IgnoreVerdict::Settled { ignored: true, .. }
            ),
            "precondition: an existing ignored file is settled"
        );
        std::fs::remove_file(root.join("ignored.py")).unwrap();
        assert!(
            matches!(
                verdict("ignored.py"),
                IgnoreVerdict::Absent { ignored: false, .. }
            ),
            "a deleted ignored file is an absent-path answer, which no caller may keep"
        );
        assert!(matches!(
            verdict("build/gone.py"),
            IgnoreVerdict::Absent { ignored: true, .. }
        ));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An entry that will not hold still across any attempt is unsettled, and
    /// says so. Unix only: Windows has no status-change time to see a rename
    /// away and back.
    #[cfg(unix)]
    #[test]
    fn an_entry_that_never_holds_still_is_undecidable_not_ignored() {
        let root = scratch_repo("churning");
        let verdict = is_gitignored_observed(
            &root,
            &root.join("agent.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |phase| {
                hide_during_walk(&root, phase);
            },
        );
        assert!(
            matches!(verdict, Ok(IgnoreVerdict::Unsettled)),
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
        let verdict = is_gitignored_observed(
            &root,
            &root.join("agent.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |phase| {
                if calls < 4 {
                    hide_during_walk(&root, phase);
                }
                calls += 1;
            },
        );
        assert!(
            settled(false)(&verdict),
            "two walks disturbed by a moving file were taken as two ignore misses: {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An ignored file written to during every walk, as a log or build output
    /// is, keeps its verdict: a write in place is not a move, so it must not
    /// fall through to an unsettled answer the watcher would hold and retry.
    #[test]
    fn an_ignored_file_written_during_every_walk_is_still_ignored() {
        use std::io::Write;
        let root = scratch_repo("written");
        let target = root.join("ignored.py");
        let mut writes = 0u32;
        let verdict =
            is_gitignored_observed(&root, &target, false, SiblingChurn::Disturbs, &mut |_| {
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
            settled(true)(&verdict),
            "an ignored file being written to was not called ignored: {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Renamed away, written while away, and renamed back, during each of the
    /// first two walks. The file's inode, birth time and name all match
    /// afterwards and both its times moved, exactly as for a write in place; the
    /// directory the walk read is what changed.
    #[cfg(unix)]
    #[test]
    fn a_file_renamed_away_written_and_renamed_back_is_not_called_ignored() {
        use std::io::Write;
        let root = scratch_repo("away-written-back");
        let mut calls = 0;
        let verdict = is_gitignored_observed(
            &root,
            &root.join("agent.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |phase| {
                if calls < 4 {
                    past_ctime_tick();
                    match phase {
                        WalkPhase::BeforeWalk => {
                            std::fs::rename(root.join("agent.py"), away(&root)).unwrap()
                        }
                        WalkPhase::AfterWalk => {
                            let mut away_file = std::fs::OpenOptions::new()
                                .append(true)
                                .open(away(&root))
                                .unwrap();
                            writeln!(away_file, "def later(): pass").unwrap();
                            drop(away_file);
                            std::fs::rename(away(&root), root.join("agent.py")).unwrap();
                        }
                    }
                }
                calls += 1;
            },
        );
        assert!(
            settled(false)(&verdict),
            "a file renamed away, written and renamed back during two walks was called \
             ignored: {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The directory above the file is renamed away and back during each of
    /// the first two walks. The file itself never changes, so only a stamp of
    /// the directory can see why the walk missed it.
    #[cfg(unix)]
    #[test]
    fn a_parent_directory_renamed_away_and_back_is_not_called_ignored() {
        let root = scratch_repo("parent-away");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/agent.py"), "def owner(): pass\n").unwrap();
        let mut calls = 0;
        let verdict = is_gitignored_observed(
            &root,
            &root.join("sub/agent.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |phase| {
                if calls < 4 {
                    past_ctime_tick();
                    match phase {
                        WalkPhase::BeforeWalk => {
                            std::fs::rename(root.join("sub"), root.join("sub.away")).unwrap()
                        }
                        WalkPhase::AfterWalk => {
                            std::fs::rename(root.join("sub.away"), root.join("sub")).unwrap()
                        }
                    }
                }
                calls += 1;
            },
        );
        assert!(
            settled(false)(&verdict),
            "a file whose directory was renamed away and back during two walks was called \
             ignored: {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Guard for the directory stamps: churn inside an ignored build tree,
    /// below the directory the walk prunes at, is not a move of anything the
    /// walk read. Without this a busy `target/` would never be settled ignored.
    #[test]
    fn churn_inside_an_ignored_tree_does_not_unsettle_its_verdict() {
        let root = scratch_repo("busy-ignored");
        std::fs::write(root.join(".gitignore"), "ignored.py\nbuild/\n").unwrap();
        std::fs::create_dir_all(root.join("build/deep")).unwrap();
        std::fs::write(root.join("build/deep/out.py"), "x = 1\n").unwrap();
        let mut churn = 0u32;
        let verdict = is_gitignored_observed(
            &root,
            &root.join("build/deep/out.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |_| {
                past_ctime_tick();
                churn += 1;
                for dir in ["build", "build/deep"] {
                    let scratch = root.join(dir).join(format!("tmp-{churn}.o"));
                    std::fs::write(&scratch, "o").unwrap();
                    if churn.is_multiple_of(2) {
                        std::fs::remove_file(&scratch).unwrap();
                    }
                }
            },
        );
        assert!(
            settled(true)(&verdict),
            "an ignored build output was not settled ignored while its tree churned: \
             {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Deleted and recreated under the same inode number, which ext4 and tmpfs
    /// hand out again at once: inode, directory and name all match, and both
    /// times moved as they do for a write in place. Only the birth time says
    /// this is a different file. A constructed stamp, because APFS (where this
    /// suite also runs) never reuses an inode number soon enough to stage it.
    #[cfg(unix)]
    #[test]
    fn an_entry_recreated_under_a_reused_inode_has_moved() {
        use super::EntryStamp;
        let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let before = EntryStamp {
            modified: Some(at(100)),
            born: Some(at(100)),
            ino: 7,
            ctime: (100, 0),
        };
        let recreated = EntryStamp {
            modified: Some(at(200)),
            born: Some(at(200)),
            ino: 7,
            ctime: (200, 0),
        };
        assert!(
            recreated.moved_since(&before),
            "a file deleted and recreated under a reused inode was read as written in place"
        );
        // Control: the same file written in place keeps its birth time, and is
        // not a move.
        let written = EntryStamp {
            born: before.born,
            ..recreated
        };
        assert!(!written.moved_since(&before));
    }

    /// A grandparent renamed away and back while the walk was below it makes
    /// the read of the parent fail, and the miss looks like any other: the
    /// parent and the file never changed. Only the grandparent's stamp, a
    /// rename (status-change time moved, contents did not), can say so.
    #[cfg(unix)]
    #[test]
    fn a_grandparent_that_moved_under_the_walk_disturbs_it() {
        use super::{walk_was_disturbed, EntryStamp};
        let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let stamp = |ino: u64, ctime: u64, mtime: u64| {
            Some(EntryStamp {
                modified: Some(at(mtime)),
                born: Some(at(1)),
                ino,
                ctime: (ctime as i64, 0),
            })
        };
        // root, g, p, file: the walk reached p and missed the file.
        let before = vec![
            stamp(1, 10, 10),
            stamp(2, 10, 10),
            stamp(3, 10, 10),
            stamp(4, 10, 10),
        ];
        let mut after = before.clone();
        after[1] = stamp(2, 20, 10);
        assert!(
            walk_was_disturbed(&before, &after, 2, SiblingChurn::Disturbs),
            "a grandparent renamed away and back during the walk was not seen"
        );
        // Control: files created and removed inside the grandparent move both
        // of its times, which is churn rather than a rename.
        after[1] = stamp(2, 20, 20);
        assert!(!walk_was_disturbed(
            &before,
            &after,
            2,
            SiblingChurn::Disturbs
        ));
    }

    /// A directory in the chain that cannot be listed (here, readable bits
    /// removed; in production EMFILE or EACCES) is a walk that could not run,
    /// not a walk that missed the file: the answer is an error, never a miss.
    #[cfg(unix)]
    #[test]
    fn an_unlistable_directory_in_the_chain_is_an_error_not_a_miss() {
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_repo("unlistable");
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("agent.py"), "def owner(): pass\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o300)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            // Running as root: permissions do not bind, so there is nothing to test.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            eprintln!("skipped: permissions do not bind for this user");
            return;
        }
        let verdict = is_gitignored_observed(
            &root,
            &locked.join("agent.py"),
            false,
            SiblingChurn::Disturbs,
            &mut |_| {},
        );
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            verdict.is_err(),
            "a walk that could not list a directory above the file counted as a miss: \
             {verdict:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Codegen creating files beside an ignored one changes the listing every
    /// walk reads. Read strictly, the ignored file never settles; tolerating
    /// sibling churn — the last answer the watcher and the drain ask for — it
    /// settles as ignored, because the file itself and every directory above
    /// it held still.
    #[cfg(unix)]
    #[test]
    fn sibling_churn_unsettles_a_strict_verdict_and_is_tolerated_when_asked() {
        let root = scratch_repo("sibling-churn");
        std::fs::write(root.join(".gitignore"), "*_pb2.py\n").unwrap();
        std::fs::create_dir_all(root.join("gen")).unwrap();
        std::fs::write(root.join("gen/x_pb2.py"), "X = 1\n").unwrap();
        let target = root.join("gen/x_pb2.py");
        let mut created = 0u32;
        let mut churn = |_: WalkPhase| {
            past_ctime_tick();
            created += 1;
            std::fs::write(root.join(format!("gen/tmp-{created}.py")), "pass\n").unwrap();
        };
        let strict =
            is_gitignored_observed(&root, &target, false, SiblingChurn::Disturbs, &mut churn);
        assert!(
            matches!(strict, Ok(IgnoreVerdict::Unsettled)),
            "precondition: read strictly, churn beside the file leaves it unsettled: {strict:?}"
        );
        let tolerant =
            is_gitignored_observed(&root, &target, false, SiblingChurn::Tolerated, &mut churn);
        assert!(
            settled(true)(&tolerant),
            "tolerating sibling churn, an ignored file that held still was not settled: \
             {tolerant:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A batch answers every path exactly as asking for it alone does, across
    /// every kind of answer: ignored, not ignored, absent, a child of an
    /// ignored directory (present and absent), a negated rule, and a nested
    /// `.gitignore` applying to its own directory and below.
    #[test]
    fn a_batch_and_single_paths_agree_on_every_kind_of_verdict() {
        use super::{ignore_verdict_with, ignore_verdicts_with};
        let root = scratch_repo("batch-agrees");
        std::fs::write(root.join(".gitignore"), "*.env\n!keep.env\nbuild/\n").unwrap();
        for (path, body) in [
            ("secret.env", "S=1\n"),
            ("keep.env", "K=1\n"),
            ("main.py", "x = 1\n"),
            ("build/out.py", "x = 1\n"),
            ("sub/.gitignore", "local_*.py\n"),
            ("sub/local_x.py", "x = 1\n"),
            ("sub/kept.py", "x = 1\n"),
            ("sub/deeper/local_y.py", "x = 1\n"),
            ("sub/deeper/kept.py", "x = 1\n"),
        ] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, body).unwrap();
        }
        let expected = [
            ("secret.env", Some(true)),
            ("keep.env", Some(false)),
            ("main.py", Some(false)),
            ("gone.py", Some(false)),
            ("build/out.py", Some(true)),
            ("build/gone.py", Some(true)),
            ("build", Some(true)),
            ("sub/local_x.py", Some(true)),
            ("sub/kept.py", Some(false)),
            ("sub/deeper/local_y.py", Some(true)),
            ("sub/deeper/kept.py", Some(false)),
            ("sub/deeper/gone.py", Some(false)),
        ];
        let paths: Vec<PathBuf> = expected.iter().map(|(path, _)| root.join(path)).collect();
        let batch = ignore_verdicts_with(&root, &paths, SiblingChurn::Disturbs).unwrap();
        assert_eq!(batch.len(), paths.len());
        for ((path, ignored), from_batch) in expected.iter().zip(batch) {
            let from_batch = from_batch.unwrap();
            let alone = ignore_verdict_with(&root, &root.join(path), false, SiblingChurn::Disturbs)
                .unwrap();
            assert_eq!(
                from_batch, alone,
                "{path}: the batch and a single ask disagree"
            );
            assert_eq!(from_batch.ignored(), *ignored, "{path}: {from_batch:?}");
            let absent = path.contains("gone");
            assert_eq!(
                matches!(from_batch, IgnoreVerdict::Absent { .. }),
                absent,
                "{path}: {from_batch:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One target in a batch that keeps moving does not unsettle another in a
    /// different directory: each keeps its own stamps and its own count.
    #[cfg(unix)]
    #[test]
    fn a_moving_path_in_a_batch_leaves_the_others_settled() {
        use super::ignore_verdicts_observed;
        let root = scratch_repo("batch-moving");
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("a/agent.py"), "def owner(): pass\n").unwrap();
        std::fs::write(root.join("b/ignored.py"), "x = 1\n").unwrap();
        let paths = vec![root.join("a/agent.py"), root.join("b/ignored.py")];
        let verdicts =
            ignore_verdicts_observed(&root, &paths, SiblingChurn::Disturbs, &mut |phase| {
                past_ctime_tick();
                match phase {
                    WalkPhase::BeforeWalk => {
                        std::fs::rename(root.join("a/agent.py"), root.join("a/agent.away")).unwrap()
                    }
                    WalkPhase::AfterWalk => {
                        std::fs::rename(root.join("a/agent.away"), root.join("a/agent.py")).unwrap()
                    }
                }
            })
            .unwrap();
        assert!(
            matches!(verdicts[0], Ok(IgnoreVerdict::Unsettled)),
            "the path moved under every walk: {:?}",
            verdicts[0]
        );
        assert!(
            settled(true)(&verdicts[1]),
            "a still path in another directory was not settled: {:?}",
            verdicts[1]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A directory that cannot be listed fails the paths below it and no
    /// other path in the batch.
    #[cfg(unix)]
    #[test]
    fn an_unlistable_directory_fails_only_the_paths_below_it() {
        use super::ignore_verdicts_with;
        use std::os::unix::fs::PermissionsExt;
        let root = scratch_repo("batch-unlistable");
        let locked = root.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("a.py"), "x = 1\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o300)).unwrap();
        if std::fs::read_dir(&locked).is_ok() {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
            eprintln!("skipped: permissions do not bind for this user");
            return;
        }
        let paths = vec![
            locked.join("a.py"),
            root.join("agent.py"),
            root.join("ignored.py"),
        ];
        let verdicts = ignore_verdicts_with(&root, &paths, SiblingChurn::Disturbs);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let verdicts = verdicts.unwrap();
        assert!(
            verdicts[0].is_err(),
            "below the unlistable directory: {:?}",
            verdicts[0]
        );
        assert!(settled(false)(&verdicts[1]), "{:?}", verdicts[1]);
        assert!(settled(true)(&verdicts[2]), "{:?}", verdicts[2]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Positive control: a rule that names the file still ignores it, and an
    /// unnamed one still is not, with nothing moving.
    #[test]
    fn a_stable_file_keeps_its_ignore_verdict() {
        let root = scratch_repo("stable");
        let verdict = |name: &str| {
            is_gitignored_observed(
                &root,
                &root.join(name),
                false,
                SiblingChurn::Disturbs,
                &mut |_| {},
            )
        };
        assert!(settled(true)(&verdict("ignored.py")));
        assert!(settled(false)(&verdict("agent.py")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn source_identity_reader_matches_source_identity_bytes() {
        use std::io::{self, Read};

        struct ChunkedInterruptedReader<'a> {
            data: &'a [u8],
            pos: usize,
            step: usize,
            interrupted_once: bool,
        }

        impl Read for ChunkedInterruptedReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if !self.interrupted_once && self.pos > 0 {
                    self.interrupted_once = true;
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "retry"));
                }
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let n = self.step.min(buf.len()).min(self.data.len() - self.pos);
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }

        let large: Vec<u8> = (0..(40 * 1024)).map(|i| (i % 251) as u8).collect();
        for sample in [b"".as_slice(), b"def alpha():\n    return 1\n", &large] {
            let expected = super::source_identity_bytes(sample);
            let streamed = super::source_identity_reader(sample).unwrap();
            assert_eq!(streamed, expected);

            let chunked = super::source_identity_reader(ChunkedInterruptedReader {
                data: sample,
                pos: 0,
                step: 7,
                interrupted_once: false,
            })
            .unwrap();
            assert_eq!(chunked, expected);
        }
    }

    #[test]
    fn scan_tree_hashes_matches_scan_tree_on_real_tree() {
        let root = scratch_repo("hash-only-walk");
        std::fs::write(root.join("extra.rs"), "pub fn extra() -> i32 { 42 }\n").unwrap();
        let full = crate::scan_tree(&root).expect("scan_tree");
        let hashes = crate::scan_tree_hashes(&root).expect("scan_tree_hashes");

        let full_hashes: Vec<(String, u64)> = full
            .file_hashes()
            .into_iter()
            .map(|(p, h)| (p.to_string(), h))
            .collect();
        assert_eq!(hashes.hashes, full_hashes);
        assert_eq!(hashes.report.yielded_paths, full.report.yielded_paths);
        assert_eq!(hashes.report.skipped_paths, full.report.skipped_paths);

        let mut stored: std::collections::BTreeMap<String, u64> = full_hashes.into_iter().collect();
        stored.insert("deleted.py".to_string(), 12345);
        if let Some(hash) = stored.get_mut("extra.rs") {
            *hash ^= 1;
        }
        let d_hashes = hashes.file_delta(&stored);
        let d_full = full.file_delta(&stored);
        assert_eq!(d_hashes.added, d_full.added);
        assert_eq!(d_hashes.changed, d_full.changed);
        assert_eq!(d_hashes.removed, d_full.removed);
        assert_eq!(d_hashes.over_limit, d_full.over_limit);
        assert_eq!(d_hashes.unchanged, d_full.unchanged);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hash_source_streaming_matches_read_source_identity_across_chunk_boundaries() {
        let root = scratch_repo("streaming-hash");

        // Empty file.
        let empty = root.join("empty.py");
        std::fs::write(&empty, "").unwrap();
        let (h, len) = super::hash_source_streaming(&empty).unwrap();
        assert_eq!(len, 0);
        assert_eq!(
            h,
            super::source_identity(&super::read_source(&empty).unwrap())
        );

        // Multi-byte UTF-8 character straddling the 64 KiB chunk boundary.
        let boundary = root.join("boundary.py");
        let mut content = String::with_capacity(65_600);
        content.push_str(&"a".repeat(64 * 1024 - 1));
        content.push('🦀'); // 4-byte UTF-8 char split across chunk 0 and chunk 1
        content.push_str("\ndef end():\n    return 42\n");
        std::fs::write(&boundary, &content).unwrap();
        let (h, len) = super::hash_source_streaming(&boundary).unwrap();
        assert_eq!(len, content.len() as u64);
        assert_eq!(
            h,
            super::source_identity(&super::read_source(&boundary).unwrap())
        );

        // Invalid UTF-8 is refused just like read_source.
        let bad_utf8 = root.join("bad.py");
        std::fs::write(&bad_utf8, [b'a', 0xff, 0xfe, b'\n']).unwrap();
        assert!(super::hash_source_streaming(&bad_utf8).is_err());

        // Truncated trailing UTF-8 at EOF is refused.
        let truncated = root.join("truncated.py");
        std::fs::write(&truncated, [b'a', 0xf0, 0x9f]).unwrap();
        assert!(super::hash_source_streaming(&truncated).is_err());

        // scan_tree_hashes matches scan_tree hashes and report.
        let _ = std::fs::remove_file(&bad_utf8);
        let _ = std::fs::remove_file(&truncated);
        let full = super::scan_tree(&root).unwrap();
        let streamed = super::scan_tree_hashes(&root).unwrap();
        let full_hashes: Vec<(String, u64)> = full
            .file_hashes()
            .into_iter()
            .map(|(p, h)| (p.to_string(), h))
            .collect();
        assert_eq!(streamed.hashes, full_hashes);
        assert_eq!(streamed.report.yielded_paths, full.report.yielded_paths);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gitfile_exclude_filter_probes_each_unique_directory_at_most_once() {
        let root = scratch_repo("vcs-boundary-cache");
        // Root has a `.git/` directory from `scratch_repo`.
        std::fs::create_dir_all(root.join("a/b/c")).unwrap();
        for i in 0..10 {
            std::fs::write(root.join(format!("a/b/c/file_{i}.py")), "x = 1\n").unwrap();
        }

        // Nested submodule/worktree with a `.git` pointer file and `info/exclude`.
        let gitdir = root.join(".git/modules/sub");
        std::fs::create_dir_all(gitdir.join("info")).unwrap();
        std::fs::write(
            gitdir.join("info/exclude"),
            "ignored_by_exclude.py\nkept_by_whitelist.py\n",
        )
        .unwrap();
        let sub = root.join("sub");
        std::fs::create_dir_all(sub.join("nested")).unwrap();
        std::fs::write(sub.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        std::fs::write(sub.join(".gitignore"), "!kept_by_whitelist.py\n").unwrap();
        std::fs::write(sub.join("nested/ignored_by_exclude.py"), "x = 1\n").unwrap();
        std::fs::write(sub.join("nested/kept_by_whitelist.py"), "x = 2\n").unwrap();
        for i in 0..10 {
            std::fs::write(sub.join(format!("nested/normal_{i}.py")), "x = 3\n").unwrap();
        }

        // Nested `.jj` directory.
        let jj_sub = root.join("jj_sub");
        std::fs::create_dir_all(jj_sub.join(".jj")).unwrap();
        std::fs::create_dir_all(jj_sub.join("deep")).unwrap();
        for i in 0..5 {
            std::fs::write(jj_sub.join(format!("deep/f_{i}.py")), "x = 4\n").unwrap();
        }

        let filter = super::GitfileExcludeFilter::new(None);
        let probe_counter = std::sync::Arc::clone(&filter.probe_count);
        let mut builder = super::base_walk_builder(&root);
        builder.filter_entry(move |entry| filter.admits(entry));

        let mut seen_files: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut unique_dirs: std::collections::BTreeSet<PathBuf> =
            std::collections::BTreeSet::new();
        for entry in builder.build().flatten() {
            if let Some(parent) = entry.path().parent() {
                if entry.depth() > 0 {
                    unique_dirs.insert(parent.to_path_buf());
                }
            }
            if entry.file_type().is_some_and(|ft| ft.is_file()) {
                if let Ok(rel) = entry.path().strip_prefix(&root) {
                    seen_files.insert(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }

        // Verify ignore precedence: `info/exclude` drops `ignored_by_exclude.py`,
        // while `.gitignore` whitelist keeps `kept_by_whitelist.py`.
        assert!(
            !seen_files.contains("sub/nested/ignored_by_exclude.py"),
            "info/exclude behind .git pointer file must exclude ignored_by_exclude.py"
        );
        assert!(
            seen_files.contains("sub/nested/kept_by_whitelist.py"),
            ".gitignore whitelist must override info/exclude"
        );
        assert!(seen_files.contains("a/b/c/file_0.py"));
        assert!(seen_files.contains("jj_sub/deep/f_0.py"));

        // Verify at-most-once probing per unique directory in the walked tree.
        let probes = probe_counter.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            probes <= unique_dirs.len(),
            "expected at most {} probes (unique parent dirs), got {} (dirs: {:?})",
            unique_dirs.len(),
            probes,
            unique_dirs
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_tree_hashes_and_manifests_matches_separate_passes() {
        let root = scratch_repo("combined-single-pass");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.go"), "package main\nfunc main() {}\n").unwrap();
        std::fs::write(root.join("go.mod"), "module example.com/app\n\ngo 1.22\n").unwrap();
        std::fs::write(root.join("package.json"), r#"{"name": "app"}"#).unwrap();

        // Tagged cache directory must be pruned identically by both passes.
        std::fs::create_dir_all(root.join("cached")).unwrap();
        std::fs::write(
            root.join("cached/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        std::fs::write(root.join("cached/ignored.py"), "x = 1\n").unwrap();
        std::fs::write(root.join("cached/go.mod"), "module should.not/be/read\n").unwrap();

        // Policy-excluded directory (`testdata/`) holding a broken manifest and
        // a valid one: the whole subtree is out of scope for sources and
        // manifests alike, so neither file is examined by either pass.
        std::fs::create_dir_all(root.join("testdata/broken")).unwrap();
        std::fs::write(root.join("testdata/broken/sample.py"), "def f(): pass\n").unwrap();
        std::fs::write(root.join("testdata/broken/go.mod"), "// no module line\n").unwrap();
        std::fs::create_dir_all(root.join("testdata/valid")).unwrap();
        std::fs::write(
            root.join("testdata/valid/go.mod"),
            "module example.com/fixture\n",
        )
        .unwrap();

        let separate_hashes = super::scan_tree_hashes(&root).expect("scan_tree_hashes");
        let separate_manifests =
            super::collect_project_manifests(&root).expect("collect_project_manifests");
        let combined =
            super::scan_tree_hashes_and_manifests(&root).expect("scan_tree_hashes_and_manifests");

        assert_eq!(combined.hashes.hashes, separate_hashes.hashes);
        assert_eq!(
            combined.hashes.report.yielded_paths,
            separate_hashes.report.yielded_paths
        );
        assert_eq!(
            combined.hashes.report.skipped_paths,
            separate_hashes.report.skipped_paths
        );
        assert_eq!(combined.manifests.go_modules, separate_manifests.go_modules);
        assert_eq!(combined.manifests.refusals, separate_manifests.refusals);
        assert_eq!(combined.manifests.examined, separate_manifests.examined);
        for manifests in [&combined.manifests, &separate_manifests] {
            assert!(
                !manifests
                    .refusals
                    .iter()
                    .any(|(path, _)| path.starts_with("testdata/")),
                "a manifest under testdata/ is not a coverage gap: {:?}",
                manifests.refusals
            );
            assert!(
                !manifests
                    .examined
                    .iter()
                    .any(|path| path.starts_with("testdata/")),
                "no manifest under testdata/ may be read: {:?}",
                manifests.examined
            );
            assert_eq!(
                manifests
                    .go_modules
                    .iter()
                    .map(|module| module.prefix.as_str())
                    .collect::<Vec<_>>(),
                ["example.com/app"]
            );
        }
        // The exclusion is disclosed once, at the shallowest excluded ancestor.
        assert_eq!(
            combined
                .hashes
                .report
                .excluded_by_policy()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            ["testdata"]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Hashes the caller vouches for replace the read and nothing else: the
    /// inventory, the refusals and the manifests are what the full scan finds.
    #[test]
    fn a_scan_with_known_hashes_differs_only_in_what_it_read() {
        let root = scratch_repo("known-hashes");
        std::fs::create_dir_all(root.join("src")).unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(
                root.join(format!("src/{name}.py")),
                format!("x = '{name}'\n"),
            )
            .unwrap();
        }
        std::fs::write(root.join("src/latin1.py"), b"x = '\xff'\n").unwrap();
        std::fs::write(root.join("go.mod"), "module example.com/app\n").unwrap();
        let full = super::scan_tree_hashes_and_manifests(&root).unwrap();
        assert_eq!(full.hashes.files_hashed, full.hashes.hashes.len() + 1);

        let mut known = super::KnownHashes::default();
        for ((path, hash), identity) in full.hashes.hashes.iter().zip(&full.hashes.identities) {
            known.insert(path.clone(), identity.expect("a regular file"), *hash);
        }
        let scan = || {
            let options = super::HashScanOptions {
                known: Some(&known),
                ..Default::default()
            };
            super::scan_tree_hashes_and_manifests_with(&root, options).unwrap()
        };
        let again = scan();
        // A refused file has no hash to know, so it is asked again every time.
        assert_eq!(again.hashes.files_hashed, 1);
        assert_eq!(again.hashes.hashes, full.hashes.hashes);
        assert_eq!(again.hashes.identities, full.hashes.identities);
        assert_eq!(
            again.hashes.report.yielded_paths,
            full.hashes.report.yielded_paths
        );
        assert_eq!(
            again.hashes.report.skipped_paths,
            full.hashes.report.skipped_paths
        );
        assert_eq!(again.manifests, full.manifests);

        std::fs::write(root.join("src/b.py"), "x = 'B'\n").unwrap();
        let edited = scan();
        assert_eq!(edited.hashes.files_hashed, 2);
        assert_ne!(edited.hashes.hashes, full.hashes.hashes);
        let _ = std::fs::remove_dir_all(&root);
    }
}
