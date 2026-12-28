//! The store behind `dc_regress::CodeGraph`.
//!
//! `dc-regress` answers "which commits could have caused this" from a graph it
//! is handed, deliberately knowing nothing about how that graph is stored. This
//! crate is the one place that knows both — it reads the persisted generation
//! and presents it through the trait.
//!
//! # Why this is a crate and not a module
//!
//! It began as a private module inside `devmap-cli`, which is a *binary*: no
//! other host could reach it. GitPulse links the same `devmap-store` and wants
//! the same answer, so it would have had to write a second adapter — and the
//! two would have had to agree, silently, about the cone direction, the walk
//! budget and how a symptom name resolves. The cone direction alone was already
//! wrong once here (see [`CodeGraph::cone`]); getting it wrong in one of two
//! copies is the shape where one host answers `[]` and nobody can say why.
//!
//! It is also not a feature of `dc-regress`. That crate's manifest states the
//! reason: `CodeGraph` is a trait precisely so the analysis has no dependency
//! on a store and no configuration that compiles differently. An optional
//! feature there would have taken that away. An adapter crate depends on both
//! and neither depends on it, which leaves both ends as they were.
//!
//! # Where the basis comes from
//!
//! The analysis is only sound if the byte offsets in the graph and the lines in
//! the blame describe the same content, and the store does not record a git
//! blob id per file. What it does record is the `head_sha` its generation was
//! built at. So this adapter resolves `<head_sha>:<path>` through git to get the
//! blob id of exactly the content that was indexed, and the caller runs the
//! analysis with `until = head_sha`. Both halves then name the same object by
//! construction, and `dc_regress::join::attribute` can check it rather than
//! assume it.
//!
//! When the index was built over a dirty working tree, the committed blob is
//! *not* what was indexed. That is exactly the case the basis check exists to
//! catch, and it surfaces as a `BlobMismatch` rather than as a wrong answer.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use dc_regress::history::HistoryRefusal;
use dc_regress::{
    AffectedTestFile, BlobIdentity, BlobReader, CodeGraph, ConeEntry, GraphSymbol, WalkCaveat,
    WalkCompleteness, WalkReasonCollector,
};
use devmap_query::model::{Request, ResolutionAvailability};
use devmap_query::{
    HonestyCategory, HonestyCaveat, HonestySummary, StackedStore, StoreQueryEngine,
};
use devmap_store::Store;

/// Token budget for the cone walk.
///
/// Generous relative to an interactive query: a truncated cone silently
/// narrows the suspect list, which is the failure this whole crate is built to
/// avoid, so the budget is set where the walk is bounded by its depth rather
/// than by its allowance.
const CONE_BUDGET: u32 = 60_000;

/// Token budget for one chunk of the affected-test walk.
///
/// Same reasoning as [`CONE_BUDGET`]: a budget-trimmed test list is a list
/// missing exactly the tests nobody will run, and the report can only say the
/// list is short — not which tests fell off it.
const TESTS_BUDGET: u32 = 60_000;

/// How far the second walk in [`StoreGraph::seams_past_depth`] looks for a file
/// other code starts or embeds.
///
/// It only fills in the reason of a test list that is already incomplete, so it
/// is bounded where it still reaches a binary's root file from the crates
/// compiled into it.
const SEAM_WALK_DEPTH: usize = 8;

/// Symbols of some files, with the nodes that name a file kept apart.
#[derive(Default)]
struct FileTable {
    by_file: HashMap<String, Vec<GraphSymbol>>,
    /// Node ids that name a file rather than a symbol in one.
    ///
    /// Retained so `resolve_symptom` still accepts a path — asking about a
    /// whole file is a real question — without letting the file node reach
    /// [`CodeGraph::symbols_in`].
    nodes: BTreeSet<String>,
}

impl FileTable {
    fn of(symbols: Vec<devmap_store::StoredSymbol>) -> Self {
        let mut table = Self::default();
        for symbol in symbols {
            // The node-id shape decides, not the stored `kind`: `file_of` and
            // the cone walk already agree that an id without `::` names a
            // file, and a second rule here could disagree with them about the
            // same node. One convention, checked in one way.
            if file_of(&symbol.qualified_name).is_none() {
                table.nodes.insert(symbol.qualified_name);
                continue;
            }
            table
                .by_file
                .entry(symbol.path.clone())
                .or_default()
                .push(GraphSymbol {
                    qualified_name: symbol.qualified_name,
                    file_path: symbol.path,
                    span_start: symbol.span_start,
                    span_end: symbol.span_end,
                    // The store keeps two generations, which is not enough to
                    // compare a symbol's body signature across an arbitrary
                    // commit in the window. Carried as `None` — "not asked" —
                    // rather than invented.
                    body_exact: None,
                });
        }
        table
    }
}

/// Where a graph's symbols come from.
enum SymbolSource {
    /// All of them, read when the graph was made.
    Read(FileTable),
    /// One generation of the store, a file at a time. Pinned to the generation
    /// that was latest when the graph was made, so files read minutes apart
    /// still describe one index.
    Pinned {
        generation: u32,
        files: std::sync::Mutex<HashMap<String, std::sync::Arc<FileRead>>>,
    },
}

/// One file of a pinned generation, or why it could not be read.
type FileRead = Result<FileTable, String>;

pub struct StoreGraph<'a> {
    store: &'a Store,
    /// Optional stacked-worktree delta overlay (`base.sqlite` + `delta.sqlite` + tombstones).
    stacked: Option<&'a StackedStore>,
    repo: PathBuf,
    /// The commit the generation (or stacked worktree) is evaluated at. `None`
    /// when none was recorded or resolved, which makes every basis `Unknown`
    /// and every file refuse — loudly, which is the intent.
    head_sha: Option<String>,
    /// The commit the base store's generation was built at. For untouched base
    /// files in a stacked lane, spans describe this commit rather than a newer
    /// worktree `HEAD`, so unsynced commits on the stacked branch surface as a
    /// `BlobMismatch` instead of matching stale base byte offsets.
    base_head_sha: Option<String>,
    /// Symbols by file, as [`Self::file_symbols`] serves them: every file's at
    /// once for a stacked lane, whose merged symbols come as one page, and each
    /// file's the first time it is asked for otherwise. A change touches a few
    /// files, and reading the whole generation to place it was a quarter of
    /// `blast`.
    ///
    /// **File nodes are not in here.** The store holds one node per file whose
    /// span is the entire file and whose id is the bare path, and presenting
    /// it as a symbol is not a cosmetic wart: every line of every change falls
    /// inside it, so it matches everything and `blast` can never report a line
    /// as landing outside every symbol. A changed import, a changed top-level
    /// constant and a changed license header would all be silently credited to
    /// "the file", and the report would claim to have placed lines it had not
    /// placed. They are kept in [`FileTable::nodes`] for resolution, where
    /// naming a whole file is a legitimate thing to ask for.
    symbols: SymbolSource,
    /// Where blob ids come from. One reader for the graph's life, so the
    /// basis of every file costs one `cat-file` process between them, and an
    /// analysis run over this graph reads its blobs through the same one.
    blobs: BlobReader,
}

impl<'a> StoreGraph<'a> {
    pub fn new(store: &'a Store, repo: &Path) -> anyhow::Result<Self> {
        Self::new_with_stacked(store, None, repo)
    }

    /// Presents a [`StackedStore`] (`base.sqlite` + `delta.sqlite` + tombstones)
    /// rooted at the stacked lane's worktree.
    pub fn from_stacked(stacked: &'a StackedStore) -> anyhow::Result<Self> {
        Self::new_with_stacked(stacked.base_store(), Some(stacked), stacked.worktree_root())
    }

    /// Presents `store` overlaid with an optional [`StackedStore`] delta
    /// layer at `repo`. When `stacked` is `None`, behaves identically to
    /// [`Self::new`].
    pub fn new_with_stacked(
        store: &'a Store,
        stacked: Option<&'a StackedStore>,
        repo: &Path,
    ) -> anyhow::Result<Self> {
        let base_head_sha = store.latest_generation_head_sha()?;
        let head_sha = match stacked {
            Some(stacked) => dc_regress::history::commit_oid(
                std::ffi::OsStr::new("git"),
                stacked.worktree_root(),
                "HEAD",
            )
            .ok(),
            None => base_head_sha.clone(),
        };
        let symbols = match stacked {
            Some(stacked) => {
                let mut table = FileTable::of(
                    stacked
                        .all_merged_symbols()?
                        .map(|page| page.rows)
                        .unwrap_or_default(),
                );
                // Delta-overlay extractions store symbol entries without bare
                // file nodes; retain the overlay file paths so whole-file
                // symptom lookup still resolves against newly added or edited
                // files.
                for path in stacked.overlay().added_extractions.keys() {
                    if !stacked.overlay().is_file_tombstoned(Path::new(path)) {
                        table.nodes.insert(path.clone());
                    }
                }
                SymbolSource::Read(table)
            }
            None => match store.latest_generation_id()? {
                Some(generation) => SymbolSource::Pinned {
                    generation,
                    files: std::sync::Mutex::new(HashMap::new()),
                },
                None => SymbolSource::Read(FileTable::default()),
            },
        };
        Ok(Self {
            store,
            stacked,
            repo: repo.to_path_buf(),
            head_sha,
            base_head_sha,
            symbols,
            blobs: BlobReader::new(std::ffi::OsStr::new("git"), repo),
        })
    }

    /// The same graph reading git through `program` — a test's stand-in for
    /// `git`, or an operator's own build. The analysis it is handed to must
    /// be given the same program to share this graph's reader.
    pub fn with_program(mut self, program: &std::ffi::OsStr) -> Self {
        self.blobs = BlobReader::new(program, &self.repo);
        if let Some(stacked) = self.stacked {
            self.head_sha =
                dc_regress::history::commit_oid(program, stacked.worktree_root(), "HEAD").ok();
        }
        self
    }

    /// A graph rooted at the repository the generation was *built from*,
    /// rather than at one the caller names.
    ///
    /// For hosts that have a store but no root to hand: the daemon dispatches
    /// from a `&Store` alone, so this is the only root available to it.
    ///
    /// **It is the weaker of the two, not the stronger, and the difference
    /// matters when a store has been copied between checkouts** — something
    /// this repository's own guidance tells agents never to do, which is
    /// exactly why it happens. Given a caller-supplied root, a copied store
    /// fails loudly: the blobs under the caller's checkout do not match the
    /// spans, and the basis check refuses by name. Given the *recorded* root,
    /// the analysis reads git from wherever the store was built, finds blobs
    /// that match perfectly, and answers — correctly about a checkout the
    /// caller is not looking at. Prefer [`Self::new`] with a real root
    /// wherever one exists.
    ///
    /// Fails rather than defaulting to the current directory. A wrong root
    /// does not error — it answers, from another repository's history.
    pub fn for_indexed_repo(store: &'a Store) -> anyhow::Result<Self> {
        let root = store.latest_generation_repo_root()?.ok_or_else(|| {
            anyhow::anyhow!(
                "this store recorded no repository root, so there is no checkout its spans \
                 are known to describe — run `devmap build` in a git repository first"
            )
        })?;
        Self::new(store, Path::new(&root))
    }

    /// The commit the analysis must run against for the basis to line up.
    pub fn indexed_head(&self) -> Option<&str> {
        self.head_sha.as_deref()
    }

    /// The checkout this graph reads git from.
    ///
    /// Exposed so a host that built the graph with
    /// [`Self::for_indexed_repo`] can pass the same root to the analysis
    /// rather than resolving one of its own — two roots for one graph is the
    /// disagreement that constructor exists to remove.
    pub fn indexed_repo(&self) -> &Path {
        &self.repo
    }

    /// `file`'s part of a pinned generation, read once.
    fn pinned_file(
        &self,
        generation: u32,
        files: &std::sync::Mutex<HashMap<String, std::sync::Arc<FileRead>>>,
        file: &str,
    ) -> std::sync::Arc<FileRead> {
        let mut files = files
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(read) = files.get(file) {
            return std::sync::Arc::clone(read);
        }
        let read = match self.store.symbols_for_file_in_generation(generation, file) {
            Ok(Some(symbols)) => Ok(FileTable::of(symbols)),
            Ok(None) => Err(format!(
                "index generation {generation}, the one this analysis started from, was pruned \
                 before the symbols of {file} were read; ask again"
            )),
            Err(error) => Err(format!("the symbols of {file} could not be read: {error}")),
        };
        let read = std::sync::Arc::new(read);
        files.insert(file.to_string(), std::sync::Arc::clone(&read));
        read
    }

    /// The symbols declared in `file`, or why they could not be read.
    fn file_symbols(&self, file: &str) -> Result<Vec<GraphSymbol>, String> {
        let of = |table: &FileTable| table.by_file.get(file).cloned().unwrap_or_default();
        match &self.symbols {
            SymbolSource::Read(table) => Ok(of(table)),
            SymbolSource::Pinned { generation, files } => {
                match &*self.pinned_file(*generation, files, file) {
                    Ok(table) => Ok(of(table)),
                    Err(reason) => Err(reason.clone()),
                }
            }
        }
    }

    fn is_known_symbol(&self, target: &str) -> bool {
        let known = |table: &FileTable| {
            table.nodes.contains(target)
                || file_of(target).is_some_and(|file| {
                    table
                        .by_file
                        .get(file)
                        .is_some_and(|symbols| symbols.iter().any(|s| s.qualified_name == target))
                })
        };
        match &self.symbols {
            SymbolSource::Read(table) => known(table),
            SymbolSource::Pinned { generation, files } => {
                let file = file_of(target).unwrap_or(target);
                self.pinned_file(*generation, files, file)
                    .as_ref()
                    .as_ref()
                    .is_ok_and(known)
            }
        }
    }

