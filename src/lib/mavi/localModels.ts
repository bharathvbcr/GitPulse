// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Discovers local completion-capable models via `cmd_local_scan` for Manvi
 * local threads in Mavi's new-thread picker, `&` trigger menu, and live model
 * switcher.
 */
import type { ScanModel, ScanResult } from "../ai/scan";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

export interface LocalModelEntry {
  readonly id: string;
  readonly label: string | null;
}

export interface LocalModelScanOutcome {
  readonly models: readonly LocalModelEntry[];
  readonly error: string | null;
}

let cachedModels: readonly LocalModelEntry[] | null = null;
let inflight: Promise<LocalModelScanOutcome> | null = null;

/** Models a chat session can run on, excluding pure embedding models when known. */
export function isUsableLocalModel(model: ScanModel): boolean {
  return !model.capabilities_known || model.supports_completion;
}

/** Extracts deduplicated, completion-capable model entries from a `ScanResult`. */
export function extractLocalModels(scan: ScanResult | null | undefined): LocalModelEntry[] {
  if (!scan?.servers?.length) return [];
  const seen = new Set<string>();
  const out: LocalModelEntry[] = [];
  for (const server of scan.servers) {
    for (const model of server.models ?? []) {
      const id = model.id?.trim();
      if (!id || seen.has(id) || !isUsableLocalModel(model)) continue;
      seen.add(id);
      out.push({ id, label: null });
    }
  }
  return out;
}

/** Returns any previously discovered local models without triggering a scan. */
export function peekLocalModels(): readonly LocalModelEntry[] {
  return cachedModels ?? [];
}

/** Resets cached scan state (primarily for tests). */
export function resetLocalModelsCache(): void {
  cachedModels = null;
  inflight = null;
}

/**
 * Runs `cmd_local_scan` (unless cached and `force` is false) and returns the
 * deduplicated list of usable local models. In non-Tauri environments (e.g.
 * browser preview / Vitest without Tauri), returns an empty list with no error.
 */
export async function loadLocalModels(force = false): Promise<LocalModelScanOutcome> {
  if (!force && cachedModels !== null) {
    return { models: cachedModels, error: null };
  }
  if (!isTauri()) {
    cachedModels = [];
    return { models: [], error: null };
  }
  if (!force && inflight) return inflight;

  const run = invoke<ScanResult>("cmd_local_scan")
    .then((scan) => {
      const models = extractLocalModels(scan);
      cachedModels = models;
      return { models, error: null };
    })
    .catch((err: unknown) => {
      const message = err instanceof Error ? err.message : String(err);
      return { models: cachedModels ?? [], error: message };
    })
    .finally(() => {
      if (inflight === run) inflight = null;
    });

  inflight = run;
  return run;
}
