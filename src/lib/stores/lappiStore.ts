// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable, type Readable } from "svelte/store";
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
  backend: string | null;
  latency_ms: number | null;
}

export interface PrTriageReport {
  deterministic_risk: string;
  reasons: string[];
  diff: PrTriageDiffScope;
  collisions: PrTriageCollisionSummary;
  impact: PrTriageImpactSummary;
  advisor: PrTriageAdvisor;
  generated_at: string;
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
  const view = await invoke<LappiView>("cmd_lappi_settings_save", { settings });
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
  return invoke<PrTriageReport>("cmd_lappi_pr_triage", {
    repoPath: params.repoPath,
    prNumber: params.prNumber ?? null,
    baseRef: params.baseRef ?? null,
    headRef: params.headRef ?? null,
    headOid: params.headOid ?? null,
    paths: params.paths ?? null,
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
