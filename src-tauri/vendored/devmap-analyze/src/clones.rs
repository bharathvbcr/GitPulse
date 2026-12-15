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
const MAX_LSH_BUCKET: usize = 256;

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
    pub under: Option<&'a str>,
}

impl Default for CloneGroupOptions<'_> {
    fn default() -> Self {
        Self {
            min_similarity: DEFAULT_NEAR_MIN_SIMILARITY,
            include_near: true,
            cross_file_only: false,
            under: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneMember {
    pub file_path: String,
    pub symbol_name: String,
    pub qualified_name: String,
    pub span_start: usize,
    pub span_end: usize,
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
    pub members: Vec<CloneMember>,
    /// Members beyond [`MAX_GROUP_MEMBERS`], or 0 when the list is complete.
    #[serde(default)]
    pub members_omitted: usize,
    /// Estimated AST shingle Jaccard similarity for [`CloneKind::Near`] groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f32>,
    /// Whether this group describes duplicated sub-function AST blocks.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_block: bool,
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

struct DisjointSet {
    parent: Vec<usize>,
}

impl DisjointSet {
    fn new(len: usize) -> Self {
        Self {
            parent: (0..len).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
            self.parent[hi] = lo;
        }
    }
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
    a.file_path == b.file_path && a.span_start < b.span_end && b.span_start < a.span_end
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
            if pm.file_path != cm.file_path {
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
    let mut by_exact: HashMap<(bool, u64), Vec<usize>> = HashMap::new();
    let mut by_structural: HashMap<(bool, u64), Vec<usize>> = HashMap::new();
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
            similarity: None,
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
            .collect::<HashSet<_>>()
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

    if options.include_near {
        let min_sim = options.min_similarity.clamp(0.0, 1.0);
        let mut buckets: HashMap<(bool, usize, u64), Vec<usize>> = HashMap::new();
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

        let mut dsu = DisjointSet::new(candidates.len());
        let mut checked_pairs: HashSet<(usize, usize)> = HashSet::new();
        let mut matched_edges: Vec<(usize, usize, f32)> = Vec::new();

        for indices in buckets.values() {
            if indices.len() < 2 || indices.len() > MAX_LSH_BUCKET {
                continue;
            }
            for a_pos in 0..indices.len() {
                for b_pos in (a_pos + 1)..indices.len() {
                    let i = indices[a_pos];
                    let j = indices[b_pos];
                    let pair = if i < j { (i, j) } else { (j, i) };
                    if !checked_pairs.insert(pair) {
                        continue;
                    }
                    let ca = &candidates[pair.0];
                    let cb = &candidates[pair.1];
                    if ca.is_block != cb.is_block || spans_overlap(ca, cb) {
                        continue;
                    }
                    let (Some(sa), Some(sb)) = (ca.sketch.as_ref(), cb.sketch.as_ref()) else {
                        continue;
                    };
                    let sim = sketch_jaccard(sa, sb);
                    if sim >= min_sim {
                        dsu.union(pair.0, pair.1);
                        matched_edges.push((pair.0, pair.1, sim));
                    }
                }
            }
        }

        let mut components: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut touched_nodes: HashSet<usize> = HashSet::new();
        for &(i, j, _) in &matched_edges {
            touched_nodes.insert(i);
            touched_nodes.insert(j);
        }
        for idx in touched_nodes {
            let root = dsu.find(idx);
            components.entry(root).or_default().push(idx);
        }

        let mut root_min_sim: HashMap<usize, f32> = HashMap::new();
        for (i, _j, sim) in matched_edges {
            let root = dsu.find(i);
            root_min_sim
                .entry(root)
                .and_modify(|cur| *cur = cur.min(sim))
                .or_insert(sim);
        }

        for (root, mut members) in components {
            if members.len() < 2 {
                continue;
            }
            members.sort_unstable();
            members.dedup();
            // Do not re-report a group that is already completely covered by
            // a single Exact or Structural hash.
            let distinct_exact: HashSet<u64> =
                members.iter().map(|&idx| candidates[idx].exact).collect();
            let distinct_structural: HashSet<u64> = members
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
            let sim = root_min_sim
                .get(&root)
                .copied()
                .map(|s| (s * 10_000.0).round() / 10_000.0);
            raw_groups.push(RawGroup {
                kind: CloneKind::Near,
                signature,
                min_nodes,
                member_indices: members,
                similarity: sim,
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
            let distinct_files: HashSet<&str> = raw
                .member_indices
                .iter()
                .map(|&mi| candidates[mi].file_path.as_str())
                .collect();
            if distinct_files.len() < 2 {
                continue;
            }
        }
        if let Some(under) = options.under {
            let touches_under = raw
                .member_indices
                .iter()
                .any(|&mi| path_is_under(&candidates[mi].file_path, under));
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
) -> (
    std::collections::HashSet<u64>,
    std::collections::HashSet<u64>,
) {
    let mut exact = std::collections::HashSet::new();
    let mut structural = std::collections::HashSet::new();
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

    let mut members: Vec<CloneMember> = member_indices
        .iter()
        .map(|index| {
            let candidate = &candidates[*index];
            CloneMember {
                file_path: candidate.file_path.clone(),
                symbol_name: candidate.symbol_name.clone(),
                qualified_name: candidate.qualified_name.clone(),
                span_start: candidate.span_start,
                span_end: candidate.span_end,
                is_block: candidate.is_block,
                block_kind: candidate.block_kind.clone(),
            }
        })
        .collect();
    // Sorted by location so the same duplication lists its members in the same
    // order on every build, whatever order the files were walked in.
    members.sort_by(|a, b| {
        (&a.file_path, a.span_start, &a.symbol_name).cmp(&(
            &b.file_path,
            b.span_start,
            &b.symbol_name,
        ))
    });
    let members_omitted = members.len().saturating_sub(MAX_GROUP_MEMBERS);
    members.truncate(MAX_GROUP_MEMBERS);

    CloneGroup {
        kind,
        signature,
        min_nodes,
        members,
        members_omitted,
        similarity,
        is_block,
    }
}

#[cfg(test)]
mod ranking_regressions {
    use super::{group_clones, CloneCandidate, MAX_GROUP_MEMBERS};
    use devmap_extract::model::SymbolKind;

    // R4/R7: rank the population before applying the member sample cap.
    #[test]
    fn clone_ranking_uses_all_members_before_the_display_cap() {
        let sizes = [2, 31, 32, 33, 65, 1_000];
        let mut candidates = Vec::new();
        for (group, count) in sizes.into_iter().enumerate() {
            let signature = u64::try_from(group).expect("six fixture groups fit in u64");
            for member in 0..count {
                candidates.push(CloneCandidate {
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
}
