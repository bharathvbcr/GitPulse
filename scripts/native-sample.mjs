#!/usr/bin/env node
/**
 * Samples the installed Waylode app's resident memory and CPU over time, for
 * the idle and soak rows of docs/QUALIFICATION.md and for cross-client memory
 * profiling via `waylode-bench`.
 *
 *   node scripts/native-sample.mjs --duration 8h --interval 60 --out soak.jsonl
 *   node scripts/native-sample.mjs --once --pid <pid>
 *   node scripts/native-sample.mjs --once --app "/GitKraken.app/Contents/MacOS/GitKraken"
 *
 * Each line of `--out` is one sample; the summary on stdout is computed from
 * them. Four groups are kept apart, because mixing user workloads with app
 * memory would be wrong:
 *
 * - `app`: the Waylode process itself.
 * - `helpers`: its descendants that run from inside the app bundle.
 * - `hosted`: everything else it started — shells and agent CLIs in its
 *   terminal tabs. Their memory is the user's work, not Waylode's.
 * - `webkit`: WKWebView XPC processes (`WebContent`, `Networking`, `GPU`)
 *   started by launchd and attributed via macOS `launchctl` + `footprint -v`
 *   (`scripts/footprint-summary.mjs`). When attribution is unavailable (e.g.
 *   non-macOS, missing permissions, or launchctl/footprint error), `webkit` is
 *   explicitly reported as `{ status: "unavailable", reason }` — never `0`.
 */
import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { parseFootprint } from "./footprint-summary.mjs";

export const APP_SUFFIX = "/Waylode.app/Contents/MacOS/waylode";
export const APP_BINARY_SUFFIX = "/MacOS/waylode";

const WEBKIT_XPC_MARKERS = [
  "com.apple.WebKit.WebContent",
  "com.apple.WebKit.Networking",
  "com.apple.WebKit.GPU",
];

/** @typedef {{ pid: number, ppid: number, rssKib: number, cpu: number, command: string }} Row */
/**
 * @typedef {{
 *   status: "measured",
 *   processes: number,
 *   pids: number[],
 *   rssKib: number,
 *   cpu: number,
 *   physFootprintBytes: number | null,
 *   physFootprintPeakBytes: number | null,
 *   webkitMallocDirtyBytes: number | null,
 *   webkitMallocReclaimableBytes: number | null,
 * } | {
 *   status: "unavailable",
 *   reason: string,
 * }} WebKitAttribution
 */

/** @param {string} text `ps -A -o pid=,ppid=,rss=,%cpu=,comm=` output. @returns {Row[]} */
export function parsePs(text) {
  /** @type {Row[]} */
  const rows = [];
  for (const line of text.split("\n")) {
    const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+([\d.]+)\s+(.+?)\s*$/.exec(line);
    if (match) {
      rows.push({
        pid: Number(match[1]),
        ppid: Number(match[2]),
        rssKib: Number(match[3]),
        cpu: Number(match[4]),
        command: match[5],
      });
    }
  }
  return rows;
}

/**
 * Extracts bundle root path from an app binary command path.
 * E.g. `/Applications/Waylode.app/Contents/MacOS/waylode` -> `/Applications/Waylode.app/Contents`.
 * @param {string} command
 * @param {string} [binarySuffix]
 */
export function bundleContentsRoot(command, binarySuffix = APP_BINARY_SUFFIX) {
  if (command.endsWith(binarySuffix)) {
    return command.slice(0, command.length - binarySuffix.length);
  }
  const macosIdx = command.lastIndexOf("/MacOS/");
  if (macosIdx !== -1) {
    return command.slice(0, macosIdx);
  }
  return command;
}

/**
 * One sample of `root` and its descendants, grouped.
 * @param {Row[]} rows
 * @param {number} root
 * @param {{ binarySuffix?: string, webkit?: WebKitAttribution }} [options]
 */
