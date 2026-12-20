//! Static semantic-conflict interference analysis (`DEVMAP_EXP_SEMANTIC_CONFLICT`).
//!
//! Deterministic, zero-network static interference pass for [`crate::merge_queue`] combining:
//! - Bounded multi-hop (up to 2-hop) cross-branch caller-callee mutation and new call-site
//!   interference (`arXiv:2310.04269`).
//! - Tree-sitter AST signature and contract drift detection across branches (parameter lists,
//!   return types, exported methods/functions) backed by `devmap-extract` across all 35 linked
//!   tree-sitter grammars.
//! - Shared-state override assignment (OA) analysis with an opt-in ablation between unaliased
//!   field/state matching (`arXiv:2310.04269`) and scoped receiver/owner alias filtering
//!   (`arXiv:2507.20081`).
//!
//! Enabled by default in [`SemanticConflictMode::Hybrid`]. Set `DEVMAP_EXP_SEMANTIC_CONFLICT=off`
//! to explicitly disable the pass (recorded in `MergeQueuePlanReport`). When built without the
//! `parse` feature, or when any file/byte cap is exceeded, analysis fails closed with
//! `verified = false`, `status = "degraded"`, `has_conflicts = None`, and an explicit
//! `degraded_reason`.

use crate::context_pack::parse_exp_flag;
use crate::merge_queue::PrecollectedMergeTarget;
#[cfg(feature = "parse")]
use crate::stacked::run_git_checked;
use devmap_store::CsrGraphReader;
use serde::{Deserialize, Serialize};
#[cfg(feature = "parse")]
use std::collections::{BTreeMap, HashSet};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::Instant;

#[cfg(feature = "parse")]
use devmap_extract::{AccessMode, Extraction, LineIndex, SymbolKind};
#[cfg(feature = "parse")]
use std::sync::OnceLock;
#[cfg(feature = "parse")]
use std::time::Duration;

/// Environment variable controlling the static semantic-conflict analyzer.
pub const EXP_SEMANTIC_CONFLICT_ENV: &str = "DEVMAP_EXP_SEMANTIC_CONFLICT";

/// Maximum modified/added source files scanned per target to bound wall-clock latency.
pub const MAX_SEMANTIC_FILES_PER_TARGET: usize = 64;

/// Maximum byte size of a single source file scanned by the static interference pass.
pub const MAX_SEMANTIC_FILE_BYTES: usize = 256 * 1024;

/// Maximum 2-hop CSR neighbor expansions per target pair to prevent hub-node blowup.
pub const MAX_TWO_HOP_EXPANSIONS_PER_PAIR: usize = 2_048;

/// Operating mode for [`EXP_SEMANTIC_CONFLICT_ENV`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticConflictMode {
    /// Explicitly disabled (`DEVMAP_EXP_SEMANTIC_CONFLICT=off`). Zero extra I/O or analysis.
    Off,
    /// Ablation arm (`arXiv:2310.04269`): 2-hop call-graph interference, new call-site checks,
    /// signature/contract drift, and unaliased shared-state override matching.
    CallGraph,
    /// Ablation arm (`arXiv:2507.20081`): scoped alias-filtered shared-state override analysis
    /// and direct signature/contract drift without transitive call-graph expansion.
    AliasFiltered,
    /// Production default: combines bounded 2-hop call-graph interference, AST signature/contract
    /// drift, and scoped alias-filtered shared-state override analysis.
    #[default]
    Hybrid,
}

impl SemanticConflictMode {
    pub fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::CallGraph => "callgraph",
            Self::AliasFiltered => "alias",
            Self::Hybrid => "hybrid",
        }
    }
}

/// Parse an explicit `DEVMAP_EXP_SEMANTIC_CONFLICT` value into a [`SemanticConflictMode`].
///
/// Empty string resolves to the default [`SemanticConflictMode::Hybrid`].
/// `"0"`, `"false"`, `"no"`, and `"off"` explicitly opt out ([`SemanticConflictMode::Off`]).
pub fn parse_semantic_conflict_mode(raw: &str) -> SemanticConflictMode {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return SemanticConflictMode::Hybrid;
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "0" | "false" | "no" | "off" => SemanticConflictMode::Off,
        "callgraph" | "call_graph" | "call-graph" | "cg" | "2310" => {
            SemanticConflictMode::CallGraph
        }
        "alias" | "alias_filtered" | "alias-filtered" | "oa" | "2507" => {
            SemanticConflictMode::AliasFiltered
        }
        "hybrid" | "full" => SemanticConflictMode::Hybrid,
        _ if parse_exp_flag(trimmed) => SemanticConflictMode::Hybrid,
        _ => SemanticConflictMode::Off,
    }
}

/// Read [`EXP_SEMANTIC_CONFLICT_ENV`] from the process environment (default: [`SemanticConflictMode::Hybrid`]).
pub fn semantic_conflict_mode() -> SemanticConflictMode {
    std::env::var(EXP_SEMANTIC_CONFLICT_ENV)
        .ok()
        .map(|raw| parse_semantic_conflict_mode(&raw))
        .unwrap_or(SemanticConflictMode::Hybrid)
}

/// Category of static semantic interference detected between two branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SemanticInterferenceKind {
    CallerCalleeMutation,
    SharedStateOverride,
    SignatureContractDrift,
}

impl SemanticInterferenceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CallerCalleeMutation => "caller_callee_mutation",
            Self::SharedStateOverride => "shared_state_override",
            Self::SignatureContractDrift => "signature_contract_drift",
        }
    }
}

/// One deterministic static interference finding between two merge-queue targets.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SemanticInterferenceFinding {
    pub kind: SemanticInterferenceKind,
    pub symbol_a: String,
    pub symbol_b: String,
    pub shared_target: String,
    pub detail: String,
}

/// Signature/contract change detected for a symbol between base and target.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SignatureDriftRecord {
    pub file_path: String,
    pub module_scope: String,
    pub symbol_name: String,
    pub qualified_name: String,
    pub base_signature: String,
    pub target_signature: String,
}

/// Call site extracted from added or modified lines in a target branch.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExtractedCallSite {
    pub file_path: String,
    pub caller_symbol: String,
    pub callee_name: String,
    /// Module- or receiver-qualified callee target when resolved from AST receiver/imports.
    pub qualified_callee: Option<String>,
    pub is_added_line: bool,
}

/// Shared-state write (override assignment candidate) extracted from a target diff.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StateWriteRecord {
    pub file_path: String,
    pub enclosing_symbol: String,
    /// Unaliased leaf field or variable name (used by `CallGraph` / `arXiv:2310.04269`).
    pub raw_target: String,
    /// Scoped owner/receiver/module-qualified key (used by `AliasFiltered` & `Hybrid` / `arXiv:2507.20081`).
    pub scoped_alias: String,
    /// Whether a concrete owning type or module-level global was resolved.
    pub owner_resolved: bool,
}

/// Per-target static AST summary extracted for semantic interference checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetSemanticSummary {
    pub target: String,
    pub signature_drifts: Vec<SignatureDriftRecord>,
    pub modified_symbols: BTreeSet<String>,
    pub call_sites: Vec<ExtractedCallSite>,
    pub state_writes: Vec<StateWriteRecord>,
    pub timed_out: bool,
    /// `true` when the target touched more than [`MAX_SEMANTIC_FILES_PER_TARGET`] supported files.
    pub files_capped: bool,
    /// `true` when any touched file exceeded [`MAX_SEMANTIC_FILE_BYTES`].
    pub bytes_capped: bool,
    /// Relative paths skipped because of file-count or file-byte caps.
    pub skipped_files: Vec<String>,
    /// `true` when `devmap-query` was built without the `parse` feature so AST extraction could not run.
    pub parse_unavailable: bool,
}

impl TargetSemanticSummary {
    /// Whether any scan cap (`MAX_SEMANTIC_FILES_PER_TARGET` or `MAX_SEMANTIC_FILE_BYTES`) triggered.
    pub fn is_capped(&self) -> bool {
        self.files_capped || self.bytes_capped || !self.skipped_files.is_empty()
    }
}

/// Result of pairwise static interference analysis between two merge-queue targets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairInterferenceResult {
    pub findings: Vec<SemanticInterferenceFinding>,
    pub timed_out: bool,
}

#[cfg(feature = "parse")]
fn supported_grammar_set() -> &'static HashSet<&'static str> {
    static SUPPORTED: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SUPPORTED.get_or_init(|| {
        devmap_extract::treesitter::linked_grammar_keys()
            .into_iter()
            .collect()
    })
}

/// Returns the `devmap-extract` grammar key for `rel_path` when it maps to one of the
/// linked tree-sitter grammars in `devmap-extract/src/treesitter/entry.rs`.
#[cfg(feature = "parse")]
pub(crate) fn detect_supported_language(rel_path: &str) -> Option<&'static str> {
    let lang = devmap_extract::detect_language(Path::new(rel_path));
    if supported_grammar_set().contains(lang) {
        Some(lang)
    } else {
        None
    }
}

