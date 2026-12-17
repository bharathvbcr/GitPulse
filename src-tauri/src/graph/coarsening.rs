//! Research prototype: DevMap / directory module-aware hierarchical commit-graph coarsening.
//!
//! Gated behind Cargo feature `research-graph-coarsening` AND runtime environment
//! variable `WAYLODE_RESEARCH_GRAPH_COARSENING=1`. When the feature is disabled,
//! this module is not compiled and default builds remain completely unchanged.
//!
//! # Architecture
//!
//! Combines three published graph-coarsening techniques for large multi-agent Git DAGs:
//! - **TopoLayout** (Archambault et al., IEEE TVCG 2007, DOI 10.1109/TVCG.2007.46):
//!   topological feature detection (linear chains / stems and closed hammock bubbles).
//! - **GrouseFlocks** (Archambault et al., IEEE TVCG 2008, DOI 10.1109/TVCG.2008.34):
//!   steerable attribute-driven metanode hierarchies with strict edge and connectivity
//!   conservation across arbitrary open/close cuts.
//! - **Githru** (Kim et al., IEEE TVCG 2021, DOI 10.1109/TVCG.2020.3030414):
//!   Context-Preserving Squash Merge (CSM) and file-attribute stem clustering.
//!
//! Every hierarchy level is built exclusively via acyclicity-preserving contractions
//! (linear stems, closed convex bubbles, and cover-edge contractions verified to have
//! no alternate directed path). Consequently, every steerable cut over the hierarchy
//! induces a strict DAG that preserves temporal order and exact inter-metanode edge
//! multiplicity.

use crate::devmap::repo_map::RepoMapDocument;
use crate::graph::{LaneSolver, MainlineHint, RawCommitNode, VisualCommitRow};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

/// Runtime environment variable required to activate the research prototype.
pub const RESEARCH_GRAPH_COARSENING_ENV: &str = "WAYLODE_RESEARCH_GRAPH_COARSENING";

/// Default minimum intra-cluster file-locality coherence for module-aware clustering.
pub const DEFAULT_MIN_COHERENCE: f64 = 0.75;

/// Maximum nodes explored when probing for a closed merge-fork bubble (CSM).
const MAX_BUBBLE_PROBE_NODES: usize = 128;

/// Maximum number of top touched directories stored on each metanode summary.
const TOP_DIRECTORIES_LIMIT: usize = 6;

/// Returns `true` when `WAYLODE_RESEARCH_GRAPH_COARSENING` is set to `"1"` or `"true"`.
pub fn is_research_coarsening_enabled() -> bool {
    std::env::var(RESEARCH_GRAPH_COARSENING_ENV)
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        })
        .unwrap_or(false)
}

/// Maps repository-relative file paths to DevMap subsystem areas or directory signatures.
#[derive(Debug, Clone)]
pub struct ModuleResolver {
    /// DevMap subsystem prefixes sorted longest-first for deterministic longest-prefix match.
    devmap_prefixes: Vec<String>,
}

impl Default for ModuleResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleResolver {
    /// Creates a resolver using only the directory-signature fallback (no DevMap manifest).
    pub fn new() -> Self {
        Self {
            devmap_prefixes: Vec::new(),
        }
    }

    /// Creates a resolver backed by DevMap `RepoMapDocument::subsystems` areas, falling
    /// back to deterministic directory signatures for paths outside any declared subsystem.
    pub fn from_repo_map(repo_map: Option<&RepoMapDocument>) -> Self {
        let Some(doc) = repo_map else {
            return Self::new();
        };
        let mut prefixes: Vec<String> = doc
            .subsystems
            .iter()
            .map(|s| normalize_prefix(&s.area))
            .filter(|p| !p.is_empty() && p != ".")
            .collect();
        prefixes.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        prefixes.dedup();
        Self {
            devmap_prefixes: prefixes,
        }
    }

    /// Resolves a repository-relative file path to its owning module or directory signature.
    pub fn resolve_path(&self, path: &str) -> String {
        let clean = path.trim().trim_start_matches("./").trim_start_matches('/');
        if clean.is_empty() {
            return "<root>".to_string();
        }
        for prefix in &self.devmap_prefixes {
            if clean == prefix
                || (clean.starts_with(prefix.as_str())
                    && clean.as_bytes().get(prefix.len()) == Some(&b'/'))
            {
                return prefix.clone();
            }
        }
        directory_signature(clean)
    }
}

fn normalize_prefix(raw: &str) -> String {
    raw.trim()
        .trim_start_matches("./")
        .trim_matches('/')
        .to_string()
}

/// Deterministic directory-signature fallback when no DevMap subsystem prefix matches.
///
/// Groups files under well-known multi-segment source roots (e.g. `src-tauri/src/graph`,
/// `src/lib/canvas`, `crates/waylode-worktree`, `backend/go_orchestrator`) so parallel
/// agent work on sibling subsystems stays distinguishable rather than collapsing into
/// a single coarse `src/` bucket.
fn directory_signature(clean: &str) -> String {
    let parts: Vec<&str> = clean.split('/').collect();
    if parts.len() <= 1 {
        return "<root>".to_string();
    }
    match parts.as_slice() {
        ["src-tauri", "src", sub, _, ..] => format!("src-tauri/src/{sub}"),
        ["src-tauri", "src", ..] => "src-tauri/src".to_string(),
        ["src-tauri", sub, ..] => format!("src-tauri/{sub}"),
        ["src", "lib", sub, _, ..] => format!("src/lib/{sub}"),
        ["src", "components", sub, _, ..] => format!("src/components/{sub}"),
        ["src", sub, _, ..] => format!("src/{sub}"),
        ["crates", sub, ..]
        | ["packages", sub, ..]
        | ["apps", sub, ..]
        | ["backend", sub, ..]
        | ["manvi", sub, ..]
        | ["plugins", sub, ..]
        | ["tests", sub, ..]
        | ["docs", sub, ..] => format!("{}/{sub}", parts[0]),
        _ => parts[0].to_string(),
    }
}

/// Cached per-commit module/directory touch distribution.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitFileMeta {
    pub commit_id: String,
    pub module_counts: BTreeMap<String, u32>,
    pub total_files: u32,
    pub dominant_module: String,
}

impl CommitFileMeta {
    /// Builds metadata from a list of repository-relative file paths.
    pub fn from_paths(commit_id: String, paths: &[String], resolver: &ModuleResolver) -> Self {
        let mut module_counts: BTreeMap<String, u32> = BTreeMap::new();
        for path in paths {
            let module = resolver.resolve_path(path);
            *module_counts.entry(module).or_insert(0) += 1;
        }
        Self::from_module_counts(commit_id, module_counts)
    }

    /// Builds metadata from pre-aggregated module hit counts.
    pub fn from_module_counts(commit_id: String, module_counts: BTreeMap<String, u32>) -> Self {
        let total_files: u32 = module_counts.values().copied().sum();
        let dominant_module = dominant_module_from_counts(&module_counts);
        Self {
            commit_id,
            module_counts,
            total_files,
            dominant_module,
        }
    }

    /// Approximate heap footprint in bytes for memory-overhead accounting.
    pub fn estimated_bytes(&self) -> usize {
        let map_bytes: usize = self
            .module_counts
            .keys()
            .map(|k| std::mem::size_of::<(String, u32)>() + k.capacity() + 24)
            .sum();
        std::mem::size_of::<Self>()
            + self.commit_id.capacity()
            + self.dominant_module.capacity()
            + map_bytes
    }
}

fn dominant_module_from_counts(counts: &BTreeMap<String, u32>) -> String {
    counts
        .iter()
        .max_by(|(ka, va), (kb, vb)| va.cmp(vb).then_with(|| kb.cmp(ka)))
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| "<unattributed>".to_string())
}

/// Statistics returned by [`CommitMetadataCache::extract_for_commits`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataExtractStats {
    pub total_commits: usize,
    pub cache_hits: usize,
    pub cold_fetched: usize,
    pub inherited_merges: usize,
    pub elapsed_ms: f64,
    pub estimated_cache_bytes: usize,
}

/// In-memory OID-keyed cache for per-commit module/directory signatures.
///
/// Cold extraction runs a single batched `git log --no-renames --name-only` walk
/// (avoiding per-commit process spawns and expensive merge-commit tree diffs).
/// Merge commits with no direct diff paths inherit their module distribution from
/// their merged-in parents in topological bottom-up order at zero extra git I/O cost.
#[derive(Debug, Clone, Default)]
pub struct CommitMetadataCache {
    entries: HashMap<String, CommitFileMeta>,
}

impl CommitMetadataCache {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn insert(&mut self, meta: CommitFileMeta) {
        self.entries.insert(meta.commit_id.clone(), meta);
    }

    pub fn get(&self, commit_id: &str) -> Option<&CommitFileMeta> {
        self.entries.get(commit_id)
    }

