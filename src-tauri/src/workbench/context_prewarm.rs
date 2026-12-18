//! Study 006: gated in-process DevMap context-pack pre-warming at agent launch.
//!
//! Compiled only when Cargo feature `research-context-prewarm` is enabled (off
//! in `default`), and active at runtime only when `WAYLODE_RESEARCH_CONTEXT_PREWARM=1`.
//! Enforces a strict 250 ms fallback deadline, redacts secrets through
//! `crate::ledger::redact::text`, caps injected packs at 4,000 tokens
//! (`BYTES_PER_TOKEN = 4`), and suppresses unused `devmap_*` MCP schemas via
//! `WAYLODE_MCP_NO_DEVMAP=1` when pre-warming succeeds.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use devmap_query::{
    parse_exp_flag, Cancel, ContextPackOmissions, ContextPackOptions, ContextPackReport,
    IndexState, StoreQueryEngine, CONTEXT_PACK_DEFAULT_FOCAL_COUNT, CONTEXT_PACK_DEFAULT_HOPS,
    CONTEXT_PACK_DEFAULT_MAX_NODES, CONTEXT_PACK_DEFAULT_MIN_CONFIDENCE,
};
use serde::{Deserialize, Serialize};

/// Runtime opt-in environment variable gating Study 006 pre-warming.
pub const RESEARCH_CONTEXT_PREWARM_ENV: &str = "WAYLODE_RESEARCH_CONTEXT_PREWARM";

/// Optional token budget override (`1500..=4000`, default `3200`).
pub const RESEARCH_CONTEXT_PREWARM_BUDGET_ENV: &str = "WAYLODE_RESEARCH_CONTEXT_PREWARM_BUDGET";

/// Optional JSONL telemetry sink path for Study 006 paired analysis.
pub const RESEARCH_CONTEXT_PREWARM_TELEMETRY_ENV: &str =
    "WAYLODE_RESEARCH_CONTEXT_PREWARM_TELEMETRY_PATH";

/// Section heading appended after `## Previous attempts`.
pub const CONTEXT_PACK_HEADING: &str = "## DevMap context pack";

/// Canonical bytes-per-token ratio shared with `devmap-query`.
pub const BYTES_PER_TOKEN: usize = 4;

/// Minimum allowed context-pack token budget.
pub const MIN_PREWARM_TOKENS: u32 = 1_500;

/// Default context-pack token budget.
pub const DEFAULT_PREWARM_TOKENS: u32 = 3_200;

/// Hard ceiling on injected context-pack tokens (4,000 tokens = 16,000 bytes).
pub const MAX_PREWARM_TOKENS: u32 = 4_000;

/// Hard ceiling on rendered `## DevMap context pack` section bytes.
pub const MAX_PREWARM_BYTES: usize = (MAX_PREWARM_TOKENS as usize) * BYTES_PER_TOKEN;

/// Strict wall-clock deadline so pre-warming never blocks or fails a launch.
pub const PREWARM_DEADLINE: Duration = Duration::from_millis(250);

/// Maximum query bytes extracted from the task brief for `context_pack_scoped`.
const MAX_QUERY_BYTES: usize = 1_024;

/// Outcome status of a single launch's pre-warming attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrewarmStatus {
    Disabled,
    Injected,
    Fallback,
}

/// Structured per-launch telemetry recorded for Study 006 paired analysis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrewarmTelemetry {
    pub status: PrewarmStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    pub latency_ms: u64,
    pub tokens_packed: u32,
    pub token_budget: u32,
    pub focal_count: usize,
    pub neighbor_count: usize,
    pub csr_used: bool,
    pub omissions: ContextPackOmissions,
    pub suppress_devmap_mcp: bool,
}

/// Result of attempting to pre-warm a task brief.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrewarmOutcome {
    pub markdown: String,
    pub suppress_devmap_mcp: bool,
    pub telemetry: PrewarmTelemetry,
}

