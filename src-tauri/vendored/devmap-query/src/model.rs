pub use devmap_resolve::model::AccessMode;
use devmap_resolve::model::ResolvedEdge;
use serde::{Deserialize, Serialize};

pub struct Budget;

impl Budget {
    pub const SEARCH: u32 = 2000;
    pub const DEPS: u32 = 2000;
    pub const ACCESS: u32 = 2000;
    pub const DEAD: u32 = 2000;
    pub const MANIFEST: u32 = 2000;
    /// `explore` is four answers in one — ranked definitions with their source,
    /// both call-graph directions per definition, and a layered blast radius —
    /// and every one of them is paid for out of this single number (see
    /// [`ExploreBudget`]). At the 2000 the single-answer surfaces use, the
    /// definition list alone consumes the whole allowance on a repository with
    /// ordinary function bodies and the edge lists come back empty-but-counted.
    /// Four times that keeps a five-definition answer readable while staying
    /// far under the daemon's 100,000 ceiling.
    pub const EXPLORE: u32 = 8000;
    /// `affected` returns one row per test file plus its blast radius; the rows
    /// are small, so the single-answer default is the right size.
    pub const AFFECTED: u32 = 2000;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request<Q> {
    pub query: Q,
    pub token_budget: u32, // T1-T4: required token budget primitive
    pub min_confidence: f32,
    pub max_depth: usize,
}

/// Both call-graph directions for one target, answered in a single pass.
///
/// The MCP `graph_query` view needs callers *and* callees for each of the
/// first few definitions a search returns. Asking for them one at a time cost
/// two round trips per definition — eleven for a five-definition view — and
/// under the CLI transport a round trip is a process spawn, which is why that
/// view stayed at ~1.1 s no matter how fast the store got. The composition is
/// the cost, so the composition is what moved into the kernel.
///
/// `callers` and `callees` are whole [`Response`] values, not bare edge lists,
/// so each direction keeps its own `resolution`, budget counters and
/// `walk_incomplete`. A target whose inbound walk was capped must not be
/// readable as one that has no callers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Neighbors {
    /// Echoed verbatim from the request, so a caller can align the answers
    /// with what it asked for without assuming the kernel preserved order.
    pub target: String,
    /// Inbound edges — what reaches this target.
    pub callers: Response<ResolvedEdge>,
    /// Outbound edges — what this target reaches.
    pub callees: Response<ResolvedEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolutionAvailability {
    Available,
    Unavailable { reason: String },
}

/// Whole-tree source freshness attached to a query envelope.
///
/// Status is the surface that *runs* the check. Queries carry the last
/// verified verdict for the generation they answered from when the store
/// knows one, or an explicit reason when they do not. `fresh: null` alone is
/// not enough — a check that did not run must say so.
///
/// **Age.** A verdict is only as good as the moment `status` walked the tree.
/// `verified_age_ms` is the time since that walk, measured by the process
/// answering (monotonic, so a wall-clock jump cannot move it).
///
/// - A `fresh: true` verdict **no watcher backs** (the CLI, or an MCP-only
///   process) older than 60 seconds is reported as `fresh: null` with a reason
///   naming its age and `status` as the way to re-verify. `status` re-stamps
///   it, and so does the next query in a long-lived reader (the MCP server),
///   which re-runs the read-only source walk itself, at most once a minute and
///   within a time budget; a walk that overruns leaves the null and its reason.
/// - A verdict a **live watcher backs** (the daemon, from the walk it runs
///   after each drain) is **exempt from the 60-second age bound** (Owner
///   Decision A4): an edit the watcher sees queues a path and ends the verdict
///   at once, so a healthy idle daemon keeps answering `fresh: true` with a
///   growing `verified_age_ms`.
/// - A `fresh: false` verdict stays `false` while backed by a live watcher, or
///   while younger than 60 seconds without one. Once older than 60 seconds
///   with no live watcher (and no pending queue), long-lived readers with lazy
///   source verification enabled (such as the MCP server) treat it as walkable
///   and re-run the bounded read-only source walk at most once a minute,
///   replacing it if the walk completes; readers without lazy verification
///   keep reporting `fresh: false` until `status` runs again.
/// - A `fresh: true` walk over a **resolver-stale base** (the stored edges
///   were written by another resolver epoch, or the extraction payload is
///   obsolete) is reported as `fresh: null` with a reason naming the
///   resolver-stale base: the tree matched the stored hashes, but the index
///   is not the one this binary would build.
///
/// The field is absent when no walk backs the answer (never verified, or the
/// verdict came from somewhere other than the store's cached walk), and
/// absence means "unknown age", not "fresh". Readers that predate the field
/// ignore it; a reader that builds this struct by literal must add
/// `verified_age_ms: None`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceFreshness {
    /// `Some(true/false)` when verified against the working tree; `None` when
    /// this answer did not (or could not) verify.
    pub fresh: Option<bool>,
    /// Generation the verdict describes, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<u32>,
    /// Why `fresh` is null, or why a verified mismatch was reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Milliseconds since `status` last verified the tree for this verdict.
    /// See the type docs for the age bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_age_ms: Option<u64>,
}

