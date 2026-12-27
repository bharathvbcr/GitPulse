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
        | devmap_resolve::model::Resolution::ScipDispatch { candidates, .. }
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
        Ok(Self::builder_over(&edges)?.finish(analysis, EdgeOrder::AsPushed))
    }

    /// [`Self::build`], reading each edge's own `resolution` label instead of
    /// reconstructing its evidence tier.
    ///
    /// For a caller whose rows carry the column: edges read from a store, or
    /// resolved in this process and labelled by the resolver. An edge with no
    /// label is still a labelled reconstruction, and an unknown label is an
    /// error rather than a default, as in
    /// [`GenerationEdgesBuilder::finish_with_stored_evidence`].
    pub fn build_with_stored_evidence(
        edges: Arc<Vec<StoredEdge>>,
        analysis: Option<AnalysisDisclosure>,
    ) -> anyhow::Result<Self> {
        Ok(Self::builder_over(&edges)?
            .finish_with_stored_evidence(analysis, EdgeOrder::AsPushed)?)
    }

    fn builder_over(edges: &[StoredEdge]) -> Result<GenerationEdgesBuilder, UnknownEdgeKind> {
        let mut builder = GenerationEdgesBuilder::with_capacity(edges.len());
        for edge in edges {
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
        Ok(builder)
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

    pub(crate) fn source_symbol_rank(&self, id: u32) -> u32 {
        self.source_symbol[id as usize]
    }

    pub(crate) fn target_symbol_rank(&self, id: u32) -> u32 {
        self.target_symbol[id as usize]
    }

    pub(crate) fn kind_id(&self, id: u32) -> u32 {
        self.kind[id as usize]
    }

    pub(crate) fn kind_labels(&self) -> &[Arc<str>] {
        &self.text.kind_labels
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
        crate::csr::CsrGraphReader::from_bytes(self.to_csr_writer().build()?)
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
pub const EDGE_SNAPSHOT_FORMAT_VERSION: u32 = 1;

const EDGE_SNAPSHOT_MAGIC: [u8; 4] = *b"DMES";

/// Upper bound on the decompressed size of a stored edge snapshot blob.
/// Bounds allocation against hostile or corrupted frame headers.
const MAX_EDGE_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;

impl GenerationEdges {
    /// Encode this precomputed edge index (deduplicated string tables, parallel
    /// edge columns, and pre-sorted forward/reverse CSR adjacencies) into a
    /// compact, checksummed zstd-compressed binary blob keyed to `generation_id`.
    pub fn encode_snapshot(&self, generation_id: u32) -> Result<Vec<u8>, String> {
        let edge_count = u32::try_from(self.len())
            .map_err(|_| "edge count exceeds u32::MAX for snapshot encoding".to_string())?;
        let confidence_mismatches = u32::try_from(self.confidence_mismatches)
            .map_err(|_| "confidence mismatch count exceeds u32::MAX".to_string())?;

        // Estimate uncompressed capacity to avoid repeated reallocations.
        let est_strings: usize = self
            .text
            .symbols
            .iter()
            .chain(&self.text.files)
            .chain(&self.text.kind_labels)
            .chain(&self.text.resolution_labels)
            .map(|s| s.len() + 4)
            .sum();
        let est_columns = self.len().saturating_mul(7 * 4);
        let est_adj = (self.by_source_symbol.offsets.len()
            + self.by_target_symbol.offsets.len()
            + self.by_source_file.offsets.len()
            + self.by_target_file.offsets.len()
            + self.len().saturating_mul(4))
        .saturating_mul(4);
        let mut raw = Vec::with_capacity(24 + est_strings + est_columns + est_adj);

        raw.extend_from_slice(&EDGE_SNAPSHOT_MAGIC);
        raw.extend_from_slice(&EDGE_SNAPSHOT_FORMAT_VERSION.to_le_bytes());
        raw.extend_from_slice(&generation_id.to_le_bytes());
        raw.extend_from_slice(&edge_count.to_le_bytes());
        raw.extend_from_slice(&confidence_mismatches.to_le_bytes());

        write_string_table(&mut raw, &self.text.symbols)?;
        write_string_table(&mut raw, &self.text.files)?;
        write_string_table(&mut raw, &self.text.kind_labels)?;
        write_string_table(&mut raw, &self.text.resolution_labels)?;

        write_u32_slice(&mut raw, &self.source_symbol);
        write_u32_slice(&mut raw, &self.target_symbol);
        write_u32_slice(&mut raw, &self.source_file);
        write_u32_slice(&mut raw, &self.target_file);
        write_u32_slice(&mut raw, &self.kind);
        write_u32_slice(&mut raw, &self.resolution);
        for &val in &self.confidence {
            raw.extend_from_slice(&val.to_le_bytes());
        }

        write_adjacency(&mut raw, &self.by_source_symbol);
        write_adjacency(&mut raw, &self.by_target_symbol);
        write_adjacency(&mut raw, &self.by_source_file);
        write_adjacency(&mut raw, &self.by_target_file);

        if raw.len() > MAX_EDGE_SNAPSHOT_BYTES {
            return Err(format!(
                "edge snapshot raw size {} exceeds {MAX_EDGE_SNAPSHOT_BYTES}-byte limit",
                raw.len()
            ));
        }

        let mut compressor = zstd::bulk::Compressor::new(crate::payload_codec::SNAPSHOT_ZSTD_LEVEL)
            .map_err(|err| format!("zstd compressor init failed: {err}"))?;
        compressor
            .include_checksum(true)
            .map_err(|err| format!("zstd checksum enable failed: {err}"))?;
        compressor
            .compress(&raw)
            .map_err(|err| format!("zstd snapshot compress failed: {err}"))
    }

    /// Decode and strictly validate a binary snapshot blob produced by
    /// [`Self::encode_snapshot`].
    ///
    /// Returns `Err` on any framing, checksum, version, generation ID, UTF-8,
    /// rank-bounds, CSR-offset, or trailing-byte violation so the caller can
    /// fall back safely to [`crate::Store`]'s SQLite scan.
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
        if format_version != EDGE_SNAPSHOT_FORMAT_VERSION {
            return Err(format!(
                "unsupported edge snapshot format version {format_version}"
            ));
        }
        let generation_id = cur.read_u32()?;
        if generation_id != expected_generation {
            return Err(format!(
                "edge snapshot generation {generation_id} does not match expected {expected_generation}"
            ));
        }
        let edge_count = cur.read_u32()? as usize;
        let stored_mismatches = cur.read_u32()? as usize;

        let symbols = read_string_table(&mut cur)?;
        let files = read_string_table(&mut cur)?;
        let kind_labels = read_string_table(&mut cur)?;
        let resolution_labels = read_string_table(&mut cur)?;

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

        let by_source_symbol = read_adjacency(&mut cur, symbols.len(), edge_count)?;
        let by_target_symbol = read_adjacency(&mut cur, symbols.len(), edge_count)?;
        let by_source_file = read_adjacency(&mut cur, files.len(), edge_count)?;
        let by_target_file = read_adjacency(&mut cur, files.len(), edge_count)?;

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

    /// Fast path when no edges changed between `expected_prev_gen` and `new_gen`:
    /// validates the compressed `DMES` snapshot header, rewrites only the 4-byte
    /// `generation_id` field, and recompresses with a fresh zstd checksum.
    /// Returns `(new_compressed_blob, confidence_mismatches)`.
    pub fn patch_snapshot_header_generation(
        compressed: &[u8],
        expected_prev_gen: u32,
        new_gen: u32,
        expected_edge_count: usize,
    ) -> Result<(Vec<u8>, usize), String> {
        let declared = zstd::zstd_safe::get_frame_content_size(compressed)
            .map_err(|_| "corrupt zstd frame header in edge snapshot".to_string())?
            .ok_or_else(|| "edge snapshot zstd frame declares no content size".to_string())?;
        let declared_len = usize::try_from(declared)
            .map_err(|_| "edge snapshot declared size overflows usize".to_string())?;
        if !(20..=MAX_EDGE_SNAPSHOT_BYTES).contains(&declared_len) {
            return Err(format!(
                "edge snapshot declared size {declared_len} is out of valid bounds"
            ));
        }
        let mut decompressor = zstd::bulk::Decompressor::new()
            .map_err(|err| format!("zstd decompressor init failed: {err}"))?;
        let mut raw = decompressor
            .decompress(compressed, declared_len)
            .map_err(|err| format!("zstd snapshot decompress failed: {err}"))?;
        if raw.len() != declared_len || raw.len() < 20 {
            return Err(format!(
                "edge snapshot decompressed to {} bytes, expected {declared_len}",
                raw.len()
            ));
        }
        if raw[0..4] != EDGE_SNAPSHOT_MAGIC {
            return Err("invalid edge snapshot magic".to_string());
        }
        let format_version = u32::from_le_bytes(raw[4..8].try_into().unwrap());
        if format_version != EDGE_SNAPSHOT_FORMAT_VERSION {
            return Err(format!(
                "unsupported edge snapshot format version {format_version}"
            ));
        }
        let prev_gen = u32::from_le_bytes(raw[8..12].try_into().unwrap());
        if prev_gen != expected_prev_gen {
            return Err(format!(
                "edge snapshot generation {prev_gen} does not match expected {expected_prev_gen}"
            ));
        }
        let edge_count = u32::from_le_bytes(raw[12..16].try_into().unwrap()) as usize;
        if edge_count != expected_edge_count {
            return Err(format!(
                "edge snapshot edge_count {edge_count} does not match expected {expected_edge_count}"
            ));
        }
        let confidence_mismatches = u32::from_le_bytes(raw[16..20].try_into().unwrap()) as usize;

        raw[8..12].copy_from_slice(&new_gen.to_le_bytes());

        let mut compressor = zstd::bulk::Compressor::new(crate::payload_codec::SNAPSHOT_ZSTD_LEVEL)
            .map_err(|err| format!("zstd compressor init failed: {err}"))?;
        compressor
            .include_checksum(true)
            .map_err(|err| format!("zstd checksum enable failed: {err}"))?;
        let recompressed = compressor
            .compress(&raw)
            .map_err(|err| format!("zstd snapshot recompress failed: {err}"))?;
        Ok((recompressed, confidence_mismatches))
    }

    /// Incrementally patch this generation's edge snapshot by replacing all edges
    /// whose `source_file` is in `affected_source_files`, removing all edges
    /// touching `deleted_files` (as source or target), and merging in
    /// `replacement_edges` in `EdgeOrder::ReadOrder`.
    ///
    /// Preserves the exact byte-for-byte string table ordering and `edge_read_order`
    /// of a fresh [`GenerationEdgesBuilder::finish_with_stored_evidence`] build.
    pub fn patch_files(
        &self,
        new_gen: u32,
        affected_source_files: &std::collections::HashSet<&str>,
        deleted_files: &std::collections::HashSet<&str>,
        replacement_edges: &[PatchEdge<'_>],
    ) -> Result<Self, String> {
        let old_file_len = self.text.files.len();
        let mut drop_source = vec![false; old_file_len];
        let mut drop_target = vec![false; old_file_len];
        for path in affected_source_files {
            if let Ok(rank) = self.text.files.binary_search_by(|s| (**s).cmp(path)) {
                drop_source[rank] = true;
            }
        }
        for path in deleted_files {
            if let Ok(rank) = self.text.files.binary_search_by(|s| (**s).cmp(path)) {
                drop_source[rank] = true;
                drop_target[rank] = true;
            }
        }

        let mut used_files = vec![false; old_file_len];
        let mut used_symbols = vec![false; self.text.symbols.len()];
        let mut used_kinds = vec![false; self.text.kind_labels.len()];
        let mut used_resolutions = vec![false; self.text.resolution_labels.len()];
        let mut surviving_ids = Vec::with_capacity(self.len());

        for id in 0..self.len() {
            let sf = self.source_file[id] as usize;
            let tf = self.target_file[id] as usize;
            if drop_source[sf] || drop_target[tf] {
                continue;
            }
            surviving_ids.push(id as u32);
            used_files[sf] = true;
            used_files[tf] = true;
            used_symbols[self.source_symbol[id] as usize] = true;
            used_symbols[self.target_symbol[id] as usize] = true;
            used_kinds[self.kind[id] as usize] = true;
            let res = self.resolution[id];
            if res != NO_RESOLUTION {
                used_resolutions[res as usize] = true;
            }
        }

        let total_edges = surviving_ids.len().saturating_add(replacement_edges.len());
        if total_edges > u32::MAX as usize {
            return Err("patched edge count exceeds u32::MAX".to_string());
        }

        // Gather distinct strings introduced by replacement edges and validate
        // all edge kinds and resolution labels up front.
        let mut extra_files: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let mut extra_symbols: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let mut extra_kinds: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
        let mut extra_resolutions: std::collections::BTreeSet<&str> =
            std::collections::BTreeSet::new();

        for edge in replacement_edges {
            let _ = edge_kind_from_stored(edge.kind_label).map_err(|err| err.to_string())?;
            if let Some(res) = edge.resolution_label {
                let _ = resolution_kind_from_stored(res).map_err(|err| err.to_string())?;
                extra_resolutions.insert(res);
            }
            extra_files.insert(edge.source_file);
            extra_files.insert(edge.target_file);
            extra_symbols.insert(edge.source_symbol);
            extra_symbols.insert(edge.target_symbol);
            extra_kinds.insert(edge.kind_label);
        }

        let (files, file_remap) =
            merge_sorted_string_table(&self.text.files, &used_files, extra_files);
        let (symbols, symbol_remap) =
            merge_sorted_string_table(&self.text.symbols, &used_symbols, extra_symbols);
        let (kind_labels, kind_remap) =
            merge_sorted_string_table(&self.text.kind_labels, &used_kinds, extra_kinds);
        let (resolution_labels, res_remap) = merge_sorted_string_table(
            &self.text.resolution_labels,
            &used_resolutions,
            extra_resolutions,
        );

        let mut kind_values = Vec::with_capacity(kind_labels.len());
        for label in &kind_labels {
            kind_values.push(edge_kind_from_stored(label).map_err(|err| err.to_string())?);
        }
        let mut stored_kinds = Vec::with_capacity(resolution_labels.len());
        for label in &resolution_labels {
            stored_kinds.push(resolution_kind_from_stored(label).map_err(|err| err.to_string())?);
        }

        #[derive(Clone, Copy)]
        struct PatchRow {
            confidence: f32,
            source_file: u32,
            target_file: u32,
            source_symbol: u32,
            target_symbol: u32,
            kind: u32,
            resolution: u32,
        }

        let lookup = |table: &[Arc<str>], needle: &str| -> u32 {
            table
                .binary_search_by(|s| (**s).cmp(needle))
                .expect("merged string table contains every replacement string") as u32
        };

        let mut new_rows: Vec<PatchRow> = Vec::with_capacity(replacement_edges.len());
        for edge in replacement_edges {
            new_rows.push(PatchRow {
                confidence: edge.confidence as f32,
                source_file: lookup(&files, edge.source_file),
                target_file: lookup(&files, edge.target_file),
                source_symbol: lookup(&symbols, edge.source_symbol),
                target_symbol: lookup(&symbols, edge.target_symbol),
                kind: lookup(&kind_labels, edge.kind_label),
                resolution: match edge.resolution_label {
                    Some(label) => lookup(&resolution_labels, label),
                    None => NO_RESOLUTION,
                },
            });
        }

        let cmp_row = |a: &PatchRow, b: &PatchRow| -> std::cmp::Ordering {
            let res_a = if a.resolution == NO_RESOLUTION {
                NO_RESOLUTION_ORDER
            } else {
                a.resolution + 1
            };
            let res_b = if b.resolution == NO_RESOLUTION {
                NO_RESOLUTION_ORDER
            } else {
                b.resolution + 1
            };
            b.confidence
                .total_cmp(&a.confidence)
                .then_with(|| a.source_file.cmp(&b.source_file))
                .then_with(|| a.target_file.cmp(&b.target_file))
                .then_with(|| a.source_symbol.cmp(&b.source_symbol))
                .then_with(|| a.target_symbol.cmp(&b.target_symbol))
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| res_a.cmp(&res_b))
        };
        new_rows.sort_unstable_by(cmp_row);

        // Linear two-way merge: `surviving_ids` is already sorted in `edge_read_order`
        // because all rank remaps are strictly monotonic on surviving entries.
        let mut source_symbol = Vec::with_capacity(total_edges);
        let mut target_symbol = Vec::with_capacity(total_edges);
        let mut source_file = Vec::with_capacity(total_edges);
        let mut target_file = Vec::with_capacity(total_edges);
        let mut kind = Vec::with_capacity(total_edges);
        let mut resolution = Vec::with_capacity(total_edges);
        let mut confidence = Vec::with_capacity(total_edges);

        let remap_surviving = |id: u32| -> PatchRow {
            let idx = id as usize;
            let old_res = self.resolution[idx];
            PatchRow {
                confidence: self.confidence[idx],
                source_file: file_remap[self.source_file[idx] as usize],
                target_file: file_remap[self.target_file[idx] as usize],
                source_symbol: symbol_remap[self.source_symbol[idx] as usize],
                target_symbol: symbol_remap[self.target_symbol[idx] as usize],
                kind: kind_remap[self.kind[idx] as usize],
                resolution: if old_res == NO_RESOLUTION {
                    NO_RESOLUTION
                } else {
                    res_remap[old_res as usize]
                },
            }
        };

        let mut push_row = |row: PatchRow| {
            source_symbol.push(row.source_symbol);
            target_symbol.push(row.target_symbol);
            source_file.push(row.source_file);
            target_file.push(row.target_file);
            kind.push(row.kind);
            resolution.push(row.resolution);
            confidence.push(row.confidence);
        };

        let mut i = 0usize;
        let mut j = 0usize;
        while i < surviving_ids.len() && j < new_rows.len() {
            let left = remap_surviving(surviving_ids[i]);
            let right = new_rows[j];
            if cmp_row(&left, &right) != std::cmp::Ordering::Greater {
                push_row(left);
                i += 1;
            } else {
                push_row(right);
                j += 1;
            }
        }
        while i < surviving_ids.len() {
            push_row(remap_surviving(surviving_ids[i]));
            i += 1;
        }
        while j < new_rows.len() {
            push_row(new_rows[j]);
            j += 1;
        }

        let mut resolutions = Vec::with_capacity(total_edges);
        let mut confidence_mismatches = 0usize;
        for id in 0..total_edges {
            let label = resolution[id];
            let res = if label != NO_RESOLUTION {
                let kind_val = stored_kinds[label as usize];
                if confidence_millis(confidence[id]) != kind_val.confidence().to_millis() {
                    confidence_mismatches += 1;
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

        let by_source_symbol = Adjacency::build(&source_symbol, symbols.len());
        let by_target_symbol = Adjacency::build(&target_symbol, symbols.len());
        let by_source_file = Adjacency::build(&source_file, files.len());
        let by_target_file = Adjacency::build(&target_file, files.len());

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
            confidence_mismatches,
            analysis: None,
            generation: Some(new_gen),
            by_source_symbol,
            by_target_symbol,
            by_source_file,
            by_target_file,
            empty: Vec::new(),
        })
    }
}

/// Borrowed replacement edge passed to [`GenerationEdges::patch_files`].
pub struct PatchEdge<'a> {
    pub source_file: &'a str,
    pub target_file: &'a str,
    pub source_symbol: &'a str,
    pub target_symbol: &'a str,
    pub kind_label: &'a str,
    pub confidence: f64,
    pub resolution_label: Option<&'a str>,
}

/// Merge surviving entries of a byte-sorted string table `old` (selected by
/// `used`) with a byte-sorted set `extra`, returning the merged byte-sorted
/// table and an `old_rank -> new_rank` mapping for every used entry.
fn merge_sorted_string_table(
    old: &[Arc<str>],
    used: &[bool],
    extra: std::collections::BTreeSet<&str>,
) -> (Vec<Arc<str>>, Vec<u32>) {
    let mut merged: Vec<Arc<str>> = Vec::with_capacity(old.len().saturating_add(extra.len()));
    let mut remap: Vec<u32> = vec![u32::MAX; old.len()];
    let mut extra_iter = extra.into_iter().peekable();

    for (old_idx, s) in old.iter().enumerate() {
        if !used[old_idx] {
            continue;
        }
        while let Some(&ex) = extra_iter.peek() {
            match ex.cmp(&**s) {
                std::cmp::Ordering::Less => {
                    merged.push(Arc::from(ex));
                    extra_iter.next();
                }
                std::cmp::Ordering::Equal => {
                    extra_iter.next();
                    break;
                }
                std::cmp::Ordering::Greater => break,
            }
        }
        let new_rank = merged.len() as u32;
        remap[old_idx] = new_rank;
        merged.push(Arc::clone(s));
    }
    for ex in extra_iter {
        merged.push(Arc::from(ex));
    }
    (merged, remap)
}

fn write_string_table(out: &mut Vec<u8>, strings: &[Arc<str>]) -> Result<(), String> {
    let count = u32::try_from(strings.len())
        .map_err(|_| "string table length exceeds u32::MAX".to_string())?;
    let total_bytes: usize = strings.iter().map(|s| s.len()).sum();
    let total_bytes_u32 = u32::try_from(total_bytes)
        .map_err(|_| "string table byte size exceeds u32::MAX".to_string())?;
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&total_bytes_u32.to_le_bytes());
    for s in strings {
        let len =
            u32::try_from(s.len()).map_err(|_| "string length exceeds u32::MAX".to_string())?;
        out.extend_from_slice(&len.to_le_bytes());
    }
    for s in strings {
        out.extend_from_slice(s.as_bytes());
    }
    Ok(())
}

fn write_u32_slice(out: &mut Vec<u8>, slice: &[u32]) {
    for &v in slice {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn write_adjacency(out: &mut Vec<u8>, adj: &Adjacency) {
    write_u32_slice(out, &adj.offsets);
    write_u32_slice(out, &adj.ids);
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

    #[test]
    fn patch_snapshot_header_generation_matches_full_reencode() {
        let mut builder = GenerationEdgesBuilder::with_capacity(4);
        let f_a = builder.intern_file("src/a.py");
        let f_b = builder.intern_file("src/b.py");
        builder
            .push_ranked(f_a, f_b, "a::f", "b::g", "Calls", 0.9, Some("UniqueGlobal"))
            .unwrap();
        builder
            .push_ranked(f_b, f_b, "b::g", "b::h", "Calls", 0.5, Some("SameFile"))
            .unwrap();
        let gen1 = builder
            .finish_with_stored_evidence(None, EdgeOrder::ReadOrder)
            .expect("finish");
        let blob1 = gen1.encode_snapshot(1).expect("encode gen1");
        let expected_blob2 = gen1.encode_snapshot(2).expect("encode gen2");

        let (patched_blob2, mismatches) =
            GenerationEdges::patch_snapshot_header_generation(&blob1, 1, 2, gen1.len())
                .expect("header patch");
        assert_eq!(mismatches, gen1.confidence_mismatches());
        assert_eq!(patched_blob2, expected_blob2);

        let decoded = GenerationEdges::decode_snapshot(&patched_blob2, 2, None).expect("decode");
        assert_eq!(decoded.generation(), Some(2));
        assert_eq!(decoded.len(), 2);

        // Wrong expected previous generation or edge count must fail.
        assert!(GenerationEdges::patch_snapshot_header_generation(&blob1, 99, 2, 2).is_err());
        assert!(GenerationEdges::patch_snapshot_header_generation(&blob1, 1, 2, 99).is_err());
    }

    #[test]
    fn patch_files_matches_full_builder_byte_for_byte() {
        // Initial generation: 3 files, mixed confidences, duplicate edges, NO_RESOLUTION.
        let mut b1 = GenerationEdgesBuilder::with_capacity(8);
        let fa = b1.intern_file("src/a.rs");
        let fb = b1.intern_file("src/b.rs");
        let fc = b1.intern_file("src/c.rs");
        let initial_edges = [
            (
                fa,
                fb,
                "a::run",
                "b::helper",
                "Calls",
                1.0_f64,
                Some("SameFile"),
            ),
            (
                fa,
                fc,
                "a::run",
                "c::gone",
                "Calls",
                0.85,
                Some("UniqueGlobal"),
            ),
            (fb, fb, "b::helper", "b::inner", "Calls", 0.9, None),
            (fb, fb, "b::helper", "b::inner", "Calls", 0.9, None),
            (
                fb,
                fc,
                "b::helper",
                "c::gone",
                "Imports",
                0.7,
                Some("ImportScoped"),
            ),
            (
                fc,
                fb,
                "c::gone",
                "b::helper",
                "References",
                0.5,
                Some("Dispatch"),
            ),
        ];
        for (sf, tf, ss, ts, kind, conf, res) in initial_edges {
            b1.push_ranked(sf, tf, ss, ts, kind, conf, res).unwrap();
        }
        let gen1 = b1
            .finish_with_stored_evidence(None, EdgeOrder::ReadOrder)
            .expect("gen1");

        // Gen 2: edit src/a.rs (replace its edges, introduce src/d.rs & new kind),
        // delete src/c.rs (drops edges from AND to src/c.rs, pruning c::gone & Dispatch & Imports).
        let affected = std::collections::HashSet::from(["src/a.rs"]);
        let deleted = std::collections::HashSet::from(["src/c.rs"]);
        let replacements = vec![
            PatchEdge {
                source_file: "src/a.rs",
                target_file: "src/d.rs",
                source_symbol: "a::run",
                target_symbol: "d::fresh",
                kind_label: "Calls",
                confidence: 0.95,
                resolution_label: Some("UniqueGlobal"),
            },
            PatchEdge {
                source_file: "src/a.rs",
                target_file: "src/a.rs",
                source_symbol: "a::run",
                target_symbol: "a::local",
                kind_label: "Contains",
                confidence: 0.9,
                resolution_label: None,
            },
        ];

        let patched = gen1
            .patch_files(2, &affected, &deleted, &replacements)
            .expect("patch_files");
        let patched_blob = patched.encode_snapshot(2).expect("encode patched");

        // Build the exact same Gen 2 graph from scratch with GenerationEdgesBuilder.
        let mut b2 = GenerationEdgesBuilder::with_capacity(8);
        let fa2 = b2.intern_file("src/a.rs");
        let fb2 = b2.intern_file("src/b.rs");
        let fd2 = b2.intern_file("src/d.rs");
        b2.push_ranked(fb2, fb2, "b::helper", "b::inner", "Calls", 0.9, None)
            .unwrap();
        b2.push_ranked(fb2, fb2, "b::helper", "b::inner", "Calls", 0.9, None)
            .unwrap();
        b2.push_ranked(
            fa2,
            fd2,
            "a::run",
            "d::fresh",
            "Calls",
            0.95,
            Some("UniqueGlobal"),
        )
        .unwrap();
        b2.push_ranked(fa2, fa2, "a::run", "a::local", "Contains", 0.9, None)
            .unwrap();
        let rebuilt = b2
            .finish_with_stored_evidence(None, EdgeOrder::ReadOrder)
            .expect("gen2 rebuilt");
        let rebuilt_blob = rebuilt.encode_snapshot(2).expect("encode rebuilt");

        assert_eq!(
            patched_blob, rebuilt_blob,
            "patched snapshot must be byte-for-byte identical to full rebuild"
        );
        let decoded = GenerationEdges::decode_snapshot(&patched_blob, 2, None).expect("decode");
        assert_eq!(decoded.len(), 4);
        assert_eq!(decoded.generation(), Some(2));
    }
}
