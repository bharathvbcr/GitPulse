//! Offline SCIP index ingestion adapter for `DEVMAP_EXP_HYBRID_ENRICH=1`.
//!
//! Imports compiler-verified caller-to-callee edges strictly for sites still
//! recorded as [`UnresolvedClass::UninferredReceiver`] or
//! [`UnresolvedClass::UnresolvedMember`] in the unresolved ledger. Syntax edges
//! are never modified, and missing, unreadable, corrupt, or disagreeing SCIP
//! indexes never fall through to bare-name [`Resolution::UniqueGlobal`] guesses.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use devmap_extract::model::{EdgeKind, ExtractedSymbol, Extraction, SymbolKind};
use serde::{Deserialize, Serialize};

use crate::lsp::{
    location_byte_in_source, names_symbol_at, query_byte, LineIndex, LSP_PASS_BUDGET,
};
use crate::model::{
    Resolution, ResolutionResult, ResolvedEdge, UnresolvedClass, UnresolvedKind,
    UnresolvedReference,
};

/// Environment variable gating the selective hybrid tree-sitter + SCIP/LSP
/// build-time enrichment study. Off by default.
pub const EXP_HYBRID_ENRICH_ENV: &str = "DEVMAP_EXP_HYBRID_ENRICH";

/// Optional environment variable specifying one or more offline SCIP index
/// files (`.scip` protobuf or `.json` SCIP dump), separated by the platform
/// path separator (`:` on Unix, `;` on Windows) or commas.
pub const SCIP_INDEX_ENV: &str = "DEVMAP_SCIP_INDEX";

/// Hard size cap on a single offline SCIP index file (256 MiB).
pub const SCIP_MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// SCIP `SymbolRole.Definition` bitmask (from `sourcegraph/scip` `scip.proto`).
const SCIP_ROLE_DEFINITION: u64 = 0x1;

/// Parse a boolean experimental env var value strictly default-off.
pub fn parse_env_flag(value: Option<&str>) -> bool {
    match value {
        Some(raw) => matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        None => false,
    }
}

/// Whether `DEVMAP_EXP_HYBRID_ENRICH` is enabled in the current process
/// environment. Always returns `false` when unset.
pub fn hybrid_enrich_enabled() -> bool {
    parse_env_flag(std::env::var(EXP_HYBRID_ENRICH_ENV).ok().as_deref())
}

/// Discover offline SCIP index files from `DEVMAP_SCIP_INDEX` or standard
/// repository locations (`<repo_root>/index.scip`).
pub fn discover_scip_index_paths(repo_root: &Path) -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var(SCIP_INDEX_ENV) {
        let mut paths = Vec::new();
        for part in std::env::split_paths(&raw) {
            if !part.as_os_str().is_empty() {
                paths.push(part);
            }
        }
        if !paths.is_empty() {
            return paths;
        }
    }
    let default_index = repo_root.join("index.scip");
    if default_index.is_file() {
        vec![default_index]
    } else {
        Vec::new()
    }
}

/// Configuration for the offline SCIP index ingestion pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScipEnrichmentConfig {
    /// Explicit offline `.scip` or JSON SCIP index files to ingest.
    pub index_paths: Vec<PathBuf>,
    /// Wall-clock budget for the SCIP ingestion pass.
    pub pass_budget: Duration,
    /// Maximum file size allowed per SCIP index file.
    pub max_file_bytes: u64,
}

impl Default for ScipEnrichmentConfig {
    fn default() -> Self {
        Self {
            index_paths: Vec::new(),
            pass_budget: LSP_PASS_BUDGET,
            max_file_bytes: SCIP_MAX_FILE_BYTES,
        }
    }
}

/// Why an offline SCIP index file did not contribute edges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScipDidNotRun {
    MissingIndex,
    OversizedIndex { bytes: u64, limit_bytes: u64 },
    ReadFailed(String),
    DecodeFailed(String),
    TimedOut,
}

impl ScipDidNotRun {
    pub fn label(&self) -> &'static str {
        match self {
            ScipDidNotRun::MissingIndex => "missing_index",
            ScipDidNotRun::OversizedIndex { .. } => "oversized_index",
            ScipDidNotRun::ReadFailed(_) => "read_failed",
            ScipDidNotRun::DecodeFailed(_) => "decode_failed",
            ScipDidNotRun::TimedOut => "timed_out",
        }
    }
}

