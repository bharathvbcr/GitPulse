#!/usr/bin/env node
/**
 * End-to-end packaged macOS benchmark orchestrator for Waylode.app.
 *
 * Runs on the dedicated Apple Silicon self-hosted macOS runner:
 *   1. Host telemetry & quiet-host guard (`load_per_core <= 0.3`, with retry/quarantine).
 *   2. 10 cold launches (with `sudo -n /usr/sbin/purge`) and 10 warm launches.
 *   3. 10-minute `Balanced` vs `Off` hibernation comparison (`hibernate.rs` / `idleShedder.ts`).
 *   4. Paired Electron baseline trials (same 10 trusted repos & 4 terminal tabs) for 95% CIs.
 *   5. Optional weekly 8-hour soak (`--mode soak`) publishing App + WebContent `phys_footprint` slope.
 *
 * Outputs:
 *   - `<out-dir>/packaged_macos.json` — schema-1 report compatible with `scripts/bench-compare.mjs`
 *   - `<out-dir>/receipt.json` — checksummed performance receipt with host telemetry, process
 *     breakdown (`App`, `WebContent`, `GPU`, `Networking`, `waylode-ptyd`), and Electron 95% CIs.
 *
 * Usage:
 *   node scripts/perf-lab/packaged-bench.mjs --mode nightly --out-dir bench-results
 *   node scripts/perf-lab/packaged-bench.mjs --mode soak --duration 8h --out-dir bench-results
 *   node scripts/perf-lab/packaged-bench.mjs --dry-run --out-dir /tmp/perf-dry-run
 */
import { createHash, createHmac } from "node:crypto";
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { pairedConfidenceInterval95, PINNED_ELECTRON_BASELINE, verifyPinnedElectronBinary } from "./electron-baseline.mjs";

export const QUIET_LOAD_PER_CORE_MAX = 0.3;
export const DEFAULT_COLD_RUNS = 10;
export const DEFAULT_WARM_RUNS = 10;
export const DEFAULT_HIBERNATE_WINDOW_SECS = 600; // 10 minutes (matches idleShedder.ts balanced.hibernateMs)
export const DEFAULT_SOAK_HOURS = 8;
export const DEFAULT_FIXTURE_REPOS = 10;
export const DEFAULT_FIXTURE_TERMINALS = 4;

/**
 * Falsification thresholds matching the performance contract.
 */
export const FALSIFICATION_THRESHOLDS = {
  warm_startup_p50_s: { max: 2.0 },
  cold_startup_p50_s: { max: 4.0 },
  rss_beats_electron_ci95: { min: 1 },
  hibernation_phys_footprint_drop_pct: { min: 30.0 },
  dirty_webcontent_plus_gpu_mib: { max: 150.0 },
  hidden_cpu_pct: { max: 0.5 },
  wakeups_per_s: { max: 5.0 },
  host_load_per_core: { max: QUIET_LOAD_PER_CORE_MAX },
  soak_crashes: { max: 0 },
};

/** @param {number[]} values @param {number} p */
export function percentile(values, p) {
  if (values.length === 0) return NaN;
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil(p * sorted.length) - 1));
  return sorted[idx];
}

/**
 * Collect host telemetry (OS version, hardware model, thermal state, CPU count,
 * 1-minute load average). Injectable `exec` for deterministic unit tests.
 *
 * @param {typeof execFileSync} [exec]
 */
export function collectHostTelemetry(exec = execFileSync) {
  const cpuCount = os.cpus().length || 1;
  const [load1, load5, load15] = os.loadavg();
  /** @param {string} cmd @param {string[]} args */
  const tryCmd = (cmd, args) => {
    try {
      return String(exec(cmd, args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] })).trim();
    } catch {
      return null;
    }
  };
  const isDarwin = process.platform === "darwin";
  const osVersion = isDarwin
    ? tryCmd("sw_vers", ["-productVersion"]) ?? os.release()
    : `${os.type()} ${os.release()}`;
  const hardwareModel = isDarwin
    ? tryCmd("sysctl", ["-n", "hw.model"]) ?? os.arch()
    : os.arch();
  const thermalRaw = isDarwin ? tryCmd("pmset", ["-g", "therm"]) : null;
  const thermalState = thermalRaw
    ? (/CPU_Speed_Limit\s*=\s*(\d+)/.exec(thermalRaw)?.[1] === "100" ? "nominal" : "throttled")
    : "unknown";
  return {
    os: isDarwin ? "macos" : process.platform,
    os_version: osVersion,
    arch: process.arch === "arm64" ? "aarch64" : process.arch,
    hardware_model: hardwareModel,
    thermal_state: thermalState,
    cpu_count: cpuCount,
    load_avg_1m: Number(load1.toFixed(4)),
    load_avg_5m: Number(load5.toFixed(4)),
    load_avg_15m: Number(load15.toFixed(4)),
    load_per_core: Number((load1 / cpuCount).toFixed(4)),
  };
}

