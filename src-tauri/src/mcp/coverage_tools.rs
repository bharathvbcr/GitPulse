//! MCP coverage tools: read-only reports/file details, git-diff changed-line
//! coverage deltas, and policy-gated coverage command execution.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

use crate::analyzer::coverage::{CoverageReport, CoverageScanner};
use crate::engine::git_cli::{git_captured, sandbox_join, validate_repo, validate_repo_git_safe};
use crate::engine::process::{byte_tail, capture_command};
use crate::ipc_error::CommandError;

pub(super) const DEFAULT_MAX_FILES: usize = 200;
pub(super) const MAX_FILES_CAP: usize = 1000;
pub(super) const DEFAULT_MAX_LINES: usize = 500;
pub(super) const MAX_LINES_CAP: usize = 5000;
const MAX_MISSED_RANGES: usize = 200;
pub(super) const DEFAULT_RUN_TIMEOUT_SECS: u64 = 180;
pub(super) const MAX_RUN_TIMEOUT_SECS: u64 = 600;
const RUN_OUTPUT_TAIL_BYTES: usize = 4096;

#[cfg(test)]
thread_local! {
    pub(super) static TEST_FORCE_DEFER_LOAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn round_pct(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn compute_percentage(covered: usize, instrumented: usize) -> Option<f64> {
    if instrumented == 0 {
        None
    } else {
        Some(round_pct((covered as f64 / instrumented as f64) * 100.0))
    }
}

/// Collapses sorted 1-indexed line numbers into inclusive `[start, end]` ranges.
pub(crate) fn collapse_line_ranges(sorted_lines: &[usize], cap: usize) -> (Vec<[usize; 2]>, bool) {
    let mut ranges: Vec<[usize; 2]> = Vec::new();
    let mut truncated = false;
    for &line in sorted_lines {
        if let Some(last) = ranges.last_mut() {
            if line == last[1] {
                continue;
            }
            if line == last[1].saturating_add(1) {
                last[1] = line;
                continue;
            }
        }
        if ranges.len() >= cap {
            truncated = true;
            break;
        }
        ranges.push([line, line]);
    }
    (ranges, truncated)
}

fn artifact_diagnostics(report: &CoverageReport) -> (usize, usize, usize, usize, bool) {
    let artifacts_parsed = report.artifacts.iter().filter(|a| !a.skipped).count();
    let stale_files_total: usize = report.artifacts.iter().map(|a| a.stale_files).sum();
    let unresolved_files_total: usize = report.artifacts.iter().map(|a| a.unresolved_files).sum();
    let lines_past_eof_total: usize = report.artifacts.iter().map(|a| a.lines_past_eof).sum();
    let has_stale_artifacts = stale_files_total > 0;
    (
        artifacts_parsed,
        stale_files_total,
        unresolved_files_total,
        lines_past_eof_total,
        has_stale_artifacts,
    )
}

/// Shared coverage report payload used by `waylode_coverage_report` and the
/// `waylode://coverage{+repo_path}` resource facet.
pub(super) fn coverage_report_document(
    repo_path: &str,
    family_filter: Option<&str>,
    language_filter: Option<&str>,
    max_files: Option<usize>,
    include_covered: Option<bool>,
) -> Result<Value, String> {
    let report = CoverageScanner::scan(repo_path).map_err(CommandError::into_message)?;
    let (
        artifacts_parsed,
        stale_files_total,
        unresolved_files_total,
        lines_past_eof_total,
        has_stale_artifacts,
    ) = artifact_diagnostics(&report);

    let family_lower = family_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let language_lower = language_filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let include_covered = include_covered.unwrap_or(true);
    let cap = max_files
        .unwrap_or(DEFAULT_MAX_FILES)
        .clamp(1, MAX_FILES_CAP);

    let families: Vec<_> = report
        .families
        .iter()
        .filter(|f| {
            family_lower
                .as_deref()
                .is_none_or(|want| f.family.eq_ignore_ascii_case(want))
        })
        .cloned()
        .collect();

    let allowed_langs_from_family: Option<BTreeSet<String>> = family_lower.as_ref().map(|_| {
        families
            .iter()
            .flat_map(|f| f.languages.iter().map(|l| l.to_ascii_lowercase()))
            .collect()
    });

    let artifacts: Vec<_> = report
        .artifacts
        .iter()
        .filter(|a| {
            family_lower
                .as_deref()
                .is_none_or(|want| a.family.eq_ignore_ascii_case(want))
        })
        .cloned()
        .collect();

    let languages: Vec<_> = report
        .languages
        .iter()
        .filter(|l| {
            let lang_ok = language_lower
                .as_deref()
                .is_none_or(|want| l.language.eq_ignore_ascii_case(want));
            let fam_ok = allowed_langs_from_family
                .as_ref()
                .is_none_or(|set| set.contains(&l.language.to_ascii_lowercase()));
            lang_ok && fam_ok
        })
        .cloned()
        .collect();

    let mut files: Vec<_> = report
        .files
        .iter()
        .filter(|f| {
            let lang_ok = language_lower
                .as_deref()
                .is_none_or(|want| f.language.eq_ignore_ascii_case(want));
            let fam_ok = allowed_langs_from_family
                .as_ref()
                .is_none_or(|set| set.contains(&f.language.to_ascii_lowercase()));
            let covered_ok = include_covered || f.lines_hit < f.lines_found;
            lang_ok && fam_ok && covered_ok
        })
        .cloned()
        .collect();

    // Surface the largest uncovered gaps first.
    files.sort_by(|a, b| {
        let a_missed = a.lines_found.saturating_sub(a.lines_hit);
        let b_missed = b.lines_found.saturating_sub(b.lines_hit);
        b_missed
            .cmp(&a_missed)
            .then_with(|| a.percentage.total_cmp(&b.percentage))
            .then_with(|| a.path.cmp(&b.path))
    });

    let files_total = files.len();
    let files_truncated = files_total > cap;
    files.truncate(cap);
    let files_returned = files.len();

    let baseline = crate::ledger::coverage::latest_snapshot_readonly(repo_path)
        .ok()
        .flatten();
    let delta_from_baseline = baseline.as_ref().map(|b| {
        if report.overall.lines_found == 0 {
            0.0
        } else {
            round_pct(report.overall.percentage - b.overall_percentage)
        }
    });

    Ok(json!({
        "ok": !report.truncated,
        "repo_path": repo_path,
        "overall": report.overall,
        "families": families,
        "languages": languages,
        "artifacts": artifacts,
        "artifacts_parsed": artifacts_parsed,
        "files": files,
        "files_total": files_total,
        "files_returned": files_returned,
        "files_truncated": files_truncated,
        "truncated": report.truncated,
        "limit_notices": report.limit_notices,
        "has_stale_artifacts": has_stale_artifacts,
        "stale_files_total": stale_files_total,
        "unresolved_files_total": unresolved_files_total,
        "lines_past_eof_total": lines_past_eof_total,
        "baseline": baseline,
        "delta_from_baseline": delta_from_baseline,
    }))
}

/// Per-file line coverage detail for `waylode_coverage_file`.
pub(super) fn coverage_file_document(
    repo_path: &str,
    file_path: &str,
    uncovered_only: Option<bool>,
    max_lines: Option<usize>,
) -> Result<Value, String> {
    let detail =
        CoverageScanner::file_coverage(repo_path, file_path).map_err(CommandError::into_message)?;
    let uncovered_only = uncovered_only.unwrap_or(false);
    let cap = max_lines
        .unwrap_or(DEFAULT_MAX_LINES)
        .clamp(1, MAX_LINES_CAP);

    let missed_line_nos: Vec<usize> = detail
        .lines
        .iter()
        .filter(|l| l.hits == 0)
        .map(|l| l.line_no)
        .collect();
    let (missed_ranges, missed_ranges_truncated) =
        collapse_line_ranges(&missed_line_nos, MAX_MISSED_RANGES);

    let filtered: Vec<_> = detail
        .lines
        .into_iter()
        .filter(|l| !uncovered_only || l.hits == 0)
        .collect();
    let lines_total = filtered.len();
    let lines_capped = lines_total > cap;
    let lines: Vec<_> = filtered.into_iter().take(cap).collect();
    let lines_returned = lines.len();

    Ok(json!({
        "ok": !detail.truncated,
        "repo_path": repo_path,
        "path": detail.path,
        "language": detail.language,
        "color_hex": detail.color_hex,
        "totals": detail.totals,
        "lines": lines,
        "lines_total": lines_total,
        "lines_returned": lines_returned,
        "lines_truncated": detail.lines_truncated || lines_capped,
        "missed_ranges": missed_ranges,
        "missed_ranges_truncated": missed_ranges_truncated,
        "truncated": detail.truncated,
    }))
}

fn validate_git_ref_arg(label: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "refusing {label} {trimmed:?}: starts with '-', which git would parse as an option"
        ));
    }
    if trimmed.contains('\0') || trimmed.chars().any(|c| c.is_control()) {
        return Err(format!("{label} contains invalid control characters"));
    }
    Ok(trimmed.to_string())
}

