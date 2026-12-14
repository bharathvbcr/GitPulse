#!/usr/bin/env node
/**
 * Generates a versioned benchmark summary JSON from committed runner baselines
 * (`src-tauri/benches/baselines/*.json`) and evaluates the falsification
 * thresholds documented in `docs/PERFORMANCE.md`:
 *
 *   - Real 100k-commit Rust end-to-end load <= 1,500 ms
 *   - WebView 100k `JSON.parse` decode      <= 250 ms
 *   - 1,000-tab switch p95 latency          <= 250 ms
 *   - Active OS watchers at 1,000 tabs      <= 24
 *   - Idle RSS does not grow linearly past 24 watches (1,000-tab / 24-tab RSS < 3.0x)
 *
 * Usage:
 *   node scripts/generate-bench-summary.mjs \
 *     [--baseline src-tauri/benches/baselines/ubuntu-latest.json] \
 *     [--out src-tauri/benches/summary.json] \
 *     [--sync-portfolio ../Portfolio-VBCR/src/components/waylode/waylodeBenchmarks.json] \
 *     [--check-thresholds]
 */
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const SUMMARY_SCHEMA = 1;

export const FALSIFICATION_THRESHOLDS = Object.freeze({
  load100kMaxMs: 1500,
  webviewDecodeMaxMs: 250,
  tabSwitchP95MaxMs: 250,
  maxActiveWatchers: 24,
  maxRssGrowthRatio24To1000: 3.0,
});

/** @param {number | undefined | null} ns */
function nsToMs(ns) {
  if (typeof ns !== "number" || !Number.isFinite(ns)) return null;
  return Number((ns / 1e6).toFixed(2));
}

/** @param {number | undefined | null} value */
function round2(value) {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return Number(value.toFixed(2));
}

/**
 * Build a versioned summary from a committed schema-1 runner baseline.
 * @param {any} baseline
 */