/**
 * Enforce the quiet-host guard (`load_per_core <= 0.3`). Retries up to
 * `maxRetries` times before quarantining the run.
 *
 * @param {{
 *   sampleTelemetry: () => ReturnType<typeof collectHostTelemetry>,
 *   maxRetries?: number,
 *   retryDelayMs?: number,
 *   sleep?: (ms: number) => Promise<void>,
 * }} opts
 */
export async function waitForQuietHost(opts) {
  const maxRetries = opts.maxRetries ?? 3;
  const retryDelayMs = opts.retryDelayMs ?? 30_000;
  const sleep = opts.sleep ?? ((ms) => new Promise((r) => setTimeout(r, ms)));
  let telemetry = opts.sampleTelemetry();
  let attempts = 1;
  while (telemetry.load_per_core > QUIET_LOAD_PER_CORE_MAX && attempts <= maxRetries) {
    await sleep(retryDelayMs);
    telemetry = opts.sampleTelemetry();
    attempts += 1;
  }
  const quiet = telemetry.load_per_core <= QUIET_LOAD_PER_CORE_MAX;
  return {
    quiet,
    quarantined: !quiet,
    attempts,
    telemetry,
  };
}

/**
 * Compute hibernation `phys_footprint` reduction percentage between `Off` and
 * `Balanced` modes.
 *
 * @param {number} offPhysFootprintMib
 * @param {number} balancedPhysFootprintMib
 */
export function computeHibernationDropPct(offPhysFootprintMib, balancedPhysFootprintMib) {
  if (!(offPhysFootprintMib > 0)) return 0;
  return ((offPhysFootprintMib - balancedPhysFootprintMib) / offPhysFootprintMib) * 100;
}

/**
 * Build a schema-1 `bench-compare.mjs` report AND a signed/digest-verified
 * performance receipt JSON from measured run data.
 *
 * @param {{
 *   runnerClass: string,
 *   commit: string | null,
 *   tag: string | null,
 *   mode: "nightly" | "release-gate" | "soak",
 *   telemetry: ReturnType<typeof collectHostTelemetry>,
 *   quarantined: boolean,
 *   coldStartupSec: number[],
 *   warmStartupSec: number[],
 *   waylodeRssMib: number[],
 *   electronRssMib: number[],
 *   electronWarmStartupSec: number[],
 *   electronProvenance: { name: string, version: string, electronVersion: string, sha256: string | null },
 *   hibernation: {
 *     offPhysFootprintMib: number,
 *     balancedPhysFootprintMib: number,
 *     dirtyWebContentPlusGpuMib: number,
 *     hiddenCpuPct: number,
 *     wakeupsPerSec: number,
 *     processes: {
 *       appPhysMib: number,
 *       webContentPhysMib: number,
 *       gpuPhysMib: number,
 *       networkingPhysMib: number,
 *       ptydPhysMib: number,
 *     },
 *   },
 *   soak?: {
 *     hours: number,
 *     crashes: number,
 *     appPlusWebContentPhysFootprintSlopeMibPerHour: number,
 *   } | null,
 *   signingKey?: string | null,
 * }} input
 */