/// Per-index status recorded by the SCIP ingestion pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipIndexStatus {
    pub path: String,
    pub indexer: Option<String>,
    pub indexer_version: Option<String>,
    pub documents: usize,
    pub definitions_mapped: usize,
    pub ran: bool,
    pub did_not_run: Option<ScipDidNotRun>,
}

/// Summary report emitted by [`enrich_with_scip_indexes`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipPassReport {
    pub indexes: Vec<ScipIndexStatus>,
    pub eligible_sites: usize,
    pub sites_resolved: usize,
    pub edges_added: usize,
    pub sites_left_unresolved: usize,
    /// Eligible sites the pass never looked up, because its time ran out or no
    /// index could be read. They are not sites the indexes had no answer for.
    #[serde(default)]
    pub sites_not_examined: usize,
    pub elapsed_ms: u64,
}

/// Whether an unresolved site is eligible for selective hybrid SCIP enrichment.
///
/// Strictly limited to `uninferred_receiver` and `unresolved_member` sites.
pub fn site_is_scip_eligible(site: &UnresolvedReference) -> bool {
    matches!(site.kind, UnresolvedKind::Call | UnresolvedKind::Reference)
        && matches!(
            site.class,
            UnresolvedClass::UninferredReceiver | UnresolvedClass::UnresolvedMember
        )
}

