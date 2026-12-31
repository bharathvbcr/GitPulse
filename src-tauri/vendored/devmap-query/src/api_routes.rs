//! HTTP routes, their handlers, and the clients that call them.
//!
//! Ported from `indexing/graph/api_routes.py`, but **not** transcribed: the two
//! sides model routes differently, and copying the Python would have produced a
//! view that reports zero routes on every repository.
//!
//! Python reads nodes of kind `ROUTE` carrying `extras.route` / `extras.verb` /
//! `extras.framework`, plus `registers` edges for middleware. This module now
//! reads the same shape:
//!
//! * `code_graph.rs` emits a node per `ExtractedRoute`, keyed by
//!   [`ExtractedRoute::node_id`] — `"{file}::{VERB} {path}"` — carrying
//!   `extras.route`, `extras.verb` and `extras.framework`. The framework is
//!   read off that node rather than off `ResolvedEdge::details`, which is
//!   still dropped at the store boundary.
//! * The `routes_to` edge names that node as its `source` and the handler's
//!   qualified name as its `target`, so both endpoints are node identities.
//! * Middleware is read from `extras.middleware` — the list as declared,
//!   anonymous entries included — and each named entry is bound through the
//!   `registers` edge the resolver wrote from the same route node. The key is
//!   present only where a producer ran (Express and Go routers); unlike the
//!   Python, which read `registers` as file → route ownership, the kernel's
//!   edge runs route → middleware, the direction `routes_to` runs.
//!
//! **Both shapes are read, because both exist.** A generation written before
//! route nodes carries `routes_to` edges with a bare `"VERB path"` source and
//! no route node to match — and every store on disk is in that state until its
//! next `devmap build`. Such an edge still produces a route; it simply has no
//! framework, and says so.
//!
//! A field with no source is reported as **absent, by name** — `framework:
//! null`, `middleware: null` with `middleware_available: false` — never as
//! `""` and `[]`. A route with no middleware and a kernel that cannot see
//! middleware must not look the same. `capabilities` carries the two counts
//! that say which case a null `framework` is: how many route nodes the graph
//! held, and how many routes were recovered from an edge with no node.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use regex::Regex;
use serde_json::{json, Value};

use crate::cancel::Cancel;

/// How much of the tree the client scan may read.
///
/// The Python scans every file in the graph, whole, with no cap on count or
/// size — 2,363 files on this repository, re-read from scratch by `route_map`,
/// again by `shape_check`, and twice more by `api_impact`, which calls both.
/// A view that walks the tree needs a bound, and a bound needs to be reported.
#[derive(Clone)]
pub struct ScanBudget {
    /// Files opened before the scan stops.
    pub max_files: usize,
    /// Largest file read. A minified bundle is megabytes of one line and holds
    /// no call site a reader would act on.
    pub max_file_bytes: u64,
    /// Call sites kept.
    pub max_sites: usize,
    /// The caller's "stop": consulted before each file is opened, so a scan
    /// whose caller has gone stops reading rather than walking the whole
    /// file and byte cap for nobody. The default is a flag nobody trips.
    pub cancel: Cancel,
}

impl Default for ScanBudget {
    fn default() -> Self {
        ScanBudget {
            max_files: 5_000,
            max_file_bytes: 1 << 20,
            max_sites: 2_000,
            cancel: Cancel::new(),
        }
    }
}

impl std::fmt::Debug for ScanBudget {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScanBudget")
            .field("max_files", &self.max_files)
            .field("max_file_bytes", &self.max_file_bytes)
            .field("max_sites", &self.max_sites)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

/// What the scan read, and what it did not.
///
/// Every field is emitted. `sites` absent from a route's consumer list because
/// the budget ran out is not the same claim as "nothing calls this route", and
/// the difference has to survive into the answer.
#[derive(Debug, Default, Clone)]
pub struct ScanReport {
    pub files_eligible: usize,
    pub files_read: usize,
    pub files_attempted: usize,
    pub source_bytes_read: u64,
    pub handler_sources_unavailable: usize,
    pub files_over_size: usize,
    pub files_unreadable: usize,
    pub files_skipped_budget: usize,
    /// Files never opened because the caller cancelled. Counted apart from
    /// the budget: "you stopped waiting" is a different reason from "the cap
    /// was reached", and both mean the scan did not finish.
    pub files_skipped_cancelled: usize,
    pub cancelled: bool,
    pub sites_found: usize,
    pub sites_dropped_budget: usize,
    /// Client call sites seen whose URL this scan cannot read: `fetch(url)`,
    /// `apiClient.get(path)` — a variable or an expression where a literal
    /// would be, or a URL withheld because it held a credential or its file is
    /// a secret path. Each could be the consumer of any route, so a scan that met
    /// one is not complete, whatever it matched elsewhere.
    pub sites_unreadable_shape: usize,
    /// The first few of them, `path:line`, so a reader can look.
    pub unreadable_shape_examples: Vec<String>,
}

/// How many unreadable call sites are named in a report.
const UNREADABLE_EXAMPLES: usize = 5;

impl ScanReport {
    fn complete(&self) -> bool {
        self.files_skipped_budget == 0
            && !self.cancelled
            && self.sites_dropped_budget == 0
            && self.files_unreadable == 0
            && self.files_over_size == 0
            && self.handler_sources_unavailable == 0
            && self.sites_unreadable_shape == 0
    }

    fn to_json(&self) -> Value {
        json!({
            "files_eligible": self.files_eligible,
            "files_read": self.files_read,
            "files_attempted": self.files_attempted,
            "source_bytes_read": self.source_bytes_read,
            "source_bytes_limit": SOURCE_BYTES_LIMIT,
            "handler_sources_unavailable": self.handler_sources_unavailable,
            "files_over_size": self.files_over_size,
            "files_unreadable": self.files_unreadable,
            "files_skipped_budget": self.files_skipped_budget,
            "files_skipped_cancelled": self.files_skipped_cancelled,
            "cancelled": self.cancelled,
            "sites_found": self.sites_found,
            "sites_dropped_budget": self.sites_dropped_budget,
            "sites_unreadable_shape": self.sites_unreadable_shape,
            "unreadable_shape_examples": self.unreadable_shape_examples,
            // The one field a caller must branch on: with this false, an empty
            // consumer list means "we stopped looking", not "nothing calls it".
            "complete": self.complete(),
            // And what `complete` is complete *over*. The scan reads the files
            // the graph names, which is not the whole tree: a call site in a
            // file discovery excluded is invisible to it either way, so
            // `complete: true` must not be read as "every file was searched".
            "scope": "files named by the code graph, not the whole working tree",
        })
    }
}

/// Convert a [`ScanReport`]'s incompleteness counters into structured honesty
/// caveats so route commands emit the same `honesty` / `walk_incomplete`
/// contract as every other query surface.
pub fn scan_report_caveats(report: &ScanReport) -> crate::honesty::HonestySummary {
    let mut summary = crate::honesty::HonestySummary::default();
    if report.cancelled {
        summary.push(crate::honesty::HonestyCaveat::WalkCap {
            category: crate::honesty::HonestyCategory::CoverageGap,
            count: (report.files_skipped_cancelled > 0).then_some(report.files_skipped_cancelled),
            message: format!(
                "client route scan was cancelled before completion ({} file(s) skipped); \
                 counts are lower bounds",
                report.files_skipped_cancelled
            ),
        });
    }
    if report.files_skipped_budget > 0 {
        summary.push(crate::honesty::HonestyCaveat::WalkCap {
            category: crate::honesty::HonestyCategory::NodeLimit,
            count: Some(report.files_skipped_budget),
            message: format!(
                "client route scan skipped {} file(s) due to the file budget; consumer counts \
                 are lower bounds",
                report.files_skipped_budget
            ),
        });
    }
    if report.files_over_size > 0 {
        summary.push_coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            Some(report.files_over_size),
            format!(
                "client route scan skipped {} file(s) exceeding the file size limit",
                report.files_over_size
            ),
        );
    }
    if report.files_unreadable > 0 {
        summary.push_coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            Some(report.files_unreadable),
            format!(
                "client route scan could not read {} file(s)",
                report.files_unreadable
            ),
        );
    }
    if report.handler_sources_unavailable > 0 {
        summary.push_coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            Some(report.handler_sources_unavailable),
            format!(
                "{} route handler source file(s) were unavailable or exceeded the scan budget",
                report.handler_sources_unavailable
            ),
        );
    }
    if report.sites_dropped_budget > 0 {
        summary.push(crate::honesty::HonestyCaveat::WalkCap {
            category: crate::honesty::HonestyCategory::EdgeCap,
            count: Some(report.sites_dropped_budget),
            message: format!(
                "client route scan dropped {} call site(s) due to the site budget; consumer \
                 counts are lower bounds",
                report.sites_dropped_budget
            ),
        });
    }
    if report.sites_unreadable_shape > 0 {
        summary.push_coverage_gap(
            crate::honesty::HonestyCategory::CoverageGap,
            Some(report.sites_unreadable_shape),
            format!(
                "client route scan found {} call site(s) with dynamic, withheld or unreadable \
                 URL shapes that could not be matched to routes",
                report.sites_unreadable_shape
            ),
        );
    }
    summary
}

fn scan_json_caveats(scan: &Value) -> crate::honesty::HonestySummary {
    let report = ScanReport {
        cancelled: scan["cancelled"].as_bool().unwrap_or(false),
        files_skipped_cancelled: scan["files_skipped_cancelled"].as_u64().unwrap_or(0) as usize,
        files_skipped_budget: scan["files_skipped_budget"].as_u64().unwrap_or(0) as usize,
        files_over_size: scan["files_over_size"].as_u64().unwrap_or(0) as usize,
        files_unreadable: scan["files_unreadable"].as_u64().unwrap_or(0) as usize,
        handler_sources_unavailable: scan["handler_sources_unavailable"].as_u64().unwrap_or(0)
            as usize,
        sites_dropped_budget: scan["sites_dropped_budget"].as_u64().unwrap_or(0) as usize,
        sites_unreadable_shape: scan["sites_unreadable_shape"].as_u64().unwrap_or(0) as usize,
        ..ScanReport::default()
    };
    scan_report_caveats(&report)
}

fn propagate_honesty_from_mapped(mapped: &Value, target: &mut Value) {
    let Some(dst) = target.as_object_mut() else {
        return;
    };
    if let Some(freshness) = mapped.get("source_freshness") {
        dst.insert("source_freshness".to_string(), freshness.clone());
        if let Some(reason) = mapped.get("walk_incomplete") {
            dst.insert("walk_incomplete".to_string(), reason.clone());
        }
        if let Some(honesty) = mapped.get("honesty") {
            dst.insert("honesty".to_string(), honesty.clone());
        }
    } else {
        let scan_summary = scan_json_caveats(&mapped["scan"]);
        crate::honesty::HonestyEnvelope::unverified(
            "route map value has no store handle to verify working-tree freshness",
        )
        .with_summary(scan_summary)
        .apply_to_json(dst);
    }
}

/// Path parameters in every syntax the frameworks spell them.
fn param_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            // Flask and Django, converter included: `<uid>`, `<int:uid>`.
            // **Matched whole** is the load-bearing part: without this
            // alternative the inner `:uid` matches on its own, `<int` survives
            // as a literal segment, and `/api/users/<int:uid>` normalises to
            // `/api/users/<int*>`, which no client path can match.
            //
            // Its position in the alternation is not load-bearing, and an
            // earlier comment here said it was. A match is leftmost by
            // *position* first, and `<` precedes the `:` inside it, so this
            // alternative wins from anywhere in the list — checked by moving
            // it last and re-running
            // `a_flask_converter_normalises_whole_rather_than_from_its_colon`,
            // which still passes.
            r"<[^>]*>",
            r"|:\w+",        // FastAPI
            r"|\{[^}]*\}",   // Express / Spring
            r"|\[[^\]]*\]",  // Next.js dynamic segments
            r"|\$\{[^}]*\}", // JS template-literal fetch URLs
        ))
        .expect("static pattern")
    })
}

/// Rewrite `:id`, `{id}`, `[id]` and `${id}` to a single wildcard.
pub fn normalize_route_path(path: &str) -> String {
    let text = path.replace('\\', "/");
    let text = text.trim();
    let anchored = if text.starts_with('/') {
        text.to_string()
    } else {
        format!("/{}", text.trim_start_matches('/'))
    };
    // `${…}` first: it contains `{…}`, and the inner alternative would match
    // the tail alone and leave a stray `$`.
    param_re().replace_all(&anchored, "*").into_owned()
}

/// A request path without its query string or fragment: `/papers?q=${q}` asks
/// for `/papers`.
fn without_query(path: &str) -> &str {
    path.split(['?', '#']).next().unwrap_or(path)
}

