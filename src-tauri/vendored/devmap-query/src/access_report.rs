use std::collections::{HashMap, HashSet};
use std::path::Path;

use devmap_extract::model::{AccessMode as ExtractAccessMode, EdgeKind, Extraction};
use devmap_resolve::model::{AccessMode as ResolveAccessMode, ResolvedEdge};
use devmap_store::StoredEdge;

use crate::access::{hydrate_access_edges, AccessDirection, AccessQueryOptions};
use crate::honesty::{HonestyCategory, HonestyCaveat, HonestySummary};
use crate::model::{
    IndexState, RecoveryAction, ResolutionAvailability, Response, SourceFreshness,
    UnresolvedNamesakes,
};

pub const DEFAULT_ACCESS_DEPTH: usize = 2;
pub const DEFAULT_ACCESS_BUDGET: u32 = 2000;
pub const DEFAULT_ACCESS_LIMIT: usize = 50;
pub const MAX_ACCESS_LIMIT: usize = 500;
pub const MAX_ACCESS_BATCH_TARGETS: usize = 32;

/// Explicit access classification for an inbound edge after AST hydration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifiedAccess {
    Read,
    Write,
    ReadWrite,
    Unrecorded,
}

impl ClassifiedAccess {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::ReadWrite => "read_write",
            Self::Unrecorded => "unrecorded",
        }
    }

    pub const fn is_write(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }

    pub const fn is_read(self) -> bool {
        matches!(self, Self::Read | Self::ReadWrite)
    }
}

#[derive(Debug, Clone)]
pub struct AccessSite {
    pub file_path: String,
    pub symbol: String,
    pub target_file: String,
    pub target_symbol: String,
    pub edge_kind: EdgeKind,
    pub access_kind: &'static str,
    pub confidence: f32,
}

impl AccessSite {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "file_path": self.file_path,
            "symbol": self.symbol,
            "target_file": self.target_file,
            "target_symbol": self.target_symbol,
            "edge_kind": self.edge_kind,
            "access_kind": self.access_kind,
            "confidence": self.confidence,
        })
    }
}

#[derive(Debug, Clone)]
pub struct AccessReport {
    pub index_state: IndexState,
    pub recovery_action: Option<RecoveryAction>,
    pub source_freshness: SourceFreshness,
    pub target: String,
    pub resolution: String,
    pub reads: Vec<AccessSite>,
    pub writes: Vec<AccessSite>,
    pub writers: Vec<AccessSite>,
    pub unrecorded: Vec<AccessSite>,
    pub read_count: usize,
    pub write_count: usize,
    pub writer_count: usize,
    pub shown: usize,
    pub total: usize,
    pub hidden: usize,
    pub truncated: bool,
    pub walk_incomplete: Option<String>,
    pub honesty: HonestySummary,
    pub unresolved_namesakes: Option<UnresolvedNamesakes>,
    pub unrecorded_sites: usize,
    pub tokens_used: u32,
}

