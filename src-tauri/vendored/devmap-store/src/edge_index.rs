//! Adjacency over one generation's edges, built once and reused.
//!
//! Every graph question the query engine answers — `impact`, `trace`, `deps`,
//! `explore`, `affected_tests` — used to begin by materialising the whole
//! generation: `latest_edges` cloned all 271,543 rows out of the cache, the
//! engine converted each one into a `ResolvedEdge`, the traversal built an
//! adjacency map over all of them, and only then did the walk look at the
//! target. On the ScholarLM corpus that was 92 ms for a question whose answer
//! touches a few dozen edges, against 3 ms for `status`.
//!
//! The cost is not the walk; it is arriving at it. This index moved that work
//! to once per *generation* instead of once per *question* — which fixed the
//! daemon and left the CLI exactly where it was, because a one-shot process
//! asks one question and never gets a second to amortise the arrival against.
//! Measured on this repository's 102,239 edges, cold: **63.1 ms to arrive,
//! 1.5 ms to walk.**
//!
//! So the generation is not materialised at all. A generation's rows are mostly
//! repetition — 102,239 edges naming 17,869 distinct symbols, 1,602 paths, 8
//! kinds and 7 resolution labels — and the row shape paid for that twice, once
//! copying 13 MB of symbol text into `StoredEdge`s and again hashing four of
//! its columns per edge to build the adjacency. What this holds instead is an
//! [`EdgeText`] — each distinct string stored once, ranked in byte order — and
//! six `u32` columns over it, with the adjacency a counting sort into two
//! integer vectors per direction. A `StoredEdge` is built by
//! [`GenerationEdges::stored_edge`], one row at a time, for the edges an answer
//! actually contains.
//!
//! Freshness is by construction. The index is keyed by generation id, so a
//! build that commits a new generation invalidates it by existing; there is no
//! separate invalidation path for a long-lived `devmap mcp` to forget to call.

use std::collections::HashMap;
use std::sync::Arc;

use devmap_analyze::model::AnalysisDisclosure;
use devmap_analyze::traversal::{EdgeView, GraphIndex};
use devmap_extract::model::{confidence_millis, EdgeKind};

use crate::db::StoredEdge;

/// The stored spelling of an edge kind, as `EdgeKind`.
///
/// The one owner of the mapping. It is a `Debug` rendering on the way in
/// (`save_generation` writes `format!("{kind:?}")`), so a second hand-written
/// table anywhere else is a table that can drift from this one; the query
/// crate's `resolved_edge_from_stored` calls through to here rather than
/// keeping its own copy.
///
/// An unknown spelling is an error, never a default: it means the store was
/// written by a binary that knows an edge kind this one does not, and silently
/// dropping such edges would answer "nothing depends on this" from a graph that
/// was only partly read.
pub fn edge_kind_from_stored(kind: &str) -> Result<EdgeKind, UnknownEdgeKind> {
    Ok(match kind {
        "Imports" => EdgeKind::Imports,
        "Calls" => EdgeKind::Calls,
        "Contains" => EdgeKind::Contains,
        "Defines" => EdgeKind::Defines,
        "Instantiates" => EdgeKind::Instantiates,
        "Extends" => EdgeKind::Extends,
        "Implements" => EdgeKind::Implements,
        "SubscribesTo" => EdgeKind::SubscribesTo,
        "HandlesRoute" => EdgeKind::HandlesRoute,
        "Registers" => EdgeKind::Registers,
        "WiredTo" => EdgeKind::WiredTo,
        "MemberOf" => EdgeKind::MemberOf,
        "DependsOn" => EdgeKind::DependsOn,
        "TaintFlow" => EdgeKind::TaintFlow,
        "References" => EdgeKind::References,
        other => return Err(UnknownEdgeKind(other.to_string())),
    })
}

/// An edge's evidence tier, and whether it was read or guessed.
pub use devmap_resolve::model::Evidence as EdgeResolution;
/// The evidence tier an edge was built from, as it is spelled in the store.
///
/// `devmap_resolve::model::ResolutionKind`, under the name this crate has
/// always used for it. The column holds the *kind*, not the payload, because
/// the payload is either already in the row (`SameFile`'s target) or is
/// evidence the row cannot carry (`AmbiguousGlobal`'s candidate list). The
/// kind is what the honesty invariants are stated over — its `confidence()` is
/// a function of it alone — and the spelling, the confidence table and the
/// variant set all have one owner there, so nothing in this crate can drift
/// from the resolver.
pub use devmap_resolve::model::ResolutionKind as StoredResolutionKind;
/// Where an edge's resolution kind came from — `devmap_resolve`'s enum. The
/// store only ever produces `Stored` and `Reconstructed`; `Resolver` is the
/// value an edge carries before it is written.
pub use devmap_resolve::model::ResolutionSource;

/// The stored spelling of a resolution kind — [`StoredResolutionKind::label`],
/// through the resolution's own `kind()`. Kept as a function so the write path
/// reads as it always did; the table it used to hold is the resolver's now.
pub fn resolution_kind_label(resolution: &devmap_resolve::model::Resolution) -> &'static str {
    resolution.kind().label()
}

/// How many candidates an `AmbiguousGlobal` resolution weighed, or `None` for
/// every other rung.
///
/// The one owner of what `generation_edges.candidate_total` means. `None` is
/// written as SQL NULL, and NULL is deliberately *not* zero and not one: a
/// resolution that names a single target has no candidate list at all, and
/// storing `1` there would make a certain edge indistinguishable from a
/// one-candidate ambiguity in every aggregate that reads the column.
///
/// This is the denominator resolver memory actually tracks: the candidate list
/// the `Arc<Resolution>` holds, which is not the number of edges emitted for
/// it. Since S2 the resolver's own ambiguous bare names emit no edge at all
/// (they are ledger rows), so the edges that carry it are a language server's
/// dispatch sets.
pub fn ambiguous_candidate_total(
    resolution: Option<&devmap_resolve::model::Resolution>,
) -> Option<i64> {
    match resolution? {
        devmap_resolve::model::Resolution::AmbiguousGlobal { candidates, .. }
        | devmap_resolve::model::Resolution::LanguageServerDispatch { candidates, .. }
        | devmap_resolve::model::Resolution::Dispatch { candidates, .. } => {
            i64::try_from(candidates.len()).ok()
        }
        // A capped list weighed `total` candidates and kept a prefix; the
        // column is the weighed count, and NULL when the lookup never ran.
        devmap_resolve::model::Resolution::CappedGlobal { total, .. } => {
            total.and_then(|total| i64::try_from(total).ok())
        }
        _ => None,
    }
}

/// Decode a stored resolution kind.
///
/// An unknown spelling is an error, never a default — the same rule
/// [`edge_kind_from_stored`] states: it means the store was written by a binary
/// that knows a tier this one does not, and quietly rounding it to some
/// neighbouring tier would put a confidence claim on an edge whose evidence
/// this binary cannot read.
pub fn resolution_kind_from_stored(
    kind: &str,
) -> Result<StoredResolutionKind, UnknownResolutionKind> {
    StoredResolutionKind::from_label(kind).ok_or_else(|| UnknownResolutionKind(kind.to_string()))
}

/// The resolution an edge row carries, or the reconstruction that stands in for
/// one it does not.
///
/// The fallback is deliberately the *naive* reading — the only one a row
/// without the column supports — and it is labelled
/// [`ResolutionSource::Reconstructed`] so nothing can mistake it for the
/// resolver's own record. It gets `Structural` wrong on purpose-built edges
/// whose endpoints share a file, and `ImportScoped` wrong on every cross-file
/// edge; that is what "this generation did not store its evidence" looks like
/// when it is said out loud instead of guessed over.
pub fn edge_resolution(edge: &StoredEdge) -> Result<EdgeResolution, UnknownResolutionKind> {
    match edge.resolution.as_deref() {
        Some(kind) => Ok(EdgeResolution {
            kind: resolution_kind_from_stored(kind)?,
            source: ResolutionSource::Stored,
        }),
        None => Ok(reconstructed_resolution(edge)),
    }
}

/// The guess a row without the column supports, always labelled as one.
fn reconstructed_resolution(edge: &StoredEdge) -> EdgeResolution {
    EdgeResolution {
        kind: if edge.source_file == edge.target_file {
            StoredResolutionKind::SameFile
        } else {
            StoredResolutionKind::UniqueGlobal
        },
        source: ResolutionSource::Reconstructed,
    }
}

/// A stored edge kind this binary does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownEdgeKind(pub String);

/// A stored resolution kind this binary does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownResolutionKind(pub String);

impl std::fmt::Display for UnknownResolutionKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "stored generation has unknown resolution kind {:?}",
            self.0
        )
    }
}

impl std::error::Error for UnknownResolutionKind {}

impl std::fmt::Display for UnknownEdgeKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "stored generation has unknown edge kind {:?}",
            self.0
        )
    }
}

impl std::error::Error for UnknownEdgeKind {}

/// Whether `confidence` clears `min_confidence` under the store's rounding.
///
/// The same comparison `Store::latest_edges` applies, and the same one the SQL
/// applies, so an indexed walk and a filtered read cannot disagree about which
/// edges exist. NaN is refused before it reaches here — see
/// `checked_min_confidence`.
pub(crate) fn admits(confidence: f32, min_confidence: f32) -> bool {
    (confidence * 1000.0).round() as i64 >= (min_confidence * 1000.0).round() as i64
}

/// One generation's distinct text, each string stored once and addressed by a
/// rank whose integer order **is** the byte order of the string it stands for.
///
/// A generation's edge rows are mostly repetition: this repository's 102,239
/// edges name 17,869 distinct symbols, 1,602 distinct file paths, 8 distinct
/// edge kinds and 7 distinct resolution labels. Materialising them per row cost
/// six owned `String`s per edge — 13 MB of symbol text copied to answer a
/// question about a few hundred edges — and then hashed all of it again to
/// build the adjacency.
///
/// Ranking by byte order is what makes the read order (R4) an integer
/// comparison: `edge_read_order` compares two path strings and two symbol
/// strings, and after this those four keys are `u32` compares whose result is
/// the same as comparing the text, because the ranks were assigned in the text's
/// own order.
#[derive(Default)]
struct EdgeText {
    /// Distinct symbol text in ascending byte order; a rank indexes this.
    ///
    /// `Arc<str>` rather than `Box<str>` so the rank table and the lookup map
    /// share one allocation per distinct string instead of holding two copies
    /// of it — and so the byte-order ranking permutes pointers rather than
    /// re-allocating 17,869 symbol names. `Arc<str>: Borrow<str>`, so a lookup
    /// still takes a plain `&str` and allocates nothing.
    symbols: Vec<Arc<str>>,
    /// Symbol text to its rank — the only lookup a query needs, so it is the
    /// only map kept past the build.
    symbol_rank: HashMap<Arc<str>, u32>,
    /// Distinct file-path text in ascending byte order.
    files: Vec<Arc<str>>,
    /// Distinct *stored* edge-kind spellings in ascending byte order, and the
    /// [`EdgeKind`] each parses to, in the same order.
    kind_labels: Vec<Arc<str>>,
    kind_values: Vec<EdgeKind>,
    /// Distinct stored resolution labels in ascending byte order — a sort key
    /// like the others since v18, where the read order's last tie-break is the
    /// resolution rather than the emission ordinal. `None` is not a label: it
    /// is [`NO_RESOLUTION`] in the column, so a row written before the column
    /// existed stays distinguishable from one that stored a tier, and it sorts
    /// where `Option::None` sorts.
    resolution_labels: Vec<Arc<str>>,
}

