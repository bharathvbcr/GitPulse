#!/usr/bin/env node
/**
 * Consented kernel memory-pressure verification for the isolated macOS runner.
 *
 * Refuses to execute unless `assertIsolatedMacRunner` passes:
 *   - darwin only
 *   - WAYLODE_STRESS_LAB_CONSENT=isolated-runner
 *   - /etc/waylode-stress-lab-runner marker present
 *   - no live `memguard` process
 *   - not an interactive developer terminal
 *
 * Measures whether Rung A (`PRIO_DARWIN_BG`) and Rung B (`SIGSTOP` via
 * `src-tauri/src/sysload/relief.rs`) reduce kernel memory pressure within
 * `FREEZE_CAP` (600 s), writes the trace + calibration report, and always
 * replays `SIGCONT` in cleanup.
 */

import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  DEFAULT_FREEZE_CAP_SECS,
  assertIsolatedMacRunner,
  calibrateReliefThresholds,
  parseSwapUsage,
  parseVmStat,
  summarizeTrace,
} from "./guards.mjs";

function parseArgs(argv) {
  const opts = {
    outputDir: path.resolve("stress-results/real-pressure"),
    durationSecs: 180,
    pressureLevel: "critical",
    sampleIntervalMs: 2000,
    journalPath: path.join(
      os.homedir(),
      "Library/Application Support/dev.vbcr.waylode/relief/journal.v1.json",
    ),
    snapshotPath: path.join(
      os.homedir(),
      "Library/Application Support/dev.vbcr.waylode/host-load.v1.json",
    ),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      i += 1;
      if (i >= argv.length) throw new Error(`${arg} requires a value`);
      return argv[i];
    };
    if (arg === "--output") opts.outputDir = path.resolve(next());
    else if (arg === "--duration-secs") opts.durationSecs = Number(next());
    else if (arg === "--level") opts.pressureLevel = next();
    else if (arg === "--journal") opts.journalPath = path.resolve(next());
    else if (arg === "--snapshot") opts.snapshotPath = path.resolve(next());
    else throw new Error(`Unknown argument: ${arg}`);
  }
  return opts;
}

function readJsonSafe(filePath) {
  if (!existsSync(filePath)) return null;
  try {
    return JSON.parse(readFileSync(filePath, "utf8"));
  } catch {
    return null;
  }
}

function replaySigcontFromJournal(journalPath) {
  const journal = readJsonSafe(journalPath);
  if (!journal || !Array.isArray(journal.entries)) return 0;
  let resumed = 0;
  for (const entry of journal.entries) {
    if (entry && typeof entry.pid === "number" && entry.pid > 1) {
      try {
        process.kill(entry.pid, "SIGCONT");
        resumed += 1;
      } catch {
        // Process already exited.
      }
    }
  }
  return resumed;
}

function sampleState(tSec, snapshotPath) {
  const vm = parseVmStat(execFileSync("vm_stat", [], { encoding: "utf8", timeout: 5000 }));
  const swap = parseSwapUsage(
    execFileSync("sysctl", ["vm.swapusage"], { encoding: "utf8", timeout: 5000 }),
  );
  const snap = readJsonSafe(snapshotPath);
  const tier = snap?.governor?.tier ?? "unknown";
  const pressureLevel = snap?.host?.memory_pressure?.value ?? "unknown";
  const compPct = snap?.host?.compressor_segments_pct?.value ?? 0;
  const rungASlowed = Array.isArray(snap?.relief?.slowed) ? snap.relief.slowed.length : 0;
  const rungBFrozen = Array.isArray(snap?.relief?.frozen) ? snap.relief.frozen.length : 0;

  return {
    t_sec: Number(tSec.toFixed(2)),
    swap_used_bytes: swap.usedBytes,
    compressor_occupied_bytes: vm.compressorOccupiedBytes,
    compressor_segment_pct: Number(compPct),
    pressure_level: pressureLevel,
    tier,
    rung_a_slowed: rungASlowed,
    rung_b_frozen: rungBFrozen,
  };
}

async function main() {
  const runner = assertIsolatedMacRunner();
  const opts = parseArgs(process.argv.slice(2));
  mkdirSync(opts.outputDir, { recursive: true });

  console.error(
    `[real-pressure] verified isolated runner=${runner.runnerHost} marker=${runner.markerPath}`,
  );

  const startedMs = Date.now();
  const samples = [];
  let pressureProc = null;

  try {
    // Consented kernel memory-pressure stimulus on the isolated runner only.
    pressureProc = spawn("memory_pressure", ["-S", "-l", opts.pressureLevel], {
      stdio: "ignore",
    });

    const deadlineMs = startedMs + opts.durationSecs * 1000;
    while (Date.now() < deadlineMs) {
      const tSec = (Date.now() - startedMs) / 1000;
      samples.push(sampleState(tSec, opts.snapshotPath));
      await new Promise((resolve) => setTimeout(resolve, opts.sampleIntervalMs));
    }
  } finally {
    if (pressureProc && pressureProc.exitCode === null) {
      pressureProc.kill("SIGTERM");
    }
    const resumed = replaySigcontFromJournal(opts.journalPath);
    console.error(`[real-pressure] cleanup replayed SIGCONT to ${resumed} journaled process(es)`);
  }

  const summary = summarizeTrace(samples, { freezeCapSecs: DEFAULT_FREEZE_CAP_SECS });
  const calibration = calibrateReliefThresholds(samples);

  const tracePath = path.join(opts.outputDir, "pressure-trace.jsonl");
  writeFileSync(
    tracePath,
    `${samples.map((s) => JSON.stringify(s)).join("\n")}\n`,
    "utf8",
  );

  const report = {
    schema: 1,
    suite: "real-memory-pressure",
    recordedAt: new Date().toISOString(),
    runnerHost: runner.runnerHost,
    platform: process.platform,
    arch: process.arch,
    cpus: os.cpus().length,
    totalMemBytes: os.totalmem(),
    durationSecs: opts.durationSecs,
    pressureLevel: opts.pressureLevel,
    summary,
    calibration,
  };

  const reportPath = path.join(opts.outputDir, "pressure-report.json");
  writeFileSync(reportPath, `${JSON.stringify(report, null, 2)}\n`, "utf8");
  console.log(`Wrote ${reportPath} and ${tracePath}`);
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exit(1);
});