impl AccessReport {
    pub fn to_json(&self) -> serde_json::Value {
        let writes_json: Vec<serde_json::Value> =
            self.writes.iter().map(AccessSite::to_json).collect();
        let reads_json: Vec<serde_json::Value> =
            self.reads.iter().map(AccessSite::to_json).collect();
        let writers_json: Vec<serde_json::Value> =
            self.writers.iter().map(AccessSite::to_json).collect();
        let unrecorded_json: Vec<serde_json::Value> =
            self.unrecorded.iter().map(AccessSite::to_json).collect();
        let mut obj = serde_json::json!({
            "index_state": self.index_state,
            "source_freshness": self.source_freshness,
            "target": self.target,
            "resolution": self.resolution,
            "reads": reads_json,
            "writes": writes_json,
            "writers": writers_json,
            "unrecorded": unrecorded_json,
            "read_count": self.read_count,
            "write_count": self.write_count,
            "writer_count": self.writer_count,
            "shown": self.shown,
            "total": self.total,
            "hidden": self.hidden,
            "truncated": self.truncated,
            "walk_incomplete": self.walk_incomplete,
            "unrecorded_sites": self.unrecorded_sites,
            "tokens_used": self.tokens_used,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(action) = &self.recovery_action {
                map.insert("recovery_action".into(), serde_json::json!(action));
            }
            if !self.honesty.is_empty() {
                map.insert("honesty".into(), serde_json::json!(&self.honesty));
            }
            if let Some(ns) = &self.unresolved_namesakes {
                map.insert("unresolved_namesakes".into(), serde_json::json!(ns));
            }
        }
        obj
    }
}

#[derive(Debug, Clone)]
pub struct WritersReport {
    pub index_state: IndexState,
    pub recovery_action: Option<RecoveryAction>,
    pub source_freshness: SourceFreshness,
    pub target: String,
    pub resolution: String,
    pub writers: Vec<AccessSite>,
    pub writer_count: usize,
    pub shown: usize,
    pub total: usize,
    pub hidden: usize,
    pub truncated: bool,
    pub walk_incomplete: Option<String>,
    pub honesty: HonestySummary,
    pub unresolved_namesakes: Option<UnresolvedNamesakes>,
    pub unrecorded_sites: usize,
    pub tokens_used: u32,
}

impl WritersReport {
    pub fn to_json(&self) -> serde_json::Value {
        let writers_json: Vec<serde_json::Value> =
            self.writers.iter().map(AccessSite::to_json).collect();
        let mut obj = serde_json::json!({
            "index_state": self.index_state,
            "source_freshness": self.source_freshness,
            "target": self.target,
            "resolution": self.resolution,
            "writers": writers_json,
            "writer_count": self.writer_count,
            "shown": self.shown,
            "total": self.total,
            "hidden": self.hidden,
            "truncated": self.truncated,
            "walk_incomplete": self.walk_incomplete,
            "unrecorded_sites": self.unrecorded_sites,
            "tokens_used": self.tokens_used,
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(action) = &self.recovery_action {
                map.insert("recovery_action".into(), serde_json::json!(action));
            }
            if !self.honesty.is_empty() {
                map.insert("honesty".into(), serde_json::json!(&self.honesty));
            }
            if let Some(ns) = &self.unresolved_namesakes {
                map.insert("unresolved_namesakes".into(), serde_json::json!(ns));
            }
        }
        obj
    }
}

type EdgeKey = (String, String, String, String);

struct HydrationOverlay {
    modes: HashMap<EdgeKey, Option<ExtractAccessMode>>,
    truncated_files: usize,
}

fn edge_key(edge: &ResolvedEdge) -> EdgeKey {
    (
        edge.source_file.clone(),
        edge.target_file.clone(),
        edge.source_symbol.clone(),
        edge.target_symbol.clone(),
    )
}

fn hydrate_response_references<F>(
    target: &str,
    resp: &Response<ResolvedEdge>,
    load_extraction: F,
) -> anyhow::Result<HydrationOverlay>
where
    F: FnMut(&str) -> anyhow::Result<Option<Extraction>>,
{
    let stored_edges: Vec<StoredEdge> = resp
        .items
        .iter()
        .filter(|edge| {
            edge.edge_kind == EdgeKind::References
                && matches!(edge.access_mode, None | Some(ResolveAccessMode::Unrecorded))
        })
        .map(|edge| StoredEdge {
            source_file: edge.source_file.clone(),
            target_file: edge.target_file.clone(),
            source_symbol: edge.source_symbol.clone(),
            target_symbol: edge.target_symbol.clone(),
            edge_kind: "References".to_string(),
            confidence: edge.confidence.0,
            resolution: None,
        })
        .collect();

    if stored_edges.is_empty() {
        return Ok(HydrationOverlay {
            modes: HashMap::new(),
            truncated_files: 0,
        });
    }

    let report = hydrate_access_edges(
        target,
        AccessDirection::Reverse,
        stored_edges,
        &AccessQueryOptions::default(),
        load_extraction,
    )?;

    let mut modes = HashMap::with_capacity(report.edges.len());
    for hydrated in report.edges {
        modes.insert(
            (
                hydrated.source_file,
                hydrated.target_file,
                hydrated.source_symbol,
                hydrated.target_symbol,
            ),
            hydrated.access_mode,
        );
    }

    Ok(HydrationOverlay {
        modes,
        truncated_files: report.truncated_files,
    })
}

fn resolve_access_metadata(
    resp: &Response<ResolvedEdge>,
    stacked_incompleteness: Option<String>,
    hydration_truncated_files: usize,
) -> (String, Option<String>, HonestySummary) {
    let mut walk_incomplete = resp.walk_incomplete.clone();
    let mut honesty = resp.honesty.clone();
    let resolution = match &resp.resolution {
        ResolutionAvailability::Available => "Available".to_string(),
        ResolutionAvailability::Unavailable { reason } => {
            walk_incomplete =
                devmap_analyze::combine_reasons(walk_incomplete, Some(reason.clone()));
            if !honesty.caveats.iter().any(|c| c.message() == reason) {
                honesty.push_coverage_gap(HonestyCategory::CoverageGap, None, reason.clone());
            }
            "Unavailable".to_string()
        }
    };
    if let Some(reason) = stacked_incompleteness {
        walk_incomplete = devmap_analyze::combine_reasons(walk_incomplete, Some(reason.clone()));
        honesty.push_coverage_gap(HonestyCategory::Overlay, None, reason);
    }
    if hydration_truncated_files > 0 {
        let message = format!(
            "AST access hydration skipped {hydration_truncated_files} source file(s) due to file budget"
        );
        walk_incomplete = devmap_analyze::combine_reasons(walk_incomplete, Some(message.clone()));
        honesty.push_coverage_gap(
            HonestyCategory::CoverageGap,
            Some(hydration_truncated_files),
            message,
        );
    }

    (resolution, walk_incomplete, honesty)
}

/// Classify an inbound edge using its resolved or AST-hydrated `access_mode`.
///
/// Unhydrated edges without an explicit `access_mode` classify as
/// [`ClassifiedAccess::Unrecorded`] rather than defaulting to `"read"`.
pub fn classify_edge_access(
    edge: &ResolvedEdge,
    hydrated_mode: Option<ExtractAccessMode>,
) -> ClassifiedAccess {
    if edge.edge_kind == EdgeKind::TaintFlow {
        return ClassifiedAccess::Write;
    }
    if let Some(mode) = edge.access_mode {
        return match mode {
            ResolveAccessMode::Read => ClassifiedAccess::Read,
            ResolveAccessMode::Write => ClassifiedAccess::Write,
            ResolveAccessMode::ReadWrite => ClassifiedAccess::ReadWrite,
            ResolveAccessMode::Unrecorded => match hydrated_mode {
                Some(ExtractAccessMode::Read) => ClassifiedAccess::Read,
                Some(ExtractAccessMode::Write) => ClassifiedAccess::Write,
                Some(ExtractAccessMode::ReadWrite) => ClassifiedAccess::ReadWrite,
                None => ClassifiedAccess::Unrecorded,
            },
        };
    }
    match hydrated_mode {
        Some(ExtractAccessMode::Read) => ClassifiedAccess::Read,
        Some(ExtractAccessMode::Write) => ClassifiedAccess::Write,
        Some(ExtractAccessMode::ReadWrite) => ClassifiedAccess::ReadWrite,
        None => ClassifiedAccess::Unrecorded,
    }
}

fn push_unique_writer(
    seen_writers: &mut HashMap<(String, String), usize>,
    all_writers: &mut Vec<AccessSite>,
    site: AccessSite,
) {
    let key = (site.file_path.clone(), site.symbol.clone());
    if let Some(&idx) = seen_writers.get(&key) {
        if all_writers[idx].access_kind != "read_write" && site.access_kind == "read_write" {
            all_writers[idx].access_kind = "read_write";
        }
    } else {
        seen_writers.insert(key, all_writers.len());
        all_writers.push(site);
    }
}

pub fn build_access_report(
    resp: &Response<ResolvedEdge>,
    repo_root: Option<&Path>,
    stacked_incompleteness: Option<String>,
    target: &str,
    limit: usize,
) -> AccessReport {
    let (resolution, walk_incomplete, honesty) =
        resolve_access_metadata(resp, stacked_incompleteness, 0);

    let mut all_reads = Vec::new();
    let mut all_writes = Vec::new();
    let mut seen_writers: HashSet<(String, String)> = HashSet::new();
    let mut all_writers = Vec::new();

    let mut unrecorded_sites = 0usize;
    for edge in &resp.items {
        if edge.edge_kind != EdgeKind::TaintFlow
            && matches!(edge.access_mode, None | Some(ResolveAccessMode::Unrecorded))
        {
            unrecorded_sites += 1;
        }
        let is_write = is_write_edge(repo_root, edge);
        let site = AccessSite {
            file_path: edge.source_file.clone(),
            symbol: edge.source_symbol.clone(),
            target_file: edge.target_file.clone(),
            target_symbol: edge.target_symbol.clone(),
            edge_kind: edge.edge_kind,
            access_kind: if is_write { "write" } else { "read" },
            confidence: edge.confidence.0,
        };
        if is_write {
            let key = (site.file_path.clone(), site.symbol.clone());
            if seen_writers.insert(key) {
                all_writers.push(site.clone());
            }
            all_writes.push(site);
        } else {
            all_reads.push(site);
        }
    }

    let read_count = all_reads.len();
    let write_count = all_writes.len();
    let writer_count = all_writers.len();

    let reads_capped = all_reads.len() > limit;
    let writes_capped = all_writes.len() > limit;
    let writers_capped = all_writers.len() > limit;

    all_reads.truncate(limit);
    all_writes.truncate(limit);
    all_writers.truncate(limit);

    let shown = all_reads.len().saturating_add(all_writes.len());
    let total = read_count
        .saturating_add(write_count)
        .saturating_add(resp.hidden as usize);
    let hidden = total.saturating_sub(shown);
    let truncated = resp.truncated || reads_capped || writes_capped || writers_capped;

    AccessReport {
        index_state: resp.index_state,
        recovery_action: resp.recovery_action.clone(),
        source_freshness: resp.source_freshness.clone(),
        target: target.to_string(),
        resolution,
        reads: all_reads,
        writes: all_writes,
        writers: all_writers,
        unrecorded: Vec::new(),
        read_count,
        write_count,
        writer_count,
        shown,
        total,
        hidden,
        truncated,
        walk_incomplete,
        honesty,
        unresolved_namesakes: resp.unresolved_namesakes.clone(),
        unrecorded_sites,
        tokens_used: resp.tokens_used,
    }
}

pub fn build_access_report_hydrated<F>(
    resp: &Response<ResolvedEdge>,
    stacked_incompleteness: Option<String>,
    target: &str,
    limit: usize,
    load_extraction: F,
) -> anyhow::Result<AccessReport>
where
    F: FnMut(&str) -> anyhow::Result<Option<Extraction>>,
{
    let hydration = hydrate_response_references(target, resp, load_extraction)?;
    let (resolution, walk_incomplete, honesty) =
        resolve_access_metadata(resp, stacked_incompleteness, hydration.truncated_files);

    let mut all_reads = Vec::new();
    let mut all_writes = Vec::new();
    let mut seen_writers: HashMap<(String, String), usize> = HashMap::new();
    let mut all_writers = Vec::new();
    let mut all_unrecorded = Vec::new();

    for edge in &resp.items {
        let hydrated_mode = hydration.modes.get(&edge_key(edge)).copied().flatten();
        let classified = classify_edge_access(edge, hydrated_mode);
        let site = AccessSite {
            file_path: edge.source_file.clone(),
            symbol: edge.source_symbol.clone(),
            target_file: edge.target_file.clone(),
            target_symbol: edge.target_symbol.clone(),
            edge_kind: edge.edge_kind,
            access_kind: classified.as_str(),
            confidence: edge.confidence.0,
        };
        match classified {
            ClassifiedAccess::Read => all_reads.push(site),
            ClassifiedAccess::Write => {
                push_unique_writer(&mut seen_writers, &mut all_writers, site.clone());
                all_writes.push(site);
            }
            ClassifiedAccess::ReadWrite => {
                push_unique_writer(&mut seen_writers, &mut all_writers, site.clone());
                all_writes.push(site.clone());
                all_reads.push(site);
            }
            ClassifiedAccess::Unrecorded => all_unrecorded.push(site),
        }
    }

    let read_count = all_reads.len();
    let write_count = all_writes.len();
    let writer_count = all_writers.len();
    let unrecorded_sites = all_unrecorded.len();

    let reads_capped = all_reads.len() > limit;
    let writes_capped = all_writes.len() > limit;
    let writers_capped = all_writers.len() > limit;
    let unrecorded_capped = all_unrecorded.len() > limit;

    all_reads.truncate(limit);
    all_writes.truncate(limit);
    all_writers.truncate(limit);
    all_unrecorded.truncate(limit);

    let shown = all_reads
        .len()
        .saturating_add(all_writes.len())
        .saturating_add(all_unrecorded.len());
    let total = read_count
        .saturating_add(write_count)
        .saturating_add(unrecorded_sites)
        .saturating_add(resp.hidden as usize);
    let hidden = total.saturating_sub(shown);
    let truncated = resp.truncated
        || reads_capped
        || writes_capped
        || writers_capped
        || unrecorded_capped
        || hydration.truncated_files > 0;

    Ok(AccessReport {
        index_state: resp.index_state,
        recovery_action: resp.recovery_action.clone(),
        source_freshness: resp.source_freshness.clone(),
        target: target.to_string(),
        resolution,
        reads: all_reads,
        writes: all_writes,
        writers: all_writers,
        unrecorded: all_unrecorded,
        read_count,
        write_count,
        writer_count,
        shown,
        total,
        hidden,
        truncated,
        walk_incomplete,
        honesty,
        unresolved_namesakes: resp.unresolved_namesakes.clone(),
        unrecorded_sites,
        tokens_used: resp.tokens_used,
    })
}

pub fn build_writers_report(
    resp: &Response<ResolvedEdge>,
    repo_root: Option<&Path>,
    stacked_incompleteness: Option<String>,
    target: &str,
    limit: usize,
) -> WritersReport {
    let (resolution, mut walk_incomplete, mut honesty) =
        resolve_access_metadata(resp, stacked_incompleteness, 0);

    let mut seen_writers: HashSet<(String, String)> = HashSet::new();
    let mut all_writers = Vec::new();

    let mut unrecorded_sites = 0usize;
    for edge in &resp.items {
        if edge.edge_kind != EdgeKind::TaintFlow
            && matches!(edge.access_mode, None | Some(ResolveAccessMode::Unrecorded))
        {
            unrecorded_sites += 1;
        }
        if !is_write_edge(repo_root, edge) {
            continue;
        }
        let key = (edge.source_file.clone(), edge.source_symbol.clone());
        if seen_writers.insert(key) {
            all_writers.push(AccessSite {
                file_path: edge.source_file.clone(),
                symbol: edge.source_symbol.clone(),
                target_file: edge.target_file.clone(),
                target_symbol: edge.target_symbol.clone(),
                edge_kind: edge.edge_kind,
                access_kind: "write",
                confidence: edge.confidence.0,
            });
        }
    }

    if resp.truncated || resp.hidden > 0 {
        let message = if resp.hidden > 0 {
            format!(
                "underlying impact walk was truncated ({} hidden edge(s) were not inspected for writes)",
                resp.hidden
            )
        } else {
            "underlying impact walk was truncated; uninspected edges may include writes".to_string()
        };
        walk_incomplete = devmap_analyze::combine_reasons(walk_incomplete, Some(message.clone()));
        honesty.push(HonestyCaveat::WalkCap {
            category: HonestyCategory::EdgeCap,
            count: (resp.hidden > 0).then_some(resp.hidden as usize),
            message,
        });
    }

    let writer_count = all_writers.len();
    let writers_capped = writer_count > limit;
    all_writers.truncate(limit);

    let shown = all_writers.len();
    let total = writer_count;
    let hidden = total.saturating_sub(shown);
    let truncated = resp.truncated || writers_capped;

    WritersReport {
        index_state: resp.index_state,
        recovery_action: resp.recovery_action.clone(),
        source_freshness: resp.source_freshness.clone(),
        target: target.to_string(),
        resolution,
        writers: all_writers,
        writer_count,
        shown,
        total,
        hidden,
        truncated,
        walk_incomplete,
        honesty,
        unresolved_namesakes: resp.unresolved_namesakes.clone(),
        unrecorded_sites,
        tokens_used: resp.tokens_used,
    }
}

pub fn build_writers_report_hydrated<F>(
    resp: &Response<ResolvedEdge>,
    stacked_incompleteness: Option<String>,
    target: &str,
    limit: usize,
    load_extraction: F,
) -> anyhow::Result<WritersReport>
where
    F: FnMut(&str) -> anyhow::Result<Option<Extraction>>,
{
    let hydration = hydrate_response_references(target, resp, load_extraction)?;
    let (resolution, mut walk_incomplete, mut honesty) =
        resolve_access_metadata(resp, stacked_incompleteness, hydration.truncated_files);

    let mut seen_writers: HashMap<(String, String), usize> = HashMap::new();
    let mut all_writers = Vec::new();
    let mut unrecorded_sites = 0usize;

    for edge in &resp.items {
        let hydrated_mode = hydration.modes.get(&edge_key(edge)).copied().flatten();
        let classified = classify_edge_access(edge, hydrated_mode);
        if classified == ClassifiedAccess::Unrecorded {
            unrecorded_sites += 1;
            continue;
        }
        if !classified.is_write() {
            continue;
        }
        push_unique_writer(
            &mut seen_writers,
            &mut all_writers,
            AccessSite {
                file_path: edge.source_file.clone(),
                symbol: edge.source_symbol.clone(),
                target_file: edge.target_file.clone(),
                target_symbol: edge.target_symbol.clone(),
                edge_kind: edge.edge_kind,
                access_kind: classified.as_str(),
                confidence: edge.confidence.0,
            },
        );
    }

    if resp.truncated || resp.hidden > 0 {
        let message = if resp.hidden > 0 {
            format!(
                "underlying impact walk was truncated ({} hidden edge(s) were not inspected for writes)",
                resp.hidden
            )
        } else {
            "underlying impact walk was truncated; uninspected edges may include writes".to_string()
        };
        walk_incomplete = devmap_analyze::combine_reasons(walk_incomplete, Some(message.clone()));
        honesty.push(HonestyCaveat::WalkCap {
            category: HonestyCategory::EdgeCap,
            count: (resp.hidden > 0).then_some(resp.hidden as usize),
            message,
        });
    }

    let writer_count = all_writers.len();
    let writers_capped = writer_count > limit;
    all_writers.truncate(limit);

    let shown = all_writers.len();
    let total = writer_count;
    let hidden = total.saturating_sub(shown);
    let truncated = resp.truncated || writers_capped || hydration.truncated_files > 0;

    Ok(WritersReport {
        index_state: resp.index_state,
        recovery_action: resp.recovery_action.clone(),
        source_freshness: resp.source_freshness.clone(),
        target: target.to_string(),
        resolution,
        writers: all_writers,
        writer_count,
        shown,
        total,
        hidden,
        truncated,
        walk_incomplete,
        honesty,
        unresolved_namesakes: resp.unresolved_namesakes.clone(),
        unrecorded_sites,
        tokens_used: resp.tokens_used,
    })
}

/// Classify whether an inbound edge represents a state write/mutation rather than
/// a read-only call or reference.
pub fn is_write_edge(repo_root: Option<&Path>, edge: &ResolvedEdge) -> bool {
    if edge.edge_kind == EdgeKind::TaintFlow {
        return true;
    }
    let short_source = short_symbol_name(&edge.source_symbol);
    let short_target = short_symbol_name(&edge.target_symbol);
    if has_mutator_prefix(short_source) && edge.edge_kind == EdgeKind::References {
        return true;
    }
    if edge.edge_kind == EdgeKind::References && !short_target.is_empty() {
        if let Some(root) = repo_root {
            if let Some(content) = read_repo_file_bounded(root, &edge.source_file) {
                if contains_assignment_to(&content, short_target) {
                    return true;
                }
            }
        }
    }
    false
}

fn short_symbol_name(qualified: &str) -> &str {
    let after_file = qualified.rsplit("::").next().unwrap_or(qualified);
    after_file.rsplit('.').next().unwrap_or(after_file)
}

fn has_mutator_prefix(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "set", "write", "update", "mutate", "modify", "reset", "clear", "delete", "remove",
        "append", "insert", "push", "pop", "store", "put", "inc", "dec", "add",
    ]
    .iter()
    .any(|prefix| {
        lower.starts_with(prefix)
            && (lower.len() == prefix.len()
                || name
                    .as_bytes()
                    .get(prefix.len())
                    .is_some_and(|b| *b == b'_' || b.is_ascii_uppercase()))
    })
}

fn read_repo_file_bounded(repo_root: &Path, rel_path: &str) -> Option<String> {
    if rel_path.is_empty() || rel_path.contains("..") {
        return None;
    }
    let full = repo_root.join(rel_path);
    let meta = std::fs::metadata(&full).ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return None;
    }
    std::fs::read_to_string(&full).ok()
}