export function sampleTree(rows, root, options = {}) {
  const app = rows.find((row) => row.pid === root);
  if (!app) return null;
  const bundle = bundleContentsRoot(app.command, options.binarySuffix ?? APP_BINARY_SUFFIX);
  /** @type {Map<number, Row[]>} */
  const children = new Map();
  for (const row of rows) {
    if (!children.has(row.ppid)) children.set(row.ppid, []);
    children.get(row.ppid)?.push(row);
  }
  const group = () => ({ processes: 0, rssKib: 0, cpu: 0 });
  const helpers = group();
  const hosted = group();
  const pending = [...(children.get(root) ?? [])];
  while (pending.length) {
    const row = pending.pop();
    if (!row) break;
    const into = row.command.startsWith(bundle) ? helpers : hosted;
    into.processes += 1;
    into.rssKib += row.rssKib;
    into.cpu += row.cpu;
    pending.push(...(children.get(row.pid) ?? []));
  }
  const result = { app: { rssKib: app.rssKib, cpu: app.cpu }, helpers, hosted };
  if (options.webkit) {
    return { ...result, webkit: options.webkit };
  }
  return result;
}

/**
 * Parses `launchctl procinfo <pid>` output to check whether a WebKit XPC
 * process belongs to `ownerPid` (or `bundleId`).
 *
 * macOS `launchctl procinfo` prints lines such as:
 *   `originator = 21385`
 *   `host pid = 21385`
 *   `bundle id = com.waylode.app`
 *
 * @param {string} text
 * @param {number} ownerPid
 * @param {string[]} [ownerMarkers]
 */
export function launchctlOwnedBy(text, ownerPid, ownerMarkers = ["waylode", "Waylode.app"]) {
  const pidMatch = /(?:originator|host\s+pid|parent\s+pid|responsible\s+pid)\s*[:=]\s*(\d+)/i.exec(text);
  if (pidMatch) {
    return Number(pidMatch[1]) === ownerPid;
  }
  const pidToken = new RegExp(`\\b${ownerPid}\\b`);
  if (/originator|responsible/i.test(text) && pidToken.test(text)) {
    return true;
  }
  for (const marker of ownerMarkers) {
    if (marker && text.includes(marker)) return true;
  }
  return false;
}

/**
 * Identifies WKWebView XPC processes belonging to `ownerPid` using `launchctl`
 * and collects their memory footprint via `footprint -v -p <pid>` parsed by
 * `scripts/footprint-summary.mjs`.
 *
 * Never treats missing attribution as zero: returns `{ status: "unavailable", reason }`
 * when `launchctl` or `footprint` cannot attribute the XPC processes.
 *
 * @param {Row[]} rows
 * @param {number} ownerPid
 * @param {{
 *   platform?: string,
 *   runLaunchctl?: (pid: number) => string,
 *   runFootprint?: (pid: number) => string,
 *   ownerMarkers?: string[],
 * }} [deps]
 * @returns {WebKitAttribution}
 */
