export interface CoverageTotals {
  lines_found: number;
  lines_hit: number;
  percentage: number;
  branches_found?: number;
  branches_hit?: number;
  branch_percentage?: number | null;
  functions_found?: number;
  functions_hit?: number;
  function_percentage?: number | null;
}

export type CoverageCommandMode = "all" | "first_success";

export interface CoverageFamilyStatus {
  family: string;
  languages: string[];
  color_hex: string;
  expected_formats: string[];
  expected_paths: string[];
  found: boolean;
  suggested_commands: string[];
  setup_commands: string[];
  tool_ready: boolean;
  tool_detail: string;
  duration_hint: string;
  /** Execution contract for `suggested_commands`: sequential (`"all"`) or fallback (`"first_success"`). Absent on older reports. */
  command_mode?: CoverageCommandMode;
}

export interface CoverageArtifact {
  path: string;
  format: string;
  family: string;
  skipped: boolean;
  skip_reason?: string | null;
  totals: CoverageTotals;
  /** Files dropped because the source changed after the report was written. Absent on older reports. */
  stale_files?: number;
  /** Reported files that match no repository file, left out of every total. Absent on older reports. */
  unresolved_files?: number;
  /** Hit lines past the end of their source file, dropped. Absent on older reports. */
  lines_past_eof?: number;
  /** Filesystem modification time of the artifact on disk (Unix epoch ms). Absent on older reports. */
  modified_at_ms?: number | null;
}

export interface FileCoverageSummary {
  path: string;
  language: string;
  color_hex: string;
  lines_found: number;
  lines_hit: number;
  percentage: number;
  branches_found?: number;
  branches_hit?: number;
  branch_percentage?: number | null;
  functions_found?: number;
  functions_hit?: number;
  function_percentage?: number | null;
}

export interface CoveredLine {
  line_no: number;
  hits: number;
}

export interface FileCoverage {
  path: string;
  language: string;
  color_hex: string;
  lines: CoveredLine[];
  totals: CoverageTotals;
  truncated: boolean;
  lines_truncated: boolean;
  /** True when `lines` are last-known hits from an artifact older than the edited source file. */
  stale?: boolean;
}

export interface CoverageLanguageSplit {
  language: string;
  color_hex: string;
  files: number;
  lines_found: number;
  lines_hit: number;
  percentage: number;
  branches_found?: number;
  branches_hit?: number;
  branch_percentage?: number | null;
  functions_found?: number;
  functions_hit?: number;
  function_percentage?: number | null;
}

/**
 * Exact retained/observed counts for one scan cap that fired. Mirrors the Rust
 * `CoverageScanLimit`. `truncated` says only that something was cut; these say
 * how much, so a bounded section can headline what was seen rather than what
 * survived.
 */
export interface CoverageScanLimit {
  resource: string;
  kept: number;
  total: number;
}

export interface CoveragePolicyRule {
  scope: string;
  target: string;
  min_lines: number;
  source: string;
}

export interface CoverageFamilyGate {
  family: string;
  label: string;
  actual: number;
  required: number;
  delta: number;
  passed: boolean;
  measured: boolean;
  lines_found: number;
  lines_hit: number;
  failing_files: number;
  source: string;
}

export interface CoverageFileGate {
  path: string;
  family: string;
  actual: number;
  required: number;
  delta: number;
  passed: boolean;
  rule_scope: string;
  rule_target: string;
}

export interface CoverageGateEvaluation {
  source_kind: string;
  sources: string[];
  notice: string | null;
  overall_required: number | null;
  overall_delta: number | null;
  overall_passed: boolean | null;
  passed: boolean;
  failing_family_count: number;
  failing_file_count: number;
  rules: CoveragePolicyRule[];
  families: CoverageFamilyGate[];
  files: CoverageFileGate[];
}

export interface DiffLineRange {
  start: number;
  end: number;
}

export interface DiffFileCoverage {
  path: string;
  language: string;
  color_hex: string;
  status: string;
  instrumented: boolean;
  changed_lines_total: number;
  changed_lines_found: number;
  changed_lines_hit: number;
  percentage: number;
  changed_lines?: CoveredLine[];
  changed_ranges?: DiffLineRange[];
  uncovered_blocks?: DiffLineRange[];
}

export interface DiffCoverageReport {
  mode: string;
  base_ref: string | null;
  base_oid: string | null;
  totals: CoverageTotals;
  total_changed_lines: number;
  files: DiffFileCoverage[];
  uninstrumented_files: string[];
  truncated: boolean;
}

export interface CoverageReport {
  families: CoverageFamilyStatus[];
  languages: CoverageLanguageSplit[];
  artifacts: CoverageArtifact[];
  files: FileCoverageSummary[];
  overall: CoverageTotals;
  truncated: boolean;
  /**
   * Optional on the wire: `#[serde(default)]` in Rust, and reports cached by
   * an older build carry no notices at all.
   */
  limit_notices?: CoverageScanLimit[];
  /**
   * Go module directories found without the git listing, published only for
   * repositories whose plan contains a root-level `go test ./...` — the
   * command that can fail for want of a module. Empty everywhere else.
   */
  go_modules?: string[];
  /** Whether a bound cut the module search short; a partial list means partial coverage. */
  go_modules_partial?: boolean;
  /** Per-family and path-scoped coverage gate evaluation. Optional on older cached reports. */
  gate_evaluation?: CoverageGateEvaluation | null;
  /** Files excluded from totals because the source file on disk is newer than the coverage artifact. */
  stale_files?: FileCoverageSummary[];
  /**
   * Optional Git-aware diff-coverage rollup for working-tree edits or branch
   * comparison. Absent on reports cached by older builds.
   */
  diff_coverage?: DiffCoverageReport | null;
}