/// Returns `true` when `WAYLODE_RESEARCH_CONTEXT_PREWARM` is set to a truthy value.
pub fn is_runtime_enabled() -> bool {
    std::env::var(RESEARCH_CONTEXT_PREWARM_ENV)
        .ok()
        .is_some_and(|raw| parse_exp_flag(&raw))
}

/// Resolves the requested token budget clamped to `[1_500, 4_000]`.
pub fn configured_token_budget() -> u32 {
    std::env::var(RESEARCH_CONTEXT_PREWARM_BUDGET_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .map(|v| v.clamp(MIN_PREWARM_TOKENS, MAX_PREWARM_TOKENS))
        .unwrap_or(DEFAULT_PREWARM_TOKENS)
}

/// Extract a concise, deterministic task query from `markdown`, ignoring
/// `## Previous attempts` and static `AGENT_GUIDANCE` boilerplate.
pub fn extract_query_from_brief(markdown: &str) -> String {
    let without_prior = markdown
        .split("## Previous attempts")
        .next()
        .unwrap_or(markdown);
    let mut query = String::new();
    let mut in_guidance = false;
    for line in without_prior.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") {
            let lower = trimmed.to_ascii_lowercase();
            in_guidance = lower.contains("guidance")
                || lower.contains("working rules")
                || lower.contains("how to work")
                || lower.contains("devmap context pack");
            if in_guidance {
                continue;
            }
        }
        if in_guidance || trimmed.is_empty() || trimmed.starts_with("```") {
            continue;
        }
        if !query.is_empty() {
            query.push(' ');
        }
        let remaining = MAX_QUERY_BYTES.saturating_sub(query.len());
        if remaining == 0 {
            break;
        }
        if trimmed.len() <= remaining {
            query.push_str(trimmed);
        } else {
            let mut cut = remaining;
            while cut > 0 && !trimmed.is_char_boundary(cut) {
                cut -= 1;
            }
            query.push_str(&trimmed[..cut]);
            break;
        }
    }
    query.trim().to_owned()
}

