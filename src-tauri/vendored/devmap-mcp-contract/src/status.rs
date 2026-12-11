//! Canonical `devmap_status` response payload, degraded-reason helpers, and
//! output schema shared by `devmap-serve` and Waylode MCP.

use devmap_query::bounded_reason;
use devmap_store::{Store, StoreStatus, UNAVAILABLE_HEAD};
use serde_json::{json, Value};

/// The 15 canonical keys emitted by `devmap_status`.
pub const STATUS_KEYS: &[&str] = &[
    "generation_id",
    "pending_count",
    "node_count",
    "edge_count",
    "is_fresh",
    "source_freshness",
    "analyzer_freshness",
    "degraded_reason",
    "head_sha",
    "delta",
    "quarantined_count",
    "coverage_gaps",
    "edge_resolution_source",
    "edge_confidence_mismatches",
    "resolution_rate",
];

/// Canonical JSON Schema for the `devmap_status` output payload.
pub fn status_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "generation_id": {"type": ["integer", "null"],
                "description": "Null when no generation has ever been built."},
            "pending_count": {"type": "integer"},
            "node_count": {"type": "integer",
                "description": "Zero means the index is not built. That is a different fact \
    from 'the symbol does not exist', and every other tool's empty answer should be read through it."},
            "edge_count": {"type": "integer"},
            "is_fresh": {"type": "boolean"},
            "source_freshness": {"type": ["boolean", "null"],
                "description": "Whether the working tree matches the indexed generation; null when unverified."},
            "analyzer_freshness": {"type": ["boolean", "null"],
                "description": "Whether stored payloads match the current analyzer; null when unverified."},
            "degraded_reason": {"type": ["string", "null"],
                "description": "Why the index is not trustworthy, or null when it is."},
            "head_sha": {"type": ["string", "null"],
                "description": "Commit SHA the generation was built from, 'unavailable' when git could not say, or null with no generation."},
            "delta": {"type": ["object", "null"],
                "description": "Working-tree delta since the generation was built, or null when clean or unverified."},
            "quarantined_count": {"type": "integer",
                "description": "Files the indexer could not take. Their symbols are absent \
    from every answer without being reported as missing."},
            "coverage_gaps": {"type": "object",
                "description": "The paths behind `degraded_reason`'s three numbers — \
    `discovery_refused`, `parse_failed` and `pattern_recovered` — plus `call_blind`, \
    `import_blind` and `not_parsed`, which are not failures and do not degrade the index; \
    `over_limit` (source files skipped for exceeding the size limit, with `bytes` and \
    `limit`) and `partial_parse` (files whose tree holds ERROR/MISSING nodes, with the byte \
    ranges lost), which degrade it only where the file could hold calls: \
    each a capped listing with its own `total`, `shown` and `truncated`. A file named here \
    is absent from the graph or contributes no call edges, so an empty answer about it \
    means 'not examined'."},
            "edge_resolution_source": {"type": ["string", "null"],
                "description": "Whether stored edges carry recorded resolver evidence or a reconstruction; null with no generation or no edges."},
            "edge_confidence_mismatches": {"type": ["integer", "null"],
                "description": "Count of stored edges whose confidence disagrees with recorded evidence; null with no generation."},
            "resolution_rate": {"type": ["object", "null"],
                "description": "The same per-language attribution rate `devmap build` \
    prints, persisted on the generation. Includes `by_language`. Null when no generation \
    exists or the summary predates the field — unexplained is not zero."},
            "candidate_roots": {"type": "array",
                "description": "MCP roots that currently hold a DevMap store. Present so a \
    shared process can name every repository it could have answered from."},
            "ambiguous": {"type": "boolean",
                "description": "True when more than one repository has a store and this call \
    did not name repo_path. False when repo_path was provided — that path is authoritative."}
        },
        "required": ["generation_id", "pending_count", "node_count", "edge_count",
            "is_fresh", "degraded_reason", "quarantined_count", "coverage_gaps"],
        "additionalProperties": true
    })
}

/// Whether the store's index is fresh.
pub fn index_is_fresh(status: &StoreStatus) -> bool {
    status.is_fresh()
}

/// Freshness degraded reason reported directly by `StoreStatus`.
pub fn freshness_degraded_reason(status: &StoreStatus) -> Option<String> {
    status.freshness_reason()
}

/// Empty coverage-gaps listing used when no store can be opened.
pub fn empty_coverage_gaps_json() -> Value {
    let empty = || {
        json!({
            "total": 0,
            "shown": 0,
            "truncated": false,
            "paths": [],
        })
    };
    json!({
        "discovery_refused": empty(),
        "parse_failed": empty(),
        "pattern_recovered": empty(),
        "call_blind": empty(),
        "import_blind": empty(),
        "not_parsed": empty(),
        "partial_parse": empty(),
        "resolution_budget": empty(),
        "over_limit": empty(),
        "excluded_by_policy": empty(),
    })
}

