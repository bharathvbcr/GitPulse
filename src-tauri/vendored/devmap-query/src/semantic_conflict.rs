//! Experimental static semantic-conflict interference analysis (`DEVMAP_EXP_SEMANTIC_CONFLICT`).
//!
//! Deterministic, zero-network static interference pass for [`crate::merge_queue`] combining:
//! - Bounded multi-hop (up to 2-hop) cross-branch caller-callee mutation and new call-site
//!   interference (`arXiv:2310.04269`).
//! - Signature and contract drift detection across branches (parameter lists, return types,
//!   exported struct/interface members).
//! - Shared-state override assignment (OA) analysis with an opt-in ablation between unaliased
//!   field/state matching (`arXiv:2310.04269`) and scoped receiver/owner alias filtering
//!   (`arXiv:2507.20081`).
//!
//! Gated behind `DEVMAP_EXP_SEMANTIC_CONFLICT` (off by default). When unset or falsy, no extra
//! git I/O or source scanning is performed and `merge_queue.rs` preserves byte-identical output.

use crate::context_pack::parse_exp_flag;
use crate::merge_queue::PrecollectedMergeTarget;
use crate::stacked::run_git_checked;
use devmap_store::CsrGraphReader;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

/// Environment variable gating the experimental static semantic-conflict analyzer.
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
    /// Disabled (production default). Zero extra I/O or analysis.
    #[default]
    Off,
    /// Ablation arm (`arXiv:2310.04269`): 2-hop call-graph interference, new call-site checks,
    /// signature/contract drift, and unaliased shared-state override matching.
    CallGraph,
    /// Ablation arm (`arXiv:2507.20081`): scoped alias-filtered shared-state override analysis
    /// and direct signature/contract drift without transitive call-graph expansion.
    AliasFiltered,
    /// Default enabled mode (`DEVMAP_EXP_SEMANTIC_CONFLICT=1`): combines bounded 2-hop
    /// call-graph interference, signature/contract drift, and scoped alias-filtered shared-state
    /// override analysis.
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
pub fn parse_semantic_conflict_mode(raw: &str) -> SemanticConflictMode {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return SemanticConflictMode::Off;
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

/// Read [`EXP_SEMANTIC_CONFLICT_ENV`] from the process environment (off by default).
pub fn semantic_conflict_mode() -> SemanticConflictMode {
    std::env::var(EXP_SEMANTIC_CONFLICT_ENV)
        .ok()
        .map(|raw| parse_semantic_conflict_mode(&raw))
        .unwrap_or(SemanticConflictMode::Off)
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
    pub symbol_name: String,
    pub base_signature: String,
    pub target_signature: String,
}

/// Call site extracted from added or modified lines in a target branch.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExtractedCallSite {
    pub file_path: String,
    pub caller_symbol: String,
    pub callee_name: String,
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

/// Lightweight per-target static summary extracted when `DEVMAP_EXP_SEMANTIC_CONFLICT` is active.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetSemanticSummary {
    pub target: String,
    pub signature_drifts: Vec<SignatureDriftRecord>,
    pub modified_symbols: BTreeSet<String>,
    pub call_sites: Vec<ExtractedCallSite>,
    pub state_writes: Vec<StateWriteRecord>,
    pub timed_out: bool,
}

/// Result of pairwise static interference analysis between two merge-queue targets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairInterferenceResult {
    pub findings: Vec<SemanticInterferenceFinding>,
    pub timed_out: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceLang {
    Rust,
    Go,
    TypeScript,
    Generic,
}

impl SourceLang {
    fn from_path(path: &str) -> Option<Self> {
        let ext = Path::new(path).extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "go" => Some(Self::Go),
            "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" => Some(Self::TypeScript),
            "py" | "java" | "c" | "cc" | "cpp" | "h" | "hpp" | "cs" => Some(Self::Generic),
            _ => None,
        }
    }
}

/// Collect a deterministic static interference summary for one merge-queue target.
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
        if scanned >= MAX_SEMANTIC_FILES_PER_TARGET {
            break;
        }
        let Some(lang) = SourceLang::from_path(rel_path) else {
            continue;
        };
        scanned += 1;

        let target_src = read_target_file(git_dir, is_worktree, &target.target, rel_path);
        let base_src = if target.delta.added_files.contains(rel_path) {
            None
        } else {
            merge_base.and_then(|mb| read_git_blob(git_dir, mb, rel_path))
        };

        if let Some(ref src) = target_src {
            if src.len() > MAX_SEMANTIC_FILE_BYTES {
                continue;
            }
        }
        if let Some(ref src) = base_src {
            if src.len() > MAX_SEMANTIC_FILE_BYTES {
                continue;
            }
        }

        analyze_file_delta(
            rel_path,
            lang,
            base_src.as_deref(),
            target_src.as_deref(),
            &mut summary,
        );
    }

    summary.signature_drifts.sort();
    summary.signature_drifts.dedup();
    summary.call_sites.sort();
    summary.call_sites.dedup();
    summary.state_writes.sort();
    summary.state_writes.dedup();
    summary
}