/// The sentinel for `generation_edges.resolution` being SQL NULL.
///
/// Not a label in [`EdgeText::resolution_labels`], because "this generation did
/// not record its evidence" is a different fact from any tier it could have
/// recorded, and `edge_resolution` answers the two differently — one is read,
/// the other is reconstructed and says so.
const NO_RESOLUTION: u32 = u32::MAX;

/// A run-length adjacency: for each rank, the ids of its edges, contiguous.
///
/// Replaces a `HashMap<Box<str>, Vec<u32>>` per direction. The maps hashed
/// every edge's symbol text four times over and allocated a `Box<str>` and a
/// `Vec` per distinct key; this is two integer vectors built by a counting
/// sort, and it hashes nothing. Ids come out ascending within each run because
/// a counting sort over ascending ids is stable, which is the property the
/// generation's edge order depends on (R4).
#[derive(Default)]
struct Adjacency {
    /// `offsets[rank]..offsets[rank + 1]` is the run for `rank`. One longer
    /// than the rank count.
    offsets: Vec<u32>,
    ids: Vec<u32>,
}

impl Adjacency {
    /// Group `ids` by `key[id]`, where every key is a rank below `ranks`.
    fn build(keys: &[u32], ranks: usize) -> Self {
        let mut offsets = vec![0u32; ranks + 1];
        for key in keys {
            offsets[*key as usize + 1] += 1;
        }
        for rank in 0..ranks {
            offsets[rank + 1] += offsets[rank];
        }
        let mut cursor = offsets.clone();
        let mut ids = vec![0u32; keys.len()];
        for (id, key) in keys.iter().enumerate() {
            let slot = &mut cursor[*key as usize];
            ids[*slot as usize] = id as u32;
            *slot += 1;
        }
        Self { offsets, ids }
    }

    fn run(&self, rank: u32) -> &[u32] {
        let start = self.offsets[rank as usize] as usize;
        let end = self.offsets[rank as usize + 1] as usize;
        &self.ids[start..end]
    }

    fn ranks(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }
}

/// The order every reader of a generation's edges sees, as one comparator.
///
/// `confidence DESC, source path, target path, source symbol, target symbol,
/// edge kind` — the key `latest_edges_uncached`'s SQL used to hand to SQLite —
/// and then `resolution`. This order is the final tie-break of every answer
/// derived from a walk (R4), so it has exactly one owner.
///
/// # Why the last key is `resolution` and not the emission ordinal
///
/// It was `ordinal`, the position the resolver emitted the edge at, which SQL
/// had no equivalent of and which made the tail of the order defined instead of
/// arbitrary. v18 cannot supply that: a row's ordinal belongs to the generation
/// that first inserted it, and a row carried across generations keeps it, so an
/// incremental generation and a cold one would order the same edges differently.
///
/// `resolution` is a strictly better key, not a substitute. It is the last
/// column `StoredEdge` carries, so any pair it still leaves tied is a pair whose
/// every read column agrees — two rows a caller cannot tell apart, in either
/// order. And it makes the read order a pure function of the stored tuples
/// rather than of the order they happened to arrive in, which is what lets a
/// generation assembled from carried rows be byte-identical to a cold one.
///
/// It is not hypothetical that the old key was load-bearing: six rows of this
/// repository tie on all six keys above and differ only here — pairs like
/// `tests/unit/test_local_llm_calibration.py -> src/devcouncil/app/config.py`
/// at confidence 1, emitted once as `ImportScoped` and once as `ReceiverType`.
/// Under `ordinal` their order was whichever the resolver reached first.
///
/// Every key but the confidence is an [`EdgeText`] rank, and a rank comparison
/// *is* the byte comparison SQL made: the ranks were assigned in ascending byte
/// order, and SQLite's default collation is BINARY, which is `str`'s byte
/// order. The confidence is the `f64` SQLite stored rather than the `f32`
/// [`StoredEdge`] narrows it to, so no pair that SQL separated can collapse
/// into a tie here.
///
/// `paths.path` is `UNIQUE`, so no two file ranks can stand for the same text;
/// symbols and kind labels are interned by text, so the same holds for them by
/// construction. A rank tie is therefore a text tie, exactly as SQL saw it.
fn edge_read_order(left: &EdgeSortKey, right: &EdgeSortKey) -> std::cmp::Ordering {
    right
        .confidence
        .total_cmp(&left.confidence)
        .then_with(|| left.source_file.cmp(&right.source_file))
        .then_with(|| left.target_file.cmp(&right.target_file))
        .then_with(|| left.source_symbol.cmp(&right.source_symbol))
        .then_with(|| left.target_symbol.cmp(&right.target_symbol))
        .then_with(|| left.kind.cmp(&right.kind))
        .then_with(|| left.resolution.cmp(&right.resolution))
}

/// One row's keys under [`edge_read_order`], gathered so the sort moves 40
/// bytes per row instead of the whole column set.
///
/// Every key is a rank, and every rank table is in ascending byte order, so
/// each `u32` comparison is the string comparison it stands for. `resolution`
/// is the one that needs saying: it is `NO_RESOLUTION_ORDER` for SQL NULL and
/// `rank + 1` otherwise, which is exactly how `Option<String>` orders — `None`
/// before every `Some`, and `Some`s among themselves by their text.
#[derive(Clone, Copy)]
struct EdgeSortKey {
    confidence: f64,
    source_file: u32,
    target_file: u32,
    source_symbol: u32,
    target_symbol: u32,
    kind: u32,
    resolution: u32,
    /// Where the row currently sits in the builder's columns.
    row: u32,
}

/// Where a row with no stored resolution sorts: before every row that has one,
/// because that is where `None` sorts among `Option<String>`s.
const NO_RESOLUTION_ORDER: u32 = 0;

/// Which ids a [`GenerationEdgesBuilder`] hands out.
///
/// Not a flag on `finish`: the two answers are different claims about who owns
/// the generation's edge order, and a bare `bool` at the call site would say
/// neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeOrder {
    /// Ids follow the push order. The caller already holds its rows in the
    /// order it wants ids assigned in — which is what every hand-built index
    /// in a test means, and what a caller reading rows that are already in
    /// read order means.
    AsPushed,
    /// Ids follow the generation's read order (R4), which `finish` establishes
    /// with [`edge_read_order`]. This is what the store means: its scan reads
    /// `generation_edges` unordered, because ordering ~100k rows in SQLite's
    /// sorter costs more than ordering them here.
    ReadOrder,
}

/// Edges on their way into a [`GenerationEdges`].
///
/// Exists so the store can arrive at the adjacency **without materialising the
/// generation**: rows are pushed straight off the SQLite cursor, borrowed, and
/// what is kept per row is six `u32`s and an `f64` rather than six owned
/// `String`s. On this repository's store that is the difference between 1.25
/// billion instructions for a cold `devmap impact` and one bounded by the
/// answer.
pub struct GenerationEdgesBuilder {
    text: EdgeText,
    /// Interning maps, dropped by `finish` — `EdgeText::symbol_rank` is rebuilt
    /// in byte order there, and nothing looks a file or kind up by name after
    /// the build.
    file_rank: HashMap<Arc<str>, u32>,
    kind_rank: HashMap<Arc<str>, u32>,
    resolution_rank: HashMap<Arc<str>, u32>,
    source_symbol: Vec<u32>,
    target_symbol: Vec<u32>,
    source_file: Vec<u32>,
    target_file: Vec<u32>,
    kind: Vec<u32>,
    resolution: Vec<u32>,
    confidence: Vec<f64>,
}

impl GenerationEdgesBuilder {
    pub fn with_capacity(edges: usize) -> Self {
        Self {
            text: EdgeText::default(),
            file_rank: HashMap::new(),
            kind_rank: HashMap::new(),
            resolution_rank: HashMap::new(),
            source_symbol: Vec::with_capacity(edges),
            target_symbol: Vec::with_capacity(edges),
            source_file: Vec::with_capacity(edges),
            target_file: Vec::with_capacity(edges),
            kind: Vec::with_capacity(edges),
            resolution: Vec::with_capacity(edges),
            confidence: Vec::with_capacity(edges),
        }
    }

    /// Intern one file path, returning the rank to push rows with.
    ///
    /// Public because the store interns the `paths` table once — 1,602 rows —
    /// rather than hashing two path strings per edge. A caller that has only
    /// the text may call this per row; it is the same map either way.
    pub fn intern_file(&mut self, path: &str) -> u32 {
        intern(&mut self.file_rank, &mut self.text.files, path)
    }

    /// Intern one edge kind, refusing a spelling this binary does not know.
    ///
    /// The refusal is [`edge_kind_from_stored`]'s and happens once per distinct
    /// spelling rather than once per row, which is the only thing that changed:
    /// a store written by a binary that knows an edge kind this one does not is
    /// still refused rather than half-read.
    fn intern_kind(&mut self, label: &str) -> Result<u32, UnknownEdgeKind> {
        if let Some(rank) = self.kind_rank.get(label) {
            return Ok(*rank);
        }
        let value = edge_kind_from_stored(label)?;
        let rank = self.text.kind_labels.len() as u32;
        let label: Arc<str> = Arc::from(label);
        self.text.kind_labels.push(Arc::clone(&label));
        self.text.kind_values.push(value);
        self.kind_rank.insert(label, rank);
        Ok(rank)
    }

    /// Push one row, with its file paths already interned.
    #[allow(clippy::too_many_arguments)]
    pub fn push_ranked(
        &mut self,
        source_file: u32,
        target_file: u32,
        source_symbol: &str,
        target_symbol: &str,
        edge_kind: &str,
        confidence: f64,
        resolution: Option<&str>,
    ) -> Result<(), UnknownEdgeKind> {
        let kind = self.intern_kind(edge_kind)?;
        let source_symbol = intern(
            &mut self.text.symbol_rank,
            &mut self.text.symbols,
            source_symbol,
        );
        let target_symbol = intern(
            &mut self.text.symbol_rank,
            &mut self.text.symbols,
            target_symbol,
        );
        let resolution = match resolution {
            Some(label) => intern(
                &mut self.resolution_rank,
                &mut self.text.resolution_labels,
                label,
            ),
            None => NO_RESOLUTION,
        };
        self.source_file.push(source_file);
        self.target_file.push(target_file);
        self.source_symbol.push(source_symbol);
        self.target_symbol.push(target_symbol);
        self.kind.push(kind);
        self.resolution.push(resolution);
        self.confidence.push(confidence);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.kind.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_empty()
    }