    /// Returns `true` only when `target` names a symbol or file node known to
    /// this graph AND its defining file is cleanly indexed by a call-capable
    /// extractor (not missing from the store, not call-blind, and not
    /// partial/failed/fallback).
    ///
    /// `devmap-query` puts not-indexed and call-blind seeds into
    /// `unmatched_targets` alongside zero-inbound-edge seeds. Downgrading a
    /// call-blind or non-clean seed to a `seed_without_inbound_edges` caveat
    /// would falsely report `complete: true` when callers could not be
    /// extracted at all.
    fn is_known_call_indexed_symbol(&self, target: &str) -> bool {
        if !self.is_known_symbol(target) {
            return false;
        }
        let file = file_of(target).unwrap_or(target);
        let stored = match self.stacked {
            Some(stacked) => stacked.latest_file(file).ok().flatten(),
            None => self.store.latest_file(file).ok().flatten(),
        };
        stored.is_some_and(|file| file.is_clean_call_indexed())
    }

    /// Collect seeded file paths that are known to this graph but lack clean
    /// call extraction (call-blind languages or non-clean parse outcomes).
    fn non_call_indexed_seed_files(&self, seeds: &[String]) -> BTreeSet<String> {
        let mut files = BTreeSet::new();
        let mut checked = BTreeSet::new();
        for seed in seeds {
            if !self.is_known_symbol(seed) {
                continue;
            }
            let file = file_of(seed).unwrap_or(seed.as_str());
            if !checked.insert(file) {
                continue;
            }
            let stored = match self.stacked {
                Some(stacked) => stacked.latest_file(file).ok().flatten(),
                None => self.store.latest_file(file).ok().flatten(),
            };
            if !stored.is_some_and(|f| f.is_clean_call_indexed()) {
                files.insert(file.to_string());
            }
        }
        files
    }

    /// Why a test walk stopped at `depth` may lack the tests on the far side of
    /// a process or asset seam: the files (a binary's root, an embedded asset) the
    /// change reaches, and the directories whose code starts or embeds them.
    ///
    /// A change in a Rust library is several containment and import hops from
    /// the binary it is compiled into, so at the default depth the Go package
    /// that runs the binary is never reached. The directories are named rather
    /// than their tests listed: every test that touches such a client qualifies,
    /// which would swamp the list of tests that call the change.
    fn seams_past_depth(
        &self,
        engine: &StoreQueryEngine<'_>,
        seeds: &[String],
        depth: u32,
    ) -> anyhow::Result<Option<String>> {
        let depth = depth as usize;
        if depth >= SEAM_WALK_DEPTH {
            return Ok(None);
        }
        let walk = engine.blast_walk_unsampled_many(seeds, 0.0, SEAM_WALK_DEPTH)?;
        let distances: HashMap<&str, usize> = walk
            .bands
            .iter()
            .flat_map(|band| {
                band.members
                    .iter()
                    .map(|(symbol, _)| (symbol.as_str(), band.depth))
            })
            .chain(walk.seeds.iter().map(|(symbol, _)| (symbol.as_str(), 0)))
            .collect();
        let edges = match self.stacked {
            Some(stacked) => stacked
                .generation_edges_with_id(&devmap_query::Cancel::new())?
                .map(|(_, edges)| edges),
            None => self.store.generation_edges()?,
        };
        let Some(edges) = edges else {
            return Ok(None);
        };
        // Whether the walk that stopped at `depth` left out anything above `user`.
        // A nearby client is not enough to say it did not: its tests may sit
        // behind wrappers of their own.
        let cut_above = |user: &str| {
            let mut seen = HashSet::from([user]);
            let mut pending = vec![user];
            while let Some(symbol) = pending.pop() {
                // Absent means further than this walk went as well.
                if distances.get(symbol).is_none_or(|&at| at > depth) {
                    return true;
                }
                for &id in edges.into_target_symbol(symbol) {
                    let caller = edges.source_symbol(id);
                    if seen.insert(caller) {
                        pending.push(caller);
                    }
                }
            }
            false
        };
        // Keyed by distance first, so the bounded reason names the nearest seams.
        let mut users: BTreeMap<(usize, &str), BTreeSet<&str>> = BTreeMap::new();
        for id in 0..edges.len() as u32 {
            // Only a process or asset seam targets a file node; a route seam
            // targets the handler's own symbol.
            if edges.kind_label(id) != "WiredTo" || file_of(edges.target_symbol(id)).is_some() {
                continue;
            }
            // The walk must have come through the seam: a client may also start
            // a binary that the change is not compiled into.
            let (Some(&target), Some(&user)) = (
                distances.get(edges.target_symbol(id)),
                distances.get(edges.source_symbol(id)),
            ) else {
                continue;
            };
            if target < user && cut_above(edges.source_symbol(id)) {
                let file = edges.source_file(id);
                users
                    .entry((target, edges.target_file(id)))
                    .or_default()
                    .insert(file.rsplit_once('/').map_or(".", |(dir, _)| dir));
            }
        }
        Ok(format_seams_past_depth(depth, &users))
    }

    /// The blob id of `file` as of the indexed commit.
    fn basis_for(&self, file: &str) -> BlobIdentity {
        if let Some(stacked) = self.stacked {
            let path = Path::new(file);
            if stacked.overlay().is_file_tombstoned(path) {
                return BlobIdentity::Unknown;
            }
            // Delta-overlay spans were extracted from the worktree's file on
            // disk. When those exact bytes match the committed blob at the
            // worktree's `HEAD`, report that `Blob` identity so commits made on
            // the stacked branch after the donor base snapshot attribute
            // cleanly. Otherwise (uncommitted edits or a file missing from
            // `HEAD`), report `Worktree` so mismatched byte offsets are refused
            // by name rather than matched against stale commit lines.
            if let Some(ext) = stacked.overlay().added_extractions.get(file) {
                if let (Some(head), Some(cas_hash)) = (
                    self.head_sha.as_deref(),
                    stacked.overlay().modified_files.get(path),
                ) {
                    if let Ok(blob) = self.blobs.read(head, file) {
                        if devmap_query::blake3_hash(blob.content.as_bytes()) == *cas_hash {
                            return blob.identity;
                        }
                    }
                }
                return BlobIdentity::Worktree {
                    digest: format!("delta:{:016x}", ext.content_hash),
                };
            }
            if stacked.overlay().modified_files.contains_key(path) {
                return BlobIdentity::Unknown;
            }
        }
        // For untouched base files in a stacked lane, spans come from the base
        // generation (`base_head_sha`). If the file is unchanged between the
        // donor base and worktree `HEAD`, git returns the same blob OID; if a
        // stacked commit edited the file without syncing `delta.sqlite`, the
        // blob OIDs disagree and the join refuses it by name.
        let Some(head) = &self.base_head_sha else {
            return BlobIdentity::Unknown;
        };
        match self.blobs.identity(head, file) {
            Ok(identity) => identity,
            // A file the indexed commit does not contain has no blob, and
            // `Unknown` compares equal to nothing — so the join refuses it by
            // name instead of reading its spans against someone else's lines.
            Err(HistoryRefusal::GitRefused { .. }) => BlobIdentity::Unknown,
            // git could not answer (gone, past its deadline, over its cap):
            // that says nothing about the file, so it is a read failure and
            // never a basis that disagrees.
            Err(other) => BlobIdentity::Unreadable {
                reason: other.describe(),
            },
        }
    }
}

/// Split a node id of the form `path::symbol` into its file half.
///
/// On the **first** separator, not the last: a symbol name legitimately
/// contains `.` and a qualified method is `Type.method`, while the path half
/// is everything before the first `::`. Splitting from the right would cut a
/// nested qualified name in the wrong place.
fn file_of(node_id: &str) -> Option<&str> {
    node_id.split_once("::").map(|(file, _)| file)
}

/// Fold one distance band of an inbound walk into the nearest-distance map.
///
/// A free function, not an inlined loop, because it is the only place the
/// file-node rule is applied to the walk's *output* and it needs to be
/// testable without a store. That matters here more than usual: the same rule
/// was applied to [`CodeGraph::symbols_in`] first and missed here, and the
/// end-to-end fixture that was supposed to catch it could not — a small
/// repository's inbound walk reaches its answer along call edges and never
/// routes through a file node, so the test passed either way. It took a run
/// against DevCouncil's own index, where a symbol with no callers is reached
/// through its file, to show 68 file nodes sitting in one `impacted` list.
///
/// A file node has no span, so reporting one as an impacted *symbol* puts a
/// thing that cannot be looked at into a list of things to look at, and
/// `roll_up_files` counts it among its own file's symbols.
fn fold_band(
    nodes: &[String],
    distance: u32,
    node_confidences: &BTreeMap<String, f32>,
    fallback_confidence: f32,
    nearest: &mut HashMap<String, (String, u32, f32)>,
) {
    for node in nodes {
        let Some(file) = file_of(node) else {
            continue;
        };
        let conf = node_confidences
            .get(node)
            .copied()
            .unwrap_or(fallback_confidence);
        let conf = if conf.is_finite() {
            conf.clamp(0.0, 1.0)
        } else {
            0.0
        };
        nearest
            .entry(node.clone())
            .and_modify(|held| {
                if distance < held.1 {
                    held.1 = distance;
                    held.2 = conf;
                } else if distance == held.1 && conf > held.2 {
                    held.2 = conf;
                }
            })
            .or_insert((file.to_string(), distance, conf));
    }
}

/// Format a deterministic, bounded summary of unmatched targets for a walk.
fn format_unmatched_targets(scope: &str, unmatched: &BTreeSet<String>) -> Option<String> {
    if unmatched.is_empty() {
        return None;
    }
    const SAMPLE_CAP: usize = 3;
    let sample: Vec<&str> = unmatched
        .iter()
        .take(SAMPLE_CAP)
        .map(String::as_str)
        .collect();
    let label = if unmatched.len() == 1 {
        "unmatched target"
    } else {
        "unmatched targets"
    };
    let overflow = unmatched.len().saturating_sub(SAMPLE_CAP);
    if overflow > 0 {
        Some(format!(
            "{label} in {scope}: {} (+{overflow} more)",
            sample.join(", ")
        ))
    } else {
        Some(format!("{label} in {scope}: {}", sample.join(", ")))
    }
}

/// Format the seams [`StoreGraph::seams_past_depth`] found, bounded and in a
/// fixed order.
fn format_seams_past_depth(
    depth: usize,
    users: &BTreeMap<(usize, &str), BTreeSet<&str>>,
) -> Option<String> {
    const SAMPLE_CAP: usize = 3;
    fn sample<T: AsRef<str>>(items: impl ExactSizeIterator<Item = T>) -> String {
        let overflow = items.len().saturating_sub(SAMPLE_CAP);
        let shown: Vec<String> = items
            .take(SAMPLE_CAP)
            .map(|item| item.as_ref().to_string())
            .collect();
        if overflow > 0 {
            format!("{} (+{overflow} more)", shown.join(", "))
        } else {
            shown.join(", ")
        }
    }
    if users.is_empty() {
        return None;
    }
    let seams = sample(
        users
            .iter()
            .map(|((_, target), dirs)| format!("{target} (used by {})", sample(dirs.iter()))),
    );
    Some(format!(
        "tests past depth {depth} may run or embed what this change is built into: {seams}"
    ))
}