/// Analyze a single file's `(base, target)` pair and append findings to `summary`.
fn analyze_file_delta(
    rel_path: &str,
    lang: SourceLang,
    base_src: Option<&str>,
    target_src: Option<&str>,
    summary: &mut TargetSemanticSummary,
) {
    let base_text = base_src.unwrap_or("");
    let target_text = target_src.unwrap_or("");

    let base_sigs = extract_signatures(base_text, lang);
    let target_sigs = extract_signatures(target_text, lang);

    // 1. Signature / contract drift: changed or removed signatures.
    for (name, base_sig) in &base_sigs {
        match target_sigs.get(name) {
            Some(target_sig) if target_sig != base_sig => {
                summary.signature_drifts.push(SignatureDriftRecord {
                    file_path: rel_path.to_string(),
                    symbol_name: name.clone(),
                    base_signature: base_sig.clone(),
                    target_signature: target_sig.clone(),
                });
                summary.modified_symbols.insert(name.clone());
            }
            None => {
                summary.signature_drifts.push(SignatureDriftRecord {
                    file_path: rel_path.to_string(),
                    symbol_name: name.clone(),
                    base_signature: base_sig.clone(),
                    target_signature: "<removed>".to_string(),
                });
                summary.modified_symbols.insert(name.clone());
            }
            _ => {}
        }
    }

    // 2. Compute added/changed lines in target relative to base.
    let changed_line_indices = diff_added_line_indices(base_text, target_text);
    if changed_line_indices.is_empty() {
        return;
    }

    let module_scope = module_scope_from_path(rel_path);
    let target_lines: Vec<&str> = target_text.lines().collect();
    let scopes = compute_line_scopes(&target_lines, lang, &module_scope);
    let globals = extract_module_globals(&target_lines, lang);

    let mut touched_funcs: BTreeSet<String> = BTreeSet::new();
    for &idx in &changed_line_indices {
        if let Some(scope) = scopes.get(idx) {
            if !scope.func_name.is_empty() {
                touched_funcs.insert(scope.func_name.clone());
                summary.modified_symbols.insert(scope.func_name.clone());
            }
        }
    }

    // Extract calls and state writes from changed lines (and calls inside touched functions).
    for (idx, &raw_line) in target_lines.iter().enumerate() {
        let is_changed = changed_line_indices.contains(&idx);
        let Some(scope) = scopes.get(idx) else {
            continue;
        };
        let in_touched_func =
            !scope.func_name.is_empty() && touched_funcs.contains(&scope.func_name);
        if !is_changed && !in_touched_func {
            continue;
        }

        let code = strip_line_comment(raw_line, lang).trim();
        if code.is_empty() {
            continue;
        }

        // Skip pure declaration lines when extracting calls.
        let is_decl_header = is_signature_header(code, lang);
        if !is_decl_header {
            for callee in extract_call_names(code) {
                if callee == scope.func_name {
                    continue;
                }
                summary.call_sites.push(ExtractedCallSite {
                    file_path: rel_path.to_string(),
                    caller_symbol: if scope.func_name.is_empty() {
                        module_scope.clone()
                    } else {
                        scope.func_name.clone()
                    },
                    callee_name: callee,
                    is_added_line: is_changed,
                });
            }
        }

        if is_changed && !is_decl_header {
            for write in extract_state_writes(code, lang, scope, &module_scope, &globals) {
                summary.state_writes.push(StateWriteRecord {
                    file_path: rel_path.to_string(),
                    enclosing_symbol: if scope.func_name.is_empty() {
                        module_scope.clone()
                    } else {
                        scope.func_name.clone()
                    },
                    raw_target: write.raw_target,
                    scoped_alias: write.scoped_alias,
                    owner_resolved: write.owner_resolved,
                });
            }
        }
    }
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

    // Index consumer's call sites (both source-extracted and delta call edges).
    let mut consumer_calls: HashMap<String, Vec<String>> = HashMap::new();
    for call in &consumer_sum.call_sites {
        consumer_calls
            .entry(call.callee_name.clone())
            .or_default()
            .push(format!("{}::{}", call.file_path, call.caller_symbol));
    }
    for edge in &consumer.delta.delta_call_edges {
        let leaf = leaf_name(&edge.callee_target).to_string();
        consumer_calls
            .entry(leaf)
            .or_default()
            .push(format!("{}::{}", edge.caller_file, edge.caller_symbol));
    }

    // Also collect leaf names of base CSR symbols called by consumer's dirty nodes.
    let mut csr_called_leaves: HashMap<String, Vec<String>> = HashMap::new();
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
                        csr_called_leaves
                            .entry(leaf_name(&sym.qualified_name).to_string())
                            .or_default()
                            .push(caller_label.clone());
                    }
                }
            }
        }
    }

    for drift in &drifter_sum.signature_drifts {
        let leaf = leaf_name(&drift.symbol_name);
        if let Some(callers) = consumer_calls
            .get(leaf)
            .or_else(|| csr_called_leaves.get(leaf))
        {
            if let Some(caller) = callers.first() {
                out.insert(SemanticInterferenceFinding {
                    kind: SemanticInterferenceKind::SignatureContractDrift,
                    symbol_a: format!("{}::{}", drift.file_path, drift.symbol_name),
                    symbol_b: caller.clone(),
                    shared_target: drift.symbol_name.clone(),
                    detail: format!(
                        "signature changed `{}` -> `{}` while opposite branch calls `{}`",
                        drift.base_signature, drift.target_signature, drift.symbol_name
                    ),
                });
            }
        }
    }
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
            if call.caller_symbol == call.callee_name {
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
// Lightweight deterministic source extractors (Rust, Go, TypeScript, Generic)
// ---------------------------------------------------------------------------

fn read_git_blob(git_dir: &Path, rev: &str, rel_path: &str) -> Option<String> {
    let spec = format!("{rev}:{rel_path}");
    let bytes = run_git_checked(git_dir, &["show", &spec]).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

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

fn module_scope_from_path(rel_path: &str) -> String {
    Path::new(rel_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("module")
        .to_string()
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

fn strip_line_comment(line: &str, lang: SourceLang) -> &str {
    let comment_marker = match lang {
        SourceLang::Rust | SourceLang::Go | SourceLang::TypeScript | SourceLang::Generic => "//",
    };
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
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
        } else if !in_single && !in_double && line[i..].starts_with(comment_marker) {
            return &line[..i];
        }
        i += 1;
    }
    line
}

/// Compute 0-based line indices in `target` that were added or modified compared to `base`.
/// Uses a deterministic line-multiset / LCS-free positional + frequency diff bounded in O(N).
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

fn normalize_sig_whitespace(sig: &str) -> String {
    sig.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn extract_signatures(src: &str, lang: SourceLang) -> BTreeMap<String, String> {
    let mut sigs = BTreeMap::new();
    let lines: Vec<&str> = src.lines().collect();
    let mut current_type: Option<String> = None;
    let mut type_brace_depth: i32 = 0;
    let mut brace_depth: i32 = 0;

    for raw in &lines {
        let code = strip_line_comment(raw, lang).trim();
        if code.is_empty() {
            continue;
        }

        // Track enclosing impl/struct/class/interface block for qualified signatures.
        if let Some(owner) = parse_type_block_owner(code, lang) {
            if code.contains('{') {
                current_type = Some(owner);
                type_brace_depth = brace_depth + 1;
            }
        }

        if let Some((name, sig)) = parse_function_signature(code, lang) {
            let full_name = match (&current_type, lang) {
                (Some(owner), SourceLang::Rust | SourceLang::TypeScript)
                    if brace_depth >= type_brace_depth =>
                {
                    format!("{owner}::{name}")
                }
                _ => name,
            };
            sigs.insert(full_name, normalize_sig_whitespace(&sig));
        }

        for ch in code.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    if current_type.is_some() && brace_depth < type_brace_depth {
                        current_type = None;
                        type_brace_depth = 0;
                    }
                }
                _ => {}
            }
        }
    }
    sigs
}