/// Collect a deterministic static interference summary for one merge-queue target.
#[cfg(feature = "parse")]
pub fn collect_target_semantic_summary(
    repo_root: &Path,
    target: &PrecollectedMergeTarget,
    deadline: Instant,
) -> TargetSemanticSummary {
    let mut summary = TargetSemanticSummary {
        target: target.target.clone(),
        ..Default::default()
    };

    let target_path = Path::new(&target.target);
    let is_worktree = target_path.is_dir();
    let git_dir = if is_worktree { target_path } else { repo_root };
    let merge_base = target.merge_base.as_deref();

    let mut files: BTreeSet<&str> = BTreeSet::new();
    for f in &target.touched_files {
        files.insert(f.as_str());
    }
    for f in &target.delta.added_files {
        files.insert(f.as_str());
    }

    let mut scanned = 0usize;
    for rel_path in files {
        if Instant::now() >= deadline {
            summary.timed_out = true;
            break;
        }
        let Some(lang) = detect_supported_language(rel_path) else {
            continue;
        };
        if scanned >= MAX_SEMANTIC_FILES_PER_TARGET {
            summary.files_capped = true;
            summary.skipped_files.push(rel_path.to_string());
            continue;
        }
        scanned += 1;

        let target_src = read_target_file(git_dir, is_worktree, &target.target, rel_path);
        let base_src = if target.delta.added_files.contains(rel_path) {
            None
        } else {
            merge_base.and_then(|mb| read_git_blob(git_dir, mb, rel_path))
        };

        let target_too_big = target_src
            .as_ref()
            .is_some_and(|src| src.len() > MAX_SEMANTIC_FILE_BYTES);
        let base_too_big = base_src
            .as_ref()
            .is_some_and(|src| src.len() > MAX_SEMANTIC_FILE_BYTES);
        if target_too_big || base_too_big {
            summary.bytes_capped = true;
            summary.skipped_files.push(rel_path.to_string());
            continue;
        }

        analyze_file_delta(
            rel_path,
            lang,
            base_src.as_deref(),
            target_src.as_deref(),
            deadline,
            &mut summary,
        );
        if summary.timed_out {
            break;
        }
    }

    summary.signature_drifts.sort();
    summary.signature_drifts.dedup();
    summary.call_sites.sort();
    summary.call_sites.dedup();
    summary.state_writes.sort();
    summary.state_writes.dedup();
    summary.skipped_files.sort();
    summary.skipped_files.dedup();
    summary
}

/// Fail-closed stub when `devmap-query` is compiled without the `parse` feature.
#[cfg(not(feature = "parse"))]
pub fn collect_target_semantic_summary(
    _repo_root: &Path,
    target: &PrecollectedMergeTarget,
    _deadline: Instant,
) -> TargetSemanticSummary {
    TargetSemanticSummary {
        target: target.target.clone(),
        parse_unavailable: true,
        ..Default::default()
    }
}

/// Analyze a single file's `(base, target)` pair using `devmap-extract` tree-sitter AST extraction.
#[cfg(feature = "parse")]
fn analyze_file_delta(
    rel_path: &str,
    lang: &str,
    base_src: Option<&str>,
    target_src: Option<&str>,
    deadline: Instant,
    summary: &mut TargetSemanticSummary,
) {
    let base_text = base_src.unwrap_or("");
    let target_text = target_src.unwrap_or("");
    let module_scope = module_scope_from_path(rel_path);

    let base_ext = if base_text.is_empty() {
        None
    } else {
        match extract_ast_with_deadline(rel_path, lang, base_text, deadline) {
            Some(ext) => Some(ext),
            None => {
                summary.timed_out = true;
                return;
            }
        }
    };
    let target_ext = if target_text.is_empty() {
        None
    } else {
        match extract_ast_with_deadline(rel_path, lang, target_text, deadline) {
            Some(ext) => Some(ext),
            None => {
                summary.timed_out = true;
                return;
            }
        }
    };

    let base_sigs = base_ext
        .as_ref()
        .map(|ext| extract_signatures_ast(ext, base_text))
        .unwrap_or_default();
    let target_sigs = target_ext
        .as_ref()
        .map(|ext| extract_signatures_ast(ext, target_text))
        .unwrap_or_default();

    // 1. Signature / contract drift: changed or removed signatures.
    for (name, base_sig) in &base_sigs {
        let qualified_name = qualify_module_symbol(&module_scope, name);
        match target_sigs.get(name) {
            Some(target_sig) if target_sig != base_sig => {
                summary.signature_drifts.push(SignatureDriftRecord {
                    file_path: rel_path.to_string(),
                    module_scope: module_scope.clone(),
                    symbol_name: name.clone(),
                    qualified_name,
                    base_signature: base_sig.clone(),
                    target_signature: target_sig.clone(),
                });
                summary.modified_symbols.insert(name.clone());
            }
            None => {
                summary.signature_drifts.push(SignatureDriftRecord {
                    file_path: rel_path.to_string(),
                    module_scope: module_scope.clone(),
                    symbol_name: name.clone(),
                    qualified_name,
                    base_signature: base_sig.clone(),
                    target_signature: "<removed>".to_string(),
                });
                summary.modified_symbols.insert(name.clone());
            }
            _ => {}
        }
    }

    let Some(ref target_ext) = target_ext else {
        return;
    };

    // 2. Compute added/changed 1-based line numbers in target relative to base.
    let changed_line_indices = diff_added_line_indices(base_text, target_text);
    if changed_line_indices.is_empty() {
        return;
    }
    let changed_lines_1based: HashSet<u32> = changed_line_indices
        .iter()
        .map(|&idx| (idx as u32).saturating_add(1))
        .collect();

    let line_index = LineIndex::new(target_text);
    let scopes = compute_scopes_ast(target_ext, target_text, &line_index);

    let mut touched_funcs: BTreeSet<String> = BTreeSet::new();
    for &line in &changed_lines_1based {
        if let Some(func_name) = scopes.enclosing_callable_name(line) {
            touched_funcs.insert(func_name.to_string());
            summary.modified_symbols.insert(func_name.to_string());
        }
    }

    // 3. Extract AST call sites from changed lines and touched functions.
    extract_call_sites_ast(
        target_ext,
        rel_path,
        &module_scope,
        &line_index,
        &changed_lines_1based,
        &touched_funcs,
        &scopes,
        &mut summary.call_sites,
    );

    // 4. Extract AST shared-state writes from changed lines.
    extract_state_writes_ast(
        target_ext,
        target_text,
        rel_path,
        &module_scope,
        &line_index,
        &changed_lines_1based,
        &scopes,
        &mut summary.state_writes,
    );
}

/// Pairwise static interference check between two merge-queue targets.
#[allow(clippy::too_many_arguments)]
pub fn analyze_pair_semantic_interference(
    a: &PrecollectedMergeTarget,
    sum_a: &TargetSemanticSummary,
    b: &PrecollectedMergeTarget,
    sum_b: &TargetSemanticSummary,
    csr: &CsrGraphReader,
    mode: SemanticConflictMode,
    cap: usize,
    deadline: Instant,
) -> PairInterferenceResult {
    if !mode.is_enabled() {
        return PairInterferenceResult::default();
    }
    if sum_a.timed_out || sum_b.timed_out || Instant::now() >= deadline {
        return PairInterferenceResult {
            findings: Vec::new(),
            timed_out: true,
        };
    }

    let mut finding_set: BTreeSet<SemanticInterferenceFinding> = BTreeSet::new();

    // 1. Signature / contract drift across branches (all enabled modes).
    detect_signature_drift(a, sum_a, b, sum_b, csr, &mut finding_set);
    detect_signature_drift(b, sum_b, a, sum_a, csr, &mut finding_set);

    if Instant::now() >= deadline {
        return PairInterferenceResult {
            findings: finding_set.into_iter().take(cap).collect(),
            timed_out: true,
        };
    }

    // 2. Shared-state override assignments (OA):
    //    - CallGraph (arXiv:2310.04269): unaliased raw_target matching.
    //    - AliasFiltered & Hybrid (arXiv:2507.20081): scoped alias matching requiring resolved owner.
    let require_scoped_alias = matches!(
        mode,
        SemanticConflictMode::AliasFiltered | SemanticConflictMode::Hybrid
    );
    detect_shared_state_overrides(sum_a, sum_b, require_scoped_alias, &mut finding_set);

    if Instant::now() >= deadline {
        return PairInterferenceResult {
            findings: finding_set.into_iter().take(cap).collect(),
            timed_out: true,
        };
    }

    // 3. Cross-branch caller-callee mutation (2-hop CSR reachability + added call sites):
    //    Enabled in CallGraph (arXiv:2310.04269) and Hybrid; intentionally omitted in
    //    AliasFiltered (arXiv:2507.20081) so the ablation directly measures the recall vs
    //    precision tradeoff.
    if matches!(
        mode,
        SemanticConflictMode::CallGraph | SemanticConflictMode::Hybrid
    ) {
        if !detect_2hop_csr_interference(a, b, csr, deadline, &mut finding_set) {
            return PairInterferenceResult {
                findings: finding_set.into_iter().take(cap).collect(),
                timed_out: true,
            };
        }
        detect_added_call_interference(sum_a, b, sum_b, &mut finding_set);
        detect_added_call_interference(sum_b, a, sum_a, &mut finding_set);
    }

    PairInterferenceResult {
        findings: finding_set.into_iter().take(cap).collect(),
        timed_out: false,
    }
}