/// Two verdicts are equal when they *say* the same thing. `verified_age_ms` is
/// when the answer was read, not part of what it claims, so two envelopes
/// built a millisecond apart from one verdict compare equal.
impl PartialEq for SourceFreshness {
    fn eq(&self, other: &Self) -> bool {
        self.fresh == other.fresh
            && self.generation_id == other.generation_id
            && self.reason == other.reason
    }
}

impl Eq for SourceFreshness {}

impl SourceFreshness {
    pub fn unverified(reason: impl Into<String>) -> Self {
        Self {
            fresh: None,
            generation_id: None,
            reason: Some(reason.into()),
            verified_age_ms: None,
        }
    }

    pub fn verified(fresh: bool, generation_id: u32) -> Self {
        Self {
            fresh: Some(fresh),
            generation_id: Some(generation_id),
            reason: None,
            verified_age_ms: None,
        }
    }

    pub fn verified_with_reason(
        fresh: bool,
        generation_id: u32,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            fresh: Some(fresh),
            generation_id: Some(generation_id),
            reason: Some(reason.into()),
            verified_age_ms: None,
        }
    }

    pub fn from_store(value: devmap_store::QuerySourceFreshness) -> Self {
        Self {
            fresh: value.fresh,
            generation_id: value.generation_id,
            reason: value.reason,
            verified_age_ms: value.verified_age_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response<T> {
    /// Last verified whole-tree freshness for the generation behind this
    /// answer, or an explicit unverified reason. Never infer freshness from an
    /// empty result or from `walk_incomplete` being absent.
    pub source_freshness: SourceFreshness,
    pub items: Vec<T>,
    pub shown: u32,
    pub hidden: u32,
    pub total: u32, // what a complete answer would have held
    pub truncated: bool,
    pub tokens_used: u32,
    pub resolution: ResolutionAvailability,
    /// Set when the *producer* of `items` stopped early, as distinct from the
    /// token budgeter trimming a complete set.
    ///
    /// `shown`/`hidden`/`total`/`truncated` describe the budget, and clients
    /// enforce `shown + hidden == total` against them, so a walk that withheld
    /// an unknown quantity cannot be expressed there without breaking that
    /// invariant. It is `None` on a complete answer and omitted from the wire
    /// form, so nothing changes for a query that ran to completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
    /// Something a reader of a *complete* answer should know, as distinct from
    /// `walk_incomplete`, which says the answer is partial.
    ///
    /// Set by `dependencies` alone so far: an empty list over a target that has
    /// callers, a floor that hid every edge, a file whose name also spells a
    /// symbol. Clients, the CLI's `warning:` line and the session report treat
    /// `walk_incomplete` as the partial-answer flag, so none of this can live
    /// there. Additive and omitted when `None`, so nothing changes for answers
    /// that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// How the edges behind this answer were distributed across the resolution
    /// ladder, **before** any `min_rung` floor was applied.
    ///
    /// The population, not the survivors: its job is to answer "what did I not
    /// see", which a histogram of what came back cannot do. Without it,
    /// `min_rung: deterministic` returning three edges is indistinguishable
    /// from a graph that only had three — and the second reading is the one
    /// that leads somebody to conclude the code is unreferenced.
    ///
    /// `None` on a query that does not walk edges, and omitted from the wire
    /// form, so nothing changes for callers that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rungs: Option<crate::rung::RungHistogram>,
    /// Abandoned cycles found in the same generation as `items`.
    ///
    /// Set by `dead_symbols` alone, exactly as `rungs` is set only by the
    /// edge-walking queries: this envelope is the answer plus whatever that
    /// answer's producer also knows, and a second shape for "a dead-code answer"
    /// is a second thing for every consumer to miss.
    ///
    /// **It had no consumer at all.** `dead_clusters.rs` is the highest-recall
    /// pass in the analysis — the one that finds subsystems a one-hop inbound
    /// join structurally cannot see — and its output reached two artifacts and
    /// no query path: not `StoreQueryEngine::dead_symbols`, not `devmap dead`,
    /// not the IPC `Dead` response, not `DevMapClient`, not the MCP envelope,
    /// not `dev graph dead`. `CodeGraph` had no field for it, so pydantic
    /// dropped it at load. The only reader in the repository was a benchmark
    /// script.
    ///
    /// `None` means the generation could not be read for clusters — it predates
    /// the pass, or has no analysis row. An empty `Vec` means the pass ran and
    /// found none, which is a finding. The two must not render alike.
    ///
    /// Bounded at the source (`DEAD_CLUSTER_CAP` × `DEAD_CLUSTER_MEMBER_CAP`),
    /// so it needs no budget of its own; `dead_clusters_truncated` carries what
    /// the cap left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_clusters: Option<Vec<devmap_analyze::DeadClusterReport>>,
    /// Clusters found but not listed, because of `DEAD_CLUSTER_CAP`.
    ///
    /// Beside the list rather than folded into `hidden`, which counts what the
    /// *token budget* trimmed. A capped producer and a trimmed page are
    /// different failures and `shown + hidden == total` is enforced against the
    /// second.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dead_clusters_truncated: usize,
    /// Why `dead_clusters` is absent, when the pass ran and refused.
    ///
    /// The scan has three outcomes and `Option<Vec<_>>` holds two. A graph
    /// past `DEAD_CLUSTER_MAX_NODES` comes back with an empty `clusters` and a
    /// `refused_oversized_graph` flag, so mapping the struct field-for-field
    /// would render "too large to walk" as `Some([])` — *the pass ran and found
    /// no abandoned subsystems* — which is the strongest possible reading of
    /// the weakest possible evidence, and the one that gets acted on.
    ///
    /// So a refusal sets `dead_clusters` to `None`, which every consumer
    /// already reads as "not measured", and puts the reason here. Old consumers
    /// fail closed on the absence; new ones can say why. Parallel to
    /// `walk_incomplete`, which does the same job for `items` — kept separate
    /// because the two producers fail independently and a caller that conflated
    /// them would report a complete dead-symbol list as partial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dead_clusters_incomplete: Option<String>,
    /// The symbols a dead-code answer never examined. Set by `dead_symbols`
    /// alone, as `dead_clusters` is.
    ///
    /// `total: 0` over a Swift app whose every declaration is `internal` and a
    /// corpus with no dead code were the same answer — DevType's 5,401 symbols
    /// produced exactly that. Per language, this counts the uncalled symbols
    /// spared for their visibility and those spared by a recorded reason, by
    /// reason token, so a zero can be told apart from an exempted corpus.
    /// `None` only on a query that is not about dead code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded: Option<devmap_analyze::ExcludedPopulation>,
    /// Call sites the resolver could **not** bind whose callee has the target's
    /// name — the candidates an edge walk cannot show. Set by `impact` alone.
    ///
    /// `impact` walks edges, and a caller that never became an edge is absent
    /// from `items` without any marker: `job.recordReplayEvent(cancelled)` with
    /// `job` from an untyped return, `module.fn()` with `module` loaded by file
    /// path. The ledger holds every such site by name, so an agent asking "who
    /// calls this?" was told a subset and had to grep for the rest. These are
    /// candidates, not callers — a namesake on another type lands here too —
    /// and `classification` says why each was not bound.
    ///
    /// `None` when the question was not about a symbol (a file target) or the
    /// ledger could not be read; `Some` with no sites is a checked absence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved_namesakes: Option<UnresolvedNamesakes>,
    /// The path prefixes, languages and kinds the ranking was restricted to,
    /// with the scoped and whole corpus sizes. Set by a scoped `ask`, a
    /// semantic `search`, or a keyword `search` / `explore` that passed a
    /// path, language or kind filter.
    ///
    /// A client that asked for a scope over the socket protocol should
    /// require this on the answer: an older daemon ignores fields it does not
    /// know, and answers unscoped without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<crate::scope::ScopeReport>,
    /// Access-mode accounting for symbol access queries (`access`).
    ///
    /// Reports total `read`, `write`, `read_write`, and `unrecorded` counts
    /// before mode filtering and budget trimming, plus omitted-site and
    /// cap-truncation flags. Strictly separates `unrecorded` from `read` so
    /// legacy generations or unextracted sites never masquerade as verified
    /// reads. `None` on non-access queries and omitted from the wire form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_accounting: Option<AccessAccounting>,
}

/// Direction of a bi-directional symbol access query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessDirection {
    /// Outgoing accesses from a function or symbol to the state targets it reads/writes.
    Targets,
    /// Incoming readers, writers, and mutators accessing a target symbol.
    Accessors,
    /// Both halves answered from a single generation snapshot.
    Both,
}

impl AccessDirection {
    /// Every direction in canonical order.
    pub const ALL: [AccessDirection; 3] = [
        AccessDirection::Targets,
        AccessDirection::Accessors,
        AccessDirection::Both,
    ];

    /// Canonical wire label (`targets`, `accessors`, `both`).
    pub fn label(self) -> &'static str {
        match self {
            AccessDirection::Targets => "targets",
            AccessDirection::Accessors => "accessors",
            AccessDirection::Both => "both",
        }
    }

    /// Parse a canonical direction label (case-insensitive, trimmed).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "targets" => Some(AccessDirection::Targets),
            "accessors" => Some(AccessDirection::Accessors),
            "both" => Some(AccessDirection::Both),
            _ => None,
        }
    }
}