/// Render a [`ContextPackReport`] into a deterministic, redacted, byte-bounded
/// `## DevMap context pack` Markdown section.
pub fn render_context_pack_section(
    report: &ContextPackReport,
    max_section_bytes: usize,
) -> Option<String> {
    if report.focal.is_empty() && report.neighbors.is_empty() {
        return None;
    }
    let cap = max_section_bytes.min(MAX_PREWARM_BYTES);
    let mut out = String::with_capacity(cap.min(16_384));

    let _ = writeln!(out, "{CONTEXT_PACK_HEADING}");
    let _ = writeln!(
        out,
        "<!-- devmap_context_pack tokens_used={} token_budget={} max_hops={} min_confidence={:.1} csr_used={} budget_exhausted={} focal_omitted={} neighbors_truncated_by_node_cap={} neighbors_truncated_by_budget={} neighbors_omitted_by_hop_cap={} low_confidence_edges_dropped={} missing_source_files={} -->",
        report.tokens_used,
        report.token_budget,
        report.max_hops,
        report.min_confidence,
        report.omissions.csr_used,
        report.omissions.budget_exhausted,
        report.omissions.focal_omitted,
        report.omissions.neighbors_truncated_by_node_cap,
        report.omissions.neighbors_truncated_by_budget,
        report.omissions.neighbors_omitted_by_hop_cap,
        report.omissions.low_confidence_edges_dropped,
        report.omissions.missing_source_files,
    );
    let _ = writeln!(
        out,
        "Pre-warmed structural context ({}/{} tokens; {} focal, {} 2-hop CSR neighbors; omissions: focal_omitted={}, node_cap={}, budget_cap={}, hop_cap={}, low_conf_dropped={}, missing_files={}).\n",
        report.tokens_used,
        report.token_budget,
        report.focal.len(),
        report.neighbors.len(),
        report.omissions.focal_omitted,
        report.omissions.neighbors_truncated_by_node_cap,
        report.omissions.neighbors_truncated_by_budget,
        report.omissions.neighbors_omitted_by_hop_cap,
        report.omissions.low_confidence_edges_dropped,
        report.omissions.missing_source_files,
    );

    if !report.focal.is_empty() {
        out.push_str("### Focal symbols\n\n");
        for sym in &report.focal {
            let mut block = String::new();
            let _ = writeln!(
                block,
                "#### `{}` (`{}` · `{}:{}-{}`)",
                sym.qualified_name, sym.kind, sym.file_path, sym.line, sym.end_line
            );
            if let Some(sig) = sym.signature.as_deref().filter(|s| !s.trim().is_empty()) {
                let _ = writeln!(block, "Signature: `{}`", sig.trim());
            }
            block.push_str("```\n");
            block.push_str(sym.body.trim_end());
            block.push_str("\n```\n");
            if sym.body_truncated {
                block.push_str("_(body truncated to fit token budget)_\n");
            }
            block.push('\n');

            if out.len() + block.len() > cap {
                break;
            }
            out.push_str(&block);
        }
    }

    if !report.neighbors.is_empty() {
        let header = "### Graph neighbors (2-hop CSR skeletons)\n\n";
        if out.len() + header.len() < cap {
            out.push_str(header);
            for nb in &report.neighbors {
                let mut line = format!(
                    "- [hop {} {}] `{}` (`{}` · `{}:{}-{}`)",
                    nb.hop,
                    nb.relation,
                    nb.qualified_name,
                    nb.kind,
                    nb.file_path,
                    nb.line,
                    nb.end_line
                );
                if let Some(sig) = nb.signature.as_deref().filter(|s| !s.trim().is_empty()) {
                    let _ = write!(line, " — `{}`", sig.trim());
                }
                if let Some(doc) = nb.docstring.as_deref().filter(|s| !s.trim().is_empty()) {
                    let _ = write!(line, " — {}", doc.trim());
                }
                line.push('\n');
                if out.len() + line.len() > cap {
                    break;
                }
                out.push_str(&line);
            }
        }
    }

    // Scrub any secret-matching text before enforcing final byte cap.
    let redacted = crate::ledger::redact::text(&out);
    if redacted.len() <= cap {
        Some(redacted)
    } else {
        let mut cut = cap;
        while cut > 0 && !redacted.is_char_boundary(cut) {
            cut -= 1;
        }
        let mut clipped = redacted[..cut].to_owned();
        if !clipped.ends_with('\n') {
            clipped.push('\n');
        }
        Some(clipped)
    }
}

fn record_telemetry(telemetry: &PrewarmTelemetry) {
    // Log only non-PII numeric/enum telemetry fields (CodeQL-safe).
    log::info!(
        target: "workbench",
        "context_prewarm status={:?} fallback={:?} latency_ms={} tokens_packed={} token_budget={} focal={} neighbors={} csr_used={} budget_exhausted={} focal_omitted={} node_cap={} budget_cap={} hop_cap={} low_conf_dropped={} missing_files={} suppress_devmap_mcp={}",
        telemetry.status,
        telemetry.fallback_reason.as_deref().unwrap_or("none"),
        telemetry.latency_ms,
        telemetry.tokens_packed,
        telemetry.token_budget,
        telemetry.focal_count,
        telemetry.neighbor_count,
        telemetry.csr_used,
        telemetry.omissions.budget_exhausted,
        telemetry.omissions.focal_omitted,
        telemetry.omissions.neighbors_truncated_by_node_cap,
        telemetry.omissions.neighbors_truncated_by_budget,
        telemetry.omissions.neighbors_omitted_by_hop_cap,
        telemetry.omissions.low_confidence_edges_dropped,
        telemetry.omissions.missing_source_files,
        telemetry.suppress_devmap_mcp,
    );

    if let Ok(path) = std::env::var(RESEARCH_CONTEXT_PREWARM_TELEMETRY_ENV) {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            if let Ok(line) = serde_json::to_string(telemetry) {
                if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(trimmed) {
                    let _ = writeln!(file, "{line}");
                }
            }
        }
    }
}