/// Provenance string stored in `ResolvedEdge::details` for SCIP edges so
/// syntax edges, LSP edges, and SCIP edges remain auditable and separable.
pub fn scip_edge_details(indexer: &str, indexer_version: &str) -> String {
    if indexer_version.is_empty() {
        format!("scip:{indexer}")
    } else {
        format!("scip:{indexer} {indexer_version}")
    }
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency SCIP protobuf + JSON decoder (sourcegraph/scip)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScipIndex {
    #[serde(default)]
    pub metadata: ScipMetadata,
    #[serde(default)]
    pub documents: Vec<ScipDocument>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScipMetadata {
    #[serde(default)]
    pub tool_info: ScipToolInfo,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScipToolInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScipDocument {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub occurrences: Vec<ScipOccurrence>,
    #[serde(default)]
    pub symbols: Vec<ScipSymbolInfo>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScipOccurrence {
    #[serde(default)]
    pub range: Vec<i32>,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub symbol_roles: u64,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScipSymbolInfo {
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub relationships: Vec<ScipRelationship>,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ScipRelationship {
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub is_implementation: bool,
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let byte = buf[*pos];
        *pos += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift > 63 {
            return Err("corrupt protobuf varint in SCIP index".into());
        }
    }
    Err("truncated protobuf varint in SCIP index".into())
}

enum WireValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

fn next_field<'a>(buf: &'a [u8], pos: &mut usize) -> Result<Option<(u32, WireValue<'a>)>, String> {
    if *pos >= buf.len() {
        return Ok(None);
    }
    let tag = read_varint(buf, pos)?;
    let field_num = (tag >> 3) as u32;
    let wire_type = (tag & 0x7) as u8;
    match wire_type {
        0 => {
            let val = read_varint(buf, pos)?;
            Ok(Some((field_num, WireValue::Varint(val))))
        }
        1 => {
            if *pos + 8 > buf.len() {
                return Err("truncated fixed64 field in SCIP index".into());
            }
            *pos += 8;
            Ok(Some((field_num, WireValue::Fixed)))
        }
        2 => {
            let len = read_varint(buf, pos)?;
            // A corrupt length can exceed the address space, so never add it
            // to `pos` unchecked.
            let end = usize::try_from(len)
                .ok()
                .and_then(|len| pos.checked_add(len))
                .filter(|end| *end <= buf.len())
                .ok_or("truncated length-delimited field in SCIP index")?;
            let slice = &buf[*pos..end];
            *pos = end;
            Ok(Some((field_num, WireValue::Bytes(slice))))
        }
        5 => {
            if *pos + 4 > buf.len() {
                return Err("truncated fixed32 field in SCIP index".into());
            }
            *pos += 4;
            Ok(Some((field_num, WireValue::Fixed)))
        }
        other => Err(format!(
            "unsupported protobuf wire type {other} in SCIP index"
        )),
    }
}

fn decode_packed_i32(buf: &[u8]) -> Result<Vec<i32>, String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let v = read_varint(buf, &mut pos)?;
        out.push(v as u32 as i32);
    }
    Ok(out)
}

fn decode_tool_info(buf: &[u8]) -> Result<ScipToolInfo, String> {
    let mut info = ScipToolInfo::default();
    let mut pos = 0;
    while let Some((field, val)) = next_field(buf, &mut pos)? {
        match (field, val) {
            (1, WireValue::Bytes(b)) => info.name = String::from_utf8_lossy(b).into_owned(),
            (2, WireValue::Bytes(b)) => info.version = String::from_utf8_lossy(b).into_owned(),
            _ => {}
        }
    }
    Ok(info)
}

fn decode_metadata(buf: &[u8]) -> Result<ScipMetadata, String> {
    let mut meta = ScipMetadata::default();
    let mut pos = 0;
    while let Some((field, val)) = next_field(buf, &mut pos)? {
        if let (2, WireValue::Bytes(b)) = (field, val) {
            meta.tool_info = decode_tool_info(b)?;
        }
    }
    Ok(meta)
}

fn decode_relationship(buf: &[u8]) -> Result<ScipRelationship, String> {
    let mut rel = ScipRelationship::default();
    let mut pos = 0;
    while let Some((field, val)) = next_field(buf, &mut pos)? {
        match (field, val) {
            (1, WireValue::Bytes(b)) => rel.symbol = String::from_utf8_lossy(b).into_owned(),
            (3, WireValue::Varint(v)) => rel.is_implementation = v != 0,
            _ => {}
        }
    }
    Ok(rel)
}

fn decode_symbol_info(buf: &[u8]) -> Result<ScipSymbolInfo, String> {
    let mut info = ScipSymbolInfo::default();
    let mut pos = 0;
    while let Some((field, val)) = next_field(buf, &mut pos)? {
        match (field, val) {
            (1, WireValue::Bytes(b)) => info.symbol = String::from_utf8_lossy(b).into_owned(),
            (4, WireValue::Bytes(b)) => info.relationships.push(decode_relationship(b)?),
            _ => {}
        }
    }
    Ok(info)
}

fn decode_occurrence(buf: &[u8]) -> Result<ScipOccurrence, String> {
    let mut occ = ScipOccurrence::default();
    let mut pos = 0;
    while let Some((field, val)) = next_field(buf, &mut pos)? {
        match (field, val) {
            (1, WireValue::Bytes(b)) => occ.range.extend(decode_packed_i32(b)?),
            (1, WireValue::Varint(v)) => occ.range.push(v as u32 as i32),
            (2, WireValue::Bytes(b)) => occ.symbol = String::from_utf8_lossy(b).into_owned(),
            (3, WireValue::Varint(v)) => occ.symbol_roles = v,
            _ => {}
        }
    }
    Ok(occ)
}

fn decode_document(buf: &[u8]) -> Result<ScipDocument, String> {
    let mut doc = ScipDocument::default();
    let mut pos = 0;
    while let Some((field, val)) = next_field(buf, &mut pos)? {
        match (field, val) {
            (1, WireValue::Bytes(b)) => doc.relative_path = String::from_utf8_lossy(b).into_owned(),
            (2, WireValue::Bytes(b)) => doc.occurrences.push(decode_occurrence(b)?),
            (3, WireValue::Bytes(b)) => doc.symbols.push(decode_symbol_info(b)?),
            (4, WireValue::Bytes(b)) => doc.language = String::from_utf8_lossy(b).into_owned(),
            _ => {}
        }
    }
    Ok(doc)
}

/// Decode a SCIP index from either binary protobuf (`.scip`) or JSON dump.
pub fn decode_scip_bytes(raw: &[u8]) -> Result<ScipIndex, String> {
    let trimmed = raw
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &raw[i..])
        .unwrap_or(&[]);
    if trimmed.starts_with(b"{") {
        return serde_json::from_slice::<ScipIndex>(trimmed)
            .map_err(|err| format!("invalid SCIP JSON: {err}"));
    }
    let mut index = ScipIndex::default();
    let mut pos = 0;
    while let Some((field, val)) = next_field(raw, &mut pos)? {
        match (field, val) {
            (1, WireValue::Bytes(b)) => index.metadata = decode_metadata(b)?,
            (2, WireValue::Bytes(b)) => index.documents.push(decode_document(b)?),
            _ => {}
        }
    }
    Ok(index)
}

fn normalize_scip_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced.strip_prefix("./").unwrap_or(&replaced).to_string()
}