/// Parses `git diff --unified=0` output into a map from repo-relative file path
/// to sorted, deduplicated 1-indexed added/modified line numbers in the new file.
pub(crate) fn parse_unified_diff_added_lines(diff_text: &str) -> BTreeMap<String, Vec<usize>> {
    let mut per_file: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut current_path: Option<String> = None;

    for raw_line in diff_text.lines() {
        if let Some(rest) = raw_line.strip_prefix("+++ ") {
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                current_path = None;
                continue;
            }
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(trimmed);
            let rel = unquoted.strip_prefix("b/").unwrap_or(unquoted);
            let rel = rel.strip_prefix("./").unwrap_or(rel);
            current_path = if rel.is_empty() {
                None
            } else {
                Some(rel.to_string())
            };
            continue;
        }
        if raw_line.starts_with("diff --git ") {
            current_path = None;
            continue;
        }
        if let (Some(path), Some(hunk)) = (&current_path, raw_line.strip_prefix("@@ ")) {
            // Format: @@ -old_start[,old_count] +new_start[,new_count] @@ ...
            let Some(header_end) = hunk.find(" @@") else {
                continue;
            };
            let header = &hunk[..header_end];
            let Some(plus_part) = header.split_whitespace().find(|tok| tok.starts_with('+')) else {
                continue;
            };
            let spec = &plus_part[1..];
            let (start_str, count) = match spec.split_once(',') {
                Some((s, c)) => {
                    let Ok(cnt) = c.parse::<usize>() else {
                        continue;
                    };
                    (s, cnt)
                }
                None => (spec, 1usize),
            };
            if count == 0 {
                continue;
            }
            let Ok(start) = start_str.parse::<usize>() else {
                continue;
            };
            if start == 0 {
                continue;
            }
            let entry = per_file.entry(path.clone()).or_default();
            for offset in 0..count {
                if let Some(line_no) = start.checked_add(offset) {
                    entry.insert(line_no);
                }
            }
        }
    }

    per_file
        .into_iter()
        .map(|(path, set)| (path, set.into_iter().collect()))
        .collect()
}