fn fallback_outcome(
    markdown: &str,
    token_budget: u32,
    latency_ms: u64,
    reason: impl Into<String>,
) -> PrewarmOutcome {
    let telemetry = PrewarmTelemetry {
        status: PrewarmStatus::Fallback,
        fallback_reason: Some(reason.into()),
        latency_ms,
        tokens_packed: 0,
        token_budget,
        focal_count: 0,
        neighbor_count: 0,
        csr_used: false,
        omissions: ContextPackOmissions::default(),
        suppress_devmap_mcp: false,
    };
    record_telemetry(&telemetry);
    PrewarmOutcome {
        markdown: markdown.to_owned(),
        suppress_devmap_mcp: false,
        telemetry,
    }
}

/// Attempt to pre-warm `markdown` using the worktree's `DevmapMode::Stacked`
/// (or local) DevMap store when `WAYLODE_RESEARCH_CONTEXT_PREWARM=1`.
///
/// Never blocks past [`PREWARM_DEADLINE`] (250 ms) and never fails a launch.
pub fn prewarm_brief(cwd: &str, markdown: &str, max_brief_total_bytes: usize) -> PrewarmOutcome {
    if !is_runtime_enabled() {
        return PrewarmOutcome {
            markdown: markdown.to_owned(),
            suppress_devmap_mcp: false,
            telemetry: PrewarmTelemetry {
                status: PrewarmStatus::Disabled,
                fallback_reason: None,
                latency_ms: 0,
                tokens_packed: 0,
                token_budget: 0,
                focal_count: 0,
                neighbor_count: 0,
                csr_used: false,
                omissions: ContextPackOmissions::default(),
                suppress_devmap_mcp: false,
            },
        };
    }

    prewarm_brief_with_deadline(
        cwd,
        markdown,
        max_brief_total_bytes,
        configured_token_budget(),
        PREWARM_DEADLINE,
    )
}