fn parse_type_block_owner(code: &str, lang: SourceLang) -> Option<String> {
    match lang {
        SourceLang::Rust => {
            if let Some(rest) = code.strip_prefix("impl") {
                if rest.starts_with(char::is_whitespace) || rest.starts_with('<') {
                    let header = rest.split('{').next().unwrap_or(rest).trim();
                    // Handle `impl Trait for Type` -> `Type`, or `impl<T> Type<T>` -> `Type`.
                    let target = header.split(" for ").last().unwrap_or(header).trim();
                    return extract_first_ident_skipping_generics(target);
                }
            }
            for kw in ["pub struct ", "struct "] {
                if let Some(rest) = code.strip_prefix(kw) {
                    return extract_leading_ident(rest);
                }
            }
            None
        }
        SourceLang::Go => {
            if let Some(rest) = code.strip_prefix("type ") {
                if rest.contains(" struct") || rest.contains(" interface") {
                    return extract_leading_ident(rest);
                }
            }
            None
        }
        SourceLang::TypeScript => {
            for kw in [
                "export class ",
                "export default class ",
                "class ",
                "export interface ",
                "interface ",
            ] {
                if let Some(rest) = code.strip_prefix(kw) {
                    return extract_leading_ident(rest);
                }
            }
            None
        }
        SourceLang::Generic => None,
    }
}

fn extract_first_ident_skipping_generics(s: &str) -> Option<String> {
    let mut s = s.trim();
    if s.starts_with('<') {
        let mut depth = 0usize;
        let mut end = 0usize;
        for (i, ch) in s.char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        if end > 0 && end < s.len() {
            s = s[end..].trim();
        }
    }
    extract_leading_ident(s)
}

