//! `code_graph.json` — the symbol-level companion artifact to `repo_map.json`.
//!
//! The Python incumbent writes two files from one `dev map` run: the
//! file-level `repo_map.json` (see `manifest.rs`) and this symbol-level graph.
//! Eleven modules under `src/devcouncil/` read it, and `CLAUDE.md` names it as
//! the graph agents should consult, so the Rust kernel cannot replace the
//! Python mapper while emitting only half its output.
//!
//! The schema is taken from the live artifact and from
//! `src/devcouncil/indexing/graph/schema.py`, which is the pydantic model every
//! consumer validates against: unknown `NodeKind` or `Confidence` values make
//! `CodeGraph.model_validate` raise, so the mapping tables below are a
//! contract, not a convenience.
//!
//! **What this module refuses to do is as load-bearing as what it emits.** The
//! Rust kernel does not compute file-level reachability, does not persist an
//! edge's reason string, and produces no SHA-1 file fingerprints. Each of those
//! has a natural-looking zero value — an empty `unreachable_files`, an empty
//! `reason`, an empty `indexed_hash` — that reads to a consumer as a computed
//! answer. Every one is therefore paired with an explicit marker under
//! `meta.devmap_rust`, and `meta.liveness_unreachable_unreliable` is set
//! unconditionally, which is the flag `CLAUDE.md` already tells agents means
//! "ignore `unreachable_files`".

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;

use crate::artifacts::{
    file_area, refuse_foreign_artifact, string_at, write_atomic, write_consumer_artifact,
};
use crate::engine::byte_span_to_line_range_in;
use crate::manifest::{entry_root_paths, CONSUMER_MAP_ENGINE, UNWIRED_CANDIDATE_CAP};
use crate::model::FreshnessInfo;
use devmap_analyze::model::{AnalysisStatus, AnalysisSummary};
use devmap_extract::languages::Capability;
use devmap_extract::model::{
    confidence_millis, EdgeKind, ExtractedSymbol, Extraction, LineIndex, ParseOutcome, SymbolKind,
    WiringKind,
};
use devmap_resolve::model::ResolvedEdge;
use serde::ser::SerializeMap;
use serde::Serialize;
use serde_json::{json, Map, Value};

/// Every top-level key `code_graph.json` carries, sorted.
///
/// The contract with `schema.py`'s `CodeGraph`, declared once. It was written
/// out by hand in three places — this module's own test, the CLI artifact test,
/// and the pydantic model — and adding `dead_clusters_incomplete` to the writer
/// broke two of them separately, which is the drift this list exists to end.
///
/// Additive by convention: pydantic ignores unknown keys, so a consumer that
/// predates a key reads the artifact unchanged and `CODE_GRAPH_SCHEMA_VERSION`
/// does not move. What must not happen is a key on one side and not the other,
/// because *that* is silent — the field simply loads as its default, and for
/// `dead_clusters` that default said "the component pass never ran".
pub const CODE_GRAPH_TOP_LEVEL_KEYS: &[&str] = &[
    "content_fingerprint",
    "dead_clusters",
    "dead_clusters_incomplete",
    "dead_clusters_truncated",
    "dead_code",
    "edges",
    "entry_roots",
    "generated_head",
    "indexed_hash",
    "meta",
    "nodes",
    "schema_version",
    "unreachable_files",
    "unreachable_files_detailed",
    "unwired_candidates",
    "unwired_candidates_detailed",
];

/// `SCHEMA_VERSION` in `src/devcouncil/indexing/graph/schema.py`.
pub const CODE_GRAPH_SCHEMA_VERSION: u32 = 2;

/// Byte ceiling for the verbose `code_graph.json` export.
///
/// Matches [`crate::host::DEFAULT_ARTIFACT_BYTES`]: a host that opens the
/// artifact refuses anything larger, so writing past this limit would only
/// produce a file nothing trusted can load. Oversized exports become a stub
/// marked with `meta.graph_export_incomplete_reason` — the store stays
/// canonical, which is what the agent guide already assumes.
pub const CODE_GRAPH_EXPORT_MAX_BYTES: u64 = crate::host::DEFAULT_ARTIFACT_BYTES;

// The consumer default paths that used to live here — `CODE_GRAPH_DEFAULT_OUTPUT`
// and `CODE_GRAPH_COMPACT_DEFAULT_OUTPUT` — are gone rather than updated. Which
// directory holds an artifact is now resolved per repository by
// `devmap_extract::paths`, so a fixed relative string could only be right for
// one of the two layouts, and a caller reading it would write the graph
// somewhere the reader of that repository does not look. Use
// `devmap_extract::paths::code_graph_path` / `compact_code_graph_path`.

/// Milliconfidence floors for the Python tri-state `Confidence` enum.
///
/// Compared in milliconfidence rather than as `f32` for the reason
/// `Confidence::to_millis` exists: SQLite REAL cannot round-trip `f32` 0.9, so
/// an edge persisted at HIGH reads back as 0.89999997 and a `>= 0.9` float
/// comparison silently demotes every unique-global call to `inferred`.
const EXTRACTED_FLOOR_MILLIS: i64 = 900;
const INFERRED_FLOOR_MILLIS: i64 = 400;

/// Node kinds the Python `NodeKind` enum accepts.
///
/// Pinned as a list, not merely produced by the mapping function, so
/// `every_symbol_kind_maps_into_the_frozen_node_kind_set` can prove the mapping
/// stays inside it. A value outside this set does not degrade the artifact — it
/// makes `CodeGraph.model_validate` raise and every consumer lose the graph.
#[cfg(all(test, feature = "parse"))]
const PYTHON_NODE_KINDS: &[&str] = &[
    "file",
    "module",
    "namespace",
    "package",
    "function",
    "class",
    "method",
    "interface",
    "type",
    "struct",
    "enum",
    "trait",
    "property",
    "variable",
    "route",
    "event",
    "state",
    "provider",
    "component",
    "dynamic",
    "rationale",
];

/// Every `SymbolKind` the extractor can emit, as its Python `NodeKind` value.
pub(crate) fn node_kind_label(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::File => "file",
        SymbolKind::Module => "module",
        SymbolKind::Class => "class",
        SymbolKind::Struct => "struct",
        SymbolKind::Enum => "enum",
        SymbolKind::Interface => "interface",
        SymbolKind::Trait => "trait",
        SymbolKind::Function => "function",
        SymbolKind::Method => "method",
        // A field is a named member of a type, which is what Python's
        // `property` denotes. `variable` is the module-level bucket and would
        // lose the ownership the extractor recorded.
        SymbolKind::Field => "property",
        SymbolKind::Variable => "variable",
        SymbolKind::Route => "route",
        SymbolKind::Endpoint => "route",
        SymbolKind::EventSubscriber => "event",
        SymbolKind::Dependency => "package",
        SymbolKind::Subsystem => "namespace",
        SymbolKind::Community => "namespace",
        // A compatibility projection, not a claim. `PYTHON_NODE_KINDS` is a
        // frozen set — a value outside it makes `CodeGraph.model_validate`
        // raise and every consumer of this artifact lose the whole graph — so a
        // kind added after it was frozen has to land on an existing member.
        // `property` is the closest: a named member a file declares, which is
        // what a DOM hook and a stylesheet rule both are. The exact kind is not
        // lost, because this mapping feeds only the exported `code_graph.json`;
        // the store's own `kind` column carries `MarkupAnchor`/`StyleRule`
        // verbatim and every `devmap` query reads that.
        SymbolKind::MarkupAnchor | SymbolKind::StyleRule => "property",
        // Same projection rule: a `macro_rules!` macro is invoked, and among the
        // frozen kinds a function is what is invoked. The store keeps `Macro`.
        SymbolKind::Macro => "function",
    }
}

/// Convert a stored `payload_nodes.kind` string (`SymbolKind::as_str()`) to the
/// exported `code_graph.json` node kind label.
pub(crate) fn node_kind_label_from_str(stored: &str) -> &'static str {
    match stored {
        "File" => node_kind_label(SymbolKind::File),
        "Module" => node_kind_label(SymbolKind::Module),
        "Class" => node_kind_label(SymbolKind::Class),
        "Struct" => node_kind_label(SymbolKind::Struct),
        "Enum" => node_kind_label(SymbolKind::Enum),
        "Interface" => node_kind_label(SymbolKind::Interface),
        "Trait" => node_kind_label(SymbolKind::Trait),
        "Function" => node_kind_label(SymbolKind::Function),
        "Method" => node_kind_label(SymbolKind::Method),
        "Field" => node_kind_label(SymbolKind::Field),
        "Variable" => node_kind_label(SymbolKind::Variable),
        "Route" => node_kind_label(SymbolKind::Route),
        "Endpoint" => node_kind_label(SymbolKind::Endpoint),
        "EventSubscriber" => node_kind_label(SymbolKind::EventSubscriber),
        "Dependency" => node_kind_label(SymbolKind::Dependency),
        "Subsystem" => node_kind_label(SymbolKind::Subsystem),
        "Community" => node_kind_label(SymbolKind::Community),
        "MarkupAnchor" => node_kind_label(SymbolKind::MarkupAnchor),
        "StyleRule" => node_kind_label(SymbolKind::StyleRule),
        "Macro" => node_kind_label(SymbolKind::Macro),
        _ => "property",
    }
}

/// Every edge-kind string this writer can emit, in the order of [`EdgeKind`].
///
/// `pub` so a query surface can validate a caller's relationship name against
/// exactly what the emitter produces. Restating the list somewhere else is how
/// `EXTENDS` came to be an accepted relationship type in the Python Cypher
/// subset while the graph emitted `inherits`: the query parsed, the name was
/// "supported", and it matched zero edges — reported as an empty result rather
/// than as a name nothing can match.
pub const EDGE_KIND_LABELS: &[&str] = &[
    "imports",
    "calls",
    "contains",
    "defines",
    "instantiates",
    "inherits",
    "implements",
    "subscribes",
    "routes_to",
    "registers",
    "wired_to",
    "member_of",
    "depends_on",
    "taint_flow",
    "references",
];

/// Rust `EdgeKind` as the edge-kind string Python consumers match on.
///
/// `GraphEdge.kind` is a free `str`, so this is not validated on import — which
/// makes it easier to get silently wrong. `Extends` becoming `inherits` is the
/// one non-identity rename and it is the name the Python resolver emits.
pub(crate) fn edge_kind_label(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Imports => "imports",
        EdgeKind::Calls => "calls",
        EdgeKind::Contains => "contains",
        EdgeKind::Defines => "defines",
        EdgeKind::Instantiates => "instantiates",
        EdgeKind::Extends => "inherits",
        EdgeKind::Implements => "implements",
        EdgeKind::SubscribesTo => "subscribes",
        EdgeKind::HandlesRoute => "routes_to",
        EdgeKind::Registers => "registers",
        EdgeKind::WiredTo => "wired_to",
        EdgeKind::MemberOf => "member_of",
        EdgeKind::DependsOn => "depends_on",
        EdgeKind::TaintFlow => "taint_flow",
        EdgeKind::References => "references",
    }
}

/// Numeric confidence as Python's tri-state `Confidence`.
///
/// `DETERMINISTIC`/`HIGH` are the resolution ladder's evidence-backed rungs and
/// map to `extracted`; the `SPECULATIVE` fan-out of an ambiguous global is
/// exactly what `ambiguous` means, and must never read as `inferred` — a
/// consumer that trusts `inferred` edges as real callers is how a live symbol
/// stops looking dead for the wrong reason.
pub(crate) fn confidence_label(value: f32) -> &'static str {
    let millis = confidence_millis(value);
    if millis >= EXTRACTED_FLOOR_MILLIS {
        "extracted"
    } else if millis >= INFERRED_FLOOR_MILLIS {
        "inferred"
    } else {
        "ambiguous"
    }
}

fn contract_language(rel_path: &str) -> &'static str {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".json") {
        "json"
    } else if lower.ends_with(".md") {
        "markdown"
    } else if lower.ends_with(".proto") {
        "proto"
    } else if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        "yaml"
    } else {
        "contract"
    }
}

/// Bucket label for a file, shared with `repo_map.json`'s `files[].area`.
/// A symbol's identity relative to its own file: `MyClass.execute`.
///
/// Mirrors `dead_symbol_identity` in `devmap-analyze`, which builds the
/// `symbol_name` carried on every `DeadSymbolReport`. The two must agree
/// because `dead_code[].id` is rebuilt as `file_path::symbol_name` and looked
/// up against the node ids produced here;
/// `dead_code_ids_join_the_node_ids_and_a_miss_is_explicit` fails the moment
/// they diverge.
fn relative_qualname<'a>(symbol: &'a ExtractedSymbol, file_path: &str) -> &'a str {
    symbol
        .qualified_name
        .strip_prefix(file_path)
        .and_then(|rest| rest.strip_prefix("::"))
        .unwrap_or(&symbol.name)
}

/// `extras.line_resolution` where a span could not be turned into lines.
const LINE_UNAVAILABLE: &str =
    "unavailable: source file could not be read from the indexed repository root";

/// File path to community name, smallest name winning a tie.
///
/// `CommunityReport::members` is derived from clustering and a file can appear
/// in more than one report; picking by sorted name rather than by iteration
/// order is what keeps two cold builds byte-identical.
pub(crate) fn community_by_file(analysis: &AnalysisSummary) -> BTreeMap<&str, &str> {
    let mut ordered: Vec<&_> = analysis.communities.iter().collect();
    ordered.sort_by(|left, right| {
        left.name
            .cmp(&right.name)
            .then_with(|| left.community_id.cmp(&right.community_id))
    });
    let mut by_file: BTreeMap<&str, &str> = BTreeMap::new();
    for community in ordered {
        for member in &community.members {
            by_file.entry(member.as_str()).or_insert(&community.name);
        }
    }
    by_file
}

