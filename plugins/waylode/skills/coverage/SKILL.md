---
name: coverage
description: Inspect local test coverage, verify changed-line coverage deltas across git diffs, compare against local ledger baselines, and run policy-gated coverage commands over waylode-mcp. Use after editing code, during branch review, or before merging a train.
argument-hint: "[report | file <path> | diff [base_ref] | run [family]]"
license: MIT
compatibility: Requires waylode-mcp on PATH and an absolute git repository path.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode coverage verification

Waylode exposes a closed-loop local coverage engine over `waylode-mcp` with zero cloud CI dependencies:

| Surface | Kind | Purpose |
| --- | --- | --- |
| `waylode_coverage_report` | read | Scan local coverage artifacts without running tests: overall & per-language totals, planned `suggested_commands`, toolchain readiness (`tool_ready`), artifact freshness/staleness, uncovered file gaps, and ledger baseline delta |
| `waylode_coverage_file` | read | Per-line hit counts and collapsed `missed_ranges` (`[[start, end], ...]`) for one repo-relative file (`uncovered_only: true` for gaps only) |
| `waylode_coverage_diff` | read | Intersect `git diff` added/modified lines (`base_ref` / `head_ref` or working tree vs `HEAD`) with `CoverageScanner::file_coverage` to report changed-line coverage %, uncovered diff ranges, stale/truncated flags, and ledger baseline delta |
| `waylode_coverage_run` | write (opt-in) | Execute one planner-generated command from `CoverageFamilyStatus.suggested_commands` with bounded timeout, rescan artifacts immediately, and record a local ledger baseline snapshot on success |
| `waylode://coverage{+repo_path}` | resource | Addressable read-only coverage report document |
| `waylode_coverage_brief` | prompt | Embeds live `waylode://coverage{+repo_path}` state for quick triage |

## Recommended closed-loop workflow

1. **Inspect current state (read-only):**
   - Call `waylode_coverage_report` with absolute `repo_path` (or invoke `waylode_coverage_brief`).
   - Check `truncated`, `has_stale_artifacts`, `stale_files_total`, and each family's `tool_ready` + `suggested_commands`.
2. **Regenerate artifacts when stale or missing (optional, policy-gated):**
   - `waylode_coverage_run` is **off by default** and refused until the person enables `"mcp": {"coverage_run": true}` in `tools.json`.
   - It requires **explicit repository trust** (`REPOSITORY_TRUST_REQUIRED` on untrusted or inert repos), passes the parsed command through `harness::guard_command`, rejects any command not in `CoverageFamilyStatus.suggested_commands` (no arbitrary shell strings), and checks the host-load governor (returning `deferred: true` with `retry_after_ms` under high load).
   - Never treat an execution as complete when `ok: false`, `exit_code != 0`, `tool_ready: false`, `partial: true`, or `truncated: true`.
3. **Verify changed-line coverage:**
   - Call `waylode_coverage_diff` with `repo_path` (and `base_ref` / `head_ref` for branch verification, or omit both to diff the working tree against `HEAD`).
   - Inspect `overall.uncovered_lines`, per-file `uncovered_ranges`, `has_stale_artifacts`, `truncated`, and `baseline_delta_pct`.
   - Drill into any uncovered file with `waylode_coverage_file` (`uncovered_only: true`).
4. **Check provenance & baselines:**
   - Successful `waylode_coverage_run` executions persist a compact snapshot (`commit_sha`, overall %, per-language totals, artifact freshness) in `.devcouncil/ledger.sqlite`.
   - `waylode_provenance` and `waylode_coverage_diff` surface those local ledger baselines automatically so regressions against prior commits are visible before merging.

## Honesty rules

- **Stale artifacts:** If `has_stale_artifacts: true` (`stale_files_total > 0`), source files changed after the artifact was written; do not claim changed lines are covered until coverage is regenerated.
- **Truncated scans:** If `truncated: true`, an empty or missing file entry means *unknown*, not *uncovered* and not *100% covered*.
- **Uninstrumented lines:** Comments, blank lines, and unmeasured files are counted in `uninstrumented_lines`, separate from `uncovered_lines`.
- **Trust & opt-in refusals:** Relay `REPOSITORY_TRUST_REQUIRED` or `mcp.coverage_run` refusals directly to the person; never run `waylode-mcp trust` yourself and never bypass the allowlist with ad-hoc shell commands.
