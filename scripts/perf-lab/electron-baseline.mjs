#!/usr/bin/env node
/**
 * Pinned Electron baseline harness and paired 95% confidence interval analyzer.
 *
 * Runs a pinned Electron desktop baseline (for example, pinned VS Code or a
 * reference Electron shell) on the exact same 10-repository / 4-terminal-tab
 * workspace fixture as `Waylode.app` so RSS and startup latency comparisons
 * are paired on the same host and load window.
 *
 * Paired difference convention:
 *   diff[i] = waylode[i] - electron[i]
 *   A negative difference means Waylode is lower (faster startup or lower RSS).
 *   Waylode beats Electron beyond a 95% CI iff `ci95High < 0`.
 */
import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { parsePs } from "../native-sample.mjs";

/**
 * Default pinned baseline target on macOS arm64. Override with
 * `--electron-app <path>` and `--electron-version <ver>` on the runner.
 */
export const PINNED_ELECTRON_BASELINE = {
  name: "Visual Studio Code",
  version: "1.99.3",
  electronVersion: "34.3.2",
  appPath: "/Applications/Visual Studio Code.app",
  executableSuffix: "/Contents/MacOS/Electron",
  processPattern: /Visual Studio Code\.app\/Contents\/(?:MacOS\/Electron|Frameworks\/Code Helper)/,
  repos: 10,
  terminalTabs: 4,
};

/**
 * Two-tailed Student's t critical values for 95% confidence (alpha = 0.05)
 * indexed by degrees of freedom (df = n - 1).
 */
const T_CRIT_95 = [
  NaN,
  12.706, 4.303, 3.182, 2.776, 2.571,
  2.447, 2.365, 2.306, 2.262, 2.228,
  2.201, 2.179, 2.160, 2.145, 2.131,
  2.120, 2.110, 2.101, 2.093, 2.086,
  2.080, 2.074, 2.069, 2.064, 2.060,
  2.056, 2.052, 2.048, 2.045, 2.042,
];

/** @param {number} df */
export function tCritical95(df) {
  if (df <= 0) return NaN;
  if (df < T_CRIT_95.length) return T_CRIT_95[df];
  // Normal approximation (z_0.975) for df > 30.
  return 1.96;
}

/**
 * Compute paired difference statistics (`waylode[i] - electron[i]`) and a
 * two-sided 95% Student's t confidence interval.
 *
 * @param {number[]} waylodeValues
 * @param {number[]} electronValues
 */
export function pairedConfidenceInterval95(waylodeValues, electronValues) {
  if (waylodeValues.length !== electronValues.length) {
    throw new Error(`paired arrays must have equal length (${waylodeValues.length} vs ${electronValues.length})`);
  }
  const n = waylodeValues.length;
  if (n < 2) {
    throw new Error(`at least 2 paired trials are required for a 95% CI, got ${n}`);
  }
  const diffs = waylodeValues.map((w, i) => w - electronValues[i]);
  const meanWaylode = waylodeValues.reduce((a, b) => a + b, 0) / n;
  const meanElectron = electronValues.reduce((a, b) => a + b, 0) / n;
  const meanDiff = diffs.reduce((a, b) => a + b, 0) / n;
  const variance = diffs.reduce((acc, d) => acc + (d - meanDiff) ** 2, 0) / (n - 1);
  const stdDev = Math.sqrt(variance);
  const stdErr = stdDev / Math.sqrt(n);
  const tCrit = tCritical95(n - 1);
  const margin = tCrit * stdErr;
  const ci95Low = meanDiff - margin;
  const ci95High = meanDiff + margin;
  return {
    n,
    meanWaylode,
    meanElectron,
    meanDiff,
    stdDev,
    stdErr,
    tCrit,
    ci95Low,
    ci95High,
    // Waylode strictly beats Electron beyond a 95% CI when the entire CI is < 0.
    waylodeBeatsBeyondCi95: ci95High < 0,
  };
}

/**
 * Compute SHA-256 of the pinned Electron binary's Info.plist (or executable) so
 * every receipt records exact baseline provenance.
 *
 * @param {string} appPath
 */
export function verifyPinnedElectronBinary(appPath) {
  const infoPlist = `${appPath}/Contents/Info.plist`;
  if (!existsSync(infoPlist)) {
    return { present: false, appPath, sha256: null };
  }
  const digest = createHash("sha256").update(readFileSync(infoPlist)).digest("hex");
  return { present: true, appPath, sha256: digest };
}

/**
 * Sum RSS (in MiB) across all processes belonging to the Electron app tree
 * (main + renderer + GPU + utility/pty-host), excluding user shells.
 *
 * @param {string} psText
 * @param {RegExp} [pattern]
 */
export function sampleElectronRssMib(psText, pattern = PINNED_ELECTRON_BASELINE.processPattern) {
  const rows = parsePs(psText);
  const matched = rows.filter((r) => pattern.test(r.command));
  const totalRssKib = matched.reduce((sum, r) => sum + r.rssKib, 0);
  return {
    processes: matched.length,
    pids: matched.map((r) => r.pid),
    rssMib: totalRssKib / 1024,
  };
}

/**
 * Run a single Electron baseline trial on macOS (launch against the fixture
 * workspace, wait for hydration, sample RSS, quit cleanly).
 *
 * @param {{
 *   appPath?: string,
 *   workspaceFile: string,
 *   userDataDir: string,
 *   cold?: boolean,
 *   settleMs?: number,
 *   exec?: typeof execFileSync,
 * }} opts
 */
export function runElectronTrial(opts) {
  const appPath = opts.appPath ?? PINNED_ELECTRON_BASELINE.appPath;
  const exec = opts.exec ?? execFileSync;
  if (opts.cold) {
    exec("sudo", ["-n", "/usr/sbin/purge"], { stdio: "ignore" });
  }
  const t0 = performance.now();
  exec(
    "open",
    [
      "-W",
      "-n",
      "-a",
      appPath,
      "--args",
      "--user-data-dir",
      opts.userDataDir,
      "--disable-extensions",
      opts.workspaceFile,
    ],
    { timeout: 60_000, stdio: "ignore" },
  );
  const startupMs = performance.now() - t0;
  const psText = String(exec("ps", ["-A", "-o", "pid=,ppid=,rss=,%cpu=,comm="], { encoding: "utf8" }));
  const rss = sampleElectronRssMib(psText);
  return {
    startupMs,
    rssMib: rss.rssMib,
    processes: rss.processes,
  };
}
