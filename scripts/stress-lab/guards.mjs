#!/usr/bin/env node
/**
 * Fail-closed safety guards, macOS telemetry parsers, and empirical pressure-relief
 * calibration helpers for the dedicated Apple Silicon stress lab.
 *
 * The real memory-pressure test (`real-pressure-test.mjs`) MUST call
 * `assertIsolatedMacRunner` before allocating memory or invoking `memory_pressure`.
 * See `docs/LOAD_GOVERNOR.md` ("Verification" / "Not verified") and
 * `docs/MACOS_STRESS_LAB.md`.
 */

import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import os from "node:os";

export const DEFAULT_RUNNER_MARKER = "/etc/waylode-stress-lab-runner";
export const REQUIRED_CONSENT_VALUE = "isolated-runner";
export const DEFAULT_FREEZE_CAP_SECS = 600;
export const CADENCE_SECS = 2;

export const CURRENT_RELIEF_DEFAULTS = Object.freeze({
  SEVERE_SAMPLES: 30,
  SWAP_RISE_BYTES: 256 * 1024 * 1024,
  SEGMENT_RISE_POINTS: 1.0,
  FLAT_SAMPLES: 15,
  FREEZE_CAP_SECS: DEFAULT_FREEZE_CAP_SECS,
});

const INTERACTIVE_DEV_TERMINALS = new Set([
  "Apple_Terminal",
  "iTerm.app",
  "vscode",
  "WarpTerminal",
  "cursor",
  "zed",
  "Ghostty",
  "WezTerm",
]);

/**
 * Default live check for `memguard` on macOS.
 * Returns `true` if `memguard` is running or if the probe fails (fail-closed).
 */
export function isMemguardRunning() {
  try {
    execFileSync("pgrep", ["-x", "memguard"], { stdio: "ignore", timeout: 5000 });
    return true;
  } catch (error) {
    // pgrep exits 1 when no matching processes exist. Any other error fails closed.
    if (error && typeof error === "object" && "status" in error && error.status === 1) {
      return false;
    }
    return true;
  }
}

/**
 * Refuses to proceed unless we are unambiguously on the dedicated, isolated
 * macOS stress-lab runner with explicit consent and no live `memguard`.
 *
 * @param {object} [opts]
 * @param {string} [opts.platform]
 * @param {Record<string, string | undefined>} [opts.env]
 * @param {(p: string) => boolean} [opts.fsExists]
 * @param {() => boolean} [opts.pgrepMemguard]
 * @param {string} [opts.hostname]
 * @returns {{ ok: true, markerPath: string, runnerHost: string }}
 */
export function assertIsolatedMacRunner(opts = {}) {
  const platform = opts.platform ?? process.platform;
  const env = opts.env ?? process.env;
  const fsExists = opts.fsExists ?? existsSync;
  const pgrepMemguard = opts.pgrepMemguard ?? isMemguardRunning;
  const hostname = opts.hostname ?? os.hostname();

  if (platform !== "darwin") {
    throw new Error(
      `REFUSED: real macOS memory-pressure test requires darwin (got ${platform}).`,
    );
  }

  if (env.WAYLODE_STRESS_LAB_CONSENT !== REQUIRED_CONSENT_VALUE) {
    throw new Error(
      `REFUSED: missing explicit consent. Set WAYLODE_STRESS_LAB_CONSENT=${REQUIRED_CONSENT_VALUE} on the isolated runner only.`,
    );
  }

  const markerPath = env.WAYLODE_STRESS_LAB_MARKER || DEFAULT_RUNNER_MARKER;
  if (!fsExists(markerPath)) {
    throw new Error(
      `REFUSED: isolated runner marker ${markerPath} not found. Provision the dedicated runner with scripts/stress-lab/setup-macos-runner.sh first.`,
    );
  }

  if (env.TERM_PROGRAM && INTERACTIVE_DEV_TERMINALS.has(env.TERM_PROGRAM)) {
    throw new Error(
      `REFUSED: interactive developer terminal detected (TERM_PROGRAM=${env.TERM_PROGRAM}). Real OOM tests must never run on a developer workstation.`,
    );
  }

  if (env.SSH_TTY && env.GITHUB_ACTIONS !== "true" && env.WAYLODE_STRESS_LAB_ALLOW_LOCAL_SSH !== "1") {
    throw new Error(
      "REFUSED: interactive SSH TTY outside GitHub Actions detected. Run via .github/workflows/stress-soak.yml or set WAYLODE_STRESS_LAB_ALLOW_LOCAL_SSH=1 on the isolated runner.",
    );
  }

  if (pgrepMemguard()) {
    throw new Error(
      "REFUSED: live memguard process detected (or pgrep failed). Real memory-pressure tests are forbidden while memguard is active (docs/LOAD_GOVERNOR.md).",
    );
  }

  return { ok: true, markerPath, runnerHost: hostname };
}

/**
 * Parses `vm_stat` output on macOS into page counts and byte totals.
 * @param {string} output
 */