/// Canonical coverage-gaps JSON object derived from `StoreStatus`.
pub fn coverage_gaps_json(status: &StoreStatus) -> Value {
    let sample = |gap: &devmap_store::CoverageGapSample| {
        json!({
            "total": gap.total,
            "shown": gap.shown.len(),
            "truncated": gap.truncated(),
            "paths": gap.shown.iter().map(|row| json!({
                "path": row.path,
                "reason": row.reason,
            })).collect::<Vec<_>>(),
        })
    };
    let over_limit = {
        let gap = &status.coverage_gaps.over_limit;
        json!({
            "total": gap.total,
            "shown": gap.shown.len(),
            "truncated": gap.truncated(),
            "paths": gap.shown.iter().map(|row| {
                let sizes = devmap_extract::DiscoverySkipReason::parse_over_limit(&row.reason);
                json!({
                    "path": row.path,
                    "reason": row.reason,
                    "bytes": sizes.map(|(bytes, _)| bytes),
                    "limit": sizes.map(|(_, limit)| limit),
                })
            }).collect::<Vec<_>>(),
        })
    };
    json!({
        "discovery_refused": sample(&status.coverage_gaps.discovery_refused),
        "parse_failed": sample(&status.coverage_gaps.parse_failed),
        "pattern_recovered": sample(&status.coverage_gaps.pattern_recovered),
        "call_blind": sample(&status.coverage_gaps.call_blind),
        "import_blind": sample(&status.coverage_gaps.import_blind),
        "not_parsed": sample(&status.coverage_gaps.not_parsed),
        "partial_parse": sample(&status.coverage_gaps.partial_parse),
        "resolution_budget": sample(&status.coverage_gaps.resolution_budget),
        "over_limit": over_limit,
        "excluded_by_policy": sample(&status.coverage_gaps.excluded_by_policy),
    })
}

/// Canonical source-delta JSON object derived from `SourceTreeDelta`.
pub fn source_delta_json(delta: &devmap_store::SourceTreeDelta) -> Value {
    json!({
        "added": delta.added,
        "changed": delta.changed,
        "removed": delta.removed,
        "skipped_over_limit": delta.over_limit,
        "sample_paths": delta.sample_paths,
    })
}

fn kind_clause(kind: &str, reason: &str) -> String {
    if reason.is_empty() {
        kind.to_owned()
    } else {
        format!("{kind}: {}", bounded_reason(reason))
    }
}

/// Analysis degraded clause from the latest generation's `AnalysisStatus`.
pub fn analysis_degraded_clause(store: &Store) -> anyhow::Result<Option<String>> {
    Ok(match store.latest_analysis_status()? {
        Some(devmap_analyze::model::AnalysisStatus::Ok) | None => None,
        Some(devmap_analyze::model::AnalysisStatus::Partial { reason }) => {
            Some(kind_clause("partial", &reason))
        }
        Some(devmap_analyze::model::AnalysisStatus::Timeout { reason }) => {
            Some(kind_clause("timeout", &reason))
        }
    })
}

/// Parse-budget refusal clause for `degraded_reason`.
pub fn budget_degraded_clause(sample: Option<&devmap_store::CoverageGapSample>) -> Option<String> {
    sample.filter(|sample| sample.total > 0).map(|sample| {
        format!(
            "budget-degraded: {} file(s) refused for the parse budget after the serial \
             retry (load-dependent, not a grammar fault; rebuild when the machine is idle)",
            sample.total
        )
    })
}

fn resolver_degraded_clause(
    stamp: &Result<devmap_store::ResolverStamp, String>,
    freshness: Option<&str>,
) -> Option<String> {
    let stamp = match stamp {
        Ok(devmap_store::ResolverStamp::Current) => return None,
        Ok(stamp) => *stamp,
        Err(error) => {
            return Some(bounded_reason(&format!(
                "resolver epoch unverified: {error}"
            )));
        }
    };
    let reason = stamp.reason();
    freshness
        .is_none_or(|text| !text.contains(reason))
        .then(|| reason.to_string())
}

pub const HEAD_READ_CAP: u64 = 4096;
pub const GITFILE_READ_CAP: u64 = 8192;

fn path_from_bytes(bytes: &[u8]) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        std::path::PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn git_dir_of(root: &std::path::Path) -> Option<std::path::PathBuf> {
    root.ancestors().find_map(|dir| {
        let dot_git = dir.join(".git");
        match std::fs::symlink_metadata(&dot_git) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return Some(dot_git),
            Ok(_) => {}
        }
        let Ok(kind) = std::fs::metadata(&dot_git) else {
            return Some(dot_git);
        };
        if kind.is_dir() {
            return Some(dot_git);
        }
        let Some(pointer) = devmap_query::stat_memo::read_bounded_bytes(&dot_git, GITFILE_READ_CAP)
        else {
            return Some(dot_git);
        };
        let target = pointer
            .trim_ascii()
            .strip_prefix(b"gitdir:")
            .map(<[u8]>::trim_ascii)
            .filter(|target| !target.is_empty());
        Some(target.map_or(dot_git, |target| dir.join(path_from_bytes(target))))
    })
}

