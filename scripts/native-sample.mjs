#!/usr/bin/env node
/**
 * Samples the installed Waylode app's resident memory, physical footprint,
 * CPU, and wakeup rates over time, for the idle, hibernation, and 8-hour soak
 * suites.
 *
 *   node scripts/native-sample.mjs --duration 8h --interval 60 --out soak.jsonl \
 *     --footprint --rusage --before-pids-file before.json
 *
 * Each line of `--out` is one sample; the summary on stdout is computed from
 * them. Process groups are kept apart so hosted user shells never pollute
 * Waylode's own footprint:
 *
 * - `app`: the Waylode desktop process (`/Waylode.app/Contents/MacOS/waylode`).
 * - `ptyd`: the persistent terminal daemon (`waylode-ptyd`), whether a child
 *   of the app or adopted by launchd.
 * - `helpers`: other descendants running from inside the app bundle.
 * - `webkit`: attributed `WebContent`, `GPU`, and `Networking` XPC processes
 *   (via pre-launch PID set-diff or explicit PID attribution).
 * - `hosted`: everything else it started — shells and agent CLIs in its
 *   terminal tabs. Their memory is the user's work, not Waylode's.
 */
import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { parseFootprint } from "./footprint-summary.mjs";

export const APP_SUFFIX = "/Waylode.app/Contents/MacOS/waylode";
export const LEGACY_APP_SUFFIX = "/GitPulse.app/Contents/MacOS/gitpulse";
const PTYD_BASENAMES = new Set(["waylode-ptyd", "gitpulse-ptyd"]);

const WEBKIT_MATCHERS = [
  { key: /** @type {const} */ ("webContent"), pattern: /com\.apple\.WebKit\.WebContent/ },
  { key: /** @type {const} */ ("gpu"), pattern: /com\.apple\.WebKit\.GPU/ },
  { key: /** @type {const} */ ("networking"), pattern: /com\.apple\.WebKit\.Networking/ },
];

/**
 * Python ctypes helper for macOS `proc_pid_rusage(pid, RUSAGE_INFO_V4, &buf)`.
 * In `struct rusage_info_v4` (macOS `<sys/resource.h>`):
 *   offset  0..16: ri_uuid[16]
 *   offset 16..24: ri_user_time (uint64)
 *   offset 24..32: ri_system_time (uint64)
 *   offset 32..40: ri_pkg_idle_wkups (uint64)
 *   offset 40..48: ri_interrupt_wkups (uint64)
 */
const RUSAGE_PYTHON = [
  "import ctypes, json, struct, sys",
  "pid = int(sys.argv[1])",
  "lib = ctypes.CDLL('/usr/lib/libSystem.B.dylib')",
  "buf = ctypes.create_string_buffer(4096)",
  "rc = lib.proc_pid_rusage(ctypes.c_int(pid), ctypes.c_int(4), buf)",
  "if rc != 0: sys.exit(1)",
  "pkg_idle, interrupt = struct.unpack_from('<QQ', buf.raw, 32)",
  "print(json.dumps({'pkgIdleWakeups': pkg_idle, 'interruptWakeups': interrupt}))",
].join("; ");

/** @typedef {{ pid: number, ppid: number, rssKib: number, cpu: number, command: string }} Row */
/** @typedef {{ physFootprintBytes: number | null, physFootprintPeakBytes: number | null, dirtyBytes: number | null, webkitMallocDirtyBytes: number | null }} FootprintMetrics */
/** @typedef {{ interruptWakeups: number, pkgIdleWakeups: number }} RusageWakeups */
/** @typedef {{ processes: number, pids: number[], rssKib: number, cpu: number, physFootprintBytes: number | null, physFootprintPeakBytes: number | null, dirtyBytes: number | null, webkitMallocDirtyBytes: number | null }} AttributedGroup */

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

/** @param {string} command */
export function classifyWebKitProcess(command) {
  for (const matcher of WEBKIT_MATCHERS) {
    if (matcher.pattern.test(command)) return matcher.key;
  }
  return null;
}