    /// Rank every interned table by byte order and remap the columns onto it.
    ///
    /// Interning assigns ranks in first-seen order; [`edge_read_order`] needs
    /// them in byte order, because that is the order the SQL it replaces got
    /// from SQLite's BINARY collation. Sorting the *tables* — 17,869 symbols,
    /// 1,602 paths, 8 kinds on this repository — and remapping the columns is
    /// one sort of the distinct text instead of ~400,000 string comparisons
    /// inside the row sort.
    fn rank_by_bytes(&mut self) {
        fn reorder(names: &mut Vec<Arc<str>>, columns: [&mut Vec<u32>; 2]) {
            let mut order: Vec<u32> = (0..names.len() as u32).collect();
            order
                .sort_unstable_by(|left, right| names[*left as usize].cmp(&names[*right as usize]));
            let mut new_rank = vec![0u32; names.len()];
            for (rank, old) in order.iter().enumerate() {
                new_rank[*old as usize] = rank as u32;
            }
            let sorted: Vec<Arc<str>> = order
                .iter()
                .map(|old| Arc::clone(&names[*old as usize]))
                .collect();
            *names = sorted;
            for column in columns {
                for slot in column.iter_mut() {
                    *slot = new_rank[*slot as usize];
                }
            }
        }

        reorder(
            &mut self.text.files,
            [&mut self.source_file, &mut self.target_file],
        );
        reorder(
            &mut self.text.symbols,
            [&mut self.source_symbol, &mut self.target_symbol],
        );
        // The `NO_RESOLUTION` sentinel is not a rank and must not be remapped
        // as one, so the resolution column is reordered through a guard rather
        // than through `reorder`'s straight lookup.
        {
            let names = &mut self.text.resolution_labels;
            let mut order: Vec<u32> = (0..names.len() as u32).collect();
            order
                .sort_unstable_by(|left, right| names[*left as usize].cmp(&names[*right as usize]));
            let mut new_rank = vec![0u32; names.len()];
            for (rank, old) in order.iter().enumerate() {
                new_rank[*old as usize] = rank as u32;
            }
            *names = order
                .iter()
                .map(|old| Arc::clone(&names[*old as usize]))
                .collect();
            for slot in self.resolution.iter_mut() {
                if *slot != NO_RESOLUTION {
                    *slot = new_rank[*slot as usize];
                }
            }
        }
        // The kind label table carries a parallel `EdgeKind` column, so it is
        // permuted with its own names rather than through `reorder`.
        let mut order: Vec<u32> = (0..self.text.kind_labels.len() as u32).collect();
        order.sort_unstable_by(|left, right| {
            self.text.kind_labels[*left as usize].cmp(&self.text.kind_labels[*right as usize])
        });
        let mut new_rank = vec![0u32; order.len()];
        for (rank, old) in order.iter().enumerate() {
            new_rank[*old as usize] = rank as u32;
        }
        let mut labels = Vec::with_capacity(order.len());
        let mut values = Vec::with_capacity(order.len());
        for old in &order {
            labels.push(Arc::clone(&self.text.kind_labels[*old as usize]));
            values.push(self.text.kind_values[*old as usize]);
        }
        self.text.kind_labels = labels;
        self.text.kind_values = values;
        for slot in self.kind.iter_mut() {
            *slot = new_rank[*slot as usize];
        }
    }

    /// Assign ids and build the adjacency, reconstructing every edge's
    /// evidence tier from the row.
    ///
    /// The only reading a caller that does not hold the generation's
    /// resolution column can support, and every entry says so of itself — see
    /// [`reconstructed_resolution`]. It gets `Structural` wrong on
    /// purpose-built edges whose endpoints share a file, and `ImportScoped`
    /// wrong on every cross-file edge; that is what "this generation did not
    /// store its evidence" looks like when it is said out loud instead of
    /// guessed over.
    ///
    /// `analysis` must describe the same generation as the rows — see
    /// [`GenerationEdges::analysis`]. A hand-built index in a test passes
    /// `None`, which is the truth for one.
    pub fn finish(self, analysis: Option<AnalysisDisclosure>, order: EdgeOrder) -> GenerationEdges {
        self.finish_with(analysis, order, false)
    }

    /// [`Self::finish`], decoding `generation_edges.resolution` instead of
    /// reconstructing it.
    ///
    /// What the store uses, because the store has the column. An unknown
    /// spelling is an error, never a default: it means the generation was
    /// written by a binary that knows a tier this one does not, and quietly
    /// rounding it to some neighbouring tier would put a confidence claim on an
    /// edge whose evidence this binary cannot read. Decoded once per *distinct*
    /// label — seven of them on this repository — rather than once per row.
    pub fn finish_with_stored_evidence(
        self,
        analysis: Option<AnalysisDisclosure>,
        order: EdgeOrder,
    ) -> Result<GenerationEdges, UnknownResolutionKind> {
        // The whole refusal happens here, before anything is built: a label
        // this binary cannot read is not a partially-decoded index.
        for label in &self.text.resolution_labels {
            let _ = resolution_kind_from_stored(label)?;
        }
        Ok(self.finish_with(analysis, order, true))
    }

    /// `use_stored_evidence` is `true` when the caller wants the row's own
    /// label read back, `false` when every tier is to be reconstructed. One
    /// body, because the two answers differ in exactly one expression and
    /// everything else — the ranking, the ordering, the adjacency, the honesty
    /// count — has to be identical or the two paths are two indexes.
    fn finish_with(
        mut self,
        analysis: Option<AnalysisDisclosure>,
        order: EdgeOrder,
        use_stored_evidence: bool,
    ) -> GenerationEdges {
        // Ids are `u32`. A generation with more edges than that cannot be
        // addressed, and answering over a silently truncated prefix would be a
        // wrong answer rather than a bounded one, so it is refused by the
        // caller before it gets here; the assert documents the invariant.
        assert!(
            self.len() <= u32::MAX as usize,
            "a generation with more than u32::MAX edges cannot be indexed"
        );
        self.rank_by_bytes();
        // Build `stored_kinds` *after* `rank_by_bytes()` so its indices match
        // the byte-ordered `self.text.resolution_labels` that `self.resolution`
        // now indexes into.
        let stored_kinds: Option<Vec<StoredResolutionKind>> = use_stored_evidence.then(|| {
            self.text
                .resolution_labels
                .iter()
                .map(|label| {
                    resolution_kind_from_stored(label)
                        .expect("resolution labels validated before finish_with")
                })
                .collect()
        });
        // The symbol map is rebuilt over the byte-ordered table: interning
        // filled it with first-seen ranks, which are no longer the ranks the
        // columns hold.
        self.text.symbol_rank = self
            .text
            .symbols
            .iter()
            .enumerate()
            .map(|(rank, name)| (Arc::clone(name), rank as u32))
            .collect();

        if order == EdgeOrder::ReadOrder {
            let mut keys: Vec<EdgeSortKey> = (0..self.len())
                .map(|row| EdgeSortKey {
                    confidence: self.confidence[row],
                    source_file: self.source_file[row],
                    target_file: self.target_file[row],
                    source_symbol: self.source_symbol[row],
                    target_symbol: self.target_symbol[row],
                    kind: self.kind[row],
                    resolution: match self.resolution[row] {
                        NO_RESOLUTION => NO_RESOLUTION_ORDER,
                        rank => rank + 1,
                    },
                    row: row as u32,
                })
                .collect();
            keys.sort_unstable_by(edge_read_order);
            let permutation: Vec<u32> = keys.iter().map(|key| key.row).collect();
            permute(&mut self.source_symbol, &permutation);
            permute(&mut self.target_symbol, &permutation);
            permute(&mut self.source_file, &permutation);
            permute(&mut self.target_file, &permutation);
            permute(&mut self.kind, &permutation);
            permute(&mut self.resolution, &permutation);
            let confidence: Vec<f64> = permutation
                .iter()
                .map(|row| self.confidence[*row as usize])
                .collect();
            self.confidence = confidence;
        }

        // The guess a row without the column supports is always labelled as
        // one. `source_file == target_file` is a rank comparison because
        // `paths.path` is `UNIQUE` and file paths are interned by text here:
        // equal ranks are equal text.
        let reconstructed = |source_file: u32, target_file: u32| EdgeResolution {
            kind: if source_file == target_file {
                StoredResolutionKind::SameFile
            } else {
                StoredResolutionKind::UniqueGlobal
            },
            source: ResolutionSource::Reconstructed,
        };
        let resolutions: Vec<EdgeResolution> = (0..self.len())
            .map(|id| match (&stored_kinds, self.resolution[id]) {
                (Some(kinds), label) if label != NO_RESOLUTION => EdgeResolution {
                    kind: kinds[label as usize],
                    source: ResolutionSource::Stored,
                },
                _ => reconstructed(self.source_file[id], self.target_file[id]),
            })
            .collect();

        // The read-side half of the honesty invariant. On the way in,
        // `ResolvedEdge::resolved` makes `confidence` a function of the
        // resolution; here the two are read back separately and compared, so a
        // row whose confidence no longer matches the evidence it names — a
        // tampered store, a bug in a writer, a migration that touched one
        // column — is counted rather than trusted. Only a *stored* kind can be
        // judged: a reconstructed one is a guess about the row, and a guess
        // cannot convict the row of disagreeing with it. Compared in
        // milliconfidence for the reason `Confidence::to_millis` exists.
        let confidence: Vec<f32> = self.confidence.iter().map(|value| *value as f32).collect();
        let confidence_mismatches = confidence
            .iter()
            .zip(&resolutions)
            .filter(|(value, resolution)| {
                resolution.source == ResolutionSource::Stored
                    && confidence_millis(**value) != resolution.kind.confidence().to_millis()
            })
            .count();

        let symbol_ranks = self.text.symbols.len();
        let file_ranks = self.text.files.len();
        GenerationEdges {
            by_source_symbol: Adjacency::build(&self.source_symbol, symbol_ranks),
            by_target_symbol: Adjacency::build(&self.target_symbol, symbol_ranks),
            by_source_file: Adjacency::build(&self.source_file, file_ranks),
            by_target_file: Adjacency::build(&self.target_file, file_ranks),
            source_symbol: self.source_symbol,
            target_symbol: self.target_symbol,
            source_file: self.source_file,
            target_file: self.target_file,
            kind: self.kind,
            resolution: self.resolution,
            confidence,
            resolutions,
            confidence_mismatches,
            text: self.text,
            analysis,
            generation: None,
            empty: Vec::new(),
        }
    }
}

/// Intern `value` into `names`, returning its rank.
///
/// One allocation per *distinct* string: the rank table and the lookup map
/// share the same `Arc<str>`. Interning it twice — once as the name, once as
/// the key — was three copies of every symbol by the time `finish` rebuilt the
/// map over the byte-ordered table, which on a generation with as many symbols
/// as edges is the per-edge cost this whole shape exists to remove.
fn intern(ranks: &mut HashMap<Arc<str>, u32>, names: &mut Vec<Arc<str>>, value: &str) -> u32 {
    if let Some(rank) = ranks.get(value) {
        return *rank;
    }
    let rank = names.len() as u32;
    let name: Arc<str> = Arc::from(value);
    names.push(Arc::clone(&name));
    ranks.insert(name, rank);
    rank
}

/// Rewrite `column` so that slot `i` holds what slot `permutation[i]` held.
fn permute(column: &mut Vec<u32>, permutation: &[u32]) {
    let reordered: Vec<u32> = permutation
        .iter()
        .map(|row| column[*row as usize])
        .collect();
    *column = reordered;
}