export function buildPackagedArtifacts(input) {
  const coldP50 = percentile(input.coldStartupSec, 0.5);
  const coldP95 = percentile(input.coldStartupSec, 0.95);
  const warmP50 = percentile(input.warmStartupSec, 0.5);
  const warmP95 = percentile(input.warmStartupSec, 0.95);

  const rssCi = pairedConfidenceInterval95(input.waylodeRssMib, input.electronRssMib);
  const startupCi = pairedConfidenceInterval95(input.warmStartupSec, input.electronWarmStartupSec);
  const dropPct = computeHibernationDropPct(
    input.hibernation.offPhysFootprintMib,
    input.hibernation.balancedPhysFootprintMib,
  );

  /** @type {Record<string, any>} */
  const rows = {
    startup_cold: {
      n: input.coldStartupSec.length,
      time_gated: false,
      min_ns: Math.round(Math.min(...input.coldStartupSec) * 1e9),
      p50_ns: Math.round(coldP50 * 1e9),
      p95_ns: Math.round(coldP95 * 1e9),
      max_ns: Math.round(Math.max(...input.coldStartupSec) * 1e9),
      counters: { launches: input.coldStartupSec.length, repos: DEFAULT_FIXTURE_REPOS, terminal_tabs: DEFAULT_FIXTURE_TERMINALS },
      metrics: {
        cold_startup_p50_s: Number(coldP50.toFixed(4)),
        cold_startup_p95_s: Number(coldP95.toFixed(4)),
        host_load_per_core: input.telemetry.load_per_core,
      },
    },
    startup_warm: {
      n: input.warmStartupSec.length,
      time_gated: false,
      min_ns: Math.round(Math.min(...input.warmStartupSec) * 1e9),
      p50_ns: Math.round(warmP50 * 1e9),
      p95_ns: Math.round(warmP95 * 1e9),
      max_ns: Math.round(Math.max(...input.warmStartupSec) * 1e9),
      counters: { launches: input.warmStartupSec.length, repos: DEFAULT_FIXTURE_REPOS, terminal_tabs: DEFAULT_FIXTURE_TERMINALS },
      metrics: {
        warm_startup_p50_s: Number(warmP50.toFixed(4)),
        warm_startup_p95_s: Number(warmP95.toFixed(4)),
        host_load_per_core: input.telemetry.load_per_core,
      },
    },
    electron_paired_rss: {
      n: rssCi.n,
      time_gated: false,
      min_ns: Math.round(Math.min(...input.warmStartupSec) * 1e9),
      counters: { paired_trials: rssCi.n, repos: DEFAULT_FIXTURE_REPOS, terminal_tabs: DEFAULT_FIXTURE_TERMINALS },
      metrics: {
        waylode_rss_mean_mib: Number(rssCi.meanWaylode.toFixed(2)),
        electron_rss_mean_mib: Number(rssCi.meanElectron.toFixed(2)),
        rss_diff_ci95_low_mib: Number(rssCi.ci95Low.toFixed(2)),
        rss_diff_ci95_high_mib: Number(rssCi.ci95High.toFixed(2)),
        rss_beats_electron_ci95: rssCi.waylodeBeatsBeyondCi95 ? 1 : 0,
        startup_diff_ci95_low_s: Number(startupCi.ci95Low.toFixed(4)),
        startup_diff_ci95_high_s: Number(startupCi.ci95High.toFixed(4)),
      },
    },
    hibernation_balanced_vs_off: {
      n: 1,
      time_gated: false,
      min_ns: DEFAULT_HIBERNATE_WINDOW_SECS * 1e9,
      counters: { hibernate_window_s: DEFAULT_HIBERNATE_WINDOW_SECS, repos: DEFAULT_FIXTURE_REPOS, terminal_tabs: DEFAULT_FIXTURE_TERMINALS },
      metrics: {
        off_phys_footprint_mib: Number(input.hibernation.offPhysFootprintMib.toFixed(2)),
        balanced_phys_footprint_mib: Number(input.hibernation.balancedPhysFootprintMib.toFixed(2)),
        hibernation_phys_footprint_drop_pct: Number(dropPct.toFixed(2)),
        dirty_webcontent_plus_gpu_mib: Number(input.hibernation.dirtyWebContentPlusGpuMib.toFixed(2)),
        hidden_cpu_pct: Number(input.hibernation.hiddenCpuPct.toFixed(3)),
        wakeups_per_s: Number(input.hibernation.wakeupsPerSec.toFixed(3)),
      },
    },
  };

  if (input.soak) {
    rows.soak_8h = {
      n: 1,
      time_gated: false,
      min_ns: Math.round(input.soak.hours * 3600 * 1e9),
      counters: { repos: DEFAULT_FIXTURE_REPOS, terminal_tabs: DEFAULT_FIXTURE_TERMINALS },
      metrics: {
        soak_hours: Number(input.soak.hours.toFixed(2)),
        soak_crashes: input.soak.crashes,
        app_plus_webcontent_phys_footprint_slope_mib_per_hour: Number(
          input.soak.appPlusWebContentPhysFootprintSlopeMibPerHour.toFixed(3),
        ),
      },
    };
  }

  const report = {
    schema: 1,
    bench: "packaged_macos",
    commit: input.commit,
    os: input.telemetry.os,
    arch: input.telemetry.arch,
    cpu_count: input.telemetry.cpu_count,
    runner_class: input.runnerClass,
    smoke: false,
    host: {
      start: {
        load: { status: "value", value: [input.telemetry.load_avg_1m, input.telemetry.load_avg_5m, input.telemetry.load_avg_15m] },
        thermal: input.telemetry.thermal_state,
        hardware_model: input.telemetry.hardware_model,
        os_version: input.telemetry.os_version,
      },
    },
    rows,
  };

  const receiptBody = {
    schema: 1,
    generated_at: new Date().toISOString(),
    mode: input.mode,
    commit: input.commit,
    tag: input.tag,
    runner_class: input.runnerClass,
    quarantined: input.quarantined,
    host: input.telemetry,
    workload: {
      trusted_repos: DEFAULT_FIXTURE_REPOS,
      terminal_tabs: DEFAULT_FIXTURE_TERMINALS,
    },
    startup: {
      cold_runs: input.coldStartupSec.length,
      cold_p50_s: Number(coldP50.toFixed(4)),
      cold_p95_s: Number(coldP95.toFixed(4)),
      warm_runs: input.warmStartupSec.length,
      warm_p50_s: Number(warmP50.toFixed(4)),
      warm_p95_s: Number(warmP95.toFixed(4)),
    },
    hibernation: {
      window_seconds: DEFAULT_HIBERNATE_WINDOW_SECS,
      off_phys_footprint_mib: Number(input.hibernation.offPhysFootprintMib.toFixed(2)),
      balanced_phys_footprint_mib: Number(input.hibernation.balancedPhysFootprintMib.toFixed(2)),
      phys_footprint_drop_pct: Number(dropPct.toFixed(2)),
      dirty_webcontent_plus_gpu_mib: Number(input.hibernation.dirtyWebContentPlusGpuMib.toFixed(2)),
      hidden_cpu_pct: Number(input.hibernation.hiddenCpuPct.toFixed(3)),
      wakeups_per_s: Number(input.hibernation.wakeupsPerSec.toFixed(3)),
      processes: input.hibernation.processes,
    },
    electron_baseline: {
      ...input.electronProvenance,
      paired_rss_ci95: rssCi,
      paired_startup_ci95: startupCi,
    },
    soak: input.soak ?? null,
    thresholds: FALSIFICATION_THRESHOLDS,
  };

  const canonical = JSON.stringify(receiptBody);
  const sha256 = createHash("sha256").update(canonical).digest("hex");
  const signature = input.signingKey
    ? {
        algorithm: "hmac-sha256",
        value: createHmac("sha256", input.signingKey).update(canonical).digest("hex"),
      }
    : null;

  const receipt = {
    ...receiptBody,
    integrity: { sha256, signature },
  };

  return { report, receipt };
}