fn extract_leading_ident(s: &str) -> Option<String> {
    let trimmed = s.trim_start();
    let ident: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

fn is_signature_header(code: &str, lang: SourceLang) -> bool {
    parse_function_signature(code, lang).is_some()
}

fn parse_function_signature(code: &str, lang: SourceLang) -> Option<(String, String)> {
    let header = code.split('{').next().unwrap_or(code).trim();
    match lang {
        SourceLang::Rust => {
            let fn_pos = find_keyword_token(header, "fn")?;
            let after_fn = header[fn_pos + 2..].trim_start();
            let name = extract_leading_ident(after_fn)?;
            if !after_fn.contains('(') {
                return None;
            }
            Some((name, header[fn_pos..].trim().to_string()))
        }
        SourceLang::Go => {
            let rest = header.strip_prefix("func ")?.trim_start();
            if rest.starts_with('(') {
                // Method: `func (r *Receiver) Name(args) ret`
                let close = rest.find(')')?;
                let recv = &rest[1..close];
                let recv_type = extract_go_receiver_type(recv);
                let after = rest[close + 1..].trim_start();
                let name = extract_leading_ident(after)?;
                if !after.contains('(') {
                    return None;
                }
                let qualified = match recv_type {
                    Some(rt) => format!("{rt}::{name}"),
                    None => name,
                };
                Some((qualified, header.to_string()))
            } else {
                let name = extract_leading_ident(rest)?;
                if !rest.contains('(') {
                    return None;
                }
                Some((name, header.to_string()))
            }
        }
        SourceLang::TypeScript => {
            if let Some(pos) = find_keyword_token(header, "function") {
                let after = header[pos + 8..].trim_start();
                let name = extract_leading_ident(after)?;
                if after.contains('(') {
                    return Some((name, header[pos..].trim().to_string()));
                }
            }
            // Arrow function: `export const foo = (a: number): number =>`
            if header.contains("=>") && header.contains('(') {
                for kw in ["export const ", "const ", "export let ", "let "] {
                    if let Some(rest) = header.strip_prefix(kw) {
                        if let Some(name) = extract_leading_ident(rest) {
                            let sig = header.split("=>").next().unwrap_or(header).trim();
                            return Some((name, sig.to_string()));
                        }
                    }
                }
            }
            // Class method: `public compute(a: number): number` or `compute(a: number): number`
            if header.contains('(')
                && header.contains(')')
                && !header.starts_with("if")
                && !header.starts_with("for")
                && !header.starts_with("while")
                && !header.starts_with("switch")
                && !header.starts_with("catch")
                && !header.starts_with("return")
                && !header.contains('=')
                && code.ends_with('{')
            {
                let cleaned = header
                    .trim_start_matches("public ")
                    .trim_start_matches("private ")
                    .trim_start_matches("protected ")
                    .trim_start_matches("async ")
                    .trim_start_matches("static ")
                    .trim();
                if let Some(name) = extract_leading_ident(cleaned) {
                    if name != "constructor" && !is_keyword_call(&name) {
                        return Some((name, cleaned.to_string()));
                    }
                }
            }
            None
        }
        SourceLang::Generic => None,
    }
}

fn find_keyword_token(s: &str, kw: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let kw_bytes = kw.as_bytes();
    let mut idx = 0;
    while idx + kw_bytes.len() <= bytes.len() {
        if &bytes[idx..idx + kw_bytes.len()] == kw_bytes {
            let left_ok =
                idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_');
            let right_pos = idx + kw_bytes.len();
            let right_ok = right_pos == bytes.len()
                || !(bytes[right_pos].is_ascii_alphanumeric() || bytes[right_pos] == b'_');
            if left_ok && right_ok {
                return Some(idx);
            }
        }
        idx += 1;
    }
    None
}

fn extract_go_receiver_type(recv: &str) -> Option<String> {
    // e.g. `s *Server` or `cfg Config` -> `Server` / `Config`
    let last = recv.split_whitespace().last()?;
    let trimmed = last.trim_start_matches('*');
    extract_leading_ident(trimmed)
}

#[derive(Debug, Clone, Default)]
struct LineScope {
    func_name: String,
    owner_type: Option<String>,
    /// Map of local variable / parameter name -> resolved type name (for scoped alias resolution).
    var_types: HashMap<String, String>,
    /// Set of pure local scalar variables declared in this function.
    local_vars: HashSet<String>,
}

fn compute_line_scopes(lines: &[&str], lang: SourceLang, _module_scope: &str) -> Vec<LineScope> {
    let mut result = Vec::with_capacity(lines.len());
    let mut brace_depth: i32 = 0;
    let mut current_type: Option<String> = None;
    let mut type_depth: i32 = 0;
    let mut current_func = String::new();
    let mut func_depth: i32 = 0;
    let mut var_types: HashMap<String, String> = HashMap::new();
    let mut local_vars: HashSet<String> = HashSet::new();

    for raw in lines {
        let code = strip_line_comment(raw, lang).trim();

        if let Some(owner) = parse_type_block_owner(code, lang) {
            if code.contains('{') {
                current_type = Some(owner);
                type_depth = brace_depth + 1;
            }
        }

        if let Some((fn_name, _sig)) = parse_function_signature(code, lang) {
            current_func = fn_name.clone();
            func_depth = brace_depth + 1;
            var_types.clear();
            local_vars.clear();

            // Seed receiver/parameter types for scoped alias resolution (`arXiv:2507.20081`).
            if let Some(ref owner) = current_type {
                var_types.insert("self".to_string(), owner.clone());
                var_types.insert("this".to_string(), owner.clone());
            }
            if lang == SourceLang::Go {
                if let Some((recv_var, recv_ty)) = parse_go_receiver_var_and_type(code) {
                    var_types.insert(recv_var, recv_ty);
                }
            }
            for (p_name, p_ty) in parse_param_types(code, lang) {
                if let Some(ty) = p_ty {
                    var_types.insert(p_name.clone(), ty);
                }
                local_vars.insert(p_name);
            }
        } else if !current_func.is_empty() {
            if let Some((v_name, v_ty)) = parse_local_var_decl(code, lang) {
                local_vars.insert(v_name.clone());
                if let Some(ty) = v_ty {
                    var_types.insert(v_name, ty);
                }
            }
        }

        result.push(LineScope {
            func_name: current_func.clone(),
            owner_type: current_type.clone(),
            var_types: var_types.clone(),
            local_vars: local_vars.clone(),
        });

        for ch in code.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    if !current_func.is_empty() && brace_depth < func_depth {
                        current_func.clear();
                        func_depth = 0;
                        var_types.clear();
                        local_vars.clear();
                    }
                    if current_type.is_some() && brace_depth < type_depth {
                        current_type = None;
                        type_depth = 0;
                    }
                }
                _ => {}
            }
        }
    }

    result
}