    /// Approximate total memory footprint of all cached entries in bytes.
    pub fn estimated_bytes(&self) -> usize {
        let entry_bytes: usize = self
            .entries
            .iter()
            .map(|(k, v)| k.capacity() + v.estimated_bytes() + 32)
            .sum();
        std::mem::size_of::<Self>() + entry_bytes
    }

    /// Ensures metadata is populated for every commit in `commits`, returning
    /// parallel metadata records and cold/warm extraction statistics.
    pub fn extract_for_commits(
        &mut self,
        repo_path: &Path,
        commits: &[RawCommitNode],
        resolver: &ModuleResolver,
    ) -> Result<(Vec<CommitFileMeta>, MetadataExtractStats), String> {
        let started = Instant::now();
        let mut missing: HashSet<&str> = HashSet::new();
        let mut cache_hits = 0usize;
        for c in commits {
            if self.entries.contains_key(&c.id) {
                cache_hits += 1;
            } else {
                missing.insert(c.id.as_str());
            }
        }

        let mut cold_fetched = 0usize;
        if !missing.is_empty() {
            // Single batched git process querying ONLY the exact missing OIDs via stdin,
            // so arbitrary branch windows, deep pages, or filtered commit lists are always
            // covered without wasting I/O on unrelated commits.
            use crate::procguard::LockedSpawn;
            let mut cmd = Command::new("git");
            cmd.current_dir(repo_path)
                .args([
                    "-c",
                    "core.quotepath=off",
                    "log",
                    "--no-walk=unsorted",
                    "--stdin",
                    "--no-renames",
                    "--name-only",
                    "--format=format:%x1e%H",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd
                .spawn_locked()
                .map_err(|e| format!("failed to spawn git log for metadata: {e}"))?;

            if let Some(mut stdin) = child.stdin.take() {
                let mut payload = String::with_capacity(missing.len() * 41);
                for oid in &missing {
                    payload.push_str(oid);
                    payload.push('\n');
                }
                stdin
                    .write_all(payload.as_bytes())
                    .map_err(|e| format!("failed to write OIDs to git stdin: {e}"))?;
            }

            let output = child
                .wait_with_output()
                .map_err(|e| format!("failed waiting for git log metadata: {e}"))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!("git log metadata extraction failed: {stderr}"));
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            for block in stdout.split('\x1e') {
                let block = block.trim_start_matches('\n');
                if block.is_empty() {
                    continue;
                }
                let mut lines = block.lines();
                let Some(oid) = lines.next().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if !missing.contains(oid) {
                    continue;
                }
                let mut counts: BTreeMap<String, u32> = BTreeMap::new();
                for file_line in lines {
                    let path = file_line.trim();
                    if path.is_empty() {
                        continue;
                    }
                    let module = resolver.resolve_path(path);
                    *counts.entry(module).or_insert(0) += 1;
                }
                self.entries.insert(
                    oid.to_string(),
                    CommitFileMeta::from_module_counts(oid.to_string(), counts),
                );
                cold_fetched += 1;
            }

            // Fill any remaining commits (e.g. unreachable or truncated) with empty meta.
            for c in commits {
                self.entries.entry(c.id.clone()).or_insert_with(|| {
                    CommitFileMeta::from_module_counts(c.id.clone(), BTreeMap::new())
                });
            }
        }

        // Propagate module metadata to empty merge commits from their merged-in parents
        // in bottom-up topological order (parents sit below children in `commits`).
        let mut inherited_merges = 0usize;
        for c in commits.iter().rev() {
            let needs_inherit = self
                .entries
                .get(&c.id)
                .map(|m| m.total_files == 0 && c.parent_ids.len() > 1)
                .unwrap_or(false);
            if !needs_inherit {
                continue;
            }
            let mut merged_counts: BTreeMap<String, u32> = BTreeMap::new();
            // Prefer merged-in (second+) parents first so the merge reflects what landed.
            for pid in c.parent_ids.iter().skip(1) {
                if let Some(pmeta) = self.entries.get(pid) {
                    for (m, &cnt) in &pmeta.module_counts {
                        *merged_counts.entry(m.clone()).or_insert(0) += cnt;
                    }
                }
            }
            if merged_counts.is_empty() {
                if let Some(first) = c.parent_ids.first().and_then(|p| self.entries.get(p)) {
                    merged_counts = first.module_counts.clone();
                }
            }
            if !merged_counts.is_empty() {
                self.entries.insert(
                    c.id.clone(),
                    CommitFileMeta::from_module_counts(c.id.clone(), merged_counts),
                );
                inherited_merges += 1;
            }
        }

        let result: Vec<CommitFileMeta> = commits
            .iter()
            .map(|c| {
                self.entries.get(&c.id).cloned().unwrap_or_else(|| {
                    CommitFileMeta::from_module_counts(c.id.clone(), BTreeMap::new())
                })
            })
            .collect();

        let stats = MetadataExtractStats {
            total_commits: commits.len(),
            cache_hits,
            cold_fetched,
            inherited_merges,
            elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            estimated_cache_bytes: self.estimated_bytes(),
        };

        Ok((result, stats))
    }
}

/// Clustering strategy used to build a [`CoarseningHierarchy`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum CoarseningMode {
    /// TopoLayout + Githru CSM without file/module attribute splitting.
    PureTopological,
    /// TopoLayout + Githru CSM + DevMap/directory attribute-based clustering (GrouseFlocks).
    ModuleAware {
        /// Minimum file-locality coherence required to merge adjacent commits/metanodes.
        min_coherence: f64,
    },
}

impl CoarseningMode {
    pub fn module_aware_default() -> Self {
        Self::ModuleAware {
            min_coherence: DEFAULT_MIN_COHERENCE,
        }
    }
}

/// Structural classification of a metanode in the hierarchy.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum MetanodeKind {
    /// Level 0: individual commit.
    Leaf,
    /// Level 1 (pure topological): maximal single-parent, single-child linear stem.
    LinearStem,
    /// Level 1 (module-aware): contiguous stem run sharing a dominant DevMap/directory module.
    ModuleRun,
    /// Level 2: Githru Context-Preserving Squash Merge closed feature-branch bubble.
    MergeBubble,
    /// Level 3: coarsest semantic-zoom phase aggregating compatible adjacent metanodes.
    SubsystemPhase,
}

/// One node in the multi-level metanode hierarchy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metanode {
    pub id: usize,
    pub label: String,
    pub kind: MetanodeKind,
    pub level: u8,
    pub parent_metanode: Option<usize>,
    pub children: Vec<usize>,
    /// Indices into the original `commits` slice, sorted ascending (newest-first).
    pub leaf_indices: Vec<usize>,
    pub commit_count: usize,
    pub dominant_module: String,
    /// Top touched modules/directories with aggregated file-touch counts.
    pub touched_directories: Vec<(String, u32)>,
    /// File-locality coherence in `[0.0, 1.0]`: fraction of file touches in `dominant_module`.
    pub coherence: f64,
    /// Commit-majority coherence in `[0.0, 1.0]`: fraction of commits whose dominant module
    /// equals this metanode's `dominant_module`.
    pub commit_coherence: f64,
    pub min_timestamp: i64,
    pub max_timestamp: i64,
    pub authors: Vec<String>,
    /// Newest commit SHA contained in this metanode.
    pub representative_id: String,
    /// Aggregated module hit counts across all leaf commits in this metanode.
    #[serde(skip)]
    module_counts: BTreeMap<String, u32>,
}

impl Metanode {
    /// Approximate heap memory footprint of this metanode in bytes.
    pub fn estimated_bytes(&self) -> usize {
        let dir_bytes: usize = self
            .touched_directories
            .iter()
            .map(|(k, _)| k.capacity() + std::mem::size_of::<(String, u32)>())
            .sum();
        let author_bytes: usize = self
            .authors
            .iter()
            .map(|a| a.capacity() + std::mem::size_of::<String>())
            .sum();
        let map_bytes: usize = self
            .module_counts
            .keys()
            .map(|k| k.capacity() + std::mem::size_of::<(String, u32)>() + 24)
            .sum();
        std::mem::size_of::<Self>()
            + self.label.capacity()
            + self.dominant_module.capacity()
            + self.representative_id.capacity()
            + self.children.capacity() * std::mem::size_of::<usize>()
            + self.leaf_indices.capacity() * std::mem::size_of::<usize>()
            + dir_bytes
            + author_bytes
            + map_bytes
    }
}

/// Errors returned by steerable cut operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoarseningError {
    UnknownMetanode(usize),
    NotActiveInCut(usize),
    CannotOpenLeaf(usize),
    NoActiveDescendants(usize),
    InvariantViolation(String),
}