impl CodeGraph for StoreGraph<'_> {
    fn blob_reader(&self) -> Option<&BlobReader> {
        Some(&self.blobs)
    }

    fn symbols_in(&self, file: &str) -> (Vec<GraphSymbol>, BlobIdentity) {
        match self.file_symbols(file) {
            Ok(symbols) => (symbols, self.basis_for(file)),
            // Not "this file declares nothing": the read did not happen, and a
            // basis that says so is refused by name.
            Err(reason) => (Vec::new(), BlobIdentity::Unreadable { reason }),
        }
    }

    fn cone(&self, symbol: &str, depth: u32) -> (Vec<ConeEntry>, WalkCompleteness) {
        // **Forward**, not inbound. This walked `impact_layered` first, which
        // is the wrong direction and produced a cone holding nothing but the
        // seed: impact answers "what breaks if I change this", and the
        // question here is the opposite one — "what could have broken this".
        //
        // A symptom is caused by the symptom's own body or by something it
        // calls, transitively. Its *callers* cannot have caused it; they are
        // downstream of the failure, not upstream of it. So the cone is the
        // transitive callee closure, which `trace` walks.
        let engine = StoreQueryEngine::new(self.store).with_stacked(self.stacked);
        let request = Request {
            query: symbol.to_string(),
            token_budget: CONE_BUDGET,
            min_confidence: 0.0,
            max_depth: depth as usize,
        };
        let traced = match engine.trace(request) {
            Ok(traced) => traced,
            Err(err) => {
                return (
                    Vec::new(),
                    WalkCompleteness::incomplete(format!("cone trace query failed: {err}")),
                );
            }
        };

        let mut collector = WalkReasonCollector::default();
        if let ResolutionAvailability::Unavailable { reason } = &traced.resolution {
            collector.push_reason(reason);
        }
        if let Some(reason) = &traced.walk_incomplete {
            collector.push_reason(reason);
        }
        if traced.truncated {
            collector.push_reason(format!(
                "cone edge list truncated by token budget ({} of {} edges shown)",
                traced.shown, traced.total
            ));
        }

        // `trace` hands back an edge set, not bands, so the distances are
        // assigned here by breadth-first search from the seed. BFS rather than
        // any cheaper pass because the first time a symbol is reached is its
        // shortest route, and the ranking reads that distance directly.
        let mut adjacency: HashMap<&str, Vec<(&str, f32)>> = HashMap::new();
        for edge in &traced.items {
            adjacency
                .entry(edge.source_symbol.as_str())
                .or_default()
                .push((edge.target_symbol.as_str(), edge.confidence.0));
        }

        let mut entries = Vec::new();
        let mut seen: HashMap<&str, u32> = HashMap::new();
        let mut queue: std::collections::VecDeque<(&str, u32, f32)> =
            std::collections::VecDeque::new();
        seen.insert(symbol, 0);
        queue.push_back((symbol, 0, 1.0));
        while let Some((node, distance, conf)) = queue.pop_front() {
            if let Some(file) = file_of(node) {
                entries.push(ConeEntry {
                    qualified_name: node.to_string(),
                    file_path: file.to_string(),
                    distance,
                    confidence: conf,
                });
            }
            // A node id with no `::` names a file rather than a symbol in one.
            // It has no span to blame, so it is not a cone entry — but it is
            // still walked through, because an edge may route onward from it.
            if distance >= depth {
                continue;
            }
            for (next, edge_conf) in adjacency.get(node).into_iter().flatten() {
                if seen.contains_key(*next) {
                    continue;
                }
                seen.insert(next, distance + 1);
                queue.push_back((next, distance + 1, conf.min(*edge_conf)));
            }
        }

        (entries, collector.finish())
    }

    fn impacted(&self, seeds: &[String], depth: u32) -> (Vec<ConeEntry>, WalkCompleteness) {
        // **Inbound**, the opposite of `cone` above. A change breaks what
        // calls it; what it calls is unaffected by it. `blast_walk_unsampled_many`
        // runs the same inbound walk as `impact_layered_many` and returns every
        // distance band without `BLAST_LAYER_NODE_SAMPLE` slicing or token-budget
        // trimming, so no caller past #50 per band is silently dropped.
        if seeds.is_empty() {
            return (Vec::new(), WalkCompleteness::Complete);
        }
        let engine = StoreQueryEngine::new(self.store).with_stacked(self.stacked);
        let mut nearest: HashMap<String, (String, u32, f32)> = HashMap::new();
        let mut collector = WalkReasonCollector::default();
        let mut caveat_collector = WalkReasonCollector::default();
        let mut caveats: Vec<WalkCaveat> = Vec::new();
        let mut seen_caveat_messages: BTreeSet<String> = BTreeSet::new();
        let mut unknown_unmatched: BTreeSet<String> = BTreeSet::new();
        let mut known_zero_inbound: BTreeSet<String> = BTreeSet::new();
        let all_seeds_known = seeds.iter().all(|s| self.is_known_call_indexed_symbol(s));

        // One multi-seed walk over all seeds, banding each symbol by its
        // shortest distance from any seed without presentation sampling.
        match engine.blast_walk_unsampled_many(seeds, 0.0, depth as usize) {
            Err(err) => {
                collector.push_reason(format!("inbound impact query failed: {err}"));
            }
            Ok(walk) => {
                if let ResolutionAvailability::Unavailable { reason } = &walk.resolution {
                    if !(all_seeds_known && is_no_target_matched_reason(reason)) {
                        collector.push_reason(reason);
                    }
                }
                collect_honesty_caveats(
                    &walk.honesty,
                    &mut collector,
                    &mut caveat_collector,
                    &mut caveats,
                    &mut seen_caveat_messages,
                );
                // Separate genuinely unknown, not-indexed, or call-blind
                // targets (which remain hard incompleteness) from cleanly
                // call-indexed symbols that simply have zero inbound edges.
                for target in &walk.unmatched_targets {
                    if self.is_known_call_indexed_symbol(target) {
                        known_zero_inbound.insert(target.clone());
                    } else {
                        unknown_unmatched.insert(target.clone());
                    }
                }
                for band in &walk.bands {
                    let nodes: Vec<String> = band
                        .members
                        .iter()
                        .map(|(symbol, _)| symbol.clone())
                        .collect();
                    fold_band(
                        &nodes,
                        band.depth as u32,
                        &band.node_confidences,
                        band.lowest_confidence.unwrap_or(1.0),
                        &mut nearest,
                    );
                }
            }
        }
        if let Some(note) = format_unmatched_targets("inbound walk", &unknown_unmatched) {
            collector.push_reason(note);
        }
        if let Some(note) = format_non_call_indexed_files(&self.non_call_indexed_seed_files(seeds))
        {
            collector.push_reason(note);
        }
        if !known_zero_inbound.is_empty() {
            let msg = format!(
                "{} seeded symbol(s) have no inbound callers in the call graph",
                known_zero_inbound.len()
            );
            caveat_collector.push_reason(&msg);
            if seen_caveat_messages.insert(msg.clone()) {
                caveats.push(WalkCaveat {
                    kind: "seed_without_inbound_edges".to_string(),
                    message: msg,
                    seed_count: Some(known_zero_inbound.len()),
                });
            }
        }

        let mut entries: Vec<ConeEntry> = nearest
            .into_iter()
            .map(
                |(qualified_name, (file_path, distance, confidence))| ConeEntry {
                    qualified_name,
                    file_path,
                    distance,
                    confidence,
                },
            )
            .collect();
        // A total order, so two runs over one index produce one report.
        entries.sort_by(|a, b| {
            a.distance
                .cmp(&b.distance)
                .then(a.file_path.cmp(&b.file_path))
                .then(a.qualified_name.cmp(&b.qualified_name))
        });
        let completeness = finalize_walk_completeness(collector, caveat_collector, caveats);
        (entries, completeness)
    }

    fn affected_tests(
        &self,
        seeds: &[String],
        depth: u32,
    ) -> (Vec<AffectedTestFile>, WalkCompleteness) {
        if seeds.is_empty() {
            return (Vec::new(), WalkCompleteness::Complete);
        }
        // `affected_tests` refuses more than `MAX_NEIGHBOR_TARGETS` targets
        // outright rather than trimming, so a change touching more symbols
        // than that is asked in chunks and the answers unioned. Chunking
        // keeps the answer complete: each chunk is a full walk from its own
        // seeds, and a test's distance is the shortest any chunk reported.
        // Trimming to the cap instead would drop tests reachable only from the
        // seeds that did not fit, with nothing in the report to say so.
        let engine = StoreQueryEngine::new(self.store).with_stacked(self.stacked);
        let mut nearest: HashMap<String, u32> = HashMap::new();
        let mut collector = WalkReasonCollector::default();
        let mut caveat_collector = WalkReasonCollector::default();
        let mut caveats: Vec<WalkCaveat> = Vec::new();
        let mut seen_caveat_messages: BTreeSet<String> = BTreeSet::new();
        let mut unknown_unmatched: BTreeSet<String> = BTreeSet::new();
        let mut known_zero_inbound: BTreeSet<String> = BTreeSet::new();

        let mut stopped_at_depth = false;

        let preloaded_test_symbols = match engine.latest_test_entry_symbols() {
            Ok(symbols) => Some(symbols),
            Err(err) => {
                collector.push_reason(format!("test entry symbol lookup failed: {err}"));
                None
            }
        };

        for chunk in seeds.chunks(devmap_query::MAX_NEIGHBOR_TARGETS) {
            let chunk_all_known = chunk.iter().all(|s| self.is_known_call_indexed_symbol(s));
            let report = match preloaded_test_symbols.as_ref() {
                Some(symbols) => engine.affected_tests_with_symbols(
                    chunk,
                    TESTS_BUDGET,
                    0.0,
                    depth as usize,
                    symbols,
                ),
                None => engine.affected_tests(chunk, TESTS_BUDGET, 0.0, depth as usize),
            };
            let report = match report {
                Ok(report) => report,
                Err(err) => {
                    collector.push_reason(format!("affected-tests query failed: {err}"));
                    continue;
                }
            };
            if let ResolutionAvailability::Unavailable { reason } = &report.tests.resolution {
                if !(chunk_all_known && is_no_target_matched_reason(reason)) {
                    collector.push_reason(reason);
                }
            }
            if let ResolutionAvailability::Unavailable { reason } =
                &report.blast_radius.layers.resolution
            {
                if !(chunk_all_known && is_no_target_matched_reason(reason)) {
                    collector.push_reason(reason);
                }
            }
            collect_honesty_caveats(
                &report.tests.honesty,
                &mut collector,
                &mut caveat_collector,
                &mut caveats,
                &mut seen_caveat_messages,
            );
            collect_honesty_caveats(
                &report.blast_radius.layers.honesty,
                &mut collector,
                &mut caveat_collector,
                &mut caveats,
                &mut seen_caveat_messages,
            );
            for target in &report.blast_radius.unmatched_targets {
                if self.is_known_call_indexed_symbol(target) {
                    known_zero_inbound.insert(target.clone());
                } else {
                    unknown_unmatched.insert(target.clone());
                }
            }
            if report.tests.truncated {
                collector.push_reason("affected-tests list truncated by token budget");
            }
            // `blast_radius.layers.truncated` is not a reason here: the test list
            // comes from the whole walk, and only the layers' display was trimmed.
            stopped_at_depth |= [&report.tests.honesty, &report.blast_radius.layers.honesty]
                .into_iter()
                .flat_map(|honesty| &honesty.caveats)
                .any(|caveat| matches!(caveat, HonestyCaveat::DepthStop { .. }));
            for test in &report.tests.items {
                let distance = test.depth as u32;
                nearest
                    .entry(test.path.clone())
                    .and_modify(|held| *held = (*held).min(distance))
                    .or_insert(distance);
            }
        }
        if stopped_at_depth {
            match self.seams_past_depth(&engine, seeds, depth) {
                Ok(note) => note.into_iter().for_each(|n| collector.push_reason(n)),
                Err(err) => {
                    collector.push_reason(format!("process and asset seam lookup failed: {err}"))
                }
            }
        }
        if let Some(note) = format_unmatched_targets("affected-tests walk", &unknown_unmatched) {
            collector.push_reason(note);
        }
        if let Some(note) = format_non_call_indexed_files(&self.non_call_indexed_seed_files(seeds))
        {
            collector.push_reason(note);
        }
        if !known_zero_inbound.is_empty() {
            let msg = format!(
                "{} seeded symbol(s) have no inbound callers in the affected-tests walk",
                known_zero_inbound.len()
            );
            caveat_collector.push_reason(&msg);
            if seen_caveat_messages.insert(msg.clone()) {
                caveats.push(WalkCaveat {
                    kind: "seed_without_inbound_edges".to_string(),
                    message: msg,
                    seed_count: Some(known_zero_inbound.len()),
                });
            }
        }

        let mut tests: Vec<AffectedTestFile> = nearest
            .into_iter()
            .map(|(path, distance)| AffectedTestFile { path, distance })
            .collect();
        tests.sort_by(|a, b| a.distance.cmp(&b.distance).then(a.path.cmp(&b.path)));
        let completeness = finalize_walk_completeness(collector, caveat_collector, caveats);
        (tests, completeness)
    }

    fn resolve_symptom(&self, symptom: &str) -> Vec<String> {
        // An exact node id wins outright: a caller who pasted one from another
        // devmap answer means that symbol and not everything sharing its name.
        // A bare path is checked too — naming a whole file is a legitimate
        // question, and the file node is the only node that answers it.
        if self.is_known_symbol(symptom) {
            return vec![symptom.to_string()];
        }
        // Otherwise match by name against the symbol table directly rather
        // than through `search`: the table already holds every exact
        // `qualified_name` (including type-owned methods such as
        // `file::Thing.method`), so reading it avoids an extra search query.
        let everything;
        let table = match &self.symbols {
            SymbolSource::Read(table) => table,
            SymbolSource::Pinned { generation, .. } => {
                match self.store.all_symbols_in_generation(*generation) {
                    Ok(Some(symbols)) => {
                        everything = FileTable::of(symbols);
                        &everything
                    }
                    // The table could not be read, which is not "no symbol has
                    // this name". Handed on as given, the name is a seed the
                    // walk reports as unmatched, and the answer as incomplete.
                    Ok(None) | Err(_) => return vec![symptom.to_string()],
                }
            }
        };
        let mut matches: Vec<String> = table
            .by_file
            .values()
            .flatten()
            .filter(|symbol| {
                let Some((_, name)) = symbol.qualified_name.split_once("::") else {
                    return false;
                };
                // Either the whole symbol half (`Thing.method`) or its last
                // dotted segment (`method`), so both spellings a caller might
                // reach for resolve.
                name == symptom || name.rsplit('.').next() == Some(symptom)
            })
            .map(|symbol| symbol.qualified_name.clone())
            .collect();
        // A total order, so two runs over one index seed the cone identically.
        matches.sort();
        matches.dedup();
        matches
    }
}

/// Classify typed [`HonestyCaveat`] items into hard walk incompleteness
/// reasons versus structured non-fatal [`WalkCaveat`] entries, preserving
/// fail-closed completeness semantics for depth stops, walk caps, call-blind
/// inputs, parse/coverage gaps, and non-incidental attribution gaps.
fn collect_honesty_caveats(
    honesty: &HonestySummary,
    hard_collector: &mut WalkReasonCollector,
    caveat_collector: &mut WalkReasonCollector,
    caveats: &mut Vec<WalkCaveat>,
    seen_caveat_messages: &mut BTreeSet<String>,
) {
    for caveat in &honesty.caveats {
        match caveat {
            HonestyCaveat::Note { .. } => {
                // Non-warning operational notes are not coverage gaps.
            }
            HonestyCaveat::DepthStop { message, .. }
            | HonestyCaveat::WalkCap { message, .. }
            | HonestyCaveat::CallBlind { message, .. } => {
                hard_collector.push_reason(message);
            }
            HonestyCaveat::CoverageGap {
                category, message, ..
            } => match category {
                HonestyCategory::UnresolvedAttribution => {
                    for raw_clause in message.split(';') {
                        let clause = raw_clause.trim();
                        if clause.is_empty() {
                            continue;
                        }
                        if clause.contains("unresolved_namesakes.names_not_checked")
                            || clause.starts_with("the unresolved ledger was checked for ")
                        {
                            caveat_collector.push_reason(clause);
                            if seen_caveat_messages.insert(clause.to_string()) {
                                caveats.push(WalkCaveat {
                                    kind: "namesake_check_capped".to_string(),
                                    message: clause.to_string(),
                                    seed_count: None,
                                });
                            }
                        } else if clause.contains("unresolved call site(s) name ")
                            || clause.contains("call site(s) the resolver could not bind name ")
                            || clause.contains("listed in `unresolved_namesakes`")
                        {
                            caveat_collector.push_reason(clause);
                            if seen_caveat_messages.insert(clause.to_string()) {
                                caveats.push(WalkCaveat {
                                    kind: "unresolved_namesakes".to_string(),
                                    message: clause.to_string(),
                                    seed_count: None,
                                });
                            }
                        } else {
                            hard_collector.push_reason(clause);
                        }
                    }
                }
                _ => {
                    hard_collector.push_reason(message);
                }
            },
        }
    }
}