/// One generation's edges, with the adjacency a bounded walk needs.
///
/// Edge ids are `0..len`, and every id list this type hands out is ascending —
/// which is to say, in the generation's own stable edge order (`confidence
/// DESC, source path, target path, symbols, kind`). That order is the final
/// tie-break of every answer derived from a walk, so it is part of the contract
/// and not an accident of the container (R4).
///
/// # Columns, not rows
///
/// The edges are held as parallel rank columns over an [`EdgeText`], not as a
/// `Vec<StoredEdge>`. A generation's rows are mostly repetition — 102,239 edges
/// over 17,869 symbols, 1,602 paths and 8 kinds on this repository — and the
/// row shape paid for that repetition twice: once materialising six owned
/// `String`s per edge, and again hashing four of them per edge to build the
/// adjacency. A one-shot `devmap impact` paid all of it to answer a question
/// whose answer is a few hundred edges, and never asked a second question to
/// amortise it against.
///
/// What a caller needs a *row* for — [`Self::stored_edge`] — it still gets, one
/// row at a time, for the edges its answer actually contains.
pub struct GenerationEdges {
    text: EdgeText,
    /// Per edge, in id order: the ranks of its two symbols, its two files, its
    /// kind, and its stored resolution label ([`NO_RESOLUTION`] for SQL NULL).
    source_symbol: Vec<u32>,
    target_symbol: Vec<u32>,
    source_file: Vec<u32>,
    target_file: Vec<u32>,
    kind: Vec<u32>,
    resolution: Vec<u32>,
    confidence: Vec<f32>,
    /// The evidence tier behind each edge, decoded once, in edge-id order.
    ///
    /// Travels with the adjacency for the same reason `analysis` does: a
    /// consumer holding an edge has to be able to ask what it was resolved by
    /// *and* whether that answer was read or reconstructed, and taking the two
    /// from separate reads lets them describe different generations.
    resolutions: Vec<EdgeResolution>,
    /// How many edges with a *stored* kind carry a confidence that kind does
    /// not entitle. Zero on every generation a correct writer produced; the
    /// number is reported, never repaired, because the row is the evidence.
    confidence_mismatches: usize,
    /// How much of the corpus the generation that produced these edges
    /// actually read, travelling with the adjacency rather than beside it.
    ///
    /// A walk over this index is only as complete as the graph it walks, and
    /// the two facts have to come from one generation or the qualification
    /// describes a different snapshot than the answer. Holding it here is what
    /// makes that structural: there is no way to obtain the adjacency without
    /// it. `None` means the disclosure could not be read, which is a distinct
    /// answer from a disclosure saying coverage was complete.
    analysis: Option<AnalysisDisclosure>,
    /// The generation these edges were read from, when the store loaded them.
    ///
    /// `None` for an index built by hand. A caller that pairs a walk with a
    /// ledger read needs the id to make both describe one generation, and
    /// without it must say the paired read could not run.
    generation: Option<u32>,
    by_source_symbol: Adjacency,
    by_target_symbol: Adjacency,
    by_source_file: Adjacency,
    by_target_file: Adjacency,
    empty: Vec<u32>,
}

impl std::fmt::Debug for GenerationEdges {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GenerationEdges")
            .field("edges", &self.len())
            .field("symbols", &self.text.symbols.len())
            .field("files", &self.text.files.len())
            .finish()
    }
}

impl GenerationEdges {
    /// Index `edges`.
    ///
    /// Fails on an unknown edge kind, exactly where the old per-request
    /// conversion failed, so a store from a newer binary is refused rather than
    /// half-read.
    ///
    /// Ids follow the order `edges` is already in — see [`EdgeOrder::AsPushed`].
    /// The store does not come through here: it pushes rows straight off its
    /// cursor into a [`GenerationEdgesBuilder`], because materialising the
    /// `StoredEdge`s this takes is the cost the columns exist to remove.
    ///
    /// `analysis` must describe the same generation as `edges`. It is a
    /// parameter rather than something set afterwards so the production caller
    /// cannot build an index and forget it; a hand-built index in a test passes
    /// `None`, which is the truth for one.
    pub fn build(
        edges: Arc<Vec<StoredEdge>>,
        analysis: Option<AnalysisDisclosure>,
    ) -> Result<Self, UnknownEdgeKind> {
        let mut builder = GenerationEdgesBuilder::with_capacity(edges.len());
        for edge in edges.iter() {
            let source_file = builder.intern_file(&edge.source_file);
            let target_file = builder.intern_file(&edge.target_file);
            builder.push_ranked(
                source_file,
                target_file,
                &edge.source_symbol,
                &edge.target_symbol,
                &edge.edge_kind,
                edge.confidence as f64,
                edge.resolution.as_deref(),
            )?;
        }
        Ok(builder.finish(analysis, EdgeOrder::AsPushed))
    }

    /// The coverage disclosure of the generation these edges came from.
    ///
    /// `None` is "could not be read", not "complete" — see the field.
    pub fn analysis(&self) -> Option<&AnalysisDisclosure> {
        self.analysis.as_ref()
    }

    /// The generation the store read these edges from; `None` when built by
    /// hand. See the field.
    pub fn generation(&self) -> Option<u32> {
        self.generation
    }

    /// Label the index with the generation its rows came from. Store-only:
    /// the store is the one reader that knows.
    pub fn with_generation(mut self, generation: u32) -> Self {
        self.generation = Some(generation);
        self
    }

    pub fn len(&self) -> usize {
        self.kind.len()
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_empty()
    }

    /// The row behind an id, materialised.
    ///
    /// The one place a `StoredEdge` is built, and it is built per *answer*
    /// edge rather than per generation edge. Everything a walk needs — the two
    /// symbols, the two paths, the kind, the confidence — is available without
    /// this ([`Self::source_symbol`] and friends borrow the interned text), so
    /// the rows a query pays for are the rows it reports.
    pub fn stored_edge(&self, id: u32) -> StoredEdge {
        StoredEdge {
            source_file: self.source_file(id).to_string(),
            target_file: self.target_file(id).to_string(),
            source_symbol: self.source_symbol(id).to_string(),
            target_symbol: self.target_symbol(id).to_string(),
            edge_kind: self.kind_label(id).to_string(),
            confidence: self.confidence(id),
            resolution: self.resolution_label(id).map(str::to_string),
        }
    }

    /// Every row of the generation, in read order.
    ///
    /// The whole-generation materialisation, kept for the two callers that
    /// genuinely need every row — `Store::latest_edges` and the whole-set
    /// conversion behind `trace_between` — and named so that adding a third is
    /// a decision rather than an accident.
    pub fn stored_edges(&self) -> Vec<StoredEdge> {
        (0..self.len() as u32)
            .map(|id| self.stored_edge(id))
            .collect()
    }

    pub fn source_symbol(&self, id: u32) -> &str {
        &self.text.symbols[self.source_symbol[id as usize] as usize]
    }

    pub fn target_symbol(&self, id: u32) -> &str {
        &self.text.symbols[self.target_symbol[id as usize] as usize]
    }

    pub fn source_file(&self, id: u32) -> &str {
        &self.text.files[self.source_file[id as usize] as usize]
    }

    pub fn target_file(&self, id: u32) -> &str {
        &self.text.files[self.target_file[id as usize] as usize]
    }

    pub fn confidence(&self, id: u32) -> f32 {
        self.confidence[id as usize]
    }

    pub fn kind(&self, id: u32) -> EdgeKind {
        self.text.kind_values[self.kind[id as usize] as usize]
    }

    /// The edge kind as the store spells it.
    pub fn kind_label(&self, id: u32) -> &str {
        &self.text.kind_labels[self.kind[id as usize] as usize]
    }

    /// `generation_edges.resolution` as stored, or `None` on a row written
    /// before the column existed.
    pub fn resolution_label(&self, id: u32) -> Option<&str> {
        let label = self.resolution[id as usize];
        if label == NO_RESOLUTION {
            None
        } else {
            Some(&self.text.resolution_labels[label as usize])
        }
    }

    /// The evidence tier behind an edge, and whether it was read or guessed.
    pub fn resolution(&self, id: u32) -> EdgeResolution {
        self.resolutions[id as usize]
    }

    /// Stored edges whose confidence contradicts the resolution kind the store
    /// recorded for them. See the field.
    pub fn confidence_mismatches(&self) -> usize {
        self.confidence_mismatches
    }

    /// Whether the confidence floor admits this edge.
    pub fn admits(&self, id: u32, min_confidence: f32) -> bool {
        admits(self.confidence(id), min_confidence)
    }

    /// Distinct symbols on one side, each with the ids of its edges.
    ///
    /// Iterated by the traversal-start matcher, which has to run a predicate
    /// per *distinct symbol* rather than per edge: the corpus this exists for
    /// has 41,276 symbols and 271,543 edges. Symbols with no edge on the asked
    /// side are skipped, as the per-side maps this replaced never held them.
    pub fn symbols(&self, reverse: bool) -> impl Iterator<Item = (&str, &[u32])> {
        let adjacency = if reverse {
            &self.by_target_symbol
        } else {
            &self.by_source_symbol
        };
        (0..adjacency.ranks() as u32).filter_map(move |rank| {
            let ids = adjacency.run(rank);
            if ids.is_empty() {
                None
            } else {
                Some((&*self.text.symbols[rank as usize], ids))
            }
        })
    }

    /// Distinct file paths on one side, each with the ids of its edges.
    pub fn files(&self, reverse: bool) -> impl Iterator<Item = (&str, &[u32])> {
        let adjacency = if reverse {
            &self.by_target_file
        } else {
            &self.by_source_file
        };
        (0..adjacency.ranks() as u32).filter_map(move |rank| {
            let ids = adjacency.run(rank);
            if ids.is_empty() {
                None
            } else {
                Some((&*self.text.files[rank as usize], ids))
            }
        })
    }

    /// Ids of the edges leaving `symbol`, ascending.
    pub fn from_source_symbol(&self, symbol: &str) -> &[u32] {
        match self.text.symbol_rank.get(symbol) {
            Some(rank) => self.by_source_symbol.run(*rank),
            None => &self.empty,
        }
    }

    /// Ids of the edges entering `symbol`, ascending.
    pub fn into_target_symbol(&self, symbol: &str) -> &[u32] {
        match self.text.symbol_rank.get(symbol) {
            Some(rank) => self.by_target_symbol.run(*rank),
            None => &self.empty,
        }
    }

    /// Ids of the edges originating in `path`, ascending.
    pub fn from_source_file(&self, path: &str) -> &[u32] {
        match self.text.files.binary_search_by(|f| f.as_ref().cmp(path)) {
            Ok(rank) => self.by_source_file.run(rank as u32),
            Err(_) => &self.empty,
        }
    }

    /// Ids of the edges targeting `path`, ascending.
    pub fn into_target_file(&self, path: &str) -> &[u32] {
        match self.text.files.binary_search_by(|f| f.as_ref().cmp(path)) {
            Ok(rank) => self.by_target_file.run(rank as u32),
            Err(_) => &self.empty,
        }
    }

