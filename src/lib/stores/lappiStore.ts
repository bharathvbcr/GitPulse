// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

/**
 * GitPulse's Lappi switches (`src-tauri/src/lappi`), all off by default.
 *
 * Asking and recording are independent: recording never sends anything, and
 * asking never records. `LAPPI_COLLECT=0` in GitPulse's environment forces
 * recording off whatever the switch says, which `collect_forced_off` reports.
 */
export interface LappiSettings {
  ask_on_ambiguous_commit_type: boolean;
  ask_on_pr_triage: boolean;
  record_caller_data: boolean;
}

export interface StoreStatus {
  dir: string;
  written: number;
  dropped: number;
  stopped: string | null;
  last_error: string | null;
}

export interface LappiView {
  settings: LappiSettings;
  collect_forced_off: boolean;
  socket: string | null;
  socket_available: boolean;
  store: StoreStatus | null;
  transport_supported: boolean;
}

export interface PrTriageDiffFile {
  path: string;
  additions: number;
  deletions: number;
}

export interface PrTriageDiffScope {
  source: string;
  base_ref: string | null;
  head_ref: string | null;
  file_count: number;
  additions: number;
  deletions: number;
  truncated: boolean;
  files: PrTriageDiffFile[];
}

export interface PrTriageCollisionItem {
  path: string;
  worktree_count: number;
  branches: string[];
}

export interface PrTriageCollisionSummary {
  scan_ok: boolean;
  scan_error: string | null;
  overlapping_pr_files: number;
  repo_overlapping_files: number;
  worktrees_involved: number;
  scanned_worktrees: number;
  truncated: boolean;
  items: PrTriageCollisionItem[];
}

export interface PrTriageStackConflictItem {
  pr_number: number;
  ref_name: string;
  overlapping_files: number;
  paths: string[];
}

export interface PrTriageStackConflictSummary {
  scanned_prs: number;
  conflicting_prs: number;
  overlapping_files: number;
  truncated: boolean;
  items: PrTriageStackConflictItem[];
}

export interface PrTriageImpactItem {
  path: string;
  impacted_edges: number;
  impacted_files: number;
  truncated: boolean;
}

export interface PrTriageImpactSummary {
  available: boolean;
  reason: string | null;
  checked_files: number;
  skipped_files: number;
  total_impacted_edges: number;
  total_impacted_files: number;
  items: PrTriageImpactItem[];
}

export interface PrTriageAdvisor {
  enabled: boolean;
  status: string;
  reason: string | null;
  advisory_label: string | null;
  stack_conflict_label?: string | null;
  reviewer_route_label?: string | null;
  backend: string | null;
  latency_ms: number | null;
}

export interface PrTriageReport {
  deterministic_risk: string;
  reasons: string[];
  diff: PrTriageDiffScope;
  collisions: PrTriageCollisionSummary;
  stack_conflicts?: PrTriageStackConflictSummary;
  impact: PrTriageImpactSummary;
  advisor: PrTriageAdvisor;
  generated_at: string;
}

export interface PrTriageBatchItemInput {
  number: number;
  base_ref?: string | null;
  head_ref?: string | null;
  head_oid?: string | null;
}

export type DedupMatchKind =
  | "patch_id"
  | "type1_exact"
  | "type2_structural"
  | "type3_near_clone";

export interface DedupCluster {
  match_kind: DedupMatchKind;
  deterministic: boolean;
  similarity: number;
  canonical_id: string;
  member_ids: string[];
  patch_id?: string;
  fingerprint_hash?: string;
}

export interface PrTriageBatchEntry {
  number: number;
  head_oid: string | null;
  deterministic_risk: string;
  reasons: string[];
  diff_source: string;
  file_count: number;
  additions: number;
  deletions: number;
  overlapping_pr_files: number;
  stack_conflict_prs: number;
  stack_conflict_files: number;
  impact_available: boolean;
  total_impacted_files: number;
  total_impacted_edges: number;
  budget_exhausted: boolean;
  advisor_status: string;
  advisory_label: string | null;
  duplicate_of?: number;
  duplicate_match_kind?: DedupMatchKind;
}

export interface PrTriageBatchReport {
  items: PrTriageBatchEntry[];
  triaged_count: number;
  budget_exhausted: boolean;
  truncated: boolean;
  elapsed_ms: number;
  generated_at: string;
  duplicate_clusters?: DedupCluster[];
}

/** Mirrors `LappiSettings::default` in Rust: all off. */
export const DEFAULT_LAPPI_SETTINGS: LappiSettings = {
  ask_on_ambiguous_commit_type: false,
  ask_on_pr_triage: false,
  record_caller_data: false,
};

const EMPTY: LappiView = {
  settings: DEFAULT_LAPPI_SETTINGS,
  collect_forced_off: false,
  socket: null,
  socket_available: false,
  store: null,
  transport_supported: false,
};

const store = writable<LappiView>(EMPTY);
const triageCacheStore = writable<Record<string, PrTriageBatchEntry>>({});

/** Cache key for per-PR triage summaries, invalidated when `head_oid` changes. */
export function prTriageCacheKey(
  repoPath: string,
  number: number,
  headOid?: string | null,
): string {
  return `${repoPath}#${number}@${(headOid ?? "").trim()}`;
}