/// Core pre-warming entry point with explicit budget and deadline (used by
/// [`prewarm_brief`] and unit/benchmark tests).
pub fn prewarm_brief_with_deadline(
    cwd: &str,
    markdown: &str,
    max_brief_total_bytes: usize,
    token_budget: u32,
    deadline: Duration,
) -> PrewarmOutcome {
    let started = Instant::now();
    let token_budget = token_budget.clamp(MIN_PREWARM_TOKENS, MAX_PREWARM_TOKENS);

    if cwd.trim().is_empty() {
        return fallback_outcome(markdown, token_budget, 0, "empty_cwd");
    }

    let query = extract_query_from_brief(markdown);
    if query.is_empty() {
        return fallback_outcome(markdown, token_budget, 0, "empty_query");
    }

    let separator = if markdown.ends_with("\n\n") {
        ""
    } else if markdown.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let remaining_total = max_brief_total_bytes.saturating_sub(markdown.len() + separator.len());
    let section_cap = MAX_PREWARM_BYTES.min(remaining_total);
    if section_cap < 256 {
        return fallback_outcome(markdown, token_budget, 0, "brief_budget_exhausted");
    }

    let opts = ContextPackOptions {
        token_budget,
        max_hops: CONTEXT_PACK_DEFAULT_HOPS,
        max_nodes: CONTEXT_PACK_DEFAULT_MAX_NODES,
        focal_count: CONTEXT_PACK_DEFAULT_FOCAL_COUNT,
        min_confidence: CONTEXT_PACK_DEFAULT_MIN_CONFIDENCE,
    };

    let cancel = Cancel::new();
    let worker_cancel = cancel.clone();
    let cwd_owned = cwd.to_owned();
    let query_owned = query.clone();
    let (tx, rx) = mpsc::sync_channel::<Result<ContextPackReport, String>>(1);

    let spawn_result = std::thread::Builder::new()
        .name("waylode-context-prewarm".to_owned())
        .spawn(move || {
            let outcome = crate::codeintel::open_repo_map_with_stacked(&cwd_owned)
                .map_err(|e| e.into_message())
                .and_then(|(store, stacked)| {
                    let engine = StoreQueryEngine::new(&store)
                        .with_stacked(stacked.as_ref())
                        .with_cancel(worker_cancel);
                    engine
                        .context_pack_scoped(&query_owned, &opts, None)
                        .map_err(|e| e.to_string())
                });
            let _ = tx.send(outcome);
        });

    if spawn_result.is_err() {
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        return fallback_outcome(markdown, token_budget, elapsed_ms, "worker_spawn_failed");
    }

    let report = match rx.recv_timeout(deadline) {
        Ok(Ok(report)) => report,
        Ok(Err(_)) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            return fallback_outcome(markdown, token_budget, elapsed_ms, "store_unready");
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            cancel.cancel();
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            return fallback_outcome(markdown, token_budget, elapsed_ms, "deadline_exceeded");
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            return fallback_outcome(markdown, token_budget, elapsed_ms, "worker_disconnected");
        }
    };

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    if report.index_state != IndexState::Ready {
        return fallback_outcome(markdown, token_budget, elapsed_ms, "index_unbuilt");
    }

    let Some(section) = render_context_pack_section(&report, section_cap) else {
        return fallback_outcome(markdown, token_budget, elapsed_ms, "empty_pack");
    };

    let combined = format!("{markdown}{separator}{section}");
    if combined.len() > max_brief_total_bytes {
        return fallback_outcome(
            markdown,
            token_budget,
            elapsed_ms,
            "max_brief_total_bytes_exceeded",
        );
    }

    let telemetry = PrewarmTelemetry {
        status: PrewarmStatus::Injected,
        fallback_reason: None,
        latency_ms: elapsed_ms,
        tokens_packed: report.tokens_used,
        token_budget: report.token_budget,
        focal_count: report.focal.len(),
        neighbor_count: report.neighbors.len(),
        csr_used: report.omissions.csr_used,
        omissions: report.omissions,
        suppress_devmap_mcp: true,
    };
    record_telemetry(&telemetry);

    PrewarmOutcome {
        markdown: combined,
        suppress_devmap_mcp: true,
        telemetry,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devmap_query::{FocalSymbol, NeighborSkeleton, ResolutionAvailability, SourceFreshness};

    fn sample_report(body: &str) -> ContextPackReport {
        ContextPackReport {
            index_state: IndexState::Ready,
            recovery_action: None,
            query: "validate bearer credentials".to_owned(),
            token_budget: 3_200,
            tokens_used: 420,
            max_hops: 2,
            max_nodes: 64,
            min_confidence: 1.0,
            seed_count: 2,
            focal: vec![FocalSymbol {
                qualified_name: "auth::verify_secret_token".to_owned(),
                name: "verify_secret_token".to_owned(),
                kind: "function".to_owned(),
                file_path: "src/auth.rs".to_owned(),
                line: 2,
                end_line: 8,
                score: 0.041,
                seed_sources: vec!["body_bm25".to_owned()],
                signature: Some("pub fn verify_secret_token(raw: &str) -> bool".to_owned()),
                body: body.to_owned(),
                body_truncated: false,
                tokens: 120,
            }],
            neighbors: vec![NeighborSkeleton {
                qualified_name: "sig::check_signature".to_owned(),
                name: "check_signature".to_owned(),
                kind: "function".to_owned(),
                file_path: "src/sig.rs".to_owned(),
                line: 1,
                end_line: 4,
                hop: 1,
                relation: "callee".to_owned(),
                signature: Some("pub fn check_signature(raw: &str) -> bool".to_owned()),
                docstring: Some("Cryptographic signature check.".to_owned()),
                tokens: 45,
            }],
            omissions: ContextPackOmissions {
                budget_exhausted: false,
                focal_omitted: 0,
                neighbors_truncated_by_node_cap: 0,
                neighbors_truncated_by_budget: 0,
                neighbors_omitted_by_hop_cap: 2,
                low_confidence_edges_dropped: 1,
                missing_source_files: 0,
                csr_used: true,
            },
            source_freshness: SourceFreshness::verified(true, 1),
            resolution: ResolutionAvailability::Available,
        }
    }

    #[test]
    fn disabled_runtime_flag_is_zero_overhead_and_byte_identical() {
        let prev = std::env::var_os(RESEARCH_CONTEXT_PREWARM_ENV);
        // SAFETY: serialized via --test-threads=1 in unit test runs.
        std::env::remove_var(RESEARCH_CONTEXT_PREWARM_ENV);
        let brief = "# Task\nFix something in this repo.\n";
        let out = prewarm_brief("/nonexistent/repo", brief, 2 * 1024 * 1024);
        if let Some(val) = prev {
            std::env::set_var(RESEARCH_CONTEXT_PREWARM_ENV, val);
        }
        assert_eq!(out.markdown, brief);
        assert!(!out.suppress_devmap_mcp);
        assert_eq!(out.telemetry.status, PrewarmStatus::Disabled);
        assert_eq!(out.telemetry.latency_ms, 0);
        assert_eq!(out.telemetry.tokens_packed, 0);
    }

    #[test]
    fn render_is_deterministic_redacts_secrets_and_enforces_token_cap() {
        let secret = format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
        let report = sample_report(&format!(
            "pub fn verify_secret_token(raw: &str) -> bool {{\n    let _s = \"{secret}\";\n    true\n}}"
        ));
        let r1 = render_context_pack_section(&report, MAX_PREWARM_BYTES).unwrap();
        let r2 = render_context_pack_section(&report, MAX_PREWARM_BYTES).unwrap();
        assert_eq!(r1, r2, "rendered context pack must be byte-identical");
        assert!(r1.starts_with(CONTEXT_PACK_HEADING));
        assert!(r1.contains("csr_used=true"));
        assert!(r1.contains("neighbors_omitted_by_hop_cap=2"));
        assert!(r1.contains("low_confidence_edges_dropped=1"));
        assert!(r1.contains("auth::verify_secret_token"));
        assert!(r1.contains("sig::check_signature"));
        assert!(!r1.contains(&secret), "secrets must be redacted");
        assert!(r1.len() <= MAX_PREWARM_BYTES);
    }

    #[test]
    fn extract_query_skips_previous_attempts_and_guidance_sections() {
        let brief = "# Fix auth token check\n\nReject expired bearer tokens.\n\n## Guidance\nUse DevMap first.\n\n## Previous attempts\n- failed once\n";
        let q = extract_query_from_brief(brief);
        assert!(q.contains("Fix auth token check"));
        assert!(q.contains("Reject expired bearer tokens"));
        assert!(!q.contains("Use DevMap first"));
        assert!(!q.contains("failed once"));
    }

    #[test]
    fn missing_store_falls_back_cleanly_without_suppressing_mcp() {
        let dir = tempfile::tempdir().unwrap();
        let brief = "# Task\nFix something in this repo.\n";
        let out = prewarm_brief_with_deadline(
            dir.path().to_str().unwrap(),
            brief,
            2 * 1024 * 1024,
            DEFAULT_PREWARM_TOKENS,
            PREWARM_DEADLINE,
        );
        assert_eq!(out.markdown, brief);
        assert!(!out.suppress_devmap_mcp);
        assert_eq!(out.telemetry.status, PrewarmStatus::Fallback);
        assert_eq!(
            out.telemetry.fallback_reason.as_deref(),
            Some("store_unready")
        );
    }
}