fn detect_signature_drift(
    drifter: &PrecollectedMergeTarget,
    drifter_sum: &TargetSemanticSummary,
    consumer: &PrecollectedMergeTarget,
    consumer_sum: &TargetSemanticSummary,
    csr: &CsrGraphReader,
    out: &mut BTreeSet<SemanticInterferenceFinding>,
) {
    if drifter_sum.signature_drifts.is_empty() {
        return;
    }

    // 1. Collect exact CSR-resolved call edges from consumer's dirty nodes to drifter's dirty nodes.
    //    Keyed by (drifter file_path, drifter qualified_name) so unrelated modules with the same
    //    leaf name can never collide.
    let mut csr_called_targets: Vec<(String, String, String)> = Vec::new();
    if !consumer.dirty.is_empty() && !drifter.dirty.is_empty() {
        for u in consumer.dirty.to_vec() {
            let caller_label = consumer
                .node_symbols
                .get(&u)
                .map(|s| format!("{}::{}", s.file_path, s.qualified_name))
                .unwrap_or_else(|| format!("node#{u}"));
            for &dst in csr.outgoing_edges(u) {
                if dst != u && drifter.dirty.contains(dst) {
                    if let Some(sym) = drifter.node_symbols.get(&dst) {
                        csr_called_targets.push((
                            sym.file_path.clone(),
                            sym.qualified_name.clone(),
                            caller_label.clone(),
                        ));
                    }
                }
            }
        }
    }

    for drift in &drifter_sum.signature_drifts {
        let mut matched_caller: Option<String> = None;

        // Tier A: CSR-verified edge targeting the exact drifted file and symbol.
        for (dst_file, dst_qname, caller_label) in &csr_called_targets {
            if dst_file == &drift.file_path && symbol_matches_drift(dst_qname, drift) {
                matched_caller = Some(caller_label.clone());
                break;
            }
        }

        // Tier B: Delta call edges with qualified/module matching.
        if matched_caller.is_none() {
            for edge in &consumer.delta.delta_call_edges {
                if call_target_matches_drift(
                    &edge.caller_file,
                    leaf_name(&edge.callee_target),
                    qualified_part(&edge.callee_target),
                    drift,
                ) {
                    matched_caller = Some(format!("{}::{}", edge.caller_file, edge.caller_symbol));
                    break;
                }
            }
        }

        // Tier C: AST-extracted call sites with qualified/module/import matching.
        if matched_caller.is_none() {
            for call in &consumer_sum.call_sites {
                if call_target_matches_drift(
                    &call.file_path,
                    &call.callee_name,
                    call.qualified_callee.as_deref(),
                    drift,
                ) {
                    matched_caller = Some(format!("{}::{}", call.file_path, call.caller_symbol));
                    break;
                }
            }
        }

        if let Some(caller) = matched_caller {
            out.insert(SemanticInterferenceFinding {
                kind: SemanticInterferenceKind::SignatureContractDrift,
                symbol_a: format!("{}::{}", drift.file_path, drift.symbol_name),
                symbol_b: caller,
                shared_target: drift.symbol_name.clone(),
                detail: format!(
                    "signature changed `{}` -> `{}` while opposite branch calls `{}`",
                    drift.base_signature, drift.target_signature, drift.qualified_name
                ),
            });
        }
    }
}

/// Check whether a CSR symbol `qualified_name` in the same file matches `drift`.
fn symbol_matches_drift(csr_qname: &str, drift: &SignatureDriftRecord) -> bool {
    let norm_csr = normalize_symbol_path(csr_qname);
    let norm_sym = normalize_symbol_path(&drift.symbol_name);
    let norm_q = normalize_symbol_path(&drift.qualified_name);
    if norm_csr == norm_sym || norm_csr == norm_q {
        return true;
    }
    if norm_csr.ends_with(&format!("::{norm_sym}")) {
        return true;
    }
    // If drift has an owner (`Type::method`), require the CSR symbol to carry the same owner.
    if let Some((owner, leaf)) = norm_sym.rsplit_once("::") {
        return leaf_name(&norm_csr) == leaf
            && norm_csr
                .split("::")
                .any(|seg| seg.eq_ignore_ascii_case(owner));
    }
    leaf_name(&norm_csr) == leaf_name(&norm_sym)
}

/// Determine whether a call site from `caller_file` with leaf `callee_leaf` and optional
/// `qualified_callee` matches `drift` without bare-leaf cross-module false positives.
fn call_target_matches_drift(
    caller_file: &str,
    callee_leaf: &str,
    qualified_callee: Option<&str>,
    drift: &SignatureDriftRecord,
) -> bool {
    let drift_leaf = leaf_name(&drift.symbol_name);
    if callee_leaf != drift_leaf {
        return false;
    }

    let drift_norm_sym = normalize_symbol_path(&drift.symbol_name);
    let drift_owner = drift_norm_sym.rsplit_once("::").map(|(owner, _)| owner);

    // Same file: match directly (respecting owner type if both specify one).
    if caller_file == drift.file_path {
        if let Some(q) = qualified_callee {
            let norm_q = normalize_symbol_path(q);
            if let Some(owner) = drift_owner {
                if let Some((q_prefix, _)) = norm_q.rsplit_once("::") {
                    return qualifier_matches_owner_or_module(q_prefix, Some(owner), drift);
                }
            }
        }
        return true;
    }

    // Cross-file with explicit qualifier or import-resolved target: must match drift's module or owner.
    if let Some(q) = qualified_callee {
        let norm_q = normalize_symbol_path(q);
        if norm_q == normalize_symbol_path(&drift.qualified_name) {
            return true;
        }
        if let Some((q_prefix, _)) = norm_q.rsplit_once("::") {
            return qualifier_matches_owner_or_module(q_prefix, drift_owner, drift);
        }
        return false;
    }

    // Cross-file unqualified call (no receiver, no import binding, no local shadow):
    // Only match when both files live in the same package/directory (e.g. Go/Java package
    // siblings or same-directory Rust/TS module siblings). Unrelated directories/modules with
    // the same leaf function name do not match.
    same_parent_dir(caller_file, &drift.file_path) && drift_owner.is_none()
}

fn qualifier_matches_owner_or_module(
    q_prefix: &str,
    drift_owner: Option<&str>,
    drift: &SignatureDriftRecord,
) -> bool {
    let q_segs: Vec<&str> = q_prefix
        .split("::")
        .filter(|s| !s.is_empty() && !matches!(*s, "crate" | "super" | "self" | "this" | "."))
        .collect();
    if q_segs.is_empty() {
        return false;
    }
    let last_seg = *q_segs.last().unwrap_or(&"");

    // 1. Owner type match (e.g. `Order::cancel` or `billing::Order::cancel`).
    if let Some(owner) = drift_owner {
        if last_seg == owner {
            // If there is also a module segment before the owner, ensure it doesn't contradict drift's path.
            if q_segs.len() >= 2 {
                let mod_seg = q_segs[q_segs.len() - 2];
                return path_contains_module_segment(
                    &drift.file_path,
                    &drift.module_scope,
                    mod_seg,
                );
            }
            return true;
        }
        // If drift is a method on `owner`, a qualifier naming a different type/module doesn't match
        // unless it matches drift's module scope.
        return false;
    }

    // 2. Module/path match (e.g. `tax::compute_tax`, `billing::tax::compute_tax`).
    if last_seg == drift.module_scope {
        if q_segs.len() >= 2 {
            let parent_seg = q_segs[q_segs.len() - 2];
            return path_contains_module_segment(&drift.file_path, &drift.module_scope, parent_seg);
        }
        return true;
    }

    // Handle `mod.rs` / `__init__.py` / `index.ts` where directory name is the module name.
    if is_index_module_file(&drift.file_path) {
        if let Some(dir_name) = parent_dir_name(&drift.file_path) {
            if last_seg == dir_name {
                return true;
            }
        }
    }

    // Handle Go/Java package name matching parent directory name.
    if let Some(dir_name) = parent_dir_name(&drift.file_path) {
        if last_seg == dir_name
            && (drift.file_path.ends_with(".go") || drift.file_path.ends_with(".java"))
        {
            return true;
        }
    }

    false
}

fn path_contains_module_segment(file_path: &str, module_scope: &str, seg: &str) -> bool {
    if seg == module_scope {
        return true;
    }
    Path::new(file_path)
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .any(|c| {
            let stem = c.split('.').next().unwrap_or(c);
            stem == seg
        })
}

fn is_index_module_file(file_path: &str) -> bool {
    matches!(
        Path::new(file_path).file_stem().and_then(|s| s.to_str()),
        Some("mod" | "lib" | "__init__" | "index")
    )
}

fn parent_dir_name(file_path: &str) -> Option<&str> {
    Path::new(file_path)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
}

fn same_parent_dir(a: &str, b: &str) -> bool {
    Path::new(a).parent() == Path::new(b).parent()
}

fn qualified_part(target: &str) -> Option<&str> {
    if target.contains("::") || target.contains('.') || target.contains('/') {
        Some(target)
    } else {
        None
    }
}

fn normalize_symbol_path(sym: &str) -> String {
    sym.replace(['.', '/'], "::")
        .split("::")
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("::")
}

fn detect_shared_state_overrides(
    sum_a: &TargetSemanticSummary,
    sum_b: &TargetSemanticSummary,
    require_scoped_alias: bool,
    out: &mut BTreeSet<SemanticInterferenceFinding>,
) {
    if sum_a.state_writes.is_empty() || sum_b.state_writes.is_empty() {
        return;
    }

    let mut by_key_b: HashMap<&str, Vec<&StateWriteRecord>> = HashMap::new();
    for wb in &sum_b.state_writes {
        if require_scoped_alias {
            if wb.owner_resolved && !wb.scoped_alias.is_empty() {
                by_key_b
                    .entry(wb.scoped_alias.as_str())
                    .or_default()
                    .push(wb);
            }
        } else if !wb.raw_target.is_empty() {
            by_key_b.entry(wb.raw_target.as_str()).or_default().push(wb);
        }
    }

    for wa in &sum_a.state_writes {
        let key = if require_scoped_alias {
            if !wa.owner_resolved || wa.scoped_alias.is_empty() {
                continue;
            }
            wa.scoped_alias.as_str()
        } else {
            if wa.raw_target.is_empty() {
                continue;
            }
            wa.raw_target.as_str()
        };

        if let Some(matches_b) = by_key_b.get(key) {
            for wb in matches_b {
                out.insert(SemanticInterferenceFinding {
                    kind: SemanticInterferenceKind::SharedStateOverride,
                    symbol_a: format!("{}::{}", wa.file_path, wa.enclosing_symbol),
                    symbol_b: format!("{}::{}", wb.file_path, wb.enclosing_symbol),
                    shared_target: key.to_string(),
                    detail: if require_scoped_alias {
                        format!("concurrent override assignment to aliased state `{}`", key)
                    } else {
                        format!("concurrent unaliased override assignment to `{}`", key)
                    },
                });
            }
        }
    }
}

