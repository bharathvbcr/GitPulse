#!/usr/bin/env node
/**
 * Runs `harness/terminal-switch.html` in headless Chrome or in the system
 * WKWebView and prints, per arm, how long a hidden WebGL terminal takes to
 * draw again when it is shown: with its context held through the hide
 * ("held", what `gpuRenderer.ts` does for 5 minutes) and with it released and
 * created again ("fresh", the hold at 0 ms). It also prints what held
 * contexts occupy.
 *
 *   node scripts/terminal-switch-bench.mjs <chrome|webkit> [trialsPerArm] [deadlineSeconds] \
 *        [--panes <1..8>] [--out <report.json>] \
 *        [--footprint [--footprint-pid <pid>] | --footprint-held <file> --footprint-fresh <file>]
 *
 * The arms alternate A B B A. Read the min, median, IQR and MAD, and repeat
 * the run: one run is one sample of the host's noise. Run it from the checkout
 * to measure (Vite serves from the working directory). WKWebView draws at the
 * display's ratio (2 on a Retina panel); headless Chrome draws at 1 unless
 * `SWITCH_CHROME_ARGS=--force-device-scale-factor=2` is set.
 */
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseFootprint } from "./footprint-summary.mjs";
import { runHarnessPage } from "./harness-page-runner.mjs";

const PAGE = "/harness/terminal-switch.html";
const GRAPHICS_CATEGORY = "Owned physical footprint (unmapped) (graphics)";

/** @param {number[]} values */
const sorted = (values) => [...values].sort((a, b) => a - b);
/** @param {number[]} values @param {number} q */
const quantile = (values, q) => {
  const list = sorted(values);
  return list[Math.min(list.length - 1, Math.floor(q * list.length))];
};
/** @param {number[]} list @param {number} p */
const interpolated = (list, p) => {
  if (list.length === 1) return list[0];
  const pos = (list.length - 1) * p;
  const lo = Math.floor(pos);
  const hi = Math.ceil(pos);
  return lo === hi ? list[lo] : list[lo] + (list[hi] - list[lo]) * (pos - lo);
};
/** @param {number[]} values */
function dispersion(values) {
  const list = sorted(values.filter((v) => typeof v === "number" && Number.isFinite(v)));
  if (!list.length) return null;
  const med = interpolated(list, 0.5);
  const iqrVal = interpolated(list, 0.75) - interpolated(list, 0.25);
  const devs = sorted(list.map((v) => Math.abs(v - med)));
  const madVal = interpolated(devs, 0.5);
  return {
    n: list.length,
    min: list[0],
    median: med,
    p90: quantile(list, 0.9),
    max: list[list.length - 1],
    iqr: iqrVal,
    mad: madVal,
  };
}
/** @param {number} ms */
const fmt = (ms) => ms.toFixed(1);
/** @param {number} bytes */
const mib = (bytes) => `${(bytes / 1048576).toFixed(1)} MiB`;
/** @param {number | null} bytes */
const signedMib = (bytes) => (bytes === null ? "absent" : `${bytes >= 0 ? "+" : ""}${(bytes / 1048576).toFixed(1)} MiB`);

/**
 * Computes GPU and process `phys_footprint` deltas (`held - fresh`) from two
 * `parseFootprint` summaries (`scripts/footprint-summary.mjs`, reused by
 * `scripts/memory-footprint.mjs`).
 * @param {ReturnType<typeof parseFootprint>} held
 * @param {ReturnType<typeof parseFootprint>} fresh
 */
export function computeFootprintDelta(held, fresh) {
  /** @param {number | null} a @param {number | null} b */
  const diff = (a, b) => (a !== null && b !== null ? a - b : null);
  const heldGraphics = held.categories[GRAPHICS_CATEGORY]?.dirtyBytes ?? null;
  const freshGraphics = fresh.categories[GRAPHICS_CATEGORY]?.dirtyBytes ?? null;
  return {
    held: {
      physFootprintBytes: held.physFootprintBytes,
      physFootprintPeakBytes: held.physFootprintPeakBytes,
      graphicsDirtyBytes: heldGraphics,
    },
    fresh: {
      physFootprintBytes: fresh.physFootprintBytes,
      physFootprintPeakBytes: fresh.physFootprintPeakBytes,
      graphicsDirtyBytes: freshGraphics,
    },
    delta: {
      physFootprintBytes: diff(held.physFootprintBytes, fresh.physFootprintBytes),
      physFootprintPeakBytes: diff(held.physFootprintPeakBytes, fresh.physFootprintPeakBytes),
      graphicsDirtyBytes: diff(heldGraphics, freshGraphics),
    },
  };
}