/// Lightweight per-file flags (`unwired`, `entry_roots`, `file_liveness`)
/// computed by streaming `file_payloads` one row at a time (decoding only
/// `wiring`) and reading `Store::generation_edges` directly — zero retained
/// `Extraction` or `serde_json::Value` graph DOM.
pub(crate) struct StoreFileFlags {
    pub(crate) unwired: BTreeSet<String>,
    pub(crate) entry_roots: BTreeSet<String>,
    /// File path -> `(liveness_label, liveness_reason)`.
    pub(crate) file_liveness: BTreeMap<String, (&'static str, String)>,
}

///
/// `recorded_unwired` is the generation's own unwired scan, written at build
/// time by `devmap_analyze::unwired_candidates` — the owner `code_graph.json`
/// calls too. When it is present it is the unwired set, so a store-direct view
/// agrees with the artifact, multi-hop dead import chains and isolated import
/// cycles included. The one-hop inbound join below answers only for a
/// generation written before the scan was recorded.
pub(crate) fn compute_store_file_flags(
    store: &devmap_store::Store,
    edge_index: Option<&devmap_store::GenerationEdges>,
    recorded_unwired: Option<&devmap_analyze::UnwiredScan>,
) -> anyhow::Result<StoreFileFlags> {
    struct FileMeta {
        path: String,
        language: String,
        liveness_candidate: bool,
        parse_loss: bool,
        has_imports_cap: bool,
    }

    let mut non_authoring_importers: BTreeSet<String> = BTreeSet::new();
    let mut dynamic_forms: BTreeSet<String> = BTreeSet::new();
    let mut entry_roots: BTreeSet<String> = BTreeSet::new();
    let mut file_liveness: BTreeMap<String, (&'static str, String)> = BTreeMap::new();
    let mut files: Vec<FileMeta> = Vec::new();

    store.for_each_latest_file_wiring_until(
        &mut || false,
        |path, language, parse_outcome, engine, wiring| {
            // A test, vendored or generated file's dynamic import is no more
            // production wiring than its static one (#303).
            let non_authoring = wiring.iter().any(|w| {
                matches!(
                    w.kind,
                    WiringKind::TestFile | WiringKind::Vendored | WiringKind::GeneratedFile
                )
            });
            if non_authoring {
                non_authoring_importers.insert(path.to_string());
            }
            if !non_authoring {
                for w in wiring {
                    if w.kind == WiringKind::DynamicImport {
                        dynamic_forms.insert(w.target_symbol.clone());
                    }
                }
            }
            if wiring.iter().any(|w| {
                matches!(
                    w.kind,
                    WiringKind::ScriptEntry
                        | WiringKind::FrameworkDecorator
                        | WiringKind::TargetRoot
                        | WiringKind::ToolConfig
                )
            }) {
                entry_roots.insert(path.to_string());
            }

            let liveness = devmap_extract::model::file_liveness_of(path, language, wiring);
            let why = match &liveness {
                devmap_extract::model::FileLiveness::NotCode { reason } => (*reason).to_string(),
                devmap_extract::model::FileLiveness::Exempt { kind, reason } => {
                    format!("{kind:?}: {reason}")
                }
                devmap_extract::model::FileLiveness::Candidate => String::new(),
            };
            let liveness_candidate =
                matches!(liveness, devmap_extract::model::FileLiveness::Candidate);
            file_liveness.insert(path.to_string(), (liveness.label(), why));

            let is_parse_failure = matches!(parse_outcome, ParseOutcome::Failed { .. })
                && !matches!(
                    engine,
                    devmap_extract::model::ExtractionEngine::NotApplicable { .. }
                );
            let parse_loss =
                is_parse_failure || matches!(parse_outcome, ParseOutcome::Fallback { .. });
            let has_imports_cap = devmap_extract::model::capabilities_of(language, engine)
                .contains(Capability::Imports);
            files.push(FileMeta {
                path: path.to_string(),
                language: language.to_string(),
                liveness_candidate,
                parse_loss,
                has_imports_cap,
            });
        },
    )?;

    let mut depended_on_by_production: BTreeSet<String> = BTreeSet::new();
    let mut imported_go_packages: BTreeSet<String> = BTreeSet::new();
    if let Some(edge_index) = edge_index {
        for eid in 0..edge_index.len() as u32 {
            let kind = edge_index.kind(eid);
            if matches!(
                kind,
                EdgeKind::Contains | EdgeKind::Defines | EdgeKind::MemberOf
            ) {
                continue;
            }
            if kind != EdgeKind::Imports
                && confidence_millis(edge_index.confidence(eid)) < EXTRACTED_FLOOR_MILLIS
            {
                continue;
            }
            let src_file = edge_index.source_file(eid);
            let dst_file = edge_index.target_file(eid);
            if src_file == dst_file || non_authoring_importers.contains(src_file) {
                continue;
            }
            if let Some(package_node) = dst_file.strip_prefix("package:") {
                // `package:./pkg` and a slashless `package:pkg` are the
                // repository root, whose files have directory `""` below (see
                // `devmap_analyze::unwired`).
                let directory = match package_node.rsplit_once('/') {
                    Some((".", _)) | None => "",
                    Some((directory, _)) => directory,
                };
                imported_go_packages.insert(directory.to_string());
                continue;
            }
            // A synthetic `contract:<path>` boundary node is not a file a
            // production importer depends on; its member files carry the wiring.
            if dst_file.starts_with("module:")
                || dst_file.starts_with(devmap_resolve::resolver::CONTRACT_NODE_PREFIX)
            {
                continue;
            }
            depended_on_by_production.insert(dst_file.to_string());
        }
    }

    if let Some(scan) = recorded_unwired {
        return Ok(StoreFileFlags {
            unwired: scan.paths.iter().cloned().collect(),
            entry_roots,
            file_liveness,
        });
    }
    let dynamic_refs: BTreeSet<&str> = dynamic_forms.iter().map(String::as_str).collect();
    let mut unwired: BTreeSet<String> = BTreeSet::new();
    for file in &files {
        if depended_on_by_production.contains(file.path.as_str()) {
            continue;
        }
        if file.language == "go" && !imported_go_packages.is_empty() {
            let dir = file.path.rsplit_once('/').map_or("", |(d, _)| d);
            if imported_go_packages.contains(dir) {
                continue;
            }
        }
        if devmap_analyze::unwired::reached_dynamically(&file.path, &dynamic_refs) {
            continue;
        }
        if !file.liveness_candidate || file.parse_loss || !file.has_imports_cap {
            continue;
        }
        unwired.insert(file.path.clone());
    }

    Ok(StoreFileFlags {
        unwired,
        entry_roots,
        file_liveness,
    })
}

/// Counters the artifact reports about its own completeness.
#[derive(Default)]
struct GraphProvenance {
    /// Every node id dropped because an earlier node already held it, symbol
    /// and route alike.
    duplicate_node_ids_dropped: usize,
    /// Route nodes written from `ext.routes`. They are the one node kind the
    /// index does not count as a symbol, so a reader comparing this artifact's
    /// node count with the index's symbol count has to take them out first; it
    /// cannot find them by kind, because a symbol of kind Route or Endpoint is
    /// labelled `route` too.
    route_nodes: usize,
    /// Synthetic contract boundary nodes (`contract:<repo-relative-path>`)
    /// written from resolved contract edges. Like `route_nodes`, they are not
    /// symbols in the index.
    contract_nodes: usize,
    /// The part of `duplicate_node_ids_dropped` that was route ids, for the same
    /// comparison: only a dropped symbol is a symbol the index holds and the
    /// artifact does not.
    duplicate_route_ids_dropped: usize,
    duplicate_edges_dropped: usize,
    /// Edges with at least one endpoint that names no node.
    ///
    /// Counting edges rather than identities is deliberate and is the contract
    /// the Go consumer decodes (`repomap.go` → `OrphanEndpoints`, "counts edges
    /// the producer wrote whose endpoints are not nodes"). The key's *name*
    /// reads as a count of endpoints, and the two differ by more than 2x on
    /// this repository, so `distinct_edge_endpoints_without_node` carries that
    /// second number rather than leaving the name to be misread.
    edge_endpoints_without_node: usize,
    /// Distinct endpoint identities that name no node.
    distinct_edge_endpoints_without_node: usize,
    files_without_readable_source: usize,
    dead_code_exempt_omitted: usize,
    dead_code_without_node: usize,
    dead_code_duplicates_dropped: usize,
    /// Files whose symbols were recovered by line pattern because no grammar is
    /// linked for their language.
    ///
    /// Surfaced because those symbols are a weaker claim than parsed ones —
    /// names and spans only, no calls, no nesting — and a consumer that treats
    /// the graph uniformly would over-trust them. It is also the number that
    /// says how much of the tree the engine can only see coarsely.
    regex_fallback_files: usize,
    /// Files a grammar was wanted for and did not get to read.
    ///
    /// The counter the audit found missing entirely: `regex_fallback_files`
    /// covered one half of extraction loss and nothing counted the other, so a
    /// generation that lost whole files' call edges rendered a graph
    /// indistinguishable from one that read everything.
    ///
    /// Asked of `Extraction::is_parse_failure`, so a Markdown or JSON file —
    /// which reports `ParseOutcome::Failed` for want of a grammar that will
    /// never exist — is not counted here. 294 of this repository's 1,310 files
    /// are that shape.
    parse_failed_files: usize,
    /// Files the unwired filter dropped because their imports were never read.
    unwired_excluded_coverage_loss: usize,
    /// Files excluded because their language has no import extractor. See
    /// `UnwiredScan::excluded_import_blind`.
    unwired_excluded_import_blind: usize,
    unwired_excluded_import_blind_files: Vec<String>,
    /// Files that were never in the liveness population. See
    /// `UnwiredScan::excluded_not_code`.
    unwired_excluded_not_code: usize,
    unwired_excluded_not_code_reasons: BTreeMap<String, usize>,
    /// Files that are code, reached by something no import edge records.
    unwired_excluded_exempt: usize,
    /// The subset of the above excluded because the language's unit of use is
    /// the directory.
    unwired_excluded_directory_unit: usize,
}

/// Render `code_graph.json` from a committed generation.
///
/// Fails rather than emitting an empty-but-well-formed graph when there is no
/// generation behind it: a consumer reading `nodes: []` cannot tell an empty
/// repository from a store that was never built, and every liveness conclusion
/// drawn from the second is wrong.
/// Build the code-graph model once.
///
/// Both encodings — the verbose JSON eleven Python consumers read, and the
/// interned form `encode_compact` produces — are rendered from *this* value.
/// A second traversal would be a second place for a field to be dropped, and
/// the two artifacts would then disagree with nothing to notice it.
/// The graph model both artifacts and the HTML view are projections of.
///
/// `pub` so `viz` can render from the same value the writer serializes rather
/// than reading `code_graph.json` back off disk. The picture and the artifact
/// must not be able to describe different generations, and the cheapest way to
/// guarantee that is for there to be only one of them.
/// The two arrays every reader of the graph consumes, and the bookkeeping the
/// artifact hangs its panels on. One owner for the node and edge rows: the
/// artifact ([`build_code_graph_value`]) and the query surfaces
/// ([`build_graph_core_value`]) both take theirs from [`graph_core`], so a row
/// cannot differ between what `export` writes and what `cypher` answers from.
struct GraphCore<'a> {
    nodes: Vec<GraphNodeRow<'a>>,
    edges: Vec<GraphEdgeRow<'a>>,
    /// id -> (line, kind label), so `dead_code` can carry the line and kind its
    /// schema declares instead of a zero that means nothing.
    node_index: BTreeMap<String, (u32, &'static str)>,
    provenance: GraphProvenance,
}

/// One row of `nodes`.
///
/// A struct borrowing from the extraction rather than a [`Value`]: an object's
/// map alone is a kilobyte, and this repository's graph is 70,000 nodes and
/// 290,000 edges. The rows are written straight to the output text; a caller
/// that wants a `Value` gets one from [`rows_as_values`].
///
/// Fields are declared in alphabetical order, here and in the other rows,
/// because that is the order a `Value` serializes in and the artifact's bytes
/// are pinned. `typed_rows_serialize_as_their_values_do` holds them to it.
#[derive(Serialize)]
struct GraphNodeRow<'a> {
    area: Rc<str>,
    community: &'a str,
    end_line: u32,
    exported: bool,
    extras: NodeExtras<'a>,
    id: Cow<'a, str>,
    kind: &'static str,
    language: &'a str,
    line: u32,
    name: Cow<'a, str>,
    path: &'a str,
}

/// `GraphNodeRow::extras`: a key is present only on the kind of node that has
/// the fact, and absent, never null, everywhere else.
#[derive(Default, Serialize)]
struct NodeExtras<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    contract: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    contract_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    framework: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_resolution: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    liveness: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    liveness_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    middleware: Option<Vec<MiddlewareRow<'a>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    qualname: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    synthetic: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verb: Option<&'a str>,
}

#[derive(Serialize)]
struct MiddlewareRow<'a> {
    expression: &'a str,
    name: &'a str,
    qualifier: Option<&'a str>,
    scope: &'static str,
}

/// One row of `edges`.
#[derive(Serialize)]
struct GraphEdgeRow<'a> {
    confidence: &'static str,
    extras: EmptyObject,
    kind: &'static str,
    /// Not derivable: `generation_edges` persists no reason text. Python's own
    /// `compact` export tier blanks this field for the same reason, so "" is a
    /// value consumers already handle.
    reason: &'static str,
    /// What the confidence rests on: the resolver's evidence tier
    /// (`ResolutionKind::label`).
    resolution: &'static str,
    /// Whether that tier was resolved in this process, read back from the
    /// store's column, or reconstructed from a generation that predates it. ""
    /// only on an edge built by hand with no evidence at all.
    resolution_source: &'static str,
    source: &'a str,
    target: &'a str,
}

/// `{}`.
#[derive(Serialize)]
struct EmptyObject {}

fn rows_as_values<T: Serialize>(rows: Vec<T>) -> Vec<Value> {
    rows.into_iter()
        .map(|row| serde_json::to_value(row).expect("a graph row has string keys and no floats"))
        .collect()
}

/// The code graph before it is text: the two large arrays as typed rows, and
/// every other top-level field as the value it is.
struct CodeGraphDocument<'a> {
    nodes: Vec<GraphNodeRow<'a>>,
    edges: Vec<GraphEdgeRow<'a>>,
    fields: Map<String, Value>,
}

impl CodeGraphDocument<'_> {
    fn into_value(self) -> Value {
        let mut object = self.fields;
        object.insert("nodes".to_string(), rows_as_values(self.nodes).into());
        object.insert("edges".to_string(), rows_as_values(self.edges).into());
        Value::Object(object)
    }
}

/// As [`CodeGraphDocument::into_value`] would serialize, without building it.
impl Serialize for CodeGraphDocument<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut keys: Vec<&str> = self.fields.keys().map(String::as_str).collect();
        keys.extend(["nodes", "edges"]);
        keys.sort_unstable();
        let mut map = serializer.serialize_map(Some(keys.len()))?;
        for key in keys {
            match key {
                "nodes" => map.serialize_entry(key, &self.nodes)?,
                "edges" => map.serialize_entry(key, &self.edges)?,
                _ => map.serialize_entry(key, &self.fields[key])?,
            }
        }
        map.end()
    }
}

/// `nodes` and `edges` as the artifact emits them, and nothing else.
///
/// What `cypher`, `routes`, `shape-check` and `api-impact` answer from. They
/// read the two arrays; the rest of the artifact — the churn panel's `git log`,
/// the intel panels, the dead-code list, the subsystem summary — was built and
/// discarded on every call: 643 ms for a `cypher` on this repository's store
/// against 8 ms for a `search`, 122 ms of it the git log. The rows are the
/// artifact's rows by construction (one [`graph_core`]), and
/// `tests/the_core_graph_is_the_artifacts_nodes_and_edges.rs` pins it.
pub fn build_graph_core_value(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    edges: &[ResolvedEdge],
    repo_root: Option<&str>,
) -> Value {
    let core = graph_core(extractions, analysis, edges, repo_root);
    json!({
        "schema_version": CODE_GRAPH_SCHEMA_VERSION,
        "nodes": rows_as_values(core.nodes),
        "edges": rows_as_values(core.edges),
    })
}