export function attributeWebKitXpc(rows, ownerPid, deps = {}) {
  const platform = deps.platform ?? process.platform;
  if (platform !== "darwin") {
    return { status: "unavailable", reason: `WKWebView XPC attribution requires macOS (platform=${platform})` };
  }
  const candidates = rows.filter((row) => WEBKIT_XPC_MARKERS.some((m) => row.command.includes(m)));
  if (candidates.length === 0) {
    return { status: "unavailable", reason: "no WKWebView XPC processes found in ps output" };
  }

  const runLaunchctl =
    deps.runLaunchctl ??
    ((pid) => execFileSync("launchctl", ["procinfo", String(pid)], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }));
  const runFootprint =
    deps.runFootprint ??
    ((pid) => execFileSync("footprint", ["-v", "-p", String(pid)], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] }));

  /** @type {Row[]} */
  const owned = [];
  let launchctlErrors = 0;
  for (const row of candidates) {
    try {
      const info = runLaunchctl(row.pid);
      if (launchctlOwnedBy(info, ownerPid, deps.ownerMarkers)) {
        owned.push(row);
      }
    } catch {
      launchctlErrors += 1;
    }
  }

  if (owned.length === 0) {
    const reason =
      launchctlErrors > 0
        ? `launchctl procinfo failed for ${launchctlErrors}/${candidates.length} WebKit XPC process(es)`
        : `none of ${candidates.length} WebKit XPC process(es) attributed to pid ${ownerPid}`;
    return { status: "unavailable", reason };
  }

  let rssKib = 0;
  let cpu = 0;
  let physSum = 0;
  let physCount = 0;
  let peakSum = 0;
  let peakCount = 0;
  let webkitDirtySum = 0;
  let webkitReclaimableSum = 0;
  let webkitMallocCount = 0;

  for (const row of owned) {
    rssKib += row.rssKib;
    cpu += row.cpu;
    try {
      const parsed = parseFootprint(runFootprint(row.pid));
      if (parsed.physFootprintBytes !== null) {
        physSum += parsed.physFootprintBytes;
        physCount += 1;
      }
      if (parsed.physFootprintPeakBytes !== null) {
        peakSum += parsed.physFootprintPeakBytes;
        peakCount += 1;
      }
      if (parsed.webkitMalloc !== null) {
        webkitDirtySum += parsed.webkitMalloc.dirtyBytes;
        webkitReclaimableSum += parsed.webkitMalloc.reclaimableBytes;
        webkitMallocCount += 1;
      }
    } catch {
      // Footprint may require privileges on some hosts; keep ps RSS and mark
      // footprint fields null rather than inventing zero.
    }
  }

  return {
    status: "measured",
    processes: owned.length,
    pids: owned.map((r) => r.pid),
    rssKib,
    cpu,
    physFootprintBytes: physCount > 0 ? physSum : null,
    physFootprintPeakBytes: peakCount > 0 ? peakSum : null,
    webkitMallocDirtyBytes: webkitMallocCount > 0 ? webkitDirtySum : null,
    webkitMallocReclaimableBytes: webkitMallocCount > 0 ? webkitReclaimableSum : null,
  };
}

/**
 * @param {{
 *   t: number,
 *   app: { rssKib: number, cpu: number },
 *   helpers?: { processes: number, rssKib: number, cpu: number },
 *   webkit?: WebKitAttribution,
 * }[]} samples
 */
export function summarize(samples) {
  if (samples.length === 0) return { samples: 0 };
  const rss = samples.map((s) => s.app.rssKib);
  const hours = samples.map((s) => (s.t - samples[0].t) / 3_600_000);
  // Least-squares slope: a soak's question is the trend, not two endpoints.
  const meanX = hours.reduce((a, b) => a + b, 0) / hours.length;
  const meanY = rss.reduce((a, b) => a + b, 0) / rss.length;
  let num = 0;
  let den = 0;
  for (let i = 0; i < rss.length; i++) {
    num += (hours[i] - meanX) * (rss[i] - meanY);
    den += (hours[i] - meanX) ** 2;
  }

  const measuredWebkit = samples.filter((s) => s.webkit?.status === "measured");
  const allWebkitMeasured = measuredWebkit.length === samples.length;

  /** @type {Record<string, unknown>} */
  const out = {
    samples: samples.length,
    hours: hours[hours.length - 1],
    appRssMib: {
      first: rss[0] / 1024,
      last: rss[rss.length - 1] / 1024,
      min: Math.min(...rss) / 1024,
      max: Math.max(...rss) / 1024,
    },
    appRssSlopeMibPerHour: den === 0 ? null : num / den / 1024,
    appCpuMean: samples.reduce((a, s) => a + s.app.cpu, 0) / samples.length,
  };

  if (allWebkitMeasured) {
    const wkRss = measuredWebkit.map((s) => /** @type {Extract<WebKitAttribution, { status: "measured" }>} */ (s.webkit).rssKib);
    const totalRss = samples.map((s, idx) => s.app.rssKib + (s.helpers?.rssKib ?? 0) + wkRss[idx]);
    const lastWk = /** @type {Extract<WebKitAttribution, { status: "measured" }>} */ (measuredWebkit[measuredWebkit.length - 1].webkit);
    out.webkitAttribution = {
      status: "measured",
      rssMib: {
        first: wkRss[0] / 1024,
        last: wkRss[wkRss.length - 1] / 1024,
        min: Math.min(...wkRss) / 1024,
        max: Math.max(...wkRss) / 1024,
      },
      lastPhysFootprintMib:
        lastWk.physFootprintBytes === null ? null : lastWk.physFootprintBytes / (1024 * 1024),
      lastWebkitMallocDirtyMib:
        lastWk.webkitMallocDirtyBytes === null ? null : lastWk.webkitMallocDirtyBytes / (1024 * 1024),
    };
    out.totalAttributedRssMib = {
      first: totalRss[0] / 1024,
      last: totalRss[totalRss.length - 1] / 1024,
      min: Math.min(...totalRss) / 1024,
      max: Math.max(...totalRss) / 1024,
    };
  } else {
    const lastUnavailable = [...samples]
      .reverse()
      .find((s) => s.webkit?.status === "unavailable")?.webkit;
    const reason =
      lastUnavailable && lastUnavailable.status === "unavailable"
        ? lastUnavailable.reason
        : "WKWebView XPC attribution not collected for every sample";
    out.webkitAttribution = {
      status: "unavailable",
      measuredSamples: measuredWebkit.length,
      reason,
    };
    out.notMeasured = `WKWebView content/networking/GPU processes (${reason})`;
  }

  return out;
}

