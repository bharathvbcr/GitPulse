//! Core breaking-change evaluation engine for git commit ranges and in-memory buffers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use devmap_store::Store;

use crate::callers::{resolve_callers_transitive, DiffUpdateContext};
use crate::extract::{active_extractor_mode, extract_file_decls};
use crate::git::{
    changed_file_set, diff_changed_files, diff_changed_lines, normalize_path, resolve_commit_oid,
    show_file_at_rev, FileStatus,
};
use crate::model::{
    BreakingCheckOptions, BreakingCheckReport, BreakingFinding, BreakingFindingKind,
    BreakingSeverity, BreakingVerdict, CacheStats, CachedSymbolDecl, DegradedReason,
    FileBreakingDelta, RouteContractFinding, SymbolDelta, SymbolDeltaKind, SCHEMA_VERSION,
};
use crate::routes::evaluate_route_contracts;

/// Evaluate breaking changes across an arbitrary git commit range `base_rev..head_rev`.
///
/// Reuses generation-keyed SQLite caches in `devmap-store`:
/// - Range verdict cache keyed by `(base_sha, head_sha, generation_id, extractor_mode)`
/// - Per-file declaration hash cache keyed by `(file_path, content_sha256, extractor_mode)`
pub fn check_range(
    repo_root: &Path,
    store: &Store,
    base_rev: &str,
    head_rev: &str,
    opts: &BreakingCheckOptions,
) -> BreakingCheckReport {
    let mode = active_extractor_mode();

    // 1. Fail closed on store schema drift.
    if let Err(reason) = verify_store_schema(store, opts.expected_schema_version) {
        return BreakingCheckReport::degraded(base_rev, head_rev, None, reason, mode);
    }

    // 2. Canonicalize base & head commit OIDs so cache keys are stable.
    let base_sha = match resolve_commit_oid(repo_root, base_rev) {
        Ok(oid) => oid,
        Err(err) => {
            return BreakingCheckReport::degraded(
                base_rev,
                head_rev,
                None,
                DegradedReason {
                    code: "git_rev_invalid".to_string(),
                    path: None,
                    message: format!("failed to resolve base revision {base_rev:?}: {err}"),
                },
                mode,
            );
        }
    };
    let head_sha = match resolve_commit_oid(repo_root, head_rev) {
        Ok(oid) => oid,
        Err(err) => {
            return BreakingCheckReport::degraded(
                &base_sha,
                head_rev,
                None,
                DegradedReason {
                    code: "git_rev_invalid".to_string(),
                    path: None,
                    message: format!("failed to resolve head revision {head_rev:?}: {err}"),
                },
                mode,
            );
        }
    };

    // 3. Read latest generation id from the store.
    let generation_id = match store.latest_generation_id() {
        Ok(id) => id,
        Err(err) => {
            return BreakingCheckReport::degraded(
                &base_sha,
                &head_sha,
                None,
                DegradedReason {
                    code: "store_read_error".to_string(),
                    path: None,
                    message: format!("failed to read store generation: {err}"),
                },
                mode,
            );
        }
    };

    // 4. Range-level cache lookup keyed by (base_sha, head_sha, generation_id, extractor_mode).
    if opts.use_cache {
        if let Some(gen_id) = generation_id {
            if let Ok(Some(cached_json)) =
                store.get_breaking_range_verdict(&base_sha, &head_sha, gen_id, mode)
            {
                if let Ok(mut cached_report) =
                    serde_json::from_str::<BreakingCheckReport>(&cached_json)
                {
                    cached_report.cache_stats.range_cache_hit = true;
                    return cached_report;
                }
            }
        }
    }

    // 5. Collect changed files and post-image diff hunks.
    let changed_files = match diff_changed_files(repo_root, &base_sha, &head_sha) {
        Ok(files) => files,
        Err(err) => {
            return BreakingCheckReport::degraded(
                &base_sha,
                &head_sha,
                generation_id,
                DegradedReason {
                    code: "git_diff_failed".to_string(),
                    path: None,
                    message: format!("failed to diff {base_sha}..{head_sha}: {err}"),
                },
                mode,
            );
        }
    };
    let changed_lines = diff_changed_lines(repo_root, &base_sha, &head_sha).unwrap_or_default();

    let mut diff_ctx = DiffUpdateContext {
        changed_files: changed_file_set(&changed_files),
        changed_lines,
        modified_symbols: BTreeSet::new(),
        post_symbol_spans: BTreeMap::new(),
    };

    let mut cache_stats = CacheStats {
        extractor_mode: mode.to_string(),
        ..CacheStats::default()
    };
    let mut degraded: Vec<DegradedReason> = Vec::new();

    // First pass: extract base & head declarations for each eligible source file
    // so `diff_ctx` knows every symbol modified in the PR before caller walks.
    struct PendingFileEval {
        path: String,
        status: String,
        cache_hit: bool,
        symbols: Vec<SymbolDelta>,
        degraded_reason: Option<String>,
    }

    let mut pending: Vec<PendingFileEval> = Vec::with_capacity(changed_files.len());

    for cf in &changed_files {
        if !devmap_extract::is_indexable_source(&cf.path) {
            cache_stats.files_skipped_unchanged += 1;
            continue;
        }
        cache_stats.files_evaluated += 1;

        let base_path = cf.old_path.as_deref().unwrap_or(&cf.path);
        let base_src = match cf.status {
            FileStatus::Added => Ok(None),
            _ => show_file_at_rev(repo_root, &base_sha, base_path),
        };
        let head_src = match cf.status {
            FileStatus::Deleted => Ok(None),
            _ => show_file_at_rev(repo_root, &head_sha, &cf.path),
        };

        let (base_src, head_src) = match (base_src, head_src) {
            (Ok(b), Ok(h)) => (b, h),
            (Err(e), _) | (_, Err(e)) => {
                let msg = format!("unable to read file blob: {e}");
                degraded.push(DegradedReason {
                    code: "file_blob_unreadable".to_string(),
                    path: Some(cf.path.clone()),
                    message: msg.clone(),
                });
                pending.push(PendingFileEval {
                    path: cf.path.clone(),
                    status: cf.status.as_str().to_string(),
                    cache_hit: false,
                    symbols: Vec::new(),
                    degraded_reason: Some(msg),
                });
                continue;
            }
        };

        let mut file_all_cached = true;
        let base_decls = match base_src.as_deref() {
            Some(src) => {
                let (decls, hit) = extract_file_decls(store, base_path, src, opts.use_cache);
                if hit {
                    cache_stats.file_cache_hits += 1;
                } else {
                    cache_stats.file_cache_misses += 1;
                    file_all_cached = false;
                }
                decls
            }
            None => Vec::new(),
        };
        let head_decls = match head_src.as_deref() {
            Some(src) => {
                let (decls, hit) = extract_file_decls(store, &cf.path, src, opts.use_cache);
                if hit {
                    cache_stats.file_cache_hits += 1;
                } else {
                    cache_stats.file_cache_misses += 1;
                    file_all_cached = false;
                }
                decls
            }
            None => Vec::new(),
        };

        for sym in &head_decls {
            diff_ctx
                .post_symbol_spans
                .insert(sym.qualified_name.clone(), (sym.start_line, sym.end_line));
        }

        let symbols = diff_declarations(&base_decls, &head_decls);
        for delta in &symbols {
            diff_ctx
                .modified_symbols
                .insert(delta.qualified_name.clone());
        }

        pending.push(PendingFileEval {
            path: cf.path.clone(),
            status: cf.status.as_str().to_string(),
            cache_hit: file_all_cached,
            symbols,
            degraded_reason: None,
        });
    }

    // Second pass: resolve direct and transitive callers for each file's at-risk symbols.
    let mut file_deltas: Vec<FileBreakingDelta> = Vec::with_capacity(pending.len());
    for item in pending {
        let at_risk: Vec<String> = item
            .symbols
            .iter()
            .filter(|s| s.change.can_break_callers())
            .map(|s| s.qualified_name.clone())
            .collect();

        let (callers, ambiguous_callers) = match resolve_callers_transitive(
            store,
            &at_risk,
            &item.path,
            opts.min_confidence,
            opts.max_transitive_depth,
            &diff_ctx,
        ) {
            Ok(res) => (res.callers, res.ambiguous_callers),
            Err(err) => {
                degraded.push(DegradedReason {
                    code: "caller_resolution_failed".to_string(),
                    path: Some(item.path.clone()),
                    message: format!("failed to resolve callers: {err}"),
                });
                (Vec::new(), 0)
            }
        };

        file_deltas.push(FileBreakingDelta {
            file_path: item.path,
            status: item.status,
            cache_hit: item.cache_hit,
            symbols: item.symbols,
            callers,
            ambiguous_callers,
            degraded_reason: item.degraded_reason,
        });
    }

    // Third pass: unified route contract & API impact checks.
    let route_contracts = if opts.include_routes && generation_id.is_some() {
        match evaluate_route_contracts(repo_root, store, &diff_ctx.changed_files) {
            Ok(rc) => rc,
            Err(err) => {
                degraded.push(DegradedReason {
                    code: "route_contract_check_failed".to_string(),
                    path: None,
                    message: format!("route contract check failed: {err}"),
                });
                Vec::new()
            }
        }
    } else {
        Vec::new()
    };

    let report = assemble_report(
        base_sha.clone(),
        head_sha.clone(),
        generation_id,
        file_deltas,
        route_contracts,
        degraded,
        cache_stats,
    );

    // Populate range verdict cache if clean/blocking and generation exists.
    if opts.use_cache && report.verdict != BreakingVerdict::Degraded {
        if let Some(gen_id) = generation_id {
            if let Ok(serialized) = serde_json::to_string(&report) {
                let _ = store.put_breaking_range_verdict(
                    &base_sha,
                    &head_sha,
                    gen_id,
                    mode,
                    &serialized,
                );
            }
        }
    }

    report
}