/// Accounting for symbol access sites returned by an access query.
///
/// Counts `read`, `write`, `read_write`, and `unrecorded` over the full
/// matched population *before* mode filtering and token-budget trimming, so a
/// caller filtering for `write,read_write` still learns how many `unrecorded`
/// sites exist for that symbol.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccessAccounting {
    /// Total `read` access sites matched before mode filtering and budget trimming.
    pub read: usize,
    /// Total `write` access sites matched before mode filtering and budget trimming.
    pub write: usize,
    /// Total `read_write` access sites matched before mode filtering and budget trimming.
    pub read_write: usize,
    /// Total `unrecorded` access sites matched before mode filtering and budget trimming.
    /// Kept strictly distinct from `read`.
    pub unrecorded: usize,
    /// Sites excluded by an explicit `modes` filter.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub filtered_out: usize,
    /// Sites omitted because they did not fit the caller's token budget.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sites_omitted: usize,
    /// True when an internal scan cap cut collection before all access sites
    /// were examined.
    pub truncated: bool,
}

impl AccessAccounting {
    /// Record one access edge's mode into the pre-filter totals.
    pub fn record(&mut self, mode: AccessMode) {
        match mode {
            AccessMode::Read => self.read += 1,
            AccessMode::Write => self.write += 1,
            AccessMode::ReadWrite => self.read_write += 1,
            AccessMode::Unrecorded => self.unrecorded += 1,
        }
    }