export function parseVmStat(output) {
  const pageSizeMatch = /page size of (\d+) bytes/i.exec(output);
  const pageSize = pageSizeMatch ? Number(pageSizeMatch[1]) : 16384;

  /** @type {Record<string, number>} */
  const counts = {};
  for (const line of output.split(/\r?\n/)) {
    const m = /^"?([^":]+)"?:\s+(\d+)\.?$/.exec(line.trim());
    if (m) {
      counts[m[1].trim().toLowerCase()] = Number(m[2]);
    }
  }

  const pages = (key) => counts[key] ?? 0;
  const compressorPages = pages("pages occupied by compressor");
  const storedInCompressor = pages("pages stored in compressor");
  const freePages = pages("pages free");
  const activePages = pages("pages active");
  const inactivePages = pages("pages inactive");
  const wiredPages = pages("pages wired down");
  const swapins = pages("swapins");
  const swapouts = pages("swapouts");

  return {
    pageSize,
    freeBytes: freePages * pageSize,
    activeBytes: activePages * pageSize,
    inactiveBytes: inactivePages * pageSize,
    wiredBytes: wiredPages * pageSize,
    compressorOccupiedBytes: compressorPages * pageSize,
    compressorStoredBytes: storedInCompressor * pageSize,
    swapins,
    swapouts,
  };
}

/**
 * Parses `sysctl vm.swapusage` output on macOS.
 * Example: `vm.swapusage: total = 4096.00M  used = 1024.50M  free = 3071.50M  (encrypted)`
 * @param {string} output
 */
export function parseSwapUsage(output) {
  const parseField = (label) => {
    const m = new RegExp(`${label}\\s*=\\s*([0-9.]+)([KMGTP])`, "i").exec(output);
    if (!m) return 0;
    const val = Number(m[1]);
    const unit = m[2].toUpperCase();
    const mult =
      unit === "K"
        ? 1024
        : unit === "M"
          ? 1024 ** 2
          : unit === "G"
            ? 1024 ** 3
            : unit === "T"
              ? 1024 ** 4
              : 1024 ** 5;
    return Math.round(val * mult);
  };
  return {
    totalBytes: parseField("total"),
    usedBytes: parseField("used"),
    freeBytes: parseField("free"),
    encrypted: /\(encrypted\)/i.test(output),
  };
}

/**
 * Nearest-rank percentile of a numeric array (`q` in `[0, 1]`).
 * @param {number[]} values
 * @param {number} q
 * @returns {number | null}
 */
