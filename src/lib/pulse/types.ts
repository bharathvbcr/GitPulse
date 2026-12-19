// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Type definitions for repository Pulse metrics, IPC reports, and derived calculations.
 */

/**
 * How a commit is signed, read from its object without running a verifier
 * (mirrors the Rust `CommitSignature`, snake_case). `unknown` means the commit
 * could not be read, which is not the same as `none`.
 */
export type CommitSignature = "none" | "pgp" | "ssh" | "x509" | "other" | "unknown";

/** What git's `%G?` said about one signed commit (mirrors Rust `SignatureStatus`). */
export type SignatureStatus =
  | "good"
  | "bad"
  | "good_unknown_validity"
  | "expired"
  | "expired_key"
  | "revoked"
  | "cannot_check"
  | "none";

/** Wire shape of `cmd_verify_commit_signature`. */
export interface CommitSignatureCheck {
  signature: CommitSignature;
  status: SignatureStatus;
  key: string;
  signer: string;
}

export interface PulseCommitSummary {
  sha: string;
  parents: string[];
  timestamp: number;
  summary: string;
  author_name: string;
  author_email: string;
  /** Carries a signature (signed, not verified); never a verification verdict. */
  signature: CommitSignature;
  additions: number;
  deletions: number;
  files_changed: number;
  is_merge: boolean;
  is_revert: boolean;
  co_authors: string[];
  binary_files: number;
}

export interface PulseFileChurn {
  path: string;
  additions: number;
  deletions: number;
  commits_count: number;
}

export interface PulseExtensionChurn {
  extension: string;
  additions: number;
  deletions: number;
  files_count: number;
}

/** Wire report received from cmd_get_pulse_report */
export interface PulseReport {
  commits: PulseCommitSummary[];
  top_files_by_churn: PulseFileChurn[];
  extensions: PulseExtensionChurn[];
  has_mailmap: boolean;
  total_commits_scanned: number;
  truncated: boolean;
  payload_truncated: boolean;
  /**
   * Why the log stream was a prefix, as a clause to render after naming the
   * subject; null when it was whole. Hitting the byte budget and failing to
   * read the stream to its end both set the flag above, and the banner named
   * only the first.
   */
  payload_truncation_reason: string | null;
  duration_ms: number;
}

/** Heatmap Day bucket for 53x7 calendar */
export interface HeatmapDay {
  readonly date: string; // YYYY-MM-DD
  readonly dayOfWeek: number; // 0 = Sun .. 6 = Sat
  readonly timestamp: number; // epoch ms
  readonly count: number;
  readonly additions: number;
  readonly deletions: number;
  readonly churn: number;
  /** Activity tier: 0 (none) .. 4 (peak) */
  readonly level: number;
}

/** Heatmap Week column (Sunday to Saturday) */
export interface HeatmapWeek {
  readonly weekIndex: number;
  readonly days: readonly (HeatmapDay | null)[];
}

/** Streak and rhythm metrics */
export interface RhythmStats {
  readonly currentStreak: number;
  readonly longestStreak: number;
  readonly activeDaysInWindow: number;
  readonly totalDaysInWindow: number;
  readonly longestInactiveGap: number;
}

/** Punch card cell (hour of day x day of week) */
export interface PunchCardCell {
  readonly dayOfWeek: number; // 0 = Sun .. 6 = Sat
  readonly hour: number; // 0 .. 23
  readonly count: number;
  readonly churn: number;
}

export interface PunchCardStats {
  readonly cells: readonly PunchCardCell[];
  readonly maxCount: number;
  readonly maxChurn: number;
  readonly totalCommits: number;
  readonly afterHoursCommits: number;
  readonly afterHoursPercentage: number;
}

/** Weekly Line change bucket */
export interface WeeklyLineBucket {
  readonly weekStart: string; // YYYY-MM-DD
  readonly timestamp: number;
  readonly additions: number;
  readonly deletions: number;
  readonly net: number;
}

/** Historical LOC Trend point */
export interface LocTrendPoint {
  readonly date: string; // YYYY-MM-DD
  readonly timestamp: number;
  readonly totalLoc: number;
}

/** Commit hygiene and engineering quality metrics */
export interface HygieneStats {
  readonly totalCommits: number;
  readonly conventionalCount: number;
  readonly conventionalPercentage: number;
  readonly signedCount: number;
  /** `null` when no commit's signature could be read: a share of nothing is not 0%. */
  readonly signedPercentage: number | null;
  /** Commits whose signature state could not be read; excluded from the share. */
  readonly signatureUnknownCount: number;
  readonly mergeCount: number;
  readonly mergePercentage: number;
  readonly revertCount: number;
  readonly medianChurn: number;
  readonly coAuthorCount: number;
  readonly coAuthorPercentage: number;
}

/** Wire author ownership record */
export interface AuthorOwnership {
  author_name: string;
  author_email: string;
  lines_owned: number;
  percentage: number;
}

/** Wire orphaned file record */
export interface OrphanedFile {
  path: string;
  primary_author: string;
  author_email: string;
  lines_count: number;
  last_commit_timestamp: number;
}