fn segments(path: &str) -> Vec<String> {
    normalize_route_path(without_query(path))
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Segment-wise match after parameter normalisation.
pub fn paths_match(route_path: &str, fetch_path: &str) -> bool {
    let (a, b) = (segments(route_path), segments(fetch_path));
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(&b)
        .all(|(left, right)| left == "*" || right == "*" || left == right)
}

/// Whether a client verb could reach a route declared with this one.
pub fn verbs_compatible(route_verb: &str, fetch_verb: &str) -> bool {
    let rv = if route_verb.is_empty() {
        "ANY".to_string()
    } else {
        route_verb.to_ascii_uppercase()
    };
    let fv = if fetch_verb.is_empty() {
        "GET".to_string()
    } else {
        fetch_verb.to_ascii_uppercase()
    };
    // `ANY` on the client side is a verb the call site did not state as a
    // literal (`method: verb`): it could be any of them.
    if fv == "ANY" || matches!(rv.as_str(), "ANY" | "FILE" | "ROUTE") {
        return true;
    }
    if fv == "GET" && matches!(rv.as_str(), "GET" | "HEAD") {
        return true;
    }
    rv == fv
}

// ---------------------------------------------------------------------------
// Client call sites
// ---------------------------------------------------------------------------

struct SitePatterns {
    ts_return: Regex,
    ts_key: Regex,
}

fn patterns() -> &'static SitePatterns {
    static P: std::sync::OnceLock<SitePatterns> = std::sync::OnceLock::new();
    P.get_or_init(|| SitePatterns {
        ts_return: Regex::new(r"(?s)return\s*\{([^}]+)\}").unwrap(),
        ts_key: Regex::new(r#"['"]?(\w+)['"]?\s*:"#).unwrap(),
    })
}

#[derive(Debug, Clone)]
struct Site {
    path: String,
    line: usize,
    url: String,
    verb: String,
    response_var: String,
    accessed_keys: Vec<String>,
}

impl Site {
    fn to_json(&self) -> Value {
        json!({
            "path": self.path,
            "line": self.line,
            "url": self.url,
            "verb": self.verb,
            "response_var": self.response_var,
            "accessed_keys": self.accessed_keys,
            // Pattern-matched, not parsed. The codebase keeps the two claims
            // apart everywhere else and this is no different: a `fetch` inside
            // a comment or a string is a hit here.
            "evidence": "regex",
        })
    }
}

/// Every file the graph names, in a stable order.
fn graph_files(graph: &Value) -> Vec<String> {
    let mut files: BTreeSet<String> = BTreeSet::new();
    for node in graph["nodes"].as_array().into_iter().flatten() {
        if let Some(path) = node["path"].as_str() {
            if !path.is_empty() {
                files.insert(path.to_string());
            }
        }
    }
    files.into_iter().collect()
}

const SOURCE_BYTES_LIMIT: u64 = 64 * 1024 * 1024;
const HANDLER_BYTES_LIMIT: u64 = 64 * 1024 * 1024;

/// What a live scan found.
struct SiteScan {
    sites: Vec<Site>,
    report: ScanReport,
    sources: BTreeMap<String, String>,
    /// Files that were not searched to the end. A file that is no longer there
    /// is not one of them, because it calls nothing.
    unsearched: BTreeSet<String>,
}

fn scan_sites_for_files(
    root: &Path,
    files: &[String],
    budget: &ScanBudget,
    retain_sources: Option<&BTreeSet<&str>>,
) -> SiteScan {
    let mut report = ScanReport {
        files_eligible: files.len(),
        ..Default::default()
    };
    let mut sites: Vec<Site> = Vec::new();
    let mut sources = BTreeMap::new();
    let mut unsearched = BTreeSet::new();

    for (position, rel) in files.iter().enumerate() {
        if budget.cancel.check().is_err() {
            report.cancelled = true;
            report.files_skipped_cancelled = files.len() - position;
            break;
        }
        if report.files_attempted >= budget.max_files.min(5_000)
            || report.source_bytes_read >= SOURCE_BYTES_LIMIT
        {
            report.files_skipped_budget += 1;
            unsearched.insert(rel.clone());
            continue;
        }
        report.files_attempted += 1;
        let remaining = SOURCE_BYTES_LIMIT - report.source_bytes_read;
        let file_limit = budget.max_file_bytes.min(devmap_extract::MAX_SOURCE_BYTES);
        let text = match devmap_extract::safe_fs::read_repo_source(
            Some(root),
            rel,
            file_limit.min(remaining),
        ) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::FileTooLarge => {
                if remaining < file_limit {
                    report.files_skipped_budget += 1;
                } else {
                    report.files_over_size += 1;
                }
                unsearched.insert(rel.clone());
                continue;
            }
            Err(error) => {
                report.files_unreadable += 1;
                if error.kind() != std::io::ErrorKind::NotFound {
                    unsearched.insert(rel.clone());
                }
                continue;
            }
        };
        report.files_read += 1;
        report.source_bytes_read += text.len() as u64;
        let scanned = devmap_extract::route_sites::scan_file(rel, &text);
        for row in scanned.rows {
            if row.unreadable_count > 0 && row.url.is_empty() {
                report.sites_unreadable_shape += row.unreadable_count;
                if report.unreadable_shape_examples.len() < UNREADABLE_EXAMPLES {
                    report
                        .unreadable_shape_examples
                        .push(format!("{rel}:{}", row.line));
                }
                continue;
            }
            report.sites_found += 1;
            // A withheld URL matches no route, so any route may have this caller.
            if devmap_extract::route_sites::site_url_is_withheld(&row.url) {
                report.sites_unreadable_shape += 1;
            }
            if sites.len() >= budget.max_sites.min(2_000) {
                report.sites_dropped_budget += 1;
                unsearched.insert(rel.clone());
                continue;
            }
            sites.push(Site {
                path: rel.clone(),
                line: row.line,
                url: row.url,
                verb: row.verb,
                response_var: row.response_var,
                accessed_keys: row.accessed_keys,
            });
        }
        if retain_sources.is_none_or(|keep| keep.contains(rel.as_str())) {
            sources.insert(rel.clone(), text);
        }
    }
    SiteScan {
        sites,
        report,
        sources,
        unsearched,
    }
}

fn read_handler_sources(
    root: &Path,
    handler_paths: &BTreeSet<&str>,
    budget: &ScanBudget,
    report: &mut ScanReport,
) -> BTreeMap<String, String> {
    let mut sources = BTreeMap::new();
    let mut remaining = HANDLER_BYTES_LIMIT;
    let file_limit = budget.max_file_bytes.min(devmap_extract::MAX_SOURCE_BYTES);
    for path in handler_paths {
        if budget.cancel.check().is_err() {
            report.cancelled = true;
            break;
        }
        if remaining == 0 {
            break;
        }
        if let Ok(text) =
            devmap_extract::safe_fs::read_repo_source(Some(root), path, file_limit.min(remaining))
        {
            remaining = remaining.saturating_sub(text.len() as u64);
            sources.insert((*path).to_string(), text);
        }
    }
    sources
}

// ---------------------------------------------------------------------------
// The views
// ---------------------------------------------------------------------------

/// A route, as this kernel can see it.
struct RouteRow {
    verb: String,
    path: String,
    handlers: Vec<String>,
    /// The route node this row came from, when one did.
    ///
    /// **One row per declaration, not one per verb and path.** Three files on
    /// this repository declare `GET /health` — a Flask app, an Axum service
    /// and a test fixture — and merging them reported one route served by
    /// `"axum, fastapi/flask"`, which is not a thing that exists. It also lost
    /// the only field that answers "which file serves this": the node's own.
    /// `indexing/graph/api_routes.py` keys on the node for the same reason,
    /// so this is also what makes the two views agree on a row count.
    ///
    /// `None` is the edge-only case — a `routes_to` edge from a generation
    /// older than route nodes — which still groups by verb and path because
    /// that is all such an edge carries.
    node_id: Option<String>,
    /// The declaring file and the line it is declared on, from the node.
    file: Option<String>,
    line: Option<u64>,
    /// The framework the node declared. `None` on an edge-only row, which is
    /// what keeps a null `framework` meaning "not seen" rather than "none".
    framework: Option<String>,
    /// The middleware the route node declared, in run order, or `None` when
    /// the node carries no `middleware` key — no producer ran for its
    /// framework, or the generation predates the field. An edge-only row is
    /// always `None`.
    middleware: Option<Vec<Value>>,
    /// Targets of the `registers` edges leaving this route's node: the
    /// declared middleware the resolver bound to a symbol.
    registered: Vec<String>,
}

/// What the graph could say about routes, so a null field can be read.
#[derive(Debug, Default, Clone, Copy)]
struct RouteProvenance {
    /// Nodes of kind `route` in the graph.
    route_nodes: usize,
    /// Routes recovered from a `routes_to` edge whose source named no route
    /// node — a generation older than route nodes. These have no framework.
    routes_without_a_node: usize,
    /// Route nodes carrying a `middleware` list — routes a middleware
    /// producer ran for. The rest report middleware as unknown.
    routes_with_middleware_producer: usize,
}

/// Split a `routes_to` edge source into its verb and path.
///
/// The source is the route's node id, `"{file}::{VERB} {path}"`. A verb never
/// contains a space or a colon, so the token before the first space is
/// `file::VERB`, and the verb is whatever follows its last `::`. The path is
/// untouched, so one containing `::` cannot confuse this.
///
/// Splitting on the first space alone would read `a.py::POST` as the verb, and
/// `verbs_compatible` matches that against nothing: every route would report
/// zero consumers *in a complete scan*, which is the one answer this module
/// exists never to give.
///
/// A generation written before route nodes carries a bare `"VERB path"`, which
/// has no `::` and comes back unchanged. A source with no space at all
/// declares no verb, and gets an empty one — `verbs_compatible` reads that as
/// `ANY`, rather than inventing a `GET` nobody wrote.
fn split_route_source(source: &str) -> (String, String) {
    let (head, path) = match source.split_once(' ') {
        Some((head, path)) => (head, path),
        None => ("", source),
    };
    let verb = head.rsplit("::").next().unwrap_or(head);
    (verb.to_ascii_uppercase(), path.to_string())
}

/// Read routes off the graph: the route nodes, and the edges that bind them.
///
/// Nodes are the authority — they carry the verb, the path and the framework
/// as the extractor recorded them — and the `routes_to` edges only attach
/// handlers. A route node whose handler never bound therefore still appears,
/// with an empty handler list: "nothing in this index serves it" is an answer,
/// and it used to be indistinguishable from the route not existing.
fn routes_from_graph(graph: &Value) -> (Vec<RouteRow>, RouteProvenance) {
    #[derive(Default)]
    struct Accum {
        handlers: BTreeSet<String>,
        file: Option<String>,
        line: Option<u64>,
        framework: Option<String>,
        middleware: Option<Vec<Value>>,
        registered: BTreeSet<String>,
    }
    // `(path, verb, node id)`. The id is last so rows sort by the HTTP surface
    // first and the declaring node only breaks ties; `None` — the edge-only
    // row — sorts before any node, deterministically (R4).
    type Key = (String, String, Option<String>);
    let mut by_route: BTreeMap<Key, Accum> = BTreeMap::new();
    let mut provenance = RouteProvenance::default();
    // Node id -> the key it owns, so an edge naming a node lands on that
    // node's row rather than on a re-parse of its id.
    let mut keyed_by_node: BTreeMap<&str, Key> = BTreeMap::new();

    for node in graph["nodes"].as_array().into_iter().flatten() {
        if node["kind"].as_str() != Some("route") {
            continue;
        }
        let Some(id) = node["id"].as_str() else {
            continue;
        };
        provenance.route_nodes += 1;
        let extras = &node["extras"];
        // The id is the fallback, not the source of truth: it is the same
        // three fields concatenated, so it can only ever agree.
        let (id_verb, id_path) = split_route_source(id);
        let path = match extras["route"].as_str() {
            Some(path) if !path.is_empty() => path.to_string(),
            _ => id_path,
        };
        let verb = match extras["verb"].as_str() {
            Some(verb) if !verb.is_empty() => verb.to_ascii_uppercase(),
            _ => id_verb,
        };
        let key: Key = (path, verb, Some(id.to_string()));
        let entry = by_route.entry(key.clone()).or_default();
        entry.file = node["path"].as_str().map(str::to_string);
        entry.line = node["line"].as_u64();
        entry.framework = extras["framework"]
            .as_str()
            .filter(|framework| !framework.is_empty())
            .map(str::to_string);
        entry.middleware = extras["middleware"].as_array().cloned();
        if entry.middleware.is_some() {
            provenance.routes_with_middleware_producer += 1;
        }
        keyed_by_node.insert(id, key);
    }

    for edge in graph["edges"].as_array().into_iter().flatten() {
        let Some(source) = edge["source"].as_str() else {
            continue;
        };
        match edge["kind"].as_str() {
            Some("routes_to") => {}
            // A `registers` edge always starts at a route node: the resolver
            // writes one only from `ExtractedRoute::node_id`. One naming no
            // node has no row to attach to and no verb or path of its own.
            Some("registers") => {
                if let (Some(key), Some(target)) =
                    (keyed_by_node.get(source), edge["target"].as_str())
                {
                    if let Some(entry) = by_route.get_mut(key) {
                        entry.registered.insert(target.to_string());
                    }
                }
                continue;
            }
            _ => continue,
        }
        let key = match keyed_by_node.get(source) {
            Some(key) => key.clone(),
            None => {
                let (verb, path) = split_route_source(source);
                let key: Key = (path, verb, None);
                // Counted once per route, not once per handler edge.
                if !by_route.contains_key(&key) {
                    provenance.routes_without_a_node += 1;
                }
                key
            }
        };
        let entry = by_route.entry(key).or_default();
        if let Some(target) = edge["target"].as_str() {
            entry.handlers.insert(target.to_string());
        }
    }

    let rows = by_route
        .into_iter()
        .map(|((path, verb, node_id), accum)| RouteRow {
            verb,
            path,
            handlers: accum.handlers.into_iter().collect(),
            node_id,
            file: accum.file,
            line: accum.line,
            framework: accum.framework,
            middleware: accum.middleware,
            registered: accum.registered.into_iter().collect(),
        })
        .collect();
    (rows, provenance)
}

/// One declared middleware entry, with the symbol it bound to if it bound.
///
/// `resolution` says which of four things the entry is, because each licenses
/// a different conclusion: `id` (a `registers` edge names the symbol),
/// `ambiguous` (two edges could be this entry), `unbound` (it names a symbol
/// and no edge was written — an external package or a name the resolver could
/// not place; the unresolved ledger says which), and `anonymous` (an inline
/// function, which names nothing and needs no binding).
fn resolve_middleware(
    entry: &Value,
    registered: &[String],
    by_id: &BTreeMap<String, Value>,
) -> Value {
    let mut out = entry.clone();
    let name = entry["name"].as_str().unwrap_or_default();
    let resolution = if name.is_empty() {
        json!({"resolution": "anonymous"})
    } else {
        // The resolver writes the target as `qualified_for(file, name)`, so
        // the name is the id's final segment after `::` — or after `.` for a
        // method, which `qualified_for` spells `Type.name`.
        let matches: Vec<&String> = registered
            .iter()
            .filter(|id| {
                let tail = id.rsplit("::").next().unwrap_or(id);
                tail == name || tail.rsplit('.').next() == Some(name)
            })
            .collect();
        match matches.as_slice() {
            [id] => match by_id.get(id.as_str()) {
                Some(node) => json!({
                    "resolution": "id", "id": node["id"], "path": node["path"],
                    "line": node["line"], "kind": node["kind"],
                }),
                None => json!({"resolution": "id", "id": id}),
            },
            [] => json!({"resolution": "unbound"}),
            many => json!({"resolution": "ambiguous", "candidates": many}),
        }
    };
    if let (Some(object), Some(extra)) = (out.as_object_mut(), resolution.as_object()) {
        object.insert("symbol".to_string(), Value::Object(extra.clone()));
    }
    out
}

/// Index nodes by id and by bare name, since a `routes_to` target is the
/// handler's *name* and node ids are qualified.
fn node_index(graph: &Value) -> (BTreeMap<String, Value>, BTreeMap<String, Vec<Value>>) {
    let mut by_id = BTreeMap::new();
    let mut by_name: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for node in graph["nodes"].as_array().into_iter().flatten() {
        if let Some(id) = node["id"].as_str() {
            by_id.insert(id.to_string(), node.clone());
        }
        if let Some(name) = node["name"].as_str() {
            by_name
                .entry(name.to_string())
                .or_default()
                .push(node.clone());
        }
    }
    (by_id, by_name)
}