impl std::fmt::Display for CoarseningError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownMetanode(id) => write!(f, "unknown metanode id {id}"),
            Self::NotActiveInCut(id) => write!(f, "metanode {id} is not active in the current cut"),
            Self::CannotOpenLeaf(id) => write!(f, "metanode {id} is a leaf and cannot be opened"),
            Self::NoActiveDescendants(id) => {
                write!(
                    f,
                    "metanode {id} has no active descendants in the current cut"
                )
            }
            Self::InvariantViolation(msg) => write!(f, "hierarchy invariant violation: {msg}"),
        }
    }
}

impl std::error::Error for CoarseningError {}

/// Multi-level metanode hierarchy built over a topologically sorted commit window.
#[derive(Debug, Clone)]
pub struct CoarseningHierarchy {
    pub mode: CoarseningMode,
    pub commits: Vec<RawCommitNode>,
    pub metanodes: Vec<Metanode>,
    /// Active metanode IDs at each canonical zoom level `0..=3`.
    pub level_cuts: [Vec<usize>; 4],
    /// In-window parent adjacency (newest -> older indices).
    leaf_parents: Vec<Vec<usize>>,
    /// External / out-of-window parent SHAs per leaf commit (preserved for dangling stubs).
    leaf_external_parents: Vec<Vec<String>>,
    /// Original commit dominant modules (for post-hoc coherence computation even in
    /// `PureTopological` mode when metadata is supplied).
    leaf_dominant_modules: Vec<String>,
}

/// A steerable frontier of active metanodes partitioning all leaf commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchyCut {
    pub active: BTreeSet<usize>,
}

/// One visible node in a projected quotient graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CutNode {
    pub metanode_id: usize,
    pub label: String,
    pub kind: MetanodeKind,
    pub level: u8,
    pub commit_count: usize,
    pub dominant_module: String,
    pub touched_directories: Vec<(String, u32)>,
    pub coherence: f64,
    pub commit_coherence: f64,
    pub min_timestamp: i64,
    pub max_timestamp: i64,
    pub representative_id: String,
    pub parent_metanode_ids: Vec<usize>,
    pub external_parent_ids: Vec<String>,
}

/// Directed inter-metanode edge in a projected quotient graph with exact weight conservation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CutEdge {
    pub from_metanode: usize,
    pub to_metanode: usize,
    /// Exact number of underlying leaf-commit edges crossing from `from_metanode` to `to_metanode`.
    pub weight: usize,
}

/// Projected quotient DAG of a [`HierarchyCut`], topologically sorted newest-first.
#[derive(Debug, Clone)]
pub struct CutGraph {
    pub nodes: Vec<CutNode>,
    pub edges: Vec<CutEdge>,
    /// Total original leaf edges that cross between distinct active metanodes.
    pub conserved_cross_edges: usize,
}

impl CutGraph {
    /// Projects this quotient graph to `RawCommitNode`s so `LaneSolver` can compute exact
    /// lane geometry, row counts, and peak column width directly.
    pub fn to_raw_commit_nodes(&self) -> Vec<RawCommitNode> {
        let mut id_map: HashMap<usize, String> = HashMap::with_capacity(self.nodes.len());
        for node in &self.nodes {
            id_map.insert(node.metanode_id, node.representative_id.clone());
        }
        self.nodes
            .iter()
            .map(|node| {
                let mut parent_ids: Vec<String> = Vec::with_capacity(
                    node.parent_metanode_ids.len() + node.external_parent_ids.len(),
                );
                for &pm in &node.parent_metanode_ids {
                    if let Some(rep) = id_map.get(&pm) {
                        if !parent_ids.contains(rep) {
                            parent_ids.push(rep.clone());
                        }
                    }
                }
                for ext in &node.external_parent_ids {
                    if !parent_ids.contains(ext) {
                        parent_ids.push(ext.clone());
                    }
                }
                RawCommitNode {
                    id: node.representative_id.clone(),
                    parent_ids,
                    timestamp: node.max_timestamp,
                    author_name: node.dominant_module.clone(),
                    author_email: String::new(),
                    summary: node.label.clone(),
                }
            })
            .collect()
    }
}

/// Comparative quality, compression, and memory metrics for a projected cut.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CutMetrics {
    pub original_nodes: usize,
    pub visible_nodes: usize,
    pub node_reduction_pct: f64,
    pub flat_peak_lanes: u32,
    pub cut_peak_lanes: u32,
    pub lane_reduction_pct: f64,
    /// Commit-weighted average file-locality coherence across all active nodes.
    pub weighted_file_coherence: f64,
    /// Commit-weighted average file-locality coherence across multi-commit clusters only.
    pub cluster_only_file_coherence: f64,
    /// Commit-weighted average commit-majority coherence across all active nodes.
    pub weighted_commit_coherence: f64,
    /// Number of multi-commit clusters (`commit_count > 1`) in this cut.
    pub multi_commit_clusters: usize,
    /// Total conserved inter-metanode edges (sum of edge weights).
    pub conserved_cross_edges: usize,
    /// Approximate memory footprint of the hierarchy in bytes.
    pub hierarchy_memory_bytes: usize,
}

/// Builds a [`CoarseningHierarchy`] only when `WAYLODE_RESEARCH_GRAPH_COARSENING=1` is set.
pub fn build_hierarchy_if_enabled(
    commits: &[RawCommitNode],
    metadata: Option<&[CommitFileMeta]>,
    mode: CoarseningMode,
) -> Option<CoarseningHierarchy> {
    if !is_research_coarsening_enabled() {
        return None;
    }
    Some(CoarseningHierarchy::build(commits, metadata, mode))
}

impl CoarseningHierarchy {
    /// Builds a 4-level (`0..=3`) metanode hierarchy over `commits`.
    ///
    /// `metadata`, when provided, must be parallel to `commits` (same length and order).
    /// Even in `CoarseningMode::PureTopological`, passing `metadata` allows computing
    /// honest post-hoc intra-cluster coherence for apples-to-apples benchmarking.
    pub fn build(
        commits: &[RawCommitNode],
        metadata: Option<&[CommitFileMeta]>,
        mode: CoarseningMode,
    ) -> Self {
        let n = commits.len();
        if n == 0 {
            return Self {
                mode,
                commits: Vec::new(),
                metanodes: Vec::new(),
                level_cuts: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
                leaf_parents: Vec::new(),
                leaf_external_parents: Vec::new(),
                leaf_dominant_modules: Vec::new(),
            };
        }

        // First occurrence wins, matching `LaneSolver`'s exact index semantics.
        let mut row_of: HashMap<&str, usize> = HashMap::with_capacity(n);
        for (i, c) in commits.iter().enumerate() {
            if !c.id.is_empty() {
                row_of.entry(c.id.as_str()).or_insert(i);
            }
        }

        let mut leaf_parents: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut leaf_children: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut leaf_external_parents: Vec<Vec<String>> = vec![Vec::new(); n];

        for (i, c) in commits.iter().enumerate() {
            for pid in &c.parent_ids {
                if pid.is_empty() {
                    leaf_external_parents[i].push(pid.clone());
                    continue;
                }
                match row_of.get(pid.as_str()).copied() {
                    Some(prow) if prow > i => {
                        if !leaf_parents[i].contains(&prow) {
                            leaf_parents[i].push(prow);
                            leaf_children[prow].push(i);
                        }
                    }
                    _ => {
                        leaf_external_parents[i].push(pid.clone());
                    }
                }
            }
        }

        // ---- Level 0: Leaf metanodes ----------------------------------------
        let mut metanodes: Vec<Metanode> = Vec::with_capacity(n * 2);
        let mut leaf_dominant_modules: Vec<String> = Vec::with_capacity(n);
        let mut level0_ids: Vec<usize> = Vec::with_capacity(n);

        for (i, c) in commits.iter().enumerate() {
            let counts = metadata
                .and_then(|m| m.get(i))
                .map(|m| m.module_counts.clone())
                .unwrap_or_default();
            let dom = dominant_module_from_counts(&counts);
            let coherence = file_coherence(&counts, &dom);
            let top_dirs = top_directories(&counts);
            leaf_dominant_modules.push(dom.clone());

            let id = metanodes.len();
            metanodes.push(Metanode {
                id,
                label: c.summary.clone(),
                kind: MetanodeKind::Leaf,
                level: 0,
                parent_metanode: None,
                children: Vec::new(),
                leaf_indices: vec![i],
                commit_count: 1,
                dominant_module: dom,
                touched_directories: top_dirs,
                coherence,
                commit_coherence: 1.0,
                min_timestamp: c.timestamp,
                max_timestamp: c.timestamp,
                authors: vec![c.author_name.clone()],
                representative_id: c.id.clone(),
                module_counts: counts,
            });
            level0_ids.push(id);
        }

        // ---- Level 1: Linear stem / module-run clustering -------------------
        let level1_ids = build_level1(
            commits,
            &leaf_parents,
            &leaf_children,
            &leaf_dominant_modules,
            &mut metanodes,
            mode,
        );

        // ---- Level 2: Githru CSM closed merge-fork bubbles ------------------
        let level2_ids = build_level2_bubbles(
            commits,
            &leaf_parents,
            &leaf_dominant_modules,
            &level1_ids,
            &mut metanodes,
            mode,
        );

        // ---- Level 3: Coarsest semantic zoom (acyclicity-verified phases) ---
        let level3_ids = build_level3_phases(
            commits,
            &leaf_parents,
            &leaf_dominant_modules,
            &level2_ids,
            &mut metanodes,
            mode,
        );

        Self {
            mode,
            commits: commits.to_vec(),
            metanodes,
            level_cuts: [level0_ids, level1_ids, level2_ids, level3_ids],
            leaf_parents,
            leaf_external_parents,
            leaf_dominant_modules,
        }
    }