/** @param {string} command */
export function isPtydCommand(command) {
  const base = command.split("/").pop() ?? "";
  return PTYD_BASENAMES.has(base);
}

/**
 * Attribute WebKit auxiliary processes (`WebContent`, `GPU`, `Networking`) to
 * this app launch either via pre-launch PID set-difference (`beforePids`) or
 * explicit PID lists (`explicitPids`).
 *
 * @param {Row[]} rows
 * @param {{ beforePids?: Iterable<number>, explicitPids?: { webContent?: number[], gpu?: number[], networking?: number[] } }} [options]
 * @returns {{ webContent: Row[], gpu: Row[], networking: Row[] }}
 */
export function attributeWebKitProcesses(rows, options = {}) {
  /** @type {{ webContent: Row[], gpu: Row[], networking: Row[] }} */
  const attributed = { webContent: [], gpu: [], networking: [] };
  if (options.explicitPids) {
    const byPid = new Map(rows.map((r) => [r.pid, r]));
    for (const key of /** @type {const} */ (["webContent", "gpu", "networking"])) {
      for (const pid of options.explicitPids[key] ?? []) {
        const row = byPid.get(pid);
        if (row) attributed[key].push(row);
      }
    }
    return attributed;
  }
  const before = options.beforePids ? new Set(options.beforePids) : null;
  if (!before) return attributed;
  for (const row of rows) {
    if (before.has(row.pid)) continue;
    const role = classifyWebKitProcess(row.command);
    if (role) attributed[role].push(row);
  }
  return attributed;
}

/**
 * Extract dirty/footprint totals from `parseFootprint()` output.
 * @param {string} text
 * @returns {FootprintMetrics}
 */
export function extractFootprintMetrics(text) {
  const parsed = parseFootprint(text);
  const categoryValues = Object.values(parsed.categories);
  const dirtyBytes =
    categoryValues.length > 0
      ? categoryValues.reduce((sum, cat) => sum + cat.dirtyBytes, 0)
      : null;
  return {
    physFootprintBytes: parsed.physFootprintBytes,
    physFootprintPeakBytes: parsed.physFootprintPeakBytes,
    dirtyBytes,
    webkitMallocDirtyBytes: parsed.webkitMalloc ? parsed.webkitMalloc.dirtyBytes : null,
  };
}

/**
 * Run macOS `footprint -v <pid>` and parse the result. Returns null if
 * unavailable or if the process exited.
 *
 * @param {number} pid
 * @param {typeof execFileSync} [exec]
 * @returns {FootprintMetrics | null}
 */