/// Resolve a handler reference to the node it names.
///
/// Ambiguity is reported, never resolved by taking the first: two functions
/// named `handler` in different files are two different answers, and picking
/// one silently attributes a route to a file that may not serve it.
fn resolve_handler(
    reference: &str,
    by_id: &BTreeMap<String, Value>,
    by_name: &BTreeMap<String, Vec<Value>>,
) -> Value {
    if let Some(node) = by_id.get(reference) {
        return json!({
            "id": node["id"], "path": node["path"], "name": node["name"],
            "line": node["line"], "end_line": node["end_line"], "kind": node["kind"], "resolution": "id",
        });
    }
    match by_name.get(reference).map(Vec::as_slice) {
        Some([node]) => json!({
            "id": node["id"], "path": node["path"], "name": node["name"],
            "line": node["line"], "end_line": node["end_line"], "kind": node["kind"], "resolution": "name",
        }),
        Some(many) if many.len() > 1 => json!({
            "id": reference,
            "resolution": "ambiguous",
            "candidates": many.iter().filter_map(|n| n["id"].as_str()).collect::<Vec<_>>(),
        }),
        _ => json!({ "id": reference, "resolution": "unresolved" }),
    }
}

/// The 0-based half-open line range a handler declares, or `None` when the
/// graph does not give both bounds in a form that can be trusted.
///
/// The graph writes `line: 0, end_line: 0` for a node whose span could not be
/// resolved (and for file nodes), and an old node may carry a `line` with no
/// `end_line`. Neither names a region, so neither borrows a guessed window: a
/// handler read over the wrong lines reports another function's keys as its
/// own. An end before the start, or past the end of the source (a stale
/// index), is equally untrustworthy.
fn handler_span(line_count: usize, handler: &Value) -> Option<(usize, usize)> {
    let bound = |field: &str| {
        handler[field]
            .as_u64()
            .and_then(|line| usize::try_from(line).ok())
    };
    let (start, end) = (bound("line")?, bound("end_line")?);
    (start >= 1 && end >= start && end <= line_count).then(|| (start - 1, end))
}

