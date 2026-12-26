// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
  /**
   * How `suggested_commands` relate: every one in order, or alternatives.
   * Absent on a report cached before the scanner published it.
   */
  command_mode?: "all" | "first_success";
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
  /** When the report file was last written, in Unix epoch milliseconds. Absent when unknown. */
  modified_at_ms?: number;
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

/**
 * `stale`: edited after the report that measured it was written.
 * `unmeasured`: no report measured any of the changed lines.
 */
export type DiffCoverageVerdict = "verified" | "partial" | "stale" | "unmeasured";

/** One tracked file with uncommitted edits. Mirrors the Rust `ChangedFileCoverage`. */
export interface ChangedFileCoverage {
  path: string;
  language: string;
  color_hex: string;
  verdict: DiffCoverageVerdict;
  /** Added and modified lines, instrumented or not. */
  changed_lines_total: number;
  /** Those a report measured. */
  changed_lines_found: number;
  changed_lines_hit: number;
  changed_percentage: number;
  /** A bounded prefix of the changed line numbers. */
  changed_lines?: number[];
  /** Whole-file totals of the report a stale file has outlived. */
  baseline?: CoverageTotals;
}

export interface DiffCoverageSummary {
  files: ChangedFileCoverage[];
  changed_lines_found: number;
  changed_lines_hit: number;
  percentage: number;
  verified_files: number;
  partial_files: number;
  stale_files: number;
  unmeasured_files: number;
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
   * Coverage of uncommitted edits to tracked files. Absent when the diff could
   * not be read, which is not "nothing was edited".
   */
  diff_coverage?: DiffCoverageSummary;
}