    /// Total access sites across all four modes before mode filtering.
    pub fn total_sites(&self) -> usize {
        self.read + self.write + self.read_write + self.unrecorded
    }
}

/// Request parameters for [`crate::StoreQueryEngine::accesses`] and
/// [`crate::QueryEngine::accesses`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessQuery {
    pub target: String,
    pub direction: AccessDirection,
    /// Optional filter restricting returned items to these access modes.
    /// `None` or empty means no mode filter (all modes returned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<Vec<AccessMode>>,
    pub token_budget: u32,
    pub min_confidence: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rung: Option<crate::rung::Rung>,
}

/// Answer to a bi-directional symbol access query.
///
/// Populates `targets` when `direction` is `targets` or `both`, and `accessors`
/// when `direction` is `accessors` or `both`. Both halves come from one
/// generation snapshot when `direction` is `both`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessResult {
    pub target: String,
    pub direction: AccessDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets: Option<Response<ResolvedEdge>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessors: Option<Response<ResolvedEdge>>,
}

/// The unresolved call sites that name an `impact` target. See
/// [`Response::unresolved_namesakes`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnresolvedNamesakes {
    /// The generation the ledger was read at.
    pub generation_id: u32,
    /// The bare callee names looked up — one per distinct traversal start.
    pub names: Vec<String>,
    /// Start names **not** looked up because of [`MAX_NAMESAKE_NAMES`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub names_not_checked: usize,
    pub sites: Vec<UnresolvedSite>,
    /// Sites dropped because they did not fit the caller's token budget share.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sites_omitted: usize,
    /// Sites dropped because they are in another language family than the
    /// target — a Go `run` is not a caller of a Python `run`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub other_language_sites: usize,
    /// True when a per-name cap cut the ledger read, so `sites` is a prefix.
    pub truncated: bool,
}

/// One unresolved call site naming the target.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnresolvedSite {
    pub source_file: String,
    pub source_symbol: String,
    pub callee_name: String,
    /// The receiver expression, copied out of the file (a content-bearing
    /// key). Empty when `withheld` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<String>,
    pub classification: String,
    /// `"secret_path"` when `source_file` is a secret path and the receiver
    /// text was blanked; absent otherwise. Same convention as the hit builders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
}

/// JSON keys, in any `--json` answer or MCP envelope, whose string values are
/// text copied out of a repository file.
///
/// A host that gates reads (Manvi's read gate) must treat a value under one of
/// these keys as file content, and must treat every other string as metadata:
/// names, paths, counts, reasons and provenance (`evidence.source` is
/// `Resolver | Stored | Reconstructed`, never file text). Adding a field that
/// carries file text means adding its key here; `docs/devmap/HOST_INTEGRATION.md`
/// and `rust/devmap-cli/tests/content_bearing_keys_are_published.rs` hold the
/// list to the real output.
///
/// Key names alone are not enough: use [`is_content_bearing_path`], because an
/// edge's `evidence.source` is provenance.
///
/// A secret-path file's text is withheld: the key stays, its value is empty,
/// and a sibling `withheld` key says why (`"secret_path"`).
pub const CONTENT_BEARING_KEYS: &[&str] = &[
    // `explore` definitions and `ask --evidence` units: the symbol's text.
    "source",
    "source_span",
    // The whitespace a mid-line span lost: still bytes of the file.
    "source_indent",
    // `skeleton`: declaration text.
    "signature",
    // `literals`: the constant as the file writes it.
    "value",
    // `impact` `unresolved_namesakes.sites`: the expression a call was made on,
    // up to 64 characters of the file. Never repeated in prose.
    "receiver",
];

/// Whether the string at JSON path `path` (dot-joined keys, array indices
/// elided, e.g. `$.definitions.items.callers.items.evidence.source`) is file
/// text under [`CONTENT_BEARING_KEYS`].
///
/// One key is ambiguous: an edge's `evidence.source` shares the name `source`
/// with an explore definition's text but is provenance (`Resolver`, `Stored` or
/// `Reconstructed`). Matching on the key alone would call it content.
pub fn is_content_bearing_path(path: &str) -> bool {
    if path.ends_with(".evidence.source") {
        return false;
    }
    let key = path.rsplit('.').next().unwrap_or(path);
    CONTENT_BEARING_KEYS.contains(&key)
}

/// Distinct target names an `impact` answer looks up in the ledger.
pub const MAX_NAMESAKE_NAMES: usize = 8;
/// Ledger rows read per name. A generic name (`get`, `run`) matches thousands;
/// the cap keeps the answer bounded and `truncated` says it bit.
pub const MAX_NAMESAKE_SITES_PER_NAME: usize = 50;

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