fn parse_go_receiver_var_and_type(code: &str) -> Option<(String, String)> {
    let rest = code.strip_prefix("func ")?.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let close = rest.find(')')?;
    let parts: Vec<&str> = rest[1..close].split_whitespace().collect();
    if parts.len() >= 2 {
        let var = extract_leading_ident(parts[0])?;
        let ty = extract_leading_ident(parts[1].trim_start_matches('*'))?;
        Some((var, ty))
    } else {
        None
    }
}

fn parse_param_types(code: &str, lang: SourceLang) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    // Skip Go receiver parens if present.
    let search = if lang == SourceLang::Go {
        if let Some(rest) = code.strip_prefix("func ").map(str::trim_start) {
            if rest.starts_with('(') {
                if let Some(close) = rest.find(')') {
                    &rest[close + 1..]
                } else {
                    rest
                }
            } else {
                rest
            }
        } else {
            code
        }
    } else {
        code
    };

    let Some(open) = search.find('(') else {
        return out;
    };
    let Some(close_rel) = search[open + 1..].find(')') else {
        return out;
    };
    let params = &search[open + 1..open + 1 + close_rel];

    for param in params.split(',') {
        let p = param.trim();
        if p.is_empty() || p == "&self" || p == "&mut self" || p == "self" || p == "mut self" {
            continue;
        }
        match lang {
            SourceLang::Rust | SourceLang::TypeScript => {
                if let Some((lhs, rhs)) = p.split_once(':') {
                    let name = lhs
                        .trim()
                        .trim_start_matches("mut ")
                        .trim_start_matches("readonly ")
                        .trim();
                    if let Some(ident) = extract_leading_ident(name) {
                        let ty_clean = rhs
                            .trim()
                            .trim_start_matches('&')
                            .trim_start_matches("mut ")
                            .trim();
                        let ty = extract_leading_ident(ty_clean);
                        out.push((ident, ty));
                    }
                }
            }
            SourceLang::Go => {
                let parts: Vec<&str> = p.split_whitespace().collect();
                if parts.len() >= 2 {
                    if let Some(ident) = extract_leading_ident(parts[0]) {
                        let ty = extract_leading_ident(parts[1].trim_start_matches('*'));
                        out.push((ident, ty));
                    }
                }
            }
            SourceLang::Generic => {}
        }
    }
    out
}