fn graph_core<'a>(
    extractions: &'a [Extraction],
    analysis: &'a AnalysisSummary,
    edges: &'a [ResolvedEdge],
    repo_root: Option<&str>,
) -> GraphCore<'a> {
    let mut provenance = GraphProvenance::default();
    // One owner for "which files contributed no call edges", shared with
    // `analyze_liveness`, which caps dead-code confidence from the same two
    // numbers. Counted here rather than inline in the render loop below because
    // a second `matches!` chain over `parse_outcome` is precisely where the
    // `Failed`-vs-`NotApplicable` distinction gets dropped in one of the copies.
    let coverage = devmap_analyze::extraction_coverage(extractions);
    provenance.regex_fallback_files = coverage.pattern_recovered_files;
    provenance.parse_failed_files = coverage.parse_failed_files;
    let communities = community_by_file(analysis);

    let mut ordered: Vec<&Extraction> = extractions.iter().collect();
    ordered.sort_by(|left, right| left.file_path.cmp(&right.file_path));

    let mut nodes: Vec<GraphNodeRow<'a>> = Vec::new();
    let mut node_index: BTreeMap<String, (u32, &'static str)> = BTreeMap::new();

    for ext in &ordered {
        // One pass over the file's bytes for every span in it; the string form
        // of the conversion scans from the top of the file per call.
        let lines = devmap_extract::safe_fs::read_repo_source(
            repo_root.map(Path::new),
            &ext.file_path,
            devmap_extract::MAX_SOURCE_BYTES,
        )
        .ok()
        .filter(|text| devmap_extract::source_identity(text) == ext.content_hash)
        .map(|text| LineIndex::new(&text));
        if lines.is_none() {
            provenance.files_without_readable_source += 1;
        }
        let area: Rc<str> = file_area(&ext.file_path).into();
        let community = communities
            .get(ext.file_path.as_str())
            .copied()
            .unwrap_or_default();
        // Published on the file node so the picture can say what the lists
        // already say. Every isolated config file becomes its own singleton
        // community and is drawn as an unexplained lone dot; a reader who has
        // been told the graph shows dead and unwired code reads a dot with no
        // edges as one of those. It is neither, and the node now carries the
        // reason.
        let liveness = ext.file_liveness();

        let mut symbols: Vec<&ExtractedSymbol> = ext.symbols.iter().collect();
        symbols.sort_by(|left, right| {
            left.qualified_name
                .cmp(&right.qualified_name)
                .then_with(|| left.span.start_byte.cmp(&right.span.start_byte))
                .then_with(|| left.span.end_byte.cmp(&right.span.end_byte))
        });

        for symbol in symbols {
            if node_index.contains_key(&symbol.qualified_name) {
                // SC14: nested and anonymous-scope definitions still collide on
                // identity. Two nodes sharing an id is worse than one — Python's
                // `node_by_id()` silently keeps the last, so every edge naming
                // that id would point at whichever copy won a dict insert.
                provenance.duplicate_node_ids_dropped += 1;
                continue;
            }

            let mut extras = NodeExtras::default();
            // A file node has no declaration line; Python emits 0/0 for one and
            // that is a fact about files, not an unknown.
            let (line, end_line) = if symbol.kind == SymbolKind::File {
                (0, 0)
            } else {
                match &lines {
                    Some(lines) => byte_span_to_line_range_in(lines, &symbol.span),
                    None => {
                        // The span is bytes; without the file there is no line.
                        // Say so rather than reporting the top of the file.
                        extras.line_resolution = Some(LINE_UNAVAILABLE);
                        (0, 0)
                    }
                }
            };

            if symbol.kind != SymbolKind::File {
                extras.qualname = Some(relative_qualname(symbol, &ext.file_path));
            } else {
                // In `extras` rather than as a top-level node key: `GraphNode`
                // in `schema.py` is a pydantic model and `extras` is its
                // free-form map, so this is additive for every consumer that
                // predates it. A symbol node carries no liveness — the
                // question is about files.
                extras.liveness = Some(liveness.label());
                extras.liveness_reason = match &liveness {
                    devmap_extract::model::FileLiveness::NotCode { reason } => {
                        Some((*reason).to_string())
                    }
                    devmap_extract::model::FileLiveness::Exempt { kind, reason } => {
                        Some(format!("{kind:?}: {reason}"))
                    }
                    devmap_extract::model::FileLiveness::Candidate => None,
                };
            }

            let kind = node_kind_label(symbol.kind);
            node_index.insert(symbol.qualified_name.clone(), (line, kind));
            nodes.push(GraphNodeRow {
                id: Cow::Borrowed(&symbol.qualified_name),
                kind,
                path: &ext.file_path,
                name: Cow::Borrowed(&symbol.name),
                line,
                end_line,
                area: Rc::clone(&area),
                language: &ext.language,
                exported: symbol.is_exported,
                community,
                extras,
            });
        }

        // Route nodes.
        //
        // The one node kind that is not a declaration: the extractor records a
        // route from a framework decorator or registration, and the resolver
        // names it as the source of the `HandlesRoute` edge. Without the node,
        // that edge names nothing — so `route_map`, `shape_check` and
        // `api_impact` read an empty graph out of a generation that has the
        // routes in it, and the handler endpoint dangles beside it.
        //
        // `ExtractedRoute::node_id` owns the id shape for both sides.
        for route in &ext.routes {
            let id = route.node_id(&ext.file_path);
            if node_index.contains_key(&id) {
                // The same method and path declared twice in one file. Two
                // nodes sharing an id is worse than one, exactly as above.
                provenance.duplicate_node_ids_dropped += 1;
                provenance.duplicate_route_ids_dropped += 1;
                continue;
            }

            let mut extras = NodeExtras::default();
            let (line, end_line) = match &lines {
                Some(lines) => byte_span_to_line_range_in(lines, &route.span),
                None => {
                    extras.line_resolution = Some(LINE_UNAVAILABLE);
                    (0, 0)
                }
            };
            // The three fields a route consumer reads. `verb` is whatever the
            // extractor recorded: `ANY` when the source declares no single
            // method — a Flask `@app.route` with no `methods=` — which
            // consumers already read as "matches any verb" rather than as a
            // missing value.
            extras.route = Some(&route.path_pattern);
            extras.verb = Some(&route.http_method);
            extras.framework = Some(&route.framework);
            // The middleware as declared, including entries that name no
            // symbol and so have no `registers` edge — an inline arrow
            // function is still middleware the route runs. The key is absent
            // when no producer ran for this route, which is the one signal a
            // consumer has that "unknown" is not "none".
            extras.middleware = route.middleware.as_ref().map(|middleware| {
                middleware
                    .iter()
                    .map(|entry| MiddlewareRow {
                        name: &entry.name,
                        qualifier: entry.qualifier.as_deref(),
                        expression: &entry.expression,
                        scope: entry.scope.label(),
                    })
                    .collect()
            });

            let kind = node_kind_label(SymbolKind::Route);
            node_index.insert(id.clone(), (line, kind));
            provenance.route_nodes += 1;
            nodes.push(GraphNodeRow {
                id: Cow::Owned(id),
                kind,
                path: &ext.file_path,
                name: Cow::Owned(format!("{} {}", route.http_method, route.path_pattern)),
                line,
                end_line,
                area: Rc::clone(&area),
                language: &ext.language,
                // An HTTP route is reached from outside the program by
                // definition; there is no module boundary for it to be
                // private to.
                exported: true,
                community,
                extras,
            });
        }
    }

    // Synthetic structural contract boundary nodes (`contract:<repo-relative-path>`).
    let mut contract_ids: BTreeSet<&str> = BTreeSet::new();
    for edge in edges {
        if edge
            .source_file
            .starts_with(devmap_resolve::resolver::CONTRACT_NODE_PREFIX)
        {
            contract_ids.insert(edge.source_file.as_str());
        }
        if edge
            .target_file
            .starts_with(devmap_resolve::resolver::CONTRACT_NODE_PREFIX)
        {
            contract_ids.insert(edge.target_file.as_str());
        }
    }
    if !contract_ids.is_empty() {
        for contract_id in contract_ids {
            if node_index.contains_key(contract_id) {
                continue;
            }
            let rel_path = contract_id
                .strip_prefix(devmap_resolve::resolver::CONTRACT_NODE_PREFIX)
                .unwrap_or(contract_id);
            let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
            let area = file_area(rel_path);
            let community = communities.get(contract_id).copied().unwrap_or_default();
            let language = contract_language(rel_path);
            let kind = node_kind_label(SymbolKind::Interface);
            let extras = NodeExtras {
                contract: Some(true),
                synthetic: Some(true),
                contract_path: Some(rel_path),
                ..NodeExtras::default()
            };
            node_index.insert(contract_id.to_string(), (0, kind));
            provenance.contract_nodes += 1;
            nodes.push(GraphNodeRow {
                id: Cow::Borrowed(contract_id),
                kind,
                path: rel_path,
                name: Cow::Borrowed(name),
                line: 0,
                end_line: 0,
                area: area.into(),
                language,
                exported: true,
                community,
                extras,
            });
        }
        // Keep `nodes` in sorted `id` order (pinned by artifact ordering tests).
        nodes.sort_by(|left, right| left.id.cmp(&right.id));
    }

    // (source, target, kind, confidence, resolution, resolution_source) —
    // sorted so the artifact is stable and deduplicated so a fan-out cannot
    // report the same edge twice. The edge's identity is the first four; the
    // evidence pair rides along, and when two edges share an identity but not
    // an evidence tier (an ambiguous fan-out beside a scoped hit, say) the
    // sort makes the survivor the smallest label rather than whichever came
    // first out of the store — deterministic (R4), and stated here.
    let mut edge_keys: Vec<(
        &str,
        &str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    )> = edges
        .iter()
        .map(|edge| {
            let (resolution, resolution_source) = edge
                .evidence
                .map(|evidence| (evidence.kind.label(), evidence.source.label()))
                .unwrap_or(("", ""));
            (
                edge.source_symbol.as_str(),
                edge.target_symbol.as_str(),
                edge_kind_label(edge.edge_kind),
                confidence_label(edge.confidence.0),
                resolution,
                resolution_source,
            )
        })
        .collect();
    edge_keys.sort_unstable();
    let before_dedup = edge_keys.len();
    edge_keys.dedup_by(|left, right| {
        (left.0, left.1, left.2, left.3) == (right.0, right.1, right.2, right.3)
    });
    provenance.duplicate_edges_dropped = before_dedup - edge_keys.len();

    let mut edge_rows: Vec<GraphEdgeRow<'a>> = Vec::with_capacity(edge_keys.len());
    // Sorted, so the count is a function of the identities and not of edge
    // order, and so a future emitter can list them without a second pass.
    let mut missing_endpoints: BTreeSet<&str> = BTreeSet::new();
    for (source, target, kind, confidence, resolution, resolution_source) in edge_keys {
        let source_missing = !node_index.contains_key(source);
        let target_missing = !node_index.contains_key(target);
        if source_missing || target_missing {
            provenance.edge_endpoints_without_node += 1;
        }
        if source_missing {
            missing_endpoints.insert(source);
        }
        if target_missing {
            missing_endpoints.insert(target);
        }
        edge_rows.push(GraphEdgeRow {
            source,
            target,
            kind,
            confidence,
            reason: "",
            resolution,
            resolution_source,
            extras: EmptyObject {},
        });
    }

    provenance.distinct_edge_endpoints_without_node = missing_endpoints.len();

    GraphCore {
        nodes,
        edges: edge_rows,
        node_index,
        provenance,
    }
}

/// The intel panels `code_graph.json` carries — god nodes, import cycles and
/// churn x coupling hotspots, at the artifact's caps — for one generation.
///
/// The one place the artifact's panels are computed, so the store-direct viz
/// (`viz::build_payload_from_store`) renders the panels the artifact would
/// hold rather than none: the two views of one generation must not disagree
/// about whether the repository has a cycle.
pub(crate) fn artifact_graph_intel(
    edges: &[ResolvedEdge],
    repo_root: Option<&str>,
    known_files: &BTreeSet<&str>,
    symbol_sizes: &[devmap_analyze::SymbolSizeRecord],
) -> devmap_analyze::GraphIntel {
    let churn = match repo_root {
        Some(root) => crate::inventory::churn(Path::new(root)),
        None => devmap_analyze::FileChurn::unavailable(
            "no repository root was recorded for this generation, so no history \
             was read",
        ),
    };
    devmap_analyze::graph_intel_with_sizes(edges, &churn, known_files, symbol_sizes)
}

pub fn build_code_graph_value(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    edges: &[ResolvedEdge],
    freshness: &FreshnessInfo,
    repo_root: Option<&str>,
) -> anyhow::Result<Value> {
    Ok(code_graph_document(extractions, analysis, edges, freshness, repo_root, None)?.into_value())
}

fn code_graph_document<'a>(
    extractions: &'a [Extraction],
    analysis: &'a AnalysisSummary,
    edges: &'a [ResolvedEdge],
    freshness: &FreshnessInfo,
    repo_root: Option<&str>,
    inventory_capped_from: Option<usize>,
) -> anyhow::Result<CodeGraphDocument<'a>> {
    if freshness.generation_id == 0 {
        anyhow::bail!("code graph unavailable: no committed generation (build a generation first)");
    }

    let GraphCore {
        nodes,
        edges: edge_rows,
        node_index,
        mut provenance,
    } = graph_core(extractions, analysis, edges, repo_root);

    let mut dead_rows: Vec<&_> = analysis
        .dead_symbols
        .iter()
        .filter(|report| {
            if report.is_exempt {
                provenance.dead_code_exempt_omitted += 1;
                false
            } else {
                true
            }
        })
        .collect();
    dead_rows.sort_by(|left, right| {
        left.file_path
            .cmp(&right.file_path)
            .then_with(|| left.symbol_name.cmp(&right.symbol_name))
    });

    let mut dead_code: Vec<Value> = Vec::new();
    let mut dead_seen: BTreeSet<String> = BTreeSet::new();
    let mut legacy_dead: Vec<String> = Vec::new();
    for report in dead_rows {
        let id = format!("{}::{}", report.file_path, report.symbol_name);
        if !dead_seen.insert(id.clone()) {
            provenance.dead_code_duplicates_dropped += 1;
            continue;
        }
        let mut reason = report
            .exemption_reason
            .clone()
            .unwrap_or_else(|| "no inbound call edges and not exported".to_string());
        let (line, kind) = match node_index.get(&id) {
            Some((line, kind)) => (*line, *kind),
            None => {
                provenance.dead_code_without_node += 1;
                // The schema's defaults for these are 0 and "". Left bare they
                // are indistinguishable from a symbol genuinely at line 0, so
                // the reason carries the fact that they were never derived.
                reason.push_str(" [line and kind unavailable: no matching graph node]");
                (0, "")
            }
        };
        legacy_dead.push(id.clone());
        dead_code.push(json!({
            "id": id,
            "path": report.file_path,
            "line": line,
            "kind": kind,
            "confidence": confidence_label(report.confidence),
            "reason": reason,
        }));
    }

    let unwired = devmap_analyze::unwired_candidates(extractions, edges);
    let unwired_detailed = unwired.resolved_candidates();
    provenance.unwired_excluded_coverage_loss = unwired.excluded_coverage_loss;
    provenance.unwired_excluded_import_blind = unwired.excluded_import_blind;
    provenance.unwired_excluded_import_blind_files = unwired.excluded_import_blind_paths;
    provenance.unwired_excluded_not_code = unwired.excluded_not_code;
    provenance.unwired_excluded_not_code_reasons = unwired.excluded_not_code_reasons;
    provenance.unwired_excluded_exempt = unwired.excluded_exempt;
    provenance.unwired_excluded_directory_unit = unwired.excluded_directory_unit;

    let analysis_status = match &analysis.status {
        AnalysisStatus::Ok => "ok".to_string(),
        AnalysisStatus::Partial { reason } => format!("partial: {reason}"),
        AnalysisStatus::Timeout { reason } => format!("timeout: {reason}"),
    };

    // Reachability is answerable exactly when the component pass ran over a
    // corpus whose calls were fully extracted. Both halves matter: an oversized
    // graph means no answer at all, and a coverage hole means a missing edge
    // into a component could invalidate every cluster in the result.
    let unreachable_unreliable = analysis.dead_clusters.refused_oversized_graph
        || !matches!(analysis.status, AnalysisStatus::Ok);

    // The `unavailable` map is built rather than written as a literal because
    // two of its entries are now conditional. A digest the caller supplied is a
    // computed answer; leaving its "not fingerprinted" note in place would have
    // the artifact assert both at once, which is worse than either alone — a
    // consumer reading the marker would skip a check the value could have
    // satisfied. The unconditional entries stay unconditional: nothing about a
    // caller-supplied digest makes reachability or edge reasons computable.
    let mut unavailable = serde_json::Map::new();
    // Conditional since W1.1. Reachability *is* computed now — by the
    // strongly-connected-component pass, not by the entry-root BFS this note
    // used to describe — so the marker is written only when that pass could not
    // answer. Leaving it unconditional beside a populated list would have the
    // artifact assert both at once, which the comment above already calls worse
    // than either alone.
    if unreachable_unreliable {
        unavailable.insert(
            "unreachable_files".to_string(),
            json!(
                "the component pass could not answer reachability for this \
                 generation: it refused an oversized graph, or call coverage \
                 had a hole and one missing edge into a component invalidates \
                 the whole finding"
            ),
        );
    }
    unavailable.insert(
        "edge_reason".to_string(),
        json!(
            "generation_edges persists no reason string, so every edge \
             reports the empty reason Python's compact tier also uses"
        ),
    );
    unavailable.insert(
        "edge_extras".to_string(),
        json!("no per-edge extras are persisted"),
    );
    unavailable.insert(
        "node_extras_bases_implements_decorators".to_string(),
        json!(
            "the extractor records no base/interface/decorator lists on a \
             symbol; the keys are omitted rather than emitted empty"
        ),
    );
    if freshness.stamped.indexed_hash.is_none() {
        unavailable.insert(
            "indexed_hash".to_string(),
            json!(
                "the Rust kernel computes no SHA-1 file-list digest; \
                 consumers treat the empty string as 'not fingerprinted' and \
                 skip the check rather than concluding freshness"
            ),
        );
    }
    if freshness.stamped.content_fingerprint.is_none() {
        unavailable.insert(
            "content_fingerprint".to_string(),
            json!(
                "the Rust kernel computes no SHA-1 size+mtime digest; see \
                 indexed_hash"
            ),
        );
    }

    // Graph intelligence: the hubs the repository leans on, its import cycles,
    // and its churn x coupling hotspots. See `devmap_analyze::graph_intel` for
    // why this moved into the kernel — `enrich_graph_intel` lost both its
    // callers in `d232dea`, and `viz.py:520-522` has been rendering `(none)`
    // into the Intel tab of every graph written since, regardless of what the
    // repository holds.
    //
    // The churn half is a `git log` and is therefore the one part of this
    // artifact that costs a subprocess. It is paid here rather than skipped
    // because this is the only place that writes the panel, and it is paid at
    // most once per artifact regeneration: `write_consumer_artifacts` returns
    // on its stamp before reaching this function when nothing changed, so an
    // unchanged `dev map` does not run git at all.
    //
    // The paths this generation actually indexed. Churn names every path git
    // touched in the window, including files deleted since and files no
    // extractor can read; a hotspot naming one of those is a row no other list
    // in this artifact mentions.
    let known_files: std::collections::BTreeSet<&str> = extractions
        .iter()
        .map(|ext| ext.file_path.as_str())
        .collect();
    let symbol_sizes = devmap_analyze::symbol_sizes_from_extractions(extractions);
    let intel = artifact_graph_intel(edges, repo_root, &known_files, &symbol_sizes);

    let mut fields = json!({
        "schema_version": CODE_GRAPH_SCHEMA_VERSION,
        "dead_code": dead_code,
        // One finding per abandoned cycle, beside the per-symbol list rather
        // than inside it: a 40-symbol dead subsystem is one thing a reader acts
        // on, and forty entries would push real single-symbol findings past the
        // cap. Top level, with the other finding lists.
        //
        // `null`, not `[]`, when the pass refused. The scan comes back with an
        // empty `clusters` beside `refused_oversized_graph`, so writing the
        // field straight through puts "the graph was too large to walk" into
        // the artifact as "there are no abandoned subsystems" — and `CodeGraph`
        // loads it as a computed empty finding with nothing to say otherwise.
        // The same distinction `dead` makes on the query path.
        "dead_clusters": analysis.dead_clusters.reported_clusters(),
        "dead_clusters_truncated": analysis.dead_clusters.truncated_clusters,
        // Why the list above is absent, when it is absent because the pass ran
        // and refused. A reader told only "not recorded" would rebuild, and the
        // rebuild walks the same graph and refuses again.
        "dead_clusters_incomplete": analysis.dead_clusters.incomplete_reason(),
        "entry_roots": entry_root_paths(extractions),
        "unwired_candidates": unwired.paths,
        "unwired_candidates_detailed": unwired_detailed,
        // Computed by the component pass — files whose every declared symbol
        // sits in a cycle nothing outside reaches. Not the entry-root BFS the
        // `unreliable` flag was warning about.
        "unreachable_files": analysis.dead_clusters.unreachable_files.clone(),
        "unreachable_files_detailed": analysis.dead_clusters.resolved_unreachable_files(),
        "generated_head": freshness.generated_head(),
        // Empty unless the caller computed one. See `StampedFreshness`; the
        // paired `meta.devmap_rust.unavailable` entries below are removed for
        // exactly the fields that carry a real value, so "not fingerprinted"
        // and "fingerprinted" are never both claimed at once.
        "indexed_hash": freshness.stamped.indexed_hash.clone().unwrap_or_default(),
        "content_fingerprint": freshness
            .stamped
            .content_fingerprint
            .clone()
            .unwrap_or_default(),
        "meta": {
            // Ownership marker. Python never writes this key, so its absence is
            // what identifies a foreign graph to the clobber guard.
            "map_engine": CONSUMER_MAP_ENGINE,
            // No longer unconditional; see `unreachable_unreliable` above. It
            // now means the answer cannot be trusted, rather than that no
            // answer was attempted — which is what let four Python consumers
            // suppress the key permanently and leave it a third state.
            "liveness_unreachable_unreliable": unreachable_unreliable,
            "legacy_dead_symbol_candidates": legacy_dead,
            // The two keys `viz.py:520-522` reads for the Intel tab's God
            // Nodes and Cycles panels. At the top of `meta`, where the Python
            // producer put them, so the reader needs no change.
            //
            // The third panel, `hotspots`, is not filled: it is churn x
            // coupling and the churn half is `git log --since=90.days`, which
            // this producer does not read. `viz.py` already renders that panel
            // as "(no churn data - needs git history)", and
            // `hotspots_computed: false` below says the same in the artifact.
            "god_nodes": intel.god_nodes,
            "circular_imports": intel.circular_imports,
            "subsystem_cycles": intel.subsystem_cycles,
            // The third panel. `viz.py:521` has read this key since before the
            // cutover and found it absent on every graph the Rust kernel has
            // written, so the Hotspots tab said "(no churn data)" on a
            // repository with three months of history.
            "hotspots": intel.hotspots,
            "devmap_rust": {
                "engine": CONSUMER_MAP_ENGINE,
                "generation_id": freshness.generation_id,
                "analysis_status": analysis_status,
                "dead_code_scope": "non_exempt_only",
                "dead_code_exempt_omitted": provenance.dead_code_exempt_omitted,
                "dead_code_without_node": provenance.dead_code_without_node,
                "dead_code_duplicates_dropped": provenance.dead_code_duplicates_dropped,
                "duplicate_node_ids_dropped": provenance.duplicate_node_ids_dropped,
                // Route nodes are not symbols in the index: a consumer checking
                // that this artifact and the index describe the same tree
                // (repomap.DisagreementsWith) compares symbols with symbols.
                "route_nodes": provenance.route_nodes,
                "contract_nodes": provenance.contract_nodes,
                "duplicate_route_ids_dropped": provenance.duplicate_route_ids_dropped,
                "duplicate_edges_dropped": provenance.duplicate_edges_dropped,
                "edge_endpoints_without_node": provenance.edge_endpoints_without_node,
                "distinct_edge_endpoints_without_node":
                    provenance.distinct_edge_endpoints_without_node,
                "files_without_readable_source": provenance.files_without_readable_source,
                "regex_fallback_files": provenance.regex_fallback_files,
                // The coverage half of `analysis_status`. Both numbers travel
                // with the artifact so a reader can size the hole rather than
                // only learning that one exists, and `unwired_candidates` says
                // how much of *it* the same hole removed.
                "parse_failed_files": provenance.parse_failed_files,
                "unwired_excluded_coverage_loss": provenance.unwired_excluded_coverage_loss,
                // Reported beside it rather than summed into it: a re-index can
                // fix the first number and can never fix this one.
                "unwired_excluded_import_blind": provenance.unwired_excluded_import_blind,
                // Files that were never in the population, and files that are
                // code something outside the import graph reaches. Both were
                // excluded before and neither was counted, so an empty
                // `unwired_candidates` list could not be told from a filter
                // that had swallowed the repository.
                //
                // The reason histogram is what makes the first number
                // actionable: "412 data files" is a repository that is mostly
                // documentation, and "412 lockfiles" is a bug.
                "unwired_excluded_not_code": provenance.unwired_excluded_not_code,
                "unwired_excluded_not_code_reasons": provenance
                    .unwired_excluded_not_code_reasons
                    .iter()
                    .map(|(reason, count)| (reason.to_string(), json!(count)))
                    .collect::<Map<String, Value>>(),
                "unwired_excluded_exempt": provenance.unwired_excluded_exempt,
                // A sub-count of the line above, not a peer of it.
                "unwired_excluded_directory_unit": provenance.unwired_excluded_directory_unit,
                "unwired_excluded_import_blind_files": provenance
                    .unwired_excluded_import_blind_files
                    .iter()
                    .take(UNWIRED_CANDIDATE_CAP)
                    .cloned()
                    .collect::<Vec<_>>(),
                // Provenance for the intel panels above. `god_nodes: []` from
                // a pass that ran and `god_nodes: []` from a pass that never
                // happened were the same bytes for the whole life of the
                // post-cutover graph; these are what tell them apart.
                "god_nodes_computed": true,
                "god_nodes_shown": intel.god_nodes.len(),
                // Ranked candidates before the cap, so a reader never mistakes
                // the fifteen shown for the population they came from.
                "god_nodes_total": intel.god_nodes_total,
                "god_nodes_truncated": intel.god_nodes_truncated(),
                "circular_imports_computed": true,
                "circular_imports_shown": intel.circular_imports.len(),
                "circular_imports_total": intel.circular_imports_total,
                "circular_imports_truncated": intel.circular_imports_truncated(),
                "subsystem_cycles_computed": true,
                "subsystem_cycles_shown": intel.subsystem_cycles.len(),
                "subsystem_cycles_total": intel.subsystem_cycles_total,
                "subsystem_cycles_truncated": intel.subsystem_cycles_truncated(),
                // Churn is repository history, read by one bounded `git log`
                // in `inventory::churn`. `false` here means that read did not
                // happen — no repository root, no git, no commits in the
                // window — and the reason below says which.
                "hotspots_computed": intel.hotspots_computed,
                "hotspots_unavailable_reason": intel.hotspots_unavailable_reason,
                "hotspots_shown": intel.hotspots.len(),
                // Scored candidates before the cap, so fifteen rows are never
                // mistaken for the population they came from.
                "hotspots_total": intel.hotspots_total,
                "hotspots_truncated": intel.hotspots_truncated(),
                // Whether a churn bound cut the history short. `true` makes
                // every `churn` count a lower bound rather than the window's.
                "hotspots_churn_truncated": intel.hotspots_churn_truncated,
                "unavailable": unavailable,
            },
        },
    });

    // Compact, not pretty — unlike `repo_map.json`, which stays indented.
    //
    // The two artifacts have different readers. `repo_map.json` is small
    // (0.4 MB here) and `CLAUDE.md` tells agents to open it, so its indentation
    // buys something. This graph is 27 MB on DevCouncil and 105 MB on a
    // 4,300-file repository; nobody reads that by hand, and every one of its
    // twelve consumers under `src/devcouncil/` reaches it through `json.load`,
    // which cannot tell the two apart.
    //
    // Indentation was therefore 23.3% of the file (27.30 MB → 20.94 MB
    // measured) spent on whitespace no reader sees, paid again on every write,
    // every read, and every byte of disk churn the watcher causes.
    if let (Some(capped_from), Some(rust_meta)) = (
        inventory_capped_from,
        fields
            .pointer_mut("/meta/devmap_rust")
            .and_then(Value::as_object_mut),
    ) {
        rust_meta.insert("inventory_capped_from".to_string(), json!(capped_from));
    }
    let Value::Object(fields) = fields else {
        unreachable!("an object literal")
    };
    Ok(CodeGraphDocument {
        nodes,
        edges: edge_rows,
        fields,
    })
}