export function buildBenchSummary(baseline) {
  const e2e = baseline.benches?.graph_e2e;
  const webview = baseline.benches?.graph_e2e_webview;
  const tabScale = baseline.benches?.tab_scale;
  const graphDiff = baseline.benches?.graph_diff;

  if (!e2e || !webview || !tabScale) {
    throw new Error(
      `baseline ${baseline.runner_class} is missing required benches (need graph_e2e, graph_e2e_webview, tab_scale)`,
    );
  }

  const gitWalkColdMs = nsToMs(e2e.rows["walk 100k cold"]?.p50_ns ?? e2e.rows["walk 100k cold"]?.min_ns);
  const gitWalkWarmMs = nsToMs(e2e.rows["walk 100k warm"]?.p50_ns ?? e2e.rows["walk 100k warm"]?.min_ns);
  const assemblyMs = nsToMs(e2e.rows["assemble 100k (incl lane solve)"]?.p50_ns ?? e2e.rows["assemble 100k (incl lane solve)"]?.min_ns);
  const serializeMs = nsToMs(e2e.rows["serialize 100k"]?.p50_ns ?? e2e.rows["serialize 100k"]?.min_ns);
  const payloadBytes = e2e.rows["serialize 100k"]?.counters?.payload_bytes ?? 0;
  const payloadMb = round2(payloadBytes / (1024 * 1024));
  const rawGitLogCliMs = nsToMs(e2e.rows["git_log_cli 100k warm"]?.p50_ns ?? e2e.rows["git_log_cli 100k warm"]?.min_ns);
  const rustE2eColdMs = nsToMs(e2e.rows["e2e_rust 100k cold"]?.p50_ns ?? e2e.rows["e2e_rust 100k cold"]?.min_ns);
  const rustE2eWarmMs = nsToMs(e2e.rows["e2e_rust 100k warm"]?.p50_ns ?? e2e.rows["e2e_rust 100k warm"]?.min_ns);

  const webviewParseMs = nsToMs(webview.rows["webview_json_parse 100k"]?.p50_ns ?? webview.rows["webview_json_parse 100k"]?.min_ns);
  const webviewFirstPaintMs = nsToMs(webview.rows["webview_canvas_first_paint 100k"]?.p50_ns ?? webview.rows["webview_canvas_first_paint 100k"]?.min_ns);
  const webviewDecodeAndPaintMs = nsToMs(webview.rows["webview_decode_and_paint 100k"]?.p50_ns ?? webview.rows["webview_decode_and_paint 100k"]?.min_ns);

  const stageSumWarmMs = round2(
    (gitWalkWarmMs ?? 0) + (assemblyMs ?? 0) + (serializeMs ?? 0) + (webviewDecodeAndPaintMs ?? 0),
  );
  const stageSumColdMs = round2(
    (gitWalkColdMs ?? 0) + (assemblyMs ?? 0) + (serializeMs ?? 0) + (webviewDecodeAndPaintMs ?? 0),
  );

  const tabSwitch24P50Ms = nsToMs(tabScale.rows["tab_switch 24 tabs"]?.p50_ns ?? tabScale.rows["tab_switch 24 tabs"]?.min_ns);
  const tabSwitch24P95Ms = nsToMs(tabScale.rows["tab_switch 24 tabs"]?.p95_ns ?? tabScale.rows["tab_switch 24 tabs"]?.min_ns);
  const tabSwitch1000P50Ms = nsToMs(tabScale.rows["tab_switch 1000 tabs"]?.p50_ns ?? tabScale.rows["tab_switch 1000 tabs"]?.min_ns);
  const tabSwitch1000P95Ms = nsToMs(tabScale.rows["tab_switch 1000 tabs"]?.p95_ns ?? tabScale.rows["tab_switch 1000 tabs"]?.min_ns);

  const hydrate24Ms = nsToMs(tabScale.rows["hydrate 24 tabs"]?.min_ns);
  const hydrate100Ms = nsToMs(tabScale.rows["hydrate 100 tabs"]?.min_ns);
  const hydrate500Ms = nsToMs(tabScale.rows["hydrate 500 tabs"]?.min_ns);
  const hydrate1000Ms = nsToMs(tabScale.rows["hydrate 1000 tabs"]?.min_ns);

  const activeWatchersAt1000 = tabScale.rows["tab_switch 1000 tabs"]?.counters?.active_watchers ?? null;
  const rss24Mb = round2(tabScale.rows["hydrate 24 tabs"]?.metrics?.rss_mib);
  const rss100Mb = round2(tabScale.rows["hydrate 100 tabs"]?.metrics?.rss_mib);
  const rss500Mb = round2(tabScale.rows["hydrate 500 tabs"]?.metrics?.rss_mib);
  const rss1000Mb = round2(tabScale.rows["hydrate 1000 tabs"]?.metrics?.rss_mib);
  const rssGrowthRatio = rss24Mb && rss1000Mb ? round2(rss1000Mb / rss24Mb) : null;

  const checks = [
    {
      name: "100k_load_warm_ms",
      actual: rustE2eWarmMs,
      limit: FALSIFICATION_THRESHOLDS.load100kMaxMs,
      pass: typeof rustE2eWarmMs === "number" && rustE2eWarmMs <= FALSIFICATION_THRESHOLDS.load100kMaxMs,
    },
    {
      name: "webview_decode_100k_ms",
      actual: webviewParseMs,
      limit: FALSIFICATION_THRESHOLDS.webviewDecodeMaxMs,
      pass: typeof webviewParseMs === "number" && webviewParseMs <= FALSIFICATION_THRESHOLDS.webviewDecodeMaxMs,
    },
    {
      name: "tab_switch_1000_p95_ms",
      actual: tabSwitch1000P95Ms,
      limit: FALSIFICATION_THRESHOLDS.tabSwitchP95MaxMs,
      pass: typeof tabSwitch1000P95Ms === "number" && tabSwitch1000P95Ms <= FALSIFICATION_THRESHOLDS.tabSwitchP95MaxMs,
    },
    {
      name: "active_watchers_at_1000_tabs",
      actual: activeWatchersAt1000,
      limit: FALSIFICATION_THRESHOLDS.maxActiveWatchers,
      pass:
        typeof activeWatchersAt1000 === "number" &&
        activeWatchersAt1000 <= FALSIFICATION_THRESHOLDS.maxActiveWatchers,
    },
    {
      name: "rss_bounded_past_24_watches",
      actual: rssGrowthRatio,
      limit: FALSIFICATION_THRESHOLDS.maxRssGrowthRatio24To1000,
      pass:
        typeof rssGrowthRatio === "number" &&
        rssGrowthRatio <= FALSIFICATION_THRESHOLDS.maxRssGrowthRatio24To1000,
    },
  ];

  const hostLabel = `${baseline.runner_class} (${baseline.os}/${baseline.arch}, ${e2e.cpu_count} vCPU)`;

  return {
    schema: SUMMARY_SCHEMA,
    runnerClass: baseline.runner_class,
    os: baseline.os,
    arch: baseline.arch,
    cpuCount: e2e.cpu_count,
    hostLabel,
    hostLoadRatio: round2(e2e.host_load_ratio),
    hostQuiet: e2e.host_loaded === false,
    commitGraph: {
      commits: 100_000,
      fixture: "100,000-commit Git repo via fast-import (mainline + 3-commit side branch merged every 12th commit, 20 branches)",
      host: hostLabel,
      gitWalkColdMs,
      gitWalkWarmMs,
      assemblyMs,
      serializeMs,
      webviewParseMs,
      webviewFirstPaintMs,
      webviewDecodeAndPaintMs,
      totalEndToEndWarmMs: stageSumWarmMs,
      totalEndToEndColdMs: stageSumColdMs,
      rustE2eWarmMs,
      rustE2eColdMs,
      rawGitLogCliMs,
      payloadBytes,
      payloadMb,
      syntheticLaneSolveLinearMs: nsToMs(graphDiff?.rows?.["lane_solver linear 100k"]?.min_ns),
      syntheticLaneSolveMergeHeavyMs: nsToMs(graphDiff?.rows?.["lane_solver merge-heavy 100k"]?.min_ns),
    },
    watchPool: {
      openTabsLimit: 1000,
      watchedReposCap: 24,
      activeWatchersAt1000,
      fixture: "1,000 real Git repositories driving native WatcherState with 24-watch LRU cap",
      host: hostLabel,
      hydrate24Ms,
      hydrate100Ms,
      hydrate500Ms,
      hydrate1000Ms,
      tabSwitch24P50Ms,
      tabSwitch24P95Ms,
      tabSwitchP50Ms: tabSwitch1000P50Ms,
      tabSwitchP95Ms: tabSwitch1000P95Ms,
      rss24Mb,
      rss100Mb,
      rss500Mb,
      rss1000Mb,
      rssGrowthRatio,
      source: "src/lib/repos/watchPool.ts",
    },
    falsification: {
      passed: checks.every((c) => c.pass),
      thresholds: FALSIFICATION_THRESHOLDS,
      checks,
    },
  };
}