/// What a map query cost, against what answering it by reading files would have.
///
/// Every number here is a count of bytes divided by [`BYTES_PER_TOKEN`], not a
/// tokenizer's output. That is an estimate and is labelled one; a real count
/// depends on the model doing the reading, and quoting a precise-looking
/// figure derived from a divisor would be a fabricated precision.
///
/// The comparison is deliberately conservative. `files_tokens` is the cost of
/// reading only the files the map *already named* — it does not charge the
/// alternative for the work of finding them, which without an index means a
/// grep over the tree and reading candidates that turn out not to match. So the
/// reported saving is a floor, not a best case, and the field names say which
/// side is which rather than presenting a single triumphant ratio.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavingsReport {
    /// How token counts here were derived. Always an estimate.
    pub basis: String,
    /// Files in the latest generation.
    pub indexed_files: usize,
    /// Bytes of indexed source that could be read from disk.
    pub corpus_bytes: u64,
    /// Indexed files that could not be read to size them — deleted, moved, or
    /// unreadable since the generation was built. Carried so `corpus_bytes` is
    /// never mistaken for a complete measurement of the tree.
    pub corpus_files_unreadable: usize,
    /// Size of the artifact agents are instructed to open, when it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_map_bytes: Option<u64>,
    /// Present only when a query was named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<QuerySavings>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuerySavings {
    pub query: String,
    /// Symbols the query returned within its budget.
    pub hits: usize,
    /// What the map's answer cost, as the engine itself accounted for it.
    pub answer_tokens: u32,
    /// Distinct files the answer pointed into.
    pub files_named: usize,
    /// Bytes of those files. The alternative this is compared against is
    /// "read the files the map named" — nothing cheaper would answer the same
    /// question, and anything an unindexed reader did would cost more.
    pub files_bytes: u64,
    /// Files among those named that could not be read to size them.
    pub files_unreadable: usize,
}

/// How a symbol differs between the indexed file and a candidate buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreviewChange {
    /// Not in the indexed file. Nothing can be depending on it yet.
    Added,
    /// In the indexed file, absent from the buffer. Callers break.
    Removed,
    /// Declaration changed. Callers may break — this is the interesting case.
    SignatureChanged,
    /// Same declaration, different body. Callers still compile; behaviour moved.
    BodyChanged,
    /// Changed, and nothing could separate the declaration from the body —
    /// the grammar exposes no body field on this construct. Grouped with the
    /// caller-affecting changes, because reporting a break that did not happen
    /// costs a reader a look, and missing one costs them a build.
    Changed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewSymbol {
    pub symbol_name: String,
    pub qualified_name: String,
    pub kind: String,
    pub change: PreviewChange,
    /// The indexed declaration, when there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    /// The buffer's declaration, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewCaller {
    /// The symbol in the edited file that this call targets.
    pub target_symbol: String,
    pub caller_file: String,
    pub caller_symbol: String,
    pub confidence: f32,
}

/// What a candidate edit would do to the graph, computed without writing it.
///
/// The delta is withheld entirely when the buffer does not parse. A file that
/// fails to parse yields no symbols, so a naive diff reports every symbol in it
/// as removed and every caller as breaking — the most alarming possible output,
/// produced by a typo. `delta_available` is the gate, and `parse_status` says
/// why when it is false.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewReport {
    pub file_path: String,
    /// `Clean`, `Partial`, `Fallback` or `Failed`, from the buffer's parse.
    pub parse_status: String,
    /// False when the buffer did not parse well enough to diff against.
    pub delta_available: bool,
    /// Whether the file is in the latest generation. Governs whether the
    /// caller graph below has anything to say about it; the symbol delta does
    /// not come from the index.
    pub file_is_indexed: bool,
    /// What the buffer was diffed against: `disk` (the file's current content),
    /// `nothing` (no such file, so every symbol is an addition), or
    /// `unreadable` (the file exists and could not be read).
    ///
    /// `unreadable` is a distinct value rather than a reuse of `nothing`
    /// because the two license opposite conclusions: `nothing` means there was
    /// genuinely no prior content, so "every symbol is an addition" is true;
    /// `unreadable` means the comparison did not happen, and reporting it as
    /// `nothing` made a real removal disappear behind a clean bill of health.
    /// `delta_available` is `false` whenever this is `unreadable`.
    pub compared_against: String,
    /// Set when the delta is reported but should be read with care — a partial
    /// parse can hide a symbol and make it look removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
    pub symbols: Vec<PreviewSymbol>,
    /// Symbols present in both versions with an identical declaration, whose
    /// *bodies* nothing compared — one side or the other carries no body
    /// signature, because the body is under the size floor or the file has no
    /// linked grammar.
    ///
    /// A count rather than a row each: on a real file most symbols are small,
    /// and a line per uncompared accessor would bury the handful of findings
    /// the report exists for. But it is not nothing, either — these symbols
    /// were not found to be unchanged, they were not examined — so the number
    /// is carried instead of dropped.
    #[serde(default)]
    pub bodies_not_compared: usize,
    /// Call edges into the affected symbols that fell below the confidence
    /// floor, and so are not listed above.
    ///
    /// Almost always name-only attribution — the resolver matching a bare
    /// `.get(...)` to every `get` in the tree. Counted so that "no callers
    /// affected" cannot quietly mean "none we were willing to vouch for".
    #[serde(default)]
    pub ambiguous_callers: usize,
    /// Calls from other files into symbols this edit removes or re-declares.
    pub broken_callers: Response<PreviewCaller>,
}

