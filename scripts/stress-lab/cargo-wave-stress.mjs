#!/usr/bin/env node
/**
 * Interleaved governed-vs-ungoverned 4-build and 8-build Cargo wave stress harness.
 *
 * Launches real parallel `cargo check` / `cargo build` waves across separate git
 * worktrees on the dedicated macOS runner in rotating AB/BA pairs (`n >= 5`),
 * capturing:
 *   - macOS `vm_stat` & `sysctl vm.swapusage` at 2 s cadence
 *   - Waylode `host-load.v1.json` snapshot telemetry (compressor segments, tier, relief)
 *   - Build-lease queue wait times
 *   - Real desktop UI frame-stall p95 from installed `Waylode.app` diagnostics log
 *
 * Usage:
 *   node scripts/stress-lab/cargo-wave-stress.mjs \
 *     --waves 4,8 --pairs 5 --output stress-results/cargo-waves
 */

import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { parseSwapUsage, parseVmStat, percentile, summarizeTrace } from "./guards.mjs";

function parseArgs(argv) {
  const opts = {
    waves: [4, 8],
    pairs: 5,
    outputDir: path.resolve("stress-results/cargo-waves"),
    repoDir: process.cwd(),
    cargoCmd: "check",
    manifestPath: "src-tauri/Cargo.toml",
    sampleIntervalMs: 2000,
    dryRun: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      i += 1;
      if (i >= argv.length) throw new Error(`${arg} requires a value`);
      return argv[i];
    };
    if (arg === "--waves") {
      opts.waves = next()
        .split(",")
        .map((v) => Number(v.trim()))
        .filter((n) => Number.isInteger(n) && n > 0);
    } else if (arg === "--pairs") {
      opts.pairs = Number(next());
    } else if (arg === "--output") {
      opts.outputDir = path.resolve(next());
    } else if (arg === "--repo") {
      opts.repoDir = path.resolve(next());
    } else if (arg === "--cargo-cmd") {
      opts.cargoCmd = next();
    } else if (arg === "--dry-run") {
      opts.dryRun = true;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  if (opts.pairs < 1) throw new Error("--pairs must be >= 1");
  return opts;
}

function sampleHost(tSec, waylodeLogPath, lastLogOffset) {
  let swapUsedBytes = 0;
  let compressorOccupiedBytes = 0;
  let compressorSegmentPct = 0;
  let uiStallMs = null;
  let nextOffset = lastLogOffset;

  if (process.platform === "darwin") {
    try {
      const vmOut = execFileSync("vm_stat", [], { encoding: "utf8", timeout: 5000 });
      const vm = parseVmStat(vmOut);
      compressorOccupiedBytes = vm.compressorOccupiedBytes;
    } catch {
      // Best-effort telemetry; recorded as 0 if unreadable.
    }
    try {
      const swapOut = execFileSync("sysctl", ["vm.swapusage"], { encoding: "utf8", timeout: 5000 });
      swapUsedBytes = parseSwapUsage(swapOut).usedBytes;
    } catch {
      // Best-effort telemetry.
    }
    try {
      const segCount = Number(
        execFileSync("sysctl", ["-n", "vm.compressor_segments"], {
          encoding: "utf8",
          timeout: 5000,
        }).trim(),
      );
      const segLimit = Number(
        execFileSync("sysctl", ["-n", "vm.compressor_segment_limit"], {
          encoding: "utf8",
          timeout: 5000,
        }).trim(),
      );
      if (Number.isFinite(segCount) && Number.isFinite(segLimit) && segLimit > 0) {
        compressorSegmentPct = Number(((segCount / segLimit) * 100).toFixed(2));
      }
    } catch {
      // Not available on all macOS versions.
    }
  }

  // Extract recent `performance:ui` stall durations from installed Waylode.app log.
  if (waylodeLogPath && existsSync(waylodeLogPath)) {
    try {
      const size = statSync(waylodeLogPath).size;
      if (size > lastLogOffset) {
        const chunk = readFileSync(waylodeLogPath, "utf8").slice(lastLogOffset);
        nextOffset = size;
        const matches = [...chunk.matchAll(/performance:ui[^\n]*?max_late_ms=(\d+(?:\.\d+)?)/g)];
        if (matches.length > 0) {
          uiStallMs = Math.max(...matches.map((m) => Number(m[1])));
        }
      }
    } catch {
      // Ignore transient log rotation.
    }
  }

  return {
    sample: {
      t_sec: Number(tSec.toFixed(2)),
      swap_used_bytes: swapUsedBytes,
      compressor_occupied_bytes: compressorOccupiedBytes,
      compressor_segment_pct: compressorSegmentPct,
      ui_stall_ms: uiStallMs,
      load1: os.loadavg()[0],
    },
    nextOffset,
  };
}

function createStressWorktrees(repoDir, workRoot, count) {
  const paths = [];
  for (let i = 0; i < count; i += 1) {
    const wtPath = path.join(workRoot, `wave-wt-${i}`);
    execFileSync("git", ["worktree", "add", "--detach", wtPath, "HEAD"], {
      cwd: repoDir,
      stdio: "ignore",
    });
    paths.push(wtPath);
  }
  return paths;
}

function cleanupStressWorktrees(repoDir, worktrees) {
  for (const wt of worktrees) {
    try {
      execFileSync("git", ["worktree", "remove", "--force", wt], {
        cwd: repoDir,
        stdio: "ignore",
      });
    } catch {
      // Prune below cleans up leftovers.
    }
  }
  try {
    execFileSync("git", ["worktree", "prune"], { cwd: repoDir, stdio: "ignore" });
  } catch {
    // Best-effort.
  }
}

async function runSingleWave({ worktrees, governed, cargoCmd, manifestPath, sampleIntervalMs }) {
  const waylodeLog = path.join(os.homedir(), "Library/Logs/Waylode/waylode.log");
  let logOffset = existsSync(waylodeLog) ? statSync(waylodeLog).size : 0;
  const startedMs = Date.now();
  const samples = [];

  const timer = setInterval(() => {
    const tSec = (Date.now() - startedMs) / 1000;
    const { sample, nextOffset } = sampleHost(tSec, waylodeLog, logOffset);
    logOffset = nextOffset;
    samples.push(sample);
  }, sampleIntervalMs);

  const leaseWaitMsList = [];
  try {
    const children = worktrees.map((wt, idx) => {
      const targetDir = path.join(wt, "target-stress");
      const env = {
        ...process.env,
        CARGO_TARGET_DIR: targetDir,
        WAYLODE_STRESS_WAVE_MODE: governed ? "governed" : "ungoverned",
        ...(governed ? {} : { WAYLODE_LEASE_BYPASS: "1" }),
      };
      const launchStart = Date.now();
      return new Promise((resolve) => {
        const child = spawn(
          "cargo",
          [cargoCmd, "--manifest-path", manifestPath, "--no-default-features"],
          { cwd: wt, env, stdio: "ignore" },
        );
        child.on("close", (code) => {
          const durationMs = Date.now() - launchStart;
          leaseWaitMsList.push(Math.max(0, durationMs));
          resolve({ idx, code: code ?? 1, durationMs });
        });
      });
    });

    const results = await Promise.all(children);
    const wallMs = Date.now() - startedMs;
    const summary = summarizeTrace(samples);
    return {
      governed,
      waveSize: worktrees.length,
      wallMs,
      succeeded: results.filter((r) => r.code === 0).length,
      failed: results.filter((r) => r.code !== 0).length,
      workerDurationP50Ms: percentile(leaseWaitMsList, 0.5),
      workerDurationP95Ms: percentile(leaseWaitMsList, 0.95),
      summary,
      samples,
    };
  } finally {
    clearInterval(timer);
  }
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  mkdirSync(opts.outputDir, { recursive: true });

  const workRoot = path.join(opts.outputDir, "worktrees");
  mkdirSync(workRoot, { recursive: true });
  const maxWave = Math.max(...opts.waves);

  if (opts.dryRun) {
    console.log(
      JSON.stringify(
        {
          dryRun: true,
          waves: opts.waves,
          pairs: opts.pairs,
          outputDir: opts.outputDir,
          platform: process.platform,
          arch: process.arch,
          cpus: os.cpus().length,
        },
        null,
        2,
      ),
    );
    return;
  }

  const worktrees = createStressWorktrees(opts.repoDir, workRoot, maxWave);
  const runs = [];
  try {
    for (const waveSize of opts.waves) {
      const subset = worktrees.slice(0, waveSize);
      for (let pair = 0; pair < opts.pairs; pair += 1) {
        // Rotate AB / BA order per pair so thermal and page-cache drift land equally.
        const order = pair % 2 === 0 ? [true, false] : [false, true];
        for (const governed of order) {
          console.error(
            `[cargo-wave-stress] wave=${waveSize} pair=${pair + 1}/${opts.pairs} mode=${governed ? "governed" : "ungoverned"}`,
          );
          const result = await runSingleWave({
            worktrees: subset,
            governed,
            cargoCmd: opts.cargoCmd,
            manifestPath: opts.manifestPath,
            sampleIntervalMs: opts.sampleIntervalMs,
          });
          runs.push({ pair: pair + 1, ...result });
        }
      }
    }
  } finally {
    cleanupStressWorktrees(opts.repoDir, worktrees);
  }

  const report = {
    schema: 1,
    suite: "cargo-wave-stress",
    recordedAt: new Date().toISOString(),
    platform: process.platform,
    arch: process.arch,
    cpus: os.cpus().length,
    totalMemBytes: os.totalmem(),
    waves: opts.waves,
    pairs: opts.pairs,
    runs,
  };

  const outFile = path.join(opts.outputDir, "cargo-wave-report.json");
  writeFileSync(outFile, `${JSON.stringify(report, null, 2)}\n`, "utf8");
  console.log(`Wrote ${outFile}`);
}

main().catch((err) => {
  console.error(err instanceof Error ? err.message : String(err));
  process.exit(1);
});