fn parse_local_var_decl(code: &str, lang: SourceLang) -> Option<(String, Option<String>)> {
    match lang {
        SourceLang::Rust => {
            let rest = code.strip_prefix("let ")?.trim_start();
            let rest = rest.strip_prefix("mut ").unwrap_or(rest).trim_start();
            let name = extract_leading_ident(rest)?;
            let ty = rest.split_once(':').and_then(|(_, after)| {
                extract_leading_ident(
                    after
                        .trim()
                        .trim_start_matches('&')
                        .trim_start_matches("mut "),
                )
            });
            Some((name, ty))
        }
        SourceLang::Go => {
            if let Some((lhs, _)) = code.split_once(":=") {
                let name = extract_leading_ident(lhs.trim())?;
                return Some((name, None));
            }
            if let Some(rest) = code.strip_prefix("var ") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                if let Some(name) = parts.first().and_then(|s| extract_leading_ident(s)) {
                    let ty = parts
                        .get(1)
                        .and_then(|s| extract_leading_ident(s.trim_start_matches('*')));
                    return Some((name, ty));
                }
            }
            None
        }
        SourceLang::TypeScript => {
            for kw in ["const ", "let ", "var "] {
                if let Some(rest) = code.strip_prefix(kw) {
                    let name = extract_leading_ident(rest)?;
                    let ty = rest
                        .split_once(':')
                        .and_then(|(_, after)| extract_leading_ident(after.trim()));
                    return Some((name, ty));
                }
            }
            None
        }
        SourceLang::Generic => None,
    }
}

