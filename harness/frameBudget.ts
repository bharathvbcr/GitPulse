// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The longest one frame of the devmap stress pass may take. */
export interface FrameBudget {
  ms: number;
  /** How the check row names the budget it held the frame to. */
  label: string;
}

/**
 * 500 ms is the claim. A page the gate runs with `render=software` (which
 * scripts/browser-regressions.mjs adds when the Linux webview has no GPU,
 * `LIBGL_ALWAYS_SOFTWARE=1`, as on the CI runners) draws every link on the
 * CPU: there the densest row, 50,000 links at 1440 px, measured 508 to 672 ms
 * in CI, where every other engine's stored run stayed under 400 ms. It is held to
 * 1,000 ms, and its row says so, so a software pass never reads as the claim.
 */
export function stressFrameBudget(search: string): FrameBudget {
  return new URLSearchParams(search).get("render") === "software"
    ? { ms: 1000, label: "1000 ms (software rendering)" }
    : { ms: 500, label: "500 ms" };
}
