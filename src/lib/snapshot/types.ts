/**
 * The quarantined snapshot import payloads. Mirrors `snapshot::bundle` and
 * `snapshot::risk` in src-tauri; `scripts/check-coverage-types.mjs` pins each
 * interface against its Rust struct.
 */

export type Severity = "low" | "medium" | "high" | "critical";

export type RiskCategory =
  | "hooks"
  | "agent_config"
  | "ci"
  | "build"
  | "file_mode"
  | "submodule"
  | "secrets";

export interface RiskFlag {
  path: string;
  rule: string;
  category: RiskCategory;
  severity: Severity;
  reason: string;
}

export interface SecretFinding {
  path: string;
  line: number;
  kind: string;
  redacted: string;
}

/**
 * Three states that cannot be confused: a scan that did not run, or did not
 * finish, is never the same value as a clean one.
 */
export type SecretScan =
  | { status: "scanned"; findings: SecretFinding[] }
  | { status: "partial"; reason: string; findings: SecretFinding[] }
  | { status: "not_scanned"; reason: string };

export interface SnapshotManifest {
  format_version: number;
  source_repo_fingerprint: string;
  lane: string;
  base_oid: string;
  tip_oid: string;
  created_at: string;
  files_changed: number;
  diverged_from_head?: string;
}

export interface ReviewedFile {
  path: string;
  status: string;
  old_mode: string;
  new_mode: string;
}

export interface SnapshotReview {
  id: string;
  lane: string;
  quarantine_ref: string;
  manifest: SnapshotManifest;
  merge_base: string;
  files: ReviewedFile[];
  files_total: number;
  files_truncated: boolean;
  risks: RiskFlag[];
  highest_severity: Severity | null;
  secrets: SecretScan;
  diff: string;
  diff_truncated: boolean;
}

export interface QuarantineEntry {
  id: string;
  lane: string;
  quarantine_ref: string;
  tip_oid: string;
}

export interface AcceptOutcome {
  branch: string;
  before_oid: string | null;
  after_oid: string;
  created: boolean;
}

export interface ExportResult {
  bundle_path: string;
  manifest_path: string;
  manifest: SnapshotManifest;
}