fn is_no_target_matched_reason(reason: &str) -> bool {
    reason.to_ascii_lowercase().contains("no target matched")
}

fn format_non_call_indexed_files(files: &BTreeSet<String>) -> Option<String> {
    if files.is_empty() {
        return None;
    }
    const SAMPLE_CAP: usize = 3;
    let sample: Vec<&str> = files.iter().take(SAMPLE_CAP).map(String::as_str).collect();
    let overflow = files.len().saturating_sub(SAMPLE_CAP);
    if overflow > 0 {
        Some(format!(
            "seeded file(s) lack clean call extraction (call-blind or non-clean parse): {} (+{overflow} more)",
            sample.join(", ")
        ))
    } else {
        Some(format!(
            "seeded file(s) lack clean call extraction (call-blind or non-clean parse): {}",
            sample.join(", ")
        ))
    }
}

fn finalize_walk_completeness(
    hard_collector: WalkReasonCollector,
    caveat_collector: WalkReasonCollector,
    caveats: Vec<WalkCaveat>,
) -> WalkCompleteness {
    let hard = hard_collector.finish();
    if hard.is_incomplete() {
        return hard;
    }
    if caveats.is_empty() {
        WalkCompleteness::Complete
    } else {
        WalkCompleteness::complete_with_caveats(caveat_collector.finish().into_reason(), caveats)
    }
}
#[cfg(test)]
mod tests {
    use super::{file_of, fold_band};
    use std::collections::HashMap;

    fn band(nodes: &[&str], distance: u32) -> HashMap<String, (String, u32, f32)> {
        let mut nearest = HashMap::new();
        let owned: Vec<String> = nodes.iter().map(|n| n.to_string()).collect();
        fold_band(
            &owned,
            distance,
            &std::collections::BTreeMap::new(),
            1.0,
            &mut nearest,
        );
        nearest
    }

    /// The defect an end-to-end fixture could not reach. A walk's own results
    /// include the file nodes it routed through, and each of those has no span
    /// to look at — so none of them is an impacted symbol.
    #[test]
    fn a_file_node_in_a_band_is_not_an_impacted_symbol() {
        let folded = band(
            &[
                "src/lib.rs::caller",
                "src/lib.rs",
                "src/other.rs",
                "src/other.rs::thing",
            ],
            1,
        );
        let mut kept: Vec<&String> = folded.keys().collect();
        kept.sort();
        assert_eq!(
            kept,
            vec!["src/lib.rs::caller", "src/other.rs::thing"],
            "only nodes naming a symbol survive; a bare path has no span and \
             would be counted among its own file's symbols"
        );
    }

    #[test]
    fn a_symbol_reached_twice_keeps_its_shortest_distance() {
        let mut nearest = HashMap::new();
        let confs = std::collections::BTreeMap::new();
        fold_band(&["a.rs::x".to_string()], 3, &confs, 1.0, &mut nearest);
        fold_band(&["a.rs::x".to_string()], 1, &confs, 1.0, &mut nearest);
        assert_eq!(nearest["a.rs::x"].1, 1);
        // And a later, longer route must not push it back out.
        fold_band(&["a.rs::x".to_string()], 5, &confs, 1.0, &mut nearest);
        assert_eq!(nearest["a.rs::x"].1, 1);
    }

    #[test]
    fn a_folded_symbol_carries_the_file_its_id_names() {
        let folded = band(&["src/deep/mod.rs::Thing.method"], 2);
        assert_eq!(folded["src/deep/mod.rs::Thing.method"].0, "src/deep/mod.rs");
    }

    #[test]
    fn a_node_id_splits_on_its_first_separator() {
        assert_eq!(
            file_of("src/lib.rs::Thing.method"),
            Some("src/lib.rs"),
            "the symbol half may itself be qualified; the path is what precedes \
             the first separator"
        );
    }

    #[test]
    fn a_bare_file_node_has_no_symbol_half() {
        assert_eq!(file_of("src/lib.rs"), None);
    }

    #[test]
    fn a_path_containing_a_colon_still_splits_at_the_separator() {
        assert_eq!(file_of("src/od:d/name.rs::f"), Some("src/od:d/name.rs"));
    }

    fn call_edge(
        source: &str,
        target: &str,
        confidence: f32,
    ) -> devmap_resolve::model::ResolvedEdge {
        let source_file = source.split_once("::").map_or(source, |(f, _)| f);
        let target_file = target.split_once("::").map_or(target, |(f, _)| f);
        devmap_resolve::model::ResolvedEdge {
            source_file: source_file.to_string(),
            source_symbol: source.to_string(),
            target_file: target_file.to_string(),
            target_symbol: target.to_string(),
            edge_kind: devmap_extract::model::EdgeKind::Calls,
            confidence: devmap_extract::model::Confidence(confidence),
            evidence: None,
            access_mode: None,
            resolution: None,
            details: None,
        }
    }

    /// A store holding only `edges`.
    fn store_of(edges: Vec<devmap_resolve::model::ResolvedEdge>) -> devmap_store::Store {
        let resolution = devmap_resolve::ResolutionResult {
            edges,
            receiver_types: std::collections::BTreeMap::new(),
            reexport_chains: std::collections::BTreeMap::new(),
            unresolved: Vec::new(),
        };
        let analysis = devmap_analyze::analyze(&[], &resolution);
        let store = devmap_store::Store::open_in_memory().unwrap();
        store.save_generation(&[], &resolution, &analysis).unwrap();
        store
    }

    /// The layers are a display of the walk and the test list is not derived
    /// from them, so trimming the display leaves the test list whole.
    #[test]
    fn trimmed_blast_layers_do_not_make_the_test_list_incomplete() {
        // One caller per band with a long path, so the bands outgrow the layer
        // half of the budget while one test is all there is to list.
        let caller = |i: usize| format!("src/{}/c{i}.rs::caller", "d".repeat(20_000));
        let mut edges = vec![
            call_edge("tests/seed_test.rs::seed_test", "src/lib.rs::seed", 1.0),
            call_edge(&caller(0), "src/lib.rs::seed", 1.0),
        ];
        edges.extend((1..10).map(|i| call_edge(&caller(i), &caller(i - 1), 1.0)));
        let store = store_of(edges);
        let seeds = vec!["src/lib.rs::seed".to_string()];

        let report = devmap_query::StoreQueryEngine::new(&store)
            .affected_tests(&seeds, super::TESTS_BUDGET, 0.0, 16)
            .unwrap();
        assert!(
            report.blast_radius.layers.truncated && !report.tests.truncated,
            "premise: only the layers are over budget"
        );

        let graph = super::StoreGraph::new(&store, std::path::Path::new(".")).unwrap();
        let (tests, completeness) = dc_regress::CodeGraph::affected_tests(&graph, &seeds, 16);
        assert_eq!(tests.len(), 1, "{tests:?}");
        assert_eq!(completeness, dc_regress::WalkCompleteness::Complete);
    }

    /// A test that runs a binary from another language is further from a
    /// library change than the default depth. The list stays incomplete, and
    /// its reason says which binary and which package to look in.
    #[test]
    fn a_test_list_cut_before_a_binary_names_the_code_that_runs_it() {
        let kind = |source: &str, target: &str, edge_kind| {
            let mut edge = call_edge(source, target, 1.0);
            edge.edge_kind = edge_kind;
            edge
        };
        use devmap_extract::model::EdgeKind::{Contains, WiredTo};
        let mut edges = vec![
            call_edge("rust/tool/src/run.rs::run", "rust/core/src/lib.rs::f", 1.0),
            call_edge(
                "rust/tool/src/main.rs::main",
                "rust/tool/src/run.rs::run",
                1.0,
            ),
            kind(
                "rust/tool/src/main.rs",
                "rust/tool/src/main.rs::main",
                Contains,
            ),
            kind(
                "go/tool/client.go::Client.invoke",
                "rust/tool/src/main.rs",
                WiredTo,
            ),
            call_edge(
                "go/app/app_test.go::TestApp",
                "go/tool/client.go::Client.invoke",
                1.0,
            ),
        ];
        // The client also starts a binary the change is not compiled into.
        edges.push(kind(
            "go/tool/client.go::Client.invoke",
            "rust/apart/src/main.rs",
            WiredTo,
        ));
        // An unrelated library whose callers also run past the depth.
        for i in 0..6 {
            edges.push(call_edge(
                &format!("rust/other/src/m{}.rs::g", i + 1),
                &format!("rust/other/src/m{i}.rs::g"),
                1.0,
            ));
        }
        let store = store_of(edges);
        let graph = super::StoreGraph::new(&store, std::path::Path::new(".")).unwrap();
        let ask = |seed: &str, depth| {
            let (tests, completeness) =
                dc_regress::CodeGraph::affected_tests(&graph, &[seed.to_string()], depth);
            let paths: Vec<String> = tests.into_iter().map(|t| t.path).collect();
            let reason = completeness.reason().unwrap_or_default().to_string();
            (paths, completeness.is_incomplete(), reason)
        };

        let (tests, incomplete, reason) = ask("rust/core/src/lib.rs::f", 3);
        assert!(tests.is_empty(), "{tests:?}");
        assert!(incomplete);
        assert!(
            reason.contains("rust/tool/src/main.rs (used by go/tool)"),
            "{reason}"
        );
        assert!(!reason.contains("rust/apart"), "{reason}");

        // Deep enough to list the test, there is nothing left to name.
        let (tests, _, reason) = ask("rust/core/src/lib.rs::f", 6);
        assert_eq!(tests, ["go/app/app_test.go"]);
        assert!(!reason.contains("run or embed"), "{reason}");

        let (_, incomplete, reason) = ask("rust/other/src/m0.rs::g", 3);
        assert!(incomplete);
        assert!(!reason.contains("run or embed"), "{reason}");
    }

    /// A change in the binary's own root file reaches the client early, while a
    /// test two wrappers above that client is still past the depth.
    #[test]
    fn a_client_inside_the_depth_is_named_when_tests_above_it_are_cut() {
        let mut edges = vec![
            call_edge("rust/tool/src/main.rs", "rust/tool/src/main.rs::run", 1.0),
            call_edge(
                "go/tool/client.go::Client.invoke",
                "rust/tool/src/main.rs",
                1.0,
            ),
            call_edge(
                "go/tool/client.go::Client.Build",
                "go/tool/client.go::Client.invoke",
                1.0,
            ),
            call_edge(
                "go/app/app.go::build",
                "go/tool/client.go::Client.Build",
                1.0,
            ),
            call_edge("go/app/app_test.go::TestApp", "go/app/app.go::build", 1.0),
            // A second binary, whose client has nothing above it but one test.
            call_edge("rust/near/src/main.rs", "rust/near/src/main.rs::run", 1.0),
            call_edge(
                "go/near/client.go::Near.invoke",
                "rust/near/src/main.rs",
                1.0,
            ),
            call_edge(
                "go/near/near_test.go::TestNear",
                "go/near/client.go::Near.invoke",
                1.0,
            ),
        ];
        edges[0].edge_kind = devmap_extract::model::EdgeKind::Contains;
        edges[1].edge_kind = devmap_extract::model::EdgeKind::WiredTo;
        edges[5].edge_kind = devmap_extract::model::EdgeKind::Contains;
        edges[6].edge_kind = devmap_extract::model::EdgeKind::WiredTo;
        let store = store_of(edges);
        let graph = super::StoreGraph::new(&store, std::path::Path::new(".")).unwrap();
        // Both files change, so the first binary's cut walk is no reason to name
        // the second, whose tests are all listed.
        let seeds = [
            "rust/tool/src/main.rs::run".to_string(),
            "rust/near/src/main.rs::run".to_string(),
        ];
        for depth in [3, 4] {
            let (tests, completeness) =
                dc_regress::CodeGraph::affected_tests(&graph, &seeds, depth);
            let paths: Vec<String> = tests.into_iter().map(|t| t.path).collect();
            assert_eq!(paths, ["go/near/near_test.go"], "depth {depth}");
            let reason = completeness.reason().unwrap_or_default();
            assert!(
                reason.contains("rust/tool/src/main.rs (used by go/tool)"),
                "depth {depth}: {reason}"
            );
            assert!(!reason.contains("rust/near"), "depth {depth}: {reason}");
        }

        let (tests, completeness) = dc_regress::CodeGraph::affected_tests(&graph, &seeds, 5);
        assert_eq!(tests.len(), 2, "{tests:?}");
        assert_eq!(completeness, dc_regress::WalkCompleteness::Complete);
    }