    /// Approximate total heap memory footprint of the hierarchy in bytes.
    pub fn estimated_memory_bytes(&self) -> usize {
        let meta_bytes: usize = self.metanodes.iter().map(Metanode::estimated_bytes).sum();
        let adj_bytes: usize = self
            .leaf_parents
            .iter()
            .map(|v| v.capacity() * std::mem::size_of::<usize>())
            .sum();
        let level_bytes: usize = self
            .level_cuts
            .iter()
            .map(|v| v.capacity() * std::mem::size_of::<usize>())
            .sum();
        std::mem::size_of::<Self>() + meta_bytes + adj_bytes + level_bytes
    }

    /// Returns the canonical cut at semantic zoom level `level` (clamped to `0..=3`).
    pub fn cut_at_level(&self, level: u8) -> HierarchyCut {
        let idx = (level as usize).min(3);
        HierarchyCut {
            active: self.level_cuts[idx].iter().copied().collect(),
        }
    }

    /// Steerable expand: replaces an active non-leaf metanode with its immediate children.
    pub fn open_metanode(
        &self,
        cut: &mut HierarchyCut,
        metanode_id: usize,
    ) -> Result<Vec<usize>, CoarseningError> {
        let node = self
            .metanodes
            .get(metanode_id)
            .ok_or(CoarseningError::UnknownMetanode(metanode_id))?;
        if !cut.active.contains(&metanode_id) {
            return Err(CoarseningError::NotActiveInCut(metanode_id));
        }
        if node.children.is_empty() {
            return Err(CoarseningError::CannotOpenLeaf(metanode_id));
        }
        cut.active.remove(&metanode_id);
        for &child in &node.children {
            cut.active.insert(child);
        }
        Ok(node.children.clone())
    }

    /// Steerable collapse: folds all active descendants of `ancestor_id` back into `ancestor_id`.
    pub fn close_metanode(
        &self,
        cut: &mut HierarchyCut,
        ancestor_id: usize,
    ) -> Result<usize, CoarseningError> {
        if ancestor_id >= self.metanodes.len() {
            return Err(CoarseningError::UnknownMetanode(ancestor_id));
        }
        if cut.active.contains(&ancestor_id) {
            return Ok(0);
        }
        let mut descendants = Vec::new();
        let mut stack = vec![ancestor_id];
        while let Some(curr) = stack.pop() {
            for &child in &self.metanodes[curr].children {
                if cut.active.contains(&child) {
                    descendants.push(child);
                } else {
                    stack.push(child);
                }
            }
        }
        if descendants.is_empty() {
            return Err(CoarseningError::NoActiveDescendants(ancestor_id));
        }
        let collapsed = descendants.len();
        for d in descendants {
            cut.active.remove(&d);
        }
        cut.active.insert(ancestor_id);
        Ok(collapsed)
    }

    /// Drills down into every active metanode touching `module_prefix`, leaving unrelated
    /// subsystems collapsed. Returns the number of metanodes opened.
    pub fn expand_subsystem(&self, cut: &mut HierarchyCut, module_prefix: &str) -> usize {
        let target = normalize_prefix(module_prefix);
        let mut opened = 0usize;
        loop {
            let candidates: Vec<usize> = cut
                .active
                .iter()
                .copied()
                .filter(|&id| {
                    let node = &self.metanodes[id];
                    if node.children.is_empty() {
                        return false;
                    }
                    node.dominant_module.starts_with(&target)
                        || node
                            .touched_directories
                            .iter()
                            .any(|(d, _)| d.starts_with(&target))
                })
                .collect();
            if candidates.is_empty() {
                break;
            }
            for id in candidates {
                if self.open_metanode(cut, id).is_ok() {
                    opened += 1;
                }
            }
        }
        opened
    }

    /// Projects a [`HierarchyCut`] to a topologically ordered quotient DAG (`CutGraph`)
    /// with exact edge-multiplicity conservation.
    pub fn project(&self, cut: &HierarchyCut) -> CutGraph {
        let n = self.commits.len();
        if n == 0 || cut.active.is_empty() {
            return CutGraph {
                nodes: Vec::new(),
                edges: Vec::new(),
                conserved_cross_edges: 0,
            };
        }

        let mut owner_of_leaf: Vec<usize> = vec![usize::MAX; n];
        for &mid in &cut.active {
            for &leaf in &self.metanodes[mid].leaf_indices {
                owner_of_leaf[leaf] = mid;
            }
        }

        // Accumulate inter-metanode edges preserving exact multiplicity and first-parent priority.
        let mut edge_weights: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        let mut ordered_parents: HashMap<usize, Vec<usize>> =
            HashMap::with_capacity(cut.active.len());
        let mut external_parents: HashMap<usize, Vec<String>> = HashMap::new();
        let mut conserved_cross_edges = 0usize;

        for leaf in 0..n {
            let u = owner_of_leaf[leaf];
            if u == usize::MAX {
                continue;
            }
            for &pleaf in &self.leaf_parents[leaf] {
                let v = owner_of_leaf[pleaf];
                if v == usize::MAX || u == v {
                    continue;
                }
                *edge_weights.entry((u, v)).or_insert(0) += 1;
                conserved_cross_edges += 1;
                let entry = ordered_parents.entry(u).or_default();
                if !entry.contains(&v) {
                    entry.push(v);
                }
            }
            for ext in &self.leaf_external_parents[leaf] {
                let entry = external_parents.entry(u).or_default();
                if !entry.contains(ext) {
                    entry.push(ext.clone());
                }
            }
        }

        // Kahn's topological sort with earliest-leaf-row priority queue so temporal
        // newest-first ordering is strictly preserved.
        let mut in_degree: HashMap<usize, usize> = HashMap::with_capacity(cut.active.len());
        let mut out_neighbors: HashMap<usize, Vec<usize>> =
            HashMap::with_capacity(cut.active.len());
        for &mid in &cut.active {
            in_degree.insert(mid, 0);
        }
        for &(u, v) in edge_weights.keys() {
            out_neighbors.entry(u).or_default().push(v);
            *in_degree.entry(v).or_insert(0) += 1;
        }

        let earliest_leaf = |mid: usize| -> usize {
            self.metanodes[mid]
                .leaf_indices
                .first()
                .copied()
                .unwrap_or(usize::MAX)
        };

        let mut ready: BinaryHeap<Reverse<(usize, usize)>> = BinaryHeap::new();
        for (&mid, &deg) in &in_degree {
            if deg == 0 {
                ready.push(Reverse((earliest_leaf(mid), mid)));
            }
        }

        let mut topo_order: Vec<usize> = Vec::with_capacity(cut.active.len());
        while let Some(Reverse((_, u))) = ready.pop() {
            topo_order.push(u);
            if let Some(neighbors) = out_neighbors.get(&u) {
                for &v in neighbors {
                    let deg = in_degree.get_mut(&v).expect("active node in map");
                    *deg -= 1;
                    if *deg == 0 {
                        ready.push(Reverse((earliest_leaf(v), v)));
                    }
                }
            }
        }

        // Fallback if any malformed cycle existed (should never happen; caught by verify_invariants).
        if topo_order.len() < cut.active.len() {
            let seen: HashSet<usize> = topo_order.iter().copied().collect();
            let mut rest: Vec<usize> = cut
                .active
                .iter()
                .copied()
                .filter(|id| !seen.contains(id))
                .collect();
            rest.sort_by_key(|&id| earliest_leaf(id));
            topo_order.extend(rest);
        }

        let nodes: Vec<CutNode> = topo_order
            .into_iter()
            .map(|mid| {
                let m = &self.metanodes[mid];
                CutNode {
                    metanode_id: mid,
                    label: m.label.clone(),
                    kind: m.kind,
                    level: m.level,
                    commit_count: m.commit_count,
                    dominant_module: m.dominant_module.clone(),
                    touched_directories: m.touched_directories.clone(),
                    coherence: m.coherence,
                    commit_coherence: m.commit_coherence,
                    min_timestamp: m.min_timestamp,
                    max_timestamp: m.max_timestamp,
                    representative_id: m.representative_id.clone(),
                    parent_metanode_ids: ordered_parents.remove(&mid).unwrap_or_default(),
                    external_parent_ids: external_parents.remove(&mid).unwrap_or_default(),
                }
            })
            .collect();

        let edges: Vec<CutEdge> = edge_weights
            .into_iter()
            .map(|((from_metanode, to_metanode), weight)| CutEdge {
                from_metanode,
                to_metanode,
                weight,
            })
            .collect();

        CutGraph {
            nodes,
            edges,
            conserved_cross_edges,
        }
    }