/// Evaluate breaking changes for an arbitrary list of in-memory `(path, candidate_content)`
/// buffers against the repository's on-disk files (with no 16-file cap).
///
/// Used by Waylode's in-process preview path (`codeintel::breaking`) to replace
/// `devmap/cli.rs` subprocess `preview_many` loops.
pub fn check_buffers(
    repo_root: &Path,
    store: &Store,
    buffers: &[(String, String)],
    opts: &BreakingCheckOptions,
    mut cancel: impl FnMut() -> bool,
) -> (BreakingCheckReport, bool) {
    let mode = active_extractor_mode();

    if let Err(reason) = verify_store_schema(store, opts.expected_schema_version) {
        return (
            BreakingCheckReport::degraded("disk", "buffers", None, reason, mode),
            false,
        );
    }

    let generation_id = store.latest_generation_id().ok().flatten();
    let mut cache_stats = CacheStats {
        extractor_mode: mode.to_string(),
        ..CacheStats::default()
    };
    let mut degraded = Vec::new();
    let mut diff_ctx = DiffUpdateContext::default();

    struct PendingBuf {
        path: String,
        cache_hit: bool,
        symbols: Vec<SymbolDelta>,
        degraded_reason: Option<String>,
    }

    let mut pending = Vec::with_capacity(buffers.len());
    let mut cancelled = false;

    for (raw_path, candidate_content) in buffers {
        if cancel() {
            cancelled = true;
            break;
        }
        let path = normalize_path(raw_path);
        if !devmap_extract::is_indexable_source(&path) {
            cache_stats.files_skipped_unchanged += 1;
            continue;
        }
        cache_stats.files_evaluated += 1;
        diff_ctx.changed_files.insert(path.clone());

        let base_content = match devmap_extract::safe_fs::read_repo_source(
            Some(repo_root),
            &path,
            devmap_extract::MAX_SOURCE_BYTES,
        ) {
            Ok(src) => Some(src),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                let msg = format!("unable to read on-disk file: {err}");
                degraded.push(DegradedReason {
                    code: "file_unreadable".to_string(),
                    path: Some(path.clone()),
                    message: msg.clone(),
                });
                pending.push(PendingBuf {
                    path,
                    cache_hit: false,
                    symbols: Vec::new(),
                    degraded_reason: Some(msg),
                });
                continue;
            }
        };

        let mut all_cached = true;
        let base_decls = match base_content.as_deref() {
            Some(src) => {
                let (decls, hit) = extract_file_decls(store, &path, src, opts.use_cache);
                if hit {
                    cache_stats.file_cache_hits += 1;
                } else {
                    cache_stats.file_cache_misses += 1;
                    all_cached = false;
                }
                decls
            }
            None => Vec::new(),
        };
        let (head_decls, head_hit) =
            extract_file_decls(store, &path, candidate_content, opts.use_cache);
        if head_hit {
            cache_stats.file_cache_hits += 1;
        } else {
            cache_stats.file_cache_misses += 1;
            all_cached = false;
        }

        for sym in &head_decls {
            diff_ctx
                .post_symbol_spans
                .insert(sym.qualified_name.clone(), (sym.start_line, sym.end_line));
        }
        let symbols = diff_declarations(&base_decls, &head_decls);
        for delta in &symbols {
            diff_ctx
                .modified_symbols
                .insert(delta.qualified_name.clone());
        }

        pending.push(PendingBuf {
            path,
            cache_hit: all_cached,
            symbols,
            degraded_reason: None,
        });
    }

    let mut file_deltas = Vec::with_capacity(pending.len());
    for item in pending {
        let at_risk: Vec<String> = item
            .symbols
            .iter()
            .filter(|s| s.change.can_break_callers())
            .map(|s| s.qualified_name.clone())
            .collect();

        let (callers, ambiguous_callers) = match resolve_callers_transitive(
            store,
            &at_risk,
            &item.path,
            opts.min_confidence,
            opts.max_transitive_depth,
            &diff_ctx,
        ) {
            Ok(res) => (res.callers, res.ambiguous_callers),
            Err(err) => {
                degraded.push(DegradedReason {
                    code: "caller_resolution_failed".to_string(),
                    path: Some(item.path.clone()),
                    message: format!("failed to resolve callers: {err}"),
                });
                (Vec::new(), 0)
            }
        };

        file_deltas.push(FileBreakingDelta {
            file_path: item.path,
            status: "buffer".to_string(),
            cache_hit: item.cache_hit,
            symbols: item.symbols,
            callers,
            ambiguous_callers,
            degraded_reason: item.degraded_reason,
        });
    }

    let report = assemble_report(
        "disk".to_string(),
        "buffers".to_string(),
        generation_id,
        file_deltas,
        Vec::new(),
        degraded,
        cache_stats,
    );
    (report, cancelled)
}