    /// A graph over a plain store reads the files it is asked about, and each
    /// holds what a read of the whole generation puts in it.
    #[test]
    fn a_files_symbols_are_read_when_it_is_asked_for_and_are_all_of_them() {
        use dc_regress::CodeGraph;
        let extractions = vec![
            devmap_extract::extract_file(
                "src/a.py",
                "def one():\n    return two()\n\nclass Box:\n    def two(self):\n        return 1\n",
            ),
            devmap_extract::extract_file("src/b.py", "def three():\n    return 3\n"),
        ];
        let save = |store: &devmap_store::Store, files: &[devmap_extract::Extraction]| {
            let mut resolver = devmap_resolve::Resolver::new();
            resolver.index_extractions(files);
            let resolution = resolver.resolve_all(files).unwrap();
            let analysis = devmap_analyze::analyze(files, &resolution);
            store
                .save_generation(files, &resolution, &analysis)
                .unwrap()
        };
        let store = devmap_store::Store::open_in_memory().unwrap();
        save(&store, &extractions);
        let whole = super::FileTable::of(store.all_symbols().unwrap());

        let graph = super::StoreGraph::new(&store, std::path::Path::new(".")).unwrap();
        let read = || match &graph.symbols {
            super::SymbolSource::Pinned { files, .. } => {
                let mut names: Vec<String> = files.lock().unwrap().keys().cloned().collect();
                names.sort();
                names
            }
            super::SymbolSource::Read(_) => panic!("a plain store is read a file at a time"),
        };
        assert!(read().is_empty());
        assert_eq!(graph.symbols_in("src/a.py").0, whole.by_file["src/a.py"]);
        assert_eq!(graph.symbols_in("src/a.py").0.len(), 3);
        assert_eq!(read(), ["src/a.py"]);
        assert!(graph.is_known_symbol("src/b.py"));
        assert!(graph.is_known_symbol("src/b.py::three"));
        assert!(!graph.is_known_symbol("src/b.py::four"));
        assert!(graph.symbols_in("src/absent.py").0.is_empty());

        // The generation goes away under a graph: a file read before still
        // answers, one that was not says why instead of "declares nothing".
        let graph = super::StoreGraph::new(&store, std::path::Path::new(".")).unwrap();
        graph.symbols_in("src/a.py");
        save(&store, &extractions[..1]);
        save(&store, &extractions[..1]);
        store.prune_generations_except_latest(1).unwrap();
        assert_eq!(graph.symbols_in("src/a.py").0.len(), 3);
        let (symbols, basis) = graph.symbols_in("src/b.py");
        assert!(symbols.is_empty());
        assert!(
            matches!(&basis, dc_regress::BlobIdentity::Unreadable { reason } if reason.contains("was pruned")),
            "{basis:?}"
        );
    }

    /// Regression test: `StoreGraph::impacted` must consume unsampled blast bands
    /// so every caller past `BLAST_LAYER_NODE_SAMPLE = 50` (including paths
    /// starting with `src/` and `zapcore/`) is returned with
    /// `WalkCompleteness::Complete`.
    #[test]
    fn impacted_returns_all_callers_past_50_per_band_with_complete_walk() {
        let seed = "core/hub.rs::hub";
        let mut edges = Vec::new();
        let mut expected_callers = Vec::new();

        for i in 0..45 {
            let caller = format!("aaa/caller_{i:02}.rs::call_{i:02}");
            edges.push(call_edge(&caller, seed, 0.95));
            expected_callers.push(caller);
        }
        for i in 0..10 {
            let caller = format!("src/caller_{i:02}.rs::call_{i:02}");
            edges.push(call_edge(&caller, seed, 0.95));
            expected_callers.push(caller);
        }
        for i in 0..5 {
            let caller = format!("zapcore/caller_{i:02}.rs::call_{i:02}");
            edges.push(call_edge(&caller, seed, 0.95));
            expected_callers.push(caller);
        }

        let resolution = devmap_resolve::ResolutionResult {
            edges,
            receiver_types: std::collections::BTreeMap::new(),
            reexport_chains: std::collections::BTreeMap::new(),
            unresolved: Vec::new(),
        };
        let analysis = devmap_analyze::analyze(&[], &resolution);
        let store = devmap_store::Store::open_in_memory().unwrap();
        store.save_generation(&[], &resolution, &analysis).unwrap();

        let graph = super::StoreGraph::new(&store, std::path::Path::new(".")).unwrap();
        let seeds = vec![seed.to_string()];
        let (impacted, completeness) = dc_regress::CodeGraph::impacted(&graph, &seeds, 3);

        assert_eq!(
            completeness,
            dc_regress::WalkCompleteness::Complete,
            "60 callers within TRAVERSAL_MAX_NODES and max_depth must not be incomplete: {completeness:?}"
        );
        assert_eq!(
            impacted.len(),
            60,
            "all 60 depth-1 callers must be returned without 50-symbol sample loss"
        );
        let returned_names: Vec<String> = impacted
            .iter()
            .map(|entry| entry.qualified_name.clone())
            .collect();
        expected_callers.sort();
        assert_eq!(returned_names, expected_callers);
        assert!(
            returned_names.iter().any(|n| n.starts_with("src/")),
            "src/ callers past #50 must be present"
        );
        assert!(
            returned_names.iter().any(|n| n.starts_with("zapcore/")),
            "zapcore/ callers past #50 must be present"
        );

        // Repeated runs over the same generation produce identical ordering.
        let (impacted_again, completeness_again) =
            dc_regress::CodeGraph::impacted(&graph, &seeds, 3);
        assert_eq!(completeness_again, dc_regress::WalkCompleteness::Complete);
        assert_eq!(
            impacted_again
                .iter()
                .map(|e| (&e.qualified_name, e.distance))
                .collect::<Vec<_>>(),
            impacted
                .iter()
                .map(|e| (&e.qualified_name, e.distance))
                .collect::<Vec<_>>()
        );
    }

    /// Regression test: `StoreGraph::impacted` must stay fail-closed and report
    /// `WalkCompleteness::Incomplete` when a target is unmatched, when the walk
    /// stops at `max_depth`, or when it hits `TRAVERSAL_MAX_NODES`.
    #[test]
    fn impacted_reports_incomplete_on_unmatched_max_depth_and_node_cap() {
        // 1. Unmatched target and max_depth cap on a 3-hop chain.
        let chain_resolution = devmap_resolve::ResolutionResult {
            edges: vec![
                call_edge("a.rs::hop1", "core/hub.rs::hub", 1.0),
                call_edge("b.rs::hop2", "a.rs::hop1", 1.0),
                call_edge("c.rs::hop3", "b.rs::hop2", 1.0),
            ],
            receiver_types: std::collections::BTreeMap::new(),
            reexport_chains: std::collections::BTreeMap::new(),
            unresolved: Vec::new(),
        };
        let chain_analysis = devmap_analyze::analyze(&[], &chain_resolution);
        let chain_store = devmap_store::Store::open_in_memory().unwrap();
        chain_store
            .save_generation(&[], &chain_resolution, &chain_analysis)
            .unwrap();
        let chain_graph = super::StoreGraph::new(&chain_store, std::path::Path::new(".")).unwrap();

        let (_, unmatched_status) = dc_regress::CodeGraph::impacted(
            &chain_graph,
            &[
                "core/hub.rs::hub".to_string(),
                "core/hub.rs::missing_symbol".to_string(),
            ],
            3,
        );
        assert!(
            matches!(
                unmatched_status,
                dc_regress::WalkCompleteness::Incomplete { .. }
            ),
            "unmatched target must report Incomplete: {unmatched_status:?}"
        );

        let (depth_limited, depth_status) =
            dc_regress::CodeGraph::impacted(&chain_graph, &["core/hub.rs::hub".to_string()], 1);
        assert_eq!(depth_limited.len(), 1);
        assert!(
            matches!(
                depth_status,
                dc_regress::WalkCompleteness::Incomplete { ref reason }
                    if reason.as_deref().is_some_and(|r| r.contains("depth 1"))
            ),
            "depth-capped walk must report Incomplete with depth reason: {depth_status:?}"
        );

        // 2. TRAVERSAL_MAX_NODES (5,000) cap.
        let mut wide_edges = Vec::with_capacity(5_005);
        for i in 0..5_005 {
            wide_edges.push(call_edge(
                &format!("wide/f_{i:04}.rs::caller_{i:04}"),
                "core/hub.rs::hub",
                1.0,
            ));
        }
        let wide_resolution = devmap_resolve::ResolutionResult {
            edges: wide_edges,
            receiver_types: std::collections::BTreeMap::new(),
            reexport_chains: std::collections::BTreeMap::new(),
            unresolved: Vec::new(),
        };
        let wide_analysis = devmap_analyze::analyze(&[], &wide_resolution);
        let wide_store = devmap_store::Store::open_in_memory().unwrap();
        wide_store
            .save_generation(&[], &wide_resolution, &wide_analysis)
            .unwrap();
        let wide_graph = super::StoreGraph::new(&wide_store, std::path::Path::new(".")).unwrap();

        let (capped_impacted, capped_status) =
            dc_regress::CodeGraph::impacted(&wide_graph, &["core/hub.rs::hub".to_string()], 2);
        assert!(
            capped_impacted.len() >= 4_999,
            "walk should reach up to TRAVERSAL_MAX_NODES - 1 callers, got {}",
            capped_impacted.len()
        );
        assert!(
            matches!(
                capped_status,
                dc_regress::WalkCompleteness::Incomplete { ref reason }
                    if reason.as_deref().is_some_and(|r| r.contains("5000 nodes"))
            ),
            "node-capped walk must report Incomplete with 5000-node reason: {capped_status:?}"
        );

        let (_, capped_tests_status) = dc_regress::CodeGraph::affected_tests(
            &wide_graph,
            &["core/hub.rs::hub".to_string()],
            2,
        );
        assert!(
            capped_tests_status
                .reason()
                .is_some_and(|r| r.contains("5000 nodes")),
            "node-capped affected_tests must carry the 5000-node reason: {capped_tests_status:?}"
        );

        // The cone walks callees, so its cap needs a fan-out rather than a fan-in.
        let fan_out_resolution = devmap_resolve::ResolutionResult {
            edges: (0..5_005)
                .map(|i| {
                    call_edge(
                        "core/hub.rs::hub",
                        &format!("wide/f_{i:04}.rs::callee_{i:04}"),
                        1.0,
                    )
                })
                .collect(),
            receiver_types: std::collections::BTreeMap::new(),
            reexport_chains: std::collections::BTreeMap::new(),
            unresolved: Vec::new(),
        };
        let fan_out_analysis = devmap_analyze::analyze(&[], &fan_out_resolution);
        let fan_out_store = devmap_store::Store::open_in_memory().unwrap();
        fan_out_store
            .save_generation(&[], &fan_out_resolution, &fan_out_analysis)
            .unwrap();
        let fan_out_graph =
            super::StoreGraph::new(&fan_out_store, std::path::Path::new(".")).unwrap();

        let (_, capped_cone_status) =
            dc_regress::CodeGraph::cone(&fan_out_graph, "core/hub.rs::hub", 2);
        assert!(
            capped_cone_status
                .reason()
                .is_some_and(|r| r.contains("5000 nodes")),
            "node-capped cone must carry the 5000-node reason: {capped_cone_status:?}"
        );
    }

    /// A store that has never persisted a generation has no graph to walk, so
    /// an empty answer from any of the three walks must not read as complete.
    #[test]
    fn unavailable_generation_reports_incomplete_across_all_walks() {
        let store = devmap_store::Store::open_in_memory().unwrap();
        let graph = super::StoreGraph::new(&store, std::path::Path::new(".")).unwrap();
        let seeds = vec!["src/lib.rs::target_fn".to_string()];

        let (_, cone) = dc_regress::CodeGraph::cone(&graph, &seeds[0], 3);
        let (_, impacted) = dc_regress::CodeGraph::impacted(&graph, &seeds, 3);
        let (_, tests) = dc_regress::CodeGraph::affected_tests(&graph, &seeds, 3);

        // The unknown seed is itself a reason for the last two, so require the
        // missing generation to be named.
        for (walk, completeness) in [
            ("cone", cone),
            ("impacted", impacted),
            ("affected_tests", tests),
        ] {
            assert!(
                completeness
                    .reason()
                    .is_some_and(|r| r.contains("no persisted generation")),
                "{walk} over an empty store must name the missing generation: {completeness:?}"
            );
        }
    }

    mod stacked_tests {
        use crate::StoreGraph;
        use dc_regress::{BlobIdentity, CodeGraph, Unavailable};
        use devmap_query::{provision_stacked_worktree, StackedStore};
        use devmap_store::{GenerationWriteOpts, Store};
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::process::Command;
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(1);

        fn temp_dir(tag: &str) -> PathBuf {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "dc-regress-store-stacked-{tag}-{}-{id}",
                std::process::id()
            ));
            let _ = remove_readonly_tree(&dir);
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[cfg(unix)]
        fn remove_readonly_tree(path: &Path) -> std::io::Result<()> {
            use std::os::unix::fs::PermissionsExt;
            if !path.exists() {
                return Ok(());
            }
            if let Ok(meta) = fs::symlink_metadata(path) {
                let mut perms = meta.permissions();
                if meta.is_dir() {
                    perms.set_mode(0o755);
                    let _ = fs::set_permissions(path, perms);
                    if let Ok(entries) = fs::read_dir(path) {
                        for entry in entries.flatten() {
                            let _ = remove_readonly_tree(&entry.path());
                        }
                    }
                    fs::remove_dir(path)
                } else {
                    perms.set_mode(0o644);
                    let _ = fs::set_permissions(path, perms);
                    fs::remove_file(path)
                }
            } else {
                Ok(())
            }
        }

        #[cfg(not(unix))]
        fn remove_readonly_tree(path: &Path) -> std::io::Result<()> {
            if path.exists() {
                fs::remove_dir_all(path)
            } else {
                Ok(())
            }
        }