/// Bounded 2-hop CSR reachability: detects `a.dirty -> mid -> b.dirty` and `b.dirty -> mid -> a.dirty`.
/// Returns `false` if the deadline was hit.
fn detect_2hop_csr_interference(
    a: &PrecollectedMergeTarget,
    b: &PrecollectedMergeTarget,
    csr: &CsrGraphReader,
    deadline: Instant,
    out: &mut BTreeSet<SemanticInterferenceFinding>,
) -> bool {
    if a.dirty.is_empty() || b.dirty.is_empty() {
        return true;
    }

    let mut expansions = 0usize;
    let vec_a = a.dirty.to_vec();
    let vec_b = b.dirty.to_vec();

    for &u in &vec_a {
        if expansions.is_multiple_of(256) && Instant::now() >= deadline {
            return false;
        }
        for &mid in csr.outgoing_edges(u) {
            if mid == u || b.dirty.contains(mid) {
                continue;
            }
            expansions += 1;
            if expansions > MAX_TWO_HOP_EXPANSIONS_PER_PAIR {
                break;
            }
            for &v in csr.outgoing_edges(mid) {
                if v != mid && v != u && b.dirty.contains(v) {
                    let sym_u = a
                        .node_symbols
                        .get(&u)
                        .map(|s| format!("{}::{}", s.file_path, s.qualified_name))
                        .unwrap_or_else(|| format!("node#{u}"));
                    let sym_v = b
                        .node_symbols
                        .get(&v)
                        .map(|s| format!("{}::{}", s.file_path, s.qualified_name))
                        .unwrap_or_else(|| format!("node#{v}"));
                    out.insert(SemanticInterferenceFinding {
                        kind: SemanticInterferenceKind::CallerCalleeMutation,
                        symbol_a: sym_u,
                        symbol_b: sym_v,
                        shared_target: format!("2hop#node#{mid}"),
                        detail: "2-hop transitive caller-callee mutation across branches"
                            .to_string(),
                    });
                }
            }
        }
    }

    expansions = 0;
    for &v in &vec_b {
        if expansions.is_multiple_of(256) && Instant::now() >= deadline {
            return false;
        }
        for &mid in csr.outgoing_edges(v) {
            if mid == v || a.dirty.contains(mid) {
                continue;
            }
            expansions += 1;
            if expansions > MAX_TWO_HOP_EXPANSIONS_PER_PAIR {
                break;
            }
            for &u in csr.outgoing_edges(mid) {
                if u != mid && u != v && a.dirty.contains(u) {
                    let sym_v = b
                        .node_symbols
                        .get(&v)
                        .map(|s| format!("{}::{}", s.file_path, s.qualified_name))
                        .unwrap_or_else(|| format!("node#{v}"));
                    let sym_u = a
                        .node_symbols
                        .get(&u)
                        .map(|s| format!("{}::{}", s.file_path, s.qualified_name))
                        .unwrap_or_else(|| format!("node#{u}"));
                    out.insert(SemanticInterferenceFinding {
                        kind: SemanticInterferenceKind::CallerCalleeMutation,
                        symbol_a: sym_u,
                        symbol_b: sym_v,
                        shared_target: format!("2hop#node#{mid}"),
                        detail: "2-hop transitive caller-callee mutation across branches"
                            .to_string(),
                    });
                }
            }
        }
    }

    true
}