/** @param {string | null | undefined} text */
function parseDuration(text) {
  const match = /^(\d+(?:\.\d+)?)(s|m|h)$/.exec(text ?? "");
  if (!match) throw new Error(`--duration must look like 90s, 30m or 8h, not ${text}`);
  const unit = /** @type {"s" | "m" | "h"} */ (match[2]);
  return Number(match[1]) * { s: 1_000, m: 60_000, h: 3_600_000 }[unit];
}

/** @param {Row[]} rows @param {string} [suffix] */
export function findApp(rows, suffix = APP_SUFFIX) {
  const apps = rows.filter((row) => row.command.endsWith(suffix));
  if (apps.length !== 1) throw new Error(`expected one running ${suffix}, found ${apps.length}`);
  return apps[0].pid;
}

/** @param {string[]} argv */
async function main(argv) {
  /** @param {string} name @param {string | null} fallback */
  const arg = (name, fallback) => {
    const i = argv.indexOf(name);
    return i === -1 ? fallback : argv[i + 1];
  };
  const once = argv.includes("--once");
  const appSuffix = arg("--app", APP_SUFFIX) ?? APP_SUFFIX;
  const durationMs = once ? 0 : parseDuration(arg("--duration", "10m"));
  const intervalMs = once ? 1_000 : Number(arg("--interval", "60")) * 1_000;
  const out = arg("--out", null);
  if (!(intervalMs >= 1_000)) throw new Error("--interval must be at least 1 second");
  const ps = () => parsePs(execFileSync("ps", ["-A", "-o", "pid=,ppid=,rss=,%cpu=,comm="], { encoding: "utf8" }));
  const root = Number(arg("--pid", "")) || findApp(ps(), appSuffix);
  /** @type {any[]} */
  const samples = [];
  const end = Date.now() + durationMs;
  for (;;) {
    const rows = ps();
    const webkit = attributeWebKitXpc(rows, root);
    const tree = sampleTree(rows, root, { webkit });
    if (!tree) {
      // The app exiting mid-soak is a result, not a gap to paper over.
      console.error(`process ${root} exited after ${samples.length} sample(s)`);
      break;
    }
    const sample = { t: Date.now(), ...tree };
    samples.push(sample);
    if (out) appendFileSync(out, `${JSON.stringify(sample)}\n`);
    if (once || Date.now() + intervalMs > end) break;
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
  if (once && samples.length === 1) {
    console.log(JSON.stringify({ sample: samples[0], summary: summarize(samples) }, null, 2));
  } else {
    console.log(JSON.stringify(summarize(samples), null, 2));
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error instanceof Error ? error.message : error);
    process.exit(1);
  });
}