/// Unpack a SCIP 3- or 4-element range into `(start_line, start_col, end_line, end_col)`.
fn unpack_scip_range(range: &[i32]) -> Option<(u32, u32, u32, u32)> {
    match range {
        [sl, sc, ec] if *sl >= 0 && *sc >= 0 && *ec >= 0 => {
            Some((*sl as u32, *sc as u32, *sl as u32, *ec as u32))
        }
        [sl, sc, el, ec] if *sl >= 0 && *sc >= 0 && *el >= 0 && *ec >= 0 => {
            Some((*sl as u32, *sc as u32, *el as u32, *ec as u32))
        }
        _ => None,
    }
}

fn map_definition_to_callable(
    file: &str,
    line: u32,
    col: u32,
    symbols_by_file: &BTreeMap<&str, Vec<&ExtractedSymbol>>,
    sources: &BTreeMap<String, String>,
) -> Option<(String, String)> {
    let symbols = symbols_by_file.get(file)?;
    let source = sources.get(file)?;
    let start_byte = location_byte_in_source(source, line, col);
    let symbol = symbols
        .iter()
        .filter(|sym| sym.span.start_byte <= start_byte && start_byte < sym.span.end_byte)
        .min_by_key(|sym| sym.span.end_byte - sym.span.start_byte)?;
    if !matches!(symbol.kind, SymbolKind::Function | SymbolKind::Method)
        || !names_symbol_at(source, start_byte, &symbol.name)
    {
        return None;
    }
    Some((file.to_string(), symbol.qualified_name.clone()))
}

#[derive(Debug, Clone)]
struct ScipRefSpan {
    start_line: u32,
    start_col: u32,
    end_line: u32,
    end_col: u32,
    symbol: String,
    indexer: String,
    indexer_version: String,
}

impl ScipRefSpan {
    fn contains(&self, line: u32, col: u32) -> bool {
        if line < self.start_line || line > self.end_line {
            return false;
        }
        if line == self.start_line && col < self.start_col {
            return false;
        }
        if line == self.end_line && col >= self.end_col.max(self.start_col + 1) {
            return false;
        }
        true
    }
}