export function sampleFootprintForPid(pid, exec = execFileSync) {
  try {
    const output = exec("footprint", ["-v", String(pid)], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    return extractFootprintMetrics(String(output));
  } catch {
    return null;
  }
}

/**
 * Read `proc_pid_rusage(RUSAGE_INFO_V4)` wakeup counters for `pid` on macOS.
 * Returns null on unsupported platforms or if the process exited.
 *
 * @param {number} pid
 * @param {typeof execFileSync} [exec]
 * @returns {RusageWakeups | null}
 */
export function sampleRusageWakeups(pid, exec = execFileSync) {
  if (process.platform !== "darwin" && exec === execFileSync) return null;
  try {
    const output = exec("python3", ["-c", RUSAGE_PYTHON, String(pid)], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    const parsed = JSON.parse(String(output));
    if (
      typeof parsed?.interruptWakeups === "number" &&
      typeof parsed?.pkgIdleWakeups === "number"
    ) {
      return {
        interruptWakeups: parsed.interruptWakeups,
        pkgIdleWakeups: parsed.pkgIdleWakeups,
      };
    }
    return null;
  } catch {
    return null;
  }
}

/**
 * Aggregate a set of attributed rows + optional per-PID footprint map.
 * @param {Row[]} rows
 * @param {Map<number, FootprintMetrics> | undefined} footprintByPid
 * @returns {AttributedGroup}
 */
function aggregateGroup(rows, footprintByPid) {
  let rssKib = 0;
  let cpu = 0;
  /** @type {number[]} */
  const pids = [];
  let physSum = 0;
  let hasPhys = false;
  let peakSum = 0;
  let hasPeak = false;
  let dirtySum = 0;
  let hasDirty = false;
  let webkitMallocSum = 0;
  let hasWebkitMalloc = false;

  for (const row of rows) {
    pids.push(row.pid);
    rssKib += row.rssKib;
    cpu += row.cpu;
    const fp = footprintByPid?.get(row.pid);
    if (fp) {
      if (fp.physFootprintBytes !== null) {
        physSum += fp.physFootprintBytes;
        hasPhys = true;
      }
      if (fp.physFootprintPeakBytes !== null) {
        peakSum += fp.physFootprintPeakBytes;
        hasPeak = true;
      }
      if (fp.dirtyBytes !== null) {
        dirtySum += fp.dirtyBytes;
        hasDirty = true;
      }
      if (fp.webkitMallocDirtyBytes !== null) {
        webkitMallocSum += fp.webkitMallocDirtyBytes;
        hasWebkitMalloc = true;
      }
    }
  }
  return {
    processes: rows.length,
    pids,
    rssKib,
    cpu,
    physFootprintBytes: hasPhys ? physSum : null,
    physFootprintPeakBytes: hasPeak ? peakSum : null,
    dirtyBytes: hasDirty ? dirtySum : null,
    webkitMallocDirtyBytes: hasWebkitMalloc ? webkitMallocSum : null,
  };
}

/**
 * One sample of `root` and its descendants, grouped. When `options` is omitted,
 * returns the minimal `{ app, helpers, hosted }` shape for bare `ps` callers.
 * When `options` is provided, also attaches `ptyd`, `webkit`, `footprint`, and
 * `rusage` attribution.
 *
 * @param {Row[]} rows
 * @param {number} root
 * @param {{
 *   beforePids?: Iterable<number>,
 *   explicitWebKitPids?: { webContent?: number[], gpu?: number[], networking?: number[] },
 *   ptydPids?: Iterable<number>,
 *   footprintByPid?: Map<number, FootprintMetrics>,
 *   rusageByPid?: Map<number, RusageWakeups>,
 * }} [options]
 */
export function sampleTree(rows, root, options) {
  const app = rows.find((row) => row.pid === root);
  if (!app) return null;
  const bundle = app.command.replace(/\/MacOS\/[^/]+$/, "");
  /** @type {Map<number, Row[]>} */
  const children = new Map();
  for (const row of rows) {
    if (!children.has(row.ppid)) children.set(row.ppid, []);
    children.get(row.ppid)?.push(row);
  }
  const group = () => ({ processes: 0, rssKib: 0, cpu: 0 });
  const helpers = group();
  const hosted = group();
  /** @type {Row[]} */
  const ptydRows = [];
  const seenPtydPids = new Set();
  const pending = [...(children.get(root) ?? [])];
  while (pending.length) {
    const row = pending.pop();
    if (!row) break;
    if (options && isPtydCommand(row.command)) {
      if (!seenPtydPids.has(row.pid)) {
        seenPtydPids.add(row.pid);
        ptydRows.push(row);
      }
    } else {
      const into = row.command.startsWith(bundle) ? helpers : hosted;
      into.processes += 1;
      into.rssKib += row.rssKib;
      into.cpu += row.cpu;
    }
    pending.push(...(children.get(row.pid) ?? []));
  }

  if (!options) {
    return { app: { rssKib: app.rssKib, cpu: app.cpu }, helpers, hosted };
  }

  // Also attribute any detached/launchd-adopted waylode-ptyd processes.
  if (options.ptydPids) {
    const byPid = new Map(rows.map((r) => [r.pid, r]));
    for (const pid of options.ptydPids) {
      const row = byPid.get(pid);
      if (row && !seenPtydPids.has(row.pid)) {
        seenPtydPids.add(row.pid);
        ptydRows.push(row);
      }
    }
  } else {
    const beforeSet = options.beforePids ? new Set(options.beforePids) : null;
    for (const row of rows) {
      if (seenPtydPids.has(row.pid)) continue;
      if (beforeSet && beforeSet.has(row.pid)) continue;
      if (isPtydCommand(row.command)) {
        seenPtydPids.add(row.pid);
        ptydRows.push(row);
      }
    }
  }

  const webkitRows = attributeWebKitProcesses(rows, {
    beforePids: options.beforePids,
    explicitPids: options.explicitWebKitPids,
  });

  const appFootprint = options.footprintByPid?.get(root) ?? null;
  const appRusage = options.rusageByPid?.get(root) ?? null;

  return {
    app: {
      pid: root,
      rssKib: app.rssKib,
      cpu: app.cpu,
      physFootprintBytes: appFootprint?.physFootprintBytes ?? null,
      physFootprintPeakBytes: appFootprint?.physFootprintPeakBytes ?? null,
    },
    ptyd: aggregateGroup(ptydRows, options.footprintByPid),
    webkit: {
      webContent: aggregateGroup(webkitRows.webContent, options.footprintByPid),
      gpu: aggregateGroup(webkitRows.gpu, options.footprintByPid),
      networking: aggregateGroup(webkitRows.networking, options.footprintByPid),
    },
    helpers,
    hosted,
    rusage: appRusage,
  };
}

/**
 * Least-squares slope of `ys` over `xs`.
 * @param {number[]} xs
 * @param {number[]} ys
 * @returns {number | null}
 */
export function linearSlope(xs, ys) {
  if (xs.length < 2 || xs.length !== ys.length) return null;
  const meanX = xs.reduce((a, b) => a + b, 0) / xs.length;
  const meanY = ys.reduce((a, b) => a + b, 0) / ys.length;
  let num = 0;
  let den = 0;
  for (let i = 0; i < ys.length; i++) {
    num += (xs[i] - meanX) * (ys[i] - meanY);
    den += (xs[i] - meanX) ** 2;
  }
  return den === 0 ? null : num / den;
}

/**
 * Compute mean interrupt and package-idle wakeup rates across samples carrying
 * `rusage` counters.
 *
 * @param {{ t: number, rusage?: RusageWakeups | null }[]} samples
 */
export function computeWakeupRates(samples) {
  const valid = samples.filter((s) => s.rusage && typeof s.rusage.interruptWakeups === "number");
  if (valid.length < 2) return null;
  const first = valid[0];
  const last = valid[valid.length - 1];
  const secs = (last.t - first.t) / 1_000;
  if (!(secs > 0) || !first.rusage || !last.rusage) return null;
  const dInterrupt = Math.max(0, last.rusage.interruptWakeups - first.rusage.interruptWakeups);
  const dPkgIdle = Math.max(0, last.rusage.pkgIdleWakeups - first.rusage.pkgIdleWakeups);
  return {
    windowSeconds: secs,
    interruptWakeupsPerSec: dInterrupt / secs,
    pkgIdleWakeupsPerSec: dPkgIdle / secs,
  };
}

const BYTES_PER_MIB = 1024 * 1024;

/**
 * @param {any[]} samples
 */
export function summarize(samples) {
  if (samples.length === 0) return { samples: 0 };
  const rss = samples.map((s) => s.app.rssKib);
  const hours = samples.map((s) => (s.t - samples[0].t) / 3_600_000);
  const rssSlopeKib = linearSlope(hours, rss);
  const hasWebKit = samples.some((s) => s.webkit != null);

  /** @type {Record<string, any>} */
  const summary = {
    samples: samples.length,
    hours: hours[hours.length - 1],
    appRssMib: {
      first: rss[0] / 1024,
      last: rss[rss.length - 1] / 1024,
      min: Math.min(...rss) / 1024,
      max: Math.max(...rss) / 1024,
    },
    appRssSlopeMibPerHour: rssSlopeKib === null ? null : rssSlopeKib / 1024,
    appCpuMean: samples.reduce((a, s) => a + s.app.cpu, 0) / samples.length,
    notMeasured: hasWebKit
      ? null
      : "WKWebView content/networking processes (launchd children, not attributable by ps)",
  };

  if (hasWebKit) {
    summary.webkitAttributed = true;
    /** @type {Record<string, any>} */
    const webkitSummary = {};
    for (const role of ["webContent", "gpu", "networking"]) {
      const groupSamples = samples.map((s) => s.webkit?.[role]).filter(Boolean);
      const roleRss = groupSamples.map((g) => g.rssKib / 1024);
      const rolePhys = groupSamples
        .map((g) => g.physFootprintBytes)
        .filter((v) => typeof v === "number")
        .map((v) => v / BYTES_PER_MIB);
      const roleDirty = groupSamples
        .map((g) => g.dirtyBytes)
        .filter((v) => typeof v === "number")
        .map((v) => v / BYTES_PER_MIB);
      webkitSummary[role] = {
        rssMibMean: roleRss.length ? roleRss.reduce((a, b) => a + b, 0) / roleRss.length : 0,
        physFootprintMibMean: rolePhys.length ? rolePhys.reduce((a, b) => a + b, 0) / rolePhys.length : null,
        dirtyMibMean: roleDirty.length ? roleDirty.reduce((a, b) => a + b, 0) / roleDirty.length : null,
        cpuMean: groupSamples.length ? groupSamples.reduce((a, g) => a + g.cpu, 0) / groupSamples.length : 0,
      };
    }
    summary.webkit = webkitSummary;

    // Combined App + WebContent phys_footprint slope in MiB/hour for soak tracking.
    /** @type {number[]} */
    const combinedHours = [];
    /** @type {number[]} */
    const combinedPhysMib = [];
    /** @type {number[]} */
    const dirtyWcGpuMib = [];
    for (let i = 0; i < samples.length; i++) {
      const s = samples[i];
      const appPhys = s.app?.physFootprintBytes;
      const wcPhys = s.webkit?.webContent?.physFootprintBytes;
      if (typeof appPhys === "number" && typeof wcPhys === "number") {
        combinedHours.push(hours[i]);
        combinedPhysMib.push((appPhys + wcPhys) / BYTES_PER_MIB);
      }
      const wcDirty = s.webkit?.webContent?.dirtyBytes;
      const gpuDirty = s.webkit?.gpu?.dirtyBytes;
      if (typeof wcDirty === "number" || typeof gpuDirty === "number") {
        dirtyWcGpuMib.push(((wcDirty ?? 0) + (gpuDirty ?? 0)) / BYTES_PER_MIB);
      }
    }
    if (combinedPhysMib.length > 0) {
      summary.appPlusWebContentPhysFootprintMib = {
        first: combinedPhysMib[0],
        last: combinedPhysMib[combinedPhysMib.length - 1],
        min: Math.min(...combinedPhysMib),
        max: Math.max(...combinedPhysMib),
      };
      summary.appPlusWebContentPhysFootprintSlopeMibPerHour = linearSlope(combinedHours, combinedPhysMib);
    }
    if (dirtyWcGpuMib.length > 0) {
      summary.dirtyWebContentPlusGpuMibMean =
        dirtyWcGpuMib.reduce((a, b) => a + b, 0) / dirtyWcGpuMib.length;
      summary.dirtyWebContentPlusGpuMibMax = Math.max(...dirtyWcGpuMib);
    }
  }

  if (samples.some((s) => s.ptyd != null)) {
    const ptydSamples = samples.map((s) => s.ptyd).filter(Boolean);
    const ptydPhys = ptydSamples
      .map((p) => p.physFootprintBytes)
      .filter((v) => typeof v === "number")
      .map((v) => v / BYTES_PER_MIB);
    summary.ptyd = {
      rssMibMean: ptydSamples.reduce((a, p) => a + p.rssKib / 1024, 0) / ptydSamples.length,
      physFootprintMibMean: ptydPhys.length ? ptydPhys.reduce((a, b) => a + b, 0) / ptydPhys.length : null,
      cpuMean: ptydSamples.reduce((a, p) => a + p.cpu, 0) / ptydSamples.length,
    };
  }

  const wakeups = computeWakeupRates(samples);
  if (wakeups) {
    summary.wakeups = wakeups;
  }

  return summary;
}

/** @param {string | null | undefined} text */
function parseDuration(text) {
  const match = /^(\d+(?:\.\d+)?)(s|m|h)$/.exec(text ?? "");
  if (!match) throw new Error(`--duration must look like 90s, 30m or 8h, not ${text}`);
  const unit = /** @type {"s" | "m" | "h"} */ (match[2]);
  return Number(match[1]) * { s: 1_000, m: 60_000, h: 3_600_000 }[unit];
}

/** @param {Row[]} rows */
export function findApp(rows) {
  const waylode = rows.filter((row) => row.command.endsWith(APP_SUFFIX));
  if (waylode.length === 1) return waylode[0].pid;
  if (waylode.length > 1) throw new Error(`expected one running ${APP_SUFFIX}, found ${waylode.length}`);
  const legacy = rows.filter((row) => row.command.endsWith(LEGACY_APP_SUFFIX));
  if (legacy.length === 1) return legacy[0].pid;
  throw new Error(`expected one running ${APP_SUFFIX}, found 0`);
}

/** @param {string[]} argv */
async function main(argv) {
  /** @param {string} name @param {string | null} fallback */
  const arg = (name, fallback) => {
    const i = argv.indexOf(name);
    return i === -1 ? fallback : argv[i + 1];
  };
  /** @param {string} name */
  const hasFlag = (name) => argv.includes(name);
  const durationMs = parseDuration(arg("--duration", "10m"));
  const intervalMs = Number(arg("--interval", "60")) * 1_000;
  const out = arg("--out", null);
  const useFootprint = hasFlag("--footprint");
  const useRusage = hasFlag("--rusage");
  const beforePidsFile = arg("--before-pids-file", null);
  const beforePids = beforePidsFile
    ? /** @type {number[]} */ (JSON.parse(readFileSync(beforePidsFile, "utf8")))
    : undefined;

  if (!(intervalMs >= 1_000)) throw new Error("--interval must be at least 1 second");
  const ps = () => parsePs(execFileSync("ps", ["-A", "-o", "pid=,ppid=,rss=,%cpu=,comm="], { encoding: "utf8" }));
  const root = Number(arg("--pid", "")) || findApp(ps());
  /** @type {any[]} */
  const samples = [];
  const end = Date.now() + durationMs;
  for (;;) {
    const rows = ps();
    const useExtended = useFootprint || useRusage || beforePids !== undefined;
    let tree;
    if (useExtended) {
      const webkitRows = attributeWebKitProcesses(rows, { beforePids });
      /** @type {Map<number, FootprintMetrics>} */
      const footprintByPid = new Map();
      if (useFootprint) {
        const targetPids = new Set([
          root,
          ...webkitRows.webContent.map((r) => r.pid),
          ...webkitRows.gpu.map((r) => r.pid),
          ...webkitRows.networking.map((r) => r.pid),
          ...rows.filter((r) => isPtydCommand(r.command)).map((r) => r.pid),
        ]);
        for (const pid of targetPids) {
          const fp = sampleFootprintForPid(pid);
          if (fp) footprintByPid.set(pid, fp);
        }
      }
      /** @type {Map<number, RusageWakeups>} */
      const rusageByPid = new Map();
      if (useRusage) {
        const ru = sampleRusageWakeups(root);
        if (ru) rusageByPid.set(root, ru);
      }
      tree = sampleTree(rows, root, {
        beforePids,
        footprintByPid,
        rusageByPid,
      });
    } else {
      tree = sampleTree(rows, root);
    }

    if (!tree) {
      // The app exiting mid-soak is a result, not a gap to paper over.
      console.error(`process ${root} exited after ${samples.length} sample(s)`);
      break;
    }
    const sample = { t: Date.now(), ...tree };
    samples.push(sample);
    if (out) appendFileSync(out, `${JSON.stringify(sample)}\n`);
    if (Date.now() + intervalMs > end) break;
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
  console.log(JSON.stringify(summarize(samples), null, 2));
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main(process.argv.slice(2)).catch((error) => {
    console.error(error instanceof Error ? error.message : error);
    process.exit(1);
  });
}