/// Detect simple assignment/mutation syntax targeting `ident` (e.g. `ident =`,
/// `ident +=`, `ident++`, `ident--`) without mistaking `==`, `!=`, `<=`, `>=`,
/// or `:=` for writes to an existing symbol.
fn contains_assignment_to(source: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let bytes = source.as_bytes();
    let ident_bytes = ident.as_bytes();
    let mut start = 0;
    while let Some(pos) = source[start..].find(ident) {
        let idx = start + pos;
        let end = idx + ident_bytes.len();
        let left_ok = idx == 0 || !is_ident_byte(bytes[idx - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            let rest = source[end..].trim_start_matches([' ', '\t']);
            if rest.starts_with("++")
                || rest.starts_with("--")
                || rest.starts_with("+=")
                || rest.starts_with("-=")
                || rest.starts_with("*=")
                || rest.starts_with("/=")
                || rest.starts_with("%=")
                || rest.starts_with("&=")
                || rest.starts_with("|=")
                || rest.starts_with("^=")
                || (rest.starts_with('=') && !rest.starts_with("=="))
            {
                return true;
            }
        }
        start = end;
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use devmap_extract::model::{Confidence, EdgeKind};
    use devmap_resolve::model::ResolvedEdge;

    use super::{
        build_access_report, build_writers_report, contains_assignment_to, has_mutator_prefix,
    };
    use crate::model::{IndexState, ResolutionAvailability, Response, SourceFreshness};

    fn sample_edge(source_file: &str, source_symbol: &str, edge_kind: EdgeKind) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source_file.to_string(),
            target_file: "state.rs".to_string(),
            source_symbol: source_symbol.to_string(),
            target_symbol: "Counter".to_string(),
            edge_kind,
            confidence: Confidence(0.95),
            resolution: None,
            evidence: None,
            details: None,
            access_mode: None,
        }
    }

    fn sample_response(
        items: Vec<ResolvedEdge>,
        truncated: bool,
        hidden: u32,
    ) -> Response<ResolvedEdge> {
        let shown = items.len() as u32;
        Response {
            index_state: IndexState::Ready,
            recovery_action: None,
            source_freshness: SourceFreshness::unverified("test"),
            items,
            shown,
            hidden,
            total: shown.saturating_add(hidden),
            truncated,
            tokens_used: 42,
            resolution: ResolutionAvailability::Available,
            walk_incomplete: None,
            honesty: crate::honesty::HonestySummary::default(),
            rungs: None,
            dead_clusters: None,
            dead_clusters_truncated: 0,
            dead_clusters_incomplete: None,
            unreachable_files: None,
            unreachable_files_detailed: None,
            unwired_candidates: None,
            unwired_candidates_detailed: None,
            unwired_excluded: None,
            unwired_incomplete: None,
            excluded: None,
            unresolved_namesakes: None,
            note: None,
            scope: None,
            recovery: None,
            access_accounting: None,
            delta_basis: None,
        }
    }

    #[test]
    fn assignment_detector_distinguishes_writes_from_comparisons() {
        assert!(contains_assignment_to("Counter = 1", "Counter"));
        assert!(contains_assignment_to("Counter += 2", "Counter"));
        assert!(contains_assignment_to("Counter++", "Counter"));
        assert!(!contains_assignment_to("if Counter == 1 {}", "Counter"));
        assert!(!contains_assignment_to("if Counter != 1 {}", "Counter"));
        assert!(!contains_assignment_to("Counter := 1", "Counter"));
        assert!(!contains_assignment_to("MyCounter = 1", "Counter"));
    }

    #[test]
    fn mutator_prefix_matches_camel_and_snake_case() {
        assert!(has_mutator_prefix("SetCounter"));
        assert!(has_mutator_prefix("set_counter"));
        assert!(has_mutator_prefix("UpdateState"));
        assert!(!has_mutator_prefix("setup"));
        assert!(!has_mutator_prefix("GetCounter"));
    }

    #[test]
    fn access_and_writers_reports_forward_unbuilt_index_state_and_recovery_action() {
        use super::{build_access_report, build_writers_report};
        use crate::model::{IndexState, Request};
        use crate::StoreQueryEngine;

        let dir = std::env::temp_dir().join(format!(
            "devmap-query-access-unbuilt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = devmap_store::Store::open(dir.join("index.sqlite")).unwrap();
        let engine = StoreQueryEngine::new(&store);
        let resp = engine
            .impact(Request {
                query: "Counter".to_string(),
                token_budget: 2000,
                min_confidence: 0.0,
                max_depth: 2,
            })
            .unwrap();
        assert_eq!(resp.index_state, IndexState::Unbuilt);
        assert!(resp.recovery_action.is_some());

        let access = build_access_report(&resp, None, None, "Counter", 50);
        assert_eq!(access.index_state, IndexState::Unbuilt);
        assert!(access.recovery_action.is_some());
        let access_json = access.to_json();
        assert_eq!(access_json["index_state"], serde_json::json!("unbuilt"));
        assert!(access_json["recovery_action"]["command"].is_string());

        let writers = build_writers_report(&resp, None, None, "Counter", 50);
        assert_eq!(writers.index_state, IndexState::Unbuilt);
        assert!(writers.recovery_action.is_some());
        let writers_json = writers.to_json();
        assert_eq!(writers_json["index_state"], serde_json::json!("unbuilt"));
        assert!(writers_json["recovery_action"]["command"].is_string());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_heavy_writers_report_does_not_falsely_truncate_when_all_writers_fit() {
        let mut edges = Vec::new();
        for i in 0..5 {
            edges.push(sample_edge(
                &format!("readers/r{i}.rs"),
                &format!("read_counter_{i}"),
                EdgeKind::References,
            ));
        }
        edges.push(sample_edge(
            "writers/w1.rs",
            "set_counter_a",
            EdgeKind::References,
        ));
        edges.push(sample_edge(
            "writers/w2.rs",
            "update_counter_b",
            EdgeKind::References,
        ));

        let resp = sample_response(edges, false, 0);
        let writers = build_writers_report(&resp, None, None, "Counter", 2);

        assert!(
            !writers.truncated,
            "capped reads must not mark WritersReport truncated"
        );
        assert_eq!(writers.shown, 2);
        assert_eq!(writers.total, 2);
        assert_eq!(writers.hidden, 0);
        assert_eq!(writers.writer_count, 2);
    }

    #[test]
    fn access_and_writers_json_omit_items_shrink_payload_and_use_string_or_null_walk_incomplete() {
        let mut edges = Vec::new();
        for i in 0..8 {
            edges.push(sample_edge(
                &format!("src/readers/reader_{i}.rs"),
                &format!("read_counter_{i}"),
                EdgeKind::References,
            ));
        }
        for i in 0..4 {
            edges.push(sample_edge(
                &format!("src/writers/writer_{i}.rs"),
                &format!("set_counter_{i}"),
                EdgeKind::References,
            ));
        }

        let resp = sample_response(edges, false, 0);
        let access = build_access_report(&resp, None, None, "Counter", 50);
        let access_json = access.to_json();
        let writers = build_writers_report(&resp, None, None, "Counter", 50);
        let writers_json = writers.to_json();

        assert!(
            access_json.get("items").is_none(),
            "access must omit redundant items array"
        );
        assert!(
            writers_json.get("items").is_none(),
            "writers must omit redundant items array"
        );
        assert!(access_json.get("walk_incomplete_reason").is_none());
        assert!(writers_json.get("walk_incomplete_reason").is_none());
        assert!(access_json["walk_incomplete"].is_null());
        assert!(writers_json["walk_incomplete"].is_null());

        // Non-null walk_incomplete emits a JSON string and no walk_incomplete_reason.
        let incomplete_access = build_access_report(
            &resp,
            None,
            Some("delta lagging behind disk".to_string()),
            "Counter",
            50,
        )
        .to_json();
        assert_eq!(
            incomplete_access["walk_incomplete"],
            serde_json::json!("delta lagging behind disk")
        );
        assert!(incomplete_access.get("walk_incomplete_reason").is_none());

        let incomplete_writers = build_writers_report(
            &resp,
            None,
            Some("delta lagging behind disk".to_string()),
            "Counter",
            50,
        )
        .to_json();
        assert_eq!(
            incomplete_writers["walk_incomplete"],
            serde_json::json!("delta lagging behind disk")
        );
        assert!(incomplete_writers.get("walk_incomplete_reason").is_none());

        // Compare compact serialized bytes against legacy duplicated-items shape.
        let compact_writers_bytes = serde_json::to_string(&writers_json).unwrap().len();
        let mut legacy_writers = writers_json.clone();
        legacy_writers
            .as_object_mut()
            .unwrap()
            .insert("items".into(), writers_json["writers"].clone());
        let legacy_writers_bytes = serde_json::to_string(&legacy_writers).unwrap().len();
        let writers_reduction =
            (legacy_writers_bytes - compact_writers_bytes) as f64 / legacy_writers_bytes as f64;
        assert!(
            writers_reduction >= 0.40,
            "expected >=40% reduction on multi-site writers response, got {:.1}% ({compact_writers_bytes} vs {legacy_writers_bytes})",
            writers_reduction * 100.0
        );

        let compact_access_bytes = serde_json::to_string(&access_json).unwrap().len();
        let mut legacy_access = access_json.clone();
        let mut legacy_items = access_json["writes"].as_array().unwrap().clone();
        legacy_items.extend(access_json["reads"].as_array().unwrap().iter().cloned());
        legacy_access
            .as_object_mut()
            .unwrap()
            .insert("items".into(), serde_json::Value::Array(legacy_items));
        let legacy_access_bytes = serde_json::to_string(&legacy_access).unwrap().len();
        let access_reduction =
            (legacy_access_bytes - compact_access_bytes) as f64 / legacy_access_bytes as f64;
        assert!(
            access_reduction >= 0.35,
            "expected substantial reduction on multi-site access response, got {:.1}% ({compact_access_bytes} vs {legacy_access_bytes})",
            access_reduction * 100.0
        );
    }

    fn no_extractions(_path: &str) -> anyhow::Result<Option<devmap_extract::model::Extraction>> {
        Ok(None)
    }

    fn sample_edge_with_mode(
        source_file: &str,
        source_symbol: &str,
        edge_kind: EdgeKind,
        access_mode: Option<devmap_resolve::model::AccessMode>,
    ) -> ResolvedEdge {
        ResolvedEdge {
            source_file: source_file.to_string(),
            target_file: "state.rs".to_string(),
            source_symbol: source_symbol.to_string(),
            target_symbol: "state.rs::Counter".to_string(),
            edge_kind,
            confidence: Confidence(0.95),
            resolution: None,
            evidence: None,
            details: None,
            access_mode,
        }
    }

    fn extraction_with_ref(
        file_path: &str,
        enclosing_symbol: &str,
        name: &str,
        access_mode: Option<devmap_extract::model::AccessMode>,
    ) -> devmap_extract::model::Extraction {
        let mut ext: devmap_extract::model::Extraction =
            serde_json::from_value(serde_json::json!({
                "file_path": file_path,
                "language": "rust",
                "content_hash": 0,
                "engine": "ConfigScanner",
                "parse_outcome": "Clean",
                "symbols": [],
                "imports": [],
                "calls": [],
                "references": [],
                "routes": [],
                "literals": [],
                "diagnostics": [],
                "exports": []
            }))
            .unwrap();
        ext.references
            .push(devmap_extract::model::ExtractedReference {
                name: name.to_string(),
                kind: devmap_extract::model::ReferenceKind::Name,
                span: devmap_extract::model::Span {
                    start_byte: 0,
                    end_byte: name.len(),
                },
                enclosing_symbol: Some(enclosing_symbol.to_string()),
                assigned_to: None,
                receiver_expr: None,
                access_mode,
            });
        ext
    }

    #[test]
    fn unhydrated_edges_classify_as_unrecorded_instead_of_defaulting_to_read() {
        use super::{
            build_access_report_hydrated, build_writers_report_hydrated, classify_edge_access,
            ClassifiedAccess,
        };

        let ref_edge =
            sample_edge_with_mode("src/a.rs", "src/a.rs::inspect", EdgeKind::References, None);
        let call_edge =
            sample_edge_with_mode("src/b.rs", "src/b.rs::invoke", EdgeKind::Calls, None);
        assert_eq!(
            classify_edge_access(&ref_edge, None),
            ClassifiedAccess::Unrecorded
        );
        assert_eq!(
            classify_edge_access(&call_edge, None),
            ClassifiedAccess::Unrecorded
        );

        let resp = sample_response(vec![ref_edge, call_edge], false, 0);
        let access =
            build_access_report_hydrated(&resp, None, "Counter", 50, no_extractions).unwrap();
        assert_eq!(
            access.read_count, 0,
            "unhydrated edges must not default to read"
        );
        assert_eq!(access.write_count, 0);
        assert_eq!(access.writer_count, 0);
        assert_eq!(access.unrecorded_sites, 2);
        assert_eq!(access.unrecorded.len(), 2);
        assert!(access
            .unrecorded
            .iter()
            .all(|site| site.access_kind == "unrecorded"));

        let writers =
            build_writers_report_hydrated(&resp, None, "Counter", 50, no_extractions).unwrap();
        assert_eq!(writers.writer_count, 0);
        assert_eq!(writers.unrecorded_sites, 2);
    }

    #[test]
    fn hydrated_references_classify_read_write_and_read_write_from_ast() {
        use devmap_extract::model::{AccessMode as ExtractAccessMode, Extraction};

        use super::{build_access_report_hydrated, build_writers_report_hydrated};

        let edges = vec![
            sample_edge_with_mode("src/r.rs", "src/r.rs::peek", EdgeKind::References, None),
            sample_edge_with_mode("src/w.rs", "src/w.rs::bump", EdgeKind::References, None),
            sample_edge_with_mode("src/rw.rs", "src/rw.rs::inc", EdgeKind::References, None),
            sample_edge_with_mode("src/u.rs", "src/u.rs::legacy", EdgeKind::References, None),
        ];
        let resp = sample_response(edges, false, 0);

        let loader = |path: &str| -> anyhow::Result<Option<Extraction>> {
            Ok(match path {
                "src/r.rs" => Some(extraction_with_ref(
                    "src/r.rs",
                    "peek",
                    "Counter",
                    Some(ExtractAccessMode::Read),
                )),
                "src/w.rs" => Some(extraction_with_ref(
                    "src/w.rs",
                    "bump",
                    "Counter",
                    Some(ExtractAccessMode::Write),
                )),
                "src/rw.rs" => Some(extraction_with_ref(
                    "src/rw.rs",
                    "inc",
                    "Counter",
                    Some(ExtractAccessMode::ReadWrite),
                )),
                "src/u.rs" => Some(extraction_with_ref("src/u.rs", "legacy", "Counter", None)),
                _ => None,
            })
        };

        let access = build_access_report_hydrated(&resp, None, "Counter", 50, loader).unwrap();
        assert_eq!(access.read_count, 2);
        assert_eq!(access.write_count, 2);
        assert_eq!(access.writer_count, 2);
        assert_eq!(access.unrecorded_sites, 1);
        assert!(access
            .reads
            .iter()
            .any(|s| s.file_path == "src/r.rs" && s.access_kind == "read"));
        assert!(access
            .reads
            .iter()
            .any(|s| s.file_path == "src/rw.rs" && s.access_kind == "read_write"));
        assert!(access
            .writes
            .iter()
            .any(|s| s.file_path == "src/w.rs" && s.access_kind == "write"));
        assert!(access
            .writes
            .iter()
            .any(|s| s.file_path == "src/rw.rs" && s.access_kind == "read_write"));
        assert_eq!(access.unrecorded.len(), 1);
        assert_eq!(access.unrecorded[0].access_kind, "unrecorded");

        let writers = build_writers_report_hydrated(&resp, None, "Counter", 50, loader).unwrap();
        assert_eq!(writers.writer_count, 2);
        assert_eq!(writers.shown, 2);
        assert_eq!(writers.total, 2);
        assert_eq!(writers.hidden, 0);
        assert_eq!(writers.unrecorded_sites, 1);
        assert!(writers
            .writers
            .iter()
            .any(|s| s.file_path == "src/w.rs" && s.access_kind == "write"));
        assert!(writers
            .writers
            .iter()
            .any(|s| s.file_path == "src/rw.rs" && s.access_kind == "read_write"));
    }

    #[test]
    fn writers_report_separates_totals_from_hidden_impact_reads_and_exposes_truncation_honesty() {
        use devmap_resolve::model::AccessMode as ResolveAccessMode;

        use super::build_writers_report_hydrated;
        use crate::honesty::{HonestyCategory, HonestyCaveat};

        let edges = vec![
            sample_edge_with_mode(
                "src/r1.rs",
                "src/r1.rs::read_one",
                EdgeKind::References,
                Some(ResolveAccessMode::Read),
            ),
            sample_edge_with_mode(
                "src/r2.rs",
                "src/r2.rs::read_two",
                EdgeKind::References,
                Some(ResolveAccessMode::Read),
            ),
        ];
        // Simulate a high-fan-in target like StoreQueryEngine with 1183 hidden impact edges
        // and 0 writers among the inspected items.
        let resp = sample_response(edges, true, 1183);
        let writers =
            build_writers_report_hydrated(&resp, None, "StoreQueryEngine", 50, no_extractions)
                .unwrap();

        assert_eq!(writers.writer_count, 0);
        assert_eq!(writers.shown, 0);
        assert_eq!(
            writers.total, 0,
            "WritersReport.total must reflect writers only and never add resp.hidden"
        );
        assert_eq!(
            writers.hidden, 0,
            "WritersReport.hidden must reflect hidden writers only"
        );
        assert!(writers.truncated);
        let walk = writers
            .walk_incomplete
            .as_deref()
            .expect("impact truncation must be surfaced in walk_incomplete");
        assert!(walk.contains("1183"), "walk_incomplete: {walk}");
        assert!(
            writers.honesty.caveats.iter().any(|c| matches!(
                c,
                HonestyCaveat::WalkCap {
                    category: HonestyCategory::EdgeCap,
                    count: Some(1183),
                    ..
                }
            )),
            "honesty must record impact truncation WalkCap: {:?}",
            writers.honesty
        );
    }

    #[test]
    fn access_and_writers_json_forward_source_freshness_honesty_and_unresolved_namesakes() {
        use devmap_resolve::model::AccessMode as ResolveAccessMode;

        use super::{build_access_report_hydrated, build_writers_report_hydrated};
        use crate::honesty::HonestyCaveat;
        use crate::model::{UnresolvedNamesakes, UnresolvedSite};

        let edges = vec![sample_edge_with_mode(
            "src/w.rs",
            "src/w.rs::mutate",
            EdgeKind::References,
            Some(ResolveAccessMode::Write),
        )];
        let mut resp = sample_response(edges, false, 0);
        resp.source_freshness = SourceFreshness::verified(true, 7);
        resp.honesty.push(HonestyCaveat::DepthStop {
            depth: 2,
            message: "stopped at depth 2".to_string(),
        });
        resp.honesty.omitted_by_depth.insert(1, 5);
        resp.unresolved_namesakes = Some(UnresolvedNamesakes {
            generation_id: 7,
            names: vec!["Counter".to_string()],
            names_not_checked: 0,
            sites: vec![UnresolvedSite {
                source_file: "src/dyn.rs".to_string(),
                source_symbol: "src/dyn.rs::dynamic_use".to_string(),
                callee_name: "Counter".to_string(),
                receiver: None,
                classification: "unresolved".to_string(),
                withheld: None,
            }],
            sites_omitted: 0,
            other_language_sites: 0,
            truncated: false,
        });

        let access_json = build_access_report_hydrated(&resp, None, "Counter", 50, no_extractions)
            .unwrap()
            .to_json();
        let writers_json =
            build_writers_report_hydrated(&resp, None, "Counter", 50, no_extractions)
                .unwrap()
                .to_json();

        for (label, json) in [("access", &access_json), ("writers", &writers_json)] {
            assert_eq!(
                json["source_freshness"]["fresh"],
                serde_json::json!(true),
                "{label} must forward source_freshness"
            );
            assert_eq!(
                json["source_freshness"]["generation_id"],
                serde_json::json!(7),
                "{label} must forward source_freshness.generation_id"
            );
            assert_eq!(
                json["honesty"]["caveats"][0]["kind"],
                serde_json::json!("depth_stop"),
                "{label} must forward honesty.caveats"
            );
            assert_eq!(
                json["honesty"]["omitted_by_depth"]["1"],
                serde_json::json!(5),
                "{label} must forward honesty.omitted_by_depth"
            );
            assert_eq!(
                json["unresolved_namesakes"]["sites"][0]["callee_name"],
                serde_json::json!("Counter"),
                "{label} must forward unresolved_namesakes"
            );
            assert_eq!(
                json["unrecorded_sites"],
                serde_json::json!(0),
                "{label} must not conflate unresolved_namesakes with unrecorded_sites"
            );
        }
    }

    #[test]
    fn legacy_builders_count_unrecorded_edges_instead_of_hardcoding_zero() {
        use devmap_resolve::model::AccessMode as ResolveAccessMode;

        let edges = vec![
            sample_edge_with_mode(
                "src/r.rs",
                "src/r.rs::read_one",
                EdgeKind::References,
                Some(ResolveAccessMode::Read),
            ),
            sample_edge_with_mode(
                "src/u1.rs",
                "src/u1.rs::inspect",
                EdgeKind::References,
                None,
            ),
            sample_edge_with_mode(
                "src/u2.rs",
                "src/u2.rs::set_counter",
                EdgeKind::References,
                Some(ResolveAccessMode::Unrecorded),
            ),
        ];
        let resp = sample_response(edges, false, 0);

        let access = build_access_report(&resp, None, None, "Counter", 50);
        assert_eq!(
            access.unrecorded_sites, 2,
            "legacy build_access_report must count edges without concrete access_mode"
        );

        let writers = build_writers_report(&resp, None, None, "Counter", 50);
        assert_eq!(
            writers.unrecorded_sites, 2,
            "legacy build_writers_report must count edges without concrete access_mode"
        );
    }
}
