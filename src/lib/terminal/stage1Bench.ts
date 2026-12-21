// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Gated Stage 1 A/B benchmark attach mode parameters.
 *
 * Active ONLY when the Tauri window URL explicitly carries
 * `?stage1BenchSession=<id>` (injected by `build_main_window_with_visibility`
 * solely when `WAYLODE_STAGE1_BENCH_SESSION` is set in the environment).
 * Inactive in all normal user launches.
 */
export interface Stage1BenchParams {
  sessionId: string;
  cols: number | null;
  rows: number | null;
}

function parsePositiveInt(raw: string | null): number | null {
  if (!raw) return null;
  const n = Number(raw);
  if (!Number.isInteger(n) || n <= 0) return null;
  return n;
}

/**
 * Parses Stage 1 benchmark attach parameters from `window.location.search`.
 * Returns `null` when not in gated benchmark mode.
 */
export function parseStage1BenchParams(search: string): Stage1BenchParams | null {
  if (!search) return null;
  const params = new URLSearchParams(search);
  const sessionId = params.get("stage1BenchSession")?.trim() ?? "";
  if (!sessionId) return null;
  return {
    sessionId,
    cols: parsePositiveInt(params.get("cols")),
    rows: parsePositiveInt(params.get("rows")),
  };
}