/// Verbose encoding: the artifact eleven Python consumers under
/// `src/devcouncil/` read with `json.load`.
pub fn generate_code_graph_json(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    edges: &[ResolvedEdge],
    freshness: &FreshnessInfo,
    repo_root: Option<&str>,
) -> anyhow::Result<String> {
    let payload = build_code_graph_value(extractions, analysis, edges, freshness, repo_root)?;
    // Compact, not pretty — unlike `repo_map.json`, which stays indented.
    //
    // The two artifacts have different readers. `repo_map.json` is small
    // (0.3 MB here) and `CLAUDE.md` tells agents to open it, so its indentation
    // buys something. This graph is 20.9 MB on DevCouncil and 105 MB on a
    // 4,300-file repository; nobody reads that by hand, and every one of its
    // consumers reaches it through `json.load`, which cannot tell the two apart.
    Ok(bound_code_graph_json(
        serde_json::to_string(&payload)?,
        freshness,
        CODE_GRAPH_EXPORT_MAX_BYTES,
    ))
}

/// Both encodings from one traversal.
///
/// The verbose form stays canonical for interchange — every existing consumer
/// reads it, and `DIVERGENCES.md` records which is which. The interned form is
/// written *beside* it, never instead of it, for readers that pay for the
/// artifact by the byte.
///
/// One entry point rather than two, because two would mean two traversals of
/// the same model whenever a caller wants both, and the second traversal is
/// exactly where the two encodings would eventually disagree.
pub fn generate_code_graph_encodings(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    edges: &[ResolvedEdge],
    freshness: &FreshnessInfo,
    repo_root: Option<&str>,
    want_compact: bool,
) -> anyhow::Result<(String, Option<String>)> {
    generate_code_graph_encodings_with_inventory_cap(
        extractions,
        analysis,
        edges,
        freshness,
        repo_root,
        want_compact,
        None,
    )
}

/// Like [`generate_code_graph_encodings`], optionally stamping
/// `meta.devmap_rust.inventory_capped_from` when a capped inventory produced
/// the freshness digests.
pub fn generate_code_graph_encodings_with_inventory_cap(
    extractions: &[Extraction],
    analysis: &AnalysisSummary,
    edges: &[ResolvedEdge],
    freshness: &FreshnessInfo,
    repo_root: Option<&str>,
    want_compact: bool,
    inventory_capped_from: Option<usize>,
) -> anyhow::Result<(String, Option<String>)> {
    let document = code_graph_document(
        extractions,
        analysis,
        edges,
        freshness,
        repo_root,
        inventory_capped_from,
    )?;
    let verbose = bound_code_graph_json(
        serde_json::to_string(&document)?,
        freshness,
        CODE_GRAPH_EXPORT_MAX_BYTES,
    );
    // A stub verbose artifact means the full model was too large to ship; the
    // compact form would only hide the same refusal behind a smaller file that
    // still cannot reconstruct the graph a host needs.
    let compact = if want_compact && !code_graph_json_is_export_stub(&verbose) {
        Some(serde_json::to_string(&encode_compact(
            &document.into_value(),
        )?)?)
    } else {
        None
    };
    Ok((verbose, compact))
}

/// Replace an oversized verbose encoding with a bounded stub.
///
/// The stub keeps the schema's required top-level keys so a naive `json.load`
/// still parses, and sets `meta.graph_export_incomplete_reason` so
/// [`crate::host`] refuses it as incomplete — agents must use the store.
fn bound_code_graph_json(json: String, freshness: &FreshnessInfo, limit: u64) -> String {
    let bytes = json.len() as u64;
    if bytes <= limit {
        return json;
    }
    oversized_code_graph_stub(bytes, limit, freshness)
}

/// Whether [`bound_code_graph_json`] replaced the full model with a stub.
pub fn code_graph_json_is_export_stub(json: &str) -> bool {
    matches!(
        string_at(json, "/meta/graph_export_incomplete_reason"),
        Ok(Some(reason)) if reason.starts_with("oversized:")
    )
}

/// Explicit size-capped stub for an export that would exceed the host ceiling.
fn oversized_code_graph_stub(bytes: u64, limit: u64, freshness: &FreshnessInfo) -> String {
    let reason = format!(
        "oversized: verbose code_graph.json would be {bytes} bytes, over the \
         {limit}-byte export ceiling; use the DevMap store (`devmap` / MCP) \
         rather than this file"
    );
    serde_json::to_string(&json!({
        "content_fingerprint": null,
        "dead_clusters": [],
        "dead_clusters_incomplete": null,
        "dead_clusters_truncated": 0,
        "dead_code": [],
        "edges": [],
        "entry_roots": [],
        "generated_head": freshness.head_sha,
        "indexed_hash": null,
        "meta": {
            "map_engine": CONSUMER_MAP_ENGINE,
            "graph_export_incomplete_reason": reason,
            "graph_export_stub": true,
            "graph_export_bytes": bytes,
            "graph_export_limit_bytes": limit,
            "generation_id": freshness.generation_id,
        },
        "nodes": [],
        "schema_version": CODE_GRAPH_SCHEMA_VERSION,
        "unreachable_files": [],
        "unreachable_files_detailed": [],
        "unwired_candidates": [],
        "unwired_candidates_detailed": [],
    }))
    .expect("stub serialization cannot fail")
}

/// Identity of the interned layout. A decoder written against `v1` must refuse
/// a later version rather than read it as `v1` and answer from a layout it does
/// not understand.
pub const CODE_GRAPH_COMPACT_ENCODING: &str = "devmap-compact-v1";

/// The tables worth interning. Both are arrays of uniformly-shaped objects and
/// together they are 99.7% of the artifact (measured on DevCouncil: edges
/// 75.6%, nodes 24.1%); every other key is under 0.25% and is copied verbatim,
/// because interning it would add decoder surface for no measurable return.
const COMPACT_TABLES: &[&str] = &["nodes", "edges"];

/// How one column is stored.
///
/// `Interned` columns hold an index into the shared string table; `Raw` columns
/// hold the value itself. The choice is **derived from the data** — a column is
/// interned only when every row in it is a string — rather than declared from a
/// field list that could drift out of step with what the emitter produces.
const COLUMN_INTERNED: &str = "s";
const COLUMN_RAW: &str = "j";

/// Interned encoding of the same model.
///
/// The verbose artifact repeats every symbol identity once per edge endpoint:
/// on DevCouncil, 14,324 distinct endpoint strings are written 147,726 times,
/// and `source` + `target` alone are 52.6% of the file. This encoding writes
/// each distinct string once and refers to it by index.
///
/// **What it deliberately does not do is decide anything.** It carries no
/// field list of its own, drops no key, and applies no filter: a table whose
/// rows are not uniformly shaped is copied through verbatim and named in
/// `verbatim_tables`, so a reader is told which tables were interned rather
/// than having to infer it. `decode_compact` reverses this exactly, and the
/// round-trip is what the tests assert against a real artifact — a field the
/// encoder failed to carry cannot pass that check.
pub fn encode_compact(payload: &Value) -> anyhow::Result<Value> {
    let object = payload
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("code graph payload is not a JSON object"))?;

    // Sorted, not first-seen: the table is then a function of the *set* of
    // strings and not of the traversal that found them, so two builds of the
    // same graph are byte-identical even if the emitter's visit order changes
    // (R4). It is also diffable, which first-seen order is not.
    let mut pool: BTreeSet<&str> = BTreeSet::new();
    let mut specs: BTreeMap<&str, Vec<(String, &'static str)>> = BTreeMap::new();
    let mut verbatim: Vec<&str> = Vec::new();

    for &table in COMPACT_TABLES {
        let Some(rows) = object.get(table).and_then(Value::as_array) else {
            // Absent is not malformed: a payload without the key simply has no
            // such table, and it is neither interned nor listed as skipped.
            continue;
        };
        match column_spec(rows) {
            Some(spec) => {
                for row in rows {
                    let Some(row) = row.as_object() else { continue };
                    for (name, kind) in &spec {
                        if *kind == COLUMN_INTERNED {
                            if let Some(text) = row.get(name).and_then(Value::as_str) {
                                pool.insert(text);
                            }
                        }
                    }
                }
                specs.insert(table, spec);
            }
            None => verbatim.push(table),
        }
    }

    let strings: Vec<&str> = pool.into_iter().collect();
    let index: BTreeMap<&str, usize> = strings
        .iter()
        .enumerate()
        .map(|(position, &text)| (text, position))
        .collect();

    let mut out = Map::new();
    for (key, value) in object {
        if let Some(spec) = specs.get(key.as_str()) {
            let rows = value
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("table {key} stopped being an array"))?;
            let mut encoded: Vec<Value> = Vec::with_capacity(rows.len());
            for row in rows {
                let row = row
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("row in {key} is not an object"))?;
                let mut cells: Vec<Value> = Vec::with_capacity(spec.len());
                for (name, kind) in spec {
                    let cell = row
                        .get(name)
                        .ok_or_else(|| anyhow::anyhow!("row in {key} is missing {name}"))?;
                    if *kind == COLUMN_INTERNED {
                        let text = cell.as_str().ok_or_else(|| {
                            anyhow::anyhow!("{key}.{name} was typed as a string and is not one")
                        })?;
                        let position = index.get(text).ok_or_else(|| {
                            anyhow::anyhow!("{key}.{name} holds a string absent from the pool")
                        })?;
                        cells.push(json!(position));
                    } else {
                        cells.push(cell.clone());
                    }
                }
                encoded.push(Value::Array(cells));
            }
            out.insert(
                key.clone(),
                json!({
                    "fields": spec
                        .iter()
                        .map(|(name, kind)| json!([name, kind]))
                        .collect::<Vec<Value>>(),
                    "rows": encoded,
                }),
            );
        } else {
            out.insert(key.clone(), value.clone());
        }
    }

    out.insert("encoding".to_string(), json!(CODE_GRAPH_COMPACT_ENCODING));
    out.insert("strings".to_string(), json!(strings));
    out.insert(
        "interned_tables".to_string(),
        json!(specs.keys().copied().collect::<Vec<&str>>()),
    );
    // Named rather than left to inference: a consumer that finds `nodes` shaped
    // like the verbose artifact needs to know that is the encoder reporting it
    // could not intern the table, not the encoder having silently changed form.
    verbatim.sort_unstable();
    out.insert("verbatim_tables".to_string(), json!(verbatim));
    Ok(Value::Object(out))
}