function main(argv) {
  const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  let baselinePath = path.join(repoRoot, "src-tauri/benches/baselines/ubuntu-latest.json");
  let outPath = path.join(repoRoot, "src-tauri/benches/summary.json");
  let syncPortfolio = null;
  let checkThresholds = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--baseline") baselinePath = path.resolve(argv[++i]);
    else if (arg === "--out") outPath = path.resolve(argv[++i]);
    else if (arg === "--sync-portfolio") syncPortfolio = path.resolve(argv[++i]);
    else if (arg === "--check-thresholds") checkThresholds = true;
    else throw new Error(`unknown argument ${arg}`);
  }

  const baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
  const summary = buildBenchSummary(baseline);
  const serialized = `${JSON.stringify(summary, null, 2)}\n`;

  mkdirSync(path.dirname(outPath), { recursive: true });
  writeFileSync(outPath, serialized);
  console.log(`generate-bench-summary: wrote ${outPath}`);

  if (syncPortfolio) {
    mkdirSync(path.dirname(syncPortfolio), { recursive: true });
    writeFileSync(syncPortfolio, serialized);
    console.log(`generate-bench-summary: synced ${syncPortfolio}`);
  }

  for (const check of summary.falsification.checks) {
    const status = check.pass ? "PASS" : "FAIL";
    console.log(`  [${status}] ${check.name}: ${check.actual} (limit <= ${check.limit})`);
  }

  if (checkThresholds && !summary.falsification.passed) {
    console.error("generate-bench-summary: one or more falsification thresholds failed");
    return 1;
  }
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
