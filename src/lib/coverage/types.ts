export interface CoverageTotals {
  lines_found: number;
  lines_hit: number;
  percentage: number;
}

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
}

export interface FileCoverageSummary {
  path: string;
  language: string;
  color_hex: string;
  lines_found: number;
  lines_hit: number;
  percentage: number;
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
}

export interface CoverageLanguageSplit {
  language: string;
  color_hex: string;
  files: number;
  lines_found: number;
  lines_hit: number;
  percentage: number;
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
  /**
   * Optional Git-aware diff-coverage rollup for working-tree edits or branch
   * comparison. Absent on reports cached by older builds.
   */
  diff_coverage?: DiffCoverageReport | null;
}