/** Maps a deterministic PR risk level to its `gp-chip` `data-tone`. */
export function triageRiskTone(risk: string | null | undefined): string {
  if (risk === "high") return "danger";
  if (risk === "medium") return "warn";
  if (risk === "low") return "ok";
  return "unknown";
}

/** Sort priority for deterministic risk levels (`high` first, `unknown` last). */
export function triageRiskRank(risk: string | null | undefined): number {
  if (risk === "high") return 0;
  if (risk === "medium") return 1;
  if (risk === "low") return 2;
  return 3;
}

/** Caches a batch of local PR triage entries keyed by `(repoPath, number, head_oid)`. */
export function cachePrTriageBatch(
  repoPath: string,
  entries: readonly PrTriageBatchEntry[],
  requestedHeadOids?: ReadonlyMap<number, string>,
): void {
  if (entries.length === 0) return;
  triageCacheStore.update((current) => {
    const next = { ...current };
    for (const entry of entries) {
      const oid = requestedHeadOids?.get(entry.number) ?? entry.head_oid ?? "";
      next[prTriageCacheKey(repoPath, entry.number, oid)] = entry;
      if (entry.head_oid && entry.head_oid !== oid) {
        next[prTriageCacheKey(repoPath, entry.number, entry.head_oid)] = entry;
      }
    }
    return next;
  });
}

/** Caches a single detailed `PrTriageReport` into the shared PR list triage cache. */
export function cachePrTriageReport(
  repoPath: string,
  number: number,
  headOid: string | null | undefined,
  report: PrTriageReport,
): void {
  const entry: PrTriageBatchEntry = {
    number,
    head_oid: headOid ?? null,
    deterministic_risk: report.deterministic_risk,
    reasons: report.reasons,
    diff_source: report.diff.source,
    file_count: report.diff.file_count,
    additions: report.diff.additions,
    deletions: report.diff.deletions,
    overlapping_pr_files: report.collisions.overlapping_pr_files,
    stack_conflict_prs: report.stack_conflicts?.conflicting_prs ?? 0,
    stack_conflict_files: report.stack_conflicts?.overlapping_files ?? 0,
    impact_available: report.impact.available,
    total_impacted_files: report.impact.total_impacted_files,
    total_impacted_edges: report.impact.total_impacted_edges,
    budget_exhausted: false,
    advisor_status: report.advisor.status,
    advisory_label: report.advisor.advisory_label,
  };
  triageCacheStore.update((current) => ({
    ...current,
    [prTriageCacheKey(repoPath, number, headOid)]: entry,
  }));
}

/** Clears cached PR triage summaries (used in tests or repository reset). */
export function clearPrTriageCache(): void {
  triageCacheStore.set({});
}

/** Reads the switches, socket availability, and what recording has done. */
export async function refreshLappi(): Promise<LappiView> {
  if (!isTauri()) return EMPTY;
  const view = await invoke<LappiView>("cmd_lappi_settings");
  store.set(view);
  return view;
}

export async function saveLappi(settings: LappiSettings): Promise<LappiView> {
  if (!isTauri()) {
    store.update((view) => ({ ...view, settings }));
    return { ...EMPTY, settings };
  }
  // Rust saves only what differs from the settings this window was showing.
  const base = get(store).settings;
  const view = await invoke<LappiView>("cmd_lappi_settings_save", { settings, base });
  store.set(view);
  return view;
}

/** Runs deterministic local-first PR triage (with optional local qd advisor). */
export async function runPrTriage(params: {
  repoPath: string;
  prNumber?: number | null;
  baseRef?: string | null;
  headRef?: string | null;
  headOid?: string | null;
  paths?: string[] | null;
}): Promise<PrTriageReport> {
  const headOid = params.headOid?.trim();
  return invoke<PrTriageReport>("cmd_lappi_pr_triage", {
    repoPath: params.repoPath,
    prNumber: params.prNumber ?? null,
    baseRef: params.baseRef ?? null,
    headRef: params.headRef ?? null,
    headOid: headOid ? headOid : null,
    paths: params.paths ?? null,
  });
}

/** Runs budgeted local-first batch PR triage over open PRs (zero network calls). */
export async function runPrTriageBatch(
  repoPath: string,
  prs: readonly PrTriageBatchItemInput[],
): Promise<PrTriageBatchReport> {
  return invoke<PrTriageBatchReport>("cmd_lappi_pr_triage_batch", {
    repoPath,
    prs,
  });
}

/** Extracts unique file paths from an already-loaded unified diff string. */
export function extractPatchPaths(patch: string): string[] {
  const seen = new Set<string>();
  for (const line of patch.split("\n")) {
    const match = /^diff --git a\/.+ b\/(.+)$/.exec(line);
    if (match?.[1]) {
      seen.add(match[1].trim());
    }
  }
  return [...seen];
}

export const lappi: Readable<LappiView> = { subscribe: store.subscribe };
export const prTriageCache: Readable<Record<string, PrTriageBatchEntry>> = {
  subscribe: triageCacheStore.subscribe,
};