/**
 * Parses positional `<engine> [trials] [seconds]` and optional `--flag` options.
 * @param {string[]} argv
 */
export function parseCliArgs(argv) {
  /** @type {string[]} */
  const positional = [];
  let panes = 1;
  /** @type {string | null} */
  let out = null;
  let footprint = false;
  /** @type {number | null} */
  let footprintPid = null;
  /** @type {string | null} */
  let footprintHeld = null;
  /** @type {string | null} */
  let footprintFresh = null;

  for (let i = 0; i < argv.length; i += 1) {
    const token = argv[i];
    if (token === "--panes") {
      const value = Number(argv[++i]);
      if (!Number.isInteger(value) || value < 1 || value > 8) {
        throw new Error(`--panes must be an integer between 1 and 8, got ${argv[i]}`);
      }
      panes = value;
    } else if (token === "--out") {
      const value = argv[++i];
      if (!value) throw new Error("--out requires a file path");
      out = value;
    } else if (token === "--footprint") {
      footprint = true;
    } else if (token === "--footprint-pid") {
      const value = Number(argv[++i]);
      if (!Number.isInteger(value) || value <= 1) throw new Error("--footprint-pid must be a valid process id");
      footprint = true;
      footprintPid = value;
    } else if (token === "--footprint-held") {
      const value = argv[++i];
      if (!value) throw new Error("--footprint-held requires a file path");
      footprint = true;
      footprintHeld = value;
    } else if (token === "--footprint-fresh") {
      const value = argv[++i];
      if (!value) throw new Error("--footprint-fresh requires a file path");
      footprint = true;
      footprintFresh = value;
    } else if (token.startsWith("--")) {
      throw new Error(`unknown option ${token}`);
    } else {
      positional.push(token);
    }
  }
  const [engine = "chrome", trials = "15", seconds = "300"] = positional;
  return {
    engine: /** @type {"chrome" | "webkit"} */ (engine),
    trials: Number(trials),
    seconds: Number(seconds),
    panes,
    out,
    footprint,
    footprintPid,
    footprintHeld,
    footprintFresh,
  };
}

/**
 * Structured summary of trial order/dispersion statistics, paired `firstDrawMs`
 * and `frameMs` presentation deltas, GPU buffer memory, and optional macOS
 * `phys_footprint` delta.
 * @param {any[]} rows
 * @param {{ footprintDelta?: ReturnType<typeof computeFootprintDelta> | null }} [options]
 */
export function summarizeReport(rows, options = {}) {
  const trials = rows.filter((row) => row.kind === "trial");
  const hasFit = trials.some((row) => typeof row.fitMs === "number");
  const metricNames = hasFit ? ["syncMs", "fitMs", "firstDrawMs", "frameMs"] : ["syncMs", "firstDrawMs", "frameMs"];
  /** @type {Record<string, Record<string, ReturnType<typeof dispersion>>>} */
  const metrics = {};
  for (const metric of metricNames) {
    metrics[metric] = {};
    for (const arm of ["held", "fresh"]) {
      const values = trials.filter((row) => row.arm === arm).map((row) => row[metric]).filter((v) => typeof v === "number" && Number.isFinite(v));
      if (values.length) metrics[metric][arm] = dispersion(values);
    }
  }

  const byIndex = sorted(trials.map((row) => row.index)).map((index) => trials.find((row) => row.index === index));
  let firstDrawFreshSlower = 0;
  let frameFreshSlower = 0;
  let pairs = 0;
  /** @type {number[]} */
  const firstDrawGaps = [];
  /** @type {number[]} */
  const frameGaps = [];
  for (let at = 0; at + 1 < byIndex.length; at += 2) {
    const [a, b] = [byIndex[at], byIndex[at + 1]];
    if (!a || !b || a.arm === b.arm) continue;
    const held = a.arm === "held" ? a : b;
    const fresh = a.arm === "held" ? b : a;
    pairs += 1;
    const drawGap = fresh.firstDrawMs - held.firstDrawMs;
    const frameGap = fresh.frameMs - held.frameMs;
    firstDrawGaps.push(drawGap);
    frameGaps.push(frameGap);
    if (fresh.firstDrawMs > held.firstDrawMs) firstDrawFreshSlower += 1;
    if (fresh.frameMs > held.frameMs) frameFreshSlower += 1;
  }

  const memory = rows.filter((row) => row.kind === "memory");
  return {
    panes: memory[0]?.panes ?? trials[0]?.panes ?? 1,
    metrics,
    pairs: {
      count: pairs,
      firstDrawFreshSlower,
      firstDrawGapMs: dispersion(firstDrawGaps),
      frameFreshSlower,
      frameGapMs: dispersion(frameGaps),
    },
    memory,
    footprintDelta: options.footprintDelta ?? null,
  };
}