/// A duplicate-code report, with the coverage it was computed over.
///
/// The coverage is not a footnote. `groups: []` on its own is unreadable: it
/// says the same thing for a tree with no duplication and for a tree where
/// nothing could be signed, and those call for opposite reactions. Carrying the
/// denominator makes the difference visible without the reader having to know
/// how signing works.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneReport {
    pub groups: Response<devmap_analyze::CloneGroup>,
    /// Symbols that carried a body signature.
    pub signed_symbols: usize,
    /// Symbols with none: below the size floor, a kind with no comparable body,
    /// or a file no grammar parsed.
    pub unsigned_symbols: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolHit {
    pub symbol_name: String,
    pub file_path: String,
    pub kind: String,
    pub span: (u32, u32),
    pub source_span: String, // R2: verbatim source lines grouped by file
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_unavailable_reason: Option<String>,
    /// Bytes of the symbol's source that were **not** included in
    /// `source_span`, when it had to be capped to fit the token budget.
    ///
    /// `None` means `source_span` is the whole symbol, which is what R2's
    /// "verbatim" promises. A capped span that said nothing would break that
    /// promise silently — a consumer would read a truncated function body as
    /// the complete one — so the omission is reported rather than implied.
    /// Serialized only when it happened, so existing consumers see no new key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_span_omitted_bytes: Option<u32>,
    /// The whitespace before the symbol on its first line, when the span
    /// starts mid-line — a method inside a class, a function inside a module
    /// block. `source_span` is verbatim from the symbol's first byte, so its
    /// first line has lost this indentation while every later line kept its
    /// own; a reader that prepends this sees the lines as the file has them.
    /// `None` at column zero, when anything but spaces and tabs precedes the
    /// symbol, or when the source was unavailable; omitted then, so existing
    /// consumers see no new key for top-level symbols.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_indent: Option<String>,
    /// `"secret_path"` when the file is one of `policy.SecretPathPatterns`.
    /// The location is reported and the text is not: an empty `source_span` with
    /// this set was withheld, which is a different answer from a symbol whose
    /// span is empty or a file that could not be read. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
    pub score: f32,
}

/// One distance band of an inbound blast radius.
///
/// `nodes` is what the walk reached at exactly this depth; `node_count` is how
/// many it reached, which stays exact even when the band's list was trimmed to
/// fit the budget. `lowest_confidence` is the weakest edge that reached
/// anything in the band — a blast radius held together by name-only
/// attribution should not read like one built from resolved calls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlastLayer {
    pub depth: usize,
    pub nodes: Vec<String>,
    /// Nodes first reached at this depth, before any per-layer trimming.
    pub node_count: u32,
    /// Nodes omitted from `nodes` by the per-layer cap. Zero means the list is
    /// the whole band.
    #[serde(default)]
    pub nodes_omitted: u32,
    /// Weakest confidence among the edges that reached this band. `None` when
    /// the band is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowest_confidence: Option<f32>,
    /// Sampled nodes first reached by an edge that is not interface dispatch.
    /// Empty, and omitted, when this radius contains no dispatch edge — a
    /// direct-only answer keeps the wire form it had before these fields.
    /// A node reached by both kinds in the same band is listed in both.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub direct: Vec<String>,
    /// Sampled nodes first reached by a `Dispatch` edge. Same omission rule
    /// as `direct`. Depth is unchanged: a dispatch caller is still one hop.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dispatch: Vec<String>,
}

/// What an inbound walk from a set of seeds reaches, banded by distance.
///
/// Distance is the point of the shape: "42 symbols are affected" is far less
/// useful than "3 call it directly and 39 are reached through those 3". The
/// kernel's [`crate::StoreQueryEngine::impact`] answers reachability as a flat
/// edge list; this answers *how far*, which is what a blast radius is for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlastRadius {
    /// Node ids the walk started from, after matching the caller's targets
    /// against the graph. A bounded, budget-charged sample: a file-path target
    /// seeds one start per symbol in the file, so the whole list can be as long
    /// as the file. [`Self::seeds_total`] is the exact count.
    pub seeds: Vec<String>,
    /// How many starts the walk had, whatever [`Self::seeds`] lists. Absent
    /// from the wire form only when there were none.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub seeds_total: u32,
    /// Starts the walk had that [`Self::seeds`] does not list: the sample's
    /// count or token cap. Zero, and absent, when the list is the whole set.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub seeds_omitted: u32,
    /// Targets that matched no traversal start. Carried rather than dropped:
    /// a blast radius computed from two of three targets must never read as
    /// one computed from all three.
    #[serde(default)]
    pub unmatched_targets: Vec<String>,
    pub layers: Response<BlastLayer>,
    /// Distinct nodes reached, excluding the seeds themselves.
    pub total_impacted: u32,
}