    /// Verifies all formal GrouseFlocks / DAG invariants on `cut`:
    /// 1. Complete, disjoint partition of all leaf commits.
    /// 2. Strict DAG topological order (zero cycles; every edge goes strictly downward).
    /// 3. Exact inter-metanode edge-multiplicity conservation.
    pub fn verify_invariants(&self, cut: &HierarchyCut) -> Result<(), CoarseningError> {
        let n = self.commits.len();
        let mut seen_leaves: Vec<Option<usize>> = vec![None; n];

        for &mid in &cut.active {
            let node = self
                .metanodes
                .get(mid)
                .ok_or(CoarseningError::UnknownMetanode(mid))?;
            for &leaf in &node.leaf_indices {
                if leaf >= n {
                    return Err(CoarseningError::InvariantViolation(format!(
                        "metanode {mid} references out-of-bounds leaf {leaf}"
                    )));
                }
                if let Some(prev) = seen_leaves[leaf] {
                    return Err(CoarseningError::InvariantViolation(format!(
                        "leaf {leaf} belongs to both metanode {prev} and metanode {mid}"
                    )));
                }
                seen_leaves[leaf] = Some(mid);
            }
        }

        for (leaf, owner) in seen_leaves.iter().enumerate() {
            if owner.is_none() {
                return Err(CoarseningError::InvariantViolation(format!(
                    "leaf {leaf} is missing from cut"
                )));
            }
        }

        let projected = self.project(cut);
        if projected.nodes.len() != cut.active.len() {
            return Err(CoarseningError::InvariantViolation(format!(
                "projected node count {} != active cut size {}",
                projected.nodes.len(),
                cut.active.len()
            )));
        }

        let mut pos_of: HashMap<usize, usize> = HashMap::with_capacity(projected.nodes.len());
        for (pos, node) in projected.nodes.iter().enumerate() {
            pos_of.insert(node.metanode_id, pos);
        }

        let mut edge_weight_sum = 0usize;
        for edge in &projected.edges {
            let p_from = pos_of[&edge.from_metanode];
            let p_to = pos_of[&edge.to_metanode];
            if p_from >= p_to {
                return Err(CoarseningError::InvariantViolation(format!(
                    "cycle or temporal inversion: edge {} (pos {p_from}) -> {} (pos {p_to})",
                    edge.from_metanode, edge.to_metanode
                )));
            }
            edge_weight_sum += edge.weight;
        }

        // Exact cross-boundary edge count conservation.
        let mut expected_cross = 0usize;
        for (u_leaf, parents) in self.leaf_parents.iter().enumerate() {
            let u_owner = seen_leaves[u_leaf].unwrap();
            for &v_leaf in parents {
                let v_owner = seen_leaves[v_leaf].unwrap();
                if u_owner != v_owner {
                    expected_cross += 1;
                }
            }
        }
        if edge_weight_sum != expected_cross {
            return Err(CoarseningError::InvariantViolation(format!(
                "edge conservation mismatch: projected sum {edge_weight_sum} != expected {expected_cross}"
            )));
        }

        Ok(())
    }

    /// Computes compression, peak-lane, coherence, and memory metrics for `cut`.
    pub fn compute_metrics(
        &self,
        cut: &HierarchyCut,
        flat_rows: &[VisualCommitRow],
        hint: &MainlineHint,
    ) -> CutMetrics {
        let original_nodes = self.commits.len();
        let projected = self.project(cut);
        let visible_nodes = projected.nodes.len();
        let node_reduction_pct = if original_nodes > 0 {
            (1.0 - visible_nodes as f64 / original_nodes as f64) * 100.0
        } else {
            0.0
        };

        let flat_peak_lanes = peak_lanes_of(flat_rows);
        let cut_raw = projected.to_raw_commit_nodes();
        let mut solver = LaneSolver::new(12);
        let cut_rows = solver.solve_with_mainline(&cut_raw, hint);
        let cut_peak_lanes = peak_lanes_of(&cut_rows);
        let lane_reduction_pct = if flat_peak_lanes > 0 {
            (1.0 - cut_peak_lanes as f64 / flat_peak_lanes as f64) * 100.0
        } else {
            0.0
        };

        let mut total_weight = 0usize;
        let mut weighted_file_sum = 0.0f64;
        let mut weighted_commit_sum = 0.0f64;
        let mut cluster_weight = 0usize;
        let mut cluster_file_sum = 0.0f64;
        let mut multi_commit_clusters = 0usize;

        for node in &projected.nodes {
            total_weight += node.commit_count;
            weighted_file_sum += node.coherence * node.commit_count as f64;
            weighted_commit_sum += node.commit_coherence * node.commit_count as f64;
            if node.commit_count > 1 {
                multi_commit_clusters += 1;
                cluster_weight += node.commit_count;
                cluster_file_sum += node.coherence * node.commit_count as f64;
            }
        }

        let weighted_file_coherence = if total_weight > 0 {
            weighted_file_sum / total_weight as f64
        } else {
            1.0
        };
        let weighted_commit_coherence = if total_weight > 0 {
            weighted_commit_sum / total_weight as f64
        } else {
            1.0
        };
        let cluster_only_file_coherence = if cluster_weight > 0 {
            cluster_file_sum / cluster_weight as f64
        } else {
            weighted_file_coherence
        };

        CutMetrics {
            original_nodes,
            visible_nodes,
            node_reduction_pct,
            flat_peak_lanes,
            cut_peak_lanes,
            lane_reduction_pct,
            weighted_file_coherence,
            cluster_only_file_coherence,
            weighted_commit_coherence,
            multi_commit_clusters,
            conserved_cross_edges: projected.conserved_cross_edges,
            hierarchy_memory_bytes: self.estimated_memory_bytes(),
        }
    }
}

/// Peak concurrent lane count across a solved row list (`max(lane, active_lanes) + 1`).
pub fn peak_lanes_of(rows: &[VisualCommitRow]) -> u32 {
    rows.iter()
        .map(|r| {
            let max_active = r.active_lanes.iter().copied().max().unwrap_or(r.lane);
            r.lane.max(max_active) + 1
        })
        .max()
        .unwrap_or(0)
}

fn file_coherence(counts: &BTreeMap<String, u32>, dominant: &str) -> f64 {
    let total: u32 = counts.values().copied().sum();
    if total == 0 {
        return 1.0;
    }
    let dom_hits = counts.get(dominant).copied().unwrap_or(0);
    dom_hits as f64 / total as f64
}

fn top_directories(counts: &BTreeMap<String, u32>) -> Vec<(String, u32)> {
    let mut pairs: Vec<(String, u32)> = counts.iter().map(|(k, &v)| (k.clone(), v)).collect();
    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    pairs.truncate(TOP_DIRECTORIES_LIMIT);
    pairs
}

fn combined_counts(a: &BTreeMap<String, u32>, b: &BTreeMap<String, u32>) -> BTreeMap<String, u32> {
    let mut merged = a.clone();
    for (k, &v) in b {
        *merged.entry(k.clone()).or_insert(0) += v;
    }
    merged
}

fn can_merge_level3_counts(
    a: &BTreeMap<String, u32>,
    b: &BTreeMap<String, u32>,
    mode: CoarseningMode,
) -> bool {
    match mode {
        CoarseningMode::PureTopological => true,
        CoarseningMode::ModuleAware { min_coherence } => {
            if a.is_empty() || b.is_empty() {
                return true;
            }
            let merged = combined_counts(a, b);
            let dom = dominant_module_from_counts(&merged);
            file_coherence(&merged, &dom) >= min_coherence
        }
    }
}

fn can_merge_counts(
    a: &BTreeMap<String, u32>,
    b: &BTreeMap<String, u32>,
    mode: CoarseningMode,
) -> bool {
    match mode {
        CoarseningMode::PureTopological => true,
        CoarseningMode::ModuleAware { min_coherence } => {
            if a.is_empty() || b.is_empty() {
                return true;
            }
            let dom_a = dominant_module_from_counts(a);
            let dom_b = dominant_module_from_counts(b);
            if dom_a != dom_b {
                return false;
            }
            let merged = combined_counts(a, b);
            let dom = dominant_module_from_counts(&merged);
            file_coherence(&merged, &dom) >= min_coherence
        }
    }
}