    /// All distinct file paths referenced by edges in this generation, sorted in byte order.
    pub fn all_files(&self) -> &[Arc<str>] {
        &self.text.files
    }

    /// Number of distinct ranked symbols in this generation's edge index.
    pub fn symbol_count(&self) -> usize {
        self.text.symbols.len()
    }

    /// Look up the dense CSR node rank (`0..symbol_count`) for `symbol`.
    pub fn symbol_rank(&self, symbol: &str) -> Option<u32> {
        self.text.symbol_rank.get(symbol).copied()
    }

    /// Look up the symbol name for a dense CSR node rank (`0..symbol_count`).
    pub fn symbol_at_rank(&self, rank: u32) -> Option<&str> {
        self.text.symbols.get(rank as usize).map(|s| &**s)
    }

    /// Materialize this generation's symbol adjacency into a flat zero-copy
    /// [`crate::csr::CsrGraphWriter`] stamped with `self.generation().unwrap_or(0)`.
    pub fn to_csr_writer(&self) -> crate::csr::CsrGraphWriter {
        use crate::csr::{CsrGraphWriter, CsrNodeRecord, IncrementalDigestEngine};
        let gen = u64::from(self.generation.unwrap_or(0));
        let mut writer = CsrGraphWriter::new(gen);
        for (rank, sym) in self.text.symbols.iter().enumerate() {
            let out_edges = self.by_source_symbol.run(rank as u32);
            let file_hash = out_edges
                .first()
                .map(|&eid| {
                    let f = self.source_file(eid);
                    IncrementalDigestEngine::hash_bytes(f.as_bytes())
                })
                .unwrap_or(0);
            writer.add_node(CsrNodeRecord {
                node_id: rank as u32,
                kind: 0,
                flags: 0,
                out_degree: out_edges.len() as u32,
                _reserved: 0,
                name_hash: IncrementalDigestEngine::hash_bytes(sym.as_bytes()),
                file_path_hash: file_hash,
            });
        }
        for id in 0..self.len() {
            let src = self.source_symbol[id];
            let dst = self.target_symbol[id];
            let attr = confidence_millis(self.confidence[id]).clamp(0, i64::from(u16::MAX)) as u16;
            writer.add_edge(src, dst, attr);
        }
        writer
    }

    /// Build an in-memory zero-copy [`crate::csr::CsrGraphReader`] directly from this index.
    pub fn to_csr_reader(&self) -> anyhow::Result<crate::csr::CsrGraphReader> {
        crate::csr::CsrGraphReader::from_bytes(self.to_csr_writer().build())
    }

    /// A one-direction view a bounded walk can consume.
    ///
    /// The direction travels with the view, so a walk cannot be given a
    /// direction that disagrees with the adjacency it reads — see
    /// [`GraphIndex::reverse`]. Three words over the shared index, so a caller
    /// that needs both directions holds both for the cost of two pointers.
    pub fn directed(&self, reverse: bool, min_confidence: f32) -> DirectedEdges<'_> {
        DirectedEdges {
            index: self,
            reverse,
            min_confidence,
        }
    }
}
/// One direction of a [`GenerationEdges`], under one confidence floor.
pub struct DirectedEdges<'a> {
    index: &'a GenerationEdges,
    reverse: bool,
    min_confidence: f32,
}

impl DirectedEdges<'_> {
    /// The confidence floor this view was built with.
    pub fn min_confidence(&self) -> f32 {
        self.min_confidence
    }
}

impl GraphIndex for DirectedEdges<'_> {
    fn reverse(&self) -> bool {
        self.reverse
    }

    fn neighbors(&self, node: &str) -> &[u32] {
        if self.reverse {
            self.index.into_target_symbol(node)
        } else {
            self.index.from_source_symbol(node)
        }
    }

    fn edge(&self, id: u32) -> EdgeView<'_> {
        EdgeView {
            source_symbol: self.index.source_symbol(id),
            target_symbol: self.index.target_symbol(id),
            source_file: self.index.source_file(id),
            target_file: self.index.target_file(id),
            kind: self.index.kind(id),
        }
    }

    fn kind_label(&self, id: u32) -> &str {
        self.index.kind_label(id)
    }

    fn admits(&self, id: u32) -> bool {
        self.index.admits(id, self.min_confidence)
    }
}

/// Binary format version for `generation_edge_snapshots.snapshot_blob`.
///
/// Format v2 (schema v40) replaces raw uncompressed u32 columns and redundant
/// adjacency arrays with front-coded string tables, zigzag-delta per-symbol
/// file ranks, and a delta-LEB128 varint CSR compressed with zstd level 3.
pub const EDGE_SNAPSHOT_FORMAT_VERSION: u32 = 2;

const EDGE_SNAPSHOT_FORMAT_V1: u32 = 1;
const EDGE_SNAPSHOT_ZSTD_LEVEL: i32 = 3;

const EDGE_SNAPSHOT_MAGIC: [u8; 4] = *b"DMES";

/// Upper bound on the decompressed size of a stored edge snapshot blob.
/// Bounds allocation against hostile or corrupted frame headers.
const MAX_EDGE_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;

impl GenerationEdges {
    /// Encode this precomputed edge index into a compact v2 front-coded
    /// delta-LEB128 varint CSR blob compressed with zstd-3 (with checksum),
    /// keyed to `generation_id`.
    pub fn encode_snapshot(&self, generation_id: u32) -> Result<Vec<u8>, String> {
        let edge_count = u32::try_from(self.len())
            .map_err(|_| "edge count exceeds u32::MAX for snapshot encoding".to_string())?;
        let confidence_mismatches = u32::try_from(self.confidence_mismatches)
            .map_err(|_| "confidence mismatch count exceeds u32::MAX".to_string())?;

        let num_symbols = self.text.symbols.len();
        let num_files = self.text.files.len();

        // Precompute each symbol's primary file rank (first observed file rank
        // when appearing as source or target). Almost every symbol belongs to a
        // single file, so storing one file rank per symbol plus a tiny sparse
        // exception list eliminates 2x per-edge file columns.
        let mut symbol_file: Vec<u32> = vec![u32::MAX; num_symbols];
        for id in 0..self.len() {
            let s = self.source_symbol[id] as usize;
            if symbol_file[s] == u32::MAX {
                symbol_file[s] = self.source_file[id];
            }
            let t = self.target_symbol[id] as usize;
            if symbol_file[t] == u32::MAX {
                symbol_file[t] = self.target_file[id];
            }
        }
        for f in &mut symbol_file {
            if *f == u32::MAX {
                *f = 0;
            }
        }

        // Pre-parse resolution labels to check whether each edge's confidence
        // matches its resolution's standard confidence (0 bytes on the wire for
        // the common case).
        let stored_kinds: Vec<StoredResolutionKind> = self
            .text
            .resolution_labels
            .iter()
            .map(|label| {
                resolution_kind_from_stored(label)
                    .map_err(|err| format!("invalid resolution kind during snapshot encode: {err}"))
            })
            .collect::<Result<Vec<_>, _>>()?;

        let mut raw = Vec::with_capacity(
            32 + num_symbols * 16 + num_files * 16 + self.len().saturating_mul(4),
        );

        raw.extend_from_slice(&EDGE_SNAPSHOT_MAGIC);
        raw.extend_from_slice(&EDGE_SNAPSHOT_FORMAT_VERSION.to_le_bytes());
        raw.extend_from_slice(&generation_id.to_le_bytes());
        raw.extend_from_slice(&edge_count.to_le_bytes());
        raw.extend_from_slice(&confidence_mismatches.to_le_bytes());

        write_front_coded_strings(&mut raw, &self.text.symbols)?;
        write_front_coded_strings(&mut raw, &self.text.files)?;
        write_front_coded_strings(&mut raw, &self.text.kind_labels)?;
        write_front_coded_strings(&mut raw, &self.text.resolution_labels)?;

        // Zigzag-delta LEB128 for symbol_file[0..num_symbols].
        let mut prev_file: i64 = 0;
        for &f in &symbol_file {
            let cur = i64::from(f);
            write_uleb128_u64(&mut raw, zigzag_encode(cur - prev_file));
            prev_file = cur;
        }

        // Delta-LEB128 varint CSR grouped by source_symbol.
        let mut src_file_exceptions: Vec<(u32, u32)> = Vec::new();
        let mut tgt_file_exceptions: Vec<(u32, u32)> = Vec::new();
        let mut confidence_exceptions: Vec<(u32, f32)> = Vec::new();
        let mut out_edges: Vec<u32> = Vec::new();
        let mut csr_idx: u32 = 0;

        for u in 0..num_symbols {
            let run = self.by_source_symbol.run(u as u32);
            write_uleb128_u32(&mut raw, run.len() as u32);
            if run.is_empty() {
                continue;
            }
            out_edges.clear();
            out_edges.extend_from_slice(run);
            out_edges.sort_unstable_by(|&a, &b| {
                let a = a as usize;
                let b = b as usize;
                self.target_symbol[a]
                    .cmp(&self.target_symbol[b])
                    .then_with(|| self.kind[a].cmp(&self.kind[b]))
                    .then_with(|| self.resolution[a].cmp(&self.resolution[b]))
                    .then_with(|| self.source_file[a].cmp(&self.source_file[b]))
                    .then_with(|| self.target_file[a].cmp(&self.target_file[b]))
                    .then_with(|| {
                        self.confidence[a]
                            .to_bits()
                            .cmp(&self.confidence[b].to_bits())
                    })
            });

            let u_file = symbol_file[u];
            let mut prev_target: u32 = 0;
            for &eid in &out_edges {
                let id = eid as usize;
                let tgt = self.target_symbol[id];
                write_uleb128_u32(&mut raw, tgt - prev_target);
                prev_target = tgt;

                let k = self.kind[id];
                let res_raw = self.resolution[id];
                let res_code = if res_raw == NO_RESOLUTION {
                    0u32
                } else {
                    res_raw + 1
                };
                if k < 15 && res_code < 15 {
                    raw.push(((k as u8) << 4) | (res_code as u8));
                } else {
                    raw.push(0xFF);
                    write_uleb128_u32(&mut raw, k);
                    write_uleb128_u32(&mut raw, res_code);
                }

                if self.source_file[id] != u_file {
                    src_file_exceptions.push((csr_idx, self.source_file[id]));
                }
                if self.target_file[id] != symbol_file[tgt as usize] {
                    tgt_file_exceptions.push((csr_idx, self.target_file[id]));
                }
                let standard_conf = if res_raw != NO_RESOLUTION {
                    Some(stored_kinds[res_raw as usize].confidence().persist_real() as f32)
                } else {
                    None
                };
                if standard_conf.map(f32::to_bits) != Some(self.confidence[id].to_bits()) {
                    confidence_exceptions.push((csr_idx, self.confidence[id]));
                }
                csr_idx += 1;
            }
        }

        // Write sparse exception lists with delta-coded edge indices.
        write_uleb128_u32(&mut raw, src_file_exceptions.len() as u32);
        let mut prev_idx = 0u32;
        for (idx, file_rank) in src_file_exceptions {
            write_uleb128_u32(&mut raw, idx - prev_idx);
            write_uleb128_u32(&mut raw, file_rank);
            prev_idx = idx;
        }

        write_uleb128_u32(&mut raw, tgt_file_exceptions.len() as u32);
        prev_idx = 0;
        for (idx, file_rank) in tgt_file_exceptions {
            write_uleb128_u32(&mut raw, idx - prev_idx);
            write_uleb128_u32(&mut raw, file_rank);
            prev_idx = idx;
        }

        write_uleb128_u32(&mut raw, confidence_exceptions.len() as u32);
        prev_idx = 0;
        for (idx, conf) in confidence_exceptions {
            write_uleb128_u32(&mut raw, idx - prev_idx);
            raw.extend_from_slice(&conf.to_le_bytes());
            prev_idx = idx;
        }

        if raw.len() > MAX_EDGE_SNAPSHOT_BYTES {
            return Err(format!(
                "edge snapshot raw size {} exceeds {MAX_EDGE_SNAPSHOT_BYTES}-byte limit",
                raw.len()
            ));
        }

        let mut compressor = zstd::bulk::Compressor::new(EDGE_SNAPSHOT_ZSTD_LEVEL)
            .map_err(|err| format!("zstd compressor init failed: {err}"))?;
        compressor
            .include_checksum(true)
            .map_err(|err| format!("zstd checksum enable failed: {err}"))?;
        compressor
            .compress(&raw)
            .map_err(|err| format!("zstd snapshot compress failed: {err}"))
    }