/// An `impact` answer together with how far each reached symbol actually is.
///
/// [`crate::StoreQueryEngine::impact`] answers *what* reaches a target, as a
/// flat edge list. That is the whole answer to "show me the callers" and it is
/// not the answer to "how big is this change": a consumer needing distance
/// bands had to invent them, and the one in this repository invented them
/// wrongly — it relabelled everything a depth-3 reverse walk reached as
/// `depth: 1, confidence: extracted`, publishing a three-hop transitive
/// dependent as a direct, deterministically-resolved caller.
///
/// So the bands come from the kernel, and they come from the [`BlastRadius`]
/// that `explore` and `affected` already return rather than from a second shape
/// that could drift from it. `edges` is flattened, so the wire form is exactly
/// the `impact` object every existing consumer reads plus one new key: a client
/// that predates this reads the response it always read.
///
/// Both halves are budgeted out of the *same* allowance — a caller that asked
/// for 2,000 tokens gets 2,000, not 2,000 per half. See
/// [`crate::StoreQueryEngine::impact_layered`] for the split and for why this
/// surface takes no rung floor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayeredImpact {
    /// Exactly what `impact` returns, under its own share of the budget.
    #[serde(flatten)]
    pub edges: Response<ResolvedEdge>,
    /// The same walk, banded by distance from the seeds.
    pub blast_radius: BlastRadius,
}

/// One matched definition, with its source and both call-graph directions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploreDefinition {
    /// `file::symbol`, the identity every other devmap surface uses.
    pub id: String,
    pub symbol_name: String,
    pub qualified_name: String,
    pub file_path: String,
    pub kind: String,
    /// Language recorded for the file in this generation. `None` means the
    /// generation holds no row for it — "not recorded", never "no language".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// 1-based inclusive line range, or `(0, 0)` when the source could not be
    /// read — in which case `source_unavailable_reason` says why.
    pub span: (u32, u32),
    pub source: String,
    /// Set when the file behind this definition could not be read at query
    /// time. An empty `source` with no reason means the symbol's span is
    /// genuinely empty; an empty `source` *with* a reason means nothing was
    /// examined. Those are different answers and must not share a shape.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_unavailable_reason: Option<String>,
    /// Bytes of the symbol's source omitted to fit the budget. Absent means
    /// `source` is the whole span.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_omitted_bytes: Option<u32>,
    /// `"secret_path"` when the file is one of `policy.SecretPathPatterns`.
    /// The location is reported and the text is not: an empty `source` with
    /// this set was withheld, which is a different answer from a symbol whose
    /// span is empty or a file that could not be read. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
    pub score: f32,
    /// Inbound edges. A whole [`Response`], so `total` stays exact even when
    /// the budget bought no items — "0 shown of 42" is not "no callers".
    pub callers: Response<ResolvedEdge>,
    /// Outbound edges, on the same terms.
    pub callees: Response<ResolvedEdge>,
}

/// How one caller-supplied token budget was divided across `explore`'s parts.
///
/// Published rather than implied. `explore` returns four things and a single
/// `tokens_used` on the definition list would describe only one of them; a
/// reader who cannot see the split cannot tell a thin edge list caused by the
/// graph from one caused by the allowance.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ExploreBudget {
    /// What the caller asked for.
    pub total: u32,
    /// Share spent packing definitions and their source spans.
    pub definitions: u32,
    /// Share each caller/callee list of each returned definition may spend.
    pub edges_per_direction: u32,
    /// Share spent on the blast radius layers.
    pub blast_radius: u32,
}

/// Definitions matching a query, their neighbourhoods, and their blast radius.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploreReport {
    pub query: String,
    /// Ranked before truncation, and `total` is the measured match count for
    /// the whole index — not the size of the page the budget could show.
    pub definitions: Response<ExploreDefinition>,
    /// Cap the caller asked for, echoed so a short list is attributable.
    pub limit: u32,
    pub blast_radius: BlastRadius,
    pub budget: ExploreBudget,
    /// Path, language and kind narrowing applied to the definition search.
    /// Absent when the caller narrowed nothing, so an older reader still parses
    /// an unscoped answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<crate::scope::ScopeReport>,
}

/// One place a string literal is written, and the symbol that encloses it.
///
/// `qualified_name` is the graph's spelling (`file::Type.method`), empty when
/// the literal sits outside every symbol. `line` is 1-based.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LiteralSite {
    pub file_path: String,
    pub line: u32,
    /// The literal's text, or `secret::WITHHELD_LITERAL_VALUE` when
    /// `withheld` is set.
    pub value: String,
    pub qualified_name: String,
    pub symbol_name: String,
    /// `"secret_path"` when the file is one of `policy.SecretPathPatterns`.
    /// The location is reported and the text is not: `value` is the
    /// withheld marker, never the string the file writes. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
}

/// Where a string value is written.
///
/// `exact` false is a prefix: `session.` matches `session.spawn`. Counts obey
/// `shown + hidden == total`. `walk_incomplete` is set when a page cap cut the
/// rows before the token budget did, so `hidden` includes sites this page
/// never loaded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LiteralReport {
    pub query: String,
    pub exact: bool,
    pub items: Vec<LiteralSite>,
    pub shown: u32,
    pub hidden: u32,
    pub total: u32,
    pub truncated: bool,
    pub tokens_used: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walk_incomplete: Option<String>,
}

