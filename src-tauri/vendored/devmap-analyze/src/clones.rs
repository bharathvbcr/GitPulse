//! Duplicate-body detection over the signatures stamped at extraction time.
//!
//! Grouping is a join on a hash, so the cost is one pass over the symbols. The
//! judgement is all in what gets grouped and what gets reported:
//!
//! - **Type-1 (`Exact`)** — identical code, modulo formatting and comments. Any
//!   kind with a comparable body qualifies.
//! - **Type-2 (`Structural`)** — the same shape under renaming. Restricted to
//!   callables, because a type declaration's "shape" is only its field count
//!   and arity. Measured on a 651-file Go repository, `Struct` symbols were 107
//!   of 506 structural group members: a fifth of the report was "these two
//!   structs both have four fields".
//!
//! A structural group whose members are all byte-identical says nothing the
//! exact report has not already said, so it is dropped rather than duplicated.

use devmap_extract::model::{Extraction, SymbolKind, SHINGLE_SKETCH_LEN};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::OnceLock;

/// Maps from signatures and candidate places. Grouping looks up a dozen of
/// these for each candidate, and with the standard hasher that is most of what
/// a clone query does.
type SignatureMap<K, V> = HashMap<K, V, SignatureState>;
type SignatureSet<K> = HashSet<K, SignatureState>;

/// Hashes integers by folded multiplication, under a key drawn once a process
/// so that source text cannot be written to collide.
#[derive(Debug, Clone, Copy)]
struct SignatureState([u64; 2]);

impl Default for SignatureState {
    fn default() -> Self {
        static KEY: OnceLock<[u64; 2]> = OnceLock::new();
        Self(*KEY.get_or_init(|| {
            let random = RandomState::new();
            // Odd, so that multiplying by it loses nothing.
            [random.hash_one(0u8), random.hash_one(1u8) | 1]
        }))
    }
}

impl BuildHasher for SignatureState {
    type Hasher = SignatureHasher;

    fn build_hasher(&self) -> SignatureHasher {
        SignatureHasher {
            state: self.0[0],
            key: self.0[1],
        }
    }
}

struct SignatureHasher {
    state: u64,
    key: u64,
}

impl Hasher for SignatureHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
        self.write_u64(bytes.len() as u64);
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.write_u64(u64::from(value));
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        let product = u128::from(self.state ^ value) * u128::from(self.key);
        self.state = (product as u64 ^ (product >> 64) as u64).wrapping_add(self.key);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.state
    }
}

/// Members listed per group.
///
/// This bounds one *item*, which is the only cap this layer applies. Grouping
/// itself is not truncated: the query layer already has a token budget that
/// reports exactly what it withheld, and a second cap here would mean two
/// numbers describing the same cut — the arrangement where a reader adds them,
/// or trusts the smaller one, and is wrong either way. A tree with thousands of
/// duplications gets thousands of groups, and the budget decides how many of
/// them a given caller sees.
pub const MAX_GROUP_MEMBERS: usize = 32;

/// Default minimum AST shingle Jaccard similarity for Type-3 (`Near`) clone
/// groups. Strict enough to suppress unrelated functions sharing boilerplate
/// control flow while catching single-statement edits in loops and functions.
pub const DEFAULT_NEAR_MIN_SIMILARITY: f32 = 0.80;

const LSH_BANDS: usize = 8;
const LSH_ROWS: usize = SHINGLE_SKETCH_LEN / LSH_BANDS;
pub const MAX_LSH_BUCKET: usize = 256;

const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CloneKind {
    /// The same code: node kinds and leaf text both match.
    Exact,
    /// The same shape: node kinds match, names and literals differ.
    Structural,
    /// Near-duplicate (Type-3): high AST shingle Jaccard similarity despite
    /// small statement-level edits.
    Near,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CloneGranularity {
    /// Whole-symbol clone groups only (default).
    #[default]
    Symbols,
    /// Sub-function compound AST block clone groups only (with whole-symbol
    /// overlap subsumption applied).
    Blocks,
    /// Both whole-symbol and non-subsumed sub-function block clone groups.
    All,
}

#[derive(Debug, Clone, Copy)]
pub struct CloneGroupOptions<'a> {
    pub min_similarity: f32,
    pub include_near: bool,
    pub cross_file_only: bool,
    pub under: &'a [&'a str],
}