        fn git(cwd: &Path, args: &[&str]) -> String {
            let out = Command::new("git")
                .current_dir(cwd)
                .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
                .args(args)
                .env("GIT_AUTHOR_NAME", "Tester")
                .env("GIT_AUTHOR_EMAIL", "tester@example.com")
                .env("GIT_COMMITTER_NAME", "Tester")
                .env("GIT_COMMITTER_EMAIL", "tester@example.com")
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        fn index_repo(anchor: &Path, rels: &[&str]) -> Store {
            let db_path = anchor.join(".devmap/codeintel/devmap.sqlite");
            fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            let store = Store::open(&db_path).unwrap();
            let canon = anchor.canonicalize().unwrap();
            store.bind_repo_root(&canon).unwrap();
            let exts: Vec<_> = rels
                .iter()
                .map(|rel| {
                    devmap_extract::extract_file(
                        rel,
                        &fs::read_to_string(anchor.join(rel)).unwrap(),
                    )
                })
                .collect();
            let mut resolver = devmap_resolve::Resolver::new();
            resolver.index_extractions(&exts);
            let res = resolver.resolve_all(&exts).unwrap();
            let analysis = devmap_analyze::analyze(&exts, &res);
            let head = git(anchor, &["rev-parse", "HEAD"]);
            store
                .save_generation_with_metadata(
                    &exts,
                    &res,
                    &analysis,
                    GenerationWriteOpts::default(),
                    &head,
                )
                .unwrap();
            let _ = store.write_latest_csr_sidecar().unwrap();
            store
        }

        fn setup_stacked_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf, String, String, Store) {
            let root = temp_dir(tag);
            let anchor = root.join("anchor");
            fs::create_dir_all(anchor.join("src")).unwrap();
            fs::create_dir_all(anchor.join("tests")).unwrap();
            fs::write(
                anchor.join("src/lib.rs"),
                "pub fn target_fn(x: i32) -> i32 {\n    x + 1\n}\n",
            )
            .unwrap();
            fs::write(
                anchor.join("src/base_caller.rs"),
                "use crate::lib::target_fn;\npub fn base_caller() -> i32 {\n    target_fn(1)\n}\n",
            )
            .unwrap();
            fs::write(
                anchor.join("tests/base_test.rs"),
                "use crate::base_caller::base_caller;\n#[test]\nfn base_smoke() {\n    assert_eq!(base_caller(), 2);\n}\n",
            )
            .unwrap();

            git(&anchor, &["init", "-b", "main"]);
            git(&anchor, &["add", "."]);
            git(&anchor, &["commit", "-m", "initial"]);
            let c1 = git(&anchor, &["rev-parse", "HEAD"]);

            // Commit c2 changes `target_fn` so blast/suspects have a real commit diff.
            fs::write(
                anchor.join("src/lib.rs"),
                "pub fn target_fn(x: i32) -> i32 {\n    x + 42\n}\n",
            )
            .unwrap();
            git(&anchor, &["add", "src/lib.rs"]);
            git(&anchor, &["commit", "-m", "change target_fn"]);
            let c2 = git(&anchor, &["rev-parse", "HEAD"]);

            let store = index_repo(
                &anchor,
                &["src/lib.rs", "src/base_caller.rs", "tests/base_test.rs"],
            );

            let lane = root.join("lane");
            git(
                &anchor,
                &["worktree", "add", "-b", "lane", lane.to_str().unwrap()],
            );
            provision_stacked_worktree(&anchor, &lane).unwrap();
            (root, anchor, lane, c1, c2, store)
        }

        #[test]
        fn stacked_store_reflects_delta_additions_in_blast_suspects_and_affected_tests() {
            let (root, anchor, lane, c1, c2, base_store) = setup_stacked_fixture("additions");

            // Add a new caller and a new test in the stacked worktree and sync delta.sqlite.
            fs::write(
                lane.join("src/delta_caller.rs"),
                "use crate::lib::target_fn;\npub fn delta_symptom() -> i32 {\n    target_fn(7)\n}\n",
            )
            .unwrap();
            fs::write(
                lane.join("tests/delta_test.rs"),
                "use crate::lib::target_fn;\n#[test]\nfn test_delta_target() {\n    assert_eq!(target_fn(1), 43);\n}\n",
            )
            .unwrap();

            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();
            assert!(stacked.has_delta_changes());

            // Single-store graph does NOT see lane delta edits (backward compatibility preserved).
            let single = StoreGraph::new(&base_store, &anchor).unwrap();
            assert!(single.resolve_symptom("delta_symptom").is_empty());
            let single_blast = dc_regress::blast(&anchor, &single, &c1, &c2, 3);
            assert!(
                !single_blast
                    .impacted
                    .iter()
                    .any(|s| s.qualified_name == "src/delta_caller.rs::delta_symptom"),
                "single-store blast should not see delta symbols"
            );

            // Stacked graph sees delta symbols, delta edges, and delta tests.
            let graph = StoreGraph::from_stacked(&stacked).unwrap();
            assert_eq!(
                graph.resolve_symptom("delta_symptom"),
                vec!["src/delta_caller.rs::delta_symptom".to_string()]
            );
            assert_eq!(
                graph.resolve_symptom("src/delta_caller.rs"),
                vec!["src/delta_caller.rs".to_string()]
            );

            // Untouched base file keeps git Blob basis; delta-edited file carries Worktree basis.
            let (_, base_basis) = graph.symbols_in("src/lib.rs");
            assert!(matches!(base_basis, BlobIdentity::Blob(_)));
            let (delta_syms, delta_basis) = graph.symbols_in("src/delta_caller.rs");
            assert!(!delta_syms.is_empty());
            assert!(matches!(delta_basis, BlobIdentity::Worktree { .. }));

            // Cone from delta symptom reaches committed target_fn.
            let (cone, completeness) = graph.cone("src/delta_caller.rs::delta_symptom", 3);
            assert!(
                completeness.is_complete(),
                "expected complete cone, got {completeness:?}"
            );
            assert!(
                cone.iter()
                    .any(|e| e.qualified_name == "src/lib.rs::target_fn"),
                "cone from delta symptom should reach src/lib.rs::target_fn: {cone:?}"
            );

            // Suspects for delta symptom blames commit c2 (which edited target_fn).
            let until = graph.indexed_head().unwrap().to_string();
            let suspect_report =
                dc_regress::suspects(&lane, &graph, "delta_symptom", &c1, &until, 3);
            assert!(
                suspect_report.suspects.iter().any(|s| s.commit == c2),
                "suspects should find c2 via delta edge: {:?}",
                suspect_report
            );

            // Blast from c1..c2 includes delta_symptom in impacted and delta_test.rs in affected_tests.
            let blast_report = dc_regress::blast(&lane, &graph, &c1, &until, 3);
            assert!(
                blast_report
                    .impacted
                    .iter()
                    .any(|s| s.qualified_name == "src/delta_caller.rs::delta_symptom"),
                "blast impacted missing delta_symptom: {:?}",
                blast_report.impacted
            );
            assert!(
                blast_report
                    .tests
                    .iter()
                    .any(|t| t.path == "tests/delta_test.rs"),
                "blast tests missing tests/delta_test.rs: {:?}",
                blast_report.tests
            );

            drop(graph);
            drop(stacked);
            drop(base_store);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn stacked_store_reflects_delta_tombstones_in_blast_suspects_and_affected_tests() {
            let (root, _anchor, lane, c1, _c2, _base_store) = setup_stacked_fixture("tombstones");

            // Delete base_caller.rs and rewrite base_test.rs so neither depends on target_fn anymore.
            fs::remove_file(lane.join("src/base_caller.rs")).unwrap();
            fs::write(
                lane.join("tests/base_test.rs"),
                "#[test]\nfn base_smoke() {\n    assert_eq!(1 + 1, 2);\n}\n",
            )
            .unwrap();

            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();
            assert!(stacked.has_delta_changes());

            let graph =
                StoreGraph::new_with_stacked(stacked.base_store(), Some(&stacked), &lane).unwrap();

            // Tombstoned base_caller is gone from symptom resolution and blast/affected_tests.
            assert!(graph.resolve_symptom("base_caller").is_empty());
            assert!(graph.resolve_symptom("src/base_caller.rs").is_empty());

            let until = graph.indexed_head().unwrap().to_string();
            let suspect_report = dc_regress::suspects(&lane, &graph, "base_caller", &c1, &until, 3);
            assert!(
                suspect_report
                    .unavailable
                    .iter()
                    .any(|u| matches!(u, Unavailable::SymptomNotFound { .. })),
                "tombstoned symptom should report SymptomNotFound: {:?}",
                suspect_report.unavailable
            );

            let blast_report = dc_regress::blast(&lane, &graph, &c1, &until, 3);
            assert!(
                !blast_report
                    .impacted
                    .iter()
                    .any(|s| s.qualified_name == "src/base_caller.rs::base_caller"),
                "tombstoned base_caller should not appear in blast impacted: {:?}",
                blast_report.impacted
            );
            assert!(
                !blast_report
                    .tests
                    .iter()
                    .any(|t| t.path == "tests/base_test.rs"),
                "rewritten base_test.rs without target_fn call should not appear in tests: {:?}",
                blast_report.tests
            );

            drop(graph);
            drop(stacked);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn depth_limited_suspects_and_blast_propagate_devmap_query_reason() {
            let root = temp_dir("depth-limit");
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(
                root.join("src/leaf.rs"),
                "pub fn leaf(x: i32) -> i32 {\n    x + 1\n}\n",
            )
            .unwrap();
            fs::write(
                root.join("src/mid.rs"),
                "use crate::leaf::leaf;\npub fn mid(x: i32) -> i32 {\n    leaf(x)\n}\n",
            )
            .unwrap();
            fs::write(
                root.join("src/entry.rs"),
                "use crate::mid::mid;\npub fn entry(x: i32) -> i32 {\n    mid(x)\n}\n",
            )
            .unwrap();

            fs::write(
                root.join("src/entry_test.rs"),
                "use crate::entry::entry;\n#[test]\nfn entry_smoke() {\n    assert_eq!(entry(1), 2);\n}\n",
            )
            .unwrap();

            git(&root, &["init", "-b", "main"]);
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "initial"]);
            let c1 = git(&root, &["rev-parse", "HEAD"]);

            fs::write(
                root.join("src/leaf.rs"),
                "pub fn leaf(x: i32) -> i32 {\n    x + 2\n}\n",
            )
            .unwrap();
            git(&root, &["add", "src/leaf.rs"]);
            git(&root, &["commit", "-m", "edit leaf"]);
            let c2 = git(&root, &["rev-parse", "HEAD"]);

            let store = index_repo(
                &root,
                &[
                    "src/leaf.rs",
                    "src/mid.rs",
                    "src/entry.rs",
                    "src/entry_test.rs",
                ],
            );
            let graph = StoreGraph::new(&store, &root).unwrap();

            // Depth 1 from entry stops before leaf: suspects must report complete=false with the
            // depth-limit reason from devmap-query inside ConeIncomplete.
            let suspect_report = dc_regress::suspects(&root, &graph, "entry", &c1, &c2, 1);
            assert!(
                !suspect_report.complete,
                "depth-1 cone over 2-hop chain must be incomplete: {suspect_report:#?}"
            );
            let cone_gap = suspect_report
                .unavailable
                .iter()
                .find_map(|u| match u {
                    Unavailable::ConeIncomplete { reason, .. } => {
                        Some((reason.clone(), u.describe()))
                    }
                    _ => None,
                })
                .expect("expected ConeIncomplete in suspects report");
            assert!(
                cone_gap.0.as_deref().is_some_and(|r| r.contains("depth")),
                "ConeIncomplete should carry depth-limit reason from devmap-query: {cone_gap:?}"
            );

            // Depth 1 inbound blast from leaf stops before entry: blast must report complete=false
            // with the depth-limit reason from devmap-query inside ImpactIncomplete.
            let blast_report = dc_regress::blast(&root, &graph, &c1, &c2, 1);
            assert!(
                !blast_report.complete,
                "depth-1 blast over 2-hop chain must be incomplete: {blast_report:#?}"
            );
            let impact_gap = blast_report
                .unavailable
                .iter()
                .find_map(|u| match u {
                    Unavailable::ImpactIncomplete { reason, .. } => {
                        Some((reason.clone(), u.describe()))
                    }
                    _ => None,
                })
                .expect("expected ImpactIncomplete in blast report");
            assert!(
                impact_gap
                    .0
                    .as_deref()
                    .is_some_and(|r| r.contains("depth")),
                "ImpactIncomplete should carry depth-limit reason from devmap-query: {impact_gap:?}"
            );

            // The test sits three hops above leaf. A deep enough walk finds it
            // and is complete; a depth-1 walk must not claim there is none.
            let seeds = vec!["src/leaf.rs::leaf".to_string()];
            let (found, deep) = graph.affected_tests(&seeds, 8);
            assert!(!deep.is_incomplete(), "control walk: {deep:?}");
            assert!(
                found.iter().any(|t| t.path == "src/entry_test.rs"),
                "control walk must reach the test: {found:?}"
            );
            let (_, shallow) = graph.affected_tests(&seeds, 1);
            assert!(
                shallow.reason().is_some_and(|r| r.contains("depth")),
                "depth-1 affected_tests must be incomplete for depth: {shallow:?}"
            );
            assert!(
                blast_report.unavailable.iter().any(|u| matches!(
                    u,
                    Unavailable::AffectedTestsIncomplete { reason, .. }
                        if reason.as_deref().is_some_and(|r| r.contains("depth"))
                )),
                "blast must report AffectedTestsIncomplete: {blast_report:#?}"
            );

            drop(graph);
            drop(store);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn parse_gap_and_multi_seed_blast_deduplicate_reason_without_claiming_depth_cap() {
            let root = temp_dir("parse-gap");
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(
                root.join("src/lib.rs"),
                "pub fn alpha(x: i32) -> i32 {\n    x + 1\n}\n\npub fn beta(x: i32) -> i32 {\n    x + 2\n}\n",
            )
            .unwrap();
            fs::write(
                root.join("src/broken.rs"),
                "pub fn broken( {\n    let = ;\n",
            )
            .unwrap();

            git(&root, &["init", "-b", "main"]);
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "initial"]);
            let c1 = git(&root, &["rev-parse", "HEAD"]);