fn verify_store_schema(store: &Store, expected: i32) -> Result<(), DegradedReason> {
    match store.schema_user_version() {
        Ok(actual) if actual == expected => Ok(()),
        Ok(actual) => Err(DegradedReason {
            code: "store_schema_mismatch".to_string(),
            path: None,
            message: format!(
                "devmap store schema version {actual} does not match expected schema {expected}"
            ),
        }),
        Err(err) => Err(DegradedReason {
            code: "store_schema_unreadable".to_string(),
            path: None,
            message: format!("failed to read store schema version: {err}"),
        }),
    }
}

/// Compare base and head declaration snapshots for one file.
pub fn diff_declarations(base: &[CachedSymbolDecl], head: &[CachedSymbolDecl]) -> Vec<SymbolDelta> {
    let old_by_name: BTreeMap<&str, &CachedSymbolDecl> = base
        .iter()
        .map(|s| (s.qualified_name.as_str(), s))
        .collect();
    let new_by_name: BTreeMap<&str, &CachedSymbolDecl> = head
        .iter()
        .map(|s| (s.qualified_name.as_str(), s))
        .collect();

    let mut deltas = Vec::new();
    for (qualified, now) in &new_by_name {
        match old_by_name.get(qualified) {
            None => deltas.push(SymbolDelta {
                symbol_name: now.name.clone(),
                qualified_name: now.qualified_name.clone(),
                kind: now.kind.clone(),
                change: SymbolDeltaKind::Added,
                was_signature: None,
                now_signature: now.signature.clone(),
                line: now.start_line,
            }),
            Some(was) => {
                let decl_moved = match (was.declaration_hash, now.declaration_hash) {
                    (Some(a), Some(b)) => Some(a != b),
                    _ => None,
                };
                let change = match decl_moved {
                    Some(true) => SymbolDeltaKind::SignatureChanged,
                    Some(false) => match (was.body_hash, now.body_hash) {
                        (Some(a), Some(b)) if a != b => SymbolDeltaKind::BodyChanged,
                        _ => continue,
                    },
                    None => match (was.body_hash, now.body_hash) {
                        (Some(a), Some(b)) if a != b => SymbolDeltaKind::DeclarationChanged,
                        _ => continue,
                    },
                };
                deltas.push(SymbolDelta {
                    symbol_name: now.name.clone(),
                    qualified_name: now.qualified_name.clone(),
                    kind: now.kind.clone(),
                    change,
                    was_signature: was.signature.clone(),
                    now_signature: now.signature.clone(),
                    line: now.start_line,
                });
            }
        }
    }
    for (qualified, was) in &old_by_name {
        if new_by_name.contains_key(qualified) {
            continue;
        }
        deltas.push(SymbolDelta {
            symbol_name: was.name.clone(),
            qualified_name: was.qualified_name.clone(),
            kind: was.kind.clone(),
            change: SymbolDeltaKind::Removed,
            was_signature: was.signature.clone(),
            now_signature: None,
            line: was.start_line,
        });
    }

    deltas.sort_by(|a, b| (a.change, &a.qualified_name).cmp(&(b.change, &b.qualified_name)));
    deltas
}