/**
 * One line per arm and metric, then the paired comparisons (firstDraw and frame
 * presentation), dispersion, and GPU / phys_footprint summaries.
 * A pair is a held trial and the fresh trial next to it in the A B B A order,
 * so the two share the host's state at that moment.
 * @param {any[]} rows
 * @param {{ footprintDelta?: ReturnType<typeof computeFootprintDelta> | null }} [options]
 */
export function summarize(rows, options = {}) {
  const trials = rows.filter((row) => row.kind === "trial");
  const lines = [];
  const hasFit = trials.some((row) => typeof row.fitMs === "number");
  const metricNames = hasFit ? ["syncMs", "fitMs", "firstDrawMs", "frameMs"] : ["syncMs", "firstDrawMs", "frameMs"];
  for (const metric of metricNames) {
    for (const arm of ["held", "fresh"]) {
      const values = trials.filter((row) => row.arm === arm).map((row) => row[metric]).filter((v) => typeof v === "number" && Number.isFinite(v));
      if (!values.length) continue;
      const stats = dispersion(values);
      lines.push(`${metric.padEnd(12)} ${arm.padEnd(6)} n=${values.length} min=${fmt(quantile(values, 0))} med=${fmt(quantile(values, 0.5))} p90=${fmt(quantile(values, 0.9))} max=${fmt(quantile(values, 1))}`);
      if (stats && (hasFit || trials.some((row) => (row.panes ?? 1) > 1))) {
        lines.push(`dispersion   ${metric.padEnd(12)} ${arm.padEnd(6)} med=${fmt(stats.median)} iqr=${fmt(stats.iqr)} mad=${fmt(stats.mad)}`);
      }
    }
  }
  const byIndex = sorted(trials.map((row) => row.index)).map((index) => trials.find((row) => row.index === index));
  let freshSlower = 0;
  let frameFreshSlower = 0;
  let pairs = 0;
  /** @type {number[]} */
  const gaps = [];
  /** @type {number[]} */
  const frameGaps = [];
  for (let at = 0; at + 1 < byIndex.length; at += 2) {
    const [a, b] = [byIndex[at], byIndex[at + 1]];
    if (!a || !b || a.arm === b.arm) continue;
    const held = a.arm === "held" ? a : b;
    const fresh = a.arm === "held" ? b : a;
    pairs += 1;
    gaps.push(fresh.firstDrawMs - held.firstDrawMs);
    frameGaps.push(fresh.frameMs - held.frameMs);
    if (fresh.firstDrawMs > held.firstDrawMs) freshSlower += 1;
    if (fresh.frameMs > held.frameMs) frameFreshSlower += 1;
  }
  if (pairs) {
    lines.push(`pairs        fresh slower in ${freshSlower}/${pairs}, firstDraw gap min=${fmt(quantile(gaps, 0))} med=${fmt(quantile(gaps, 0.5))} max=${fmt(quantile(gaps, 1))} ms`);
    const frameStats = dispersion(frameGaps);
    if (frameStats) {
      lines.push(`framePairs   fresh slower in ${frameFreshSlower}/${pairs}, frameMs gap min=${fmt(frameStats.min)} med=${fmt(frameStats.median)} iqr=${fmt(frameStats.iqr)} mad=${fmt(frameStats.mad)} max=${fmt(frameStats.max)} ms`);
    }
  }
  for (const row of rows.filter((row) => row.kind === "memory")) {
    const paneSuffix = row.panes && row.panes > 1 ? ` panes=${row.panes} heldContexts=${row.heldContexts ?? row.panes}` : "";
    lines.push(`footprint    dpr=${row.dpr} ${row.cols}x${row.rows}${paneSuffix} drawingBuffer=${mib(row.drawingBufferBytes)} atlas=${row.atlasPages} page(s) ${row.atlasPageSizes} = ${mib(row.atlasBytes)} maxTexture=${row.maxTextureSize} maxPages=${row.maxAtlasPages}`);
  }
  if (options.footprintDelta) {
    const { delta } = options.footprintDelta;
    lines.push(`physFootprint held-fresh phys_footprint=${signedMib(delta.physFootprintBytes)} peak=${signedMib(delta.physFootprintPeakBytes)} graphics=${signedMib(delta.graphicsDirtyBytes)}`);
  }
  return lines;
}