fn git_head_file_is_broken(git_dir: &std::path::Path) -> bool {
    let Some(head) =
        devmap_query::stat_memo::read_bounded_bytes(&git_dir.join("HEAD"), HEAD_READ_CAP)
    else {
        return true;
    };
    let head = head.trim_ascii();
    let names_a_branch = head
        .strip_prefix(b"ref:")
        .is_some_and(|name| !name.trim_ascii().is_empty());
    let names_an_object = matches!(head.len(), 40 | 64) && head.iter().all(u8::is_ascii_hexdigit);
    !(names_a_branch || names_an_object)
}

/// Degraded clause when `head_sha` is `UNAVAILABLE_HEAD` inside a git working
/// tree whose `HEAD` file is missing or malformed.
pub fn head_degraded_clause(status: &StoreStatus) -> Option<String> {
    if status.head_sha.as_deref() != Some(UNAVAILABLE_HEAD) {
        return None;
    }
    let root = status.repo_root.as_deref()?;
    let broken = git_dir_of(std::path::Path::new(root))
        .is_some_and(|git_dir| git_head_file_is_broken(&git_dir));
    broken.then(|| {
        format!(
            "git HEAD is unreadable here, so this generation was stamped (head_sha \
             \"{UNAVAILABLE_HEAD}\") and the commit it was built from is unknown; the graph is \
             intact; once HEAD is repaired, run `devmap build` to restamp it"
        )
    })
}

/// Every store-level reason the index is degraded, joined in canonical order.
pub fn store_degraded_reason(
    store: &Store,
    status: &StoreStatus,
    budget_refused: Option<&devmap_store::CoverageGapSample>,
) -> anyhow::Result<Option<String>> {
    let freshness = freshness_degraded_reason(status);
    let resolver = resolver_degraded_clause(&status.resolver_stamp, freshness.as_deref());
    Ok(devmap_analyze::combine_reasons(
        devmap_analyze::combine_reasons(
            devmap_analyze::combine_reasons(
                devmap_analyze::combine_reasons(
                    freshness.map(|reason| bounded_reason(&reason)),
                    analysis_degraded_clause(store)?,
                ),
                budget_degraded_clause(budget_refused),
            ),
            resolver,
        ),
        head_degraded_clause(status),
    ))
}

/// Builds the canonical 15-field `devmap_status` payload from `Store` and
/// `StoreStatus`, allowing the caller to supply transport- or worktree-specific
/// `is_fresh`, `source_freshness`, and `degraded_reason` values.
pub fn build_status_payload(
    store: &Store,
    status: &StoreStatus,
    is_fresh: bool,
    source_freshness: Option<bool>,
    degraded_reason: Option<String>,
) -> anyhow::Result<Value> {
    Ok(json!({
        "generation_id": status.latest_generation,
        "pending_count": status.pending_count,
        "node_count": status.node_count,
        "edge_count": status.edge_count,
        "is_fresh": is_fresh,
        "source_freshness": source_freshness,
        "analyzer_freshness": status.analyzer_freshness,
        "degraded_reason": degraded_reason,
        "head_sha": status.head_sha,
        "delta": status.source_delta.as_ref().map(source_delta_json),
        "quarantined_count": status.quarantined_count,
        "coverage_gaps": coverage_gaps_json(status),
        "edge_resolution_source": store
            .latest_edge_resolution_source()?
            .map(|source| source.label()),
        "edge_confidence_mismatches": store.edge_confidence_mismatches()?,
        "resolution_rate": store.latest_resolution_rate()?,
    }))
}

/// Builds a canonical 15-field `devmap_status` payload when the store cannot
/// be opened or no repository could be resolved.
pub fn unavailable_status_payload(reason: impl Into<String>) -> Value {
    json!({
        "generation_id": Value::Null,
        "pending_count": 0,
        "node_count": 0,
        "edge_count": 0,
        "is_fresh": false,
        "source_freshness": Value::Null,
        "analyzer_freshness": Value::Null,
        "degraded_reason": reason.into(),
        "head_sha": Value::Null,
        "delta": Value::Null,
        "quarantined_count": 0,
        "coverage_gaps": empty_coverage_gaps_json(),
        "edge_resolution_source": Value::Null,
        "edge_confidence_mismatches": Value::Null,
        "resolution_rate": Value::Null,
    })
}