/// A test file the inbound walk reached, and how far away it was.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AffectedTest {
    pub path: String,
    /// Shortest distance from any seed to a symbol in this file. `0` means the
    /// target itself lives in a test file.
    pub depth: usize,
    /// Symbols in this file the walk reached. Bounded; `reached_symbols` is the
    /// exact count.
    pub symbols: Vec<String>,
    pub reached_symbols: u32,
}

/// Test files reachable through the inbound blast radius of some targets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AffectedTestsReport {
    pub targets: Vec<String>,
    /// Ranked nearest-first, then by path, before truncation.
    pub tests: Response<AffectedTest>,
    pub blast_radius: BlastRadius,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub subsystems: Vec<SubsystemEntry>,
    pub entry_roots: Vec<String>,
    pub important_files: Vec<String>,
    pub freshness: FreshnessInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubsystemEntry {
    pub name: String,
    pub path: String,
    pub entry_points: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreshnessInfo {
    pub head_sha: String,
    pub generation_id: u32,
    pub pending_count: usize,
    /// Freshness fields the *caller* computed, stamped verbatim into both
    /// artifacts when present.
    ///
    /// The kernel cannot compute these — they are SHA-1 digests over the git
    /// file set and no hashing crate is linked in this workspace — and it must
    /// not invent them, because an empty `indexed_hash` that reads as a
    /// computed answer is precisely the confusion `meta.devmap_rust.unavailable`
    /// exists to prevent. So each is `None` until a caller supplies a real
    /// value, and the corresponding "unavailable" marker is emitted only while
    /// it stays `None`.
    ///
    /// This lives on `FreshnessInfo` rather than being passed beside it so that
    /// the map and the graph cannot be stamped from different sources: one
    /// freshness identity, written once, for both artifacts.
    #[serde(default)]
    pub stamped: StampedFreshness,
}

/// Freshness digests supplied by the caller, each independently optional.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StampedFreshness {
    pub generated_head: Option<String>,
    pub indexed_hash: Option<String>,
    pub content_fingerprint: Option<String>,
}

impl StampedFreshness {
    /// Whether any digest was supplied. Used to decide whether the artifact is
    /// carrying caller-computed freshness at all.
    pub fn is_empty(&self) -> bool {
        self.generated_head.is_none()
            && self.indexed_hash.is_none()
            && self.content_fingerprint.is_none()
    }
}

impl FreshnessInfo {
    /// Construct with no caller-supplied digests — the kernel-only identity.
    pub fn new(head_sha: String, generation_id: u32, pending_count: usize) -> Self {
        Self {
            head_sha,
            generation_id,
            pending_count,
            stamped: StampedFreshness::default(),
        }
    }

    /// `generated_head` as it should appear in an artifact: the caller's value
    /// when it supplied one, otherwise the newest persisted generation's head.
    ///
    /// These answer different questions and the difference is load-bearing.
    /// The kernel's `head_sha` is the head of the last generation actually
    /// persisted; a consumer's staleness check asks whether the artifact
    /// describes the tree at the *current* `git rev-parse HEAD`. An incremental
    /// build that finds nothing changed used to persist no generation, so after
    /// a commit touching nothing indexed the kernel value pointed at the
    /// previous commit and the map read stale the moment it was written. The
    /// skip path now restamps that generation's `head_sha` once file hashes
    /// have proved the tree unchanged, so the two agree.
    pub fn generated_head(&self) -> &str {
        self.stamped
            .generated_head
            .as_deref()
            .unwrap_or(&self.head_sha)
    }
}

/// How a file sits in the index for [`crate::StoreQueryEngine::skeleton`].
///
/// An empty file and a path the index does not contain are different facts.
/// Collapsing them into one empty list would let a caller read "nothing here"
/// for a path that was never examined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkeletonPresence {
    /// The latest generation holds this path and at least one definition.
    Indexed,
    /// The path is in the generation, but the extractor recorded no symbols.
    Empty,
    /// The latest generation has no row for this path.
    NotInIndex,
}

/// One definition as a signature and a span — never the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkeletonSymbol {
    pub qualified_name: String,
    pub kind: String,
    /// One-based inclusive lines in the on-disk file when it could be read;
    /// otherwise derived from a synthetic line map of the stored spans alone
    /// and reported with `lines_from_bytes: true`.
    pub start_line: u32,
    pub end_line: u32,
    pub start_byte: usize,
    pub end_byte: usize,
    /// True when `start_line`/`end_line` were estimated from byte offsets
    /// without the file's text — a lower bound on the real line numbers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lines_from_bytes: bool,
    /// Declaration text when the extractor recorded one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Always set when `signature` is absent: the span is still returned, and
    /// this names that the signature was not extracted rather than leaving a
    /// silent hole.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_note: Option<String>,
    /// `"secret_path"` when the file is one of `policy.SecretPathPatterns`.
    /// The span is reported and the declaration text is not: `signature` is
    /// absent and `signature_note` says it was withheld rather than not
    /// extracted. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<String>,
}

/// File signatures without bodies, budgeted like every other query envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkeletonReport {
    pub file: String,
    pub presence: SkeletonPresence,
    pub items: Vec<SkeletonSymbol>,
    pub shown: u32,
    pub total: u32,
    pub truncated: bool,
    pub source_freshness: SourceFreshness,
    pub resolution: ResolutionAvailability,
}