            // Modify both alpha and beta so blast seeds two symbols and runs impact_layered twice.
            fs::write(
                root.join("src/lib.rs"),
                "pub fn alpha(x: i32) -> i32 {\n    x + 10\n}\n\npub fn beta(x: i32) -> i32 {\n    x + 20\n}\n",
            )
            .unwrap();
            git(&root, &["add", "src/lib.rs"]);
            git(&root, &["commit", "-m", "edit both symbols"]);
            let c2 = git(&root, &["rev-parse", "HEAD"]);

            let store = index_repo(&root, &["src/lib.rs", "src/broken.rs"]);
            let graph = StoreGraph::new(&store, &root).unwrap();

            let report1 = dc_regress::blast(&root, &graph, &c1, &c2, 3);
            let report2 = dc_regress::blast(&root, &graph, &c1, &c2, 3);
            assert_eq!(
                report1, report2,
                "repeated blast runs over the same index must produce identical reports"
            );
            assert_eq!(report1.seeds.len(), 2);
            assert!(!report1.complete);

            let (reason, described) = report1
                .unavailable
                .iter()
                .find_map(|u| match u {
                    Unavailable::ImpactIncomplete { reason, .. } => {
                        Some((reason.clone(), u.describe()))
                    }
                    _ => None,
                })
                .expect("expected ImpactIncomplete for parse gap");
            let reason = reason.expect("expected parse-gap reason");
            assert!(
                reason.to_ascii_lowercase().contains("parse"),
                "expected parse failure reason, got: {reason}"
            );
            assert_eq!(
                reason.matches("partial_parse").count(),
                1,
                "repeated per-seed parse-gap reasons must be deduplicated: {reason}"
            );
            assert!(
                !described.contains("stopped at depth"),
                "parse-gap refusal must not claim the walk stopped at a depth cap: {described}"
            );

            drop(graph);
            drop(store);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn unmatched_target_in_affected_tests_and_impacted_reports_structured_reason() {
            let (root, anchor, _lane, _c1, _c2, store) = setup_stacked_fixture("unmatched");
            let graph = StoreGraph::new(&store, &anchor).unwrap();

            let (_, impact_completeness) =
                graph.impacted(&["src/lib.rs::does_not_exist".to_string()], 3);
            assert!(impact_completeness.is_incomplete());
            let impact_reason = impact_completeness
                .reason()
                .expect("unmatched impact target should carry a reason");
            assert!(
                impact_reason.contains("unmatched target")
                    && impact_reason.contains("src/lib.rs::does_not_exist"),
                "unexpected impact reason: {impact_reason}"
            );

            let (_, tests_completeness) =
                graph.affected_tests(&["src/lib.rs::does_not_exist".to_string()], 3);
            assert!(tests_completeness.is_incomplete());
            let tests_reason = tests_completeness
                .reason()
                .expect("unmatched affected_tests target should carry a reason");
            assert!(
                tests_reason.contains("unmatched target")
                    && tests_reason.contains("src/lib.rs::does_not_exist"),
                "unexpected affected_tests reason: {tests_reason}"
            );

            drop(graph);
            drop(store);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn multi_seed_impacted_and_hoisted_affected_tests_preserve_parity() {
            let root = temp_dir("multi-seed-parity");
            fs::create_dir_all(root.join("app/src")).unwrap();
            fs::create_dir_all(root.join("app/tests")).unwrap();

            // Create > MAX_NEIGHBOR_TARGETS seeds so affected_tests spans
            // multiple chunks while reusing one hoisted latest_test_entry_symbols.
            let seed_count = devmap_query::MAX_NEIGHBOR_TARGETS + 4;
            let mut lib_src = String::from("pub mod callers;\n");
            let mut caller_src = String::new();
            let mut test_src = String::new();
            let mut seeds = Vec::with_capacity(seed_count);
            for i in 0..seed_count {
                lib_src.push_str(&format!("pub fn leaf_{i}() -> i32 {{ {i} }}\n"));
                caller_src.push_str(&format!(
                    "pub fn caller_{i}() -> i32 {{ crate::leaf_{i}() }}\n"
                ));
                test_src.push_str(&format!(
                    "#[test]\nfn test_leaf_{i}() {{ assert_eq!(app::callers::caller_{i}(), {i}); }}\n"
                ));
                seeds.push(format!("app/src/lib.rs::leaf_{i}"));
            }
            fs::write(root.join("app/src/lib.rs"), lib_src).unwrap();
            fs::write(root.join("app/src/callers.rs"), caller_src).unwrap();
            fs::write(root.join("app/tests/all_test.rs"), test_src).unwrap();

            let db_path = root.join("index.sqlite");
            let store = Store::open(&db_path).unwrap();
            let extractions = vec![
                devmap_extract::extract_file(
                    "app/src/lib.rs",
                    &fs::read_to_string(root.join("app/src/lib.rs")).unwrap(),
                ),
                devmap_extract::extract_file(
                    "app/src/callers.rs",
                    &fs::read_to_string(root.join("app/src/callers.rs")).unwrap(),
                ),
                devmap_extract::extract_file(
                    "app/tests/all_test.rs",
                    &fs::read_to_string(root.join("app/tests/all_test.rs")).unwrap(),
                ),
            ];
            let mut resolver = devmap_resolve::Resolver::new();
            resolver.index_extractions(&extractions);
            let resolution = resolver.resolve_all(&extractions).unwrap();
            let analysis = devmap_analyze::analyze(&extractions, &resolution);
            store
                .save_generation(&extractions, &resolution, &analysis)
                .unwrap();

            // Depth 3, not 2: the inbound walk follows containment, so the
            // test functions at depth 2 still have one inbound edge (their
            // file node, `tests/all_test.rs`) and a depth-2 walk is honestly
            // reported as "stopped at depth 2" since #103 carries
            // `walk_incomplete` into `WalkCompleteness`. At depth 3 the walk
            // runs out of graph, so a depth-cap reason here would be a defect.
            //
            // With `MAX_NAMESAKE_NAMES` (512) covering all
            // `MAX_NEIGHBOR_TARGETS + 4` seeds (68 <= 512), both `impacted`
            // and `affected_tests` must come back fully complete; any
            // incompleteness reason (unmatched target, truncation, omitted
            // band members, depth cap, namesake cap, or a failed query) would
            // mean the multi-seed walk lost something.
            let depth = 3;

            let graph = StoreGraph::new(&store, &root).unwrap();
            let (impacted, impact_completeness) = graph.impacted(&seeds, depth);
            assert!(
                !impact_completeness.is_incomplete(),
                "multi-seed impacted with {seed_count} seeds (<= MAX_NAMESAKE_NAMES={}) must be complete: {impact_completeness:?}",
                devmap_query::MAX_NAMESAKE_NAMES
            );
            for i in 0..seed_count {
                let expected = format!("app/src/callers.rs::caller_{i}");
                assert!(
                    impacted.iter().any(|e| e.qualified_name == expected),
                    "missing {expected} from multi-seed impacted: {impacted:?}"
                );
            }

            // An unmatched seed must still be reported, by name.
            let mut with_missing = seeds.clone();
            with_missing.push("app/src/lib.rs::does_not_exist".to_string());
            let (_, missing_completeness) = graph.impacted(&with_missing, depth);
            let missing_reason = missing_completeness
                .reason()
                .expect("unmatched seed must mark impacted as incomplete with a reason");
            assert!(
                missing_reason.contains("unmatched target")
                    && missing_reason.contains("app/src/lib.rs::does_not_exist"),
                "unmatched seed must be named in the impacted reason: {missing_reason}"
            );

            // Multi-chunk affected_tests with hoisted test symbols.
            let (tests, tests_completeness) = graph.affected_tests(&seeds, depth);
            // affected_tests reads no namesake ledger, so at a depth the
            // walk exhausts it must come back complete across both chunks.
            assert!(
                !tests_completeness.is_incomplete(),
                "expected complete affected_tests: {tests_completeness:?}"
            );
            assert!(
                tests.iter().any(|t| t.path == "app/tests/all_test.rs"),
                "expected tests/all_test.rs in hoisted affected_tests: {tests:?}"
            );

            let _ = fs::remove_dir_all(&root);
        }

        #[test]
        fn stacked_store_resolves_worktree_head_and_attributes_stacked_branch_commits() {
            let (root, _anchor, lane, _c1, c2, _base_store) = setup_stacked_fixture("branch-head");

            // Make a new commit `c3` on the stacked branch modifying `src/lib.rs`.
            fs::write(
                lane.join("src/lib.rs"),
                "pub fn target_fn(x: i32) -> i32 {\n    x + 100\n}\n",
            )
            .unwrap();
            git(&lane, &["add", "src/lib.rs"]);
            git(&lane, &["commit", "-m", "stacked branch edit"]);
            let c3 = git(&lane, &["rev-parse", "HEAD"]);
            assert_ne!(c3, c2);

            // Also add an uncommitted delta caller in the stacked worktree.
            fs::write(
                lane.join("src/branch_caller.rs"),
                "use crate::lib::target_fn;\npub fn branch_caller() -> i32 {\n    target_fn(9)\n}\n",
            )
            .unwrap();

            // Before syncing delta.sqlite: indexed_head() already reflects the
            // worktree HEAD (c3), and `src/lib.rs` (whose spans are still from c2)
            // refuses by BlobMismatch rather than matching stale base spans.
            let unsynced = StackedStore::open(&lane).unwrap();
            let unsynced_graph = StoreGraph::from_stacked(&unsynced).unwrap();
            assert_eq!(unsynced_graph.indexed_head(), Some(c3.as_str()));
            let unsynced_blast = dc_regress::blast(&lane, &unsynced_graph, &c2, &c3, 3);
            assert!(
                !unsynced_blast.complete,
                "unsynced stacked commit must refuse stale base spans: {unsynced_blast:?}"
            );
            drop(unsynced_graph);
            drop(unsynced);

            // After syncing delta.sqlite: `src/lib.rs` matches c3's blob, so
            // blast and suspects cleanly attribute commit `c3`.
            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();
            let graph = StoreGraph::from_stacked(&stacked).unwrap();
            assert_eq!(graph.indexed_head(), Some(c3.as_str()));
            let (_, lib_basis) = graph.symbols_in("src/lib.rs");
            assert!(
                matches!(lib_basis, BlobIdentity::Blob(_)),
                "committed + synced delta file should match HEAD blob: {lib_basis:?}"
            );

            let suspect_report = dc_regress::suspects(&lane, &graph, "base_caller", &c2, &c3, 3);
            assert!(
                suspect_report.suspects.iter().any(|s| s.commit == c3),
                "suspects should blame stacked branch commit c3: {suspect_report:?}"
            );

            let blast_report = dc_regress::blast(&lane, &graph, &c2, &c3, 3);
            assert!(
                blast_report
                    .seeds
                    .iter()
                    .any(|s| s.qualified_name == "src/lib.rs::target_fn"),
                "blast should attribute c3 edit to target_fn: {blast_report:?}"
            );
            assert!(
                blast_report
                    .impacted
                    .iter()
                    .any(|s| s.qualified_name == "src/base_caller.rs::base_caller")
                    && blast_report
                        .impacted
                        .iter()
                        .any(|s| s.qualified_name == "src/branch_caller.rs::branch_caller"),
                "blast should include both base and branch callers: {:?}",
                blast_report.impacted
            );
            drop(graph);

            // An uncommitted edit on top of c3 (synced into delta) must report
            // BlobIdentity::Worktree rather than Blob so edited spans are never
            // matched against c3's stale commit lines.
            fs::write(
                lane.join("src/lib.rs"),
                "// extra line\npub fn target_fn(x: i32) -> i32 {\n    x + 200\n}\n",
            )
            .unwrap();
            stacked.sync_worktree().unwrap();
            let dirty_graph = StoreGraph::from_stacked(&stacked).unwrap();
            let (_, dirty_basis) = dirty_graph.symbols_in("src/lib.rs");
            assert!(
                matches!(dirty_basis, BlobIdentity::Worktree { .. }),
                "uncommitted delta edit must keep Worktree basis: {dirty_basis:?}"
            );

            drop(dirty_graph);
            drop(stacked);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn stacked_store_resolves_worktree_head_not_donor_base_head() {
            let (root, _anchor, lane, c1, c2, _base_store) = setup_stacked_fixture("worktree-head");

            // Advance the stacked worktree's HEAD with a new commit beyond the donor base c2.
            fs::write(
                lane.join("src/lane_caller.rs"),
                "use crate::lib::target_fn;\npub fn lane_caller() -> i32 {\n    target_fn(9)\n}\n",
            )
            .unwrap();
            git(&lane, &["add", "src/lane_caller.rs"]);
            git(&lane, &["commit", "-m", "add lane caller"]);
            let c3 = git(&lane, &["rev-parse", "HEAD"]);
            assert_ne!(c3, c2, "worktree HEAD must advance past donor base head");

            let mut stacked = StackedStore::open(&lane).unwrap();
            stacked.sync_worktree().unwrap();

            let graph = StoreGraph::from_stacked(&stacked).unwrap();
            assert_eq!(
                graph.indexed_head(),
                Some(c3.as_str()),
                "StoreGraph::from_stacked must resolve worktree HEAD, not donor base head"
            );

            let until = graph.indexed_head().unwrap().to_string();
            let suspect_report = dc_regress::suspects(&lane, &graph, "lane_caller", &c1, &until, 3);
            assert!(
                suspect_report.suspects.iter().any(|s| s.commit == c2),
                "suspects at worktree HEAD should find c2 via delta edge: {:?}",
                suspect_report
            );

            // `lane_caller` is added by c3, inside `c1..c3`, and its synced delta
            // bytes match the blob at the worktree HEAD, so blast places it as a
            // seed. Seeds are reported in `seeds` and left out of `impacted`.
            let blast_report = dc_regress::blast(&lane, &graph, &c1, &until, 3);
            assert!(
                blast_report
                    .seeds
                    .iter()
                    .any(|s| s.qualified_name == "src/lane_caller.rs::lane_caller"),
                "blast at worktree HEAD should seed lane_caller: {blast_report:?}"
            );
            assert!(
                blast_report
                    .impacted
                    .iter()
                    .any(|s| s.qualified_name == "src/base_caller.rs::base_caller"),
                "blast at worktree HEAD should include base_caller: {:?}",
                blast_report.impacted
            );

            // For `c1..c2` (which only edits `target_fn`), `lane_caller` is not a seed
            // and must appear in `impacted` via the stacked delta edge.
            let base_change_blast = dc_regress::blast(&lane, &graph, &c1, &c2, 3);
            assert!(
                base_change_blast
                    .impacted
                    .iter()
                    .any(|s| s.qualified_name == "src/lane_caller.rs::lane_caller"),
                "blast of c1..c2 against stacked graph should impact lane_caller: {:?}",
                base_change_blast.impacted
            );

            drop(graph);
            drop(stacked);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn collect_honesty_caveats_classifies_every_variant_strictly_by_type() {
            use super::super::{collect_honesty_caveats, finalize_walk_completeness};
            use dc_regress::{WalkCaveat, WalkReasonCollector};
            use devmap_query::{HonestyCategory, HonestyCaveat, HonestySummary};
            use std::collections::BTreeSet;

            let classify = |summary: &HonestySummary| {
                let mut hard = WalkReasonCollector::default();
                let mut caveat_collector = WalkReasonCollector::default();
                let mut caveats: Vec<WalkCaveat> = Vec::new();
                let mut seen = BTreeSet::new();
                collect_honesty_caveats(
                    summary,
                    &mut hard,
                    &mut caveat_collector,
                    &mut caveats,
                    &mut seen,
                );
                finalize_walk_completeness(hard, caveat_collector, caveats)
            };

            // DepthStop remains fail-closed (Incomplete).
            let mut depth_only = HonestySummary::default();
            depth_only.push(HonestyCaveat::DepthStop {
                depth: 3,
                message: "stopped at depth 3 (max_depth)".to_string(),
            });
            assert!(classify(&depth_only).is_incomplete());

            // Non-warning operational Note stays complete.
            let mut note_only = HonestySummary::default();
            note_only.push(HonestyCaveat::note(
                HonestyCategory::SearchScope,
                "lexical.bin not built",
            ));
            assert!(classify(&note_only).is_complete());
            assert!(classify(&note_only).caveats().is_empty());

            // WalkCap is always blocking.
            let mut walk_cap = HonestySummary::default();
            walk_cap.push(HonestyCaveat::WalkCap {
                category: HonestyCategory::NodeLimit,
                count: Some(5_000),
                message: "node cap hit".to_string(),
            });
            assert!(classify(&walk_cap).is_incomplete());

            // CallBlind is always blocking.
            let mut call_blind = HonestySummary::default();
            call_blind.push(HonestyCaveat::CallBlind {
                count: Some(1),
                unchecked: 0,
                message: "call-blind start".to_string(),
            });
            assert!(classify(&call_blind).is_incomplete());

            // ParseFailure and CoverageGap are always blocking.
            let mut parse_failure = HonestySummary::default();
            parse_failure.push_coverage_gap(
                HonestyCategory::ParseFailure,
                Some(1),
                "1 file failed to parse",
            );
            assert!(classify(&parse_failure).is_incomplete());

            let mut coverage_gap = HonestySummary::default();
            coverage_gap.push_coverage_gap(
                HonestyCategory::CoverageGap,
                None,
                "analysis was partial",
            );
            assert!(classify(&coverage_gap).is_incomplete());

            // Incidental UnresolvedAttribution records a non-fatal WalkCaveat while staying complete.
            let mut unresolved_attr = HonestySummary::default();
            unresolved_attr.push_coverage_gap(
                HonestyCategory::UnresolvedAttribution,
                Some(4),
                "4 unresolved call site(s) name foo and are not edges; they are listed in `unresolved_namesakes`",
            );
            let result = classify(&unresolved_attr);
            assert!(result.is_complete());
            assert!(result
                .caveats()
                .iter()
                .any(|c| c.kind == "unresolved_namesakes"));

            // Material attribution gaps (e.g. failed ledger read or unchecked radius keys)
            // remain blocking even under UnresolvedAttribution.
            let mut failed_ledger = HonestySummary::default();
            failed_ledger.push_coverage_gap(
                HonestyCategory::UnresolvedAttribution,
                None,
                "the unresolved ledger could not be read at generation 7",
            );
            assert!(classify(&failed_ledger).is_incomplete());

            let mut unchecked_keys = HonestySummary::default();
            unchecked_keys.push_coverage_gap(
                HonestyCategory::UnresolvedAttribution,
                None,
                "only 50 of 100 reached key(s) were checked against the unresolved ledger",
            );
            assert!(classify(&unchecked_keys).is_incomplete());
        }

        #[test]
        fn impacted_returns_100_caller_band_complete() {
            let root = temp_dir("impacted-100-callers-pagination");
            fs::create_dir_all(root.join("src")).unwrap();

            fs::write(
                root.join("src/lib.rs"),
                "pub fn hub(x: i32) -> i32 {\n    x + 1\n}\n",
            )
            .unwrap();

            let mut callers_src = String::from("use crate::lib::hub;\n\n");
            for i in 0..100 {
                callers_src.push_str(&format!(
                    "pub fn caller_{i:03}(x: i32) -> i32 {{\n    hub(x + {i})\n}}\n"
                ));
            }
            fs::write(root.join("src/callers.rs"), &callers_src).unwrap();

            git(&root, &["init"]);
            git(&root, &["config", "user.email", "test@example.com"]);
            git(&root, &["config", "user.name", "Test"]);
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "init"]);

            let store = index_repo(&root, &["src/lib.rs", "src/callers.rs"]);
            let graph = StoreGraph::new(&store, &root).unwrap();
            let seeds = vec!["src/lib.rs::hub".to_string()];

            // Every one of the 100 callers in one band comes back, and the walk is Complete.
            let (impacted, completeness) = graph.impacted(&seeds, 3);
            assert!(
                !completeness.is_incomplete(),
                "expected WalkCompleteness::Complete for 100-caller band, got {completeness:?}"
            );
            let names: std::collections::BTreeSet<String> = impacted
                .iter()
                .map(|entry| entry.qualified_name.clone())
                .collect();
            for i in 0..100 {
                let expected = format!("src/callers.rs::caller_{i:03}");
                assert!(
                    names.contains(&expected),
                    "missing {expected} from impacted set (len={})",
                    names.len()
                );
            }

            let _ = fs::remove_dir_all(&root);
        }

        #[test]
        fn unresolved_namesake_caveat_records_walk_caveat_without_marking_blast_incomplete() {
            let root = temp_dir("namesake-caveat");
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(
                root.join("src/lib.rs"),
                "pub fn helper(x: i32) -> i32 {\n    x + 1\n}\n\npub fn caller(v: UnknownType) -> i32 {\n    v.helper(1)\n}\n",
            )
            .unwrap();

            git(&root, &["init", "-b", "main"]);
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "initial"]);
            let c1 = git(&root, &["rev-parse", "HEAD"]);

