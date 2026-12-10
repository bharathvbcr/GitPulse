/**
 * Types and pure helpers for the Insights -> Environment panel.
 *
 * Mirrors `src-tauri/src/env_parity/`. Scan payloads never carry plaintext
 * secret values; only `RevealedEnvValue` (fetched on demand for a single key)
 * includes `value`.
 */

export type ParityStatus = "matched" | "missing" | "extra" | "empty";

export type GitIgnoreStatus = "ignored" | "unignored" | "tracked" | "unverified";

export type ParityFilter = "all" | ParityStatus;

export interface MalformedLine {
  line_number: number;
  reason: string;
}

export interface EnvKeyEntry {
  key: string;
  line_number: number | null;
  status: ParityStatus;
  in_template: boolean;
}

export interface EnvFileParity {
  relative_path: string;
  is_template: boolean;
  gitignore_status: GitIgnoreStatus;
  gitignore_error?: string | null;
  keys: EnvKeyEntry[];
  matched_count: number;
  missing_count: number;
  extra_count: number;
  empty_count: number;
  malformed_lines: MalformedLine[];
  read_error?: string | null;
  unverified: boolean;
}

export interface WorktreeEnvSummary {
  worktree_path: string;
  name: string;
  branch: string | null;
  is_main: boolean;
  template_file: string | null;
  template_from_main: boolean;
  files: EnvFileParity[];
  missing_total: number;
  extra_total: number;
  empty_total: number;
  unignored_count: number;
  tracked_count: number;
  unverified_count: number;
  scan_error?: string | null;
}

export interface EnvParityReport {
  repo_path: string;
  scanned_at_ms: number;
  worktrees: WorktreeEnvSummary[];
}

export interface RevealedEnvValue {
  worktree_path: string;
  relative_path: string;
  key: string;
  line_number: number | null;
  value: string;
}

export interface EnvUpdateResult {
  worktree_path: string;
  relative_path: string;
  key: string;
  updated_existing: boolean;
}

export interface EnvSyncResult {
  worktree_path: string;
  relative_path: string;
  added_keys: string[];
}

export interface ReportTotals {
  worktrees: number;
  files: number;
  missing: number;
  extra: number;
  empty: number;
  unignored: number;
  tracked: number;
  unverified: number;
}

export function summarizeReport(report: EnvParityReport | null): ReportTotals {
  if (!report) {
    return {
      worktrees: 0,
      files: 0,
      missing: 0,
      extra: 0,
      empty: 0,
      unignored: 0,
      tracked: 0,
      unverified: 0,
    };
  }
  let files = 0;
  let missing = 0;
  let extra = 0;
  let empty = 0;
  let unignored = 0;
  let tracked = 0;
  let unverified = 0;
  for (const wt of report.worktrees) {
    files += wt.files.length;
    missing += wt.missing_total;
    extra += wt.extra_total;
    empty += wt.empty_total;
    unignored += wt.unignored_count;
    tracked += wt.tracked_count;
    unverified += wt.unverified_count;
  }
  return {
    worktrees: report.worktrees.length,
    files,
    missing,
    extra,
    empty,
    unignored,
    tracked,
    unverified,
  };
}

export function filterEnvKeys(
  keys: readonly EnvKeyEntry[],
  statusFilter: ParityFilter,
  query: string,
): EnvKeyEntry[] {
  const needle = query.trim().toLowerCase();
  return keys.filter((entry) => {
    if (statusFilter !== "all" && entry.status !== statusFilter) return false;
    if (needle && !entry.key.toLowerCase().includes(needle)) return false;
    return true;
  });
}

export function worktreeDriftCount(wt: WorktreeEnvSummary): number {
  return wt.missing_total + wt.extra_total + wt.empty_total;
}

export function gitignoreLabel(status: GitIgnoreStatus): string {
  switch (status) {
    case "ignored":
      return "Ignored";
    case "unignored":
      return "Unignored";
    case "tracked":
      return "Tracked";
    case "unverified":
      return "Unverified";
  }
}

export function parityStatusLabel(status: ParityStatus): string {
  switch (status) {
    case "matched":
      return "Matched";
    case "missing":
      return "Missing";
    case "extra":
      return "Extra";
    case "empty":
      return "Empty";
  }
}

export function gitignoreTone(status: GitIgnoreStatus, isTemplate: boolean): "success" | "warning" | "danger" | "neutral" {
  if (isTemplate) {
    return status === "unverified" ? "warning" : "neutral";
  }
  switch (status) {
    case "ignored":
      return "success";
    case "unignored":
      return "warning";
    case "tracked":
      return "danger";
    case "unverified":
      return "warning";
  }
}

export function parityTone(status: ParityStatus): "success" | "warning" | "danger" | "neutral" {
  switch (status) {
    case "matched":
      return "success";
    case "missing":
      return "danger";
    case "empty":
      return "warning";
    case "extra":
      return "neutral";
  }
}