    /// Decode and strictly validate a binary snapshot blob produced by
    /// [`Self::encode_snapshot`]. Supports both format v2 (delta-varint CSR)
    /// and legacy format v1.
    pub fn decode_snapshot(
        compressed: &[u8],
        expected_generation: u32,
        analysis: Option<AnalysisDisclosure>,
    ) -> Result<Self, String> {
        let declared = zstd::zstd_safe::get_frame_content_size(compressed)
            .map_err(|_| "corrupt zstd frame header in edge snapshot".to_string())?
            .ok_or_else(|| "edge snapshot zstd frame declares no content size".to_string())?;
        let declared_len = usize::try_from(declared)
            .map_err(|_| "edge snapshot declared size overflows usize".to_string())?;
        if declared_len > MAX_EDGE_SNAPSHOT_BYTES {
            return Err(format!(
                "edge snapshot declared size {declared_len} exceeds {MAX_EDGE_SNAPSHOT_BYTES}-byte limit"
            ));
        }
        let mut decompressor = zstd::bulk::Decompressor::new()
            .map_err(|err| format!("zstd decompressor init failed: {err}"))?;
        let raw = decompressor
            .decompress(compressed, declared_len)
            .map_err(|err| format!("zstd snapshot decompress failed: {err}"))?;
        if raw.len() != declared_len {
            return Err(format!(
                "edge snapshot decompressed to {} bytes, expected {declared_len}",
                raw.len()
            ));
        }

        let mut cur = SnapshotCursor::new(&raw);
        let magic = cur.read_bytes(4)?;
        if magic != EDGE_SNAPSHOT_MAGIC {
            return Err("invalid edge snapshot magic".to_string());
        }
        let format_version = cur.read_u32()?;
        let generation_id = cur.read_u32()?;
        if generation_id != expected_generation {
            return Err(format!(
                "edge snapshot generation {generation_id} does not match expected {expected_generation}"
            ));
        }
        let edge_count = cur.read_u32()? as usize;
        let stored_mismatches = cur.read_u32()? as usize;

        if format_version == EDGE_SNAPSHOT_FORMAT_V1 {
            return Self::decode_snapshot_v1(
                &mut cur,
                generation_id,
                edge_count,
                stored_mismatches,
                analysis,
            );
        }
        if format_version != EDGE_SNAPSHOT_FORMAT_VERSION {
            return Err(format!(
                "unsupported edge snapshot format version {format_version}"
            ));
        }

        let symbols = read_front_coded_strings(&mut cur)?;
        let files = read_front_coded_strings(&mut cur)?;
        let kind_labels = read_front_coded_strings(&mut cur)?;
        let resolution_labels = read_front_coded_strings(&mut cur)?;

        let mut kind_values = Vec::with_capacity(kind_labels.len());
        for label in &kind_labels {
            kind_values.push(
                edge_kind_from_stored(label)
                    .map_err(|err| format!("invalid edge kind in snapshot: {err}"))?,
            );
        }
        let mut stored_kinds = Vec::with_capacity(resolution_labels.len());
        for label in &resolution_labels {
            stored_kinds.push(
                resolution_kind_from_stored(label)
                    .map_err(|err| format!("invalid resolution kind in snapshot: {err}"))?,
            );
        }
        let standard_confidences: Vec<f32> = stored_kinds
            .iter()
            .map(|k| k.confidence().persist_real() as f32)
            .collect();

        let sym_len = symbols.len() as u32;
        let file_len = files.len() as u32;
        let kind_len = kind_labels.len() as u32;
        let res_len = resolution_labels.len() as u32;

        // Decode zigzag-delta symbol_file table.
        let mut symbol_file = Vec::with_capacity(symbols.len());
        let mut prev_file: i64 = 0;
        for i in 0..symbols.len() {
            let delta = zigzag_decode(cur.read_uleb128_u64()?);
            let cur_file = prev_file
                .checked_add(delta)
                .ok_or_else(|| format!("symbol_file overflow at symbol {i}"))?;
            let f = u32::try_from(cur_file)
                .map_err(|_| format!("symbol_file negative/overflow at symbol {i}"))?;
            if file_len > 0 && f >= file_len {
                return Err(format!("symbol_file[{i}] rank {f} out of bounds"));
            }
            symbol_file.push(f);
            prev_file = cur_file;
        }

        let mut source_symbol = Vec::with_capacity(edge_count);
        let mut target_symbol = Vec::with_capacity(edge_count);
        let mut source_file = Vec::with_capacity(edge_count);
        let mut target_file = Vec::with_capacity(edge_count);
        let mut kind = Vec::with_capacity(edge_count);
        let mut resolution = Vec::with_capacity(edge_count);
        let mut confidence = Vec::with_capacity(edge_count);

        for u in 0..symbols.len() {
            let deg = cur.read_uleb128_u32()? as usize;
            if source_symbol.len().saturating_add(deg) > edge_count {
                return Err("CSR edge count exceeds header edge_count".to_string());
            }
            let u_u32 = u as u32;
            let u_file = symbol_file[u];
            let mut prev_target: u32 = 0;
            for _ in 0..deg {
                let delta = cur.read_uleb128_u32()?;
                let tgt = prev_target
                    .checked_add(delta)
                    .ok_or_else(|| "CSR target_symbol delta overflow".to_string())?;
                if tgt >= sym_len {
                    return Err(format!("edge target symbol rank {tgt} out of bounds"));
                }
                prev_target = tgt;

                let packed = cur.read_bytes(1)?[0];
                let (k, res_code) = if packed == 0xFF {
                    (cur.read_uleb128_u32()?, cur.read_uleb128_u32()?)
                } else {
                    ((packed >> 4) as u32, (packed & 0x0F) as u32)
                };
                if k >= kind_len {
                    return Err(format!("edge kind rank {k} out of bounds"));
                }
                let (res_rank, default_conf) = if res_code == 0 {
                    (NO_RESOLUTION, 0.0f32)
                } else {
                    let r = res_code - 1;
                    if r >= res_len {
                        return Err(format!("edge resolution rank {r} out of bounds"));
                    }
                    (r, standard_confidences[r as usize])
                };

                source_symbol.push(u_u32);
                target_symbol.push(tgt);
                source_file.push(u_file);
                target_file.push(symbol_file[tgt as usize]);
                kind.push(k);
                resolution.push(res_rank);
                confidence.push(default_conf);
            }
        }

        if source_symbol.len() != edge_count {
            return Err(format!(
                "CSR decoded {} edges, expected {edge_count}",
                source_symbol.len()
            ));
        }

        // Apply sparse source_file exceptions.
        let src_exc_count = cur.read_uleb128_u32()? as usize;
        let mut prev_idx: u32 = 0;
        for _ in 0..src_exc_count {
            let idx = prev_idx
                .checked_add(cur.read_uleb128_u32()?)
                .ok_or_else(|| "source_file exception index overflow".to_string())?;
            let f = cur.read_uleb128_u32()?;
            if (idx as usize) >= edge_count || f >= file_len {
                return Err("source_file exception out of bounds".to_string());
            }
            source_file[idx as usize] = f;
            prev_idx = idx;
        }

        // Apply sparse target_file exceptions.
        let tgt_exc_count = cur.read_uleb128_u32()? as usize;
        prev_idx = 0;
        for _ in 0..tgt_exc_count {
            let idx = prev_idx
                .checked_add(cur.read_uleb128_u32()?)
                .ok_or_else(|| "target_file exception index overflow".to_string())?;
            let f = cur.read_uleb128_u32()?;
            if (idx as usize) >= edge_count || f >= file_len {
                return Err("target_file exception out of bounds".to_string());
            }
            target_file[idx as usize] = f;
            prev_idx = idx;
        }

        // Apply sparse confidence exceptions.
        let conf_exc_count = cur.read_uleb128_u32()? as usize;
        prev_idx = 0;
        for _ in 0..conf_exc_count {
            let idx = prev_idx
                .checked_add(cur.read_uleb128_u32()?)
                .ok_or_else(|| "confidence exception index overflow".to_string())?;
            let b = cur.read_bytes(4)?;
            let c = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if (idx as usize) >= edge_count || !c.is_finite() {
                return Err("confidence exception out of bounds or non-finite".to_string());
            }
            confidence[idx as usize] = c;
            prev_idx = idx;
        }

        if cur.remaining() != 0 {
            return Err(format!(
                "edge snapshot has {} trailing unread bytes",
                cur.remaining()
            ));
        }

        // Restore canonical EdgeOrder::ReadOrder so edge IDs and adjacency slices
        // are bit-for-bit identical to the SQL read order.
        if edge_count > 1 {
            let mut keys: Vec<EdgeSortKey> = (0..edge_count)
                .map(|row| EdgeSortKey {
                    confidence: f64::from(confidence[row]),
                    source_file: source_file[row],
                    target_file: target_file[row],
                    source_symbol: source_symbol[row],
                    target_symbol: target_symbol[row],
                    kind: kind[row],
                    resolution: match resolution[row] {
                        NO_RESOLUTION => NO_RESOLUTION_ORDER,
                        rank => rank + 1,
                    },
                    row: row as u32,
                })
                .collect();
            keys.sort_unstable_by(edge_read_order);
            let permutation: Vec<u32> = keys.iter().map(|key| key.row).collect();
            permute(&mut source_symbol, &permutation);
            permute(&mut target_symbol, &permutation);
            permute(&mut source_file, &permutation);
            permute(&mut target_file, &permutation);
            permute(&mut kind, &permutation);
            permute(&mut resolution, &permutation);
            let reordered_conf: Vec<f32> = permutation
                .iter()
                .map(|row| confidence[*row as usize])
                .collect();
            confidence = reordered_conf;
        }

        let mut resolutions = Vec::with_capacity(edge_count);
        let mut computed_mismatches = 0usize;
        for id in 0..edge_count {
            let label = resolution[id];
            let res = if label != NO_RESOLUTION {
                let kind_val = stored_kinds[label as usize];
                if confidence_millis(confidence[id]) != kind_val.confidence().to_millis() {
                    computed_mismatches += 1;
                }
                EdgeResolution {
                    kind: kind_val,
                    source: ResolutionSource::Stored,
                }
            } else {
                EdgeResolution {
                    kind: if source_file[id] == target_file[id] {
                        StoredResolutionKind::SameFile
                    } else {
                        StoredResolutionKind::UniqueGlobal
                    },
                    source: ResolutionSource::Reconstructed,
                }
            };
            resolutions.push(res);
        }
        if computed_mismatches != stored_mismatches {
            return Err(format!(
                "edge snapshot confidence_mismatches header ({stored_mismatches}) disagrees with edges ({computed_mismatches})"
            ));
        }

        let symbol_ranks = symbols.len();
        let file_ranks = files.len();
        let by_source_symbol = Adjacency::build(&source_symbol, symbol_ranks);
        let by_target_symbol = Adjacency::build(&target_symbol, symbol_ranks);
        let by_source_file = Adjacency::build(&source_file, file_ranks);
        let by_target_file = Adjacency::build(&target_file, file_ranks);

        let mut symbol_rank = HashMap::with_capacity(symbols.len());
        for (rank, name) in symbols.iter().enumerate() {
            symbol_rank.insert(Arc::clone(name), rank as u32);
        }

        Ok(GenerationEdges {
            text: EdgeText {
                symbols,
                symbol_rank,
                files,
                kind_labels,
                kind_values,
                resolution_labels,
            },
            source_symbol,
            target_symbol,
            source_file,
            target_file,
            kind,
            resolution,
            confidence,
            resolutions,
            confidence_mismatches: computed_mismatches,
            analysis,
            generation: Some(generation_id),
            by_source_symbol,
            by_target_symbol,
            by_source_file,
            by_target_file,
            empty: Vec::new(),
        })
    }