/**
 * Captures `footprint -v -p <pid>` on macOS and parses it via `parseFootprint`.
 * @param {number} pid
 */
function captureMacFootprint(pid) {
  const output = execFileSync("footprint", ["-v", "-p", String(pid)], { encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
  return parseFootprint(output);
}

async function main() {
  const parsed = parseCliArgs(process.argv.slice(2));
  const query = `trials=${parsed.trials}&panes=${parsed.panes}`;
  const { results, errors, rows } = await runHarnessPage({
    engine: parsed.engine,
    page: PAGE,
    query,
    deadlineSeconds: parsed.seconds,
    chromeArgs: (process.env.SWITCH_CHROME_ARGS ?? "").split(" ").filter(Boolean),
  });

  /** @type {ReturnType<typeof computeFootprintDelta> | null} */
  let footprintDelta = null;
  /** @type {string | null} */
  let footprintNote = null;
  if (parsed.footprintHeld && parsed.footprintFresh) {
    footprintDelta = computeFootprintDelta(
      parseFootprint(readFileSync(parsed.footprintHeld, "utf8")),
      parseFootprint(readFileSync(parsed.footprintFresh, "utf8")),
    );
  } else if (parsed.footprint) {
    if (process.platform !== "darwin") {
      footprintNote = "macOS footprint capture unavailable on non-darwin host";
    } else if (parsed.footprintPid) {
      const sample = captureMacFootprint(parsed.footprintPid);
      footprintDelta = computeFootprintDelta(sample, sample);
      footprintNote = `single live snapshot of pid ${parsed.footprintPid}; pass --footprint-held and --footprint-fresh for two-arm phys_footprint deltas`;
    } else {
      footprintNote = "pass --footprint-held <file> --footprint-fresh <file> (or --footprint-pid <pid> on macOS) to record phys_footprint deltas";
    }
  }

  const failed = results.filter((check) => !check.pass);
  const report = {
    engine: parsed.engine,
    panes: parsed.panes,
    trialsPerArm: parsed.trials,
    checks: results.length,
    failed,
    errors,
    summary: summarizeReport(rows, { footprintDelta }),
    ...(footprintNote ? { footprintNote } : {}),
  };
  if (parsed.out) {
    mkdirSync(path.dirname(path.resolve(parsed.out)), { recursive: true });
    writeFileSync(parsed.out, `${JSON.stringify(report, null, 2)}\n`);
  }
  console.log(JSON.stringify({ engine: parsed.engine, panes: parsed.panes, checks: results.length, failed, errors }));
  for (const line of summarize(rows, { footprintDelta })) console.log(line);
  if (footprintNote) console.log(`physFootprint note: ${footprintNote}`);
  if (failed.length || errors.length) process.exitCode = 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => { console.error(error instanceof Error ? error.message : String(error)); process.exitCode = 1; });
}