/// Enrich `resolution` using one or more offline SCIP index files.
///
/// Strictly imports edges for sites in `resolution.unresolved` whose class is
/// `UninferredReceiver` or `UnresolvedMember`. Deterministic syntax edges are
/// never modified, and missing/corrupt/disagreeing indexes never fall back to
/// `UniqueGlobal`.
pub fn enrich_with_scip_indexes(
    extractions: &[Extraction],
    sources: &BTreeMap<String, String>,
    resolution: &mut ResolutionResult,
    config: &ScipEnrichmentConfig,
) -> ScipPassReport {
    let started = Instant::now();
    let deadline = started + config.pass_budget;

    let eligible_indices: Vec<usize> = resolution
        .unresolved
        .iter()
        .enumerate()
        .filter(|(_, site)| site_is_scip_eligible(site))
        .map(|(idx, _)| idx)
        .collect();

    let mut report = ScipPassReport {
        eligible_sites: eligible_indices.len(),
        sites_left_unresolved: resolution.unresolved.len(),
        sites_not_examined: eligible_indices.len(),
        ..ScipPassReport::default()
    };

    if config.index_paths.is_empty() || eligible_indices.is_empty() {
        report.elapsed_ms = started.elapsed().as_millis() as u64;
        return report;
    }

    let symbols_by_file: BTreeMap<&str, Vec<&ExtractedSymbol>> = extractions
        .iter()
        .map(|ext| (ext.file_path.as_str(), ext.symbols.iter().collect()))
        .collect();

    // SCIP symbol -> set of in-repo callable `(file, qualified_name)` targets.
    let mut defs_by_scip_symbol: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    // Interface/trait SCIP symbol -> implementing SCIP symbols.
    let mut impls_by_scip_symbol: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // Source file -> reference occurrences indexed by start_line for fast lookup.
    let mut refs_by_file_line: BTreeMap<(String, u32), Vec<ScipRefSpan>> = BTreeMap::new();

    for path in &config.index_paths {
        let display = path.display().to_string();
        if Instant::now() >= deadline {
            report.indexes.push(ScipIndexStatus {
                path: display,
                did_not_run: Some(ScipDidNotRun::TimedOut),
                ..ScipIndexStatus::default()
            });
            continue;
        }
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                report.indexes.push(ScipIndexStatus {
                    path: display,
                    did_not_run: Some(ScipDidNotRun::MissingIndex),
                    ..ScipIndexStatus::default()
                });
                continue;
            }
            Err(err) => {
                report.indexes.push(ScipIndexStatus {
                    path: display,
                    did_not_run: Some(ScipDidNotRun::ReadFailed(err.to_string())),
                    ..ScipIndexStatus::default()
                });
                continue;
            }
        };
        if meta.len() > config.max_file_bytes {
            report.indexes.push(ScipIndexStatus {
                path: display,
                did_not_run: Some(ScipDidNotRun::OversizedIndex {
                    bytes: meta.len(),
                    limit_bytes: config.max_file_bytes,
                }),
                ..ScipIndexStatus::default()
            });
            continue;
        }
        let raw = match std::fs::read(path) {
            Ok(raw) => raw,
            Err(err) => {
                report.indexes.push(ScipIndexStatus {
                    path: display,
                    did_not_run: Some(ScipDidNotRun::ReadFailed(err.to_string())),
                    ..ScipIndexStatus::default()
                });
                continue;
            }
        };
        let index = match decode_scip_bytes(&raw) {
            Ok(index) => index,
            Err(err) => {
                report.indexes.push(ScipIndexStatus {
                    path: display,
                    did_not_run: Some(ScipDidNotRun::DecodeFailed(err)),
                    ..ScipIndexStatus::default()
                });
                continue;
            }
        };

        let indexer_name = if index.metadata.tool_info.name.is_empty() {
            "scip".to_string()
        } else {
            index.metadata.tool_info.name.clone()
        };
        let indexer_version = index.metadata.tool_info.version.clone();
        let mut defs_mapped = 0usize;

        for doc in &index.documents {
            let rel = normalize_scip_path(&doc.relative_path);
            for sym_info in &doc.symbols {
                if sym_info.symbol.is_empty() || sym_info.symbol.starts_with("local ") {
                    continue;
                }
                for rel_edge in &sym_info.relationships {
                    if rel_edge.is_implementation && !rel_edge.symbol.is_empty() {
                        impls_by_scip_symbol
                            .entry(rel_edge.symbol.clone())
                            .or_default()
                            .insert(sym_info.symbol.clone());
                    }
                }
            }
            for occ in &doc.occurrences {
                if occ.symbol.is_empty() || occ.symbol.starts_with("local ") {
                    continue;
                }
                let Some((sl, sc, el, ec)) = unpack_scip_range(&occ.range) else {
                    continue;
                };
                if (occ.symbol_roles & SCIP_ROLE_DEFINITION) != 0 {
                    if let Some(target) =
                        map_definition_to_callable(&rel, sl, sc, &symbols_by_file, sources)
                    {
                        if defs_by_scip_symbol
                            .entry(occ.symbol.clone())
                            .or_default()
                            .insert(target)
                        {
                            defs_mapped += 1;
                        }
                    }
                } else {
                    refs_by_file_line
                        .entry((rel.clone(), sl))
                        .or_default()
                        .push(ScipRefSpan {
                            start_line: sl,
                            start_col: sc,
                            end_line: el,
                            end_col: ec,
                            symbol: occ.symbol.clone(),
                            indexer: indexer_name.clone(),
                            indexer_version: indexer_version.clone(),
                        });
                }
            }
        }

        report.indexes.push(ScipIndexStatus {
            path: display,
            indexer: Some(indexer_name),
            indexer_version: (!indexer_version.is_empty()).then_some(indexer_version),
            documents: index.documents.len(),
            definitions_mapped: defs_mapped,
            ran: true,
            did_not_run: None,
        });
    }

    if defs_by_scip_symbol.is_empty() || refs_by_file_line.is_empty() {
        report.elapsed_ms = started.elapsed().as_millis() as u64;
        return report;
    }

    let mut line_indexes: BTreeMap<&str, LineIndex> = BTreeMap::new();
    let mut decisions: BTreeMap<usize, Resolution> = BTreeMap::new();

    for index in eligible_indices {
        if Instant::now() >= deadline {
            break;
        }
        report.sites_not_examined -= 1;
        let site = &resolution.unresolved[index];
        let Some((key, source, byte)) = sources
            .get_key_value(site.source_file.as_str())
            .and_then(|(k, s)| query_byte(s, site).map(|b| (k.as_str(), s, b)))
        else {
            continue;
        };
        let (line, col) = line_indexes
            .entry(key)
            .or_insert_with(|| LineIndex::new(source))
            .position(source, byte);

        let Some(candidates_on_line) = refs_by_file_line.get(&(site.source_file.clone(), line))
        else {
            continue;
        };

        // Match occurrences covering `(line, col)`. If multiple SCIP indexes
        // disagree on the target set for the same site, abstain honestly.
        let mut matched_targets: Option<BTreeSet<(String, String)>> = None;
        let mut chosen_indexer: Option<(String, String)> = None;
        let mut disagreed = false;

        for occ in candidates_on_line {
            if !occ.contains(line, col) {
                continue;
            }
            let mut targets = BTreeSet::new();
            if let Some(direct) = defs_by_scip_symbol.get(&occ.symbol) {
                targets.extend(direct.iter().cloned());
            } else if let Some(impl_syms) = impls_by_scip_symbol.get(&occ.symbol) {
                for impl_sym in impl_syms {
                    if let Some(impl_defs) = defs_by_scip_symbol.get(impl_sym) {
                        targets.extend(impl_defs.iter().cloned());
                    }
                }
            }
            if targets.is_empty() {
                continue;
            }
            match &matched_targets {
                None => {
                    matched_targets = Some(targets);
                    chosen_indexer = Some((occ.indexer.clone(), occ.indexer_version.clone()));
                }
                Some(prev) if prev == &targets => {}
                Some(_) => {
                    disagreed = true;
                    break;
                }
            }
        }

        if disagreed {
            continue;
        }
        let (Some(targets), Some((indexer, indexer_version))) = (matched_targets, chosen_indexer)
        else {
            continue;
        };

        let decided = match targets.len() {
            0 => continue,
            1 => {
                let (target_file, target_symbol) = targets.into_iter().next().expect("len 1");
                Resolution::Scip {
                    target_symbol,
                    target_file,
                    indexer,
                    indexer_version,
                }
            }
            _ => Resolution::ScipDispatch {
                candidates: targets.into_iter().collect::<Vec<_>>().into(),
                indexer,
                indexer_version,
            },
        };
        decisions.insert(index, decided);
    }

    if !decisions.is_empty() {
        let pending: Vec<(usize, UnresolvedReference)> =
            resolution.unresolved.iter().cloned().enumerate().collect();
        let mut keep = Vec::with_capacity(pending.len());
        let mut edges_added = 0usize;
        let mut sites_resolved = 0usize;
        for (index, site) in pending {
            let Some(decided) = decisions.remove(&index) else {
                keep.push(site);
                continue;
            };
            sites_resolved += 1;
            let decided_arc = Arc::new(decided);
            match decided_arc.as_ref() {
                Resolution::Scip {
                    target_symbol,
                    target_file,
                    indexer,
                    indexer_version,
                } => {
                    let details = Some(scip_edge_details(indexer, indexer_version));
                    resolution.edges.push(ResolvedEdge::resolved(
                        site.source_file.clone(),
                        target_file.clone(),
                        site.source_symbol.clone(),
                        target_symbol.clone(),
                        EdgeKind::Calls,
                        Arc::clone(&decided_arc),
                        details,
                    ));
                    edges_added += 1;
                }
                Resolution::ScipDispatch {
                    candidates,
                    indexer,
                    indexer_version,
                } => {
                    let details = Some(scip_edge_details(indexer, indexer_version));
                    for (target_file, target_symbol) in candidates.iter() {
                        resolution.edges.push(ResolvedEdge::resolved(
                            site.source_file.clone(),
                            target_file.clone(),
                            site.source_symbol.clone(),
                            target_symbol.clone(),
                            EdgeKind::Calls,
                            Arc::clone(&decided_arc),
                            details.clone(),
                        ));
                        edges_added += 1;
                    }
                }
                _ => {}
            }
        }
        resolution.unresolved = keep;
        report.sites_resolved = sites_resolved;
        report.edges_added = edges_added;
    }

    report.sites_left_unresolved = resolution.unresolved.len();
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}