/// Column layout for a table, or `None` when the rows are not uniformly shaped.
///
/// Uniformity is required in both directions — same key set, and a column is
/// interned only when *every* row holds a string there. A single row breaking
/// either rule sends the whole table through verbatim, which costs bytes and
/// keeps the artifact readable; guessing per row would make the layout depend
/// on data the decoder cannot see.
fn column_spec(rows: &[Value]) -> Option<Vec<(String, &'static str)>> {
    let first = rows.first()?.as_object()?;
    let names: Vec<&String> = first.keys().collect();
    let mut interned = vec![true; names.len()];
    for row in rows {
        let row = row.as_object()?;
        if row.len() != names.len() {
            return None;
        }
        for (position, name) in names.iter().enumerate() {
            let cell = row.get(name.as_str())?;
            if !cell.is_string() {
                interned[position] = false;
            }
        }
    }
    Some(
        names
            .into_iter()
            .zip(interned)
            .map(|(name, is_interned)| {
                (
                    name.clone(),
                    if is_interned {
                        COLUMN_INTERNED
                    } else {
                        COLUMN_RAW
                    },
                )
            })
            .collect(),
    )
}

/// Reverse `encode_compact`, or fail saying why.
///
/// Every failure here is a refusal rather than a partial answer: a decoder that
/// returns half a graph when an index is out of range hands its caller a
/// smaller graph with no signal that it is smaller, and every downstream
/// "no callers" answer would then be wrong in the confident direction.
pub fn decode_compact(compact: &Value) -> anyhow::Result<Value> {
    let object = compact
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("compact code graph is not a JSON object"))?;

    let encoding = object
        .get("encoding")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("compact code graph carries no `encoding`"))?;
    if encoding != CODE_GRAPH_COMPACT_ENCODING {
        anyhow::bail!(
            "compact code graph is encoded as {encoding}; this decoder reads \
             {CODE_GRAPH_COMPACT_ENCODING} only"
        );
    }

    let strings: Vec<&str> = object
        .get("strings")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("compact code graph carries no string table"))?
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("string table holds a non-string"))
        })
        .collect::<anyhow::Result<Vec<&str>>>()?;

    let interned: BTreeSet<&str> = object
        .get("interned_tables")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut out = Map::new();
    for (key, value) in object {
        if key == "encoding" || key == "strings" || key == "interned_tables" {
            continue;
        }
        if key == "verbatim_tables" {
            continue;
        }
        if !interned.contains(key.as_str()) {
            out.insert(key.clone(), value.clone());
            continue;
        }
        let table = value
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("interned table {key} is not an object"))?;
        let fields = table
            .get("fields")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow::anyhow!("interned table {key} carries no field list"))?;
        let mut spec: Vec<(String, bool)> = Vec::with_capacity(fields.len());
        for field in fields {
            let pair = field
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("field spec in {key} is not a pair"))?;
            let name = pair
                .first()
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("field spec in {key} has no name"))?;
            let kind = pair
                .get(1)
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("field spec in {key} has no storage kind"))?;
            match kind {
                COLUMN_INTERNED => spec.push((name.to_string(), true)),
                COLUMN_RAW => spec.push((name.to_string(), false)),
                other => anyhow::bail!("field {name} in {key} declares unknown storage {other}"),
            }
        }
        let rows = table
            .get("rows")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow::anyhow!("interned table {key} carries no rows"))?;
        let mut decoded: Vec<Value> = Vec::with_capacity(rows.len());
        for (position, row) in rows.iter().enumerate() {
            let cells = row
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("row {position} of {key} is not an array"))?;
            if cells.len() != spec.len() {
                anyhow::bail!(
                    "row {position} of {key} has {} cells for {} fields",
                    cells.len(),
                    spec.len()
                );
            }
            let mut object = Map::new();
            for ((name, is_interned), cell) in spec.iter().zip(cells) {
                if *is_interned {
                    let slot = cell.as_u64().ok_or_else(|| {
                        anyhow::anyhow!("{key}.{name} in row {position} is not a string index")
                    })? as usize;
                    let text = strings.get(slot).ok_or_else(|| {
                        anyhow::anyhow!(
                            "{key}.{name} in row {position} points at string {slot} of {}",
                            strings.len()
                        )
                    })?;
                    object.insert(name.clone(), json!(text));
                } else {
                    object.insert(name.clone(), cell.clone());
                }
            }
            decoded.push(Value::Object(object));
        }
        out.insert(key.clone(), Value::Array(decoded));
    }
    Ok(Value::Object(out))
}

/// Refuse to clobber a Python (or otherwise foreign) `code_graph.json` unless
/// `force` is set. Identity is `meta.map_engine == "devmap-rust"`; missing that
/// key is the live Python schema, which writes no engine marker at all.
pub fn write_code_graph_atomically(path: &Path, json: &str, force: bool) -> anyhow::Result<bool> {
    write_consumer_artifact(
        path,
        json.as_bytes(),
        force,
        "/meta/map_engine",
        "code graph",
    )
}

/// [`write_code_graph_atomically`] for the verbose encoding, laid out so that a
/// rebuild rewrites only the blocks whose content changed.
///
/// The bytes written parse to the same value as `json`; they differ only by
/// whitespace between top-level elements (see [`crate::block_layout`]). Written
/// over a clone of the previous file by [`write_atomic`], an unchanged segment
/// stays on the disk blocks it shared with the file this one was cloned from.
/// The interned encoding does not use this: its string table renumbers on any
/// insertion, so there is no unchanged region to keep.
pub fn write_verbose_code_graph_atomically(
    path: &Path,
    json: &str,
    force: bool,
) -> anyhow::Result<bool> {
    refuse_foreign_artifact(path, force, "/meta/map_engine", "code graph")?;
    let previous = read_previous_layout(path);
    let laid_out =
        crate::block_layout::lay_out(json, previous.as_deref(), CODE_GRAPH_EXPORT_MAX_BYTES);
    Ok(write_atomic(path, &laid_out)?)
}

/// The bytes of the file about to be replaced, as a layout hint. Absent, not a
/// regular file, unreadable or over the export ceiling all mean "no previous
/// layout": the hint only decides where whitespace goes, never what is written.
fn read_previous_layout(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > CODE_GRAPH_EXPORT_MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(CODE_GRAPH_EXPORT_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= CODE_GRAPH_EXPORT_MAX_BYTES).then_some(bytes)
}

#[cfg(all(test, feature = "parse"))]
mod tests {
    use super::*;
    use crate::artifacts::is_foreign_artifact;
    use crate::artifacts::test_support::{
        analysis, empty_analysis, freshness, tmp_artifact_file, tmp_scratch_dir,
    };
    // Only the tests construct caller-supplied freshness; the emitters read it
    // off `FreshnessInfo`.
    use crate::model::StampedFreshness;
    use devmap_analyze::model::{AnalysisStatus, CommunityReport, DeadSymbolReport};
    use devmap_extract::extract_file;
    use devmap_extract::model::Confidence;