/// Keys a Python handler returns in a `return {...}` literal.
///
/// Pattern-based, over the handler's own line range rather than the whole file:
/// the Python re-parses the entire module per handler, and its fallback when
/// the name does not match is to accept any function whose span contains the
/// line — which for a nested function is the enclosing one.
///
/// `None` means the handler's span is unknown, which is not "returns no keys":
/// the caller must report the keys as unavailable, or every consumer key would
/// read as missing from the handler. A handler in a secret file is answered
/// the same way: its keys are read from the source by pattern, which also
/// matches inside a string.
fn handler_return_keys(text: &str, handler: &Value) -> Option<Vec<String>> {
    let path = handler["path"].as_str().unwrap_or("");
    if devmap_extract::secret::is_secret_path(path) {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let (start, end) = handler_span(lines.len(), handler)?;
    let chunk = lines[start..end].join("\n");

    let pat = patterns();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for caps in pat.ts_return.captures_iter(&chunk) {
        for key in pat.ts_key.captures_iter(&caps[1]) {
            keys.insert(key[1].to_string());
        }
    }
    Some(keys.into_iter().collect())
}

/// Routes, their handlers and the clients that call them.
pub fn route_map(root: &Path, graph: &Value, budget: &ScanBudget) -> Value {
    route_map_for_change(root, graph, budget, &BTreeSet::new()).0
}

/// [`route_map`] for a check of the `changed` files, and the files that it did
/// not search to the end.
///
/// The changed files are read first and the files that hold a handler next, so
/// that a budget which runs out cuts files that the change does not concern.
pub fn route_map_for_change(
    root: &Path,
    graph: &Value,
    budget: &ScanBudget,
    changed: &BTreeSet<String>,
) -> (Value, BTreeSet<String>) {
    let (by_id, by_name) = node_index(graph);
    let mut files = graph_files(graph);
    if !changed.is_empty() {
        let handlers: BTreeSet<String> = routes_from_graph(graph)
            .0
            .iter()
            .flat_map(|row| &row.handlers)
            .filter_map(|handler| {
                let node = resolve_handler(handler, &by_id, &by_name);
                node["path"].as_str().map(str::to_string)
            })
            .collect();
        // Stable, so that the files of each group stay in the order of their names.
        files.sort_by_key(|file| (!changed.contains(file), !handlers.contains(file)));
    }
    let SiteScan {
        mut sites,
        mut report,
        sources,
        unsearched,
    } = scan_sites_for_files(root, &files, budget, None);
    // The order of reading decides what a budget cuts, not how clients are listed.
    sites.sort_by(|a, b| a.path.cmp(&b.path));
    let mut handler_bytes_remaining = HANDLER_BYTES_LIMIT;
    let mut handler_cache = BTreeMap::new();
    let (rows, provenance) = routes_from_graph(graph);

    let mut routes = Vec::new();
    for row in &rows {
        let handlers: Vec<Value> = row
            .handlers
            .iter()
            .map(|h| resolve_handler(h, &by_id, &by_name))
            .collect();
        let mut handler_keys: BTreeSet<String> = BTreeSet::new();
        let mut handler_keys_available = !handlers.is_empty();
        for handler in &handlers {
            let path = handler["path"].as_str().unwrap_or("");
            let key = (path, handler["line"].as_u64(), handler["end_line"].as_u64());
            let keys = handler_cache
                .entry((key.0.to_string(), key.1, key.2))
                .or_insert_with(|| {
                    let source = sources.get(path)?;
                    if source.len() as u64 > handler_bytes_remaining {
                        return None;
                    }
                    handler_bytes_remaining -= source.len() as u64;
                    handler_return_keys(source, handler)
                });
            match keys {
                Some(keys) => handler_keys.extend(keys.iter().cloned()),
                None => {
                    handler_keys_available = false;
                    report.handler_sources_unavailable += 1;
                }
            }
        }
        let consumers: Vec<Value> = sites
            .iter()
            .filter(|site| !devmap_extract::route_sites::site_url_is_withheld(&site.url))
            .filter(|site| paths_match(&row.path, &site.url))
            .filter(|site| verbs_compatible(&row.verb, &site.verb))
            .map(Site::to_json)
            .collect();

        routes.push(json!({
            // The node's id when a node declared this route, so two files
            // serving the same verb and path are two identifiable rows rather
            // than one id naming both. `indexing/graph/api_routes.py` writes
            // the same id.
            "id": match &row.node_id {
                Some(id) => id.clone(),
                None => format!("{} {}", row.verb, row.path).trim().to_string(),
            },
            "path": row.path,
            "normalized_path": normalize_route_path(&row.path),
            "verb": if row.verb.is_empty() { "ANY" } else { &row.verb },
            // Where it is declared, from the node. Null on an edge-only row,
            // which carries no file — not `""`, which names the root.
            "file": match &row.file {
                Some(file) => Value::String(file.clone()),
                None => Value::Null,
            },
            "line": match row.line {
                Some(line) => Value::from(line),
                None => Value::Null,
            },
            "handlers": handlers,
            "handler_keys": if handler_keys_available { json!(handler_keys.into_iter().collect::<Vec<_>>()) } else { Value::Null },
            "handler_keys_available": handler_keys_available,
            "consumers": consumers,
            // Absent by name when absent. A null `framework` means no route
            // node declared one — an edge-only route out of a generation older
            // than route nodes — and never "this route has no framework".
            // `middleware` follows the same rule: null when no producer ran
            // for this route, `[]` when one ran and found none.
            "framework": match &row.framework {
                Some(framework) => Value::String(framework.clone()),
                None => Value::Null,
            },
            "middleware": match &row.middleware {
                Some(entries) => Value::Array(
                    entries
                        .iter()
                        .map(|entry| resolve_middleware(entry, &row.registered, &by_id))
                        .collect(),
                ),
                None => Value::Null,
            },
        }));
    }

    let mut out = json!({
        "routes": routes,
        "count": rows.len(),
        "scan": report.to_json(),
        "capabilities": {
            // Both numbers, not one flag. A graph can hold route nodes and
            // still carry edge-only routes beside them, and a reader looking
            // at a null `framework` has to be able to tell which of the two it
            // is looking at.
            "framework_available": provenance.route_nodes > 0,
            "route_nodes": provenance.route_nodes,
            "routes_without_a_route_node": provenance.routes_without_a_node,
            // True only when a producer ran for at least one route here, and
            // never a global claim: `routes_with_middleware` says how many,
            // and every other route's `middleware` is null.
            "middleware_available": provenance.routes_with_middleware_producer > 0,
            "routes_with_middleware": provenance.routes_with_middleware_producer,
            "routes_without_middleware_producer": rows.len()
                - provenance.routes_with_middleware_producer,
            "reason": "framework is read from the route node the graph carries; a route \
    recovered from a routes_to edge with no such node has none, and every store carries \
    those until its next build. middleware is read from the route node too, and only Express \
    and Go routers have a producer: a Flask, FastAPI, Django or Axum route reports null \
    middleware, which means not examined, never none. A named entry binds through a \
    `registers` edge; `symbol.resolution` says when it did not",
        },
    });
    if let Some(map) = out.as_object_mut() {
        crate::honesty::HonestyEnvelope::unverified(
            "in-memory graph value has no store handle to verify working-tree freshness",
        )
        .with_summary(scan_report_caveats(&report))
        .apply_to_json(map);
    }
    (out, unsearched)
}

/// Keep only routes matching `filter`, leaving the scan report intact.
///
/// `count` stays the number of routes the graph holds and `shown` becomes
/// what the filter kept: overwriting `count` would make a filtered view read
/// as the whole surface. The predicate is [`route_matches_filter`], the one
/// `shape-check` and `api-impact` already match by, so the three views agree
/// on which routes a filter names.
pub fn retain_matching_routes(mapped: &mut Value, filter: &str) {
    let kept: Vec<Value> = mapped["routes"]
        .as_array()
        .map(|routes| {
            routes
                .iter()
                .filter(|route| route_matches_filter(route, filter))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    mapped["shown"] = json!(kept.len());
    mapped["routes"] = Value::Array(kept);
}

/// Trim the route list to a token budget, in order, and say what was cut.
///
/// A route carries its consumers and their accessed keys, so one route on a
/// large repository can be kilobytes; an answer an agent's context cannot
/// hold is not an answer. `total` is what the list held before the cut (after
/// any filter), `shown` what fits, and `truncated` is set whenever they
/// differ. Charged at [`crate::BYTES_PER_TOKEN`], like every other surface.
pub fn budget_routes(mapped: &mut Value, token_budget: u32) {
    let routes = mapped["routes"].as_array().cloned().unwrap_or_default();
    let total = routes.len();
    let mut spent = 0u64;
    let mut kept = Vec::new();
    for route in routes {
        let cost = (route.to_string().len() as u64).div_ceil(u64::from(crate::BYTES_PER_TOKEN));
        if spent + cost > u64::from(token_budget) {
            break;
        }
        spent += cost;
        kept.push(route);
    }
    mapped["shown"] = json!(kept.len());
    mapped["hidden"] = json!(total - kept.len());
    mapped["total"] = json!(total);
    mapped["truncated"] = json!(kept.len() < total);
    mapped["tokens_used"] = json!(spent);
    mapped["routes"] = Value::Array(kept);
}

fn route_matches_filter(route: &Value, filter: &str) -> bool {
    let query = filter.trim();
    if query.is_empty() {
        return true;
    }
    let path = route["path"].as_str().unwrap_or("");
    let id = route["id"].as_str().unwrap_or("");
    if path.contains(query) || id.contains(query) {
        return true;
    }
    if route["normalized_path"].as_str() == Some(normalize_route_path(query).as_str()) {
        return true;
    }
    paths_match(path, query)
}

/// Whether the graph holds a route at all. Reads no source file.
pub fn graph_has_routes(graph: &Value) -> bool {
    !routes_from_graph(graph).0.is_empty()
}

/// Compare what a handler returns against what its callers read.
pub fn shape_check(
    root: &Path,
    graph: &Value,
    budget: &ScanBudget,
    route_filter: Option<&str>,
) -> Value {
    let (rows, _) = routes_from_graph(graph);
    let has_match = match route_filter {
        Some(filter) => rows.iter().any(|row| route_row_matches_filter(row, filter)),
        None => !rows.is_empty(),
    };
    if !has_match {
        return json!({
            "checks": [],
            "mismatch_count": 0,
            "mismatches": [],
            "scan": ScanReport::default().to_json(),
        });
    }
    let mapped = route_map(root, graph, budget);
    shape_check_over(&mapped, route_filter)
}

/// The comparison, over an existing map.
///
/// Split out because `api_impact` needs both views and the Python recomputes
/// the whole tree scan for each — `api_impact` calls `route_map`, then
/// `shape_check`, which calls `route_map` again.
pub fn shape_check_over(mapped: &Value, route_filter: Option<&str>) -> Value {
    let scan_complete = mapped["scan"]["complete"].as_bool().unwrap_or(false);
    let mut checks = Vec::new();

    for route in mapped["routes"].as_array().into_iter().flatten() {
        if let Some(filter) = route_filter {
            if !route_matches_filter(route, filter) {
                continue;
            }
        }
        let handler_keys: BTreeSet<String> = route["handler_keys"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| k.as_str().map(str::to_string))
            .collect();
        let mut consumer_keys: BTreeSet<String> = BTreeSet::new();
        let consumers = route["consumers"].as_array().map(Vec::len).unwrap_or(0);
        for consumer in route["consumers"].as_array().into_iter().flatten() {
            for key in consumer["accessed_keys"].as_array().into_iter().flatten() {
                if let Some(key) = key.as_str() {
                    consumer_keys.insert(key.to_string());
                }
            }
        }

        let available = route["handler_keys_available"].as_bool().unwrap_or(false);
        let missing: Vec<&String> = if available {
            consumer_keys.difference(&handler_keys).collect()
        } else {
            Vec::new()
        };
        let unused: Vec<&String> = if available {
            handler_keys.difference(&consumer_keys).collect()
        } else {
            Vec::new()
        };
        // A mismatch is a positive finding and needs both sides actually read.
        // With no consumer keys there is nothing to compare, and with an
        // incomplete scan the consumer side is a lower bound — neither is a
        // clean bill of health, so neither reports one.
        let verdict = if !available {
            "handler_source_unavailable"
        } else if consumer_keys.is_empty() {
            "no_consumer_keys"
        } else if !missing.is_empty() {
            "mismatch"
        } else if scan_complete {
            "agrees"
        } else {
            "agrees_on_what_was_scanned"
        };

        checks.push(json!({
            "route": route["path"],
            "verb": route["verb"],
            "route_id": route["id"],
            "handler_keys": route["handler_keys"],
            "handler_keys_available": available,
            "consumer_keys": consumer_keys.iter().collect::<Vec<_>>(),
            "missing_in_handler": missing,
            "unused_by_consumers": unused,
            "mismatch": verdict == "mismatch",
            "verdict": verdict,
            "consumer_count": consumers,
        }));
    }

    let mismatches: Vec<Value> = checks
        .iter()
        .filter(|c| c["mismatch"] == json!(true))
        .cloned()
        .collect();
    let mut out = json!({
        "checks": checks,
        "mismatch_count": mismatches.len(),
        "mismatches": mismatches,
        "scan": mapped["scan"],
    });
    if let Some(state) = mapped
        .get("index_state")
        .and_then(Value::as_str)
        .filter(|s| *s != devmap_store::IndexState::Ready.as_str())
    {
        out["index_state"] = json!(state);
        if let Some(rec) = mapped.get("recovery_action").filter(|v| v.is_object()) {
            out["recovery_action"] = rec.clone();
        }
    }
    propagate_honesty_from_mapped(mapped, &mut out);
    out
}

fn strip_http_verb(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((first, rest)) = trimmed.split_once(char::is_whitespace) {
        if matches!(
            first.to_ascii_uppercase().as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" | "ANY"
        ) {
            return rest.trim();
        }
    }
    trimmed
}

fn close_route_names(mapped: &Value, target: &str) -> Vec<String> {
    let target_trimmed = target.trim();
    if target_trimmed.is_empty() {
        return Vec::new();
    }
    let target_norm = normalize_route_path(strip_http_verb(target_trimmed)).to_lowercase();
    let target_segs: Vec<&str> = target_norm.split('/').filter(|s| !s.is_empty()).collect();
    let target_last = target_segs.last().copied().unwrap_or("");
    let target_lower = target_trimmed.to_lowercase();

    let mut best: std::collections::BTreeMap<String, u32> = std::collections::BTreeMap::new();
    for route in mapped["routes"].as_array().into_iter().flatten() {
        let label = route["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| route["path"].as_str().filter(|s| !s.is_empty()));
        let Some(label) = label else {
            continue;
        };
        let path_norm = route["normalized_path"]
            .as_str()
            .map(str::to_lowercase)
            .unwrap_or_else(|| {
                normalize_route_path(route["path"].as_str().unwrap_or("")).to_lowercase()
            });
        let label_lower = label.to_lowercase();
        let cand_segs: Vec<&str> = path_norm.split('/').filter(|s| !s.is_empty()).collect();
        let cand_last = cand_segs.last().copied().unwrap_or("");

        let mut score = 0u32;
        if !target_norm.is_empty() && path_norm == target_norm {
            score = 1000;
        } else if !target_norm.is_empty()
            && (path_norm.starts_with(&target_norm)
                || target_norm.starts_with(&path_norm)
                || label_lower.contains(&target_lower))
        {
            score = 800;
        } else if !target_norm.is_empty()
            && (path_norm.contains(&target_norm) || target_norm.contains(&path_norm))
        {
            score = 650;
        } else {
            if !target_last.is_empty() && !cand_last.is_empty() {
                if cand_last == target_last {
                    score = score.max(600);
                } else if cand_last.starts_with(target_last) || target_last.starts_with(cand_last) {
                    score = score.max(500);
                } else if let Some(d) = crate::engine::traversal::bounded_levenshtein(
                    cand_last,
                    target_last,
                    (target_last.chars().count() / 3).clamp(1, 3),
                ) {
                    score = score.max(450u32.saturating_sub((d as u32) * 80));
                }
            }
            if let Some(d) = crate::engine::traversal::bounded_levenshtein(
                &path_norm,
                &target_norm,
                (target_norm.chars().count() / 3).clamp(1, 3),
            ) {
                score = score.max(550u32.saturating_sub((d as u32) * 80));
            }
            let shared = target_segs
                .iter()
                .filter(|seg| cand_segs.contains(seg))
                .count();
            if shared > 0 {
                score = score.max(200 + (shared as u32).min(5) * 60);
            }
        }
        if score > 0 {
            let penalty =
                u32::try_from(path_norm.len().abs_diff(target_norm.len()).min(40)).unwrap_or(40);
            let final_score = score.saturating_sub(penalty);
            best.entry(label.to_string())
                .and_modify(|s| *s = (*s).max(final_score))
                .or_insert(final_score);
        }
    }

    let mut ranked: Vec<(u32, String)> = best.into_iter().map(|(k, v)| (v, k)).collect();
    ranked.sort_by(|(sa, la), (sb, lb)| sb.cmp(sa).then_with(|| la.cmp(lb)));
    ranked.into_iter().take(3).map(|(_, l)| l).collect()
}

/// What one route change reaches: its callers, its shape, and a risk band.
pub fn api_impact(root: &Path, graph: &Value, budget: &ScanBudget, target: &str) -> Value {
    api_impact_with_analysis(root, graph, budget, target, None, None)
}

/// [`api_impact`] over a stacked worktree's merged graph.
///
/// The graph value carries no analysis status, so the lane's is read here: the
/// base generation's on a lane with no delta, and the coverage recomputed over
/// the merged base and delta extractions on a dirty one, the same status
/// `dead` reports there. A partial, timed-out or unreadable analysis is
/// stamped on the answer and keeps a zero-consumer route from reading
/// `none_observed`, the same as [`api_impact_from_store`]. An unreadable
/// status degrades to the caveat; it never fails the answer.
///
/// Edits the delta has not ingested are not in the graph at all, so they
/// withhold `none_observed` too. They are named in `risk_reason` only: the
/// lane's own `walk_incomplete`, attached by every lane exit, already
/// discloses them.
pub fn api_impact_from_stacked(
    root: &Path,
    stacked: &crate::StackedStore,
    graph: &Value,
    budget: &ScanBudget,
    target: &str,
) -> Value {
    let analysis = stacked
        .merged_analysis_disclosure(&budget.cancel)
        .ok()
        .flatten();
    let caveat = crate::honesty::analysis_status_caveat(analysis.as_ref());
    let unsynced = match stacked.unsynced_paths() {
        Ok(paths) if paths.is_empty() => None,
        Ok(paths) => Some(format!(
            "{} edited file(s) are not in the stacked delta yet",
            paths.len()
        )),
        Err(err) => Some(format!(
            "cannot tell whether the stacked delta is current ({err})"
        )),
    };
    api_impact_with_analysis(
        root,
        graph,
        budget,
        target,
        caveat.as_ref(),
        unsynced.as_deref(),
    )
}

/// `lane_gap` is a reason the graph itself is behind the tree (a stacked
/// lane's unsynced edits). It bands risk like `analysis_caveat` does, and is
/// not stamped: its owner discloses it.
fn api_impact_with_analysis(
    root: &Path,
    graph: &Value,
    budget: &ScanBudget,
    target: &str,
    analysis_caveat: Option<&crate::honesty::HonestyCaveat>,
    lane_gap: Option<&str>,
) -> Value {
    let (rows, _) = routes_from_graph(graph);
    if !rows.iter().any(|row| route_row_matches_filter(row, target)) {
        // No route can match, so no client scan is needed; the miss still
        // names the close routes (from every row) like a scanned miss does.
        let mut miss = api_impact_miss(
            target,
            &route_rows_for_hints(&rows),
            ScanReport::default().to_json(),
        );
        if let Some(map) = miss.as_object_mut() {
            let mut envelope = crate::honesty::HonestyEnvelope::unverified(
                "in-memory graph value has no store handle to verify working-tree freshness",
            );
            if let Some(caveat) = analysis_caveat {
                envelope.push_caveat(caveat.clone());
            }
            envelope.apply_to_json(map);
        }
        return miss;
    }
    // One tree scan, not the Python's four.
    let mapped = route_map(root, graph, budget);
    let corpus_incomplete = devmap_analyze::combine_reasons(
        analysis_caveat.map(|caveat| caveat.message().to_string()),
        lane_gap.map(str::to_string),
    );
    let mut out = api_impact_over(&mapped, target, corpus_incomplete.as_deref());
    // `route_map` over a bare graph cannot know the analysis status, so its
    // envelope does not carry this caveat yet.
    if let Some(caveat) = analysis_caveat {
        push_caveat_onto_json(&mut out, caveat);
    }
    out
}

/// Append one caveat to an answer that already carries a stamped envelope,
/// keeping `walk_incomplete` derived from the whole summary.
fn push_caveat_onto_json(target: &mut Value, caveat: &crate::honesty::HonestyCaveat) {
    let Some(map) = target.as_object_mut() else {
        return;
    };
    let mut summary: crate::honesty::HonestySummary = map
        .get("honesty")
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    summary.push(caveat.clone());
    if let Some(reason) = summary.legacy_walk_incomplete() {
        map.insert("walk_incomplete".to_string(), Value::String(reason));
    }
    if let Ok(value) = serde_json::to_value(&summary) {
        map.insert("honesty".to_string(), value);
    }
}

/// [`api_impact`] over an existing map, for a caller asking about many routes:
/// each `api_impact` call scans the whole tree.
///
/// `corpus_incomplete` is why the corpus `mapped` was built from cannot
/// support an absence claim (its analysis was partial, timed out or
/// unreadable, or a lane's edits are not in it), or `None` when it can or the
/// caller has no store to ask.
pub fn api_impact_over(mapped: &Value, target: &str, corpus_incomplete: Option<&str>) -> Value {
    let matched: Vec<&Value> = mapped["routes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| route_matches_filter(r, target))
        .collect();

    let Some(route) = matched
        .iter()
        .find(|r| r["path"].as_str() == Some(target) || r["id"].as_str() == Some(target))
        .or(matched.first())
    else {
        let all_routes = mapped["routes"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut miss = api_impact_miss(target, all_routes, mapped["scan"].clone());
        propagate_honesty_from_mapped(mapped, &mut miss);
        return miss;
    };

    let shape = shape_check_over(mapped, route["path"].as_str().or(Some(target)));
    let route_shape = shape["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|c| c["route_id"] == route["id"])
        .cloned();
    let mismatches: Vec<Value> = route_shape
        .iter()
        .filter(|c| c["mismatch"] == json!(true))
        .cloned()
        .collect();

    let consumers = route["consumers"].as_array().cloned().unwrap_or_default();
    let scan_complete = mapped["scan"]["complete"].as_bool().unwrap_or(false);
    let (risk, reason) = if route["handler_keys_available"] != true {
        (
            "unknown",
            "handler source was unavailable or exceeded the analysis budget; absence here is not evidence of no caller or no response keys".to_string(),
        )
    } else {
        risk_band(
            consumers.len(),
            mismatches.len(),
            scan_complete,
            corpus_incomplete,
        )
    };

    let mut out = json!({
        "route": route["path"],
        "route_id": route["id"],
        "verb": route["verb"],
        "found": true,
        "matched_routes": matched.len(),
        "handlers": route["handlers"],
        "handler_keys": route["handler_keys"],
        "consumers": consumers,
        "middleware": route["middleware"],
        "shape_mismatches": mismatches,
        "risk": risk,
        "risk_reason": reason,
        "scan": mapped["scan"],
    });
    if let Some(state) = mapped
        .get("index_state")
        .and_then(Value::as_str)
        .filter(|s| *s != devmap_store::IndexState::Ready.as_str())
    {
        out["index_state"] = json!(state);
        if let Some(rec) = mapped.get("recovery_action").filter(|v| v.is_object()) {
            out["recovery_action"] = rec.clone();
        }
    }
    propagate_honesty_from_mapped(mapped, &mut out);
    out
}

/// The `api_impact` answer for a target no route matches, with the close
/// routes and the recovery hint drawn from `all_routes` (every indexed route,
/// not only the filtered ones, or there is nothing to suggest).
fn api_impact_miss(target: &str, all_routes: &[Value], scan: Value) -> Value {
    let close = close_route_names(&json!({ "routes": all_routes }), target);
    let risk_reason = if close.is_empty() {
        format!("no route matched {target:?}. Run devmap_routes to list indexed routes.")
    } else {
        format!(
            "no route matched {target:?}. Close routes: {}. Run devmap_routes to list indexed routes.",
            close.join(", ")
        )
    };
    let suggestions = crate::recovery::suggest_routes(all_routes, target);
    let recovery = crate::recovery::route_not_found_hint(target, suggestions);
    json!({
        "route": target,
        "found": false,
        "consumers": [],
        "shape_mismatches": [],
        "risk": "unknown",
        // Not "none": the kernel knows of no route by this name, which is a
        // different fact from a route that nothing calls.
        "risk_reason": risk_reason,
        "scan": scan,
        "recovery": recovery,
    })
}

/// The fields of each route row the miss hints read, without a client scan.
fn route_rows_for_hints(rows: &[RouteRow]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            json!({
                "id": route_row_id(row),
                "path": row.path,
                "normalized_path": normalize_route_path(&row.path),
            })
        })
        .collect()
}

fn route_row_id(row: &RouteRow) -> String {
    match &row.node_id {
        Some(id) => id.clone(),
        None => format!("{} {}", row.verb, row.path).trim().to_string(),
    }
}

fn route_row_matches_filter(row: &RouteRow, filter: &str) -> bool {
    let query = filter.trim();
    if query.is_empty() {
        return true;
    }
    let id = route_row_id(row);
    if row.path.contains(query) || id.contains(query) {
        return true;
    }
    if normalize_route_path(&row.path) == normalize_route_path(query) {
        return true;
    }
    paths_match(&row.path, query)
}

type LineIndexCache = BTreeMap<String, Option<devmap_extract::model::LineIndex>>;
type ResolvedSymbolMaps = (BTreeMap<String, Value>, BTreeMap<String, Vec<Value>>);

fn cached_line_index<'a>(
    root: &Path,
    rel: &str,
    content_hash: u64,
    cache: &'a mut LineIndexCache,
) -> Option<&'a devmap_extract::model::LineIndex> {
    if !cache.contains_key(rel) {
        let index = devmap_extract::safe_fs::read_repo_source(
            Some(root),
            rel,
            devmap_extract::MAX_SOURCE_BYTES,
        )
        .ok()
        .filter(|text| devmap_extract::source_identity(text) == content_hash)
        .map(|text| devmap_extract::model::LineIndex::new(&text));
        cache.insert(rel.to_string(), index);
    }
    cache.get(rel).and_then(Option::as_ref)
}

fn routes_from_store(
    root: &Path,
    store: &devmap_store::Store,
    cancel: &Cancel,
) -> anyhow::Result<(Vec<RouteRow>, RouteProvenance, LineIndexCache)> {
    #[derive(Default)]
    struct Accum {
        handlers: BTreeSet<String>,
        file: Option<String>,
        line: Option<u64>,
        framework: Option<String>,
        middleware: Option<Vec<Value>>,
        registered: BTreeSet<String>,
    }
    type Key = (String, String, Option<String>);
    let mut by_route: BTreeMap<Key, Accum> = BTreeMap::new();
    let mut provenance = RouteProvenance::default();
    let mut keyed_by_node: BTreeMap<String, Key> = BTreeMap::new();
    let mut line_cache: BTreeMap<String, Option<devmap_extract::model::LineIndex>> =
        BTreeMap::new();

    let raw_routes = store
        .latest_routes_until(&mut || cancel.check().is_err())?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
    let mut seen_node_ids: BTreeSet<String> = BTreeSet::new();

    for (idx, route) in raw_routes.into_iter().enumerate() {
        cancel.check_every(idx + 1)?;
        if !seen_node_ids.insert(route.node_id.clone()) {
            // Same method and path declared twice in one file: first wins,
            // matching `code_graph.rs`.
            continue;
        }
        provenance.route_nodes += 1;
        let (id_verb, id_path) = split_route_source(&route.node_id);
        let path = if !route.path_pattern.is_empty() {
            route.path_pattern
        } else {
            id_path
        };
        let verb = if !route.http_method.is_empty() {
            route.http_method.to_ascii_uppercase()
        } else {
            id_verb
        };
        let span = devmap_extract::model::Span {
            start_byte: route.span_start,
            end_byte: route.span_end,
        };
        let line = cached_line_index(root, &route.path, route.content_hash, &mut line_cache)
            .map(|lines| crate::engine::byte_span_to_line_range_in(lines, &span).0 as u64)
            .unwrap_or(0);
        let middleware = route
            .middleware_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<Value>>(raw).ok());
        let key: Key = (path, verb, Some(route.node_id.clone()));
        let entry = by_route.entry(key.clone()).or_default();
        entry.file = Some(route.path);
        entry.line = Some(line);
        entry.framework = (!route.framework.is_empty()).then_some(route.framework);
        if middleware.is_some() {
            provenance.routes_with_middleware_producer += 1;
        }
        entry.middleware = middleware;
        keyed_by_node.insert(route.node_id, key);
    }

    let route_edges = store
        .latest_edges_by_kinds_until(
            &[
                devmap_extract::model::EdgeKind::HandlesRoute,
                devmap_extract::model::EdgeKind::Registers,
            ],
            &mut || cancel.check().is_err(),
        )?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;
    for (idx, (source, target, kind)) in route_edges.into_iter().enumerate() {
        cancel.check_every(idx + 1)?;
        match kind {
            devmap_extract::model::EdgeKind::HandlesRoute => {
                let key = match keyed_by_node.get(&source) {
                    Some(key) => key.clone(),
                    None => {
                        let (verb, path) = split_route_source(&source);
                        let key: Key = (path, verb, None);
                        if !by_route.contains_key(&key) {
                            provenance.routes_without_a_node += 1;
                        }
                        key
                    }
                };
                by_route.entry(key).or_default().handlers.insert(target);
            }
            devmap_extract::model::EdgeKind::Registers => {
                if let Some(key) = keyed_by_node.get(&source) {
                    if let Some(entry) = by_route.get_mut(key) {
                        entry.registered.insert(target);
                    }
                }
            }
            _ => {}
        }
    }

    let rows = by_route
        .into_iter()
        .map(|((path, verb, node_id), accum)| RouteRow {
            verb,
            path,
            handlers: accum.handlers.into_iter().collect(),
            node_id,
            file: accum.file,
            line: accum.line,
            framework: accum.framework,
            middleware: accum.middleware,
            registered: accum.registered.into_iter().collect(),
        })
        .collect();
    Ok((rows, provenance, line_cache))
}

fn resolve_store_symbols(
    root: &Path,
    store: &devmap_store::Store,
    rows: &[&RouteRow],
    line_cache: &mut LineIndexCache,
    cancel: &Cancel,
) -> anyhow::Result<ResolvedSymbolMaps> {
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let mut names: BTreeSet<String> = BTreeSet::new();
    for row in rows {
        for h in &row.handlers {
            ids.insert(h.clone());
            names.insert(h.clone());
        }
        for reg in &row.registered {
            ids.insert(reg.clone());
        }
    }
    let matched = store
        .latest_symbols_by_ids_or_names_until(&ids, &names, &mut || cancel.check().is_err())?
        .ok_or_else(|| anyhow::Error::new(crate::cancel::QueryCancelled))?;

    let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
    let mut by_name: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (idx, sym) in matched.into_iter().enumerate() {
        cancel.check_every(idx + 1)?;
        if by_id.contains_key(&sym.id) {
            // Duplicate symbol id: first wins, matching `code_graph.rs`.
            continue;
        }
        let kind_label = crate::code_graph::node_kind_label_from_str(&sym.kind);
        let (line, end_line) = if kind_label == "file" {
            (0u64, 0u64)
        } else {
            let span = devmap_extract::model::Span {
                start_byte: sym.span_start,
                end_byte: sym.span_end,
            };
            cached_line_index(root, &sym.path, sym.content_hash, line_cache)
                .map(|lines| {
                    let (s, e) = crate::engine::byte_span_to_line_range_in(lines, &span);
                    (s as u64, e as u64)
                })
                .unwrap_or((0, 0))
        };
        let val = json!({
            "id": sym.id,
            "name": sym.name,
            "path": sym.path,
            "line": line,
            "end_line": end_line,
            "kind": kind_label,
        });
        if names.contains(&sym.name) {
            by_name.entry(sym.name).or_default().push(val.clone());
        }
        by_id.insert(sym.id, val);
    }
    Ok((by_id, by_name))
}

/// Routes, their handlers, and the clients that call them — read directly from
/// indexed SQLite tables (`payload_routes`, `payload_nodes`, `file_rows`) and
/// `Store::generation_edges` without decoding `file_payloads` or building a
/// `serde_json::Value` graph DOM.
///
/// Applies `filter` before running `scan_sites`, skipping client scanning
/// completely when the filtered route list is empty.
pub fn route_map_from_store(
    root: &Path,
    store: &devmap_store::Store,
    budget: &ScanBudget,
    filter: Option<&str>,
) -> anyhow::Result<Value> {
    route_map_with_analysis_from_store(root, store, budget, filter).map(|(mapped, _)| mapped)
}

/// [`route_map_from_store`], plus the corpus-analysis caveat it stamped on the
/// map (`None` when the analysis was clean, or on the early answers that read
/// no routes and so stamp nothing).
fn route_map_with_analysis_from_store(
    root: &Path,
    store: &devmap_store::Store,
    budget: &ScanBudget,
    filter: Option<&str>,
) -> anyhow::Result<(Value, Option<crate::honesty::HonestyCaveat>)> {
    budget.cancel.check()?;
    if store.latest_generation_id()?.is_none() {
        let mut out = json!({
            "index_state": devmap_store::IndexState::Unbuilt.as_str(),
            "routes": [],
            "count": 0,
            "scan": ScanReport::default().to_json(),
            "capabilities": {
                "framework_available": false,
                "route_nodes": 0,
                "routes_without_a_route_node": 0,
                "middleware_available": false,
                "routes_with_middleware": 0,
                "routes_without_middleware_producer": 0,
                "reason": "no committed generation: run `devmap build` first",
            },
        });
        if let Ok(rec) = serde_json::to_value(devmap_store::RecoveryAction::for_repo_root(root)) {
            out["recovery_action"] = rec;
        }
        if filter.is_some() {
            out["shown"] = json!(0);
        }
        return Ok((out, None));
    }

    let (all_rows, provenance, mut line_cache) = routes_from_store(root, store, &budget.cancel)?;
    let total_count = all_rows.len();

    let kept_rows: Vec<&RouteRow> = match filter {
        Some(f) => all_rows
            .iter()
            .filter(|row| route_row_matches_filter(row, f))
            .collect(),
        None => all_rows.iter().collect(),
    };

    let capabilities = json!({
        "framework_available": provenance.route_nodes > 0,
        "route_nodes": provenance.route_nodes,
        "routes_without_a_route_node": provenance.routes_without_a_node,
        "middleware_available": provenance.routes_with_middleware_producer > 0,
        "routes_with_middleware": provenance.routes_with_middleware_producer,
        "routes_without_middleware_producer": total_count
            - provenance.routes_with_middleware_producer,
        "reason": "framework is read from the route node the graph carries; a route \
    recovered from a routes_to edge with no such node has none, and every store carries \
    those until its next build. middleware is read from the route node too, and only Express \
    and Go routers have a producer: a Flask, FastAPI, Django or Axum route reports null \
    middleware, which means not examined, never none. A named entry binds through a \
    `registers` edge; `symbol.resolution` says when it did not",
    });

    if kept_rows.is_empty() {
        let mut out = json!({
            "routes": [],
            "count": total_count,
            "scan": ScanReport::default().to_json(),
            "capabilities": capabilities,
        });
        if filter.is_some() {
            out["shown"] = json!(0);
        }
        return Ok((out, None));
    }

    let (by_id, by_name) =
        resolve_store_symbols(root, store, &kept_rows, &mut line_cache, &budget.cancel)?;

    // Resolve handlers first so we know the exact set of handler file paths
    // whose source text `scan_sites_for_files` should retain for shape checks.
    let resolved_per_row: Vec<Vec<Value>> = kept_rows
        .iter()
        .map(|row| {
            row.handlers
                .iter()
                .map(|h| resolve_handler(h, &by_id, &by_name))
                .collect()
        })
        .collect();
    let handler_paths: BTreeSet<&str> = resolved_per_row
        .iter()
        .flatten()
        .filter_map(|h| h["path"].as_str())
        .filter(|p| !p.is_empty())
        .collect();

    // The indexed sites are what a scan of every eligible file found at build
    // time. A caller who narrowed the file budget below the default and below
    // the eligible count (`--max-files`) asked for a cut-short scan, so it gets
    // the live, budgeted one and an answer that reports itself as incomplete
    // rather than borrowing the build's complete one. At the default budget the
    // indexed sites stand, including on a repository past the default cap.
    let caller_narrowed_scan = |files_eligible: usize| {
        budget.max_files < ScanBudget::default().max_files && budget.max_files < files_eligible
    };
    let indexed = store
        .latest_route_sites_until(&mut || budget.cancel.check().is_err())?
        .filter(|indexed| !caller_narrowed_scan(indexed.files_eligible));
    let (sites, mut report, sources) = match indexed {
        Some(indexed) => {
            let mut report = ScanReport {
                files_eligible: indexed.files_eligible,
                files_attempted: indexed.files_eligible,
                files_read: indexed.files_eligible,
                source_bytes_read: indexed.source_bytes_read,
                ..Default::default()
            };
            let mut sites = Vec::new();
            for row in indexed.rows {
                if row.unreadable_count > 0 && row.url.is_empty() {
                    report.sites_unreadable_shape += row.unreadable_count;
                    if report.unreadable_shape_examples.len() < UNREADABLE_EXAMPLES {
                        report
                            .unreadable_shape_examples
                            .push(format!("{}:{}", row.path, row.line));
                    }
                    continue;
                }
                report.sites_found += 1;
                // A withheld URL matches no route, so any route may have this caller.
                if devmap_extract::route_sites::site_url_is_withheld(&row.url) {
                    report.sites_unreadable_shape += 1;
                }
                if sites.len() >= budget.max_sites.min(2_000) {
                    report.sites_dropped_budget += 1;
                    continue;
                }
                let accessed_keys: Vec<String> =
                    serde_json::from_str(&row.keys_json).unwrap_or_default();
                sites.push(Site {
                    path: row.path,
                    line: row.line,
                    url: row.url,
                    verb: row.verb,
                    response_var: row.response_var,
                    accessed_keys,
                });
            }
            let sources = read_handler_sources(root, &handler_paths, budget, &mut report);
            (sites, report, sources)
        }
        None if budget.cancel.check().is_err() => {
            budget.cancel.check()?;
            unreachable!("cancel.check() just returned Err");
        }
        None => {
            let indexed_files = store.latest_indexed_file_paths()?;
            let scan = scan_sites_for_files(root, &indexed_files, budget, Some(&handler_paths));
            (scan.sites, scan.report, scan.sources)
        }
    };

    let mut handler_bytes_remaining = HANDLER_BYTES_LIMIT;
    let mut handler_cache = BTreeMap::new();
    let mut routes = Vec::with_capacity(kept_rows.len());

    for (row, handlers) in kept_rows.iter().zip(resolved_per_row) {
        let mut handler_keys: BTreeSet<String> = BTreeSet::new();
        let mut handler_keys_available = !handlers.is_empty();
        for handler in &handlers {
            let path = handler["path"].as_str().unwrap_or("");
            let key = (path, handler["line"].as_u64(), handler["end_line"].as_u64());
            let keys = handler_cache
                .entry((key.0.to_string(), key.1, key.2))
                .or_insert_with(|| {
                    let source = sources.get(path)?;
                    if source.len() as u64 > handler_bytes_remaining {
                        return None;
                    }
                    handler_bytes_remaining -= source.len() as u64;
                    handler_return_keys(source, handler)
                });
            match keys {
                Some(keys) => handler_keys.extend(keys.iter().cloned()),
                None => {
                    handler_keys_available = false;
                    report.handler_sources_unavailable += 1;
                }
            }
        }
        let consumers: Vec<Value> = sites
            .iter()
            .filter(|site| !devmap_extract::route_sites::site_url_is_withheld(&site.url))
            .filter(|site| paths_match(&row.path, &site.url))
            .filter(|site| verbs_compatible(&row.verb, &site.verb))
            .map(Site::to_json)
            .collect();

        routes.push(json!({
            "id": route_row_id(row),
            "path": row.path,
            "normalized_path": normalize_route_path(&row.path),
            "verb": if row.verb.is_empty() { "ANY" } else { &row.verb },
            "file": match &row.file {
                Some(file) => Value::String(file.clone()),
                None => Value::Null,
            },
            "line": match row.line {
                Some(line) => Value::from(line),
                None => Value::Null,
            },
            "handlers": handlers,
            "handler_keys": if handler_keys_available { json!(handler_keys.into_iter().collect::<Vec<_>>()) } else { Value::Null },
            "handler_keys_available": handler_keys_available,
            "consumers": consumers,
            "framework": match &row.framework {
                Some(framework) => Value::String(framework.clone()),
                None => Value::Null,
            },
            "middleware": match &row.middleware {
                Some(entries) => Value::Array(
                    entries
                        .iter()
                        .map(|entry| resolve_middleware(entry, &row.registered, &by_id))
                        .collect(),
                ),
                None => Value::Null,
            },
        }));
    }

    let mut out = json!({
        "routes": routes,
        "count": total_count,
        "scan": report.to_json(),
        "capabilities": capabilities,
    });
    if filter.is_some() {
        out["shown"] = json!(kept_rows.len());
    }
    // Read once: the caveat stamped on the map is the same value
    // `api_impact_from_store` bands risk on, so the two cannot disagree. An
    // unreadable status is itself a caveat, never an error.
    let analysis = store.latest_analysis_disclosure().ok().flatten();
    let analysis_caveat = crate::honesty::analysis_status_caveat(analysis.as_ref());
    if let Some(map) = out.as_object_mut() {
        let mut envelope = crate::honesty::HonestyEnvelope::from_store(store);
        if let Some(caveat) = &analysis_caveat {
            envelope.push_caveat(caveat.clone());
        }
        envelope
            .with_summary(scan_report_caveats(&report))
            .apply_to_json(map);
    }
    Ok((out, analysis_caveat))
}

/// Direct store-backed [`shape_check`].
pub fn shape_check_from_store(
    root: &Path,
    store: &devmap_store::Store,
    budget: &ScanBudget,
    route_filter: Option<&str>,
) -> anyhow::Result<Value> {
    let mapped = route_map_from_store(root, store, budget, route_filter)?;
    Ok(shape_check_over(&mapped, route_filter))
}

/// Direct store-backed [`api_impact`].
pub fn api_impact_from_store(
    root: &Path,
    store: &devmap_store::Store,
    budget: &ScanBudget,
    target: &str,
) -> anyhow::Result<Value> {
    budget.cancel.check()?;
    if store.latest_generation_id()?.is_none() {
        let mut miss = api_impact_miss(target, &[], ScanReport::default().to_json());
        if let Some(obj) = miss.as_object_mut() {
            obj.insert(
                "index_state".into(),
                json!(devmap_store::IndexState::Unbuilt.as_str()),
            );
            if let Ok(rec) = serde_json::to_value(devmap_store::RecoveryAction::for_repo_root(root))
            {
                obj.insert("recovery_action".into(), rec);
            }
        }
        return Ok(miss);
    }
    let (mapped, analysis_caveat) =
        route_map_with_analysis_from_store(root, store, budget, Some(target))?;
    let none_matched = mapped["routes"].as_array().is_none_or(Vec::is_empty);
    if none_matched {
        // The filtered map is empty on a miss; the hints need every route.
        let (all_rows, _, _) = routes_from_store(root, store, &budget.cancel)?;
        let mut miss = api_impact_miss(
            target,
            &route_rows_for_hints(&all_rows),
            mapped["scan"].clone(),
        );
        propagate_honesty_from_mapped(&mapped, &mut miss);
        return Ok(miss);
    }
    Ok(api_impact_over(
        &mapped,
        target,
        analysis_caveat
            .as_ref()
            .map(crate::honesty::HonestyCaveat::message),
    ))
}

/// Risk, and why.
///
/// The Python returns `"none"` for a route with no consumers. That reads as
/// "safe to change", and it is the one conclusion an unbounded, regex-based,
/// possibly-truncated client scan cannot support. With an incomplete scan the
/// band is `unknown`; with a complete one, zero consumers is `none_observed`.
///
/// `corpus_incomplete` is the reason the generation's analysis was partial,
/// timed out, or unreadable. Routes and their handlers are read from that
/// generation, so with it set a complete client scan still cannot support
/// `none_observed`: the band is `unknown` and the reason names why.
fn risk_band(
    consumers: usize,
    mismatches: usize,
    scan_complete: bool,
    corpus_incomplete: Option<&str>,
) -> (&'static str, String) {
    if consumers == 0 {
        return if !scan_complete {
            (
                "unknown",
                "no call site matched, but the scan did not finish — absence here \
is not evidence"
                    .to_string(),
            )
        } else if let Some(reason) = corpus_incomplete {
            (
                "unknown",
                format!(
                    "no call site matched, but the corpus analysis is incomplete ({reason}) — \
absence here is not evidence"
                ),
            )
        } else {
            (
                "none_observed",
                "no client call site matched this route in a complete scan; \
the scan is pattern-based, so this is not proof of no caller"
                    .to_string(),
            )
        };
    }
    let band = match (mismatches > 0, consumers >= 2) {
        (true, true) => "high",
        (true, false) => "medium",
        (false, _) => "low",
    };
    (
        band,
        format!("{consumers} consumer(s), {mismatches} shape mismatch(es)"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str, body: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn tempdir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "devmap-api-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn graph(nodes: Value, edges: Value) -> Value {
        json!({"nodes": nodes, "edges": edges})
    }

    const TWO_HANDLERS: &str = "def users():\n    return {\"ids\": [], \"total\": 0}\n\n\
        def orders():\n    return {\"order_id\": 1}\n";

    /// AUDIT G15: a handler yields the keys of its own `return {...}`, and only
    /// those. The Python took any function whose span contained the line, so a
    /// neighbour's keys leaked into the shape check.
    #[test]
    fn g15_a_handler_returns_only_the_keys_inside_its_own_span() {
        let users = json!({"line": 1, "end_line": 2});
        let orders = json!({"line": 4, "end_line": 5});
        assert_eq!(
            handler_return_keys(TWO_HANDLERS, &users).unwrap(),
            ["ids", "total"]
        );
        assert_eq!(
            handler_return_keys(TWO_HANDLERS, &orders).unwrap(),
            ["order_id"]
        );
    }

    /// AUDIT G15, second half: a handler with no usable line (the regex
    /// fallback's `line = 0`) must not absorb every function's keys.
    #[test]
    fn g15_a_line_zero_handler_does_not_absorb_every_functions_keys() {
        let keys = handler_return_keys(TWO_HANDLERS, &json!({"line": 0}));
        assert_eq!(
            keys, None,
            "a handler with no span claimed function keys: {keys:?}"
        );
    }

    /// An unknown span is `None`, never a guessed window and never `Some([])`
    /// (which would read as "returns no keys" and flag every consumer key).
    #[test]
    fn g15_a_handler_without_trustworthy_bounds_yields_no_keys_at_all() {
        for handler in [
            json!({"line": 0, "end_line": 2}), // line 0 with an end
            json!({"line": 0, "end_line": 0}), // the graph's unresolved sentinel
            json!({"line": 1}),                // a line with no end
            json!({"line": 1, "end_line": null}),
            json!({"end_line": 2}), // an end with no line
            json!({}),
            json!({"line": 5, "end_line": 4}),  // end before start
            json!({"line": 1, "end_line": 6}),  // end past EOF (5 lines)
            json!({"line": 9, "end_line": 12}), // wholly past EOF
            json!({"line": "1", "end_line": "2"}), // wrong type
            json!({"line": -1, "end_line": 2}),
        ] {
            assert_eq!(
                handler_return_keys(TWO_HANDLERS, &handler),
                None,
                "{handler}"
            );
        }
        assert_eq!(
            handler_return_keys("", &json!({"line": 1, "end_line": 1})),
            None
        );
    }

    /// Bounds are inclusive and exact: the last line of the file is a valid end,
    /// a one-line span reads one line.
    #[test]
    fn g15_bounds_are_inclusive_at_both_edges() {
        let header = json!({"line": 4, "end_line": 4});
        assert_eq!(handler_return_keys(TWO_HANDLERS, &header), Some(vec![]));
        let last = json!({"line": 5, "end_line": 5});
        assert_eq!(
            handler_return_keys(TWO_HANDLERS, &last).unwrap(),
            ["order_id"]
        );
        let whole = json!({"line": 1, "end_line": 5});
        assert_eq!(
            handler_return_keys(TWO_HANDLERS, &whole).unwrap(),
            ["ids", "order_id", "total"]
        );
        let ret_only = json!({"line": 2, "end_line": 2});
        assert_eq!(
            handler_return_keys(TWO_HANDLERS, &ret_only).unwrap(),
            ["ids", "total"]
        );
    }

    /// Two handlers with overlapping spans each read exactly their own declared
    /// range: the inner one does not inherit the outer's keys, nor the reverse.
    #[test]
    fn g15_overlapping_spans_each_read_only_their_own_range() {
        let outer = json!({"line": 1, "end_line": 5});
        let inner = json!({"line": 4, "end_line": 5});
        assert_eq!(
            handler_return_keys(TWO_HANDLERS, &outer).unwrap(),
            ["ids", "order_id", "total"]
        );
        assert_eq!(
            handler_return_keys(TWO_HANDLERS, &inner).unwrap(),
            ["order_id"]
        );
    }

    /// End to end: a handler whose node has the unresolved `0/0` span makes the
    /// route's keys unavailable, so the shape check cannot report a mismatch
    /// against keys that were never read.
    #[test]
    fn g15_an_unresolved_span_makes_the_route_keys_unavailable() {
        let root = tempdir("g15-unresolved");
        write(
            &root,
            "web/app.ts",
            "async function load() {\n  const res = await fetch('/api/users/42');\n  const data = await res.json();\n  console.log(data.name);\n}\n",
        );
        write(
            &root,
            "api/handlers.ts",
            "export function other() {\n  return { secret: 1 };\n}\nexport function getUser() {\n  return { name: 'x' };\n}\n",
        );
        let g = graph(
            json!([
                {"id": "web/app.ts", "name": "app", "path": "web/app.ts", "line": 0, "kind": "file"},
                {"id": "api/handlers.ts::getUser", "name": "getUser", "path": "api/handlers.ts",
                 "line": 0, "end_line": 0, "kind": "function"},
            ]),
            json!([{"kind": "routes_to", "source": "GET /api/users/:id",
                    "target": "api/handlers.ts::getUser"}]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        let route = &mapped["routes"][0];
        assert_eq!(route["handler_keys_available"], false);
        assert_eq!(route["handler_keys"], Value::Null);
        assert_eq!(mapped["scan"]["handler_sources_unavailable"], 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_template_literal_parameter_normalises_without_leaving_its_dollar() {
        // `${id}` contains `{id}`; matching the inner form first leaves a `$`.
        assert_eq!(normalize_route_path("/api/users/${id}"), "/api/users/*");
        assert_eq!(normalize_route_path("/api/users/:id"), "/api/users/*");
        assert_eq!(normalize_route_path("/api/users/{id}"), "/api/users/*");
        assert_eq!(normalize_route_path("/api/users/[id]"), "/api/users/*");
        assert_eq!(normalize_route_path("api/users"), "/api/users");
    }

    #[test]
    fn a_flask_converter_normalises_whole_rather_than_from_its_colon() {
        // `:uid` matches the FastAPI alternative too. If that one wins, `<int`
        // survives as a literal and the route can never match a real request.
        assert_eq!(normalize_route_path("/api/users/<int:uid>"), "/api/users/*");
        assert_eq!(normalize_route_path("/api/users/<uid>"), "/api/users/*");
        assert_eq!(
            normalize_route_path("/f/<path:rest>/x"),
            "/f/*/x",
            "a converter containing a slash still yields one segment"
        );
        assert!(paths_match("/api/users/<int:uid>", "/api/users/42"));
    }

    #[test]
    fn paths_match_segment_wise_and_reject_different_depths() {
        assert!(paths_match("/api/users/:id", "/api/users/42"));
        assert!(paths_match("/api/users/:id", "/api/users/${uid}"));
        assert!(!paths_match("/api/users/:id", "/api/users"));
        assert!(!paths_match("/api/users/:id", "/api/accounts/42"));
    }

    #[test]
    fn a_route_verb_is_read_from_the_edge_source_not_assumed() {
        // The resolver writes "VERB /path"; a source with no space must not be
        // silently given a GET nobody declared.
        let g = graph(
            json!([{"id": "h", "name": "h", "path": "a.ts", "line": 1, "kind": "function"}]),
            json!([
                {"kind": "routes_to", "source": "POST /api/items", "target": "h"},
                {"kind": "routes_to", "source": "/api/bare", "target": "h"},
            ]),
        );
        let (rows, _) = routes_from_graph(&g);
        let verbs: Vec<(&str, &str)> = rows
            .iter()
            .map(|r| (r.path.as_str(), r.verb.as_str()))
            .collect();
        assert_eq!(verbs, vec![("/api/bare", ""), ("/api/items", "POST")]);
        // An empty verb admits any client verb, rather than claiming GET.
        assert!(verbs_compatible("", "DELETE"));
        assert!(!verbs_compatible("POST", "DELETE"));
        assert!(verbs_compatible("HEAD", "GET"));
    }

    /// The verb survives the route's node identity.
    ///
    /// The edge source is `"{file}::{VERB} {path}"`. Splitting it on the first
    /// space reads the verb as `A.PY::POST`, which `verbs_compatible` matches
    /// against no client verb at all — so every route reports zero consumers
    /// while the scan reports itself complete, and `api_impact` answers
    /// `none_observed` for a route with callers. Nothing else in the suite
    /// catches that: the other fixtures here write the source by hand in the
    /// older shape, and the end-to-end test asserted handlers, not consumers.
    #[test]
    fn a_node_id_source_yields_the_verb_it_declares_not_the_file_prefix() {
        let g = graph(
            json!([{"id": "a.py::h", "name": "h", "path": "a.py", "line": 2, "kind": "function"}]),
            json!([{"kind": "routes_to", "source": "a.py::POST /api/items",
                    "target": "a.py::h"}]),
        );
        let (rows, provenance) = routes_from_graph(&g);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].verb, "POST");
        assert_eq!(rows[0].path, "/api/items");
        assert!(verbs_compatible(&rows[0].verb, "POST"));
        // No route node declared it, so it is counted as the older shape and
        // carries no framework.
        assert_eq!(provenance.route_nodes, 0);
        assert_eq!(provenance.routes_without_a_node, 1);
        assert!(rows[0].framework.is_none());
        assert!(rows[0].node_id.is_none());
    }

    /// A path containing `::` is a path, not a qualified name.
    #[test]
    fn only_the_verb_token_is_stripped_of_its_file_prefix() {
        assert_eq!(
            split_route_source("a.py::GET /rpc/Foo::bar"),
            ("GET".to_string(), "/rpc/Foo::bar".to_string())
        );
        assert_eq!(
            split_route_source("GET /rpc/Foo::bar"),
            ("GET".to_string(), "/rpc/Foo::bar".to_string())
        );
        // No space: nothing declares a verb, and none is invented.
        assert_eq!(
            split_route_source("/api/bare"),
            (String::new(), "/api/bare".to_string())
        );
    }

    /// A route node carries the framework, and a route without one says so.
    #[test]
    fn the_framework_comes_from_the_route_node_or_is_null() {
        let root = tempdir("framework");
        let g = graph(
            json!([
                {"id": "a.py::h", "name": "h", "path": "a.py", "line": 2, "kind": "function"},
                {"id": "a.py::GET /api/users", "name": "GET /api/users", "path": "a.py",
                 "line": 1, "kind": "route",
                 "extras": {"route": "/api/users", "verb": "GET", "framework": "fastapi/flask"}},
            ]),
            json!([
                {"kind": "routes_to", "source": "a.py::GET /api/users", "target": "a.py::h"},
                // An edge out of an older generation, beside a node-backed one.
                {"kind": "routes_to", "source": "GET /legacy", "target": "a.py::h"},
            ]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        let routes = mapped["routes"].as_array().unwrap();
        assert_eq!(routes.len(), 2);

        let users = routes.iter().find(|r| r["path"] == "/api/users").unwrap();
        assert_eq!(users["verb"], "GET");
        assert_eq!(users["framework"], "fastapi/flask");
        assert_eq!(users["handlers"][0]["resolution"], "id");

        assert_eq!(users["file"], "a.py");
        assert_eq!(users["line"], 1);
        assert_eq!(users["id"], "a.py::GET /api/users");

        let legacy = routes.iter().find(|r| r["path"] == "/legacy").unwrap();
        assert!(
            legacy["framework"].is_null(),
            "an edge with no route node has no framework, and must not borrow one"
        );
        assert!(
            legacy["file"].is_null(),
            "an edge carries no declaring file, and `\"\"` would name the root"
        );
        assert_eq!(legacy["id"], "GET /legacy");

        // No `middleware` key on the node: no producer ran for a Flask route,
        // and the edge-only row has no node at all. Null on both, never `[]`.
        assert!(users["middleware"].is_null());
        assert_eq!(mapped["capabilities"]["middleware_available"], json!(false));
        // Both numbers, so a reader can tell which kind of null they have.
        assert_eq!(mapped["capabilities"]["framework_available"], json!(true));
        assert_eq!(mapped["capabilities"]["route_nodes"], json!(1));
        assert_eq!(
            mapped["capabilities"]["routes_without_a_route_node"],
            json!(1)
        );
        std::fs::remove_dir_all(&root).ok();
    }

    /// Two files serving one verb and path are two routes, not one.
    ///
    /// Three files on this repository declare `GET /health` — a Flask app, an
    /// Axum service and a test fixture. Keyed on verb and path alone they
    /// merged into a single row whose framework read `"axum, fastapi/flask"`,
    /// which describes nothing that exists, and which dropped the only field
    /// that answers *which file serves this*. `indexing/graph/api_routes.py`
    /// keys on the route node, so this is also what makes the two views agree
    /// on a count.
    #[test]
    fn two_files_declaring_one_route_are_two_rows() {
        let root = tempdir("twofiles");
        let g = graph(
            json!([
                {"id": "app.py::GET /health", "name": "GET /health", "path": "app.py",
                 "line": 3, "kind": "route",
                 "extras": {"route": "/health", "verb": "GET", "framework": "fastapi/flask"}},
                {"id": "main.rs::GET /health", "name": "GET /health", "path": "main.rs",
                 "line": 9, "kind": "route",
                 "extras": {"route": "/health", "verb": "GET", "framework": "axum"}},
            ]),
            json!([]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        assert_eq!(mapped["count"], json!(2));
        let frameworks: Vec<&str> = mapped["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| route["framework"].as_str().unwrap())
            .collect();
        // Ordered by the node id, which is deterministic (R4).
        assert_eq!(frameworks, ["fastapi/flask", "axum"]);
        let files: Vec<&str> = mapped["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| route["file"].as_str().unwrap())
            .collect();
        assert_eq!(files, ["app.py", "main.rs"]);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A route nothing serves is still a route.
    ///
    /// The handler bind can fail — an ambiguous name, a handler in a file the
    /// index does not hold — and before route nodes that produced no edge and
    /// so no row at all. "Nothing in this index serves it" and "no such route"
    /// were the same answer.
    #[test]
    fn a_route_whose_handler_never_bound_is_reported_with_no_handler() {
        let root = tempdir("unbound");
        let g = graph(
            json!([{"id": "a.py::DELETE /api/thing", "name": "DELETE /api/thing",
                    "path": "a.py", "line": 1, "kind": "route",
                    "extras": {"route": "/api/thing", "verb": "DELETE",
                               "framework": "fastapi/flask"}}]),
            json!([]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        assert_eq!(mapped["count"], json!(1));
        assert_eq!(mapped["routes"][0]["verb"], "DELETE");
        assert_eq!(mapped["routes"][0]["framework"], "fastapi/flask");
        assert!(mapped["routes"][0]["handlers"]
            .as_array()
            .unwrap()
            .is_empty());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn two_handlers_with_one_name_are_reported_ambiguous_not_picked() {
        let by_id = BTreeMap::new();
        let mut by_name = BTreeMap::new();
        by_name.insert(
            "handler".to_string(),
            vec![
                json!({"id": "a.ts::handler", "name": "handler", "path": "a.ts"}),
                json!({"id": "b.ts::handler", "name": "handler", "path": "b.ts"}),
            ],
        );
        let resolved = resolve_handler("handler", &by_id, &by_name);
        assert_eq!(resolved["resolution"], "ambiguous");
        assert_eq!(resolved["candidates"].as_array().unwrap().len(), 2);
        assert!(resolved["path"].is_null(), "must not attribute one file");
    }

    #[test]
    fn a_missing_handler_is_unresolved_rather_than_absent() {
        let resolved = resolve_handler("gone", &BTreeMap::new(), &BTreeMap::new());
        assert_eq!(resolved["resolution"], "unresolved");
        assert_eq!(resolved["id"], "gone");
    }

    /// The audit fixture's shape: a `POST` through `fetch(url, { method })` and
    /// a `GET` with a query string, each consuming a Go route. Every `fetch` was
    /// read as `GET` and a query defeated the path match, so both routes reported
    /// no consumer inside a scan that called itself complete.
    #[test]
    fn a_fetch_method_and_a_query_string_still_reach_their_route() {
        let root = tempdir("fetch_method");
        write(
            &root,
            "web/api.ts",
            r#"
export async function postNote(text: string) {
  return fetch('/api/notes', {
    method: 'POST',
    body: JSON.stringify({ text }),
  });
}
export async function getPapers(q: string) {
  return fetch(`/api/papers?q=${encodeURIComponent(q)}`);
}
"#,
        );
        let g = graph(
            json!([{"id": "web/api.ts", "name": "api", "path": "web/api.ts", "line": 0, "kind": "file"}]),
            json!([
                {"kind": "routes_to", "source": "POST /api/notes", "target": "x"},
                {"kind": "routes_to", "source": "GET /api/papers", "target": "x"},
            ]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        let consumers = |path: &str| {
            mapped["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["path"] == path)
                .unwrap()["consumers"]
                .as_array()
                .unwrap()
                .clone()
        };
        let notes = consumers("/api/notes");
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0]["verb"], "POST");
        assert_eq!(consumers("/api/papers").len(), 1);
        // A POST is not a consumer of the GET route beside it.
        assert!(!verbs_compatible("GET", "POST"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_method_that_is_not_a_literal_is_any_verb_not_get() {
        let root = tempdir("fetch_any");
        write(
            &root,
            "web/a.ts",
            "export const send = (verb: string) => fetch('/api/x', { method: verb });
",
        );
        let g = graph(
            json!([{"id": "web/a.ts", "name": "a", "path": "web/a.ts", "line": 0, "kind": "file"}]),
            json!([{"kind": "routes_to", "source": "DELETE /api/x", "target": "x"}]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        assert_eq!(
            mapped["routes"][0]["consumers"].as_array().unwrap().len(),
            1
        );
        assert_eq!(mapped["routes"][0]["consumers"][0]["verb"], "ANY");
        std::fs::remove_dir_all(&root).ok();
    }

    /// `apiClient.get('/x')` is a request; `router.get('/x', h)` declares a
    /// route and `cache.get('k')` is neither.
    #[test]
    fn an_http_client_wrapper_is_a_consumer_and_a_router_is_not() {
        let root = tempdir("wrapper");
        write(
            &root,
            "web/c.ts",
            "export const load = () => apiClient.get<Paper[]>('/api/papers');
             export const save = () => this.http.post('/api/notes', body);
             router.get('/api/papers', handler);
             const v = cache.get('/api/papers');
",
        );
        let g = graph(
            json!([{"id": "web/c.ts", "name": "c", "path": "web/c.ts", "line": 0, "kind": "file"}]),
            json!([
                {"kind": "routes_to", "source": "GET /api/papers", "target": "x"},
                {"kind": "routes_to", "source": "POST /api/notes", "target": "x"},
            ]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        let papers = mapped["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == "/api/papers")
            .unwrap();
        assert_eq!(papers["consumers"].as_array().unwrap().len(), 1, "{papers}");
        let notes = mapped["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == "/api/notes")
            .unwrap();
        assert_eq!(notes["consumers"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    /// A client call whose URL is a variable could be the consumer of any route.
    /// The scan must say so instead of reporting `none_observed` from a scan
    /// that called itself complete.
    #[test]
    fn a_call_shape_the_scan_cannot_read_makes_it_incomplete() {
        let root = tempdir("unreadable");
        write(
            &root,
            "web/d.ts",
            "export const go = (url: string) => fetch(url);
             export const via = (p: string) => apiClient.get(p);
",
        );
        let g = graph(
            json!([{"id": "web/d.ts", "name": "d", "path": "web/d.ts", "line": 0, "kind": "file"},
                   {"id": "h.ts::h", "name": "h", "path": "h.ts", "line": 1, "end_line": 2, "kind": "function"}]),
            json!([{"kind": "routes_to", "source": "GET /api/z", "target": "h.ts::h"}]),
        );
        write(
            &root,
            "h.ts",
            "export function h() { return {}; }
",
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        assert_eq!(mapped["scan"]["complete"], json!(false));
        assert_eq!(mapped["scan"]["sites_unreadable_shape"], json!(2));
        assert_eq!(
            mapped["scan"]["unreadable_shape_examples"],
            json!(["web/d.ts:1", "web/d.ts:2"])
        );
        let impact = api_impact(&root, &g, &ScanBudget::default(), "/api/z");
        assert_eq!(impact["risk"], "unknown", "{impact}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_query_string_and_a_fragment_do_not_change_the_path() {
        assert!(paths_match("/api/papers", "/api/papers?q=${q}"));
        assert!(paths_match("/api/papers/:id", "/api/papers/42#top"));
        assert!(!paths_match("/api/papers", "/api/papers/extra?x=1"));
    }

    #[test]
    fn a_consumer_is_matched_to_its_route_with_the_keys_it_reads() {
        let root = tempdir("consumer");
        write(
            &root,
            "web/app.ts",
            r#"
async function load() {
  const res = await fetch('/api/users/42');
  const data = await res.json();
  console.log(data.name, data.email);
}
"#,
        );
        write(
            &root,
            "api/handlers.ts",
            "export function getUser() {\n  return { name: 'x', email: 'y' };\n}\n",
        );
        let g = graph(
            json!([
                {"id": "web/app.ts", "name": "app", "path": "web/app.ts", "line": 0, "kind": "file"},
                {"id": "api/handlers.ts::getUser", "name": "getUser", "path": "api/handlers.ts",
                 "line": 1, "end_line": 3, "kind": "function"},
            ]),
            json!([{"kind": "routes_to", "source": "GET /api/users/:id",
                    "target": "api/handlers.ts::getUser"}]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        let route = &mapped["routes"][0];

        assert_eq!(route["path"], "/api/users/:id");
        assert_eq!(route["consumers"].as_array().unwrap().len(), 1);
        assert_eq!(
            route["consumers"][0]["accessed_keys"],
            json!(["email", "name"])
        );
        assert_eq!(route["handler_keys"], json!(["email", "name"]));
        assert_eq!(mapped["scan"]["complete"], json!(true));

        let shape = shape_check_over(&mapped, None);
        assert_eq!(shape["checks"][0]["verdict"], "agrees");
        assert_eq!(shape["mismatch_count"], 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_key_the_handler_never_returns_is_a_mismatch() {
        let root = tempdir("mismatch");
        write(
            &root,
            "web/app.ts",
            "const res = await fetch('/api/me');\nconst data = await res.json();\nshow(data.nickname);\n",
        );
        write(
            &root,
            "api/me.ts",
            "export function me() {\n  return { name: 'x' };\n}\n",
        );
        let g = graph(
            json!([
                {"id": "web/app.ts", "name": "app", "path": "web/app.ts", "line": 0, "kind": "file"},
                {"id": "api/me.ts::me", "name": "me", "path": "api/me.ts",
                 "line": 1, "end_line": 3, "kind": "function"},
            ]),
            json!([{"kind": "routes_to", "source": "GET /api/me", "target": "api/me.ts::me"}]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        let shape = shape_check_over(&mapped, None);
        assert_eq!(shape["mismatch_count"], 1);
        assert_eq!(
            shape["checks"][0]["missing_in_handler"],
            json!(["nickname"])
        );
        assert_eq!(shape["checks"][0]["verdict"], "mismatch");

        let impact = api_impact(&root, &g, &ScanBudget::default(), "/api/me");
        assert_eq!(impact["found"], json!(true));
        assert_eq!(impact["risk"], "medium");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A caller that stops waiting stops the scan between files, and the
    /// files it never opened are counted as cancelled — not as read, and not
    /// as a budget cut — so the answer cannot read as a finished scan.
    #[test]
    fn a_cancelled_scan_stops_between_files_and_says_so() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let root = tempdir("cancel");
        write(&root, "a.ts", "// nothing here\n");
        write(&root, "b.ts", "fetch('/api/thing');\n");
        write(&root, "c.ts", "fetch('/api/thing');\n");
        let g = graph(
            json!([
                {"id": "a.ts", "name": "a", "path": "a.ts", "line": 0, "kind": "file"},
                {"id": "b.ts", "name": "b", "path": "b.ts", "line": 0, "kind": "file"},
                {"id": "c.ts", "name": "c", "path": "c.ts", "line": 0, "kind": "file"},
                {"id": "h", "name": "h", "path": "a.ts", "line": 1, "kind": "function"},
            ]),
            json!([{"kind": "routes_to", "source": "GET /api/thing", "target": "h"}]),
        );
        // The caller gives up while the scan is on its second file: the check
        // before b.ts is the second one the scan makes.
        let cancel = crate::cancel::Cancel::new();
        let trigger = cancel.clone();
        let checks = Arc::new(AtomicUsize::new(0));
        let observed = checks.clone();
        let cancel = cancel.with_check_probe(move || {
            if observed.fetch_add(1, Ordering::Relaxed) == 1 {
                trigger.cancel();
            }
        });
        let budget = ScanBudget {
            cancel,
            ..ScanBudget::default()
        };
        let impact = api_impact(&root, &g, &budget, "/api/thing");

        assert_eq!(impact["scan"]["files_read"], 1, "{impact}");
        assert_eq!(impact["scan"]["files_skipped_cancelled"], 2, "{impact}");
        assert_eq!(impact["scan"]["cancelled"], json!(true));
        assert_eq!(impact["scan"]["complete"], json!(false));
        // Two real callers were never read; zero consumers here is not "low".
        assert_eq!(impact["consumers"].as_array().unwrap().len(), 0);
        assert_eq!(impact["risk"], "unknown");
        assert_eq!(
            checks.load(Ordering::Relaxed),
            2,
            "the scan must stop at the check that observed cancellation"
        );

        // An uncancelled budget over the same tree reads every file.
        let full = api_impact(&root, &g, &ScanBudget::default(), "/api/thing");
        assert_eq!(full["scan"]["files_read"], 3);
        assert_eq!(full["scan"]["cancelled"], json!(false));
        assert_eq!(full["consumers"].as_array().unwrap().len(), 2);
        std::fs::remove_dir_all(&root).ok();
    }

    /// AUDIT G9: `api_impact` scans the client tree once per query. The Python
    /// ran the full fetch-site scan twice; the scan checks for cancellation
    /// exactly once before each file it opens, so the number of checks is the
    /// number of file visits and a second scan would double it.
    #[test]
    fn g9_api_impact_visits_each_client_file_once_per_query() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let root = tempdir("g9-once");
        let sources = [
            ("a.ts", "// nothing here\n"),
            ("b.ts", "fetch('/api/thing');\n"),
            ("c.ts", "fetch('/api/thing');\n"),
        ];
        for (path, body) in sources {
            write(&root, path, body);
        }
        let g = graph(
            json!([
                {"id": "a.ts", "name": "a", "path": "a.ts", "line": 0, "kind": "file"},
                {"id": "b.ts", "name": "b", "path": "b.ts", "line": 0, "kind": "file"},
                {"id": "c.ts", "name": "c", "path": "c.ts", "line": 0, "kind": "file"},
                {"id": "h", "name": "h", "path": "a.ts", "line": 1, "kind": "function"},
            ]),
            json!([{"kind": "routes_to", "source": "GET /api/thing", "target": "h"}]),
        );
        let checks = Arc::new(AtomicUsize::new(0));
        let observed = checks.clone();
        let cancel = crate::cancel::Cancel::new().with_check_probe(move || {
            observed.fetch_add(1, Ordering::Relaxed);
        });
        let budget = ScanBudget {
            cancel,
            ..ScanBudget::default()
        };
        let impact = api_impact(&root, &g, &budget, "/api/thing");

        let bytes: usize = sources.iter().map(|(_, body)| body.len()).sum();
        assert_eq!(impact["scan"]["files_read"], 3, "{impact}");
        assert_eq!(impact["scan"]["source_bytes_read"], bytes, "{impact}");
        // Every counter that a second scan would double: the files it opened,
        // the files it attempted, and the call sites it found (two fetches).
        assert_eq!(impact["scan"]["files_eligible"], 3, "{impact}");
        assert_eq!(impact["scan"]["files_attempted"], 3, "{impact}");
        assert_eq!(impact["scan"]["sites_found"], 2, "{impact}");
        assert_eq!(impact["consumers"].as_array().unwrap().len(), 2, "{impact}");
        assert_eq!(
            checks.load(Ordering::Relaxed),
            sources.len(),
            "one cancellation check per file visit: a second scan would double it"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_truncated_scan_never_reports_a_route_as_safe_to_change() {
        let root = tempdir("budget");
        write(&root, "a.ts", "// nothing here\n");
        write(&root, "b.ts", "fetch('/api/thing');\n");
        let g = graph(
            json!([
                {"id": "a.ts", "name": "a", "path": "a.ts", "line": 0, "kind": "file"},
                {"id": "b.ts", "name": "b", "path": "b.ts", "line": 0, "kind": "file"},
                {"id": "h", "name": "h", "path": "a.ts", "line": 1, "end_line": 1, "kind": "function"},
            ]),
            json!([{"kind": "routes_to", "source": "GET /api/thing", "target": "h"}]),
        );
        // One file of two: the caller in b.ts is never read.
        let budget = ScanBudget {
            max_files: 1,
            ..ScanBudget::default()
        };
        let impact = api_impact(&root, &g, &budget, "/api/thing");

        assert_eq!(impact["scan"]["complete"], json!(false));
        assert_eq!(impact["scan"]["files_skipped_budget"], 1);
        assert_eq!(impact["consumers"].as_array().unwrap().len(), 0);
        // The whole point: zero consumers from an unfinished scan is `unknown`,
        // never a band that reads as "safe".
        assert_eq!(impact["risk"], "unknown");
        assert!(impact["risk_reason"]
            .as_str()
            .unwrap()
            .contains("not evidence"));

        // The same route with the whole tree read is a different, weaker claim.
        let full = api_impact(&root, &g, &ScanBudget::default(), "/api/thing");
        assert_eq!(full["risk"], "low");
        assert_eq!(full["consumers"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_route_nothing_calls_is_not_reported_as_no_risk() {
        let root = tempdir("nocaller");
        write(&root, "a.ts", "export function h() { return {}; }\n");
        let g = graph(
            json!([{"id": "h", "name": "h", "path": "a.ts", "line": 1, "end_line": 1, "kind": "function"}]),
            json!([{"kind": "routes_to", "source": "GET /api/quiet", "target": "h"}]),
        );
        let impact = api_impact(&root, &g, &ScanBudget::default(), "/api/quiet");
        assert_eq!(impact["risk"], "none_observed");
        assert!(impact["risk_reason"]
            .as_str()
            .unwrap()
            .contains("not proof of no caller"));
        std::fs::remove_dir_all(&root).ok();
    }

    /// Zero consumers is `none_observed` only when both the client scan and
    /// the corpus analysis behind the routes finished. Either one short makes
    /// it `unknown`; consumers that were found are still banded on what was
    /// found.
    #[test]
    fn zero_consumers_over_an_incomplete_corpus_is_unknown_not_none_observed() {
        let reason = "the analysis is partial: 2 file(s) failed to parse";

        let (band, why) = risk_band(0, 0, true, Some(reason));
        assert_eq!(band, "unknown");
        assert!(why.contains(reason), "{why}");
        assert!(why.contains("not evidence"), "{why}");

        assert_eq!(risk_band(0, 0, true, None).0, "none_observed");
        // An unfinished scan is reported as such, whatever the corpus says.
        let (band, why) = risk_band(0, 0, false, Some(reason));
        assert_eq!(band, "unknown");
        assert!(why.contains("scan did not finish"), "{why}");

        assert_eq!(risk_band(1, 0, true, Some(reason)).0, "low");
        assert_eq!(risk_band(2, 1, true, Some(reason)).0, "high");
    }

    /// The graph-backed answer a stacked lane uses: handed the base
    /// generation's analysis caveat, a route nothing calls is `unknown`, and
    /// the caveat is stamped on the answer beside the band it explains. A
    /// miss carries it too.
    #[test]
    fn a_graph_backed_impact_given_an_analysis_caveat_bands_and_discloses_it() {
        let root = tempdir("nocaller-partial");
        write(&root, "a.ts", "export function h() { return {}; }\n");
        let g = graph(
            json!([{"id": "h", "name": "h", "path": "a.ts", "line": 1, "end_line": 1, "kind": "function"}]),
            json!([{"kind": "routes_to", "source": "GET /api/quiet", "target": "h"}]),
        );
        let caveat = crate::honesty::HonestyCaveat::coverage_gap(
            crate::honesty::HonestyCategory::ParseFailure,
            None,
            "the analysis is partial: 1 file(s) failed to parse",
        );
        let budget = ScanBudget::default();

        let impact =
            api_impact_with_analysis(&root, &g, &budget, "/api/quiet", Some(&caveat), None);
        assert_eq!(impact["scan"]["complete"], true, "{impact}");
        assert_eq!(impact["risk"], "unknown", "{impact}");
        assert!(impact["risk_reason"]
            .as_str()
            .unwrap()
            .contains("the analysis is partial: 1 file(s) failed to parse"));
        assert!(
            impact["walk_incomplete"]
                .as_str()
                .is_some_and(|reason| reason.contains("the analysis is partial")),
            "{impact}"
        );
        assert!(
            impact["honesty"]["caveats"]
                .as_array()
                .is_some_and(|caveats| caveats.iter().any(|c| c["category"] == "parse_failure")),
            "{impact}"
        );

        let miss = api_impact_with_analysis(&root, &g, &budget, "/api/nope", Some(&caveat), None);
        assert_eq!(miss["found"], json!(false));
        assert!(miss["walk_incomplete"].is_string(), "{miss}");

        // Without a caveat the answer is what `api_impact` always gave.
        assert_eq!(
            api_impact_with_analysis(&root, &g, &budget, "/api/quiet", None, None),
            api_impact(&root, &g, &budget, "/api/quiet")
        );
        // A gap in the graph itself bands the same way and is left to its
        // owner to disclose.
        let behind = api_impact_with_analysis(
            &root,
            &g,
            &budget,
            "/api/quiet",
            None,
            Some("1 edited file(s) are not in the stacked delta yet"),
        );
        assert_eq!(behind["risk"], "unknown", "{behind}");
        assert!(behind["risk_reason"]
            .as_str()
            .unwrap()
            .contains("not in the stacked delta yet"));
        assert!(
            behind["honesty"]["caveats"]
                .as_array()
                .is_none_or(|caveats| caveats.iter().all(|c| c["category"] != "parse_failure")),
            "{behind}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_route_the_kernel_does_not_know_is_not_answered_as_zero_risk() {
        let root = tempdir("unknown");
        let g = graph(json!([]), json!([]));
        let impact = api_impact(&root, &g, &ScanBudget::default(), "/api/nope");
        assert_eq!(impact["found"], json!(false));
        assert_eq!(impact["risk"], "unknown");
        std::fs::remove_dir_all(&root).ok();
    }

    /// A route whose producer ran lists its middleware in order, each named
    /// entry bound through its `registers` edge or saying it was not, and the
    /// capability counts say how many routes that holds for.
    #[test]
    fn middleware_is_read_from_the_route_node_and_bound_through_registers() {
        let root = tempdir("middleware");
        let g = graph(
            json!([
                {"id": "app.js::listUsers", "name": "listUsers", "path": "app.js", "line": 9,
                 "kind": "function"},
                {"id": "auth.js::requireAuth", "name": "requireAuth", "path": "auth.js",
                 "line": 3, "kind": "function"},
                {"id": "app.js::GET /users", "name": "GET /users", "path": "app.js",
                 "line": 5, "kind": "route",
                 "extras": {"route": "/users", "verb": "GET", "framework": "express",
                  "middleware": [
                    {"name": "cors", "qualifier": null, "expression": "cors()",
                     "scope": "router"},
                    {"name": "requireAuth", "qualifier": null, "expression": "requireAuth",
                     "scope": "router"},
                    {"name": "", "qualifier": null, "expression": "(req, res, next) => next()",
                     "scope": "route"}
                  ]}},
                {"id": "app.js::GET /open", "name": "GET /open", "path": "app.js",
                 "line": 6, "kind": "route",
                 "extras": {"route": "/open", "verb": "GET", "framework": "express",
                  "middleware": []}},
                {"id": "a.py::GET /py", "name": "GET /py", "path": "a.py", "line": 1,
                 "kind": "route",
                 "extras": {"route": "/py", "verb": "GET", "framework": "fastapi/flask"}},
            ]),
            json!([
                {"kind": "routes_to", "source": "app.js::GET /users", "target": "app.js::listUsers"},
                {"kind": "registers", "source": "app.js::GET /users",
                 "target": "auth.js::requireAuth"},
            ]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        let route = |path: &str| {
            mapped["routes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["path"] == path)
                .unwrap()
                .clone()
        };

        let users = route("/users");
        let middleware = users["middleware"].as_array().expect("producer ran");
        let summary: Vec<(String, String)> = middleware
            .iter()
            .map(|m| {
                (
                    m["expression"].as_str().unwrap().to_string(),
                    m["symbol"]["resolution"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("cors()".to_string(), "unbound".to_string()),
                ("requireAuth".to_string(), "id".to_string()),
                (
                    "(req, res, next) => next()".to_string(),
                    "anonymous".to_string()
                ),
            ],
            "{users}"
        );
        assert_eq!(middleware[1]["symbol"]["path"], "auth.js");

        assert_eq!(
            route("/open")["middleware"],
            json!([]),
            "ran and found none"
        );
        assert!(
            route("/py")["middleware"].is_null(),
            "no producer: unknown, not none"
        );

        let capabilities = &mapped["capabilities"];
        assert_eq!(capabilities["middleware_available"], json!(true));
        assert_eq!(capabilities["routes_with_middleware"], json!(2));
        assert_eq!(capabilities["routes_without_middleware_producer"], json!(1));

        let impact = api_impact(&root, &g, &ScanBudget::default(), "/users");
        assert_eq!(impact["middleware"], users["middleware"]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn fields_the_kernel_cannot_see_are_null_and_say_why() {
        let root = tempdir("caps");
        let g = graph(
            json!([{"id": "h", "name": "h", "path": "a.ts", "line": 1, "kind": "function"}]),
            json!([{"kind": "routes_to", "source": "GET /x", "target": "h"}]),
        );
        let mapped = route_map(&root, &g, &ScanBudget::default());
        // Null, not "" and []: an edge-only route has no node to carry a
        // framework, and no producer ran for its middleware.
        assert!(mapped["routes"][0]["framework"].is_null());
        assert!(mapped["routes"][0]["middleware"].is_null());
        assert_eq!(mapped["capabilities"]["framework_available"], json!(false));
        assert_eq!(mapped["capabilities"]["middleware_available"], json!(false));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn an_oversized_file_is_counted_rather_than_read() {
        let root = tempdir("big");
        write(
            &root,
            "big.js",
            &format!("fetch('/api/x');{}", " ".repeat(4096)),
        );
        let g = graph(
            json!([{"id": "big.js", "name": "big", "path": "big.js", "line": 0, "kind": "file"}]),
            json!([]),
        );
        let budget = ScanBudget {
            max_file_bytes: 128,
            ..ScanBudget::default()
        };
        let mapped = route_map(&root, &g, &budget);
        assert_eq!(mapped["scan"]["files_over_size"], 1);
        assert_eq!(mapped["scan"]["files_read"], 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn missed_route_lists_up_to_three_close_routes_and_recommends_devmap_routes() {
        let root = tempdir("miss_route_hints");
        let g = graph(
            json!([
                {"id": "h1", "name": "h1", "path": "a.ts", "line": 1, "kind": "function"},
                {"id": "h2", "name": "h2", "path": "a.ts", "line": 2, "kind": "function"},
                {"id": "h3", "name": "h3", "path": "a.ts", "line": 3, "kind": "function"},
                {"id": "h4", "name": "h4", "path": "a.ts", "line": 4, "kind": "function"}
            ]),
            json!([
                {"kind": "routes_to", "source": "GET /api/users", "target": "h1"},
                {"kind": "routes_to", "source": "POST /api/users", "target": "h2"},
                {"kind": "routes_to", "source": "GET /api/user_roles", "target": "h3"},
                {"kind": "routes_to", "source": "GET /api/user_profile", "target": "h4"}
            ]),
        );

        let impact = api_impact(&root, &g, &ScanBudget::default(), "/api/usrs");
        assert_eq!(impact["found"], json!(false));
        assert_eq!(impact["risk"], json!("unknown"));
        let reason = impact["risk_reason"].as_str().expect("risk_reason");
        assert!(reason.contains("Close routes:"), "{reason}");
        assert!(reason.contains("GET /api/users"), "{reason}");
        assert!(reason.contains("devmap_routes"), "{reason}");
        let listed = reason
            .split("Close routes: ")
            .nth(1)
            .unwrap()
            .split(". Run devmap_routes")
            .next()
            .unwrap()
            .split(", ")
            .count();
        assert!(
            listed <= 3,
            "expected at most 3 close routes, got {listed}: {reason}"
        );

        // Empty route map still recommends devmap_routes.
        let empty = api_impact(
            &root,
            &graph(json!([]), json!([])),
            &ScanBudget::default(),
            "/api/usrs",
        );
        let empty_reason = empty["risk_reason"].as_str().expect("risk_reason");
        assert!(empty_reason.contains("devmap_routes"), "{empty_reason}");
        assert!(!empty_reason.contains("Close routes:"), "{empty_reason}");

        std::fs::remove_dir_all(&root).ok();
    }
}
