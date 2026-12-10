/**
 * Mirror of `src-tauri/src/env_parity/mod.rs` — `EnvParityReport`,
 * `EnvFileParity`, `EnvKeyEntry`, `EnvRevealedValue`, and `EnvMutationResult`,
 * checked field-for-field by `check:types` (CONTRACTS row "env-parity").
 *
 * Security invariant: scan payloads (`EnvParityReport`, `EnvFileParity`,
 * `EnvKeyEntry`) never carry plaintext values. Plaintext values arrive only
 * through on-demand `EnvRevealedValue` responses inside `EnvFileDrawer.svelte`.
 */

import { redactDiagnosticText } from "../diagnostics/diagnostics";

export type EnvGitignoreStatus = "ignored" | "unignored" | "tracked" | "unknown";
export type EnvEntryParityStatus = "matched" | "extra";

export interface EnvKeyEntry {
  key: string;
  line: number;
  is_empty: boolean;
  status: string;
}

export interface EnvFileParity {
  worktree_path: string;
  worktree_name: string;
  is_main: boolean;
  relative_path: string;
  is_template: boolean;
  gitignore_status: string;
  key_count: number;
  missing_keys: string[];
  extra_keys: string[];
  entries: EnvKeyEntry[];
}

export interface EnvParityReport {
  ok: boolean;
  error?: string | null;
  baseline_source?: string | null;
  baseline_key_count: number;
  unignored_count: number;
  drift_file_count: number;
  files: EnvFileParity[];
  scanned_at_ms: number;
}

export interface EnvRevealedValue {
  key: string;
  value: string;
  line: number | null;
  is_empty: boolean;
}

export interface EnvMutationResult {
  updated_keys: string[];
  file: EnvFileParity;
}

const VALID_GITIGNORE_STATUSES: ReadonlySet<string> = new Set<EnvGitignoreStatus>([
  "ignored",
  "unignored",
  "tracked",
  "unknown",
]);

function nonNegInt(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0
    ? Math.floor(value)
    : 0;
}

function safeStringList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === "string" && item.length > 0);
}

export function parseEnvFileParity(value: unknown): EnvFileParity | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const raw = value as Record<string, unknown>;
  const worktree_path = typeof raw.worktree_path === "string" ? raw.worktree_path : "";
  const relative_path = typeof raw.relative_path === "string" ? raw.relative_path : "";
  if (!worktree_path || !relative_path) return null;

  const entries: EnvKeyEntry[] = [];
  if (Array.isArray(raw.entries)) {
    for (const item of raw.entries) {
      if (!item || typeof item !== "object" || Array.isArray(item)) continue;
      const e = item as Record<string, unknown>;
      const key = typeof e.key === "string" ? e.key : "";
      if (!key) continue;
      entries.push({
        key,
        line: nonNegInt(e.line),
        is_empty: e.is_empty === true,
        status: e.status === "extra" ? "extra" : "matched",
      });
    }
  }

  const gitignore_status =
    typeof raw.gitignore_status === "string" && VALID_GITIGNORE_STATUSES.has(raw.gitignore_status)
      ? raw.gitignore_status
      : "unknown";

  return {
    worktree_path,
    worktree_name: typeof raw.worktree_name === "string" && raw.worktree_name ? raw.worktree_name : worktree_path,
    is_main: raw.is_main === true,
    relative_path,
    is_template: raw.is_template === true,
    gitignore_status,
    key_count: Math.max(nonNegInt(raw.key_count), entries.length),
    missing_keys: safeStringList(raw.missing_keys),
    extra_keys: safeStringList(raw.extra_keys),
    entries,
  };
}

/**
 * Narrow an IPC payload to an {@link EnvParityReport}.
 * Fails closed on malformed payloads and strips any diagnostic credentials.
 */
export function parseEnvParityReport(value: unknown): EnvParityReport {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new Error("Environment parity scan returned an unexpected payload");
  }
  const raw = value as Record<string, unknown>;
  const filesOk = Array.isArray(raw.files);
  const files: EnvFileParity[] = [];
  if (filesOk) {
    for (const item of raw.files as unknown[]) {
      const parsed = parseEnvFileParity(item);
      if (parsed) files.push(parsed);
    }
  }

  const errorText =
    typeof raw.error === "string" && raw.error.trim()
      ? redactDiagnosticText(raw.error).trim().slice(0, 2_000)
      : null;

  return {
    ok: raw.ok === true && filesOk,
    error: errorText,
    baseline_source:
      typeof raw.baseline_source === "string" && raw.baseline_source.trim()
        ? raw.baseline_source.trim()
        : null,
    baseline_key_count: nonNegInt(raw.baseline_key_count),
    unignored_count: nonNegInt(raw.unignored_count),
    drift_file_count: nonNegInt(raw.drift_file_count),
    files,
    scanned_at_ms: nonNegInt(raw.scanned_at_ms),
  };
}