fn create_aggregate_metanode(
    commits: &[RawCommitNode],
    leaf_dominant_modules: &[String],
    metanodes: &mut Vec<Metanode>,
    children: Vec<usize>,
    kind: MetanodeKind,
    level: u8,
) -> usize {
    let mut leaf_indices: Vec<usize> = Vec::new();
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut authors_set: BTreeSet<String> = BTreeSet::new();
    let mut min_ts = i64::MAX;
    let mut max_ts = i64::MIN;

    for &cid in &children {
        let child = &metanodes[cid];
        leaf_indices.extend_from_slice(&child.leaf_indices);
        for (m, &cnt) in &child.module_counts {
            *counts.entry(m.clone()).or_insert(0) += cnt;
        }
        for a in &child.authors {
            authors_set.insert(a.clone());
        }
        min_ts = min_ts.min(child.min_timestamp);
        max_ts = max_ts.max(child.max_timestamp);
    }
    leaf_indices.sort_unstable();
    leaf_indices.dedup();

    let commit_count = leaf_indices.len();
    let dominant_module = dominant_module_from_counts(&counts);
    let coherence = file_coherence(&counts, &dominant_module);
    let matching_commits = leaf_indices
        .iter()
        .filter(|&&idx| {
            let dm = &leaf_dominant_modules[idx];
            dm == &dominant_module || dm == "<unattributed>"
        })
        .count();
    let commit_coherence = if commit_count > 0 {
        matching_commits as f64 / commit_count as f64
    } else {
        1.0
    };
    let top_dirs = top_directories(&counts);
    let representative_id = commits[leaf_indices[0]].id.clone();
    let kind_tag = match kind {
        MetanodeKind::Leaf => "commit",
        MetanodeKind::LinearStem => "stem",
        MetanodeKind::ModuleRun => "module-run",
        MetanodeKind::MergeBubble => "bubble",
        MetanodeKind::SubsystemPhase => "phase",
    };
    let label = format!("{dominant_module} ({commit_count} commits, {kind_tag})");

    let new_id = metanodes.len();
    for &cid in &children {
        metanodes[cid].parent_metanode = Some(new_id);
    }

    metanodes.push(Metanode {
        id: new_id,
        label,
        kind,
        level,
        parent_metanode: None,
        children,
        leaf_indices,
        commit_count,
        dominant_module,
        touched_directories: top_dirs,
        coherence,
        commit_coherence,
        min_timestamp: if min_ts == i64::MAX { 0 } else { min_ts },
        max_timestamp: if max_ts == i64::MIN { 0 } else { max_ts },
        authors: authors_set.into_iter().collect(),
        representative_id,
        module_counts: counts,
    });
    new_id
}

/// Level 1: Groups contiguous single-parent / single-child linear stem chains.
///
/// Every edge `(u -> v)` absorbed into a Level 1 metanode satisfies
/// `parents[u].len() == 1 && children[v].len() == 1`, so each group is a strict
/// linear path with no internal forks or merges — unconditionally convex and acyclic.
fn build_level1(
    commits: &[RawCommitNode],
    leaf_parents: &[Vec<usize>],
    leaf_children: &[Vec<usize>],
    leaf_dominant_modules: &[String],
    metanodes: &mut Vec<Metanode>,
    mode: CoarseningMode,
) -> Vec<usize> {
    let n = commits.len();
    let mut visited = vec![false; n];
    let mut level1_cut: Vec<usize> = Vec::new();
    let kind = match mode {
        CoarseningMode::PureTopological => MetanodeKind::LinearStem,
        CoarseningMode::ModuleAware { .. } => MetanodeKind::ModuleRun,
    };

    for start in 0..n {
        if visited[start] {
            continue;
        }
        // Only start a maximal linear chain from a node that is NOT the linear
        // continuation of a single child above it (or whose child was already processed).
        let mut chain = vec![start];
        visited[start] = true;
        let mut curr = start;
        let mut acc_counts = metanodes[curr].module_counts.clone();

        while leaf_parents[curr].len() == 1 {
            let next = leaf_parents[curr][0];
            if visited[next] || leaf_children[next].len() != 1 {
                break;
            }
            if !can_merge_counts(&acc_counts, &metanodes[next].module_counts, mode) {
                break;
            }
            acc_counts = combined_counts(&acc_counts, &metanodes[next].module_counts);
            chain.push(next);
            visited[next] = true;
            curr = next;
        }

        if chain.len() == 1 {
            level1_cut.push(chain[0]);
        } else {
            let agg = create_aggregate_metanode(
                commits,
                leaf_dominant_modules,
                metanodes,
                chain,
                kind,
                1,
            );
            level1_cut.push(agg);
        }
    }

    level1_cut
}

/// Helper quotient adjacency over an active cut of metanodes.
struct QuotientDag {
    parents: HashMap<usize, Vec<usize>>,
    children: HashMap<usize, Vec<usize>>,
}

fn build_quotient_dag(
    leaf_parents: &[Vec<usize>],
    metanodes: &[Metanode],
    active: &[usize],
) -> QuotientDag {
    let n = leaf_parents.len();
    let mut owner: Vec<usize> = vec![usize::MAX; n];
    for &mid in active {
        for &leaf in &metanodes[mid].leaf_indices {
            owner[leaf] = mid;
        }
    }
    let mut parents: HashMap<usize, Vec<usize>> = HashMap::with_capacity(active.len());
    let mut children: HashMap<usize, Vec<usize>> = HashMap::with_capacity(active.len());
    for &mid in active {
        parents.insert(mid, Vec::new());
        children.insert(mid, Vec::new());
    }
    for (u_leaf, ps) in leaf_parents.iter().enumerate() {
        let u = owner[u_leaf];
        if u == usize::MAX {
            continue;
        }
        for &v_leaf in ps {
            let v = owner[v_leaf];
            if v == usize::MAX || u == v {
                continue;
            }
            let p_list = parents.entry(u).or_default();
            if !p_list.contains(&v) {
                p_list.push(v);
                children.entry(v).or_default().push(u);
            }
        }
    }
    QuotientDag { parents, children }
}

/// Level 2: Githru Context-Preserving Squash Merge (CSM) closed feature-branch bubbles.
///
/// For each merge metanode `m`, probes its merged-in side parents (`parents[1..]`) to
/// find closed hammocks `B` where every incoming edge to any node in `B` originates
/// inside `B ∪ {m}`. Collapsing `{m} ∪ B` (or `B` alone when `m` belongs to a different
/// module in `ModuleAware` mode) is strictly convexity- and acyclicity-preserving.
fn build_level2_bubbles(
    commits: &[RawCommitNode],
    leaf_parents: &[Vec<usize>],
    leaf_dominant_modules: &[String],
    level1_cut: &[usize],
    metanodes: &mut Vec<Metanode>,
    mode: CoarseningMode,
) -> Vec<usize> {
    let q = build_quotient_dag(leaf_parents, metanodes, level1_cut);
    let mut claimed: HashSet<usize> = HashSet::new();
    let mut new_cut: Vec<usize> = Vec::new();
    let mut created_groups: Vec<Vec<usize>> = Vec::new();

    for &m in level1_cut {
        if claimed.contains(&m) {
            continue;
        }
        let Some(m_parents) = q.parents.get(&m) else {
            continue;
        };
        if m_parents.len() < 2 {
            continue;
        }

        // Collect closed side-branch nodes reachable from merged-in parents (`m_parents[1..]`).
        // A node `x` can join the bubble `B` only if ALL of its children (incoming edges)
        // are already inside `B ∪ {m}` and `x` is not `m`'s first parent `p0`.
        let p0 = m_parents[0];
        let mut bubble: Vec<usize> = Vec::new();
        let mut in_bubble: HashSet<usize> = HashSet::new();
        let mut queue: VecDeque<usize> = VecDeque::new();

        for &sp in m_parents.iter().skip(1) {
            if sp != p0 && !claimed.contains(&sp) {
                queue.push_back(sp);
            }
        }

        while let Some(cand) = queue.pop_front() {
            if bubble.len() >= MAX_BUBBLE_PROBE_NODES {
                break;
            }
            if cand == p0 || claimed.contains(&cand) || in_bubble.contains(&cand) {
                continue;
            }
            let Some(c_children) = q.children.get(&cand) else {
                continue;
            };
            let all_incoming_inside = c_children
                .iter()
                .all(|&ch| ch == m || in_bubble.contains(&ch));
            if !all_incoming_inside {
                continue;
            }
            in_bubble.insert(cand);
            bubble.push(cand);
            if let Some(c_parents) = q.parents.get(&cand) {
                for &cp in c_parents {
                    if cp != p0 && !claimed.contains(&cp) && !in_bubble.contains(&cp) {
                        queue.push_back(cp);
                    }
                }
            }
        }

        if bubble.is_empty() {
            continue;
        }

        // Check if absorbing `{m} ∪ bubble` is compatible under `mode` AND acyclic
        // (acyclic iff no node in `bubble` can reach `p0` through an external path back to `bubble`,
        // which is impossible because all incoming edges to `bubble` come from `bubble ∪ {m}`).
        // Also check that `p0` is NOT reachable from `m` via `p0` into `bubble` — already guaranteed
        // because `all_incoming_inside` excludes `p0`!
        let mut with_merge_counts = metanodes[m].module_counts.clone();
        let mut bubble_counts: BTreeMap<String, u32> = BTreeMap::new();
        for &b in &bubble {
            bubble_counts = combined_counts(&bubble_counts, &metanodes[b].module_counts);
            with_merge_counts = combined_counts(&with_merge_counts, &metanodes[b].module_counts);
        }

        let merge_ok = match mode {
            CoarseningMode::PureTopological => true,
            CoarseningMode::ModuleAware { min_coherence } => {
                let dom = dominant_module_from_counts(&with_merge_counts);
                file_coherence(&with_merge_counts, &dom) >= min_coherence
            }
        };

        if merge_ok {
            let mut group = Vec::with_capacity(bubble.len() + 1);
            group.push(m);
            group.extend(bubble.iter().copied());
            for &id in &group {
                claimed.insert(id);
            }
            created_groups.push(group);
        } else if bubble.len() >= 2 {
            let bubble_ok = match mode {
                CoarseningMode::PureTopological => true,
                CoarseningMode::ModuleAware { min_coherence } => {
                    let dom = dominant_module_from_counts(&bubble_counts);
                    file_coherence(&bubble_counts, &dom) >= min_coherence
                }
            };
            if bubble_ok {
                for &id in &bubble {
                    claimed.insert(id);
                }
                created_groups.push(bubble);
            }
        }
    }

    for &id in level1_cut {
        if !claimed.contains(&id) {
            new_cut.push(id);
        }
    }
    for group in created_groups {
        let agg = create_aggregate_metanode(
            commits,
            leaf_dominant_modules,
            metanodes,
            group,
            MetanodeKind::MergeBubble,
            2,
        );
        new_cut.push(agg);
    }
    new_cut
}