export function percentile(values, q) {
  if (!values || values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const rank = Math.round((sorted.length - 1) * q);
  return sorted[Math.min(Math.max(rank, 0), sorted.length - 1)];
}

/**
 * Summarizes a stress or pressure-relief JSONL trace.
 *
 * Each sample object may include:
 * - `t_sec`: monotonic seconds since start
 * - `swap_used_bytes`: number
 * - `compressor_segment_pct`: number (0..100)
 * - `ui_stall_ms`: number (optional)
 * - `lease_wait_ms`: number (optional)
 * - `pressure_level`: "normal" | "warn" | "critical"
 * - `tier`: "calm" | "elevated" | "severe"
 * - `rung_a_slowed`: number
 * - `rung_b_frozen`: number
 *
 * @param {Array<Record<string, any>>} samples
 * @param {{ freezeCapSecs?: number }} [opts]
 */
export function summarizeTrace(samples, opts = {}) {
  const freezeCapSecs = opts.freezeCapSecs ?? DEFAULT_FREEZE_CAP_SECS;
  const uiStalls = samples
    .map((s) => s.ui_stall_ms)
    .filter((v) => typeof v === "number" && Number.isFinite(v));
  const leaseWaits = samples
    .map((s) => s.lease_wait_ms)
    .filter((v) => typeof v === "number" && Number.isFinite(v));
  const swapUsed = samples
    .map((s) => s.swap_used_bytes)
    .filter((v) => typeof v === "number" && Number.isFinite(v));
  const compPct = samples
    .map((s) => s.compressor_segment_pct)
    .filter((v) => typeof v === "number" && Number.isFinite(v));

  const peakSwapBytes = swapUsed.length ? Math.max(...swapUsed) : 0;
  const peakCompressorSegmentPct = compPct.length ? Math.max(...compPct) : 0;
  const maxRungASlowed = samples.reduce((m, s) => Math.max(m, Number(s.rung_a_slowed ?? 0)), 0);
  const maxRungBFrozen = samples.reduce((m, s) => Math.max(m, Number(s.rung_b_frozen ?? 0)), 0);

  // Measure SIGSTOP pressure-relief latency: time from first Rung B freeze
  // sample until the first subsequent sample where pressure drops below
  // critical/severe or Rung B unfreezes after recovery.
  const firstFreezeIdx = samples.findIndex((s) => Number(s.rung_b_frozen ?? 0) > 0);
  let reliefLatencySecs = null;
  let recoveredWithinFreezeCap = null;
  if (firstFreezeIdx >= 0) {
    const freezeStartSec = Number(samples[firstFreezeIdx].t_sec ?? firstFreezeIdx * CADENCE_SECS);
    const recoveryIdx = samples.findIndex((s, idx) => {
      if (idx <= firstFreezeIdx) return false;
      const tier = String(s.tier ?? "").toLowerCase();
      const level = String(s.pressure_level ?? "").toLowerCase();
      return (tier !== "severe" && level !== "critical") || Number(s.rung_b_frozen ?? 0) === 0;
    });
    if (recoveryIdx > firstFreezeIdx) {
      const recoverySec = Number(samples[recoveryIdx].t_sec ?? recoveryIdx * CADENCE_SECS);
      reliefLatencySecs = Math.max(0, Number((recoverySec - freezeStartSec).toFixed(2)));
      recoveredWithinFreezeCap = reliefLatencySecs <= freezeCapSecs;
    } else {
      recoveredWithinFreezeCap = false;
    }
  }

  return {
    sampleCount: samples.length,
    uiStallMs: {
      p50: percentile(uiStalls, 0.5),
      p95: percentile(uiStalls, 0.95),
      max: uiStalls.length ? Math.max(...uiStalls) : null,
    },
    leaseWaitMs: {
      p50: percentile(leaseWaits, 0.5),
      p95: percentile(leaseWaits, 0.95),
      max: leaseWaits.length ? Math.max(...leaseWaits) : null,
    },
    peakSwapBytes,
    peakCompressorSegmentPct,
    maxRungASlowed,
    maxRungBFrozen,
    sigstopTriggered: firstFreezeIdx >= 0,
    reliefLatencySecs,
    freezeCapSecs,
    recoveredWithinFreezeCap,
  };
}

/**
 * Computes empirically calibrated relief threshold recommendations from a real
 * pressure-relief trace while clamping to safe operating bounds.
 *
 * @param {Array<Record<string, any>>} samples
 */
export function calibrateReliefThresholds(samples) {
  const severeSamples = samples.filter(
    (s) =>
      String(s.tier ?? "").toLowerCase() === "severe" ||
      String(s.pressure_level ?? "").toLowerCase() === "critical",
  );
  if (severeSamples.length < 10) {
    return {
      sufficientData: false,
      reason: `Need at least 10 severe/critical samples to calibrate thresholds (observed ${severeSamples.length}).`,
      current: CURRENT_RELIEF_DEFAULTS,
      recommended: null,
      evidence: { severeSampleCount: severeSamples.length },
    };
  }

  const swapDeltas = [];
  const segDeltas = [];
  for (let i = 1; i < severeSamples.length; i += 1) {
    const prev = severeSamples[i - 1];
    const curr = severeSamples[i];
    if (typeof prev.swap_used_bytes === "number" && typeof curr.swap_used_bytes === "number") {
      const d = curr.swap_used_bytes - prev.swap_used_bytes;
      if (d > 0) swapDeltas.push(d);
    }
    if (
      typeof prev.compressor_segment_pct === "number" &&
      typeof curr.compressor_segment_pct === "number"
    ) {
      const d = curr.compressor_segment_pct - prev.compressor_segment_pct;
      if (d > 0) segDeltas.push(d);
    }
  }

  // Estimate swap rise over a 30-sample window from median per-sample positive rise.
  const medSwapStep = percentile(swapDeltas, 0.5) ?? 8 * 1024 * 1024;
  const rawSwapRise = Math.round((medSwapStep * 15) / (16 * 1024 * 1024)) * (16 * 1024 * 1024);
  const swapRiseBytes = Math.min(Math.max(rawSwapRise, 64 * 1024 * 1024), 1024 * 1024 * 1024);

  const medSegStep = percentile(segDeltas, 0.5) ?? 0.2;
  const segmentRisePoints = Number(
    Math.min(Math.max(medSegStep * 5, 0.5), 5.0).toFixed(2),
  );

  // If pressure escalated quickly (high segment rise), shorten SEVERE_SAMPLES;
  // otherwise keep 30 samples (60 s).
  const severeSampleRecommendation =
    segmentRisePoints >= 2.0 ? 20 : segmentRisePoints >= 1.5 ? 25 : 30;
  const flatSamplesRecommendation = 15;

  return {
    sufficientData: true,
    current: CURRENT_RELIEF_DEFAULTS,
    recommended: {
      SEVERE_SAMPLES: severeSampleRecommendation,
      SWAP_RISE_BYTES: swapRiseBytes,
      SEGMENT_RISE_POINTS: segmentRisePoints,
      FLAT_SAMPLES: flatSamplesRecommendation,
      FREEZE_CAP_SECS: DEFAULT_FREEZE_CAP_SECS,
    },
    evidence: {
      severeSampleCount: severeSamples.length,
      positiveSwapSteps: swapDeltas.length,
      positiveSegmentSteps: segDeltas.length,
      medianSwapStepBytes: medSwapStep,
      medianSegmentStepPoints: medSegStep,
    },
  };
}