fn git_stdout_checked(repo: &Path, args: &[&str]) -> Result<String, String> {
    let run = git_captured(repo, args).map_err(CommandError::into_message)?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("git {:?} exited with status {:?}", args, run.status_code)
        } else {
            stderr
        });
    }
    Ok(String::from_utf8_lossy(&run.stdout).into_owned())
}

fn resolve_commit_oid(repo: &Path, rev: &str) -> Option<String> {
    let spec = format!("{rev}^{{commit}}");
    let out = git_stdout_checked(repo, &["rev-parse", "--verify", "--quiet", &spec]).ok()?;
    let trimmed = out.trim();
    if trimmed.len() >= 40 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

/// Computes changed-line coverage deltas for a git diff range or working tree.
pub(super) fn coverage_diff_document(
    repo_path: &str,
    base_ref: Option<&str>,
    head_ref: Option<&str>,
    paths: Option<&[String]>,
    max_files: Option<usize>,
) -> Result<Value, String> {
    let repo = validate_repo_git_safe(repo_path).map_err(CommandError::into_message)?;
    let base_clean = match base_ref {
        Some(r) => Some(validate_git_ref_arg("base_ref", r)?),
        None => None,
    };
    let head_clean = match head_ref {
        Some(r) => Some(validate_git_ref_arg("head_ref", r)?),
        None => None,
    };
    if head_clean.is_some() && base_clean.is_none() {
        return Err("head_ref requires base_ref".into());
    }

    let mut clean_paths: Vec<String> = Vec::new();
    if let Some(list) = paths {
        for p in list {
            let trimmed = p.trim();
            if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.contains('\0') {
                return Err(format!("invalid diff path filter: {p:?}"));
            }
            sandbox_join(&repo, trimmed)?;
            clean_paths.push(trimmed.to_string());
        }
    }

    let mut unborn_head = false;
    let diff_output = if let (Some(base), Some(head)) = (&base_clean, &head_clean) {
        let range = format!("{base}...{head}");
        let mut argv: Vec<&str> = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--unified=0",
            "--no-color",
            "--no-ext-diff",
            &range,
            "--",
        ];
        for p in &clean_paths {
            argv.push(p.as_str());
        }
        git_stdout_checked(&repo, &argv)?
    } else if let Some(base) = &base_clean {
        let mut argv: Vec<&str> = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--unified=0",
            "--no-color",
            "--no-ext-diff",
            base.as_str(),
            "--",
        ];
        for p in &clean_paths {
            argv.push(p.as_str());
        }
        git_stdout_checked(&repo, &argv)?
    } else if resolve_commit_oid(&repo, "HEAD").is_some() {
        let mut argv: Vec<&str> = vec![
            "-c",
            "core.quotePath=false",
            "diff",
            "--unified=0",
            "--no-color",
            "--no-ext-diff",
            "HEAD",
            "--",
        ];
        for p in &clean_paths {
            argv.push(p.as_str());
        }
        git_stdout_checked(&repo, &argv)?
    } else {
        unborn_head = true;
        String::new()
    };

    let changed_by_file = parse_unified_diff_added_lines(&diff_output);
    let report = CoverageScanner::scan(repo_path).map_err(CommandError::into_message)?;
    let (
        artifacts_parsed,
        stale_files_total,
        unresolved_files_total,
        lines_past_eof_total,
        has_stale_artifacts,
    ) = artifact_diagnostics(&report);

    let cap = max_files
        .unwrap_or(DEFAULT_MAX_FILES)
        .clamp(1, MAX_FILES_CAP);
    let files_total = changed_by_file.len();
    let files_truncated = files_total > cap;

    let mut total_changed = 0usize;
    let mut total_instrumented = 0usize;
    let mut total_covered = 0usize;
    let mut total_uncovered = 0usize;
    let mut total_uninstrumented = 0usize;
    let mut file_entries: Vec<Value> = Vec::new();

    for (idx, (rel_path, added_lines)) in changed_by_file.into_iter().enumerate() {
        let file_cov = CoverageScanner::file_coverage(repo_path, &rel_path).ok();
        let line_hits: BTreeMap<usize, u64> = file_cov
            .as_ref()
            .map(|fc| fc.lines.iter().map(|l| (l.line_no, l.hits)).collect())
            .unwrap_or_default();
        let measured = file_cov.as_ref().is_some_and(|fc| !fc.lines.is_empty());

        let mut instrumented = 0usize;
        let mut covered = 0usize;
        let mut uncovered_lines: Vec<usize> = Vec::new();
        let mut uninstrumented = 0usize;

        for line_no in &added_lines {
            match line_hits.get(line_no) {
                Some(&hits) => {
                    instrumented += 1;
                    if hits > 0 {
                        covered += 1;
                    } else {
                        uncovered_lines.push(*line_no);
                    }
                }
                None => {
                    uninstrumented += 1;
                }
            }
        }

        let uncovered = uncovered_lines.len();
        total_changed += added_lines.len();
        total_instrumented += instrumented;
        total_covered += covered;
        total_uncovered += uncovered;
        total_uninstrumented += uninstrumented;

        if idx < cap {
            let (uncovered_ranges, uncovered_ranges_truncated) =
                collapse_line_ranges(&uncovered_lines, MAX_MISSED_RANGES);
            file_entries.push(json!({
                "path": rel_path,
                "measured": measured,
                "changed_lines_total": added_lines.len(),
                "instrumented_lines": instrumented,
                "covered_lines": covered,
                "uncovered_lines": uncovered,
                "uninstrumented_lines": uninstrumented,
                "percentage": compute_percentage(covered, instrumented),
                "uncovered_ranges": uncovered_ranges,
                "uncovered_ranges_truncated": uncovered_ranges_truncated,
                "file_totals": file_cov.as_ref().map(|fc| fc.totals),
            }));
        }
    }

    // Sort returned files so uncovered changed lines surface first.
    file_entries.sort_by(|a, b| {
        let au = a["uncovered_lines"].as_u64().unwrap_or(0);
        let bu = b["uncovered_lines"].as_u64().unwrap_or(0);
        bu.cmp(&au).then_with(|| {
            a["path"]
                .as_str()
                .unwrap_or_default()
                .cmp(b["path"].as_str().unwrap_or_default())
        })
    });

    let baseline = base_clean
        .as_deref()
        .and_then(|r| resolve_commit_oid(&repo, r))
        .and_then(|oid| {
            crate::ledger::coverage::snapshot_for_commit_readonly(repo_path, &oid)
                .ok()
                .flatten()
        })
        .or_else(|| {
            crate::ledger::coverage::latest_snapshot_readonly(repo_path)
                .ok()
                .flatten()
        });

    let baseline_delta_pct = baseline.as_ref().map(|b| {
        if report.overall.lines_found == 0 {
            0.0
        } else {
            round_pct(report.overall.percentage - b.overall_percentage)
        }
    });

    let files_returned = file_entries.len();

    Ok(json!({
        "ok": !report.truncated,
        "repo_path": repo_path,
        "base_ref": base_clean,
        "head_ref": head_clean,
        "unborn_head": unborn_head,
        "overall": {
            "changed_lines_total": total_changed,
            "instrumented_lines": total_instrumented,
            "covered_lines": total_covered,
            "uncovered_lines": total_uncovered,
            "uninstrumented_lines": total_uninstrumented,
            "percentage": compute_percentage(total_covered, total_instrumented),
        },
        "repo_overall": report.overall,
        "artifacts_parsed": artifacts_parsed,
        "files": file_entries,
        "files_total": files_total,
        "files_returned": files_returned,
        "files_truncated": files_truncated,
        "truncated": report.truncated,
        "limit_notices": report.limit_notices,
        "has_stale_artifacts": has_stale_artifacts,
        "stale_files_total": stale_files_total,
        "unresolved_files_total": unresolved_files_total,
        "lines_past_eof_total": lines_past_eof_total,
        "baseline": baseline,
        "baseline_delta_pct": baseline_delta_pct,
    }))
}