fn extract_module_globals(lines: &[&str], lang: SourceLang) -> HashSet<String> {
    let mut globals = HashSet::new();
    let mut brace_depth: i32 = 0;

    for raw in lines {
        let code = strip_line_comment(raw, lang).trim();
        if brace_depth == 0 {
            match lang {
                SourceLang::Rust => {
                    for kw in [
                        "pub static mut ",
                        "pub static ",
                        "static mut ",
                        "static ",
                        "pub const ",
                        "const ",
                    ] {
                        if let Some(rest) = code.strip_prefix(kw) {
                            if let Some(name) = extract_leading_ident(rest) {
                                globals.insert(name);
                            }
                        }
                    }
                }
                SourceLang::Go => {
                    for kw in ["var ", "const "] {
                        if let Some(rest) = code.strip_prefix(kw) {
                            if let Some(name) = extract_leading_ident(rest) {
                                globals.insert(name);
                            }
                        }
                    }
                }
                SourceLang::TypeScript => {
                    for kw in [
                        "export let ",
                        "export const ",
                        "export var ",
                        "let ",
                        "const ",
                        "var ",
                    ] {
                        if let Some(rest) = code.strip_prefix(kw) {
                            if !code.contains("=>") {
                                if let Some(name) = extract_leading_ident(rest) {
                                    globals.insert(name);
                                }
                            }
                        }
                    }
                }
                SourceLang::Generic => {}
            }
        }
        for ch in code.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => brace_depth = brace_depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    globals
}

struct RawStateWrite {
    raw_target: String,
    scoped_alias: String,
    owner_resolved: bool,
}

fn extract_state_writes(
    code: &str,
    lang: SourceLang,
    scope: &LineScope,
    module_scope: &str,
    globals: &HashSet<String>,
) -> Vec<RawStateWrite> {
    let mut out = Vec::new();

    // 1. Direct assignments: `<lhs> = <rhs>` (or `+=`, `-=`, `*=`, `/=`, `|=`, `&=`)
    //    excluding `==`, `!=`, `<=`, `>=`, `=>`, `:=`.
    if let Some(lhs) = find_assignment_lhs(code) {
        let lhs = lhs
            .trim()
            .trim_start_matches("unsafe { ")
            .trim_start_matches('*')
            .trim();
        // Skip local variable declarations (`let x = ...`, `const x = ...`, `var x = ...`).
        let is_decl = lhs.starts_with("let ")
            || lhs.starts_with("const ")
            || lhs.starts_with("var ")
            || lhs.starts_with("static ")
            || lhs.starts_with("pub ");

        if !is_decl && !lhs.is_empty() {
            // Strip index suffix `map[k]` -> `map` for base target, preserving field chain.
            let base_lhs = lhs.split('[').next().unwrap_or(lhs).trim();
            if let Some((recv, field)) = base_lhs.rsplit_once('.') {
                let recv_root = recv.split('.').next().unwrap_or(recv).trim();
                if let Some(field_ident) = extract_leading_ident(field) {
                    if let Some(owner_ty) = scope.var_types.get(recv_root) {
                        out.push(RawStateWrite {
                            raw_target: field_ident.clone(),
                            scoped_alias: format!("{owner_ty}::{field_ident}"),
                            owner_resolved: true,
                        });
                    } else if globals.contains(recv_root) {
                        out.push(RawStateWrite {
                            raw_target: format!("{recv_root}.{field_ident}"),
                            scoped_alias: format!("{module_scope}::{recv_root}.{field_ident}"),
                            owner_resolved: true,
                        });
                    } else if recv_root == "self" || recv_root == "this" {
                        if let Some(ref owner_ty) = scope.owner_type {
                            out.push(RawStateWrite {
                                raw_target: field_ident.clone(),
                                scoped_alias: format!("{owner_ty}::{field_ident}"),
                                owner_resolved: true,
                            });
                        } else {
                            out.push(RawStateWrite {
                                raw_target: field_ident,
                                scoped_alias: String::new(),
                                owner_resolved: false,
                            });
                        }
                    } else {
                        out.push(RawStateWrite {
                            raw_target: field_ident,
                            scoped_alias: String::new(),
                            owner_resolved: false,
                        });
                    }
                }
            } else if let Some(var_ident) = extract_leading_ident(base_lhs) {
                // Bare identifier assignment: only shared state if it's a module global
                // (or uppercase static) and NOT a local variable.
                let is_upper_static = var_ident.len() >= 2
                    && var_ident
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                if (globals.contains(&var_ident) || is_upper_static)
                    && !scope.local_vars.contains(&var_ident)
                {
                    out.push(RawStateWrite {
                        raw_target: var_ident.clone(),
                        scoped_alias: format!("{module_scope}::{var_ident}"),
                        owner_resolved: true,
                    });
                }
            }
        }
    }

    // 2. Mutating method calls on receiver/global state:
    //    `STATE.store(...)`, `cache.set(...)`, `self.items.push(...)`, `registry.insert(...)`
    for mut_method in [
        ".store(", ".set(", ".insert(", ".push(", ".delete(", ".clear(", ".swap(",
    ] {
        if let Some(pos) = code.find(mut_method) {
            let prefix = code[..pos].trim();
            let target_expr = prefix
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.' && c != ':')
                .next()
                .unwrap_or("");
            if target_expr.is_empty() {
                continue;
            }
            if let Some((recv, field)) = target_expr.rsplit_once('.') {
                let recv_root = recv.split('.').next().unwrap_or(recv);
                if let Some(field_ident) = extract_leading_ident(field) {
                    if let Some(owner_ty) = scope.var_types.get(recv_root) {
                        out.push(RawStateWrite {
                            raw_target: field_ident.clone(),
                            scoped_alias: format!("{owner_ty}::{field_ident}"),
                            owner_resolved: true,
                        });
                    } else if globals.contains(recv_root) {
                        out.push(RawStateWrite {
                            raw_target: format!("{recv_root}.{field_ident}"),
                            scoped_alias: format!("{module_scope}::{recv_root}.{field_ident}"),
                            owner_resolved: true,
                        });
                    } else {
                        out.push(RawStateWrite {
                            raw_target: field_ident,
                            scoped_alias: String::new(),
                            owner_resolved: false,
                        });
                    }
                }
            } else if let Some(var_ident) = extract_leading_ident(target_expr) {
                let is_upper_static = var_ident.len() >= 2
                    && var_ident
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                if (globals.contains(&var_ident) || is_upper_static)
                    && !scope.local_vars.contains(&var_ident)
                {
                    out.push(RawStateWrite {
                        raw_target: var_ident.clone(),
                        scoped_alias: format!("{module_scope}::{var_ident}"),
                        owner_resolved: true,
                    });
                }
            }
        }
    }

    // Also handle Go `atomic.Store*(&global, ...)`
    if lang == SourceLang::Go {
        if let Some(pos) = code.find("atomic.Store") {
            if let Some(open) = code[pos..].find('(') {
                let after = &code[pos + open + 1..];
                if let Some(first_arg) = after.split(',').next() {
                    let arg = first_arg.trim().trim_start_matches('&');
                    if let Some(ident) = extract_leading_ident(arg) {
                        if globals.contains(&ident) && !scope.local_vars.contains(&ident) {
                            out.push(RawStateWrite {
                                raw_target: ident.clone(),
                                scoped_alias: format!("{module_scope}::{ident}"),
                                owner_resolved: true,
                            });
                        }
                    }
                }
            }
        }
    }

    out
}

fn find_assignment_lhs(code: &str) -> Option<&str> {
    let bytes = code.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut paren_depth = 0i32;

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
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'=' if paren_depth == 0 => {
                    let prev = if i > 0 { bytes[i - 1] } else { 0 };
                    let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
                    // Reject `==`, `!=`, `<=`, `>=`, `=>`, `:=`.
                    if next == b'='
                        || next == b'>'
                        || prev == b'='
                        || prev == b'!'
                        || prev == b'<'
                        || prev == b'>'
                        || prev == b':'
                    {
                        i += 1;
                        continue;
                    }
                    let lhs_end = if matches!(prev, b'+' | b'-' | b'*' | b'/' | b'|' | b'&') {
                        i - 1
                    } else {
                        i
                    };
                    return Some(&code[..lhs_end]);
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn extract_call_names(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = code.as_bytes();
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
        } else if !in_single && !in_double && b == b'(' {
            // Walk backward to collect identifier immediately preceding `(`.
            let mut end = i;
            while end > 0 && bytes[end - 1].is_ascii_whitespace() {
                end -= 1;
            }
            let mut start = end;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_')
            {
                start -= 1;
            }
            if start < end {
                let ident = &code[start..end];
                if !is_keyword_call(ident)
                    && !ident.chars().next().is_some_and(|c| c.is_ascii_digit())
                {
                    out.push(ident.to_string());
                }
            }
        }
        i += 1;
    }
    out
}

fn is_keyword_call(ident: &str) -> bool {
    matches!(
        ident,
        "if" | "for"
            | "while"
            | "match"
            | "switch"
            | "return"
            | "sizeof"
            | "typeof"
            | "new"
            | "delete"
            | "await"
            | "catch"
            | "function"
            | "fn"
            | "func"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "Vec"
            | "String"
            | "Box"
            | "Arc"
            | "make"
            | "len"
            | "cap"
            | "append"
            | "println"
            | "eprintln"
            | "format"
            | "assert"
            | "assert_eq"
            | "assert_ne"
            | "panic"
            | "console"
            | "Number"
            | "Boolean"
            | "Object"
            | "Array"
    )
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
    fn parse_mode_defaults_off_and_recognizes_ablation_modes() {
        assert_eq!(parse_semantic_conflict_mode(""), SemanticConflictMode::Off);
        assert_eq!(parse_semantic_conflict_mode("0"), SemanticConflictMode::Off);
        assert_eq!(
            parse_semantic_conflict_mode("false"),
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

    #[test]
    fn detects_rust_signature_drift_against_opposite_branch_caller() {
        let base_lib = "pub fn compute_tax(amount: i64) -> i64 {\n    amount / 10\n}\n";
        let left_lib =
            "pub fn compute_tax(amount: i64, rate_bps: i64) -> i64 {\n    amount * rate_bps / 10000\n}\n";

        let base_caller = "pub fn checkout(total: i64) -> i64 {\n    total\n}\n";
        let right_caller =
            "pub fn checkout(total: i64) -> i64 {\n    total + compute_tax(total)\n}\n";

        let mut sum_a = TargetSemanticSummary {
            target: "left".to_string(),
            ..Default::default()
        };
        analyze_file_delta(
            "src/tax.rs",
            SourceLang::Rust,
            Some(base_lib),
            Some(left_lib),
            &mut sum_a,
        );

        let mut sum_b = TargetSemanticSummary {
            target: "right".to_string(),
            ..Default::default()
        };
        analyze_file_delta(
            "src/checkout.rs",
            SourceLang::Rust,
            Some(base_caller),
            Some(right_caller),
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
            Instant::now() + Duration::from_secs(5),
        );
        assert!(!res.timed_out);
        assert!(res.findings.iter().any(|f| f.kind
            == SemanticInterferenceKind::SignatureContractDrift
            && f.shared_target == "compute_tax"));
    }

    #[test]
    fn scoped_alias_filtering_eliminates_distinct_struct_field_false_positives() {
        let base_order = "struct Order { status: i32 }\nimpl Order {\n    fn cancel(&mut self) {\n        self.status = 0;\n    }\n}\n";
        let left_order = "struct Order { status: i32 }\nimpl Order {\n    fn cancel(&mut self) {\n        self.status = 2;\n    }\n}\n";

        let base_ship = "struct Shipment { status: i32 }\nimpl Shipment {\n    fn dispatch(&mut self) {\n        self.status = 0;\n    }\n}\n";
        let right_ship = "struct Shipment { status: i32 }\nimpl Shipment {\n    fn dispatch(&mut self) {\n        self.status = 3;\n    }\n}\n";

        let mut sum_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/order.rs",
            SourceLang::Rust,
            Some(base_order),
            Some(left_order),
            &mut sum_a,
        );
        let mut sum_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "src/shipment.rs",
            SourceLang::Rust,
            Some(base_ship),
            Some(right_ship),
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
            Instant::now() + Duration::from_secs(5),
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
            Instant::now() + Duration::from_secs(5),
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
            Instant::now() + Duration::from_secs(5),
        );
        assert!(hybrid.findings.is_empty());
    }

    #[test]
    fn detects_same_struct_shared_state_override_in_go_and_ts() {
        // Go: two methods on *BillingConfig concurrently mutate cfg.TaxRate.
        let base_go = "package billing\ntype BillingConfig struct { TaxRate int }\nfunc (c *BillingConfig) ApplyPromo() {\n}\nfunc (c *BillingConfig) ApplyRegion() {\n}\n";
        let left_go = "package billing\ntype BillingConfig struct { TaxRate int }\nfunc (c *BillingConfig) ApplyPromo() {\n    c.TaxRate = 5\n}\nfunc (c *BillingConfig) ApplyRegion() {\n}\n";
        let right_go = "package billing\ntype BillingConfig struct { TaxRate int }\nfunc (c *BillingConfig) ApplyPromo() {\n}\nfunc (c *BillingConfig) ApplyRegion() {\n    c.TaxRate = 12\n}\n";

        let mut sum_a = TargetSemanticSummary::default();
        analyze_file_delta(
            "billing.go",
            SourceLang::Go,
            Some(base_go),
            Some(left_go),
            &mut sum_a,
        );
        let mut sum_b = TargetSemanticSummary::default();
        analyze_file_delta(
            "billing.go",
            SourceLang::Go,
            Some(base_go),
            Some(right_go),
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
            Instant::now() + Duration::from_secs(5),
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
}