    fn edge(source: &str, target: &str, kind: EdgeKind, confidence: Confidence) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source.split("::").next().unwrap_or(source).to_string(),
            target_file: target.split("::").next().unwrap_or(target).to_string(),
            source_symbol: source.to_string(),
            target_symbol: target.to_string(),
            edge_kind: kind,
            confidence,
            resolution: None,
            details: None,
            evidence: None,
            access_mode: None,
        }
    }

    fn graph(
        extractions: &[Extraction],
        analysis: &AnalysisSummary,
        edges: &[ResolvedEdge],
    ) -> Value {
        let json =
            generate_code_graph_json(extractions, analysis, edges, &freshness(), None).unwrap();
        serde_json::from_str(&json).expect("code graph must be valid JSON")
    }

    /// A scratch directory holding a real source file, so line derivation has
    /// something to read.
    fn tmp_source_dir(name: &str, contents: &str) -> std::path::PathBuf {
        let dir = tmp_scratch_dir("devmap-cg-src");
        std::fs::write(dir.join(name), contents).unwrap();
        dir
    }

    fn tmp_graph(contents: &str) -> std::path::PathBuf {
        tmp_artifact_file("devmap-code-graph", "code_graph.json", contents)
    }

    /// The typed rows and the document write what the `Value` of the same graph
    /// writes: keys in sorted order, absent extras absent.
    #[test]
    fn typed_rows_serialize_as_their_values_do() {
        let extractions = vec![
            devmap_extract::extract_file(
                "server.js",
                "const app = require('express')();\nfunction guard(a, b, c) { c(); }\n\
                 app.get('/items', guard, (req, res) => res.json([]));\n",
            ),
            devmap_extract::extract_file("README.md", "# T\n"),
        ];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let mut edges = resolver.resolve_all(&extractions).unwrap().edges;
        let mut contract = edges[0].clone();
        contract.target_file = "contract:api/items.schema.json".to_string();
        contract.target_symbol = contract.target_file.clone();
        contract.evidence = None;
        edges.push(contract);
        let analysis = empty_analysis();
        for capped_from in [None, Some(9)] {
            let document = code_graph_document(
                &extractions,
                &analysis,
                &edges,
                &freshness(),
                None,
                capped_from,
            )
            .unwrap();
            let written = serde_json::to_string(&document).unwrap();
            for present in [
                "\"middleware\":[{",
                "\"contract\":true",
                "\"liveness_reason\"",
            ] {
                assert!(written.contains(present), "{present}: {written}");
            }
            assert_eq!(
                written.contains("\"inventory_capped_from\":9"),
                capped_from.is_some()
            );
            let value = document.into_value();
            assert_eq!(written, serde_json::to_string(&value).unwrap());
        }
    }

    /// The keys the Python `CodeGraph` model declares, all of them, exactly.
    ///
    /// This is the whole point of the artifact: `load_code_graph` runs
    /// `CodeGraph.model_validate(data)`, so a missing key falls back to a
    /// pydantic default that silently means something else, and eleven
    /// consumers read the result.
    #[test]
    fn top_level_keys_match_the_python_code_graph_model() {
        let value = graph(
            &[extract_file("k.py", "def a(): pass\n")],
            &empty_analysis(),
            &[],
        );
        let object = value.as_object().expect("graph is an object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys, CODE_GRAPH_TOP_LEVEL_KEYS,
            "the writer must emit exactly the keys `CODE_GRAPH_TOP_LEVEL_KEYS` \
             declares, which is the contract with schema.py's CodeGraph"
        );
        assert_eq!(value["schema_version"], json!(CODE_GRAPH_SCHEMA_VERSION));
    }

    /// A caller-supplied digest is stamped, and stops being advertised as
    /// unavailable.
    ///
    /// The two halves are one contract. Stamping the value while leaving
    /// `meta.devmap_rust.unavailable.indexed_hash` in place would have the
    /// artifact assert both "here is the digest" and "this kernel computes no
    /// digest" — and a consumer that reads the marker skips the very check the
    /// value would have satisfied, so the map reads permanently unverifiable
    /// while carrying a perfectly good fingerprint.
    ///
    /// `generated_head` is asserted to *override* the kernel's `head_sha`
    /// rather than merely fill a blank. They answer different questions: the
    /// kernel's is the head of the last persisted generation, the caller's is
    /// the head the artifact describes, and an incremental build that persists
    /// no generation makes them differ.
    #[test]
    fn caller_supplied_freshness_is_stamped_and_drops_its_unavailable_marker() {
        let extractions = [extract_file("k.py", "def a(): pass\n")];
        let analysis = empty_analysis();

        let mut stamped_freshness = freshness();
        stamped_freshness.stamped = StampedFreshness {
            generated_head: Some("cafe1234".to_string()),
            indexed_hash: Some("files-digest".to_string()),
            content_fingerprint: Some("content-digest".to_string()),
        };
        let json = generate_code_graph_json(&extractions, &analysis, &[], &stamped_freshness, None)
            .unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();

        assert_eq!(value["indexed_hash"], json!("files-digest"));
        assert_eq!(value["content_fingerprint"], json!("content-digest"));
        assert_eq!(
            value["generated_head"],
            json!("cafe1234"),
            "a caller-supplied head must win over the kernel's generation head"
        );

        let unavailable = &value["meta"]["devmap_rust"]["unavailable"];
        assert!(
            unavailable.get("indexed_hash").is_none(),
            "a stamped indexed_hash must not also be declared unavailable"
        );
        assert!(
            unavailable.get("content_fingerprint").is_none(),
            "a stamped content_fingerprint must not also be declared unavailable"
        );
        // Retired from "unconditional" to "conditional, and independent of
        // stamping" (W1.1/W2.4). Reachability *is* computed now, by the
        // component pass, so this fixture — an `Ok` analysis with no clusters —
        // carries no marker. The axis the assertion protects is unchanged: a
        // supplied digest must not change what the artifact claims about
        // reachability, in either direction.
        assert!(
            unavailable.get("unreachable_files").is_none(),
            "this fixture's analysis is `Ok`, so reachability was answered and \
             no unavailability marker belongs here"
        );
        assert_eq!(
            value["meta"]["liveness_unreachable_unreliable"],
            json!(false),
            "stamping a digest must not make reachability unreliable"
        );
    }

    /// Without caller-supplied digests the artifact is exactly what it was:
    /// empty values, markers present.
    ///
    /// The stamping path must not become the only correct path. `dev map` is
    /// not the sole caller — the daemon and any direct `devmap manifest` run
    /// pass nothing — and for those the honest answer is still "not
    /// fingerprinted", never a plausible-looking empty string with no warning
    /// attached.
    #[test]
    fn unstamped_freshness_still_reports_the_digests_as_unavailable() {
        let value = graph(
            &[extract_file("k.py", "def a(): pass\n")],
            &empty_analysis(),
            &[],
        );
        assert_eq!(value["indexed_hash"], json!(""));
        assert_eq!(value["content_fingerprint"], json!(""));

        let unavailable = &value["meta"]["devmap_rust"]["unavailable"];
        assert!(
            unavailable.get("indexed_hash").is_some(),
            "an uncomputed indexed_hash must stay declared unavailable"
        );
        assert!(
            unavailable.get("content_fingerprint").is_some(),
            "an uncomputed content_fingerprint must stay declared unavailable"
        );
    }

    /// Node and dead-code entries carry every field their pydantic model
    /// declares, so no consumer silently reads a default.
    #[test]
    fn node_and_dead_code_entries_carry_every_declared_field() {
        let dead = vec![DeadSymbolReport {
            symbol_name: "a".to_string(),
            file_path: "k.py".to_string(),
            confidence: 0.9,
            is_exempt: false,
            exemption_reason: None,
            evidence: None,
            delta_status: None,
            test_reachability: None,
            test_caller_count: None,
        }];
        let value = graph(
            &[extract_file("k.py", "def a(): pass\n")],
            &analysis(dead, Vec::new()),
            &[],
        );

        let mut node_keys: Vec<&str> = value["nodes"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        node_keys.sort_unstable();
        assert_eq!(
            node_keys,
            [
                "area",
                "community",
                "end_line",
                "exported",
                "extras",
                "id",
                "kind",
                "language",
                "line",
                "name",
                "path",
            ],
            "GraphNode fields must match schema.py"
        );

        let mut dead_keys: Vec<&str> = value["dead_code"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        dead_keys.sort_unstable();
        assert_eq!(
            dead_keys,
            ["confidence", "id", "kind", "line", "path", "reason"],
            "DeadCodeEntry fields must match schema.py"
        );
    }

    /// Edge entries carry every field `GraphEdge` declares.
    ///
    /// `confidence` was omitted from the emitted object in the first draft and
    /// only the compiler's unused-variable warning caught it: every edge would
    /// have silently taken pydantic's `extracted` default, promoting every
    /// ambiguous fan-out edge to a deterministic one.
    #[test]
    fn edge_entries_carry_every_declared_field() {
        let value = graph(
            &[extract_file("k.py", "def a(): pass\n")],
            &empty_analysis(),
            &[edge(
                "k.py",
                "k.py::a",
                EdgeKind::Contains,
                Confidence::SPECULATIVE,
            )],
        );
        let entry = &value["edges"][0];
        let mut keys: Vec<&str> = entry
            .as_object()
            .expect("edge object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "confidence",
                "extras",
                "kind",
                "reason",
                "resolution",
                "resolution_source",
                "source",
                "target"
            ],
            "GraphEdge fields must match schema.py"
        );
        assert_eq!(
            entry["confidence"], "ambiguous",
            "the edge's own confidence must reach the artifact, not pydantic's \
             `extracted` default: {entry}"
        );
    }

    /// Every `SymbolKind` lands on a value Python's `NodeKind` enum accepts.
    ///
    /// An unknown value is not a cosmetic defect: `CodeGraph.model_validate`
    /// raises on it and `load_code_graph` swallows the exception, so all eleven
    /// consumers lose the graph entirely and none of them says why.
    #[test]
    fn every_symbol_kind_maps_into_the_frozen_node_kind_set() {
        for &kind in SymbolKind::ALL {
            let label = node_kind_label(kind);
            assert!(
                PYTHON_NODE_KINDS.contains(&label),
                "{kind:?} maps to {label:?}, which Python's NodeKind does not accept"
            );
        }
    }

    /// The confidence ladder is tri-state and its floors are the ones that
    /// separate the resolver's rungs.
    ///
    /// A speculative fan-out edge reading as `inferred` is the dangerous
    /// direction: it turns an ambiguous guess into something a consumer treats
    /// as a real caller.
    #[test]
    fn confidence_maps_the_resolution_ladder_onto_the_python_tri_state() {
        assert_eq!(confidence_label(Confidence::DETERMINISTIC.0), "extracted");
        assert_eq!(confidence_label(Confidence::HIGH.0), "extracted");
        assert_eq!(confidence_label(Confidence::MEDIUM.0), "inferred");
        assert_eq!(confidence_label(Confidence::LOW.0), "inferred");
        assert_eq!(confidence_label(Confidence::SPECULATIVE.0), "ambiguous");
        // The floor is milliconfidence, not a raw float compare. A value
        // fractionally under 0.9 that rounds to 900 millis is `extracted`; one
        // that rounds to 899 is not. A `value >= 0.9` implementation gets the
        // first of these wrong, which silently demotes persisted HIGH edges.
        assert_eq!(confidence_label(0.8996), "extracted");
        assert_eq!(confidence_label(0.8994), "inferred");
        assert_eq!(confidence_label(0.3996), "inferred");
        assert_eq!(confidence_label(0.3994), "ambiguous");
    }

    /// Nodes, edges and dead code all come out in a stable, sorted order.
    ///
    /// The determinism gate compares digests across two cold builds, so any
    /// collection reaching the artifact in hash order fails it — and by then
    /// the artifact has already been published.
    #[test]
    fn collections_are_emitted_in_a_stable_sorted_order() {
        let extractions = vec![
            extract_file("z.py", "def z1(): pass\ndef z2(): pass\n"),
            extract_file("a.py", "def a1(): pass\n"),
            extract_file("m.py", "def m1(): pass\n"),
        ];
        let dead = vec![
            DeadSymbolReport {
                symbol_name: "z2".to_string(),
                file_path: "z.py".to_string(),
                confidence: 0.9,
                is_exempt: false,
                exemption_reason: None,
                evidence: None,
                delta_status: None,
                test_reachability: None,
                test_caller_count: None,
            },
            DeadSymbolReport {
                symbol_name: "a1".to_string(),
                file_path: "a.py".to_string(),
                confidence: 0.9,
                is_exempt: false,
                exemption_reason: None,
                evidence: None,
                delta_status: None,
                test_reachability: None,
                test_caller_count: None,
            },
        ];
        let edges = vec![
            edge("z.py::z1", "a.py::a1", EdgeKind::Calls, Confidence::HIGH),
            edge("a.py::a1", "m.py::m1", EdgeKind::Calls, Confidence::HIGH),
            edge(
                "m.py",
                "m.py::m1",
                EdgeKind::Contains,
                Confidence::DETERMINISTIC,
            ),
        ];

        let value = graph(&extractions, &analysis(dead, Vec::new()), &edges);

        let node_ids: Vec<&str> = value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        let mut sorted = node_ids.clone();
        sorted.sort_unstable();
        assert_eq!(node_ids, sorted, "nodes must be emitted in sorted id order");

        let edge_keys: Vec<(&str, &str)> = value["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["source"].as_str().unwrap(), e["target"].as_str().unwrap()))
            .collect();
        let mut sorted_edges = edge_keys.clone();
        sorted_edges.sort_unstable();
        assert_eq!(edge_keys, sorted_edges, "edges must be emitted sorted");

        let dead_ids: Vec<&str> = value["dead_code"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap())
            .collect();
        assert_eq!(dead_ids, ["a.py::a1", "z.py::z2"]);
    }

    /// The same inputs produce the identical string, twice.
    #[test]
    fn two_renders_of_one_generation_are_byte_identical() {
        let extractions: Vec<Extraction> = (0..40)
            .map(|i| extract_file(&format!("mod{i:03}.py"), "def f(): pass\ndef g(): f()\n"))
            .collect();
        let communities = vec![
            CommunityReport {
                community_id: 1,
                name: "beta".to_string(),
                members: (0..20).map(|i| format!("mod{i:03}.py")).collect(),
                cohesion_score: 0.5,
                ..Default::default()
            },
            // Overlapping membership: the winner must be chosen by sorted name,
            // not by iteration order.
            CommunityReport {
                community_id: 0,
                name: "alpha".to_string(),
                members: (0..40).map(|i| format!("mod{i:03}.py")).collect(),
                cohesion_score: 0.5,
                ..Default::default()
            },
        ];
        let summary = analysis(Vec::new(), communities);
        let first =
            generate_code_graph_json(&extractions, &summary, &[], &freshness(), None).unwrap();
        let second =
            generate_code_graph_json(&extractions, &summary, &[], &freshness(), None).unwrap();
        assert_eq!(first, second, "two renders must be byte-identical");

        let value: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(
            value["nodes"][0]["community"], "alpha",
            "an overlapping community membership resolves by sorted name"
        );
    }

    /// No committed generation is an error, never an empty graph.
    ///
    /// `nodes: []` from an unbuilt store is indistinguishable from an empty
    /// repository, and every liveness answer drawn from the second is wrong.
    #[test]
    fn an_uncommitted_generation_fails_instead_of_emitting_an_empty_graph() {
        let unbuilt = FreshnessInfo {
            head_sha: "abc123".to_string(),
            generation_id: 0,
            pending_count: 0,
            stamped: Default::default(),
        };
        let error = generate_code_graph_json(
            &[extract_file("k.py", "def a(): pass\n")],
            &empty_analysis(),
            &[],
            &unbuilt,
            None,
        )
        .expect_err("an unbuilt store must not render a graph");
        assert!(
            error.to_string().contains("no committed generation"),
            "the error must name the cause: {error}"
        );
    }

    /// An `unreachable_files` answer is flagged exactly when it is unreliable.
    ///
    /// Retired from `unreachable_files_is_never_presented_as_a_computed_result`
    /// (W1.1/W2.4). That pinned the field as permanently uncomputed, which was
    /// true of a hardcoded `[]` and is not true of the component pass. The axis
    /// it protected is kept and inverted into both directions, because that is
    /// where the danger actually lives: an empty list read as "everything is
    /// reachable" is a stronger claim than "we did not look", and a populated
    /// list published beside a "never computed" marker asserts both at once.
    #[test]
    fn unreachable_files_is_flagged_exactly_when_the_answer_is_unreliable() {
        // A complete analysis: the answer is computed, so no marker.
        let computed = graph(
            &[extract_file("k.py", "def a(): pass\n")],
            &empty_analysis(),
            &[],
        );
        assert_eq!(computed["unreachable_files"], json!([]));
        assert_eq!(
            computed["meta"]["liveness_unreachable_unreliable"],
            json!(false),
            "an `Ok` analysis answered the question; saying otherwise makes the \
             flag meaningless and four Python consumers suppress the key forever"
        );
        assert!(
            computed["meta"]["devmap_rust"]["unavailable"]
                .get("unreachable_files")
                .is_none(),
            "a computed answer must not also be declared unavailable"
        );

        // A degraded analysis: one missing edge into a component invalidates
        // the whole finding, so the answer is marked unreliable and the reason
        // is stated.
        let mut degraded = empty_analysis();
        degraded.status = AnalysisStatus::Partial {
            reason: "call extraction did not cover the whole corpus".to_string(),
        };
        let flagged = graph(&[extract_file("k.py", "def a(): pass\n")], &degraded, &[]);
        assert_eq!(
            flagged["meta"]["liveness_unreachable_unreliable"],
            json!(true)
        );
        assert!(
            flagged["meta"]["devmap_rust"]["unavailable"]["unreachable_files"]
                .as_str()
                .is_some_and(|reason| reason.contains("coverage")),
            "the reason the answer cannot be trusted must be stated: {:?}",
            flagged["meta"]["devmap_rust"]["unavailable"]["unreachable_files"]
        );
    }

    /// A refused component scan is written as an absence, not as an empty list.
    ///
    /// The artifact had the same hole the query surface did, two lines from a
    /// mechanism built to close it: `unreachable_files` gets an `unavailable`
    /// marker when the scan refuses, and `dead_clusters` was written straight
    /// through — so `code_graph.json` recorded "the graph was too large to
    /// walk" as `[]`, and `CodeGraph` loaded it as a computed empty finding.
    ///
    /// Both directions, because writing `null` unconditionally would pass the
    /// first half and make every ordinary artifact claim it had no scan.
    #[test]
    fn a_refused_component_scan_is_written_as_null_with_its_reason() {
        let files = [extract_file("k.py", "def a(): pass\n")];

        let computed = graph(&files, &empty_analysis(), &[]);
        assert_eq!(
            computed["dead_clusters"],
            json!([]),
            "a scan that ran and found none is a finding and must stay a list"
        );
        assert_eq!(computed["dead_clusters_incomplete"], json!(null));

        let mut refused = empty_analysis();
        refused.dead_clusters.refused_oversized_graph = true;
        refused.dead_clusters.clusters.clear();
        let value = graph(&files, &refused, &[]);
        assert_eq!(
            value["dead_clusters"],
            json!(null),
            "nothing was walked, so the artifact knows nothing about components; \
             an empty list would say it walked and found none"
        );
        assert!(
            value["dead_clusters_incomplete"]
                .as_str()
                .is_some_and(|reason| reason
                    .contains(&devmap_analyze::dead_clusters::DEAD_CLUSTER_MAX_NODES.to_string())),
            "and the reason must name the ceiling: {:?}",
            value["dead_clusters_incomplete"]
        );
    }

    /// Exempt dead rows are omitted, and the omission is counted.
    ///
    /// An exempt symbol is explicitly *not* a candidate — listing it would
    /// propose deleting working code. Dropping it silently would present a
    /// filtered list as the complete one.
    #[test]
    fn exempt_dead_rows_are_omitted_and_the_count_is_reported() {
        let dead = vec![
            DeadSymbolReport {
                symbol_name: "live".to_string(),
                file_path: "k.py".to_string(),
                confidence: 0.3,
                is_exempt: true,
                exemption_reason: Some("Go init function".to_string()),
                evidence: None,
                delta_status: None,
                test_reachability: None,
                test_caller_count: None,
            },
            DeadSymbolReport {
                symbol_name: "gone".to_string(),
                file_path: "k.py".to_string(),
                confidence: 0.9,
                is_exempt: false,
                exemption_reason: None,
                evidence: None,
                delta_status: None,
                test_reachability: None,
                test_caller_count: None,
            },
        ];
        let value = graph(
            &[extract_file("k.py", "def gone(): pass\n")],
            &analysis(dead, Vec::new()),
            &[],
        );

        let ids: Vec<&str> = value["dead_code"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["k.py::gone"], "an exempt symbol is not a candidate");
        assert_eq!(
            value["meta"]["devmap_rust"]["dead_code_exempt_omitted"],
            json!(1),
            "the filtered rows must be counted, never silently dropped"
        );
        assert_eq!(
            value["meta"]["legacy_dead_symbol_candidates"],
            json!(["k.py::gone"]),
            "repo_mapper reads this key to build dead_symbol_candidates"
        );
    }

    /// A dead-code id joins the node ids, and a dead row with no node says so.
    ///
    /// `dead_code[].id` is rebuilt from `file_path::symbol_name`; if that rule
    /// drifts from the node identity the entries silently stop resolving, and
    /// `line`/`kind` quietly become 0 and "" for every row.
    #[test]
    fn dead_code_ids_join_the_node_ids_and_a_miss_is_explicit() {
        let dead = vec![
            DeadSymbolReport {
                symbol_name: "gone".to_string(),
                file_path: "k.py".to_string(),
                confidence: 0.9,
                is_exempt: false,
                exemption_reason: None,
                evidence: None,
                delta_status: None,
                test_reachability: None,
                test_caller_count: None,
            },
            DeadSymbolReport {
                symbol_name: "ghost".to_string(),
                file_path: "k.py".to_string(),
                confidence: 0.9,
                is_exempt: false,
                exemption_reason: None,
                evidence: None,
                delta_status: None,
                test_reachability: None,
                test_caller_count: None,
            },
        ];
        let source = "def a(): pass\ndef gone(): pass\n";
        let dir = tmp_source_dir("k.py", source);
        let json = generate_code_graph_json(
            &[extract_file("k.py", source)],
            &analysis(dead, Vec::new()),
            &[],
            &freshness(),
            Some(dir.to_str().unwrap()),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();

        let rows = value["dead_code"].as_array().unwrap();
        let joined = rows
            .iter()
            .find(|d| d["id"] == "k.py::gone")
            .expect("the real symbol must be present");
        assert_eq!(joined["kind"], "function", "a joined row carries its kind");
        assert_eq!(
            joined["line"], 2,
            "a joined row carries the symbol's real line"
        );
        assert!(
            !joined["reason"].as_str().unwrap().contains("unavailable"),
            "a joined row must not claim anything is unavailable"
        );

        let ghost = rows
            .iter()
            .find(|d| d["id"] == "k.py::ghost")
            .expect("the unmatched row is still reported");
        assert_eq!(ghost["line"], 0);
        assert_eq!(ghost["kind"], "");
        assert!(
            ghost["reason"]
                .as_str()
                .unwrap()
                .contains("line and kind unavailable"),
            "a zero line must never be indistinguishable from a derived one: {ghost}"
        );
        assert_eq!(
            value["meta"]["devmap_rust"]["dead_code_without_node"],
            json!(1)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Symbol nodes carry real 1-based lines; a file node has none by nature.
    #[test]
    fn symbol_nodes_carry_real_lines_from_their_byte_spans() {
        let source = "def first():\n    pass\n\n\ndef second():\n    pass\n";
        let dir = tmp_source_dir("k.py", source);

        let json = generate_code_graph_json(
            &[extract_file("k.py", source)],
            &empty_analysis(),
            &[],
            &freshness(),
            Some(dir.to_str().unwrap()),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        let nodes = value["nodes"].as_array().unwrap();

        let file_node = nodes.iter().find(|n| n["kind"] == "file").unwrap();
        assert_eq!(file_node["line"], 0, "a file has no declaration line");
        assert!(
            file_node["extras"]
                .as_object()
                .unwrap()
                .get("line_resolution")
                .is_none(),
            "a file's zero line is a fact, not an unknown"
        );

        let second = nodes.iter().find(|n| n["name"] == "second").unwrap();
        assert_eq!(second["line"], 5, "lines are 1-based from the byte span");
        assert_eq!(second["end_line"], 6);
        assert_eq!(second["extras"]["qualname"], "second");
        assert_eq!(
            value["meta"]["devmap_rust"]["files_without_readable_source"],
            json!(0)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A symbol whose source cannot be read reports no line and says why.
    #[test]
    fn an_unreadable_source_reports_an_explicit_unknown_line() {
        // No repo root and no such file on disk, so the read fails.
        let value = graph(
            &[extract_file(
                "definitely/not/on/disk.py",
                "def first(): pass\ndef second(): pass\n",
            )],
            &empty_analysis(),
            &[],
        );
        let symbol = value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == "second")
            .unwrap();
        assert_eq!(symbol["line"], 0);
        assert!(
            symbol["extras"]["line_resolution"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("unavailable:")),
            "a zero line with no source must be marked unavailable: {symbol}"
        );
        assert_eq!(
            value["meta"]["devmap_rust"]["files_without_readable_source"],
            json!(1)
        );
    }

    /// Duplicate node ids collapse to one node, and the collapse is counted.
    #[test]
    fn duplicate_node_ids_collapse_to_one_and_are_counted() {
        let mut extraction = extract_file("k.py", "def a(): pass\n");
        let duplicate = extraction
            .symbols
            .iter()
            .find(|s| s.kind != SymbolKind::File)
            .expect("a symbol to duplicate")
            .clone();
        extraction.symbols.push(duplicate);

        let value = graph(&[extraction], &empty_analysis(), &[]);
        let ids: Vec<&str> = value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        let unique: BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(ids.len(), unique.len(), "node ids must be unique: {ids:?}");
        assert_eq!(
            value["meta"]["devmap_rust"]["duplicate_node_ids_dropped"],
            json!(1)
        );
    }

    /// Edge kinds are renamed to the strings Python's resolver emits.
    #[test]
    fn edge_kinds_use_the_python_vocabulary() {
        assert_eq!(edge_kind_label(EdgeKind::Extends), "inherits");
        assert_eq!(edge_kind_label(EdgeKind::Contains), "contains");
        assert_eq!(edge_kind_label(EdgeKind::Calls), "calls");
        assert_eq!(edge_kind_label(EdgeKind::Imports), "imports");
        assert_eq!(edge_kind_label(EdgeKind::HandlesRoute), "routes_to");
        assert_eq!(edge_kind_label(EdgeKind::SubscribesTo), "subscribes");
    }

    /// A file imported only by a test still counts as unwired, and an entry
    /// root never does.
    ///
    /// Discounting test-only importers is Python's rule. Without it, adding a
    /// test to an otherwise-unused module makes it disappear from the list that
    /// exists to find exactly that module.
    #[test]
    fn unwired_discounts_test_only_importers_and_spares_entry_roots() {
        let lib = extract_file("lib.py", "def f(): pass\n");
        let mut test = extract_file("test_lib.py", "import lib\n");
        test.wiring.push(devmap_extract::model::WiringAnnotation {
            kind: devmap_extract::model::WiringKind::TestFile,
            target_symbol: "test_lib.py".to_string(),
            details: "test file".to_string(),
        });
        let mut main = extract_file("main.py", "def main(): pass\n");
        main.wiring.push(devmap_extract::model::WiringAnnotation {
            kind: devmap_extract::model::WiringKind::ScriptEntry,
            target_symbol: "main.py".to_string(),
            details: "entry".to_string(),
        });
        let used = extract_file("used.py", "def g(): pass\n");
        let app = extract_file("app.py", "import used\n");

        let edges = vec![
            edge("test_lib.py", "lib.py", EdgeKind::Imports, Confidence::HIGH),
            edge("main.py", "app.py", EdgeKind::Imports, Confidence::HIGH),
            edge("app.py", "used.py", EdgeKind::Imports, Confidence::HIGH),
        ];
        let value = graph(&[lib, test, main, used, app], &empty_analysis(), &edges);

        let unwired: Vec<&str> = value["unwired_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            unwired.contains(&"lib.py"),
            "a module imported only by its own test is unwired: {unwired:?}"
        );
        assert!(
            !unwired.contains(&"used.py"),
            "a module a production file imports is wired: {unwired:?}"
        );
        assert!(
            !unwired.contains(&"main.py"),
            "an entry root is never unwired: {unwired:?}"
        );
        assert!(
            !unwired.contains(&"test_lib.py"),
            "a test file having no importer is its normal state: {unwired:?}"
        );
        assert_eq!(value["entry_roots"], json!(["main.py"]));
    }

    /// The guard that stops devmap overwriting the Python graph, both ways.
    #[test]
    fn foreign_code_graph_detection_distinguishes_both_directions() {
        let ours = tmp_graph(&format!(
            r#"{{"meta": {{"map_engine": "{CONSUMER_MAP_ENGINE}"}}}}"#
        ));
        assert!(
            !is_foreign_artifact(&ours, "/meta/map_engine").unwrap(),
            "a graph devmap wrote itself must be refreshable"
        );

        // The live Python artifact: a real meta dict, with no engine marker.
        let python =
            tmp_graph(r#"{"schema_version": 2, "nodes": [], "meta": {"parse_cache_version": 8}}"#);
        assert!(
            is_foreign_artifact(&python, "/meta/map_engine").unwrap(),
            "the Python-written graph must be protected from being clobbered"
        );

        let no_meta = tmp_graph(r#"{"schema_version": 2, "nodes": []}"#);
        assert!(
            is_foreign_artifact(&no_meta, "/meta/map_engine").unwrap(),
            "no meta at all is foreign"
        );

        let broken = tmp_graph("not json {{{");
        assert!(
            is_foreign_artifact(&broken, "/meta/map_engine").unwrap(),
            "unreadable content must fail closed"
        );

        // And the guard is actually applied by the writer.
        let err = write_code_graph_atomically(&python, "{}", false)
            .expect_err("a foreign graph must not be clobbered");
        assert!(err.to_string().contains("--force"), "{err}");
        assert!(
            write_code_graph_atomically(&python, r#"{"replaced": true}"#, true).unwrap(),
            "--force must replace it"
        );

        for path in [ours, python, no_meta, broken] {
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    /// The block-stable layout is invisible to the host loader: the file it
    /// reads parses to the value the compact serialisation has, whether the
    /// file was laid out afresh or over a previous one, and an identical
    /// rebuild writes nothing.
    #[test]
    fn a_laid_out_verbose_graph_reads_back_as_the_same_value_through_the_host_loader() {
        let (extractions, analysis, edges) = compact_fixture();
        let mut value =
            build_code_graph_value(&extractions, &analysis, &edges, &freshness(), None).unwrap();
        let template = value["nodes"][0].clone();
        for i in 0..9000 {
            let mut node = template.clone();
            node["id"] = json!(format!("bulk/file_{}.py::item_{i}", i / 9));
            node["name"] = json!(format!("item_{i}"));
            value["nodes"].as_array_mut().unwrap().push(node);
        }
        let compact = serde_json::to_string(&value).unwrap();
        assert!(compact.len() > crate::block_layout::MIN_LAID_OUT_BYTES);

        let path = tmp_graph("");
        std::fs::remove_file(&path).unwrap();
        assert!(write_verbose_code_graph_atomically(&path, &compact, false).unwrap());
        let first = std::fs::read(&path).unwrap();
        assert!(first.len() > compact.len(), "the file carries gutters");
        let loaded = crate::host::read_code_graph(&path, crate::host::DEFAULT_ARTIFACT_BYTES)
            .expect("the host loader reads a laid-out graph");
        assert_eq!(loaded, value);

        assert!(
            !write_verbose_code_graph_atomically(&path, &compact, false).unwrap(),
            "an identical rebuild must not rewrite the file"
        );
        assert_eq!(std::fs::read(&path).unwrap(), first);

        value["nodes"][4000]["name"] = json!("renamed, and longer than before");
        let edited = serde_json::to_string(&value).unwrap();
        assert!(write_verbose_code_graph_atomically(&path, &edited, false).unwrap());
        let second = std::fs::read(&path).unwrap();
        assert_eq!(second.len(), first.len(), "the edit fit in its gutter");
        let differing = first
            .chunks(4096)
            .zip(second.chunks(4096))
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            differing <= 4,
            "one renamed node changed {differing} blocks"
        );
        let loaded = crate::host::read_code_graph(&path, crate::host::DEFAULT_ARTIFACT_BYTES)
            .expect("the host loader reads the rewritten graph");
        assert_eq!(loaded, value);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    /// An oversized verbose export becomes a stub, not a file hosts refuse.
    #[test]
    fn an_oversized_code_graph_export_becomes_an_explicit_stub() {
        let (extractions, analysis, edges) = compact_fixture();
        let full =
            generate_code_graph_json(&extractions, &analysis, &edges, &freshness(), None).unwrap();
        assert!(
            !super::code_graph_json_is_export_stub(&full),
            "a fixture-sized graph must ship in full"
        );
        let stub = super::bound_code_graph_json(full.clone(), &freshness(), 64);
        assert!(super::code_graph_json_is_export_stub(&stub));
        let value: Value = serde_json::from_str(&stub).unwrap();
        assert_eq!(value["nodes"], json!([]));
        assert_eq!(value["edges"], json!([]));
        let reason = value["meta"]["graph_export_incomplete_reason"]
            .as_str()
            .unwrap();
        assert!(reason.starts_with("oversized:"), "{reason}");
        assert!(
            value["meta"]["graph_export_stub"].as_bool() == Some(true),
            "stub marker must be present"
        );
        // Compact is withheld beside a stub — a smaller encoding of a graph
        // the verbose form refused would only hide the refusal.
        let (verbose, compact) = generate_code_graph_encodings(
            &extractions,
            &analysis,
            &edges,
            &freshness(),
            None,
            true,
        )
        .unwrap();
        assert!(!super::code_graph_json_is_export_stub(&verbose));
        assert!(compact.is_some());
        let (stubbed, no_compact) = {
            // Force the stub path through the same helper the encoder uses.
            let payload =
                build_code_graph_value(&extractions, &analysis, &edges, &freshness(), None)
                    .unwrap();
            let verbose = super::bound_code_graph_json(
                serde_json::to_string(&payload).unwrap(),
                &freshness(),
                64,
            );
            let compact = if !super::code_graph_json_is_export_stub(&verbose) {
                Some(serde_json::to_string(&encode_compact(&payload).unwrap()).unwrap())
            } else {
                None
            };
            (verbose, compact)
        };
        assert!(super::code_graph_json_is_export_stub(&stubbed));
        assert!(no_compact.is_none());
    }

    // ---- G6: interned wire format -------------------------------------------
    //
    // Measured on DevCouncil itself before this encoding existed
    // (1,311 files / 14,488 nodes / 73,863 edges): `code_graph.json` is
    // 20,899,318 bytes, of which `edges` is 75.6% and `nodes` 24.1%. Inside
    // `edges`, `source` + `target` alone are 68.3% — 11.0 MB spent writing
    // 14,324 distinct endpoint strings 147,726 times.

    /// A graph with enough repetition for interning to have something to do.
    fn compact_fixture() -> (Vec<Extraction>, AnalysisSummary, Vec<ResolvedEdge>) {
        let extractions = vec![
            extract_file(
                "pkg/alpha.py",
                "def one():\n    two()\n\ndef two():\n    pass\n",
            ),
            extract_file(
                "pkg/beta.py",
                "def three():\n    one()\n\ndef four():\n    one()\n",
            ),
        ];
        let edges = vec![
            edge(
                "pkg/alpha.py::one",
                "pkg/alpha.py::two",
                EdgeKind::Calls,
                Confidence::HIGH,
            ),
            edge(
                "pkg/beta.py::three",
                "pkg/alpha.py::one",
                EdgeKind::Calls,
                Confidence::HIGH,
            ),
            edge(
                "pkg/beta.py::four",
                "pkg/alpha.py::one",
                EdgeKind::Calls,
                Confidence::MEDIUM,
            ),
        ];
        (extractions, empty_analysis(), edges)
    }

    /// The round trip is the field-completeness proof.
    ///
    /// An encoder that drops a key, reorders a row, or loses a type produces a
    /// decoded value that is no longer equal to the model it came from. Nothing
    /// weaker would do: asserting on a hand-written list of expected fields
    /// tests the list, and the list is exactly what would go stale when the
    /// emitter grows a field.
    #[test]
    fn the_interned_encoding_round_trips_to_the_verbose_model_exactly() {
        let (extractions, analysis, edges) = compact_fixture();
        let verbose = graph(&extractions, &analysis, &edges);
        let compact = encode_compact(&verbose).unwrap();
        let decoded = decode_compact(&compact).unwrap();
        assert_eq!(
            decoded, verbose,
            "the interned encoding must lose nothing; a decoded graph that \
             differs from its model is a field the encoder failed to carry"
        );
    }

    /// Interning must actually pay, and it must pay on the tables that hold the
    /// bytes. A test that only round-trips would pass on an encoder that
    /// rewrote the artifact unchanged.
    #[test]
    fn the_interned_encoding_is_smaller_and_names_the_tables_it_interned() {
        let (extractions, analysis, edges) = compact_fixture();
        let verbose =
            generate_code_graph_json(&extractions, &analysis, &edges, &freshness(), None).unwrap();
        let (_, compact) = generate_code_graph_encodings(
            &extractions,
            &analysis,
            &edges,
            &freshness(),
            None,
            true,
        )
        .unwrap();
        let compact = compact.expect("compact was requested");
        assert!(
            compact.len() < verbose.len(),
            "interned {} bytes vs verbose {} bytes",
            compact.len(),
            verbose.len()
        );

        let value: Value = serde_json::from_str(&compact).unwrap();
        assert_eq!(value["encoding"], json!(CODE_GRAPH_COMPACT_ENCODING));
        assert_eq!(value["interned_tables"], json!(["edges", "nodes"]));
        assert_eq!(value["verbatim_tables"], json!([]));
        // The clobber guard reads `meta.map_engine`; an artifact that lost it
        // would be indistinguishable from a foreign one.
        assert_eq!(value["meta"]["map_engine"], json!(CONSUMER_MAP_ENGINE));
        // Every endpoint string appears once in the pool, not once per edge.
        let pool = value["strings"].as_array().unwrap();
        let occurrences = pool
            .iter()
            .filter(|entry| entry.as_str() == Some("pkg/alpha.py::one"))
            .count();
        assert_eq!(occurrences, 1, "the string table must deduplicate");
    }

    /// R4: build twice, byte-identical.
    ///
    /// The string table is sorted rather than first-seen precisely so this
    /// holds even if the emitter's visit order changes.
    #[test]
    fn the_interned_encoding_is_byte_identical_across_builds() {
        let (extractions, analysis, edges) = compact_fixture();
        let first = generate_code_graph_encodings(
            &extractions,
            &analysis,
            &edges,
            &freshness(),
            None,
            true,
        )
        .unwrap()
        .1;
        let second = generate_code_graph_encodings(
            &extractions,
            &analysis,
            &edges,
            &freshness(),
            None,
            true,
        )
        .unwrap()
        .1;
        assert_eq!(first, second);
    }

    /// A table whose rows are not uniformly shaped is copied through rather
    /// than interned, and the artifact says so.
    ///
    /// The alternative — interning per row against a spec taken from the first
    /// one — writes cells the decoder cannot place, and the failure surfaces as
    /// a graph with silently missing fields rather than as an error.
    #[test]
    fn a_ragged_table_is_carried_verbatim_and_named_rather_than_interned() {
        let payload = json!({
            "nodes": [
                {"id": "a", "kind": "function", "line": 1},
                {"id": "b", "kind": "function"},
            ],
            "edges": [
                {"source": "a", "target": "b", "kind": "calls"},
            ],
            "meta": {"map_engine": CONSUMER_MAP_ENGINE},
        });
        let compact = encode_compact(&payload).unwrap();
        assert_eq!(compact["interned_tables"], json!(["edges"]));
        assert_eq!(compact["verbatim_tables"], json!(["nodes"]));
        assert_eq!(compact["nodes"], payload["nodes"]);
        assert_eq!(decode_compact(&compact).unwrap(), payload);
    }

    /// Class A at the decoder: a decode that could not run must not look like
    /// one that ran and found an empty graph.
    ///
    /// Each of these was demonstrated red by removing the corresponding guard.
    #[test]
    fn the_decoder_refuses_a_damaged_artifact_rather_than_returning_part_of_one() {
        let (extractions, analysis, edges) = compact_fixture();
        let verbose = graph(&extractions, &analysis, &edges);
        let good = encode_compact(&verbose).unwrap();

        let mut wrong_version = good.clone();
        wrong_version["encoding"] = json!("devmap-compact-v99");
        let error = decode_compact(&wrong_version).unwrap_err().to_string();
        assert!(error.contains("devmap-compact-v99"), "{error}");

        let mut no_encoding = good.clone();
        no_encoding.as_object_mut().unwrap().remove("encoding");
        assert!(decode_compact(&no_encoding)
            .unwrap_err()
            .to_string()
            .contains("no `encoding`"));

        let mut no_pool = good.clone();
        no_pool.as_object_mut().unwrap().remove("strings");
        assert!(decode_compact(&no_pool)
            .unwrap_err()
            .to_string()
            .contains("no string table"));

        // An index one past the end of the pool: the shape a truncated string
        // table produces, and the one that would otherwise decode to whatever
        // string happened to sit at a wrapped offset.
        let mut short_pool = good.clone();
        let pool_len = short_pool["strings"].as_array().unwrap().len();
        short_pool["strings"] = json!(Vec::<String>::new());
        let error = decode_compact(&short_pool).unwrap_err().to_string();
        assert!(error.contains("points at string"), "{error}");
        assert!(pool_len > 0);

        // A row with a cell removed: arity is checked against the spec, not
        // zipped short.
        let mut ragged = good.clone();
        ragged["edges"]["rows"][0].as_array_mut().unwrap().pop();
        let error = decode_compact(&ragged).unwrap_err().to_string();
        assert!(error.contains("cells for"), "{error}");

        // A storage kind the decoder does not know is a refusal, not a guess.
        let mut unknown_storage = good;
        unknown_storage["edges"]["fields"][0] = json!(["source", "z"]);
        let error = decode_compact(&unknown_storage).unwrap_err().to_string();
        assert!(error.contains("unknown storage z"), "{error}");
    }

    /// The ratio is the point, and it has to be measured at a scale where the
    /// repetition exists.
    ///
    /// The small fixture above proves the encoding is *correct*; it proves
    /// almost nothing about whether it is *worth* anything, because a two-file
    /// graph has little repetition to collapse. This one builds a graph whose
    /// edge count dominates its node count — the real shape: DevCouncil is
    /// 14,488 nodes and 73,863 edges, so every symbol identity is written about
    /// ten times as an endpoint.
    ///
    /// The floor is deliberately well under the measured result. It is a
    /// regression gate against a column quietly losing its interning, not a
    /// pinned number that has to be re-tuned whenever the emitter changes.
    #[test]
    fn interning_pays_at_the_scale_the_artifact_is_actually_written_at() {
        const FILES: usize = 60;
        const FUNCTIONS: usize = 12;

        let mut extractions = Vec::with_capacity(FILES);
        for file in 0..FILES {
            let mut source = String::new();
            for function in 0..FUNCTIONS {
                source.push_str(&format!(
                    "def deeply_nested_handler_name_{file}_{function}():\n    pass\n\n"
                ));
            }
            extractions.push(extract_file(
                &format!("src/subsystem/package/module_with_a_long_path_{file}.py"),
                &source,
            ));
        }

        // Every function calls every function in the next file over: N*M edges
        // across a fixed identity set, which is what interning collapses.
        let mut edges = Vec::new();
        for file in 0..FILES {
            let next = (file + 1) % FILES;
            for function in 0..FUNCTIONS {
                for callee in 0..FUNCTIONS {
                    edges.push(edge(
                        &format!(
                            "src/subsystem/package/module_with_a_long_path_{file}.py::deeply_nested_handler_name_{file}_{function}"
                        ),
                        &format!(
                            "src/subsystem/package/module_with_a_long_path_{next}.py::deeply_nested_handler_name_{next}_{callee}"
                        ),
                        EdgeKind::Calls,
                        Confidence::HIGH,
                    ));
                }
            }
        }

        let analysis = empty_analysis();
        let verbose =
            generate_code_graph_json(&extractions, &analysis, &edges, &freshness(), None).unwrap();
        let (_, compact) = generate_code_graph_encodings(
            &extractions,
            &analysis,
            &edges,
            &freshness(),
            None,
            true,
        )
        .unwrap();
        let compact = compact.expect("compact was requested");

        let ratio = verbose.len() as f64 / compact.len() as f64;
        assert!(
            ratio >= 3.0,
            "interning recovered only {ratio:.2}x ({} verbose vs {} compact bytes) \
             over {} nodes and {} edges; a column has probably stopped being interned",
            verbose.len(),
            compact.len(),
            FILES * (FUNCTIONS + 1),
            edges.len()
        );

        // Correctness must survive the scale, not just the two-file fixture.
        let decoded = decode_compact(&serde_json::from_str(&compact).unwrap()).unwrap();
        let model: Value = serde_json::from_str(&verbose).unwrap();
        assert_eq!(decoded, model);
    }

    /// Two counts, because one name cannot honestly carry both.
    ///
    /// `edge_endpoints_without_node` counts *edges* with a dangling endpoint —
    /// the number the Go consumer decodes into `OrphanEndpoints`, documented
    /// there as "counts edges the producer wrote whose endpoints are not
    /// nodes". The name reads as a count of *endpoints*, and on this repository
    /// the two differ by more than 2x: 360 edges reference 167 distinct
    /// endpoints that have no node. Renaming the key would break the consumer
    /// that already reads it correctly, so the distinct count travels beside it
    /// instead and neither number can be mistaken for the other.
    #[test]
    fn a_dangling_endpoint_is_counted_once_per_edge_and_once_per_identity() {
        let extractions = [extract_file("m.py", "def caller(): pass\n")];
        // Three edges, two distinct absent targets: the arithmetic separates
        // the two counts, which an equal-count fixture could not.
        let edges = [
            edge(
                "m.py::caller",
                "m.py::gone",
                EdgeKind::Calls,
                Confidence::HIGH,
            ),
            edge(
                "m.py::caller",
                "m.py::gone",
                EdgeKind::References,
                Confidence::HIGH,
            ),
            edge(
                "m.py::caller",
                "m.py::alsogone",
                EdgeKind::Calls,
                Confidence::HIGH,
            ),
        ];
        let value = graph(&extractions, &empty_analysis(), &edges);
        let provenance = &value["meta"]["devmap_rust"];

        assert_eq!(
            provenance["edge_endpoints_without_node"],
            json!(3),
            "the existing key counts edges, and the Go consumer depends on that"
        );
        assert_eq!(
            provenance["distinct_edge_endpoints_without_node"],
            json!(2),
            "the number the key's name reads as must be carried too"
        );
    }

    /// A route is a node, and the edge naming it finds it.
    ///
    /// `HandlesRoute` names the route as its source and the handler as its
    /// target, and neither used to name a node: the source was a bare
    /// `"VERB path"` and the target a bare handler name. So every consumer
    /// that walks route nodes — `route_map`, `shape_check`, `api_impact` —
    /// read an empty graph out of a generation that had the routes in it, and
    /// the handler endpoint dangled beside it.
    ///
    /// The identity belongs to `ExtractedRoute::node_id`, so this runs the
    /// real resolver over a real file rather than restating the format: if the
    /// two sides ever disagree, the edge stops finding its node here.
    #[test]
    #[cfg(feature = "parse")]
    fn a_route_is_a_node_and_its_edge_endpoints_resolve() {
        use std::collections::BTreeSet;

        let source = "@app.route(\"/api/users/<uid>\", methods=[\"POST\"])\n\
                      def create_user(uid):\n    return uid\n";
        let dir = tmp_source_dir("api.py", source);
        let extractions = [extract_file("api.py", source)];
        assert_eq!(
            extractions[0].routes.len(),
            1,
            "fixture must extract one route, or this tests nothing: {:?}",
            extractions[0].routes
        );

        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();

        let json = generate_code_graph_json(
            &extractions,
            &empty_analysis(),
            &resolution.edges,
            &freshness(),
            Some(dir.to_str().unwrap()),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        let nodes = value["nodes"].as_array().unwrap();

        let route = nodes
            .iter()
            .find(|node| node["kind"] == "route")
            .unwrap_or_else(|| panic!("the graph must carry a route node: {nodes:?}"));
        assert_eq!(route["path"], "api.py");
        assert_eq!(route["line"], 1, "a route's line is its decorator's");
        assert_eq!(route["extras"]["route"], "/api/users/<uid>");
        assert_eq!(route["extras"]["verb"], "POST");
        assert!(
            route["extras"]["framework"]
                .as_str()
                .is_some_and(|f| !f.is_empty()),
            "the node carries the framework the store drops: {route}"
        );

        let edges = value["edges"].as_array().unwrap();
        let routes_to = edges
            .iter()
            .find(|edge| edge["kind"] == "routes_to")
            .unwrap_or_else(|| panic!("the graph must carry a routes_to edge: {edges:?}"));
        assert_eq!(routes_to["source"], route["id"]);
        assert_eq!(routes_to["target"], "api.py::create_user");

        let ids: BTreeSet<&str> = nodes
            .iter()
            .map(|node| node["id"].as_str().unwrap())
            .collect();
        for endpoint in ["source", "target"] {
            let name = routes_to[endpoint].as_str().unwrap();
            assert!(
                ids.contains(name),
                "the route edge's {endpoint} {name:?} must name a node: {ids:?}"
            );
        }
        assert_eq!(
            value["meta"]["devmap_rust"]["edge_endpoints_without_node"],
            json!(0),
            "a bound route leaves no dangling endpoint"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Two files declaring the same verb and path are two nodes.
    ///
    /// The id carries the file for exactly this reason. Were it just
    /// `"VERB path"`, the second would collide with the first, be dropped as a
    /// duplicate, and leave its own `routes_to` edge pointing at the other
    /// file's route.
    #[test]
    #[cfg(feature = "parse")]
    fn the_same_route_in_two_files_is_two_nodes() {
        let source = "@app.get(\"/health\")\ndef ping():\n    return 1\n";
        let dir = tmp_source_dir("a.py", source);
        std::fs::write(dir.join("b.py"), source).unwrap();
        let extractions = [extract_file("a.py", source), extract_file("b.py", source)];

        let json = generate_code_graph_json(
            &extractions,
            &empty_analysis(),
            &[],
            &freshness(),
            Some(dir.to_str().unwrap()),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        let routes: Vec<&Value> = value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|node| node["kind"] == "route")
            .collect();
        assert_eq!(routes.len(), 2, "one node per declaration: {routes:?}");
        assert_eq!(
            value["meta"]["devmap_rust"]["duplicate_node_ids_dropped"],
            json!(0)
        );
        assert_eq!(value["meta"]["devmap_rust"]["route_nodes"], json!(2));
        assert_eq!(
            value["meta"]["devmap_rust"]["duplicate_route_ids_dropped"],
            json!(0)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A route declared twice in one file is one node, and the artifact says
    /// which of its discards were routes.
    ///
    /// The index counts symbols and never routes, so a reader checking that
    /// this artifact came from that index (repomap.DisagreementsWith) needs
    /// the route nodes written and the route ids dropped, apart from the
    /// symbols. Without them every repository with a route read as DIVERGED.
    #[test]
    #[cfg(feature = "parse")]
    fn a_route_declared_twice_in_one_file_is_counted_as_a_route_discard() {
        let source = "@app.get(\"/health\")\ndef ping():\n    return 1\n\n\
                      @app.get(\"/health\")\ndef pong():\n    return 2\n";
        let dir = tmp_source_dir("a.py", source);
        let extractions = [extract_file("a.py", source)];

        let json = generate_code_graph_json(
            &extractions,
            &empty_analysis(),
            &[],
            &freshness(),
            Some(dir.to_str().unwrap()),
        )
        .unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        let routes = value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|node| node["kind"] == "route")
            .count();
        assert_eq!(routes, 1, "one node for one verb and path in one file");
        let meta = &value["meta"]["devmap_rust"];
        assert_eq!(meta["route_nodes"], json!(1));
        assert_eq!(meta["duplicate_route_ids_dropped"], json!(1));
        assert_eq!(meta["duplicate_node_ids_dropped"], json!(1));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unwired_peels_multi_hop_dead_import_chains_and_spares_entry_wired_chains() {
        let a = extract_file("a.py", "import b\n");
        let b = extract_file("b.py", "import c\n");
        let c = extract_file("c.py", "def leaf(): return 1\n");
        let chain_edges = vec![
            edge("a.py", "b.py", EdgeKind::Imports, Confidence::HIGH),
            edge("b.py", "c.py", EdgeKind::Imports, Confidence::HIGH),
        ];

        // ON: nothing wires `a.py`, so `a -> b -> c` all peel as unwired.
        let value = graph(
            &[a.clone(), b.clone(), c.clone()],
            &empty_analysis(),
            &chain_edges,
        );
        let unwired: Vec<&str> = value["unwired_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            unwired,
            vec!["a.py", "b.py", "c.py"],
            "every file in an unwired import chain must peel: {unwired:?}"
        );

        // OFF: an entry root importing `a.py` keeps the entire chain wired.
        let mut main = extract_file("main.py", "import a\n");
        main.wiring.push(devmap_extract::model::WiringAnnotation {
            kind: WiringKind::ScriptEntry,
            target_symbol: "main.py".to_string(),
            details: "entry".to_string(),
        });
        let mut live_edges = chain_edges;
        live_edges.push(edge("main.py", "a.py", EdgeKind::Imports, Confidence::HIGH));
        let live_value = graph(&[main, a, b, c], &empty_analysis(), &live_edges);
        let live_unwired: Vec<&str> = live_value["unwired_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            live_unwired.is_empty(),
            "an entry root importing the head keeps the whole chain wired: {live_unwired:?}"
        );
    }

    #[test]
    fn unwired_detects_isolated_import_cycles_with_dead_entries_and_tails() {
        let entry = extract_file("entry.py", "import a\n");
        let a = extract_file("a.py", "import b\n");
        let b = extract_file("b.py", "import a\nimport tail\n");
        let tail = extract_file("tail.py", "def leaf(): return 1\n");
        let edges = vec![
            edge("entry.py", "a.py", EdgeKind::Imports, Confidence::HIGH),
            edge("a.py", "b.py", EdgeKind::Imports, Confidence::HIGH),
            edge("b.py", "a.py", EdgeKind::Imports, Confidence::HIGH),
            edge("b.py", "tail.py", EdgeKind::Imports, Confidence::HIGH),
        ];

        // ON: `entry -> a <-> b -> tail` is completely unwired.
        let value = graph(
            &[entry.clone(), a.clone(), b.clone(), tail.clone()],
            &empty_analysis(),
            &edges,
        );
        let unwired: Vec<&str> = value["unwired_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            unwired,
            vec!["a.py", "b.py", "entry.py", "tail.py"],
            "dead entry, isolated import cycle, and dead tail must all be unwired: {unwired:?}"
        );

        // A test-only importer into the cycle still leaves the cycle unwired.
        let mut test = extract_file("test_a.py", "import a\n");
        test.wiring.push(devmap_extract::model::WiringAnnotation {
            kind: WiringKind::TestFile,
            target_symbol: "test_a.py".to_string(),
            details: "test file".to_string(),
        });
        let mut test_edges = edges.clone();
        test_edges.push(edge(
            "test_a.py",
            "a.py",
            EdgeKind::Imports,
            Confidence::HIGH,
        ));
        let test_value = graph(
            &[test, entry.clone(), a.clone(), b.clone(), tail.clone()],
            &empty_analysis(),
            &test_edges,
        );
        let test_unwired: Vec<&str> = test_value["unwired_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            test_unwired,
            vec!["a.py", "b.py", "entry.py", "tail.py"],
            "a test-only importer must not keep an import cycle wired: {test_unwired:?}"
        );

        // OFF: an entry root importing `a.py` keeps `a`, `b`, and `tail` wired
        // (leaving only the dead `entry.py` unwired).
        let mut main = extract_file("main.py", "import a\n");
        main.wiring.push(devmap_extract::model::WiringAnnotation {
            kind: WiringKind::ScriptEntry,
            target_symbol: "main.py".to_string(),
            details: "entry".to_string(),
        });
        let mut live_edges = edges;
        live_edges.push(edge("main.py", "a.py", EdgeKind::Imports, Confidence::HIGH));
        let live_value = graph(&[main, entry, a, b, tail], &empty_analysis(), &live_edges);
        let live_unwired: Vec<&str> = live_value["unwired_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            live_unwired,
            vec!["entry.py"],
            "entry-wired cycle keeps a, b, and tail wired: {live_unwired:?}"
        );
    }

    #[test]
    fn unwired_cycle_and_peeling_respect_file_exclusions() {
        // Parse-failed, import-blind, NotCode, Vendored, GeneratedFile, and
        // DynamicImport-targeted files must never be reported as unwired.
        let mut broken = extract_file("broken.py", "import a\n");
        broken.parse_outcome = ParseOutcome::Failed {
            reason: "forced failure".to_string(),
        };
        let blind = extract_file("query.sql", "SELECT 1;\n");
        let readme = extract_file("README.md", "# Docs\n");
        let mut vendored = extract_file("vendor/v.py", "def v(): return 1\n");
        vendored
            .wiring
            .push(devmap_extract::model::WiringAnnotation {
                kind: WiringKind::Vendored,
                target_symbol: "vendor/v.py".to_string(),
                details: "vendored".to_string(),
            });
        let mut generated = extract_file("gen_pb2.py", "def g(): return 1\n");
        generated
            .wiring
            .push(devmap_extract::model::WiringAnnotation {
                kind: WiringKind::GeneratedFile,
                target_symbol: "gen_pb2.py".to_string(),
                details: "generated".to_string(),
            });
        let mut dynamic_target = extract_file("plugin.py", "import peer\n");
        dynamic_target
            .wiring
            .push(devmap_extract::model::WiringAnnotation {
                kind: WiringKind::DynamicImport,
                target_symbol: "plugin.py".to_string(),
                details: "loaded dynamically".to_string(),
            });
        let peer = extract_file("peer.py", "import plugin\n");
        let edges = vec![
            edge("plugin.py", "peer.py", EdgeKind::Imports, Confidence::HIGH),
            edge("peer.py", "plugin.py", EdgeKind::Imports, Confidence::HIGH),
        ];

        let value = graph(
            &[
                broken,
                blind,
                readme,
                vendored,
                generated,
                dynamic_target,
                peer,
            ],
            &empty_analysis(),
            &edges,
        );
        let unwired: Vec<&str> = value["unwired_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            unwired.is_empty(),
            "excluded files and dynamically reached cycles must never be unwired: {unwired:?}"
        );
    }

    #[test]
    fn code_graph_exports_detailed_unwired_and_unreachable_metadata() {
        let orphan = extract_file("src/orphan.py", "def unused(): return 1\n");
        let mut analysis = empty_analysis();
        analysis.dead_clusters.unreachable_files = vec!["src/cycle.py".to_string()];
        analysis.dead_clusters.unreachable_files_detailed =
            vec![devmap_analyze::UnreachableFileEntry {
                path: "src/cycle.py".to_string(),
                confidence: 0.4,
                cluster_id: Some(3),
            }];

        let value = graph(&[orphan], &analysis, &[]);
        assert_eq!(value["unwired_candidates"], json!(["src/orphan.py"]));
        let unwired_detailed = value["unwired_candidates_detailed"]
            .as_array()
            .expect("unwired_candidates_detailed array");
        assert_eq!(unwired_detailed.len(), 1);
        assert_eq!(unwired_detailed[0]["path"], json!("src/orphan.py"));
        assert!(
            unwired_detailed[0]["confidence"].as_f64().unwrap_or(0.0) > 0.0,
            "expected non-zero unwired confidence: {:?}",
            unwired_detailed[0]
        );
        assert_eq!(unwired_detailed[0]["reason"], json!("direct_zero_inbound"));

        assert_eq!(value["unreachable_files"], json!(["src/cycle.py"]));
        let unreach_detailed = value["unreachable_files_detailed"]
            .as_array()
            .expect("unreachable_files_detailed array");
        assert_eq!(unreach_detailed.len(), 1);
        assert_eq!(unreach_detailed[0]["path"], json!("src/cycle.py"));
        assert!((unreach_detailed[0]["confidence"].as_f64().unwrap() - 0.4).abs() < 1e-5);
        assert_eq!(unreach_detailed[0]["cluster_id"], json!(3));
    }

    #[test]
    fn code_graph_emits_sorted_synthetic_contract_nodes_with_no_orphan_endpoints() {
        use devmap_resolve::model::Resolution;
        use std::sync::Arc;

        let extractions = vec![
            extract_file("backend/go_orchestrator/dc/devmap/a.go", "package devmap\n"),
            extract_file("rust/devmap-cli/src/main.rs", "fn main() {}\n"),
        ];
        let contract = "contract:protocols/example/wire.v1.json";
        let edges = vec![
            ResolvedEdge::resolved(
                contract.to_string(),
                contract.to_string(),
                contract.to_string(),
                contract.to_string(),
                EdgeKind::Defines,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.to_string(),
                    target_file: contract.to_string(),
                }),
                None,
            ),
            ResolvedEdge::resolved(
                "backend/go_orchestrator/dc/devmap/a.go".to_string(),
                contract.to_string(),
                "backend/go_orchestrator/dc/devmap/a.go".to_string(),
                contract.to_string(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.to_string(),
                    target_file: contract.to_string(),
                }),
                None,
            ),
            ResolvedEdge::resolved(
                "rust/devmap-cli/src/main.rs".to_string(),
                contract.to_string(),
                "rust/devmap-cli/src/main.rs".to_string(),
                contract.to_string(),
                EdgeKind::DependsOn,
                Arc::new(Resolution::Structural {
                    target_symbol: contract.to_string(),
                    target_file: contract.to_string(),
                }),
                None,
            ),
        ];

        let value = graph(&extractions, &analysis(Vec::new(), Vec::new()), &edges);
        let node_ids: Vec<&str> = value["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap())
            .collect();
        let mut sorted = node_ids.clone();
        sorted.sort_unstable();
        assert_eq!(node_ids, sorted, "nodes must remain sorted by id");
        assert!(
            node_ids.contains(&contract),
            "contract node must be emitted in code_graph.json: {node_ids:?}"
        );
        assert_eq!(value["meta"]["devmap_rust"]["contract_nodes"], json!(1));
        assert_eq!(
            value["meta"]["devmap_rust"]["edge_endpoints_without_node"],
            json!(0)
        );
    }
}