/// Tokenizes a planner-generated no-shell command into `(program, args)`.
/// Rejects shell metacharacters so no command can invoke shell expansion or chaining.
pub(crate) fn parse_no_shell_command(command: &str) -> Result<(String, Vec<String>), String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Err("coverage command is empty".into());
    }
    for forbidden in ['\n', '\r', '\0', ';', '|', '&', '`', '>', '<'] {
        if trimmed.contains(forbidden) {
            return Err(format!(
                "refusing coverage command containing shell metacharacter {forbidden:?}"
            ));
        }
    }
    if trimmed.contains("$(") {
        return Err("refusing coverage command containing shell substitution '$('".into());
    }

    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = trimmed.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if ch == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(ch),
            },
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in coverage command".into());
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.is_empty() {
        return Err("coverage command parsed to empty argv".into());
    }
    let program = tokens.remove(0);
    Ok((program, tokens))
}

fn check_host_load_deferral() -> Option<(String, u64)> {
    #[cfg(test)]
    if TEST_FORCE_DEFER_LOAD.with(std::cell::Cell::get) {
        return Some((
            "severe".to_string(),
            crate::insights::deferral_retry_after_ms(),
        ));
    }

    let st = crate::sysload::status();
    let should_defer =
        !st.governor.verdict.admit || st.governor.verdict.tier != crate::sysload::Tier::Clear;
    if should_defer {
        let tier = serde_json::to_value(st.governor.verdict.tier)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "elevated".to_string());
        Some((tier, crate::insights::deferral_retry_after_ms()))
    } else {
        None
    }
}