            fs::write(
                root.join("src/lib.rs"),
                "pub fn helper(x: i32) -> i32 {\n    x + 2\n}\n\npub fn caller(v: UnknownType) -> i32 {\n    v.helper(1)\n}\n",
            )
            .unwrap();
            git(&root, &["add", "src/lib.rs"]);
            git(&root, &["commit", "-m", "edit helper"]);
            let c2 = git(&root, &["rev-parse", "HEAD"]);

            let store = index_repo(&root, &["src/lib.rs"]);
            let graph = StoreGraph::new(&store, &root).unwrap();

            let report = dc_regress::blast(&root, &graph, &c1, &c2, 3);
            assert!(
                report.complete,
                "unresolved-namesake caveat should not flip blast complete to false: {report:#?}"
            );
            assert!(
                report.unavailable.is_empty(),
                "expected no unavailable entries, got: {:#?}",
                report.unavailable
            );
            assert!(
                report
                    .walk_caveats
                    .iter()
                    .any(|c| c.kind == "unresolved_namesakes"),
                "expected structured unresolved_namesakes caveat: {:#?}",
                report.walk_caveats
            );

            drop(graph);
            drop(store);
            let _ = remove_readonly_tree(&root);
        }

        #[test]
        fn call_blind_and_not_indexed_seeds_remain_incomplete_not_caveats() {
            let root = temp_dir("call-blind-seed");
            fs::create_dir_all(root.join("src")).unwrap();
            let cfml_v1 =
                "<cfcomponent>\n  <cffunction name=\"region\">\n  </cffunction>\n</cfcomponent>\n";
            let cfml_v2 = "<cfcomponent>\n  <cffunction name=\"region\">\n    <cfreturn 1>\n  </cffunction>\n</cfcomponent>\n";
            let rust_src = "pub fn orphan_fn(x: i32) -> i32 {\n    x + 1\n}\n";
            fs::write(root.join("src/util.cfc"), cfml_v1).unwrap();
            fs::write(root.join("src/lib.rs"), rust_src).unwrap();

            git(&root, &["init", "-b", "main"]);
            git(&root, &["add", "."]);
            git(&root, &["commit", "-m", "initial"]);
            let c1 = git(&root, &["rev-parse", "HEAD"]);

            fs::write(root.join("src/util.cfc"), cfml_v2).unwrap();
            git(&root, &["add", "src/util.cfc"]);
            git(&root, &["commit", "-m", "edit call-blind cfml"]);
            let c2 = git(&root, &["rev-parse", "HEAD"]);

            // Build a real CFML extraction (clean parse, call-blind language)
            // with a declared function symbol spanning the file, plus a clean
            // Rust file whose orphan function genuinely has zero callers.
            let mut cfml_ext = devmap_extract::extract_file("src/util.cfc", cfml_v2);
            assert_eq!(cfml_ext.language, "cfml");
            assert!(
                cfml_ext.is_call_blind(),
                "fixture assumption: CFML must be call-blind"
            );
            let mut cfml_sym = cfml_ext.symbols[0].clone();
            cfml_sym.name = "region".to_string();
            cfml_sym.qualified_name = "src/util.cfc::region".to_string();
            cfml_sym.kind = devmap_extract::model::SymbolKind::Function;
            cfml_ext.symbols.push(cfml_sym);

            let rust_ext = devmap_extract::extract_file("src/lib.rs", rust_src);
            assert!(!rust_ext.is_call_blind());

            let extractions = vec![cfml_ext, rust_ext];
            let mut resolver = devmap_resolve::Resolver::new();
            resolver.index_extractions(&extractions);
            let resolution = resolver.resolve_all(&extractions).unwrap();
            let analysis = devmap_analyze::analyze(&extractions, &resolution);

            let db_path = root.join(".devmap").join("store.sqlite");
            fs::create_dir_all(db_path.parent().unwrap()).unwrap();
            let store = Store::open(&db_path).unwrap();
            let canon = root.canonicalize().unwrap();
            store.bind_repo_root(&canon).unwrap();
            store
                .save_generation_with_metadata(
                    &extractions,
                    &resolution,
                    &analysis,
                    GenerationWriteOpts::default(),
                    &c2,
                )
                .unwrap();

            let graph = StoreGraph::new(&store, &root).unwrap();

            // 1. Call-blind seed must stay hard WalkCompleteness::Incomplete
            //    in both impacted() and affected_tests() — never downgraded to
            //    a seed_without_inbound_edges caveat.
            let (_, impact_completeness) = graph.impacted(&["src/util.cfc::region".to_string()], 3);
            assert!(
                impact_completeness.is_incomplete(),
                "call-blind seed must remain Incomplete in impacted(): {impact_completeness:?}"
            );
            let (_, tests_completeness) =
                graph.affected_tests(&["src/util.cfc::region".to_string()], 3);
            assert!(
                tests_completeness.is_incomplete(),
                "call-blind seed must remain Incomplete in affected_tests(): {tests_completeness:?}"
            );

            // 2. End-to-end blast over the CFML edit must report complete: false
            //    and no seed_without_inbound_edges caveat.
            let report = dc_regress::blast(&root, &graph, &c1, &c2, 3);
            assert!(
                !report.complete,
                "blast touching a call-blind seed must report complete: false: {report:#?}"
            );
            assert!(
                !report
                    .walk_caveats
                    .iter()
                    .any(|c| c.kind == "seed_without_inbound_edges"),
                "call-blind seed must not be downgraded into seed_without_inbound_edges caveat: {:#?}",
                report.walk_caveats
            );

            // 3. Not-indexed seed must stay hard WalkCompleteness::Incomplete.
            let (_, missing_completeness) =
                graph.impacted(&["src/not_indexed.rs::ghost".to_string()], 3);
            assert!(
                missing_completeness.is_incomplete(),
                "not-indexed seed must remain Incomplete: {missing_completeness:?}"
            );

            // 4. Cleanly call-indexed Rust orphan with 0 inbound callers is
            //    still downgraded to CompleteWithCaveats (seed_without_inbound_edges).
            let (_, orphan_completeness) =
                graph.impacted(&["src/lib.rs::orphan_fn".to_string()], 3);
            assert!(
                !orphan_completeness.is_incomplete(),
                "cleanly call-indexed zero-caller Rust seed should be CompleteWithCaveats: {orphan_completeness:?}"
            );

            drop(graph);
            drop(store);
            let _ = remove_readonly_tree(&root);
        }
    }
}
