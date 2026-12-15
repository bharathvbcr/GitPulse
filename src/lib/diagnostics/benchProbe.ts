/**
 * Opt-in `--bench-probe` frontend timestamp hooks.
 *
 * Disabled by default: the backend injects `window.__WAYLODE_BENCH_PROBE__ = true`
 * ONLY when Waylode is launched with `--bench-probe`. In normal production runs
 * every function here returns immediately with zero IPC calls, zero timers, and
 * zero allocations.
 */
import { invoke } from "../ipc/invoke";

export type BenchProbeEvent =
  | "cold_start_mounted"
  | "graph_first_paint"
  | "scroll_raf_cadence"
  | "status_refresh";

declare global {
  interface Window {
    __WAYLODE_BENCH_PROBE__?: boolean;
  }
}

let graphFirstPaintRecorded = false;
let lastScrollFrameMs: number | null = null;
let scrollDeltasMs: number[] = [];

/** Returns true only when launched with `--bench-probe`. */
export function isBenchProbeEnabled(): boolean {
  return typeof window !== "undefined" && window.__WAYLODE_BENCH_PROBE__ === true;
}

/** Emits a structured probe event to the Rust backend when enabled. */
export function emitBenchProbe(
  event: BenchProbeEvent,
  meta?: Record<string, unknown>,
): void {
  if (!isBenchProbeEnabled()) return;
  const clientMonotonicMs = typeof performance !== "undefined" ? performance.now() : null;
  void invoke("cmd_bench_probe_event", {
    event,
    clientMonotonicMs,
    meta: meta ?? null,
  }).catch(() => {
    // Never disturb app execution if the probe sink is unavailable.
  });
}

/** Emits `cold_start_mounted` after Svelte mounts and the first frame paints. */
export function markColdStartMounted(): void {
  if (!isBenchProbeEnabled()) return;
  if (typeof requestAnimationFrame === "function") {
    requestAnimationFrame(() => {
      emitBenchProbe("cold_start_mounted");
    });
  } else {
    emitBenchProbe("cold_start_mounted");
  }
}

/** Emits `graph_first_paint` once when the commit graph renders non-empty rows. */
export function markGraphFirstPaint(rowCount: number): void {
  if (!isBenchProbeEnabled() || graphFirstPaintRecorded || rowCount <= 0) return;
  graphFirstPaintRecorded = true;
  emitBenchProbe("graph_first_paint", { rowCount });
}

/** Records a scroll animation frame timestamp and emits cadence metrics per burst. */
export function recordScrollRafFrame(frameTsMs?: number): void {
  if (!isBenchProbeEnabled()) return;
  const now = frameTsMs ?? (typeof performance !== "undefined" ? performance.now() : Date.now());
  if (lastScrollFrameMs !== null) {
    const delta = now - lastScrollFrameMs;
    if (delta > 0 && delta < 500) {
      scrollDeltasMs.push(delta);
    } else if (delta >= 500) {
      scrollDeltasMs = [];
    }
  }
  lastScrollFrameMs = now;
  if (scrollDeltasMs.length >= 30) {
    const sorted = [...scrollDeltasMs].sort((a, b) => a - b);
    const meanMs = sorted.reduce((a, b) => a + b, 0) / sorted.length;
    const p50Ms = sorted[Math.floor(sorted.length * 0.5)] ?? meanMs;
    const p95Ms = sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))] ?? meanMs;
    const fps = meanMs > 0 ? 1000 / meanMs : 0;
    scrollDeltasMs = [];
    emitBenchProbe("scroll_raf_cadence", {
      frames: sorted.length,
      meanMs: Number(meanMs.toFixed(3)),
      p50Ms: Number(p50Ms.toFixed(3)),
      p95Ms: Number(p95Ms.toFixed(3)),
      fps: Number(fps.toFixed(2)),
    });
  }
}

/** Emits `status_refresh` when a `cmd_get_status` poll completes. */
export function markStatusRefresh(durationMs: number, fileCount: number): void {
  if (!isBenchProbeEnabled()) return;
  emitBenchProbe("status_refresh", {
    durationMs: Number(durationMs.toFixed(3)),
    fileCount,
  });
}

/** Test-only reset for module-level probe state. */
export function resetBenchProbeStateForTests(): void {
  graphFirstPaintRecorded = false;
  lastScrollFrameMs = null;
  scrollDeltasMs = [];
}