/// Policy-gated coverage command runner for `waylode_coverage_run`.
///
/// Guardrails enforced in order:
/// 1. `mcp.coverage_run` opt-in flag in `tools.json` (enforced by dispatcher before entry).
/// 2. Explicit repository trust (`repository_trust::require` via `validate_repo`).
/// 3. Host-load governor check (returns `deferred: true` + `retry_after_ms` under load).
/// 4. Strict allowlist match against `CoverageFamilyStatus.suggested_commands`.
/// 5. Toolchain readiness check (`tool_ready`).
/// 6. `harness::guard_command` check on the parsed argv.
/// 7. Bounded execution timeout + immediate `CoverageScanner::scan` + local ledger snapshot.
pub(super) fn coverage_run(
    repo_path: &str,
    family_filter: Option<&str>,
    requested_command: Option<&str>,
    timeout_secs: Option<u64>,
) -> Result<Value, String> {
    let repo = validate_repo(repo_path).map_err(CommandError::into_message)?;

    if let Some((tier, retry_after_ms)) = check_host_load_deferral() {
        return Ok(json!({
            "ok": false,
            "executed": false,
            "deferred": true,
            "retry_after_ms": retry_after_ms,
            "tier": tier,
            "repo_path": repo_path,
            "error": format!("Coverage run deferred under host load tier '{tier}'; retry after {retry_after_ms}ms."),
        }));
    }

    let pre_scan = CoverageScanner::scan(repo_path).map_err(CommandError::into_message)?;

    let matching_families: Vec<_> = pre_scan
        .families
        .iter()
        .filter(|f| {
            family_filter
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none_or(|want| f.family.eq_ignore_ascii_case(want))
        })
        .collect();

    if matching_families.is_empty() {
        return Err(match family_filter {
            Some(f) => format!("No detected coverage family named {f:?} in this repository"),
            None => "No supported coverage families detected in this repository".into(),
        });
    }

    let (selected_family, planned_command) = if let Some(cmd) = requested_command {
        let trimmed = cmd.trim();
        let found = matching_families.iter().find_map(|f| {
            f.suggested_commands
                .iter()
                .find(|c| c.as_str() == trimmed)
                .map(|c| (*f, c.clone()))
        });
        match found {
            Some(pair) => pair,
            None => {
                let allowed: Vec<&str> = matching_families
                    .iter()
                    .flat_map(|f| f.suggested_commands.iter().map(String::as_str))
                    .collect();
                return Err(format!(
                    "Refusing command {trimmed:?}: waylode_coverage_run only executes planner-generated commands from CoverageFamilyStatus.suggested_commands. Planned commands: {allowed:?}"
                ));
            }
        }
    } else {
        let with_cmds: Vec<_> = matching_families
            .iter()
            .filter(|f| !f.suggested_commands.is_empty())
            .collect();
        match with_cmds.as_slice() {
            [] => {
                return Err(
                    "Waylode could not plan a no-shell coverage command for the selected family"
                        .into(),
                );
            }
            [only] => (**only, only.suggested_commands[0].clone()),
            many => {
                let names: Vec<&str> = many.iter().map(|f| f.family.as_str()).collect();
                return Err(format!(
                    "Multiple coverage families have planned commands ({names:?}); specify `family` or `command` explicitly"
                ));
            }
        }
    };

    if !selected_family.tool_ready {
        return Ok(json!({
            "ok": false,
            "executed": false,
            "deferred": false,
            "repo_path": repo_path,
            "family": selected_family.family,
            "command": planned_command,
            "tool_ready": false,
            "tool_detail": selected_family.tool_detail,
            "setup_commands": selected_family.setup_commands,
            "exit_code": Value::Null,
            "partial": true,
            "truncated": pre_scan.truncated,
            "error": if selected_family.tool_detail.is_empty() {
                "Coverage toolchain is not ready; run setup_commands first.".to_string()
            } else {
                selected_family.tool_detail.clone()
            },
        }));
    }

    let (program, args) = parse_no_shell_command(&planned_command)?;
    let mut argv_refs: Vec<&str> = Vec::with_capacity(args.len() + 1);
    argv_refs.push(program.as_str());
    for a in &args {
        argv_refs.push(a.as_str());
    }
    crate::harness::guard_command(repo_path, &argv_refs)?;

    let timeout = Duration::from_secs(
        timeout_secs
            .unwrap_or(DEFAULT_RUN_TIMEOUT_SECS)
            .clamp(1, MAX_RUN_TIMEOUT_SECS),
    );
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let captured = capture_command(&program, &arg_refs, Some(&repo), timeout, &[])
        .map_err(CommandError::into_message)?;

    let refreshed = CoverageScanner::scan(repo_path).map_err(CommandError::into_message)?;
    let (
        artifacts_parsed,
        stale_files_total,
        unresolved_files_total,
        lines_past_eof_total,
        has_stale_artifacts,
    ) = artifact_diagnostics(&refreshed);

    let command_ok = captured.success;
    let partial = !command_ok || refreshed.truncated || artifacts_parsed == 0;
    let complete = command_ok && !refreshed.truncated && artifacts_parsed > 0;

    let mut snapshot_recorded = false;
    let mut snapshot_error: Option<String> = None;
    let mut snapshot_record = None;
    if command_ok && artifacts_parsed > 0 {
        if let Some(head_sha) = resolve_commit_oid(&repo, "HEAD") {
            match crate::ledger::coverage::record_snapshot(repo_path, &head_sha, &refreshed) {
                Ok(rec) => {
                    snapshot_recorded = true;
                    snapshot_record = Some(rec);
                }
                Err(err) => {
                    snapshot_error = Some(err.to_string());
                }
            }
        }
    }

    let error_msg = if !command_ok {
        Some(format!(
            "Coverage command exited with status {:?}; refreshed artifacts may be incomplete.",
            captured.status_code
        ))
    } else if refreshed.truncated {
        Some("Coverage scan hit a safety cap (truncated: true); totals are partial.".to_string())
    } else if artifacts_parsed == 0 {
        Some(
            "Coverage command exited 0 but no parseable coverage artifacts were discovered."
                .to_string(),
        )
    } else {
        None
    };

    Ok(json!({
        "ok": complete,
        "executed": true,
        "deferred": false,
        "repo_path": repo_path,
        "family": selected_family.family,
        "command": planned_command,
        "tool_ready": true,
        "exit_code": captured.status_code,
        "partial": partial,
        "truncated": refreshed.truncated,
        "overall": refreshed.overall,
        "languages": refreshed.languages,
        "artifacts": refreshed.artifacts,
        "artifacts_parsed": artifacts_parsed,
        "has_stale_artifacts": has_stale_artifacts,
        "stale_files_total": stale_files_total,
        "unresolved_files_total": unresolved_files_total,
        "lines_past_eof_total": lines_past_eof_total,
        "limit_notices": refreshed.limit_notices,
        "snapshot_recorded": snapshot_recorded,
        "snapshot": snapshot_record,
        "snapshot_error": snapshot_error,
        "stdout_tail": byte_tail(&captured.stdout, RUN_OUTPUT_TAIL_BYTES),
        "stderr_tail": byte_tail(&captured.stderr, RUN_OUTPUT_TAIL_BYTES),
        "error": error_msg,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;

    fn run_git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .status_locked()
            .expect("git spawn");
        assert!(status.success(), "git {args:?} failed");
    }

    fn trusted_repo_with_rust_lcov() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        run_git(dir.path(), &["init", "-q"]);
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn a() -> i32 {\n    1\n}\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "."]);
        run_git(dir.path(), &["commit", "-q", "-m", "initial"]);

        // Add a second commit modifying src/lib.rs so git diff has added lines.
        std::fs::write(
            dir.path().join("src/lib.rs"),
            "pub fn a() -> i32 {\n    1\n}\npub fn b() -> i32 {\n    2\n}\n",
        )
        .unwrap();
        run_git(dir.path(), &["add", "src/lib.rs"]);
        run_git(dir.path(), &["commit", "-q", "-m", "add b"]);

        // Write an LCOV artifact covering lines 1,2,4 (hit) and 5 (missed).
        std::fs::write(
            dir.path().join("lcov.info"),
            "SF:src/lib.rs\nDA:1,1\nDA:2,1\nDA:4,1\nDA:5,0\nend_of_record\n",
        )
        .unwrap();

        let path = dir.path().to_str().unwrap().to_string();
        crate::test_support::trust_repo(dir.path());
        (dir, path)
    }

    #[test]
    fn parse_unified_diff_extracts_added_and_modified_lines() {
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -2,0 +3,3 @@
+line 3
+line 4
+line 5
@@ -10,2 +13 @@
+line 13
@@ -20,3 +22,0 @@
-deleted only
diff --git a/gone.rs b/gone.rs
--- a/gone.rs
+++ /dev/null
@@ -1,2 +0,0 @@
-gone
";
        let map = parse_unified_diff_added_lines(diff);
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("src/lib.rs").unwrap(), &vec![3, 4, 5, 13]);
    }

    #[test]
    fn collapse_line_ranges_groups_contiguous_lines() {
        let (ranges, trunc) = collapse_line_ranges(&[2, 3, 4, 7, 9, 10], 10);
        assert!(!trunc);
        assert_eq!(ranges, vec![[2, 4], [7, 7], [9, 10]]);
    }

    #[test]
    fn coverage_report_file_and_diff_work_end_to_end_with_ledger_baseline() {
        let (dir, repo) = trusted_repo_with_rust_lcov();

        // Record a ledger baseline at HEAD~1 with 100% coverage so the current
        // 75% scan produces a -25.0% baseline delta.
        let base_oid = resolve_commit_oid(dir.path(), "HEAD~1").expect("HEAD~1 oid");
        let mut baseline_report = CoverageScanner::scan(&repo).unwrap();
        baseline_report.overall.percentage = 100.0;
        crate::ledger::coverage::record_snapshot(&repo, &base_oid, &baseline_report).unwrap();

        let report_doc = coverage_report_document(&repo, None, None, None, None).unwrap();
        assert_eq!(report_doc["ok"], true);
        assert_eq!(report_doc["overall"]["lines_found"], 4);
        assert_eq!(report_doc["overall"]["lines_hit"], 3);
        assert_eq!(report_doc["overall"]["percentage"], 75.0);
        assert_eq!(report_doc["delta_from_baseline"], -25.0);

        let file_doc = coverage_file_document(&repo, "src/lib.rs", Some(true), None).unwrap();
        assert_eq!(file_doc["ok"], true);
        assert_eq!(file_doc["lines_returned"], 1);
        assert_eq!(file_doc["lines"][0]["line_no"], 5);
        assert_eq!(file_doc["missed_ranges"], json!([[5, 5]]));

        let diff_doc =
            coverage_diff_document(&repo, Some("HEAD~1"), Some("HEAD"), None, None).unwrap();
        assert_eq!(diff_doc["ok"], true);
        // Lines 4, 5, 6 were added in commit 2; 4 is covered, 5 is uncovered, 6 is uninstrumented.
        assert_eq!(diff_doc["overall"]["changed_lines_total"], 3);
        assert_eq!(diff_doc["overall"]["instrumented_lines"], 2);
        assert_eq!(diff_doc["overall"]["covered_lines"], 1);
        assert_eq!(diff_doc["overall"]["uncovered_lines"], 1);
        assert_eq!(diff_doc["overall"]["uninstrumented_lines"], 1);
        assert_eq!(diff_doc["overall"]["percentage"], 50.0);
        assert_eq!(diff_doc["baseline"]["commit_sha"], base_oid);
        assert_eq!(diff_doc["baseline_delta_pct"], -25.0);
        assert_eq!(diff_doc["files"][0]["uncovered_ranges"], json!([[5, 5]]));
    }

    #[test]
    fn coverage_run_rejects_arbitrary_commands_and_defers_under_high_load() {
        let (_dir, repo) = trusted_repo_with_rust_lcov();

        let err = coverage_run(&repo, None, Some("sh -c 'echo pwned'"), None)
            .expect_err("arbitrary shell command must be rejected");
        assert!(
            err.contains("suggested_commands"),
            "error should explain allowlist: {err}"
        );

        TEST_FORCE_DEFER_LOAD.with(|c| c.set(true));
        let deferred = coverage_run(&repo, None, None, None).expect("deferral returns Ok JSON");
        TEST_FORCE_DEFER_LOAD.with(|c| c.set(false));

        assert_eq!(deferred["ok"], false);
        assert_eq!(deferred["deferred"], true);
        assert!(deferred["retry_after_ms"].as_u64().unwrap_or(0) > 0);
        assert_eq!(deferred["executed"], false);
    }

    #[test]
    fn parse_no_shell_command_rejects_shell_metacharacters() {
        assert!(parse_no_shell_command("cargo llvm-cov --lcov").is_ok());
        assert!(parse_no_shell_command("cargo test; rm -rf /").is_err());
        assert!(parse_no_shell_command("cargo test | tee out").is_err());
        assert!(parse_no_shell_command("cargo test && echo hi").is_err());
        assert!(parse_no_shell_command("cargo $(id)").is_err());
    }
}