    fn decode_snapshot_v1(
        cur: &mut SnapshotCursor<'_>,
        generation_id: u32,
        edge_count: usize,
        stored_mismatches: usize,
        analysis: Option<AnalysisDisclosure>,
    ) -> Result<Self, String> {
        let symbols = read_string_table(cur)?;
        let files = read_string_table(cur)?;
        let kind_labels = read_string_table(cur)?;
        let resolution_labels = read_string_table(cur)?;

        let mut kind_values = Vec::with_capacity(kind_labels.len());
        for label in &kind_labels {
            kind_values.push(
                edge_kind_from_stored(label)
                    .map_err(|err| format!("invalid edge kind in snapshot: {err}"))?,
            );
        }
        let mut stored_kinds = Vec::with_capacity(resolution_labels.len());
        for label in &resolution_labels {
            stored_kinds.push(
                resolution_kind_from_stored(label)
                    .map_err(|err| format!("invalid resolution kind in snapshot: {err}"))?,
            );
        }

        let source_symbol = cur.read_u32_vec(edge_count)?;
        let target_symbol = cur.read_u32_vec(edge_count)?;
        let source_file = cur.read_u32_vec(edge_count)?;
        let target_file = cur.read_u32_vec(edge_count)?;
        let kind = cur.read_u32_vec(edge_count)?;
        let resolution = cur.read_u32_vec(edge_count)?;
        let confidence = cur.read_f32_vec(edge_count)?;

        let sym_len = symbols.len() as u32;
        let file_len = files.len() as u32;
        let kind_len = kind_labels.len() as u32;
        let res_len = resolution_labels.len() as u32;

        for id in 0..edge_count {
            if source_symbol[id] >= sym_len || target_symbol[id] >= sym_len {
                return Err(format!("edge {id} symbol rank out of bounds"));
            }
            if source_file[id] >= file_len || target_file[id] >= file_len {
                return Err(format!("edge {id} file rank out of bounds"));
            }
            if kind[id] >= kind_len {
                return Err(format!("edge {id} kind rank out of bounds"));
            }
            if resolution[id] != NO_RESOLUTION && resolution[id] >= res_len {
                return Err(format!("edge {id} resolution rank out of bounds"));
            }
            if !confidence[id].is_finite() {
                return Err(format!("edge {id} confidence is not finite"));
            }
        }

        let by_source_symbol = read_adjacency(cur, symbols.len(), edge_count)?;
        let by_target_symbol = read_adjacency(cur, symbols.len(), edge_count)?;
        let by_source_file = read_adjacency(cur, files.len(), edge_count)?;
        let by_target_file = read_adjacency(cur, files.len(), edge_count)?;

        if cur.remaining() != 0 {
            return Err(format!(
                "edge snapshot has {} trailing unread bytes",
                cur.remaining()
            ));
        }

        let mut resolutions = Vec::with_capacity(edge_count);
        let mut computed_mismatches = 0usize;
        for id in 0..edge_count {
            let label = resolution[id];
            let res = if label != NO_RESOLUTION {
                let kind_val = stored_kinds[label as usize];
                if confidence_millis(confidence[id]) != kind_val.confidence().to_millis() {
                    computed_mismatches += 1;
                }
                EdgeResolution {
                    kind: kind_val,
                    source: ResolutionSource::Stored,
                }
            } else {
                EdgeResolution {
                    kind: if source_file[id] == target_file[id] {
                        StoredResolutionKind::SameFile
                    } else {
                        StoredResolutionKind::UniqueGlobal
                    },
                    source: ResolutionSource::Reconstructed,
                }
            };
            resolutions.push(res);
        }
        if computed_mismatches != stored_mismatches {
            return Err(format!(
                "edge snapshot confidence_mismatches header ({stored_mismatches}) disagrees with edges ({computed_mismatches})"
            ));
        }

        let mut symbol_rank = HashMap::with_capacity(symbols.len());
        for (rank, name) in symbols.iter().enumerate() {
            symbol_rank.insert(Arc::clone(name), rank as u32);
        }

        Ok(GenerationEdges {
            text: EdgeText {
                symbols,
                symbol_rank,
                files,
                kind_labels,
                kind_values,
                resolution_labels,
            },
            source_symbol,
            target_symbol,
            source_file,
            target_file,
            kind,
            resolution,
            confidence,
            resolutions,
            confidence_mismatches: computed_mismatches,
            analysis,
            generation: Some(generation_id),
            by_source_symbol,
            by_target_symbol,
            by_source_file,
            by_target_file,
            empty: Vec::new(),
        })
    }
}

