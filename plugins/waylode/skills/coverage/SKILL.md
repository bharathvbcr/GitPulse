---
name: coverage
description: Inspect local test coverage, uncovered line ranges, artifact staleness, and toolchain generation plans over Waylode MCP without running tests inside read-only tools. Use before writing tests, when checking edit coverage, or during branch review and wrap-up.
argument-hint: "[report | file <path> | gaps]"
license: MIT
compatibility: Requires waylode-mcp on PATH and an absolute trusted git repository path.
metadata:
  mcp-protocol: "2026-07-28"
  agent-plugins: "1.0.0"
---

# Waylode coverage

Query local test-coverage artifacts (LCOV, Cobertura, Go coverprofile, Istanbul/NYC, JaCoCo, Clover, SimpleCov) through `waylode-mcp` without scraping UI output or triggering slow coverage scans during `waylode_insights`.

Both coverage tools are **read-only** (`readOnlyHint: true`): they never run tests, never install toolchains, and never mutate repository files. `suggested_commands` and `setup_commands` in `families` are **advisory** only.

## Trust requirement

`waylode_coverage_report`, `waylode_coverage_file`, and `waylode://coverage{+repo_path}` require **explicit repository trust** (`REPOSITORY_TRUST_REQUIRED` on untrusted or inert repositories) because `CoverageScanner` reads local build artifacts and probes generator toolchains. If refused, relay the refusal to the person — do not retry and never run `waylode-mcp trust` yourself.

## Tools, resource, and prompt

| Surface | Kind | Purpose |
| --- | --- | --- |
| `waylode_coverage_report` | read tool | Overall totals, per-language splits, artifact staleness counts (`stale_files`, `unresolved_files`, `lines_past_eof`), advisory `families` plans (`suggested_commands`, `setup_commands`, `tool_ready`), and filtered file summaries (`language`, `path_prefix`, `max_percentage`, `limit`, `include_plans`) |
| `waylode_coverage_file` | read tool | Per-file totals and compacted `[start, end]` zero-hit line ranges (`group_ranges: true` by default), or per-line hit counts (`group_ranges: false`, optionally `uncovered_only: true`), plus `truncated` and `lines_truncated` |
| `waylode://coverage{+repo_path}` | resource | Bounded repository coverage summary without per-file line arrays |
| `waylode_coverage_brief` | MCP prompt | Embeds `waylode://coverage{+repo_path}` for a repository in a chat host |

## Standard workflow

1. **Inspect repository state first:** call `waylode_coverage_report` with the absolute `repo_path`.
   - Use `language`, `path_prefix`, `max_percentage`, and `limit` to focus on low-coverage files in the area you are changing.
   - Pass `include_plans: false` when you only need file/language numbers and want an even smaller payload.
2. **Check honesty and staleness flags before trusting numbers:**
   - `stale_files > 0`: source files changed after the artifact was written; hits for those files were dropped. Regenerate coverage before treating those files as measured.
   - `unresolved_files > 0` or `lines_past_eof > 0`: artifact paths did not resolve inside the repo or referenced lines past EOF.
   - `truncated: true` or non-empty `limit_notices`: the scan hit a safety budget (artifact count, file count, entry budget, or deadline). Missing files mean "unknown", not "0% covered".
   - `files_truncated: true`: more files matched your filter than `limit`. Narrow `path_prefix`, `language`, or `max_percentage`.
   - `go_modules_partial: true`: Go module discovery hit a bound; coverage may cover only a subset of modules.
   - `artifacts` with `skipped: true`: inspect `skip_reason` (oversized, unreadable, or unsupported).
3. **Inspect exact uncovered ranges on target files:** call `waylode_coverage_file` with `repo_path` and repo-relative `file_path`.
   - Default `group_ranges: true` returns compact `uncovered_ranges` (`[[start, end], ...]`) alongside `totals`, `uncovered_lines_count`, `truncated`, and `lines_truncated`.
   - Pass `group_ranges: false` (and optionally `uncovered_only: true`) when you need individual `{ line_no, hits }` records.
   - If `truncated: true` or `lines_truncated: true`, report that the line view is partial.
4. **Regenerating missing or stale artifacts:**
   - Read `families[].suggested_commands` and `families[].setup_commands` (checking `tool_ready` and `tool_detail`).
   - Run the appropriate test/coverage command in your shell or terminal lane yourself (never expect `waylode_coverage_report` to run tests), then re-call `waylode_coverage_report` and `waylode_coverage_file` to verify the updated artifacts.

## CLI fallback (`waylode-mcp`)

When the MCP connection is unavailable, call the same read-only tools and resource from the shell (see `waylode:insights` for exit codes; exit `3` marks an incomplete or truncated answer):

```sh
waylode-mcp call waylode_coverage_report repo_path=/abs/repo
waylode-mcp call waylode_coverage_report repo_path=/abs/repo language=Rust path_prefix=src-tauri/src/ max_percentage=80 limit=50
waylode-mcp call waylode_coverage_file repo_path=/abs/repo file_path=src/lib.rs
waylode-mcp call waylode_coverage_file repo_path=/abs/repo file_path=src/lib.rs group_ranges=false uncovered_only=true
waylode-mcp read waylode://coverage/abs/repo
```