impl Default for CloneGroupOptions<'_> {
    fn default() -> Self {
        Self {
            min_similarity: DEFAULT_NEAR_MIN_SIMILARITY,
            include_near: true,
            cross_file_only: false,
            under: &[],
        }
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneMember {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub file_path: String,
    pub symbol_name: String,
    pub qualified_name: String,
    pub span_start: usize,
    pub span_end: usize,
    #[serde(skip)]
    pub nodes: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_block: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneGroup {
    pub kind: CloneKind,
    /// The hash the members share. Stable across builds for unchanged code, so
    /// a caller can track one duplication over time.
    pub signature: u64,
    /// Smallest body in the group, in non-comment parse nodes. The weight
    /// behind the finding: 500 nodes shared is evidence, 32 is a coincidence.
    pub min_nodes: u32,
    /// Distinct repository namespaces across all members (computed before
    /// [`MAX_GROUP_MEMBERS`] truncation). Zero when candidates carry no
    /// repository namespace (single-repo queries).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub repo_count: usize,
    pub members: Vec<CloneMember>,
    /// Members beyond [`MAX_GROUP_MEMBERS`], or 0 when the list is complete.
    #[serde(default)]
    pub members_omitted: usize,
    /// Verified AST shingle Jaccard similarity (`Some(1.0)` for [`CloneKind::Exact`],
    /// true minimum pairwise Jaccard similarity for [`CloneKind::Near`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f32>,
    /// Calibrated confidence score in `[0.0, 1.0]` derived from clone kind,
    /// verified similarity, and `min_nodes`.
    #[serde(default)]
    pub confidence: f32,
    /// Whether this group describes duplicated sub-function AST blocks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_block: bool,
    /// Present only in baseline delta mode (`--delta`), classifying newly
    /// created (`new`) or member-expanded (`expanded`) clone groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_status: Option<crate::model::DeltaStatus>,
}

/// Calibrate clone-group confidence in `[0.0, 1.0]` from clone kind, verified
/// similarity, and smallest member size (`min_nodes`).
pub fn clone_group_confidence(kind: CloneKind, similarity: Option<f32>, min_nodes: u32) -> f32 {
    let size_factor: f32 = if min_nodes >= 120 {
        1.00
    } else if min_nodes >= 60 {
        0.95
    } else if min_nodes >= 32 {
        0.90
    } else if min_nodes >= 16 {
        0.80
    } else {
        0.65
    };
    let raw = match kind {
        CloneKind::Exact => 1.00 * size_factor,
        CloneKind::Structural => 0.85 * size_factor,
        CloneKind::Near => {
            let sim = similarity.unwrap_or(0.0).clamp(0.0, 1.0);
            0.80 * sim * size_factor
        }
    };
    ((raw.clamp(0.0, 1.0)) * 10_000.0).round() / 10_000.0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CloneSummary {
    pub groups: Vec<CloneGroup>,
    /// Symbols that carried a body signature — the denominator this report is
    /// over. Without it "no clones" is unreadable: it could mean a clean tree
    /// or a tree nothing was signed in.
    pub signed_symbols: usize,
    /// Symbols with no signature: below the size floor, a kind with no
    /// comparable body, or a file no grammar parsed.
    pub unsigned_symbols: usize,
    /// Number of LSH band buckets skipped because they exceeded [`MAX_LSH_BUCKET`].
    #[serde(default)]
    pub lsh_buckets_skipped: usize,
    /// Number of distinct candidates belonging to at least one skipped LSH bucket.
    #[serde(default)]
    pub lsh_candidates_affected: usize,
    /// True when at least one LSH bucket exceeded [`MAX_LSH_BUCKET`], indicating
    /// near-clone detection may have missed pairs inside oversized buckets.
    #[serde(default)]
    pub lsh_incomplete: bool,
}

/// What a generation records about duplication: the denominator only.
///
/// The groups themselves are *not* persisted. They are derivable from the three
/// signature columns on the symbol table by the grouping below, so storing them
/// too would put a second copy of the same fact in the database — one that goes
/// stale, and one that had to be truncated to fit. Measured on this workspace a
/// full listing is 496 groups; a persisted copy capped at
/// [`MAX_CLONE_GROUPS`] would have silently dropped 296 of them.
///
/// The coverage counts are kept because they are *not* derivable after the
/// fact: a symbol with no signature leaves no row saying why, and without these
/// two numbers an empty clone report cannot be told from an unexamined tree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneCoverage {
    pub signed_symbols: usize,
    pub unsigned_symbols: usize,
}

/// One symbol or sub-function AST block considered for duplication.
///
/// Owned rather than borrowed because the two producers are a live extraction
/// pass and a SQL row set, and only one of them has anything to borrow from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneCandidate {
    /// Optional repository namespace for multi-repo federated grouping.
    /// `None` for single-repository queries.
    pub repo: Option<String>,
    pub file_path: String,
    pub symbol_name: String,
    pub qualified_name: String,
    pub span_start: usize,
    pub span_end: usize,
    pub kind: SymbolKind,
    pub exact: u64,
    pub structural: u64,
    pub nodes: u32,
    pub sketch: Option<[u32; SHINGLE_SKETCH_LEN]>,
    pub is_block: bool,
    pub block_kind: Option<String>,
}

/// Whether a kind's shape means anything under renaming or near-clone LSH.
///
/// Callables only. A struct is its fields; two unrelated structs with the same
/// field count are not "the same shape" in any sense a reader can act on.
fn structurally_comparable(kind: SymbolKind) -> bool {
    matches!(kind, SymbolKind::Function | SymbolKind::Method)
}

/// Count signed and unsigned symbols without grouping anything.
///
/// This is what a build records. It walks the symbols once and allocates
/// nothing: the build path needs the denominator, not the findings, and paying
/// for a full grouping on every build to throw the result away would be a cost
/// with no reader.
pub fn clone_coverage(extractions: &[Extraction]) -> CloneCoverage {
    let mut coverage = CloneCoverage::default();
    for extraction in extractions {
        for symbol in &extraction.symbols {
            if symbol.body_signature.is_some() {
                coverage.signed_symbols += 1;
            } else {
                coverage.unsigned_symbols += 1;
            }
        }
    }
    coverage
}

/// Lift signed symbols out of extractions into grouping candidates.
///
/// The in-process counterpart to reading the signature columns back from the
/// store: both produce the same candidate list, so both reach the same report
/// through [`group_clones`] rather than through two grouping implementations
/// that agree until one of them is changed.
pub fn candidates_from_extractions(extractions: &[Extraction]) -> Vec<CloneCandidate> {
    let mut candidates = Vec::new();
    for extraction in extractions {
        for symbol in &extraction.symbols {
            let Some(signature) = symbol.body_signature else {
                continue;
            };
            candidates.push(CloneCandidate {
                repo: None,
                file_path: extraction.file_path.clone(),
                symbol_name: symbol.name.clone(),
                qualified_name: symbol.qualified_name.clone(),
                span_start: symbol.span.start_byte,
                span_end: symbol.span.end_byte,
                kind: symbol.kind,
                exact: signature.exact,
                structural: signature.structural,
                nodes: signature.nodes,
                sketch: signature.sketch,
                is_block: false,
                block_kind: None,
            });
        }
    }
    candidates
}

/// Lift extracted compound sub-function AST blocks into grouping candidates.
pub fn block_candidates_from_extractions(extractions: &[Extraction]) -> Vec<CloneCandidate> {
    let mut candidates = Vec::new();
    for extraction in extractions {
        for block in &extraction.clone_blocks {
            candidates.push(CloneCandidate {
                repo: None,
                file_path: extraction.file_path.clone(),
                symbol_name: block.owner_name.clone(),
                qualified_name: block.owner_qualified_name.clone(),
                span_start: block.span.start_byte,
                span_end: block.span.end_byte,
                kind: SymbolKind::Function,
                exact: block.exact,
                structural: block.structural,
                nodes: block.nodes,
                sketch: block.sketch,
                is_block: true,
                block_kind: Some(block.block_kind.clone()),
            });
        }
    }
    candidates
}

/// Estimated Jaccard similarity between two MinHash AST shingle sketches.
pub fn sketch_jaccard(a: &[u32; SHINGLE_SKETCH_LEN], b: &[u32; SHINGLE_SKETCH_LEN]) -> f32 {
    let matches = a.iter().zip(b.iter()).filter(|(x, y)| x == y).count();
    matches as f32 / SHINGLE_SKETCH_LEN as f32
}

fn candidate_stable_key(
    c: &CloneCandidate,
) -> (
    std::cmp::Reverse<u32>,
    u64,
    u64,
    Option<&str>,
    &str,
    usize,
    &str,
) {
    (
        std::cmp::Reverse(c.nodes),
        c.exact,
        c.structural,
        c.repo.as_deref(),
        c.file_path.as_str(),
        c.span_start,
        c.symbol_name.as_str(),
    )
}

struct RawGroup {
    kind: CloneKind,
    signature: u64,
    min_nodes: u32,
    member_indices: Vec<usize>,
    similarity: Option<f32>,
    is_block: bool,
}

fn spans_overlap(a: &CloneCandidate, b: &CloneCandidate) -> bool {
    a.repo == b.repo
        && a.file_path == b.file_path
        && a.span_start < b.span_end
        && b.span_start < a.span_end
}

fn kind_precedence(kind: CloneKind) -> u8 {
    match kind {
        CloneKind::Exact => 3,
        CloneKind::Structural => 2,
        CloneKind::Near => 1,
    }
}

fn deterministic_near_signature(member_indices: &[usize], candidates: &[CloneCandidate]) -> u64 {
    let mut keys: Vec<(u64, u64)> = member_indices
        .iter()
        .map(|&idx| (candidates[idx].exact, candidates[idx].structural))
        .collect();
    keys.sort_unstable();
    let mut hash = FNV_OFFSET_BASIS;
    for (exact, structural) in keys {
        for byte in exact
            .to_le_bytes()
            .into_iter()
            .chain(structural.to_le_bytes())
        {
            hash = (hash ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
    }
    hash
}

fn is_subsumed_by(child: &RawGroup, parent: &RawGroup, candidates: &[CloneCandidate]) -> bool {
    if !child.is_block {
        return false;
    }
    // A block group can be subsumed by a whole-symbol group, or by a larger
    // (or higher-precedence same-span) block group.
    if parent.is_block && parent.min_nodes < child.min_nodes {
        return false;
    }
    child.member_indices.iter().all(|&ci| {
        let cm = &candidates[ci];
        parent.member_indices.iter().any(|&pi| {
            let pm = &candidates[pi];
            if pm.repo != cm.repo || pm.file_path != cm.file_path {
                return false;
            }
            if !(pm.span_start <= cm.span_start && cm.span_end <= pm.span_end) {
                return false;
            }
            if !parent.is_block || pm.span_start < cm.span_start || cm.span_end < pm.span_end {
                true
            } else {
                kind_precedence(parent.kind) > kind_precedence(child.kind)
            }
        })
    })
}

/// The single owner of what counts as a clone group.
///
/// `unsigned_symbols` is passed in rather than inferred: a candidate list has
/// no way to know how many symbols were skipped before it was built, and
/// guessing zero would turn a partially-signed tree into a clean bill of health.
pub fn group_clones(candidates: &[CloneCandidate], unsigned_symbols: usize) -> CloneSummary {
    group_clones_with_options(candidates, unsigned_symbols, CloneGroupOptions::default())
}

/// Group `Exact`, `Structural`, and (optionally) `Near` clones across symbols
/// and sub-function blocks, applying overlap subsumption and optional
/// cross-file / path-scope filters before display truncation.
pub fn group_clones_with_options(
    candidates: &[CloneCandidate],
    unsigned_symbols: usize,
    options: CloneGroupOptions<'_>,
) -> CloneSummary {
    let mut by_exact: SignatureMap<(bool, u64), Vec<usize>> = SignatureMap::default();
    let mut by_structural: SignatureMap<(bool, u64), Vec<usize>> = SignatureMap::default();
    for (index, candidate) in candidates.iter().enumerate() {
        by_exact
            .entry((candidate.is_block, candidate.exact))
            .or_default()
            .push(index);
        if structurally_comparable(candidate.kind) {
            by_structural
                .entry((candidate.is_block, candidate.structural))
                .or_default()
                .push(index);
        }
    }

    let mut raw_groups: Vec<RawGroup> = Vec::new();
    for ((is_block, signature), members) in by_exact {
        if members.len() < 2 {
            continue;
        }
        let min_nodes = members
            .iter()
            .map(|&idx| candidates[idx].nodes)
            .min()
            .unwrap_or(0);
        raw_groups.push(RawGroup {
            kind: CloneKind::Exact,
            signature,
            min_nodes,
            member_indices: members,
            similarity: Some(1.0),
            is_block,
        });
    }
    for ((is_block, signature), members) in by_structural {
        if members.len() < 2 {
            continue;
        }
        // Every member byte-identical means the exact report already carries
        // this finding. Reporting it twice inflates the count without adding a
        // fact.
        let distinct_exact = members
            .iter()
            .map(|&index| candidates[index].exact)
            .collect::<SignatureSet<_>>()
            .len();
        if distinct_exact < 2 {
            continue;
        }
        let min_nodes = members
            .iter()
            .map(|&idx| candidates[idx].nodes)
            .min()
            .unwrap_or(0);
        raw_groups.push(RawGroup {
            kind: CloneKind::Structural,
            signature,
            min_nodes,
            member_indices: members,
            similarity: None,
            is_block,
        });
    }

    let mut lsh_buckets_skipped = 0usize;
    let mut lsh_candidates_affected = 0usize;
    let mut lsh_incomplete = false;

    if options.include_near {
        let min_sim = options.min_similarity.clamp(0.0, 1.0);
        let mut buckets: SignatureMap<(bool, usize, u64), Vec<usize>> = SignatureMap::default();
        for (idx, candidate) in candidates.iter().enumerate() {
            if !structurally_comparable(candidate.kind) {
                continue;
            }
            let Some(sketch) = candidate.sketch else {
                continue;
            };
            for band in 0..LSH_BANDS {
                let start = band * LSH_ROWS;
                let mut bh = FNV_OFFSET_BASIS;
                for &val in &sketch[start..start + LSH_ROWS] {
                    for byte in val.to_le_bytes() {
                        bh = (bh ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
                    }
                }
                buckets
                    .entry((candidate.is_block, band, bh))
                    .or_default()
                    .push(idx);
            }
        }

        let mut similar_pairs: SignatureSet<(usize, usize)> = SignatureSet::default();
        let mut adj: SignatureMap<usize, Vec<(usize, f32)>> = SignatureMap::default();
        let mut lsh_affected_set: SignatureSet<usize> = SignatureSet::default();

        for indices in buckets.values() {
            if indices.len() < 2 {
                continue;
            }
            if indices.len() > MAX_LSH_BUCKET {
                lsh_buckets_skipped += 1;
                lsh_affected_set.extend(indices.iter().copied());
                continue;
            }
            for a_pos in 0..indices.len() {
                for b_pos in (a_pos + 1)..indices.len() {
                    let i = indices[a_pos];
                    let j = indices[b_pos];
                    let pair = if i < j { (i, j) } else { (j, i) };
                    let ca = &candidates[pair.0];
                    let cb = &candidates[pair.1];
                    if ca.is_block != cb.is_block || spans_overlap(ca, cb) {
                        continue;
                    }
                    let (Some(sa), Some(sb)) = (ca.sketch.as_ref(), cb.sketch.as_ref()) else {
                        continue;
                    };
                    let sim = sketch_jaccard(sa, sb);
                    // Comparing again costs less than a look into a set of
                    // every pair compared.
                    if sim >= min_sim && similar_pairs.insert(pair) {
                        adj.entry(pair.0).or_default().push((pair.1, sim));
                        adj.entry(pair.1).or_default().push((pair.0, sim));
                    }
                }
            }
        }

        lsh_candidates_affected = lsh_affected_set.len();
        lsh_incomplete = lsh_buckets_skipped > 0;

        // Bounded-linkage (complete-linkage clique) grouping:
        // Sort candidate seeds deterministically by (degree desc, stable key) so
        // grouping is independent of HashMap iteration or file-walk order.
        // Every member admitted into a group is verified pairwise against all
        // existing members so `similarity` equals the true minimum pairwise
        // Jaccard similarity across the entire group (0% overstatement).
        let mut touched_nodes: Vec<usize> = adj.keys().copied().collect();
        touched_nodes.sort_by(|&a, &b| {
            adj[&b].len().cmp(&adj[&a].len()).then_with(|| {
                candidate_stable_key(&candidates[a]).cmp(&candidate_stable_key(&candidates[b]))
            })
        });

        let mut assigned = vec![false; candidates.len()];
        for seed in touched_nodes {
            if assigned[seed] {
                continue;
            }
            let Some(neighbors) = adj.get(&seed) else {
                continue;
            };
            let mut ranked_neighbors: Vec<(usize, f32)> = neighbors
                .iter()
                .copied()
                .filter(|&(nb, _)| !assigned[nb])
                .collect();
            if ranked_neighbors.is_empty() {
                continue;
            }
            ranked_neighbors.sort_by(|&(na, sa), &(nb, sb)| {
                sb.to_bits().cmp(&sa.to_bits()).then_with(|| {
                    candidate_stable_key(&candidates[na])
                        .cmp(&candidate_stable_key(&candidates[nb]))
                })
            });

            let mut members = vec![seed];
            let mut group_min_sim: f32 = 1.0;

            for (cand_idx, sim_to_seed) in ranked_neighbors {
                if assigned[cand_idx] {
                    continue;
                }
                let cand = &candidates[cand_idx];
                let Some(cand_sketch) = cand.sketch.as_ref() else {
                    continue;
                };
                let mut pair_min = sim_to_seed;
                let mut fits_all = true;
                for &existing_idx in &members[1..] {
                    let existing = &candidates[existing_idx];
                    if spans_overlap(cand, existing) {
                        fits_all = false;
                        break;
                    }
                    let Some(existing_sketch) = existing.sketch.as_ref() else {
                        fits_all = false;
                        break;
                    };
                    let pair_sim = sketch_jaccard(cand_sketch, existing_sketch);
                    if pair_sim < min_sim {
                        fits_all = false;
                        break;
                    }
                    if pair_sim < pair_min {
                        pair_min = pair_sim;
                    }
                }
                if fits_all {
                    members.push(cand_idx);
                    if pair_min < group_min_sim {
                        group_min_sim = pair_min;
                    }
                }
            }

            if members.len() < 2 {
                continue;
            }
            for &m in &members {
                assigned[m] = true;
            }
            members.sort_unstable();
            members.dedup();
            // Do not re-report a group that is already completely covered by
            // a single Exact or Structural hash.
            let distinct_exact: SignatureSet<u64> =
                members.iter().map(|&idx| candidates[idx].exact).collect();
            let distinct_structural: SignatureSet<u64> = members
                .iter()
                .map(|&idx| candidates[idx].structural)
                .collect();
            if distinct_exact.len() < 2 || distinct_structural.len() < 2 {
                continue;
            }
            let is_block = candidates[members[0]].is_block;
            let min_nodes = members
                .iter()
                .map(|&idx| candidates[idx].nodes)
                .min()
                .unwrap_or(0);
            let signature = deterministic_near_signature(&members, candidates);
            // `sketch_jaccard` is `k / 64.0`, which is exact in IEEE-754 `f32`,
            // so emitting `group_min_sim` directly never rounds up above the
            // true minimum pairwise Jaccard similarity.
            raw_groups.push(RawGroup {
                kind: CloneKind::Near,
                signature,
                min_nodes,
                member_indices: members,
                similarity: Some(group_min_sim),
                is_block,
            });
        }
    }

    // Overlap subsumption: suppress any block clone group whose members are
    // all contained inside an already-matched enclosing symbol or outer block
    // group. Evaluated on full member lists before display truncation.
    let mut keep = vec![true; raw_groups.len()];
    for (ci, child) in raw_groups.iter().enumerate() {
        if !child.is_block {
            continue;
        }
        for (pi, parent) in raw_groups.iter().enumerate() {
            if pi == ci {
                continue;
            }
            if is_subsumed_by(child, parent, candidates) {
                keep[ci] = false;
                break;
            }
        }
    }

    let mut groups: Vec<CloneGroup> = Vec::new();
    for (idx, raw) in raw_groups.into_iter().enumerate() {
        if !keep[idx] {
            continue;
        }
        if options.cross_file_only {
            let distinct_files: HashSet<(Option<&str>, &str)> = raw
                .member_indices
                .iter()
                .map(|&mi| {
                    (
                        candidates[mi].repo.as_deref(),
                        candidates[mi].file_path.as_str(),
                    )
                })
                .collect();
            if distinct_files.len() < 2 {
                continue;
            }
        }
        if !options.under.is_empty() {
            let touches_under = raw.member_indices.iter().any(|&mi| {
                options
                    .under
                    .iter()
                    .any(|prefix| path_is_under(&candidates[mi].file_path, prefix))
            });
            if !touches_under {
                continue;
            }
        }
        groups.push(build_group(
            raw.kind,
            raw.signature,
            &raw.member_indices,
            candidates,
            raw.similarity,
            raw.is_block,
        ));
    }

    // Largest bodies first: a 900-node duplication is worth more of a reader's
    // attention than a 33-node one, whatever the member count. Ties break on
    // full member count then symbol-before-block then signature. Counting just
    // the displayed sample makes every group of 32 or more tie and lets a
    // smaller group win on its hash instead. The report must rank the
    // population, not its sample (R7).
    groups.sort_by(|a, b| {
        b.min_nodes
            .cmp(&a.min_nodes)
            .then_with(|| {
                (b.members.len() + b.members_omitted).cmp(&(a.members.len() + a.members_omitted))
            })
            .then_with(|| a.is_block.cmp(&b.is_block))
            .then(a.signature.cmp(&b.signature))
    });

    let signed_symbols = candidates.iter().filter(|c| !c.is_block).count();
    CloneSummary {
        groups,
        signed_symbols,
        unsigned_symbols,
        lsh_buckets_skipped,
        lsh_candidates_affected,
        lsh_incomplete,
    }
}

/// The signatures of every group that would hold a symbol from a file under
/// `under` — a repository-relative file or directory — as `(exact,
/// structural)`.
///
/// Answered from the candidates, not from the grouped report, because a
/// group's member list is capped at [`MAX_GROUP_MEMBERS`]: a group whose copy
/// under the path sorted past the cap would otherwise be filtered out while
/// it is exactly the one asked about. Structural signatures are collected
/// only for kinds [`group_clones`] compares structurally, so a coincident
/// hash on anything else cannot keep a group that holds no member there.
pub fn clone_signatures_under(
    candidates: &[CloneCandidate],
    under: &str,
) -> (HashSet<u64>, HashSet<u64>) {
    let mut exact = HashSet::new();
    let mut structural = HashSet::new();
    for candidate in candidates
        .iter()
        .filter(|candidate| path_is_under(&candidate.file_path, under))
    {
        exact.insert(candidate.exact);
        if structurally_comparable(candidate.kind) {
            structural.insert(candidate.structural);
        }
    }
    (exact, structural)
}

/// Whether `file` is `under` itself or inside it, as repository-relative
/// paths: `src/a` holds `src/a/b.rs` and `src/a`, never `src/ab.rs`.
pub fn path_is_under(file: &str, under: &str) -> bool {
    let under = under.trim_start_matches("./").trim_end_matches('/');
    !under.is_empty()
        && (file == under
            || file
                .strip_prefix(under)
                .is_some_and(|rest| rest.starts_with('/')))
}

fn build_group(
    kind: CloneKind,
    signature: u64,
    member_indices: &[usize],
    candidates: &[CloneCandidate],
    similarity: Option<f32>,
    is_block: bool,
) -> CloneGroup {
    let min_nodes = member_indices
        .iter()
        .map(|index| candidates[*index].nodes)
        .min()
        .unwrap_or(0);

    let repo_count = member_indices
        .iter()
        .filter_map(|&index| candidates[index].repo.as_deref())
        .collect::<HashSet<_>>()
        .len();

    let mut members: Vec<CloneMember> = member_indices
        .iter()
        .map(|index| {
            let candidate = &candidates[*index];
            CloneMember {
                repo: candidate.repo.clone(),
                file_path: candidate.file_path.clone(),
                symbol_name: candidate.symbol_name.clone(),
                qualified_name: candidate.qualified_name.clone(),
                span_start: candidate.span_start,
                span_end: candidate.span_end,
                nodes: candidate.nodes,
                is_block: candidate.is_block,
                block_kind: candidate.block_kind.clone(),
            }
        })
        .collect();
    // Sorted by location so the same duplication lists its members in the same
    // order on every build, whatever order the files were walked in.
    members.sort_by(|a, b| {
        (&a.repo, &a.file_path, a.span_start, &a.symbol_name).cmp(&(
            &b.repo,
            &b.file_path,
            b.span_start,
            &b.symbol_name,
        ))
    });
    let members_omitted = members.len().saturating_sub(MAX_GROUP_MEMBERS);
    members.truncate(MAX_GROUP_MEMBERS);

    let confidence = clone_group_confidence(kind, similarity, min_nodes);
    CloneGroup {
        kind,
        signature,
        min_nodes,
        repo_count,
        members,
        members_omitted,
        similarity,
        confidence,
        is_block,
        delta_status: None,
    }
}

/// Maximum pairwise Jaccard comparisons allowed per `(is_block, band)` LSH
/// shard during streaming near-clone detection. Prevents pathological shards
/// with thousands of medium-sized buckets from exhausting CPU time while
/// reporting `lsh_incomplete = true` honestly when reached.
pub const MAX_LSH_COMPARISONS_PER_SHARD: usize = 500_000;

fn lsh_band_hash(sketch: &[u32; SHINGLE_SKETCH_LEN], band: usize) -> u64 {
    let start = band * LSH_ROWS;
    let mut bh = FNV_OFFSET_BASIS;
    for &val in &sketch[start..start + LSH_ROWS] {
        for byte in val.to_le_bytes() {
            bh = (bh ^ u64::from(byte)).wrapping_mul(FNV_PRIME);
        }
    }
    bh
}

/// Lightweight cross-repository signature frequency filter.
///
/// Tracks which exact signatures, structural signatures, and LSH band hashes
/// appear at least twice across a multi-repository workspace so
/// [`StreamingCloneAggregator`] can drop singleton candidates immediately as
/// each repository streams in without losing cross-repository matches.
#[derive(Debug, Default)]
pub struct CloneSignatureFilter {
    include_near: bool,
    seen_exact: SignatureSet<(bool, u64)>,
    dup_exact: SignatureSet<(bool, u64)>,
    seen_structural: SignatureSet<(bool, u64)>,
    dup_structural: SignatureSet<(bool, u64)>,
    seen_lsh: SignatureSet<(bool, u8, u64)>,
    dup_lsh: SignatureSet<(bool, u8, u64)>,
}

impl CloneSignatureFilter {
    pub fn new(include_near: bool) -> Self {
        Self {
            include_near,
            ..Self::default()
        }
    }

    /// Observe one candidate's hashes without retaining any strings or sketches.
    pub fn observe(&mut self, candidate: &CloneCandidate) {
        let exact_key = (candidate.is_block, candidate.exact);
        if !self.seen_exact.insert(exact_key) {
            self.dup_exact.insert(exact_key);
        }
        if structurally_comparable(candidate.kind) {
            let struct_key = (candidate.is_block, candidate.structural);
            if !self.seen_structural.insert(struct_key) {
                self.dup_structural.insert(struct_key);
            }
            if self.include_near {
                if let Some(sketch) = candidate.sketch.as_ref() {
                    for band in 0..LSH_BANDS {
                        let bh = lsh_band_hash(sketch, band);
                        let lsh_key = (candidate.is_block, band as u8, bh);
                        if !self.seen_lsh.insert(lsh_key) {
                            self.dup_lsh.insert(lsh_key);
                        }
                    }
                }
            }
        }
    }

    /// Merge another filter's observed and duplicated signature keys into `self`.
    pub fn merge_from(&mut self, other: CloneSignatureFilter) {
        self.dup_exact.extend(other.dup_exact);
        for key in other.seen_exact {
            if !self.seen_exact.insert(key) {
                self.dup_exact.insert(key);
            }
        }
        self.dup_structural.extend(other.dup_structural);
        for key in other.seen_structural {
            if !self.seen_structural.insert(key) {
                self.dup_structural.insert(key);
            }
        }
        if self.include_near {
            self.dup_lsh.extend(other.dup_lsh);
            for key in other.seen_lsh {
                if !self.seen_lsh.insert(key) {
                    self.dup_lsh.insert(key);
                }
            }
        }
    }

    /// Release the first-seen sets once all repositories have been observed,
    /// retaining only duplicated (`count >= 2`) signature keys.
    pub fn finish_counting(mut self) -> Self {
        self.seen_exact = SignatureSet::default();
        self.seen_structural = SignatureSet::default();
        self.seen_lsh = SignatureSet::default();
        self
    }

    pub fn is_exact_duplicated(&self, is_block: bool, exact: u64) -> bool {
        self.dup_exact.contains(&(is_block, exact))
    }

    pub fn is_structural_duplicated(&self, is_block: bool, structural: u64) -> bool {
        self.dup_structural.contains(&(is_block, structural))
    }

    pub fn is_lsh_band_duplicated(&self, is_block: bool, band: usize, band_hash: u64) -> bool {
        self.dup_lsh.contains(&(is_block, band as u8, band_hash))
    }

    pub fn has_duplicated_lsh_band(
        &self,
        is_block: bool,
        sketch: &[u32; SHINGLE_SKETCH_LEN],
    ) -> bool {
        (0..LSH_BANDS).any(|band| {
            let bh = lsh_band_hash(sketch, band);
            self.dup_lsh.contains(&(is_block, band as u8, bh))
        })
    }
}

/// Streaming clone aggregator that buckets candidates per repository, prunes
/// singleton exact/structural/LSH buckets early, and bounds near-clone LSH
/// comparisons per shard.
pub struct StreamingCloneAggregator {
    include_near: bool,
    min_similarity: f32,
    cross_file_only: bool,
    max_lsh_comparisons_per_shard: usize,
    filter: Option<CloneSignatureFilter>,
    retained: Vec<CloneCandidate>,
    by_exact: SignatureMap<(bool, u64), Vec<usize>>,
    by_structural: SignatureMap<(bool, u64), Vec<usize>>,
    /// Sharded LSH buckets keyed by `(is_block, band) -> (band_hash -> candidate indices)`.
    lsh_shards: SignatureMap<(bool, usize), SignatureMap<u64, Vec<usize>>>,
    signed_symbols: usize,
    unsigned_symbols: usize,
    pruned_singleton_candidates: usize,
}

impl StreamingCloneAggregator {
    pub fn new(options: CloneGroupOptions<'_>, filter: Option<CloneSignatureFilter>) -> Self {
        Self {
            include_near: options.include_near,
            min_similarity: options.min_similarity,
            cross_file_only: options.cross_file_only,
            max_lsh_comparisons_per_shard: MAX_LSH_COMPARISONS_PER_SHARD,
            filter,
            retained: Vec::new(),
            by_exact: SignatureMap::default(),
            by_structural: SignatureMap::default(),
            lsh_shards: SignatureMap::default(),
            signed_symbols: 0,
            unsigned_symbols: 0,
            pruned_singleton_candidates: 0,
        }
    }

    /// Override the per-shard LSH comparison bound (primarily for testing).
    pub fn with_max_lsh_comparisons_per_shard(mut self, max_comparisons: usize) -> Self {
        self.max_lsh_comparisons_per_shard = max_comparisons;
        self
    }

    /// Number of candidates currently retained in active buckets.
    pub fn retained_candidates(&self) -> usize {
        self.retained.len()
    }

    /// Number of singleton candidates dropped early during repository ingestion.
    pub fn pruned_singleton_candidates(&self) -> usize {
        self.pruned_singleton_candidates
    }

    /// Stream one repository's clone candidates into active signature buckets,
    /// dropping singleton candidates immediately when a [`CloneSignatureFilter`]
    /// is present.
    pub fn ingest_repo<I>(&mut self, repo: &str, candidates: I, unsigned_symbols: usize)
    where
        I: IntoIterator<Item = CloneCandidate>,
    {
        self.unsigned_symbols += unsigned_symbols;
        for mut candidate in candidates {
            if !candidate.is_block {
                self.signed_symbols += 1;
            }
            if candidate.repo.is_none() {
                candidate.repo = Some(repo.to_string());
            }

            let is_struct_comp = structurally_comparable(candidate.kind);
            let (keep_exact, keep_struct, keep_near) = match &self.filter {
                Some(filter) => {
                    let ke = filter.is_exact_duplicated(candidate.is_block, candidate.exact);
                    let ks = is_struct_comp
                        && filter
                            .is_structural_duplicated(candidate.is_block, candidate.structural);
                    let kn = self.include_near
                        && is_struct_comp
                        && candidate
                            .sketch
                            .as_ref()
                            .is_some_and(|s| filter.has_duplicated_lsh_band(candidate.is_block, s));
                    (ke, ks, kn)
                }
                None => (
                    true,
                    is_struct_comp,
                    self.include_near && is_struct_comp && candidate.sketch.is_some(),
                ),
            };

            if !keep_exact && !keep_struct && !keep_near {
                self.pruned_singleton_candidates += 1;
                continue;
            }

            // Drop the 256-byte MinHash sketch if this candidate will not
            // participate in any active LSH band bucket.
            if !keep_near {
                candidate.sketch = None;
            }

            let idx = self.retained.len();
            let is_block = candidate.is_block;
            let exact = candidate.exact;
            let structural = candidate.structural;
            let sketch_opt = if keep_near { candidate.sketch } else { None };
            self.retained.push(candidate);

            if keep_exact {
                self.by_exact
                    .entry((is_block, exact))
                    .or_default()
                    .push(idx);
            }
            if keep_struct {
                self.by_structural
                    .entry((is_block, structural))
                    .or_default()
                    .push(idx);
            }
            if let Some(sketch) = sketch_opt {
                for band in 0..LSH_BANDS {
                    let bh = lsh_band_hash(&sketch, band);
                    if let Some(filter) = &self.filter {
                        if !filter.is_lsh_band_duplicated(is_block, band, bh) {
                            continue;
                        }
                    }
                    self.lsh_shards
                        .entry((is_block, band))
                        .or_default()
                        .entry(bh)
                        .or_default()
                        .push(idx);
                }
            }
        }
    }

    /// Prune singleton buckets (useful in single-pass mode after all repos are
    /// ingested).
    pub fn prune_singletons(&mut self) {
        let before_exact = self.by_exact.len();
        self.by_exact.retain(|_, v| v.len() >= 2);
        self.pruned_singleton_candidates += before_exact.saturating_sub(self.by_exact.len());

        let before_struct = self.by_structural.len();
        self.by_structural.retain(|_, v| v.len() >= 2);
        self.pruned_singleton_candidates += before_struct.saturating_sub(self.by_structural.len());

        for shard in self.lsh_shards.values_mut() {
            shard.retain(|_, v| v.len() >= 2);
        }
        self.lsh_shards.retain(|_, shard| !shard.is_empty());
    }

    /// Finalize all active buckets into a [`CloneSummary`] matching
    /// [`group_clones_with_options`].
    pub fn finalize(mut self) -> CloneSummary {
        self.prune_singletons();
        let candidates = &self.retained;
        let mut raw_groups: Vec<RawGroup> = Vec::new();

        for ((is_block, signature), members) in self.by_exact {
            if members.len() < 2 {
                continue;
            }
            let min_nodes = members
                .iter()
                .map(|&idx| candidates[idx].nodes)
                .min()
                .unwrap_or(0);
            raw_groups.push(RawGroup {
                kind: CloneKind::Exact,
                signature,
                min_nodes,
                member_indices: members,
                similarity: Some(1.0),
                is_block,
            });
        }

        for ((is_block, signature), members) in self.by_structural {
            if members.len() < 2 {
                continue;
            }
            let distinct_exact = members
                .iter()
                .map(|&index| candidates[index].exact)
                .collect::<SignatureSet<_>>()
                .len();
            if distinct_exact < 2 {
                continue;
            }
            let min_nodes = members
                .iter()
                .map(|&idx| candidates[idx].nodes)
                .min()
                .unwrap_or(0);
            raw_groups.push(RawGroup {
                kind: CloneKind::Structural,
                signature,
                min_nodes,
                member_indices: members,
                similarity: None,
                is_block,
            });
        }

        let mut lsh_buckets_skipped = 0usize;
        let mut lsh_candidates_affected = 0usize;
        let mut lsh_incomplete = false;

        if self.include_near && !self.lsh_shards.is_empty() {
            let min_sim = self.min_similarity.clamp(0.0, 1.0);
            let mut similar_pairs: SignatureSet<(usize, usize)> = SignatureSet::default();
            let mut adj: SignatureMap<usize, Vec<(usize, f32)>> = SignatureMap::default();
            let mut lsh_affected_set: SignatureSet<usize> = SignatureSet::default();

            // Deterministic shard order: `(is_block, band)`.
            let mut shard_keys: Vec<(bool, usize)> = self.lsh_shards.keys().copied().collect();
            shard_keys.sort_unstable();

            for shard_key in shard_keys {
                let Some(shard) = self.lsh_shards.get(&shard_key) else {
                    continue;
                };
                let mut bucket_hashes: Vec<u64> = shard.keys().copied().collect();
                bucket_hashes.sort_unstable();

                let mut shard_comparisons: usize = 0;
                for bh in bucket_hashes {
                    let indices = &shard[&bh];
                    if indices.len() < 2 {
                        continue;
                    }
                    if indices.len() > MAX_LSH_BUCKET {
                        lsh_buckets_skipped += 1;
                        lsh_affected_set.extend(indices.iter().copied());
                        continue;
                    }
                    let bucket_pairs = indices.len() * (indices.len() - 1) / 2;
                    if shard_comparisons.saturating_add(bucket_pairs)
                        > self.max_lsh_comparisons_per_shard
                    {
                        lsh_buckets_skipped += 1;
                        lsh_affected_set.extend(indices.iter().copied());
                        continue;
                    }
                    shard_comparisons += bucket_pairs;

                    for a_pos in 0..indices.len() {
                        for b_pos in (a_pos + 1)..indices.len() {
                            let i = indices[a_pos];
                            let j = indices[b_pos];
                            let pair = if i < j { (i, j) } else { (j, i) };
                            let ca = &candidates[pair.0];
                            let cb = &candidates[pair.1];
                            if ca.is_block != cb.is_block || spans_overlap(ca, cb) {
                                continue;
                            }
                            let (Some(sa), Some(sb)) = (ca.sketch.as_ref(), cb.sketch.as_ref())
                            else {
                                continue;
                            };
                            let sim = sketch_jaccard(sa, sb);
                            // Comparing again costs less than a look into a set of
                            // every pair compared.
                            if sim >= min_sim && similar_pairs.insert(pair) {
                                adj.entry(pair.0).or_default().push((pair.1, sim));
                                adj.entry(pair.1).or_default().push((pair.0, sim));
                            }
                        }
                    }
                }
            }

            lsh_candidates_affected = lsh_affected_set.len();
            lsh_incomplete = lsh_buckets_skipped > 0;

            let mut touched_nodes: Vec<usize> = adj.keys().copied().collect();
            touched_nodes.sort_by(|&a, &b| {
                adj[&b].len().cmp(&adj[&a].len()).then_with(|| {
                    candidate_stable_key(&candidates[a]).cmp(&candidate_stable_key(&candidates[b]))
                })
            });

            let mut assigned = vec![false; candidates.len()];
            for seed in touched_nodes {
                if assigned[seed] {
                    continue;
                }
                let Some(neighbors) = adj.get(&seed) else {
                    continue;
                };
                let mut ranked_neighbors: Vec<(usize, f32)> = neighbors
                    .iter()
                    .copied()
                    .filter(|&(nb, _)| !assigned[nb])
                    .collect();
                if ranked_neighbors.is_empty() {
                    continue;
                }
                ranked_neighbors.sort_by(|&(na, sa), &(nb, sb)| {
                    sb.to_bits().cmp(&sa.to_bits()).then_with(|| {
                        candidate_stable_key(&candidates[na])
                            .cmp(&candidate_stable_key(&candidates[nb]))
                    })
                });

                let mut members = vec![seed];
                let mut group_min_sim: f32 = 1.0;

                for (cand_idx, sim_to_seed) in ranked_neighbors {
                    if assigned[cand_idx] {
                        continue;
                    }
                    let cand = &candidates[cand_idx];
                    let Some(cand_sketch) = cand.sketch.as_ref() else {
                        continue;
                    };
                    let mut pair_min = sim_to_seed;
                    let mut fits_all = true;
                    for &existing_idx in &members[1..] {
                        let existing = &candidates[existing_idx];
                        if spans_overlap(cand, existing) {
                            fits_all = false;
                            break;
                        }
                        let Some(existing_sketch) = existing.sketch.as_ref() else {
                            fits_all = false;
                            break;
                        };
                        let pair_sim = sketch_jaccard(cand_sketch, existing_sketch);
                        if pair_sim < min_sim {
                            fits_all = false;
                            break;
                        }
                        if pair_sim < pair_min {
                            pair_min = pair_sim;
                        }
                    }
                    if fits_all {
                        members.push(cand_idx);
                        if pair_min < group_min_sim {
                            group_min_sim = pair_min;
                        }
                    }
                }

                if members.len() < 2 {
                    continue;
                }
                for &m in &members {
                    assigned[m] = true;
                }
                members.sort_unstable();
                members.dedup();
                let distinct_exact: SignatureSet<u64> =
                    members.iter().map(|&idx| candidates[idx].exact).collect();
                let distinct_structural: SignatureSet<u64> = members
                    .iter()
                    .map(|&idx| candidates[idx].structural)
                    .collect();
                if distinct_exact.len() < 2 || distinct_structural.len() < 2 {
                    continue;
                }
                let is_block = candidates[members[0]].is_block;
                let min_nodes = members
                    .iter()
                    .map(|&idx| candidates[idx].nodes)
                    .min()
                    .unwrap_or(0);
                let signature = deterministic_near_signature(&members, candidates);
                raw_groups.push(RawGroup {
                    kind: CloneKind::Near,
                    signature,
                    min_nodes,
                    member_indices: members,
                    similarity: Some(group_min_sim),
                    is_block,
                });
            }
        }

        // Overlap subsumption on full member lists before display truncation.
        let mut keep = vec![true; raw_groups.len()];
        for (ci, child) in raw_groups.iter().enumerate() {
            if !child.is_block {
                continue;
            }
            for (pi, parent) in raw_groups.iter().enumerate() {
                if pi == ci {
                    continue;
                }
                if is_subsumed_by(child, parent, candidates) {
                    keep[ci] = false;
                    break;
                }
            }
        }

        let mut groups: Vec<CloneGroup> = Vec::new();
        for (idx, raw) in raw_groups.into_iter().enumerate() {
            if !keep[idx] {
                continue;
            }
            if self.cross_file_only {
                let distinct_files: HashSet<(Option<&str>, &str)> = raw
                    .member_indices
                    .iter()
                    .map(|&mi| {
                        (
                            candidates[mi].repo.as_deref(),
                            candidates[mi].file_path.as_str(),
                        )
                    })
                    .collect();
                if distinct_files.len() < 2 {
                    continue;
                }
            }
            groups.push(build_group(
                raw.kind,
                raw.signature,
                &raw.member_indices,
                candidates,
                raw.similarity,
                raw.is_block,
            ));
        }

        groups.sort_by(|a, b| {
            b.min_nodes
                .cmp(&a.min_nodes)
                .then_with(|| {
                    (b.members.len() + b.members_omitted)
                        .cmp(&(a.members.len() + a.members_omitted))
                })
                .then_with(|| a.is_block.cmp(&b.is_block))
                .then(a.signature.cmp(&b.signature))
        });

        CloneSummary {
            groups,
            signed_symbols: self.signed_symbols,
            unsigned_symbols: self.unsigned_symbols,
            lsh_buckets_skipped,
            lsh_candidates_affected,
            lsh_incomplete,
        }
    }
}

#[cfg(test)]
mod ranking_regressions {
    use super::{group_clones, CloneCandidate, MAX_GROUP_MEMBERS};
    use devmap_extract::model::SymbolKind;

    #[test]
    fn signature_hashes_spread_over_the_bits_a_map_uses() {
        // Small and regular keys, which are what candidate places are.
        use std::hash::BuildHasher;
        let state = super::SignatureState::default();
        for bits in [0u32, 57] {
            let mut buckets = vec![0usize; 128];
            for place in 0..12_800usize {
                let hash = state.hash_one((place % 7, place));
                buckets[(hash >> bits) as usize & 127] += 1;
            }
            let most = buckets.iter().copied().max().unwrap();
            assert!(most < 300, "a bucket of 100 on average holds {most}");
        }
        assert_eq!(state.hash_one((true, 5u64)), state.hash_one((true, 5u64)));
        assert_ne!(state.hash_one((true, 5u64)), state.hash_one((false, 5u64)));
    }

    // R4/R7: rank the population before applying the member sample cap.
    #[test]
    fn clone_ranking_uses_all_members_before_the_display_cap() {
        let sizes = [2, 31, 32, 33, 65, 1_000];
        let mut candidates = Vec::new();
        for (group, count) in sizes.into_iter().enumerate() {
            let signature = u64::try_from(group).expect("six fixture groups fit in u64");
            for member in 0..count {
                candidates.push(CloneCandidate {
                    repo: None,
                    file_path: format!("g{group}/m{member:04}.rs"),
                    symbol_name: "Record".into(),
                    qualified_name: "Record".into(),
                    span_start: 0,
                    span_end: 100,
                    kind: SymbolKind::Struct,
                    exact: signature,
                    structural: signature,
                    nodes: 40,
                    sketch: None,
                    is_block: false,
                    block_kind: None,
                });
            }
        }
        let report = group_clones(&candidates, 7);
        let counts: Vec<_> = report
            .groups
            .iter()
            .map(|group| group.members.len() + group.members_omitted)
            .collect();
        assert_eq!(counts, sizes.into_iter().rev().collect::<Vec<_>>());
        assert_eq!(report.signed_symbols, candidates.len());
        assert_eq!(report.unsigned_symbols, 7);
        for group in &report.groups {
            assert!(group.members.len() <= MAX_GROUP_MEMBERS);
        }
        candidates.reverse();
        assert_eq!(
            serde_json::to_string(&report).expect("serialize report"),
            serde_json::to_string(&group_clones(&candidates, 7))
                .expect("serialize reversed report")
        );
    }

    // A mutation exposed that the prior structural fixtures all had two
    // members: rejecting every larger group still passed those tests.
    #[test]
    fn structural_clone_groups_include_more_than_two_distinct_bodies() {
        let candidates: Vec<_> = (0..3)
            .map(|member| CloneCandidate {
                repo: None,
                file_path: format!("member{member}.py"),
                symbol_name: "compute".into(),
                qualified_name: "compute".into(),
                span_start: 0,
                span_end: 100,
                kind: SymbolKind::Function,
                exact: member,
                structural: 99,
                nodes: 40,
                sketch: None,
                is_block: false,
                block_kind: None,
            })
            .collect();
        let report = group_clones(&candidates, 0);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].kind, super::CloneKind::Structural);
        assert_eq!(report.groups[0].members.len(), 3);
        assert_eq!(report.groups[0].members_omitted, 0);
    }

    #[test]
    fn repo_count_is_computed_before_max_group_members_truncation() {
        let mut candidates = Vec::new();
        for member in 0..(MAX_GROUP_MEMBERS + 2) {
            candidates.push(CloneCandidate {
                repo: Some("repo-a".into()),
                file_path: format!("src/m{member:03}.rs"),
                symbol_name: "dup".into(),
                qualified_name: format!("m{member:03}::dup"),
                span_start: 0,
                span_end: 100,
                kind: SymbolKind::Function,
                exact: 42,
                structural: 42,
                nodes: 60,
                sketch: None,
                is_block: false,
                block_kind: None,
            });
        }
        // Sorts after all `repo-a` entries, so these two are truncated past MAX_GROUP_MEMBERS.
        for member in 0..2 {
            candidates.push(CloneCandidate {
                repo: Some("repo-z".into()),
                file_path: format!("src/z{member}.rs"),
                symbol_name: "dup".into(),
                qualified_name: format!("z{member}::dup"),
                span_start: 0,
                span_end: 100,
                kind: SymbolKind::Function,
                exact: 42,
                structural: 42,
                nodes: 60,
                sketch: None,
                is_block: false,
                block_kind: None,
            });
        }
        let report = group_clones(&candidates, 0);
        assert_eq!(report.groups.len(), 1);
        let group = &report.groups[0];
        assert_eq!(group.members.len(), MAX_GROUP_MEMBERS);
        assert_eq!(group.members_omitted, 4);
        assert_eq!(
            group.repo_count, 2,
            "repo_count must count all repos before MAX_GROUP_MEMBERS truncation"
        );
        assert!(group
            .members
            .iter()
            .all(|m| m.repo.as_deref() == Some("repo-a")));
    }

    #[test]
    fn distinct_repos_sharing_identical_relative_paths_do_not_overlap_or_falsely_subsume() {
        use devmap_extract::model::SHINGLE_SKETCH_LEN;

        let sketch_a = [7u32; SHINGLE_SKETCH_LEN];
        let mut sketch_b = [7u32; SHINGLE_SKETCH_LEN];
        sketch_b[0] = 99; // 63/64 = 0.984375 >= 0.80

        // Two near-clone functions in different repos at identical relative path and byte span.
        let near_candidates = vec![
            CloneCandidate {
                repo: Some("repo-a".into()),
                file_path: "src/lib.rs".into(),
                symbol_name: "process".into(),
                qualified_name: "process".into(),
                span_start: 0,
                span_end: 200,
                kind: SymbolKind::Function,
                exact: 1,
                structural: 10,
                nodes: 50,
                sketch: Some(sketch_a),
                is_block: false,
                block_kind: None,
            },
            CloneCandidate {
                repo: Some("repo-b".into()),
                file_path: "src/lib.rs".into(),
                symbol_name: "process".into(),
                qualified_name: "process".into(),
                span_start: 0,
                span_end: 200,
                kind: SymbolKind::Function,
                exact: 2,
                structural: 20,
                nodes: 50,
                sketch: Some(sketch_b),
                is_block: false,
                block_kind: None,
            },
        ];
        let near_report = group_clones(&near_candidates, 0);
        assert_eq!(
            near_report.groups.len(),
            1,
            "identical relative paths in distinct repos must not be treated as overlapping spans: {:?}",
            near_report.groups
        );
        assert_eq!(near_report.groups[0].kind, super::CloneKind::Near);
        assert_eq!(near_report.groups[0].repo_count, 2);

        // Whole-symbol exact clone in repo-a/src/lib.rs + repo-c/src/lib.rs must NOT subsume
        // a block clone spanning repo-a/src/lib.rs + repo-b/src/lib.rs (repo-b has no enclosing match).
        let subsumption_candidates = vec![
            CloneCandidate {
                repo: Some("repo-a".into()),
                file_path: "src/lib.rs".into(),
                symbol_name: "outer".into(),
                qualified_name: "outer".into(),
                span_start: 0,
                span_end: 300,
                kind: SymbolKind::Function,
                exact: 100,
                structural: 100,
                nodes: 80,
                sketch: None,
                is_block: false,
                block_kind: None,
            },
            CloneCandidate {
                repo: Some("repo-c".into()),
                file_path: "src/lib.rs".into(),
                symbol_name: "outer".into(),
                qualified_name: "outer".into(),
                span_start: 0,
                span_end: 300,
                kind: SymbolKind::Function,
                exact: 100,
                structural: 100,
                nodes: 80,
                sketch: None,
                is_block: false,
                block_kind: None,
            },
            CloneCandidate {
                repo: Some("repo-a".into()),
                file_path: "src/lib.rs".into(),
                symbol_name: "outer".into(),
                qualified_name: "outer".into(),
                span_start: 50,
                span_end: 150,
                kind: SymbolKind::Function,
                exact: 200,
                structural: 200,
                nodes: 45,
                sketch: None,
                is_block: true,
                block_kind: Some("for_statement".into()),
            },
            CloneCandidate {
                repo: Some("repo-b".into()),
                file_path: "src/lib.rs".into(),
                symbol_name: "different_outer".into(),
                qualified_name: "different_outer".into(),
                span_start: 50,
                span_end: 150,
                kind: SymbolKind::Function,
                exact: 200,
                structural: 200,
                nodes: 45,
                sketch: None,
                is_block: true,
                block_kind: Some("for_statement".into()),
            },
        ];
        let sub_report = group_clones(&subsumption_candidates, 0);
        assert!(
            sub_report
                .groups
                .iter()
                .any(|g| g.is_block && g.repo_count == 2),
            "block group in repo-a + repo-b must not be subsumed by whole-symbol group in repo-a + repo-c: {:?}",
            sub_report.groups
        );
    }

    #[test]
    fn single_repo_json_omits_repo_and_repo_count() {
        let candidates: Vec<_> = (0..2)
            .map(|idx| CloneCandidate {
                repo: None,
                file_path: format!("f{idx}.rs"),
                symbol_name: "dup".into(),
                qualified_name: "dup".into(),
                span_start: 0,
                span_end: 80,
                kind: SymbolKind::Function,
                exact: 7,
                structural: 7,
                nodes: 40,
                sketch: None,
                is_block: false,
                block_kind: None,
            })
            .collect();
        let report = group_clones(&candidates, 0);
        let value = serde_json::to_value(&report.groups[0]).unwrap();
        assert!(
            value.get("repo_count").is_none(),
            "single-repo group must omit repo_count: {value}"
        );
        assert!(
            value["members"][0].get("repo").is_none(),
            "single-repo member must omit repo: {value}"
        );
        assert!(
            value["members"][0].get("nodes").is_none(),
            "single-repo member must omit nodes: {value}"
        );
    }
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use devmap_extract::extract_file;

    const BODY: &str = "\n    total = 0\n    for row in rows:\n        if row.active:\n            total += row.amount * rate\n        else:\n            total -= row.penalty\n    return total\n";

    fn summarize(files: &[(&str, String)]) -> CloneSummary {
        let extractions: Vec<_> = files
            .iter()
            .map(|(path, source)| extract_file(path, source))
            .collect();
        let coverage = clone_coverage(&extractions);
        let candidates = candidates_from_extractions(&extractions);
        assert_eq!(
            candidates.len(),
            coverage.signed_symbols,
            "coverage and candidate extraction disagree on what is signed"
        );
        group_clones(&candidates, coverage.unsigned_symbols)
    }

    #[test]
    fn identical_bodies_in_two_files_are_one_exact_group() {
        let body = format!("def compute(rows, rate):{BODY}");
        let summary = summarize(&[("a.py", body.clone()), ("b.py", body)]);
        let exact: Vec<_> = summary
            .groups
            .iter()
            .filter(|g| g.kind == CloneKind::Exact)
            .collect();
        assert_eq!(
            exact.len(),
            1,
            "expected one exact group: {:?}",
            summary.groups
        );
        assert_eq!(exact[0].members.len(), 2);
        assert_eq!(exact[0].members[0].file_path, "a.py");
        assert_eq!(exact[0].members[1].file_path, "b.py");
    }

    #[test]
    fn a_structural_group_of_identical_bodies_is_not_reported_twice() {
        let body = format!("def compute(rows, rate):{BODY}");
        let summary = summarize(&[("a.py", body.clone()), ("b.py", body)]);
        assert!(
            summary.groups.iter().all(|g| g.kind == CloneKind::Exact),
            "byte-identical bodies were reported as both an exact and a \
             structural finding: {:?}",
            summary.groups
        );
    }

    #[test]
    fn renamed_bodies_are_a_structural_group_and_not_an_exact_one() {
        let original = format!("def compute(rows, rate):{BODY}");
        let renamed = format!("def compute(rows, rate):{}", BODY.replace("total", "sum_"));
        let summary = summarize(&[("a.py", original), ("b.py", renamed)]);
        let kinds: Vec<_> = summary.groups.iter().map(|g| g.kind).collect();
        assert_eq!(
            kinds,
            vec![CloneKind::Structural],
            "renamed copies should be a Type-2 finding only: {:?}",
            summary.groups
        );
        assert_eq!(summary.groups[0].members.len(), 2);
    }

    #[test]
    fn unrelated_bodies_produce_no_groups() {
        let a = "def compute(rows, rate):\n    total = 0\n    for row in rows:\n        if row.active:\n            total += row.amount * rate\n    return total\n";
        let b = "def render(template, ctx):\n    out = []\n    for key in sorted(ctx):\n        out.append(template.format(key, ctx[key]))\n    return \"\\n\".join(out)\n";
        let summary = summarize(&[("a.py", a.to_string()), ("b.py", b.to_string())]);
        assert!(
            summary.groups.is_empty(),
            "unrelated functions were grouped: {:?}",
            summary.groups
        );
        assert!(
            summary.signed_symbols >= 2,
            "the negative result is vacuous: only {} symbols were signed",
            summary.signed_symbols
        );
    }

    /// "No clones" and "nothing was examined" must not look the same.
    #[test]
    fn an_empty_report_still_carries_its_denominator() {
        let summary = summarize(&[]);
        assert!(summary.groups.is_empty());
        assert_eq!(summary.signed_symbols, 0);
        assert_eq!(summary.unsigned_symbols, 0);

        let trivial = "def name(self):\n    return self._name\n";
        let with_unsigned = summarize(&[("a.py", trivial.to_string())]);
        assert!(with_unsigned.groups.is_empty());
        assert_eq!(
            with_unsigned.signed_symbols, 0,
            "an accessor was signed despite the floor"
        );
        assert!(
            with_unsigned.unsigned_symbols > 0,
            "a file with symbols reported none unsigned; the denominator is wrong"
        );
    }

    /// Two structs with the same field count are not a finding.
    #[test]
    fn type_declarations_are_not_compared_structurally() {
        // Large enough to clear the size floor, so the exclusion under test is
        // the kind rule and not the floor.
        let fields = "\tPath string\n\tLine int\n\tText string\n\tScore float64\n\tKind string\n\tOwner string\n\tDepth int\n\tRatio float64\n\tLabel string\n\tCount int\n\tFlags int\n\tNote string\n";
        let a = format!("package p\n\ntype Match struct {{\n{fields}}}\n");
        let b = format!("package p\n\ntype Skipped struct {{\n{fields}}}\n");
        let summary = summarize(&[("a.go", a), ("b.go", b)]);
        // Non-vacuity: the exclusion must be the kind rule, not the size floor.
        // If these structs were never signed, the assertion below would hold
        // for a reason that has nothing to do with what it claims to test.
        assert_eq!(
            summary.signed_symbols, 2,
            "both structs must carry signatures for this test to mean anything"
        );
        assert!(
            summary
                .groups
                .iter()
                .all(|g| g.kind != CloneKind::Structural),
            "two unrelated structs were reported as the same shape: {:?}",
            summary.groups
        );
    }

    #[test]
    fn groups_are_ordered_by_weight_and_are_build_stable() {
        let small = format!("def compute(rows, rate):{BODY}");
        let large = format!(
            "def wide(rows, rate):{}",
            BODY.replace(
                "return total",
                "for extra in rows:\n        total += extra.bonus * rate\n    return total"
            )
        );
        let files = vec![
            ("a.py", small.clone()),
            ("b.py", small.clone()),
            ("c.py", large.clone()),
            ("d.py", large.clone()),
        ];
        let first = summarize(&files);
        let exact_groups: Vec<_> = first
            .groups
            .iter()
            .filter(|g| g.kind == CloneKind::Exact)
            .collect();
        assert_eq!(exact_groups.len(), 2);
        assert!(
            exact_groups[0].min_nodes > exact_groups[1].min_nodes,
            "groups are not ordered by body weight: {:?}",
            exact_groups.iter().map(|g| g.min_nodes).collect::<Vec<_>>()
        );

        // Same tree, files walked in the opposite order: identical report.
        let mut reversed = files.clone();
        reversed.reverse();
        let second = summarize(&reversed);
        assert_eq!(
            serde_json::to_string(&first.groups).unwrap(),
            serde_json::to_string(&second.groups).unwrap(),
            "walk order changed the clone report"
        );
    }

    #[test]
    fn renamed_duplicate_types_match_in_exact_not_structural() {
        let fields = "\tPath string\n\tLine int\n\tText string\n\tScore float64\n\tKind string\n\tOwner string\n\tDepth int\n\tRatio float64\n\tLabel string\n\tCount int\n\tFlags int\n\tNote string\n";
        let a = format!("package p\n\ntype Match struct {{\n{fields}}}\n");
        let b = format!("package p\n\ntype Skipped struct {{\n{fields}}}\n");
        let summary = summarize(&[("a.go", a), ("b.go", b)]);
        assert_eq!(summary.groups.len(), 1, "{:?}", summary.groups);
        assert_eq!(summary.groups[0].kind, CloneKind::Exact);
        assert_eq!(summary.groups[0].members.len(), 2);
        assert!(summary
            .groups
            .iter()
            .all(|g| g.kind != CloneKind::Structural && g.kind != CloneKind::Near));
    }

    #[test]
    fn single_statement_edit_produces_near_clone_group() {
        let a = r#"
def process_orders(orders, tax_rate, discount):
    subtotal = 0
    for order in orders:
        if order.active:
            subtotal += order.price * order.qty
            subtotal -= discount
        else:
            subtotal -= order.fee
    tax = subtotal * tax_rate
    final_total = subtotal + tax
    return final_total
"#;
        let b = r#"
def process_invoices(orders, tax_rate, discount):
    subtotal = 0
    for order in orders:
        if order.active:
            subtotal += order.price * order.qty
            subtotal -= discount
        else:
            subtotal -= order.fee
    tax = subtotal * tax_rate
    audit_log(subtotal, tax)
    final_total = subtotal + tax
    return final_total
"#;
        let summary = summarize(&[("a.py", a.to_string()), ("b.py", b.to_string())]);
        let near: Vec<_> = summary
            .groups
            .iter()
            .filter(|g| g.kind == CloneKind::Near)
            .collect();
        assert_eq!(
            near.len(),
            1,
            "expected one Type-3 near-clone group: {:?}",
            summary.groups
        );
        assert_eq!(near[0].members.len(), 2);
        assert!(near[0]
            .similarity
            .is_some_and(|s| s >= DEFAULT_NEAR_MIN_SIMILARITY));
    }

    #[test]
    fn duplicated_sub_function_block_surfaces_and_whole_function_subsumes_inner_blocks() {
        let shared_loop = r#"    for row in rows:
        if row.active:
            total += row.amount * rate
            total += row.bonus * rate
        else:
            total -= row.penalty * rate
"#;
        // Two distinct handlers sharing only the 40+-node loop.
        let handler_a = format!(
            "def handle_alpha(rows, rate, cfg):\n    prefix = cfg.get('a')\n    total = 0\n{shared_loop}    return f'{{prefix}}:{{total}}'\n"
        );
        let handler_b = format!(
            "def handle_beta(rows, rate, sink):\n    sink.start()\n    total = 0\n{shared_loop}    sink.emit(total)\n    sink.flush()\n    return total\n"
        );
        let extractions = vec![
            extract_file("alpha.py", &handler_a),
            extract_file("beta.py", &handler_b),
        ];
        let coverage = clone_coverage(&extractions);
        let mut candidates = candidates_from_extractions(&extractions);
        candidates.extend(block_candidates_from_extractions(&extractions));
        let summary = group_clones(&candidates, coverage.unsigned_symbols);
        let block_groups: Vec<_> = summary.groups.iter().filter(|g| g.is_block).collect();
        assert_eq!(
            block_groups.len(),
            1,
            "expected exactly one non-subsumed block group for the shared loop: {:?}",
            block_groups
        );
        assert_eq!(block_groups[0].kind, CloneKind::Exact);
        assert_eq!(block_groups[0].members.len(), 2);
        assert_eq!(
            block_groups[0].members[0].block_kind.as_deref(),
            Some("for_statement")
        );

        // Now duplicate the ENTIRE function: the whole-symbol group must
        // subsume the inner `for_statement` block group.
        let dup_extractions = vec![
            extract_file("dup_a.py", &handler_a),
            extract_file("dup_b.py", &handler_a),
        ];
        let dup_cov = clone_coverage(&dup_extractions);
        let mut dup_candidates = candidates_from_extractions(&dup_extractions);
        dup_candidates.extend(block_candidates_from_extractions(&dup_extractions));
        let dup_summary = group_clones(&dup_candidates, dup_cov.unsigned_symbols);
        assert!(
            dup_summary.groups.iter().all(|g| !g.is_block),
            "duplicated whole function must subsume all inner block clone groups: {:?}",
            dup_summary.groups
        );
        assert_eq!(dup_summary.groups.len(), 1);
        assert_eq!(dup_summary.groups[0].kind, CloneKind::Exact);
    }

    #[test]
    fn group_clones_with_options_supports_multiple_path_prefixes() {
        let mk = |file_path: &str, symbol_name: &str, exact: u64| CloneCandidate {
            repo: None,
            file_path: file_path.to_string(),
            symbol_name: symbol_name.to_string(),
            qualified_name: format!("{file_path}::{symbol_name}"),
            kind: devmap_extract::SymbolKind::Function,
            span_start: 1,
            span_end: 50,
            exact,
            structural: exact,
            nodes: 20,
            sketch: None,
            is_block: false,
            block_kind: None,
        };
        let candidates = vec![
            mk("src/a/one.py", "f1", 100),
            mk("src/x/other.py", "f2", 100),
            mk("src/b/one.py", "g1", 200),
            mk("src/y/other.py", "g2", 200),
            mk("src/c/one.py", "h1", 300),
            mk("src/z/other.py", "h2", 300),
        ];
        let options = CloneGroupOptions {
            under: &["src/a", "src/c/one.py"],
            ..Default::default()
        };
        let summary = group_clones_with_options(&candidates, 0, options);
        let sigs: Vec<u64> = summary.groups.iter().map(|g| g.signature).collect();
        assert_eq!(
            sigs.len(),
            2,
            "expected groups matching src/a or src/c/one.py: {:?}",
            summary.groups
        );
        assert!(sigs.contains(&100));
        assert!(sigs.contains(&300));
        assert!(!sigs.contains(&200));
    }

    #[test]
    fn near_clone_bounded_linkage_does_not_chain_dissimilar_endpoints_or_overstate_similarity() {
        // Construct a 3-node chain A ~ B ~ C over SHINGLE_SKETCH_LEN-element sketches:
        // - A and B differ on the last 1/8 of indices (7/8 = 0.875 >= 0.80)
        // - B and C differ on the first 1/8 of indices (7/8 = 0.875 >= 0.80)
        // - A and C differ on both ends (6/8 = 0.750 < 0.80)
        let edge_diff = SHINGLE_SKETCH_LEN / 8;
        let mut sketch_a = [0u32; SHINGLE_SKETCH_LEN];
        let mut sketch_b = [0u32; SHINGLE_SKETCH_LEN];
        let mut sketch_c = [0u32; SHINGLE_SKETCH_LEN];
        for i in 0..SHINGLE_SKETCH_LEN {
            let shared = (i as u32) + 100;
            sketch_b[i] = shared;
            sketch_a[i] = if i < SHINGLE_SKETCH_LEN - edge_diff {
                shared
            } else {
                10_000 + i as u32
            };
            sketch_c[i] = if i >= edge_diff {
                shared
            } else {
                20_000 + i as u32
            };
        }
        assert_eq!(sketch_jaccard(&sketch_a, &sketch_b), 0.875);
        assert_eq!(sketch_jaccard(&sketch_b, &sketch_c), 0.875);
        assert_eq!(sketch_jaccard(&sketch_a, &sketch_c), 0.75);

        let mk = |name: &str, sig: u64, sketch: [u32; SHINGLE_SKETCH_LEN]| CloneCandidate {
            repo: None,
            file_path: format!("src/{name}.rs"),
            symbol_name: name.to_string(),
            qualified_name: format!("src/{name}.rs::{name}"),
            kind: devmap_extract::SymbolKind::Function,
            span_start: 0,
            span_end: 100,
            exact: sig,
            structural: sig + 1000,
            nodes: 80,
            sketch: Some(sketch),
            is_block: false,
            block_kind: None,
        };

        let candidates = vec![
            mk("alpha", 1, sketch_a),
            mk("beta", 2, sketch_b),
            mk("gamma", 3, sketch_c),
        ];
        let summary = group_clones_with_options(
            &candidates,
            0,
            CloneGroupOptions {
                min_similarity: 0.80,
                include_near: true,
                cross_file_only: false,
                under: &[],
            },
        );
        let near_groups: Vec<&CloneGroup> = summary
            .groups
            .iter()
            .filter(|g| g.kind == CloneKind::Near)
            .collect();
        assert_eq!(near_groups.len(), 1, "expected one verified near pair");
        let group = near_groups[0];
        assert_eq!(
            group.members.len(),
            2,
            "chain A ~ B ~ C with sim(A, C) < 0.80 must not merge all 3 members: {:?}",
            group.members
        );
        let names: HashSet<&str> = group
            .members
            .iter()
            .map(|m| m.symbol_name.as_str())
            .collect();
        assert!(
            !(names.contains("alpha") && names.contains("gamma")),
            "dissimilar endpoints alpha and gamma must never share a Near group: {names:?}"
        );
        assert_eq!(group.similarity, Some(0.875));
        assert!(group.confidence > 0.0 && group.confidence <= 1.0);
    }

    #[test]
    fn lsh_bucket_overflow_sets_lsh_incomplete_and_exact_skipped_counts() {
        let total = MAX_LSH_BUCKET + 1;
        let shared_sketch = [42u32; SHINGLE_SKETCH_LEN];
        let candidates: Vec<CloneCandidate> = (0..total)
            .map(|i| CloneCandidate {
                repo: None,
                file_path: format!("src/f{i}.rs"),
                symbol_name: format!("fn_{i}"),
                qualified_name: format!("src/f{i}.rs::fn_{i}"),
                kind: devmap_extract::SymbolKind::Function,
                span_start: 0,
                span_end: 100,
                exact: (i as u64) + 1,
                structural: (i as u64) + 100_000,
                nodes: 64,
                sketch: Some(shared_sketch),
                is_block: false,
                block_kind: None,
            })
            .collect();
        let summary = group_clones_with_options(
            &candidates,
            0,
            CloneGroupOptions {
                min_similarity: 0.80,
                include_near: true,
                cross_file_only: false,
                under: &[],
            },
        );
        assert!(
            summary.lsh_incomplete,
            "overflowing MAX_LSH_BUCKET must set lsh_incomplete = true"
        );
        assert_eq!(
            summary.lsh_buckets_skipped, LSH_BANDS,
            "all 8 identical bands should overflow when 257 candidates share the same sketch"
        );
        assert_eq!(
            summary.lsh_candidates_affected, total,
            "exact count of distinct candidates in skipped buckets must be reported"
        );
    }

    #[test]
    fn clone_groups_emit_calibrated_confidence_and_exact_similarity() {
        let s1 = [1u32; SHINGLE_SKETCH_LEN];
        let mut s2 = [1u32; SHINGLE_SKETCH_LEN];
        for (i, slot) in s2.iter_mut().take(SHINGLE_SKETCH_LEN / 8).enumerate() {
            *slot = 999 + i as u32;
        }
        let mk = |name: &str,
                  exact: u64,
                  structural: u64,
                  nodes: u32,
                  sketch: Option<[u32; SHINGLE_SKETCH_LEN]>| {
            CloneCandidate {
                repo: None,
                file_path: format!("src/{name}.rs"),
                symbol_name: name.to_string(),
                qualified_name: format!("src/{name}.rs::{name}"),
                kind: devmap_extract::SymbolKind::Function,
                span_start: 0,
                span_end: 100,
                exact,
                structural,
                nodes,
                sketch,
                is_block: false,
                block_kind: None,
            }
        };
        let candidates = vec![
            mk("exact_a", 10, 100, 120, None),
            mk("exact_b", 10, 100, 120, None),
            mk("struct_a", 20, 200, 120, None),
            mk("struct_b", 21, 200, 120, None),
            mk("near_a", 30, 300, 120, Some(s1)),
            mk("near_b", 31, 301, 120, Some(s2)),
        ];
        let summary = group_clones(&candidates, 0);
        let exact = summary
            .groups
            .iter()
            .find(|g| g.kind == CloneKind::Exact)
            .unwrap();
        let structural = summary
            .groups
            .iter()
            .find(|g| g.kind == CloneKind::Structural)
            .unwrap();
        let near = summary
            .groups
            .iter()
            .find(|g| g.kind == CloneKind::Near)
            .unwrap();

        assert_eq!(exact.similarity, Some(1.0));
        assert_eq!(exact.confidence, 1.0);
        assert_eq!(structural.confidence, 0.85);
        assert_eq!(near.similarity, Some(0.875));
        assert_eq!(near.confidence, 0.7);
        assert!(exact.confidence > structural.confidence);
        assert!(structural.confidence > near.confidence);
    }
}