/// Level 3: Coarsest semantic zoom (`MetanodeKind::SubsystemPhase`).
///
/// Contracts compatible cover edges `(u -> v)` in the Level 2 quotient DAG.
/// An edge `(u -> v)` is a **cover edge** iff there is NO alternate directed path
/// from `u` to `v` of length >= 2; contracting a cover edge is mathematically
/// guaranteed to keep the quotient DAG acyclic.
fn build_level3_phases(
    commits: &[RawCommitNode],
    leaf_parents: &[Vec<usize>],
    leaf_dominant_modules: &[String],
    level2_cut: &[usize],
    metanodes: &mut Vec<Metanode>,
    mode: CoarseningMode,
) -> Vec<usize> {
    if level2_cut.len() <= 1 {
        return level2_cut.to_vec();
    }

    let q = build_quotient_dag(leaf_parents, metanodes, level2_cut);

    // Maintain a live mutable quotient graph of cluster slots `0..k`, where each slot
    // starts as one Level 2 metanode and accumulates merged Level 2 children.
    let k = level2_cut.len();
    let mut id_to_slot: HashMap<usize, usize> = HashMap::with_capacity(k);
    for (slot, &mid) in level2_cut.iter().enumerate() {
        id_to_slot.insert(mid, slot);
    }

    let mut alive: Vec<bool> = vec![true; k];
    let mut members: Vec<Vec<usize>> = level2_cut.iter().map(|&id| vec![id]).collect();
    let mut counts: Vec<BTreeMap<String, u32>> = level2_cut
        .iter()
        .map(|&id| metanodes[id].module_counts.clone())
        .collect();
    let mut earliest_row: Vec<usize> = level2_cut
        .iter()
        .map(|&id| metanodes[id].leaf_indices[0])
        .collect();
    let mut latest_row: Vec<usize> = level2_cut
        .iter()
        .map(|&id| *metanodes[id].leaf_indices.last().unwrap_or(&0))
        .collect();

    let mut parents: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); k];
    let mut children: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); k];
    for (&u_mid, ps) in &q.parents {
        let u = id_to_slot[&u_mid];
        for &v_mid in ps {
            let v = id_to_slot[&v_mid];
            if u != v {
                parents[u].insert(v);
                children[v].insert(u);
            }
        }
    }

    // Order slots newest-first by earliest leaf row for deterministic contraction sweeps.
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by_key(|&s| (earliest_row[s], s));

    // Cap per-phase leaf count in PureTopological so Level 3 doesn't collapse an entire
    // 5,000-commit linear history into 1 single unreadable node, while still achieving
    // high compression (>= 80-95%). In ModuleAware mode, module boundaries naturally
    // segment phases; we cap at 256 commits per phase for usability.
    let max_phase_leaves: usize = match mode {
        CoarseningMode::PureTopological => 64,
        CoarseningMode::ModuleAware { .. } => 256,
    };
    let mut leaf_counts: Vec<usize> = level2_cut
        .iter()
        .map(|&id| metanodes[id].commit_count)
        .collect();

    // Perform up to 4 contraction sweeps until convergence.
    for _pass in 0..4 {
        let mut changed = false;
        for &u in &order {
            if !alive[u] {
                continue;
            }
            // Prefer contracting `u` into one of its parents `v` (first-parent / closest row).
            let mut cand_parents: Vec<usize> = parents[u].iter().copied().collect();
            cand_parents.sort_by_key(|&v| (earliest_row[v], v));

            for v in cand_parents {
                if !alive[v] || u == v {
                    continue;
                }
                if leaf_counts[u] + leaf_counts[v] > max_phase_leaves {
                    continue;
                }
                if !can_merge_level3_counts(&counts[u], &counts[v], mode) {
                    continue;
                }
                // Acyclicity-preserving check: there must be NO alternate path from `u` to `v`
                // of length >= 2 (i.e. `v` is not reachable from any other parent `w != v` of `u`).
                if has_alternate_path(u, v, &parents, &latest_row) {
                    continue;
                }

                // Contract `v` into `u`!
                alive[v] = false;
                let v_members = std::mem::take(&mut members[v]);
                members[u].extend(v_members);
                counts[u] = combined_counts(&counts[u], &counts[v]);
                leaf_counts[u] += leaf_counts[v];
                earliest_row[u] = earliest_row[u].min(earliest_row[v]);
                latest_row[u] = latest_row[u].max(latest_row[v]);

                // Rewire edges: remove `u -> v`, redirect all `v`'s parents and children to `u`.
                parents[u].remove(&v);
                children[v].remove(&u);

                let v_parents: Vec<usize> = std::mem::take(&mut parents[v]).into_iter().collect();
                for vp in v_parents {
                    children[vp].remove(&v);
                    if vp != u {
                        parents[u].insert(vp);
                        children[vp].insert(u);
                    }
                }

                let v_children: Vec<usize> = std::mem::take(&mut children[v]).into_iter().collect();
                for vc in v_children {
                    parents[vc].remove(&v);
                    if vc != u {
                        parents[vc].insert(u);
                        children[u].insert(vc);
                    }
                }

                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }

    let mut level3_cut = Vec::new();
    for slot in 0..k {
        if !alive[slot] {
            continue;
        }
        if members[slot].len() == 1 {
            level3_cut.push(members[slot][0]);
        } else {
            let group = std::mem::take(&mut members[slot]);
            let agg = create_aggregate_metanode(
                commits,
                leaf_dominant_modules,
                metanodes,
                group,
                MetanodeKind::SubsystemPhase,
                3,
            );
            level3_cut.push(agg);
        }
    }
    level3_cut
}

/// Returns `true` if `v` is reachable from `u` via a directed path of length >= 2.
///
/// Prunes any branch whose `earliest` cannot reach `v` (using `latest_row` upper bound
/// is NOT valid after contractions can span rows, so we perform a clean BFS with a
/// visited set; bounded by reachable DAG slice).
fn has_alternate_path(
    u: usize,
    v: usize,
    parents: &[BTreeSet<usize>],
    _latest_row: &[usize],
) -> bool {
    let mut visited: HashSet<usize> = HashSet::new();
    let mut queue: VecDeque<usize> = VecDeque::new();
    for &w in &parents[u] {
        if w != v && visited.insert(w) {
            queue.push_back(w);
        }
    }
    while let Some(curr) = queue.pop_front() {
        for &next in &parents[curr] {
            if next == v {
                return true;
            }
            if visited.insert(next) {
                queue.push_back(next);
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devmap::repo_map::RepoMapSubsystem;

    fn commit(id: &str, parents: &[&str], ts: i64, author: &str) -> RawCommitNode {
        RawCommitNode {
            id: id.to_string(),
            parent_ids: parents.iter().map(|s| s.to_string()).collect(),
            timestamp: ts,
            author_name: author.to_string(),
            author_email: format!("{author}@example.com"),
            summary: format!("commit {id}"),
        }
    }

    fn meta(id: &str, paths: &[&str], resolver: &ModuleResolver) -> CommitFileMeta {
        let owned: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        CommitFileMeta::from_paths(id.to_string(), &owned, resolver)
    }

    #[test]
    fn module_resolver_prefers_devmap_longest_prefix_and_falls_back_to_directories() {
        let doc = RepoMapDocument {
            subsystems: vec![
                RepoMapSubsystem {
                    area: "src-tauri/src".to_string(),
                    ..Default::default()
                },
                RepoMapSubsystem {
                    area: "src-tauri/src/graph".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let resolver = ModuleResolver::from_repo_map(Some(&doc));
        assert_eq!(
            resolver.resolve_path("src-tauri/src/graph/lane_solver.rs"),
            "src-tauri/src/graph"
        );
        assert_eq!(
            resolver.resolve_path("src-tauri/src/commands/commit_graph.rs"),
            "src-tauri/src"
        );
        assert_eq!(
            resolver.resolve_path("src/lib/canvas/GraphRenderer.ts"),
            "src/lib/canvas"
        );
        assert_eq!(resolver.resolve_path("README.md"), "<root>");
    }

    #[test]
    fn linear_stem_splits_by_module_in_module_aware_mode() {
        let resolver = ModuleResolver::new();
        let commits = vec![
            commit("c6", &["c5"], 600, "agent-a"),
            commit("c5", &["c4"], 500, "agent-a"),
            commit("c4", &["c3"], 400, "agent-a"),
            commit("c3", &["c2"], 300, "agent-b"),
            commit("c2", &["c1"], 200, "agent-b"),
            commit("c1", &[], 100, "agent-b"),
        ];
        let metas = vec![
            meta("c6", &["src-tauri/src/graph/a.rs"], &resolver),
            meta("c5", &["src-tauri/src/graph/b.rs"], &resolver),
            meta("c4", &["src-tauri/src/graph/c.rs"], &resolver),
            meta("c3", &["src/lib/canvas/x.ts"], &resolver),
            meta("c2", &["src/lib/canvas/y.ts"], &resolver),
            meta("c1", &["src/lib/canvas/z.ts"], &resolver),
        ];

        let topo =
            CoarseningHierarchy::build(&commits, Some(&metas), CoarseningMode::PureTopological);
        let mod_aware = CoarseningHierarchy::build(
            &commits,
            Some(&metas),
            CoarseningMode::module_aware_default(),
        );

        // Pure topological collapses all 6 into 1 linear stem (coherence 0.50).
        let topo_l1 = topo.cut_at_level(1);
        topo.verify_invariants(&topo_l1).expect("topo L1 valid");
        assert_eq!(topo_l1.active.len(), 1);
        let topo_proj = topo.project(&topo_l1);
        assert!((topo_proj.nodes[0].coherence - 0.5).abs() < 1e-9);

        // Module-aware splits into 2 coherent clusters (3 commits each, coherence 1.0).
        let mod_l1 = mod_aware.cut_at_level(1);
        mod_aware.verify_invariants(&mod_l1).expect("mod L1 valid");
        assert_eq!(mod_l1.active.len(), 2);
        let mod_proj = mod_aware.project(&mod_l1);
        assert_eq!(mod_proj.nodes[0].dominant_module, "src-tauri/src/graph");
        assert_eq!(mod_proj.nodes[1].dominant_module, "src/lib/canvas");
        assert!((mod_proj.nodes[0].coherence - 1.0).abs() < 1e-9);
        assert!((mod_proj.nodes[1].coherence - 1.0).abs() < 1e-9);
    }

    #[test]
    fn multi_agent_bubbles_and_steerable_subsystem_drilldown_preserve_invariants() {
        let resolver = ModuleResolver::new();
        // Mainline with two closed feature-branch bubbles:
        // m2 (merges canvas branch f2->f1) -> m1 (merges graph branch g2->g1) -> root
        let commits = vec![
            commit("m2", &["m1", "f2"], 700, "agent-canvas"),
            commit("f2", &["f1"], 650, "agent-canvas"),
            commit("f1", &["m1"], 600, "agent-canvas"),
            commit("m1", &["root", "g2"], 500, "agent-graph"),
            commit("g2", &["g1"], 450, "agent-graph"),
            commit("g1", &["root"], 400, "agent-graph"),
            commit("root", &[], 100, "maintainer"),
        ];
        let metas = vec![
            meta("m2", &["src/lib/canvas/merge.ts"], &resolver),
            meta("f2", &["src/lib/canvas/render.ts"], &resolver),
            meta("f1", &["src/lib/canvas/layout.ts"], &resolver),
            meta("m1", &["src-tauri/src/graph/merge.rs"], &resolver),
            meta("g2", &["src-tauri/src/graph/solver.rs"], &resolver),
            meta("g1", &["src-tauri/src/graph/mod.rs"], &resolver),
            meta("root", &["README.md"], &resolver),
        ];

        let h = CoarseningHierarchy::build(
            &commits,
            Some(&metas),
            CoarseningMode::module_aware_default(),
        );
        for level in 0..=3 {
            let cut = h.cut_at_level(level);
            h.verify_invariants(&cut)
                .unwrap_or_else(|e| panic!("level {level} invariant failed: {e}"));
        }

        // Start at Level 2 (bubbles collapsed): should be 3 nodes (canvas bubble, graph bubble, root).
        let mut cut = h.cut_at_level(2);
        assert_eq!(cut.active.len(), 3);

        // User drills into only `src-tauri/src/graph`, leaving `src/lib/canvas` collapsed.
        let opened = h.expand_subsystem(&mut cut, "src-tauri/src/graph");
        assert!(opened >= 1);
        h.verify_invariants(&cut)
            .expect("post-drilldown invariants");

        let proj = h.project(&cut);
        // Canvas bubble should still be collapsed (commit_count == 3), graph commits expanded (1 each).
        assert!(proj
            .nodes
            .iter()
            .any(|n| n.dominant_module == "src/lib/canvas" && n.commit_count == 3));
        let graph_leaves = proj
            .nodes
            .iter()
            .filter(|n| n.dominant_module == "src-tauri/src/graph" && n.commit_count == 1)
            .count();
        assert_eq!(graph_leaves, 3);

        // Close the graph bubble back and confirm round-trip to 3 active nodes.
        let graph_bubble_id = h.level_cuts[2]
            .iter()
            .copied()
            .find(|&id| h.metanodes[id].dominant_module == "src-tauri/src/graph")
            .expect("graph bubble exists at L2");
        let collapsed = h
            .close_metanode(&mut cut, graph_bubble_id)
            .expect("close graph bubble");
        assert!(collapsed >= 2);
        assert_eq!(cut.active.len(), 3);
        h.verify_invariants(&cut).expect("post-close invariants");
    }

    #[test]
    fn non_convex_merge_with_external_branch_never_creates_cycle() {
        // External branch `ext` branches off `b1` inside a merge bubble `m -> [p0, b2 -> b1 -> root]`,
        // AND `ext` is above `m`. Absorbing `b1` into `m` would create a cycle `ext -> m -> ...`
        // if `m` had an edge from `ext`. Verify invariants hold at all levels!
        let commits = vec![
            commit("top", &["ext", "m"], 900, "dev"),
            commit("ext", &["b1"], 800, "dev"),
            commit("m", &["p0", "b2"], 700, "dev"),
            commit("b2", &["b1"], 600, "dev"),
            commit("b1", &["root"], 500, "dev"),
            commit("p0", &["root"], 400, "dev"),
            commit("root", &[], 100, "dev"),
        ];

        for mode in [
            CoarseningMode::PureTopological,
            CoarseningMode::module_aware_default(),
        ] {
            let h = CoarseningHierarchy::build(&commits, None, mode);
            for level in 0..=3 {
                let cut = h.cut_at_level(level);
                h.verify_invariants(&cut)
                    .unwrap_or_else(|e| panic!("mode {mode:?} level {level} failed: {e}"));
            }
        }
    }

    #[test]
    fn runtime_env_gate_disables_prototype_when_unset() {
        let commits = vec![
            commit("c2", &["c1"], 200, "dev"),
            commit("c1", &[], 100, "dev"),
        ];
        // In test environment WAYLODE_RESEARCH_GRAPH_COARSENING is unset by default.
        if std::env::var(RESEARCH_GRAPH_COARSENING_ENV).is_err() {
            assert!(!is_research_coarsening_enabled());
            assert!(build_hierarchy_if_enabled(
                &commits,
                None,
                CoarseningMode::module_aware_default()
            )
            .is_none());
        }
    }
}