/** Wire code age line distribution */
export interface CodeAgeDistribution {
  fresh_lines: number;
  recent_lines: number;
  maturing_lines: number;
  legacy_lines: number;
  ancient_lines: number;
  total_lines: number;
}

/** Wire report received from cmd_get_knowledge_report */
export interface KnowledgeReport {
  scanned_files: number;
  candidate_files: number;
  scanned_lines: number;
  bus_factor: number;
  primary_authors: AuthorOwnership[];
  orphaned_files: OrphanedFile[];
  age_distribution: CodeAgeDistribution;
  half_life_days: number;
  truncated: boolean;
  duration_ms: number;
  /** Top-level areas, busiest first; `sampled_files === 0` means not blamed. */
  areas: AreaCoverage[];
  /** Uncapped count of areas; `areas` holds at most the first 256. */
  areas_total: number;
  /** The churn ranking saw only the newest commits, so older busy files rank low. */
  churn_window_capped: boolean;
  /** The churn walk failed: the sample is in path order, not ranked. */
  churn_unavailable: boolean;
  /** Submodules in the tree: never blamed, not counted as candidate files. */
  submodules_skipped: number;
}

/** One top-level area and how much of it the ownership sample covers. */
export interface AreaCoverage {
  /** First path component; the empty string is the files at the top level. */
  area: string;
  candidate_files: number;
  sampled_files: number;
}

/** Wire report received from cmd_get_dora_report */
export interface DoraReport {
  deploy_frequency_per_week: number;
  deploy_rating: string;
  total_releases: number;
  median_lead_time_hours: number;
  lead_time_rating: string;
  change_failure_rate_pct: number;
  is_cfr_approximation: boolean;
  /**
   * Commits the change-failure rate was computed over. Zero means the scan had
   * nothing to examine; `change_failure_rate_pct` is then 0 only because there
   * was no denominator, and must not be rendered as a measured 0%.
   * `is_cfr_approximation` cannot carry this — it is always true.
   */
  cfr_sample_commits: number;
  /**
   * True when the commit scan hit its cap and the window held more than it
   * read. `cfr_sample_commits` separates "measured" from "nothing to measure",
   * but a plain positive number cannot say whether it covered the whole window
   * or only the newest slice of it — and card 1 states releases over the full
   * window right beside it.
   */
  commit_scan_truncated: boolean;
  /**
   * Commits in the window before the cap, present only when the scan was cut.
   * Null when nothing was cut, and also when the scan was cut but the count
   * could not be read — `commit_scan_truncated` stays true either way, so an
   * unreadable total never lets a partial scan render as a complete one.
   */
  commit_scan_window_commits: number | null;
  mttr_hours: number;
  is_mttr_approximation: boolean;
  window_days: number;
}

/** Wire input for saving a pulse snapshot */
export interface PulseSnapshotInput {
  day: string;
  total_commits: number;
  total_loc: number;
  bus_factor: number;
  coverage_pct: number | null;
  snapshot_json: string;
}

/** Wire entry for historical pulse snapshot from ledger */
export interface PulseSnapshotEntry {
  id: number;
  day: string;
  repo_path: string;
  total_commits: number;
  total_loc: number;
  bus_factor: number;
  coverage_pct: number | null;
  snapshot_json: string;
}

/** Derived hotspot item joining churn and coverage */
export interface HotspotRiskItem {
  readonly path: string;
  readonly churn: number;
  readonly additions: number;
  readonly deletions: number;
  readonly commitsCount: number;
  readonly coveragePercentage: number | null;
  readonly linesFound: number | null;
  readonly uncoveredLines: number | null;
  readonly riskScore: number;
  readonly riskLevel: "critical" | "high" | "medium" | "low";
  /** How coverage was joined. Unscanned must never render as untested. */
  readonly coverageStatus: "hit" | "missing-file" | "unscanned";
}

/** 30d vs prior 30d comparison deltas */
export interface PeriodCompareDeltas {
  readonly currentCommits: number;
  readonly priorCommits: number;
  /** Null when the prior period has nothing to divide by: growth from zero is unknown, not +100%. */
  readonly commitsDeltaPct: number | null;
  readonly currentAdds: number;
  readonly priorAdds: number;
  readonly addsDeltaPct: number | null;
  readonly currentDels: number;
  readonly priorDels: number;
  readonly delsDeltaPct: number | null;
  readonly currentActiveDays: number;
  readonly priorActiveDays: number;
  readonly activeDaysDelta: number;
  /**
   * Whether the scan reached back through the whole prior period. False when
   * the history was capped and its oldest commit is newer than the period's
   * start: an empty or thin prior period then means "not scanned", and every
   * delta against it is a floor on nothing.
   */
  readonly priorWindowCovered: boolean;
}


/**
 * Scope of the commit population a summary is drawn from.
 *
 * Anything that reports "N commits" alongside a derived per-window number must
 * take both from the same object, or the two describe different populations.
 */
export interface CommitWindow {
  readonly commits: number;
  /** Distinct local calendar days carrying at least one commit. */
  readonly activeDays: number;
  /** Earliest commit day, `YYYY-MM-DD`, or null when nothing is in scope. */
  readonly firstDay: string | null;
  /** Latest commit day, `YYYY-MM-DD`, or null when nothing is in scope. */
  readonly lastDay: string | null;
}