#[inline]
fn write_uleb128_u32(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

#[inline]
fn write_uleb128_u64(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

#[inline]
fn zigzag_encode(val: i64) -> u64 {
    ((val << 1) ^ (val >> 63)) as u64
}

#[inline]
fn zigzag_decode(val: u64) -> i64 {
    ((val >> 1) as i64) ^ (-((val & 1) as i64))
}

fn write_front_coded_strings(out: &mut Vec<u8>, strings: &[Arc<str>]) -> Result<(), String> {
    let count = u32::try_from(strings.len())
        .map_err(|_| "string table length exceeds u32::MAX".to_string())?;
    write_uleb128_u32(out, count);
    let mut prev: &[u8] = &[];
    for s in strings {
        let cur = s.as_bytes();
        let max_prefix = prev.len().min(cur.len());
        let mut shared = 0usize;
        while shared < max_prefix && prev[shared] == cur[shared] {
            shared += 1;
        }
        let suffix = &cur[shared..];
        write_uleb128_u32(
            out,
            u32::try_from(shared).map_err(|_| "prefix length exceeds u32::MAX".to_string())?,
        );
        write_uleb128_u32(
            out,
            u32::try_from(suffix.len())
                .map_err(|_| "suffix length exceeds u32::MAX".to_string())?,
        );
        out.extend_from_slice(suffix);
        prev = cur;
    }
    Ok(())
}

fn read_front_coded_strings(cur: &mut SnapshotCursor<'_>) -> Result<Vec<Arc<str>>, String> {
    let count = cur.read_uleb128_u32()? as usize;
    let mut out = Vec::with_capacity(count);
    let mut buf: Vec<u8> = Vec::new();
    for i in 0..count {
        let shared = cur.read_uleb128_u32()? as usize;
        let suffix_len = cur.read_uleb128_u32()? as usize;
        if shared > buf.len() {
            return Err(format!(
                "front-coded string {i} shared prefix {shared} exceeds previous length {}",
                buf.len()
            ));
        }
        buf.truncate(shared);
        let suffix = cur.read_bytes(suffix_len)?;
        buf.extend_from_slice(suffix);
        let text = std::str::from_utf8(&buf)
            .map_err(|err| format!("front-coded string {i} is not valid UTF-8: {err}"))?;
        out.push(Arc::from(text));
    }
    Ok(out)
}

struct SnapshotCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SnapshotCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "snapshot cursor overflow".to_string())?;
        if end > self.bytes.len() {
            return Err("unexpected end of edge snapshot".to_string());
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_uleb128_u32(&mut self) -> Result<u32, String> {
        let mut result: u32 = 0;
        let mut shift: u32 = 0;
        loop {
            let byte = self.read_bytes(1)?[0];
            if shift >= 32 || (shift == 28 && (byte & 0xF0) != 0) {
                return Err("u32 varint overflow in edge snapshot".to_string());
            }
            result |= u32::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }

    fn read_uleb128_u64(&mut self) -> Result<u64, String> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        loop {
            let byte = self.read_bytes(1)?[0];
            if shift >= 64 || (shift == 63 && (byte & 0xFE) != 0) {
                return Err("u64 varint overflow in edge snapshot".to_string());
            }
            result |= u64::from(byte & 0x7F) << shift;
            if (byte & 0x80) == 0 {
                return Ok(result);
            }
            shift += 7;
        }
    }

    fn read_u32_vec(&mut self, count: usize) -> Result<Vec<u32>, String> {
        let byte_len = count
            .checked_mul(4)
            .ok_or_else(|| "u32 slice length overflow".to_string())?;
        let slice = self.read_bytes(byte_len)?;
        let mut out = Vec::with_capacity(count);
        for chunk in slice.as_chunks::<4>().0 {
            out.push(u32::from_le_bytes(*chunk));
        }
        Ok(out)
    }

    fn read_f32_vec(&mut self, count: usize) -> Result<Vec<f32>, String> {
        let byte_len = count
            .checked_mul(4)
            .ok_or_else(|| "f32 slice length overflow".to_string())?;
        let slice = self.read_bytes(byte_len)?;
        let mut out = Vec::with_capacity(count);
        for chunk in slice.as_chunks::<4>().0 {
            out.push(f32::from_le_bytes(*chunk));
        }
        Ok(out)
    }
}

fn read_string_table(cur: &mut SnapshotCursor<'_>) -> Result<Vec<Arc<str>>, String> {
    let count = cur.read_u32()? as usize;
    let total_bytes = cur.read_u32()? as usize;
    let lengths = cur.read_u32_vec(count)?;
    let data = cur.read_bytes(total_bytes)?;
    let mut out: Vec<Arc<str>> = Vec::with_capacity(count);
    let mut offset = 0usize;
    for (idx, &len) in lengths.iter().enumerate() {
        let end = offset
            .checked_add(len as usize)
            .ok_or_else(|| "string offset overflow in edge snapshot".to_string())?;
        if end > total_bytes {
            return Err(format!("string {idx} extends past string table end"));
        }
        let s = std::str::from_utf8(&data[offset..end])
            .map_err(|_| format!("string {idx} in edge snapshot is not valid UTF-8"))?;
        if let Some(prev) = out.last() {
            if prev.as_ref() >= s {
                return Err(format!(
                    "string table in edge snapshot is not strictly sorted at index {idx}"
                ));
            }
        }
        out.push(Arc::from(s));
        offset = end;
    }
    if offset != total_bytes {
        return Err("string table byte total does not match sum of string lengths".to_string());
    }
    Ok(out)
}

fn read_adjacency(
    cur: &mut SnapshotCursor<'_>,
    ranks: usize,
    edge_count: usize,
) -> Result<Adjacency, String> {
    let offsets = cur.read_u32_vec(ranks + 1)?;
    let ids = cur.read_u32_vec(edge_count)?;
    if offsets.first().copied() != Some(0) {
        return Err("CSR adjacency offsets must start at 0".to_string());
    }
    for window in offsets.windows(2) {
        if window[0] > window[1] {
            return Err("CSR adjacency offsets are not monotonic".to_string());
        }
    }
    if offsets.last().copied().map(|v| v as usize) != Some(edge_count) {
        return Err("CSR adjacency final offset does not match edge_count".to_string());
    }
    let edge_count_u32 = edge_count as u32;
    for &id in &ids {
        if id >= edge_count_u32 {
            return Err(format!("CSR adjacency edge id {id} out of bounds"));
        }
    }
    Ok(Adjacency { offsets, ids })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edge(source: &str, target: &str, kind: &str, confidence: f32) -> StoredEdge {
        StoredEdge {
            source_file: format!("{source}.py"),
            target_file: format!("{target}.py"),
            source_symbol: source.to_string(),
            target_symbol: target.to_string(),
            edge_kind: kind.to_string(),
            confidence,
            resolution: None,
        }
    }

    #[test]
    fn every_edge_kind_this_binary_writes_round_trips_through_the_parser() {
        // The stored form is a `Debug` rendering, so the parser is only correct
        // as long as it names every variant the writer can emit. Anything new
        // fails here rather than at a user's `impact` call.
        for kind in [
            EdgeKind::Imports,
            EdgeKind::Calls,
            EdgeKind::Contains,
            EdgeKind::Defines,
            EdgeKind::Instantiates,
            EdgeKind::Extends,
            EdgeKind::Implements,
            EdgeKind::SubscribesTo,
            EdgeKind::HandlesRoute,
            EdgeKind::Registers,
            EdgeKind::WiredTo,
            EdgeKind::MemberOf,
            EdgeKind::DependsOn,
            EdgeKind::TaintFlow,
            EdgeKind::References,
        ] {
            let stored = format!("{kind:?}");
            assert_eq!(edge_kind_from_stored(&stored), Ok(kind), "{stored}");
        }
    }

    #[test]
    fn an_unknown_kind_is_refused_rather_than_dropped() {
        let error = edge_kind_from_stored("FromTheFuture").expect_err("must refuse");
        assert!(error.to_string().contains("FromTheFuture"));
        let refused =
            GenerationEdges::build(Arc::new(vec![edge("a", "b", "FromTheFuture", 1.0)]), None);
        assert!(refused.is_err(), "an index must not half-read a generation");
    }

    #[test]
    fn id_lists_are_ascending_so_the_graph_order_survives() {
        let rows = vec![
            edge("a", "b", "Calls", 1.0),
            edge("c", "b", "Calls", 0.9),
            edge("a", "d", "Calls", 0.8),
        ];
        let index = GenerationEdges::build(Arc::new(rows), None).expect("index");
        assert_eq!(index.from_source_symbol("a"), &[0, 2]);
        assert_eq!(index.into_target_symbol("b"), &[0, 1]);
        assert_eq!(index.from_source_symbol("nothing"), &[] as &[u32]);
    }

    #[test]
    fn duplicate_and_self_edges_keep_every_id() {
        let rows = vec![
            edge("a", "a", "Calls", 1.0),
            edge("a", "a", "Calls", 1.0),
            edge("a", "a", "Contains", 1.0),
        ];
        let index = GenerationEdges::build(Arc::new(rows), None).expect("index");
        assert_eq!(index.from_source_symbol("a"), &[0, 1, 2]);
        assert_eq!(index.into_target_symbol("a"), &[0, 1, 2]);
    }

    #[test]
    fn the_confidence_floor_is_the_stores_rounding_rule() {
        let rows = vec![edge("a", "b", "Calls", 0.7495)];
        let index = GenerationEdges::build(Arc::new(rows), None).expect("index");
        // Rounds to 750 >= 750: admitted, exactly as `latest_edges` admits it.
        assert!(index.admits(0, 0.75));
        assert!(!index.admits(0, 0.76));
    }

    #[test]
    fn generation_edges_roundtrips_to_csr_reader() {
        let rows = vec![
            edge("alpha", "beta", "Calls", 1.0),
            edge("alpha", "gamma", "Calls", 0.8),
            edge("beta", "delta", "Calls", 0.9),
        ];
        let index = GenerationEdges::build(Arc::new(rows), None)
            .expect("index")
            .with_generation(42);
        let reader = index.to_csr_reader().expect("csr reader");
        assert_eq!(reader.generation(), 42);
        assert_eq!(reader.node_count(), index.symbol_count());
        assert_eq!(reader.edge_count(), index.len());

        let alpha_rank = index.symbol_rank("alpha").expect("alpha rank");
        let beta_rank = index.symbol_rank("beta").expect("beta rank");
        let gamma_rank = index.symbol_rank("gamma").expect("gamma rank");
        let delta_rank = index.symbol_rank("delta").expect("delta rank");
        assert_eq!(index.symbol_at_rank(alpha_rank), Some("alpha"));

        let out = reader.outgoing_edges(alpha_rank);
        assert!(out.contains(&beta_rank));
        assert!(out.contains(&gamma_rank));
        let reach = reader.bfs_reachability(alpha_rank, 2);
        assert!(reach.contains(&delta_rank));
    }

    #[test]
    fn snapshot_encode_decode_round_trips_empty_and_populated_graphs() {
        // Empty graph
        let empty = GenerationEdges::build(Arc::new(Vec::new()), None)
            .expect("empty")
            .with_generation(7);
        let blob = empty.encode_snapshot(7).expect("encode empty");
        let decoded = GenerationEdges::decode_snapshot(&blob, 7, None).expect("decode empty");
        assert_eq!(decoded.len(), 0);
        assert_eq!(decoded.symbol_count(), 0);
        assert_eq!(decoded.generation(), Some(7));
        assert_eq!(decoded.confidence_mismatches(), 0);

        // Multi-file graph with mixed resolution kinds and forward/reverse CSR
        let mut builder = GenerationEdgesBuilder::with_capacity(4);
        let f_a = builder.intern_file("src/a.py");
        let f_b = builder.intern_file("src/b.py");
        builder
            .push_ranked(
                f_a,
                f_a,
                "a::main",
                "a::helper",
                "Calls",
                1.0,
                Some("SameFile"),
            )
            .unwrap();
        builder
            .push_ranked(
                f_a,
                f_b,
                "a::helper",
                "b::worker",
                "Calls",
                0.9,
                Some("UniqueGlobal"),
            )
            .unwrap();
        builder
            .push_ranked(
                f_b,
                f_a,
                "b::worker",
                "a::main",
                "References",
                0.4,
                Some("Dispatch"),
            )
            .unwrap();
        builder
            .push_ranked(f_b, f_b, "b::init", "b::worker", "Calls", 1.0, None)
            .unwrap();
        let original = builder
            .finish_with_stored_evidence(None, EdgeOrder::ReadOrder)
            .expect("finish")
            .with_generation(42);
        let blob = original.encode_snapshot(42).expect("encode");
        let decoded = GenerationEdges::decode_snapshot(&blob, 42, None).expect("decode");

        assert_eq!(decoded.generation(), original.generation());
        assert_eq!(decoded.len(), original.len());
        assert_eq!(decoded.symbol_count(), original.symbol_count());
        assert_eq!(
            decoded.confidence_mismatches(),
            original.confidence_mismatches()
        );
        for i in 0..original.len() as u32 {
            assert_eq!(decoded.source_file(i), original.source_file(i));
            assert_eq!(decoded.target_file(i), original.target_file(i));
            assert_eq!(decoded.source_symbol(i), original.source_symbol(i));
            assert_eq!(decoded.target_symbol(i), original.target_symbol(i));
            assert_eq!(decoded.kind(i), original.kind(i));
            assert_eq!(
                decoded.confidence(i).to_bits(),
                original.confidence(i).to_bits()
            );
            assert_eq!(decoded.resolution(i), original.resolution(i));
        }
        for rank in 0..original.symbol_count() as u32 {
            let sym = original.symbol_at_rank(rank).unwrap();
            assert_eq!(decoded.symbol_at_rank(rank), Some(sym));
            assert_eq!(
                decoded.from_source_symbol(sym),
                original.from_source_symbol(sym)
            );
            assert_eq!(
                decoded.into_target_symbol(sym),
                original.into_target_symbol(sym)
            );
        }
    }

    #[test]
    fn snapshot_decode_rejects_corrupt_and_mismatched_payloads() {
        let rows = vec![
            edge("alpha", "beta", "Calls", 1.0),
            edge("beta", "gamma", "Calls", 0.9),
        ];
        let index = GenerationEdges::build(Arc::new(rows), None)
            .expect("index")
            .with_generation(9);
        let blob = index.encode_snapshot(9).expect("encode");

        // Wrong expected generation ID
        assert!(GenerationEdges::decode_snapshot(&blob, 10, None).is_err());

        // Corrupt zstd frame / truncated bytes
        assert!(GenerationEdges::decode_snapshot(&[], 9, None).is_err());
        assert!(GenerationEdges::decode_snapshot(&blob[..blob.len() / 2], 9, None).is_err());
        let mut flipped = blob.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0xff;
        assert!(GenerationEdges::decode_snapshot(&flipped, 9, None).is_err());

        // Decompress raw payload and test inner structural validation
        let raw = zstd::bulk::decompress(&blob, 64 << 20).expect("decompress");
        let recompress = |bytes: &[u8]| zstd::bulk::compress(bytes, 1).expect("recompress");

        // Bad magic
        let mut bad_magic = raw.clone();
        bad_magic[0] ^= 0xff;
        assert!(GenerationEdges::decode_snapshot(&recompress(&bad_magic), 9, None).is_err());

        // Bad format version
        let mut bad_ver = raw.clone();
        bad_ver[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert!(GenerationEdges::decode_snapshot(&recompress(&bad_ver), 9, None).is_err());

        // Trailing garbage byte
        let mut trailing = raw.clone();
        trailing.push(0x42);
        assert!(GenerationEdges::decode_snapshot(&recompress(&trailing), 9, None).is_err());

        // Truncated inner payload
        assert!(GenerationEdges::decode_snapshot(&recompress(&raw[..16]), 9, None).is_err());
    }
}