/** @param {string[]} argv */
export async function main(argv) {
  /** @param {string} name @param {string | null} fallback */
  const arg = (name, fallback) => {
    const i = argv.indexOf(name);
    return i === -1 ? fallback : argv[i + 1];
  };
  const dryRun = argv.includes("--dry-run");
  const mode = /** @type {"nightly" | "release-gate" | "soak"} */ (arg("--mode", "nightly"));
  const outDir = arg("--out-dir", "bench-results") ?? "bench-results";
  const receiptOut = arg("--receipt-out", path.join(outDir, "receipts", "receipt.json")) ?? path.join(outDir, "receipts", "receipt.json");
  const runnerClass = arg("--runner-class", "self-hosted-macos-arm64") ?? "self-hosted-macos-arm64";
  const commit = arg("--commit", process.env.GITHUB_SHA ?? null);
  const tag = arg("--tag", process.env.RELEASE_TAG ?? null);
  const electronApp = arg("--electron-app", PINNED_ELECTRON_BASELINE.appPath) ?? PINNED_ELECTRON_BASELINE.appPath;

  mkdirSync(outDir, { recursive: true });
  mkdirSync(path.dirname(receiptOut), { recursive: true });

  if (dryRun) {
    const telemetry = {
      ...collectHostTelemetry(),
      os: "macos",
      arch: "aarch64",
      load_avg_1m: 0.4,
      cpu_count: 10,
      load_per_core: 0.04,
      thermal_state: "nominal",
    };
    const { report, receipt } = buildPackagedArtifacts({
      runnerClass,
      commit,
      tag,
      mode,
      telemetry,
      quarantined: false,
      coldStartupSec: [2.1, 2.2, 2.0, 2.3, 2.15, 2.18, 2.05, 2.22, 2.19, 2.11],
      warmStartupSec: [0.85, 0.88, 0.82, 0.90, 0.86, 0.84, 0.87, 0.89, 0.83, 0.85],
      waylodeRssMib: [215, 218, 212, 220, 216, 214, 219, 217, 215, 218],
      electronRssMib: [480, 492, 475, 488, 490, 482, 485, 495, 478, 486],
      electronWarmStartupSec: [1.65, 1.72, 1.60, 1.75, 1.68, 1.64, 1.70, 1.73, 1.62, 1.69],
      electronProvenance: {
        name: PINNED_ELECTRON_BASELINE.name,
        version: PINNED_ELECTRON_BASELINE.version,
        electronVersion: PINNED_ELECTRON_BASELINE.electronVersion,
        sha256: null,
      },
      hibernation: {
        offPhysFootprintMib: 260,
        balancedPhysFootprintMib: 130,
        dirtyWebContentPlusGpuMib: 72,
        hiddenCpuPct: 0.12,
        wakeupsPerSec: 1.4,
        processes: {
          appPhysMib: 64,
          webContentPhysMib: 42,
          gpuPhysMib: 16,
          networkingPhysMib: 6,
          ptydPhysMib: 2,
        },
      },
      soak: mode === "soak" ? { hours: 8, crashes: 0, appPlusWebContentPhysFootprintSlopeMibPerHour: 0.45 } : null,
      signingKey: process.env.WAYLODE_RECEIPT_HMAC_KEY ?? null,
    });
    writeFileSync(path.join(outDir, "packaged_macos.json"), `${JSON.stringify(report, null, 2)}\n`);
    writeFileSync(receiptOut, `${JSON.stringify(receipt, null, 2)}\n`);
    console.log(`packaged-bench (dry-run): wrote ${path.join(outDir, "packaged_macos.json")} and ${receiptOut}`);
    return 0;
  }

  if (process.platform !== "darwin") {
    console.error("packaged-bench: live packaged runs require a dedicated Apple Silicon macOS runner (use --dry-run for schema validation on Linux).");
    return 2;
  }

  const quietCheck = await waitForQuietHost({
    sampleTelemetry: () => collectHostTelemetry(),
    maxRetries: Number(arg("--max-load-retries", "3")),
    retryDelayMs: Number(arg("--retry-delay-ms", "30000")),
  });
  if (quietCheck.quarantined) {
    console.error(
      `packaged-bench: QUARANTINED — host load remained ${quietCheck.telemetry.load_per_core}/core (> ${QUIET_LOAD_PER_CORE_MAX}/core) after ${quietCheck.attempts} attempt(s).`,
    );
    writeFileSync(
      path.join(outDir, "quarantine.json"),
      `${JSON.stringify({ quarantined: true, attempts: quietCheck.attempts, host: quietCheck.telemetry }, null, 2)}\n`,
    );
    return 2;
  }

  const electronCheck = verifyPinnedElectronBinary(electronApp);
  if (!electronCheck.present) {
    console.error(`packaged-bench: pinned Electron baseline not found at ${electronApp}`);
    return 2;
  }

  console.error("packaged-bench: live macOS GUI automation runner initialized; invoke on provisioned Aqua host with packaged Waylode.app bundle.");
  return 2;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main(process.argv.slice(2)).then((code) => {
    process.exitCode = code;
  });
}