fn assemble_report(
    base_sha: String,
    head_sha: String,
    generation_id: Option<u32>,
    mut files: Vec<FileBreakingDelta>,
    route_contracts: Vec<RouteContractFinding>,
    mut degraded: Vec<DegradedReason>,
    cache_stats: CacheStats,
) -> BreakingCheckReport {
    files.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    degraded.sort();
    degraded.dedup();

    let mut findings: Vec<BreakingFinding> = Vec::new();
    let mut broken_callers_count = 0usize;
    let mut transitive_broken_callers_count = 0usize;
    let mut updated_callers_count = 0usize;

    for file in &files {
        for sym in &file.symbols {
            if !sym.change.can_break_callers() {
                continue;
            }
            let matching_callers: Vec<_> = file
                .callers
                .iter()
                .filter(|c| c.target_symbol == sym.qualified_name)
                .collect();

            let direct_broken = matching_callers
                .iter()
                .filter(|c| c.depth == 1 && !c.updated_in_diff)
                .count();
            let transitive_broken = matching_callers
                .iter()
                .filter(|c| c.depth > 1 && !c.updated_in_diff)
                .count();
            let updated = matching_callers
                .iter()
                .filter(|c| c.updated_in_diff)
                .count();

            broken_callers_count += direct_broken;
            transitive_broken_callers_count += transitive_broken;
            updated_callers_count += updated;

            let total_broken = direct_broken + transitive_broken;
            // Only block when there is at least one un-updated broken caller!
            // If all callers were updated inside the same PR diff (or there are
            // zero callers), emit an advisory finding instead of a false-positive block.
            let blocking = total_broken > 0;
            let severity = if blocking {
                BreakingSeverity::Blocking
            } else {
                BreakingSeverity::Advisory
            };
            let kind = match sym.change {
                SymbolDeltaKind::Removed => BreakingFindingKind::SymbolRemoved,
                SymbolDeltaKind::SignatureChanged => BreakingFindingKind::SignatureChanged,
                SymbolDeltaKind::DeclarationChanged => BreakingFindingKind::DeclarationChanged,
                _ => continue,
            };

            if total_broken > 0 || updated > 0 {
                findings.push(BreakingFinding {
                    id: format!("{}:{}:{}", kind.as_str(), file.file_path, sym.qualified_name),
                    kind,
                    severity,
                    blocking,
                    file_path: file.file_path.clone(),
                    line: sym.line,
                    symbol_name: sym.qualified_name.clone(),
                    direct_broken_callers: direct_broken,
                    transitive_broken_callers: transitive_broken,
                    updated_callers: updated,
                    summary: format!(
                        "{} has {} direct and {} transitive un-updated broken caller(s) ({} updated in diff)",
                        sym.symbol_name, direct_broken, transitive_broken, updated
                    ),
                });
            }
        }
    }

    let mut route_mismatches_count = 0usize;
    let mut api_impact_high_risk_count = 0usize;

    for rc in &route_contracts {
        if !rc.missing_in_handler.is_empty() && rc.blocking {
            route_mismatches_count += 1;
            findings.push(BreakingFinding {
                id: format!("breaking_route_mismatch:{}:{}", rc.verb, rc.route),
                kind: BreakingFindingKind::RouteShapeMismatch,
                severity: BreakingSeverity::Blocking,
                blocking: true,
                file_path: rc.handler_file.clone().unwrap_or_default(),
                line: 0,
                symbol_name: format!("{} {}", rc.verb, rc.route),
                direct_broken_callers: rc.consumer_count,
                transitive_broken_callers: 0,
                updated_callers: 0,
                summary: format!(
                    "route {} {} missing response field(s) read by {} consumer(s)",
                    rc.verb, rc.route, rc.consumer_count
                ),
            });
        } else if rc.risk.eq_ignore_ascii_case("high") {
            api_impact_high_risk_count += 1;
            findings.push(BreakingFinding {
                id: format!("breaking_route_impact:{}:{}", rc.verb, rc.route),
                kind: BreakingFindingKind::RouteHighRiskImpact,
                severity: BreakingSeverity::Advisory,
                blocking: false,
                file_path: rc.handler_file.clone().unwrap_or_default(),
                line: 0,
                symbol_name: format!("{} {}", rc.verb, rc.route),
                direct_broken_callers: rc.consumer_count,
                transitive_broken_callers: 0,
                updated_callers: 0,
                summary: format!(
                    "high-risk API route {} {} touched ({} consumer(s))",
                    rc.verb, rc.route, rc.consumer_count
                ),
            });
        }
    }

    findings.sort_by(|a, b| {
        (a.severity, a.kind, &a.file_path, a.line, &a.symbol_name).cmp(&(
            b.severity,
            b.kind,
            &b.file_path,
            b.line,
            &b.symbol_name,
        ))
    });

    let blocking_count = findings.iter().filter(|f| f.blocking).count();
    let advisory_count = findings.len().saturating_sub(blocking_count);

    let verdict = if !degraded.is_empty() {
        BreakingVerdict::Degraded
    } else if blocking_count > 0 {
        BreakingVerdict::Blocking
    } else {
        BreakingVerdict::Pass
    };

    BreakingCheckReport {
        schema: SCHEMA_VERSION.to_string(),
        base_sha,
        head_sha,
        generation_id,
        verdict,
        blocking_count,
        advisory_count,
        broken_callers_count,
        transitive_broken_callers_count,
        updated_callers_count,
        route_mismatches_count,
        api_impact_high_risk_count,
        findings,
        files,
        route_contracts,
        degraded,
        cache_stats,
    }
}