/// Detect newly added call sites in `caller_sum` targeting symbols modified in `callee_target` /
/// `callee_sum`.
fn detect_added_call_interference(
    caller_sum: &TargetSemanticSummary,
    callee_target: &PrecollectedMergeTarget,
    callee_sum: &TargetSemanticSummary,
    out: &mut BTreeSet<SemanticInterferenceFinding>,
) {
    if caller_sum.call_sites.is_empty() {
        return;
    }
    let mut modified_leaves: HashMap<String, String> = HashMap::new();
    for sym in callee_target.node_symbols.values() {
        let leaf = leaf_name(&sym.qualified_name);
        if !is_trivial_symbol_name(leaf) {
            modified_leaves.insert(
                leaf.to_string(),
                format!("{}::{}", sym.file_path, sym.qualified_name),
            );
        }
    }
    for name in &callee_sum.modified_symbols {
        let leaf = leaf_name(name);
        if !is_trivial_symbol_name(leaf) {
            modified_leaves
                .entry(leaf.to_string())
                .or_insert_with(|| name.clone());
        }
    }

    for call in &caller_sum.call_sites {
        if !call.is_added_line {
            continue;
        }
        if let Some(callee_label) = modified_leaves.get(&call.callee_name) {
            // Avoid self-referential noise when both branches edit the same helper name trivially.
            if leaf_name(&call.caller_symbol) == call.callee_name {
                continue;
            }
            out.insert(SemanticInterferenceFinding {
                kind: SemanticInterferenceKind::CallerCalleeMutation,
                symbol_a: format!("{}::{}", call.file_path, call.caller_symbol),
                symbol_b: callee_label.clone(),
                shared_target: call.callee_name.clone(),
                detail: format!(
                    "branch added call to `{}` whose implementation was mutated on opposite branch",
                    call.callee_name
                ),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Tree-sitter AST extractors backed by `devmap-extract`
// ---------------------------------------------------------------------------

#[cfg(feature = "parse")]
fn read_git_blob(git_dir: &Path, rev: &str, rel_path: &str) -> Option<String> {
    let spec = format!("{rev}:{rel_path}");
    let bytes = run_git_checked(git_dir, &["show", &spec]).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(feature = "parse")]
fn read_target_file(
    git_dir: &Path,
    is_worktree: bool,
    target: &str,
    rel_path: &str,
) -> Option<String> {
    if is_worktree {
        let bytes = std::fs::read(git_dir.join(rel_path)).ok()?;
        if bytes.contains(&0) {
            return None;
        }
        String::from_utf8(bytes).ok()
    } else {
        read_git_blob(git_dir, target, rel_path)
    }
}

#[cfg(feature = "parse")]
fn module_scope_from_path(rel_path: &str) -> String {
    let path = Path::new(rel_path);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("module");
    if matches!(stem, "mod" | "lib" | "__init__" | "index") {
        if let Some(parent) = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
        {
            return parent.to_string();
        }
    }
    stem.to_string()
}

#[cfg(feature = "parse")]
fn qualify_module_symbol(module_scope: &str, symbol_name: &str) -> String {
    if symbol_name.starts_with(&format!("{module_scope}::")) {
        symbol_name.to_string()
    } else {
        format!("{module_scope}::{symbol_name}")
    }
}

fn leaf_name(sym: &str) -> &str {
    sym.rsplit([':', '.', '/'])
        .find(|part| !part.is_empty())
        .unwrap_or(sym)
}

fn is_trivial_symbol_name(name: &str) -> bool {
    name.len() < 3
        || matches!(
            name,
            "new"
                | "get"
                | "set"
                | "len"
                | "run"
                | "fmt"
                | "log"
                | "err"
                | "ok"
                | "from"
                | "into"
                | "clone"
                | "default"
                | "main"
                | "init"
                | "test"
        )
}

/// Compute 0-based line indices in `target` that were added or modified compared to `base`.
/// Uses a deterministic line-multiset / LCS-free positional + frequency diff bounded in O(N).
#[cfg(feature = "parse")]
fn diff_added_line_indices(base: &str, target: &str) -> HashSet<usize> {
    let mut base_counts: HashMap<&str, usize> = HashMap::new();
    for line in base.lines() {
        *base_counts.entry(line.trim()).or_insert(0) += 1;
    }
    let mut changed = HashSet::new();
    for (idx, line) in target.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(count) = base_counts.get_mut(trimmed) {
            if *count > 0 {
                *count -= 1;
                continue;
            }
        }
        changed.insert(idx);
    }
    changed
}

#[cfg(feature = "parse")]
fn normalize_sig_whitespace(sig: &str) -> String {
    sig.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(feature = "parse")]
fn extract_ast_with_deadline(
    rel_path: &str,
    lang: &str,
    src: &str,
    deadline: Instant,
) -> Option<Extraction> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let budget = remaining.min(Duration::from_secs(5));
    let ext =
        devmap_extract::treesitter::extract_treesitter_with_budget(rel_path, lang, src, budget);
    if ext.is_budget_refusal() {
        return None;
    }
    Some(ext)
}

#[cfg(feature = "parse")]
fn parent_owner_type<'a>(
    sym: &'a devmap_extract::ExtractedSymbol,
    ext: &'a Extraction,
    file_symbols: &HashSet<&str>,
) -> Option<String> {
    let parent = sym.parent_symbol.as_deref()?;
    if parent == ext.file_path || file_symbols.contains(parent) {
        return None;
    }
    // Check if parent matches a declared type symbol in this extraction.
    for s in &ext.symbols {
        if matches!(
            s.kind,
            SymbolKind::Class
                | SymbolKind::Struct
                | SymbolKind::Interface
                | SymbolKind::Trait
                | SymbolKind::Enum
        ) && (s.qualified_name == parent || s.name == parent)
        {
            return Some(s.name.clone());
        }
    }
    // Fallback for impl blocks whose parent_symbol is e.g. `src/order.rs::Order` or `Order`.
    let candidate = parent.rsplit("::").next().unwrap_or(parent);
    if !candidate.is_empty()
        && candidate != ext.file_path
        && !candidate.contains('/')
        && !candidate.contains('.')
    {
        return Some(candidate.to_string());
    }
    None
}

#[cfg(feature = "parse")]
fn canonical_symbol_name(
    sym: &devmap_extract::ExtractedSymbol,
    ext: &Extraction,
    file_symbols: &HashSet<&str>,
) -> String {
    if let Some(owner) = parent_owner_type(sym, ext, file_symbols) {
        if owner != sym.name {
            return format!("{owner}::{}", sym.name);
        }
    }
    sym.name.clone()
}

/// Extract canonical callable signatures from a `devmap-extract` AST [`Extraction`].
#[cfg(feature = "parse")]
fn extract_signatures_ast(ext: &Extraction, src: &str) -> BTreeMap<String, String> {
    let file_symbols: HashSet<&str> = ext
        .symbols
        .iter()
        .filter(|s| matches!(s.kind, SymbolKind::File | SymbolKind::Module))
        .flat_map(|s| [s.qualified_name.as_str(), s.name.as_str()])
        .collect();
    let mut sigs = BTreeMap::new();
    for sym in &ext.symbols {
        if !matches!(sym.kind, SymbolKind::Function | SymbolKind::Method) {
            continue;
        }
        let name = canonical_symbol_name(sym, ext, &file_symbols);
        let sig_text = extract_symbol_header_signature(sym, src);
        if !sig_text.is_empty() {
            sigs.insert(name, sig_text);
        }
    }
    sigs
}

#[cfg(feature = "parse")]
fn extract_symbol_header_signature(sym: &devmap_extract::ExtractedSymbol, src: &str) -> String {
    // Prefer slicing the declaration header directly from the AST span up to the body delimiter
    // so parameter types, default values, and return annotations are faithfully captured across
    // all 35 grammars (Python `:`, Rust/Go/Java/TS/C++ `{`, arrow `=>`).
    if sym.span.start_byte < sym.span.end_byte && sym.span.end_byte <= src.len() {
        if let Some(slice) = src.get(sym.span.start_byte..sym.span.end_byte) {
            let header = slice_declaration_header(slice);
            let norm = normalize_sig_whitespace(header);
            if !norm.is_empty() {
                return norm;
            }
        }
    }
    if let Some(ref sig) = sym.signature {
        let norm = normalize_sig_whitespace(sig);
        if !norm.is_empty() {
            return norm;
        }
    }
    if let Some(hash) = sym.declaration_hash {
        return format!("decl#{hash:016x}");
    }
    String::new()
}

/// Extract the declaration header from a function/method AST node slice, stopping before the body.
#[cfg(feature = "parse")]
fn slice_declaration_header(slice: &str) -> &str {
    let bytes = slice.as_bytes();
    let mut paren_depth = 0i32;
    let mut bracket_depth = 0i32;
    let mut angle_depth = 0i32;
    let mut seen_paren = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && (in_single || in_double) {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double {
            match b {
                b'(' => {
                    paren_depth += 1;
                    seen_paren = true;
                }
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'<' => angle_depth += 1,
                b'>' => angle_depth = angle_depth.saturating_sub(1),
                b'{' if paren_depth == 0 && bracket_depth == 0 => {
                    return slice[..i].trim();
                }
                b'=' if paren_depth == 0
                    && bracket_depth == 0
                    && seen_paren
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'>' =>
                {
                    return slice[..i].trim();
                }
                b':' if paren_depth == 0
                    && bracket_depth == 0
                    && angle_depth == 0
                    && seen_paren =>
                {
                    // Python / Ruby / YAML-like `def foo(a: int) -> int:` ends header at `:` followed by newline/EOF.
                    let rest = slice[i + 1..].trim_start_matches([' ', '\t']);
                    if rest.is_empty()
                        || rest.starts_with('\n')
                        || rest.starts_with('\r')
                        || rest.starts_with('#')
                    {
                        return slice[..i].trim();
                    }
                }
                b';' if paren_depth == 0 && bracket_depth == 0 => {
                    return slice[..i].trim();
                }
                _ => {}
            }
        }
        i += 1;
    }
    slice.lines().next().unwrap_or(slice).trim()
}

#[cfg(feature = "parse")]
struct CallableSpan {
    start_line: u32,
    end_line: u32,
    canonical_name: String,
    qualified_name: String,
    owner_type: Option<String>,
}

#[cfg(feature = "parse")]
struct OwnerSpan {
    start_line: u32,
    end_line: u32,
    name: String,
}

#[cfg(feature = "parse")]
struct AstFileScopes {
    callables: Vec<CallableSpan>,
    owners: Vec<OwnerSpan>,
    module_globals: HashSet<String>,
    /// Map from scope key (canonical or qualified callable name) -> (var_name -> resolved type).
    var_types: HashMap<String, HashMap<String, String>>,
    /// Map from scope key -> local variable names declared in that scope.
    local_vars: HashMap<String, HashSet<String>>,
    /// All top-level or local callable names defined in this file.
    defined_callables: HashSet<String>,
}

#[cfg(feature = "parse")]
impl AstFileScopes {
    fn enclosing_callable(&self, line: u32) -> Option<&CallableSpan> {
        self.callables
            .iter()
            .filter(|c| c.start_line <= line && line <= c.end_line)
            .min_by_key(|c| c.end_line.saturating_sub(c.start_line))
    }

    fn enclosing_callable_name(&self, line: u32) -> Option<&str> {
        self.enclosing_callable(line)
            .map(|c| c.canonical_name.as_str())
    }

    fn enclosing_owner(&self, line: u32) -> Option<&str> {
        if let Some(c) = self.enclosing_callable(line) {
            if let Some(ref owner) = c.owner_type {
                return Some(owner.as_str());
            }
        }
        self.owners
            .iter()
            .filter(|o| o.start_line <= line && line <= o.end_line)
            .min_by_key(|o| o.end_line.saturating_sub(o.start_line))
            .map(|o| o.name.as_str())
    }

    fn resolve_var_type(&self, line: u32, scope_hint: Option<&str>, var: &str) -> Option<String> {
        if matches!(var, "self" | "this") {
            if let Some(owner) = self.enclosing_owner(line) {
                return Some(owner.to_string());
            }
        }
        if let Some(callable) = self.enclosing_callable(line) {
            if let Some(map) = self.var_types.get(&callable.qualified_name) {
                if let Some(ty) = map.get(var) {
                    return Some(ty.clone());
                }
            }
            if let Some(map) = self.var_types.get(&callable.canonical_name) {
                if let Some(ty) = map.get(var) {
                    return Some(ty.clone());
                }
            }
        }
        if let Some(hint) = scope_hint {
            if let Some(map) = self.var_types.get(hint) {
                if let Some(ty) = map.get(var) {
                    return Some(ty.clone());
                }
            }
        }
        None
    }

    fn is_local_var(&self, line: u32, scope_hint: Option<&str>, var: &str) -> bool {
        if let Some(callable) = self.enclosing_callable(line) {
            if self
                .local_vars
                .get(&callable.qualified_name)
                .is_some_and(|s| s.contains(var))
                || self
                    .local_vars
                    .get(&callable.canonical_name)
                    .is_some_and(|s| s.contains(var))
            {
                return true;
            }
        }
        if let Some(hint) = scope_hint {
            if self.local_vars.get(hint).is_some_and(|s| s.contains(var)) {
                return true;
            }
        }
        false
    }
}

#[cfg(feature = "parse")]
fn compute_scopes_ast(ext: &Extraction, src: &str, line_index: &LineIndex) -> AstFileScopes {
    let mut callables = Vec::new();
    let mut owners = Vec::new();
    let mut module_globals = HashSet::new();
    let mut defined_callables = HashSet::new();
    let mut var_types: HashMap<String, HashMap<String, String>> = HashMap::new();
    let mut local_vars: HashMap<String, HashSet<String>> = HashMap::new();

    let file_symbols: HashSet<&str> = ext
        .symbols
        .iter()
        .filter(|s| matches!(s.kind, SymbolKind::File | SymbolKind::Module))
        .flat_map(|s| [s.qualified_name.as_str(), s.name.as_str()])
        .collect();

    for sym in &ext.symbols {
        let (start_line, end_line) = line_index.line_range(&sym.span);
        match sym.kind {
            SymbolKind::Function | SymbolKind::Method => {
                let canonical = canonical_symbol_name(sym, ext, &file_symbols);
                defined_callables.insert(sym.name.clone());
                let owner_type = parent_owner_type(sym, ext, &file_symbols);
                callables.push(CallableSpan {
                    start_line,
                    end_line,
                    canonical_name: canonical.clone(),
                    qualified_name: sym.qualified_name.clone(),
                    owner_type: owner_type.clone(),
                });

                // Seed `self`/`this` -> owner_type for methods.
                if let Some(ref owner) = owner_type {
                    for key in [&sym.qualified_name, &canonical] {
                        let map = var_types.entry(key.clone()).or_default();
                        map.insert("self".to_string(), owner.clone());
                        map.insert("this".to_string(), owner.clone());
                    }
                }

                // Seed Go receiver var -> receiver type from header (e.g. `func (c *BillingConfig) ...`).
                if ext.language == "go"
                    && sym.span.start_byte < sym.span.end_byte
                    && sym.span.end_byte <= src.len()
                {
                    if let Some(slice) = src.get(sym.span.start_byte..sym.span.end_byte) {
                        if let Some((recv_var, recv_ty)) = parse_go_receiver_from_ast_slice(slice) {
                            for key in [&sym.qualified_name, &canonical] {
                                var_types
                                    .entry(key.clone())
                                    .or_default()
                                    .insert(recv_var.clone(), recv_ty.clone());
                                local_vars
                                    .entry(key.clone())
                                    .or_default()
                                    .insert(recv_var.clone());
                            }
                        }
                    }
                }
            }
            SymbolKind::Class
            | SymbolKind::Struct
            | SymbolKind::Interface
            | SymbolKind::Trait
            | SymbolKind::Enum => {
                owners.push(OwnerSpan {
                    start_line,
                    end_line,
                    name: sym.name.clone(),
                });
            }
            SymbolKind::Variable if sym.parent_symbol.is_none() => {
                module_globals.insert(sym.name.clone());
            }
            _ => {}
        }
    }

    for (scope, name) in &ext.scope_locals {
        local_vars
            .entry(scope.clone())
            .or_default()
            .insert(name.clone());
    }

    for binding in &ext.local_bindings {
        let scope_key = binding.scope.clone().unwrap_or_default();
        local_vars
            .entry(scope_key.clone())
            .or_default()
            .insert(binding.name.clone());
        if let Some(ref ty) = binding.declared_type {
            let clean = clean_type_name(ty);
            if !clean.is_empty() {
                var_types
                    .entry(scope_key)
                    .or_default()
                    .insert(binding.name.clone(), clean);
            }
        }
    }

    AstFileScopes {
        callables,
        owners,
        module_globals,
        var_types,
        local_vars,
        defined_callables,
    }
}

#[cfg(feature = "parse")]
fn clean_type_name(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches('&')
        .trim_start_matches("mut ")
        .trim_start_matches('*')
        .trim();
    let base = trimmed
        .split(['<', '[', '(', ' '])
        .next()
        .unwrap_or(trimmed);
    leaf_name(base).to_string()
}

#[cfg(feature = "parse")]
fn parse_go_receiver_from_ast_slice(slice: &str) -> Option<(String, String)> {
    let first_line = slice.lines().next()?.trim();
    let rest = first_line.strip_prefix("func ")?.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let close = rest.find(')')?;
    let parts: Vec<&str> = rest[1..close].split_whitespace().collect();
    if parts.len() >= 2 {
        let var = parts[0].trim();
        let ty = clean_type_name(parts[1]);
        if !var.is_empty() && !ty.is_empty() {
            return Some((var.to_string(), ty));
        }
    }
    None
}

#[cfg(feature = "parse")]
fn build_import_binding_map(ext: &Extraction) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for imp in &ext.imports {
        let mod_norm = normalize_import_module(&imp.module_specifier);
        if mod_norm.is_empty() {
            continue;
        }
        if let Some(ref alias) = imp.alias {
            if !alias.is_empty() {
                map.insert(alias.clone(), mod_norm.clone());
            }
        }
        if imp.imported_names.is_empty() {
            let mod_leaf = leaf_name(&mod_norm);
            if !mod_leaf.is_empty() {
                map.entry(mod_leaf.to_string())
                    .or_insert_with(|| mod_norm.clone());
            }
        } else {
            for (idx, imported) in imp.imported_names.iter().enumerate() {
                let local = imp.local_names.get(idx).unwrap_or(imported);
                if local.is_empty() || local == "*" {
                    continue;
                }
                map.insert(local.clone(), format!("{mod_norm}::{imported}"));
            }
        }
    }
    map
}

#[cfg(feature = "parse")]
fn normalize_import_module(spec: &str) -> String {
    let trimmed = spec
        .trim()
        .trim_matches(['"', '\''])
        .trim_start_matches("./")
        .trim_start_matches("../");
    let without_ext = trimmed
        .strip_suffix(".ts")
        .or_else(|| trimmed.strip_suffix(".tsx"))
        .or_else(|| trimmed.strip_suffix(".js"))
        .or_else(|| trimmed.strip_suffix(".jsx"))
        .or_else(|| trimmed.strip_suffix(".py"))
        .or_else(|| trimmed.strip_suffix(".rs"))
        .unwrap_or(trimmed);
    normalize_symbol_path(without_ext)
}

#[cfg(feature = "parse")]
#[allow(clippy::too_many_arguments)]
fn extract_call_sites_ast(
    ext: &Extraction,
    rel_path: &str,
    module_scope: &str,
    line_index: &LineIndex,
    changed_lines_1based: &HashSet<u32>,
    touched_funcs: &BTreeSet<String>,
    scopes: &AstFileScopes,
    out: &mut Vec<ExtractedCallSite>,
) {
    let import_map = build_import_binding_map(ext);

    for call in &ext.calls {
        let (call_line, _) = line_index.line_range(&call.span);
        let is_changed = changed_lines_1based.contains(&call_line);
        let caller_symbol = scopes
            .enclosing_callable_name(call_line)
            .map(ToString::to_string)
            .or_else(|| {
                call.caller_symbol
                    .as_deref()
                    .map(|s| leaf_name(s).to_string())
            })
            .unwrap_or_else(|| module_scope.to_string());
        let in_touched_func = !caller_symbol.is_empty() && touched_funcs.contains(&caller_symbol);
        if !is_changed && !in_touched_func {
            continue;
        }
        if call.callee_name == leaf_name(&caller_symbol) {
            continue;
        }

        let qualified_callee =
            resolve_call_qualifier(call, call_line, module_scope, &import_map, scopes);

        out.push(ExtractedCallSite {
            file_path: rel_path.to_string(),
            caller_symbol,
            callee_name: call.callee_name.clone(),
            qualified_callee,
            is_added_line: is_changed,
        });
    }
}

#[cfg(feature = "parse")]
fn resolve_call_qualifier(
    call: &devmap_extract::ExtractedCall,
    call_line: u32,
    module_scope: &str,
    import_map: &HashMap<String, String>,
    scopes: &AstFileScopes,
) -> Option<String> {
    if let Some(ref recv) = call.receiver_expr {
        let norm_recv = normalize_symbol_path(recv);
        let recv_root = norm_recv.split("::").next().unwrap_or(&norm_recv);
        if let Some(imported) = import_map.get(recv_root) {
            return Some(format!("{imported}::{}", call.callee_name));
        }
        if let Some(ty) =
            scopes.resolve_var_type(call_line, call.caller_symbol.as_deref(), recv_root)
        {
            return Some(format!("{ty}::{}", call.callee_name));
        }
        if !norm_recv.is_empty() {
            return Some(format!("{norm_recv}::{}", call.callee_name));
        }
    }
    if let Some(imported) = import_map.get(&call.callee_name) {
        return Some(imported.clone());
    }
    if scopes.defined_callables.contains(&call.callee_name) {
        return Some(format!("{module_scope}::{}", call.callee_name));
    }
    None
}

#[cfg(feature = "parse")]
#[allow(clippy::too_many_arguments)]
fn extract_state_writes_ast(
    ext: &Extraction,
    src: &str,
    rel_path: &str,
    module_scope: &str,
    line_index: &LineIndex,
    changed_lines_1based: &HashSet<u32>,
    scopes: &AstFileScopes,
    out: &mut Vec<StateWriteRecord>,
) {
    // 1. AST references classified as Write or ReadWrite by `devmap-extract`.
    for reference in &ext.references {
        if !matches!(
            reference.access_mode,
            Some(AccessMode::Write | AccessMode::ReadWrite)
        ) {
            continue;
        }
        let (ref_line, _) = line_index.line_range(&reference.span);
        if !changed_lines_1based.contains(&ref_line) {
            continue;
        }
        let enclosing_symbol = scopes
            .enclosing_callable_name(ref_line)
            .map(ToString::to_string)
            .or_else(|| {
                reference
                    .enclosing_symbol
                    .as_deref()
                    .map(|s| leaf_name(s).to_string())
            })
            .unwrap_or_else(|| module_scope.to_string());

        if let Some(ref recv) = reference.receiver_expr {
            push_receiver_state_write(
                rel_path,
                &enclosing_symbol,
                recv,
                &reference.name,
                ref_line,
                reference.enclosing_symbol.as_deref(),
                module_scope,
                scopes,
                out,
            );
        } else {
            let var_ident = &reference.name;
            let is_upper_static = var_ident.len() >= 2
                && var_ident
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            if (scopes.module_globals.contains(var_ident) || is_upper_static)
                && !scopes.is_local_var(ref_line, reference.enclosing_symbol.as_deref(), var_ident)
            {
                out.push(StateWriteRecord {
                    file_path: rel_path.to_string(),
                    enclosing_symbol,
                    raw_target: var_ident.clone(),
                    scoped_alias: format!("{module_scope}::{var_ident}"),
                    owner_resolved: true,
                });
            }
        }
    }

    // 2. AST mutating method calls on receiver/global state (`store`, `set`, `insert`, `push`, etc.).
    for call in &ext.calls {
        let (call_line, _) = line_index.line_range(&call.span);
        if !changed_lines_1based.contains(&call_line) {
            continue;
        }
        let enclosing_symbol = scopes
            .enclosing_callable_name(call_line)
            .map(ToString::to_string)
            .or_else(|| {
                call.caller_symbol
                    .as_deref()
                    .map(|s| leaf_name(s).to_string())
            })
            .unwrap_or_else(|| module_scope.to_string());

        if matches!(
            call.callee_name.as_str(),
            "store" | "set" | "insert" | "push" | "delete" | "clear" | "swap" | "append"
        ) {
            if let Some(ref recv) = call.receiver_expr {
                let norm_recv = recv.trim();
                if let Some((base, field)) = norm_recv.rsplit_once('.') {
                    push_receiver_state_write(
                        rel_path,
                        &enclosing_symbol,
                        base,
                        field,
                        call_line,
                        call.caller_symbol.as_deref(),
                        module_scope,
                        scopes,
                        out,
                    );
                } else {
                    let is_upper_static = norm_recv.len() >= 2
                        && norm_recv
                            .chars()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                    if (scopes.module_globals.contains(norm_recv) || is_upper_static)
                        && !scopes.is_local_var(call_line, call.caller_symbol.as_deref(), norm_recv)
                    {
                        out.push(StateWriteRecord {
                            file_path: rel_path.to_string(),
                            enclosing_symbol,
                            raw_target: norm_recv.to_string(),
                            scoped_alias: format!("{module_scope}::{norm_recv}"),
                            owner_resolved: true,
                        });
                    }
                }
            }
        } else if ext.language == "go"
            && call.receiver_expr.as_deref() == Some("atomic")
            && call.callee_name.starts_with("Store")
        {
            if let Some(slice) = src.get(call.span.start_byte..call.span.end_byte) {
                if let Some(open) = slice.find('(') {
                    if let Some(first_arg) = slice[open + 1..].split(',').next() {
                        let ident = first_arg.trim().trim_start_matches('&');
                        if scopes.module_globals.contains(ident)
                            && !scopes.is_local_var(call_line, call.caller_symbol.as_deref(), ident)
                        {
                            out.push(StateWriteRecord {
                                file_path: rel_path.to_string(),
                                enclosing_symbol,
                                raw_target: ident.to_string(),
                                scoped_alias: format!("{module_scope}::{ident}"),
                                owner_resolved: true,
                            });
                        }
                    }
                }
            }
        }
    }
}

#[cfg(feature = "parse")]
#[allow(clippy::too_many_arguments)]
fn push_receiver_state_write(
    rel_path: &str,
    enclosing_symbol: &str,
    recv: &str,
    field: &str,
    line: u32,
    scope_hint: Option<&str>,
    module_scope: &str,
    scopes: &AstFileScopes,
    out: &mut Vec<StateWriteRecord>,
) {
    let recv_root = recv.split(['.', ':']).next().unwrap_or(recv).trim();
    if let Some(owner_ty) = scopes.resolve_var_type(line, scope_hint, recv_root) {
        out.push(StateWriteRecord {
            file_path: rel_path.to_string(),
            enclosing_symbol: enclosing_symbol.to_string(),
            raw_target: field.to_string(),
            scoped_alias: format!("{owner_ty}::{field}"),
            owner_resolved: true,
        });
    } else if scopes.module_globals.contains(recv_root) {
        out.push(StateWriteRecord {
            file_path: rel_path.to_string(),
            enclosing_symbol: enclosing_symbol.to_string(),
            raw_target: format!("{recv_root}.{field}"),
            scoped_alias: format!("{module_scope}::{recv_root}.{field}"),
            owner_resolved: true,
        });
    } else {
        out.push(StateWriteRecord {
            file_path: rel_path.to_string(),
            enclosing_symbol: enclosing_symbol.to_string(),
            raw_target: field.to_string(),
            scoped_alias: String::new(),
            owner_resolved: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::{RoaringBitmap, SemanticSymbolRef, TargetConflictDelta};
    use devmap_store::{CsrGraphWriter, CsrNodeRecord};
    use std::time::Duration;

    fn build_csr(node_count: u32, edges: &[(u32, u32)]) -> CsrGraphReader {
        let mut builder = CsrGraphWriter::new(1);
        for i in 0..node_count {
            builder.add_node(CsrNodeRecord {
                node_id: i,
                file_path_hash: (i as u64) + 100,
                name_hash: (i as u64) + 1000,
                ..Default::default()
            });
        }
        for &(src, dst) in edges {
            builder.add_edge(src, dst, 0);
        }
        CsrGraphReader::from_bytes(builder.build().expect("build CSR")).expect("open CSR")
    }

    fn empty_target(name: &str, nodes: &[u32]) -> PrecollectedMergeTarget {
        let mut dirty = RoaringBitmap::new();
        let mut node_symbols = HashMap::new();
        for &n in nodes {
            dirty.insert(n);
            node_symbols.insert(
                n,
                SemanticSymbolRef {
                    file_path: format!("src/m{n}.rs"),
                    qualified_name: format!("m{n}::sym_{n}"),
                },
            );
        }
        PrecollectedMergeTarget {
            target: name.to_string(),
            merge_base: None,
            dirty,
            node_symbols,
            delta: TargetConflictDelta::default(),
            touched_files: BTreeSet::new(),
            blast_radius: 0,
            truncated: false,
        }
    }

    #[test]
    fn parse_mode_defaults_hybrid_and_recognizes_opt_out_and_ablation_modes() {
        assert_eq!(
            SemanticConflictMode::default(),
            SemanticConflictMode::Hybrid
        );
        assert_eq!(
            parse_semantic_conflict_mode(""),
            SemanticConflictMode::Hybrid
        );
        assert_eq!(parse_semantic_conflict_mode("0"), SemanticConflictMode::Off);
        assert_eq!(
            parse_semantic_conflict_mode("off"),
            SemanticConflictMode::Off
        );
        assert_eq!(
            parse_semantic_conflict_mode("false"),
            SemanticConflictMode::Off
        );
        assert_eq!(
            parse_semantic_conflict_mode("no"),
            SemanticConflictMode::Off
        );
        assert_eq!(
            parse_semantic_conflict_mode("1"),
            SemanticConflictMode::Hybrid
        );
        assert_eq!(
            parse_semantic_conflict_mode("true"),
            SemanticConflictMode::Hybrid
        );
        assert_eq!(
            parse_semantic_conflict_mode("hybrid"),
            SemanticConflictMode::Hybrid
        );
        assert_eq!(
            parse_semantic_conflict_mode("callgraph"),
            SemanticConflictMode::CallGraph
        );
        assert_eq!(
            parse_semantic_conflict_mode("2310"),
            SemanticConflictMode::CallGraph
        );
        assert_eq!(
            parse_semantic_conflict_mode("alias"),
            SemanticConflictMode::AliasFiltered
        );
        assert_eq!(
            parse_semantic_conflict_mode("2507"),
            SemanticConflictMode::AliasFiltered
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn detects_rust_signature_drift_against_opposite_branch_caller() {
        let base_lib = "pub fn compute_tax(amount: i64) -> i64 {\n    amount / 10\n}\n";
        let left_lib =
            "pub fn compute_tax(amount: i64, rate_bps: i64) -> i64 {\n    amount * rate_bps / 10000\n}\n";

        let base_caller = "pub fn checkout(total: i64) -> i64 {\n    total\n}\n";
        let right_caller =
            "pub fn checkout(total: i64) -> i64 {\n    total + compute_tax(total)\n}\n";

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut sum_a = TargetSemanticSummary {
            target: "left".to_string(),
            ..Default::default()
        };
        analyze_file_delta(
            "src/tax.rs",
            "rust",
            Some(base_lib),
            Some(left_lib),
            deadline,
            &mut sum_a,
        );

        let mut sum_b = TargetSemanticSummary {
            target: "right".to_string(),
            ..Default::default()
        };
        analyze_file_delta(
            "src/checkout.rs",
            "rust",
            Some(base_caller),
            Some(right_caller),
            deadline,
            &mut sum_b,
        );

        let csr = build_csr(2, &[]);
        let a = empty_target("left", &[0]);
        let b = empty_target("right", &[1]);
        let res = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            deadline,
        );
        assert!(!res.timed_out);
        assert!(res.findings.iter().any(|f| f.kind
            == SemanticInterferenceKind::SignatureContractDrift
            && f.shared_target == "compute_tax"));
    }

    #[cfg(feature = "parse")]
    #[test]
    fn detects_ast_signature_drift_in_python_java_go_and_typescript() {
        let deadline = Instant::now() + Duration::from_secs(10);
        let csr = build_csr(2, &[]);
        let a = empty_target("left", &[0]);
        let b = empty_target("right", &[1]);

        // Python
        let mut py_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "pkg/tax.py",
            "python",
            Some("def compute_tax(amount: int) -> int:\n    return amount // 10\n"),
            Some("def compute_tax(amount: int, rate_bps: int) -> int:\n    return amount * rate_bps // 10000\n"),
            deadline,
            &mut py_a,
        );
        let mut py_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "pkg/checkout.py",
            "python",
            Some("from pkg.tax import compute_tax\n\ndef checkout(total: int) -> int:\n    return total\n"),
            Some("from pkg.tax import compute_tax\n\ndef checkout(total: int) -> int:\n    return total + compute_tax(total)\n"),
            deadline,
            &mut py_b,
        );
        let py_res = analyze_pair_semantic_interference(
            &a,
            &py_a,
            &b,
            &py_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            deadline,
        );
        assert!(
            py_res.findings.iter().any(|f| f.kind
                == SemanticInterferenceKind::SignatureContractDrift
                && f.shared_target == "compute_tax"),
            "expected Python SignatureContractDrift, got: {:?}",
            py_res.findings
        );

        // Java
        let mut java_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/billing/Tax.java",
            "java",
            Some("package billing;\npublic class Tax {\n    public static int computeTax(int amount) {\n        return amount / 10;\n    }\n}\n"),
            Some("package billing;\npublic class Tax {\n    public static int computeTax(int amount, int rateBps) {\n        return amount * rateBps / 10000;\n    }\n}\n"),
            deadline,
            &mut java_a,
        );
        let mut java_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/billing/Checkout.java",
            "java",
            Some("package billing;\npublic class Checkout {\n    public int total(int amt) {\n        return amt;\n    }\n}\n"),
            Some("package billing;\npublic class Checkout {\n    public int total(int amt) {\n        return amt + Tax.computeTax(amt);\n    }\n}\n"),
            deadline,
            &mut java_b,
        );
        let java_res = analyze_pair_semantic_interference(
            &a,
            &java_a,
            &b,
            &java_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            deadline,
        );
        assert!(
            java_res.findings.iter().any(|f| f.kind
                == SemanticInterferenceKind::SignatureContractDrift
                && f.shared_target.contains("computeTax")),
            "expected Java SignatureContractDrift, got: {:?}",
            java_res.findings
        );

        // Go
        let mut go_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "pkg/billing/tax.go",
            "go",
            Some("package billing\nfunc ComputeTax(amount int) int {\n    return amount / 10\n}\n"),
            Some("package billing\nfunc ComputeTax(amount int, rateBps int) int {\n    return amount * rateBps / 10000\n}\n"),
            deadline,
            &mut go_a,
        );
        let mut go_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "pkg/billing/checkout.go",
            "go",
            Some("package billing\nfunc Checkout(total int) int {\n    return total\n}\n"),
            Some("package billing\nfunc Checkout(total int) int {\n    return total + ComputeTax(total)\n}\n"),
            deadline,
            &mut go_b,
        );
        let go_res = analyze_pair_semantic_interference(
            &a,
            &go_a,
            &b,
            &go_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            deadline,
        );
        assert!(
            go_res.findings.iter().any(|f| f.kind
                == SemanticInterferenceKind::SignatureContractDrift
                && f.shared_target == "ComputeTax"),
            "expected Go SignatureContractDrift, got: {:?}",
            go_res.findings
        );

        // TypeScript
        let mut ts_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/billing/tax.ts",
            "typescript",
            Some("export function computeTax(amount: number): number {\n  return amount / 10;\n}\n"),
            Some("export function computeTax(amount: number, rateBps: number): number {\n  return (amount * rateBps) / 10000;\n}\n"),
            deadline,
            &mut ts_a,
        );
        let mut ts_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/billing/checkout.ts",
            "typescript",
            Some("import { computeTax } from './tax';\nexport function checkout(total: number): number {\n  return total;\n}\n"),
            Some("import { computeTax } from './tax';\nexport function checkout(total: number): number {\n  return total + computeTax(total);\n}\n"),
            deadline,
            &mut ts_b,
        );
        let ts_res = analyze_pair_semantic_interference(
            &a,
            &ts_a,
            &b,
            &ts_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            deadline,
        );
        assert!(
            ts_res.findings.iter().any(|f| f.kind
                == SemanticInterferenceKind::SignatureContractDrift
                && f.shared_target == "computeTax"),
            "expected TypeScript SignatureContractDrift, got: {:?}",
            ts_res.findings
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn unrelated_modules_with_same_leaf_name_do_not_trigger_false_signature_drift() {
        let deadline = Instant::now() + Duration::from_secs(5);
        // Branch A changes `auth::validate` signature.
        let mut sum_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/auth/validator.rs",
            "rust",
            Some("pub fn validate(token: &str) -> bool {\n    !token.is_empty()\n}\n"),
            Some("pub fn validate(token: &str, strict: bool) -> bool {\n    strict && !token.is_empty()\n}\n"),
            deadline,
            &mut sum_a,
        );

        // Branch B calls `billing::validate` from an unrelated module.
        let mut sum_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/checkout/handler.rs",
            "rust",
            Some("use crate::billing::validate;\npub fn handle(amt: i64) -> bool {\n    amt > 0\n}\n"),
            Some("use crate::billing::validate;\npub fn handle(amt: i64) -> bool {\n    validate(amt)\n}\n"),
            deadline,
            &mut sum_b,
        );

        let csr = build_csr(2, &[]);
        let a = empty_target("left", &[0]);
        let b = empty_target("right", &[1]);
        let res = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            deadline,
        );
        assert!(
            !res.findings
                .iter()
                .any(|f| f.kind == SemanticInterferenceKind::SignatureContractDrift),
            "unrelated modules with same leaf name must not produce false SignatureContractDrift: {:?}",
            res.findings
        );
    }

    #[cfg(feature = "parse")]
    #[test]
    fn scoped_alias_filtering_eliminates_distinct_struct_field_false_positives() {
        let base_order = "struct Order { status: i32 }\nimpl Order {\n    fn cancel(&mut self) {\n        self.status = 0;\n    }\n}\n";
        let left_order = "struct Order { status: i32 }\nimpl Order {\n    fn cancel(&mut self) {\n        self.status = 2;\n    }\n}\n";

        let base_ship = "struct Shipment { status: i32 }\nimpl Shipment {\n    fn dispatch(&mut self) {\n        self.status = 0;\n    }\n}\n";
        let right_ship = "struct Shipment { status: i32 }\nimpl Shipment {\n    fn dispatch(&mut self) {\n        self.status = 3;\n    }\n}\n";

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut sum_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/order.rs",
            "rust",
            Some(base_order),
            Some(left_order),
            deadline,
            &mut sum_a,
        );
        let mut sum_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/shipment.rs",
            "rust",
            Some(base_ship),
            Some(right_ship),
            deadline,
            &mut sum_b,
        );

        let csr = build_csr(2, &[]);
        let a = empty_target("left", &[0]);
        let b = empty_target("right", &[1]);

        // Unaliased CallGraph mode (arXiv:2310.04269) flags raw field name `status` (FP).
        let cg = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::CallGraph,
            16,
            deadline,
        );
        assert!(cg
            .findings
            .iter()
            .any(|f| f.kind == SemanticInterferenceKind::SharedStateOverride
                && f.shared_target == "status"));

        // Scoped AliasFiltered & Hybrid modes (arXiv:2507.20081) recognize Order::status != Shipment::status.
        let alias = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::AliasFiltered,
            16,
            deadline,
        );
        assert!(alias.findings.is_empty());

        let hybrid = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            deadline,
        );
        assert!(hybrid.findings.is_empty());
    }

    #[cfg(feature = "parse")]
    #[test]
    fn detects_same_struct_shared_state_override_in_go_and_ts() {
        // Go: two methods on *BillingConfig concurrently mutate c.TaxRate.
        let base_go = "package billing\ntype BillingConfig struct { TaxRate int }\nfunc (c *BillingConfig) ApplyPromo() {\n}\nfunc (c *BillingConfig) ApplyRegion() {\n}\n";
        let left_go = "package billing\ntype BillingConfig struct { TaxRate int }\nfunc (c *BillingConfig) ApplyPromo() {\n    c.TaxRate = 5\n}\nfunc (c *BillingConfig) ApplyRegion() {\n}\n";
        let right_go = "package billing\ntype BillingConfig struct { TaxRate int }\nfunc (c *BillingConfig) ApplyPromo() {\n}\nfunc (c *BillingConfig) ApplyRegion() {\n    c.TaxRate = 12\n}\n";

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut sum_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "billing.go",
            "go",
            Some(base_go),
            Some(left_go),
            deadline,
            &mut sum_a,
        );
        let mut sum_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "billing.go",
            "go",
            Some(base_go),
            Some(right_go),
            deadline,
            &mut sum_b,
        );

        let csr = build_csr(2, &[]);
        let a = empty_target("left", &[0]);
        let b = empty_target("right", &[1]);

        let res = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::AliasFiltered,
            16,
            deadline,
        );
        assert!(res
            .findings
            .iter()
            .any(|f| f.kind == SemanticInterferenceKind::SharedStateOverride
                && f.shared_target == "BillingConfig::TaxRate"));
    }

    #[test]
    fn detects_2hop_csr_caller_callee_in_callgraph_and_hybrid_but_not_alias_only() {
        // 0 -> 1 -> 2: left edits 0, right edits 2 (1-hop misses it; 2-hop catches it).
        let csr = build_csr(3, &[(0, 1), (1, 2)]);
        let a = empty_target("left", &[0]);
        let b = empty_target("right", &[2]);
        let sum_a = TargetSemanticSummary::default();
        let sum_b = TargetSemanticSummary::default();

        let hybrid = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::Hybrid,
            16,
            Instant::now() + Duration::from_secs(5),
        );
        assert!(hybrid
            .findings
            .iter()
            .any(|f| f.kind == SemanticInterferenceKind::CallerCalleeMutation));

        let alias_only = analyze_pair_semantic_interference(
            &a,
            &sum_a,
            &b,
            &sum_b,
            &csr,
            SemanticConflictMode::AliasFiltered,
            16,
            Instant::now() + Duration::from_secs(5),
        );
        assert!(alias_only.findings.is_empty());
    }

    #[cfg(feature = "parse")]
    #[test]
    fn dispatches_all_linked_devmap_extract_grammars() {
        let supported = supported_grammar_set();
        assert!(
            supported.len() >= 33,
            "expected at least 33 built-in linked grammars, got {}",
            supported.len()
        );
        for (path, expected) in [
            ("a.py", "python"),
            ("a.java", "java"),
            ("a.rs", "rust"),
            ("a.go", "go"),
            ("a.ts", "typescript"),
            ("a.kt", "kotlin"),
            ("a.swift", "swift"),
            ("a.rb", "ruby"),
            ("a.cs", "csharp"),
            ("a.cpp", "cpp"),
            ("a.sql", "sql"),
            ("a.sh", "shell"),
            ("a.proto", "protobuf"),
        ] {
            assert_eq!(
                detect_supported_language(path),
                Some(expected),
                "path={path}"
            );
        }
    }

    #[cfg(not(feature = "parse"))]
    #[test]
    fn no_parse_feature_marks_parse_unavailable() {
        let target = empty_target("left", &[0]);
        let sum = collect_target_semantic_summary(
            Path::new("."),
            &target,
            Instant::now() + Duration::from_secs(5),
        );
        assert!(sum.parse_unavailable);
    }
}
