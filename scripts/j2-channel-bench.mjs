#!/usr/bin/env node
/**
 * End-to-end J2 terminal channel delivery benchmark (`eval` vs `fetch`).
 *
 * Mirrors the two raw-frame paths in `src-tauri/framework/tauri/src/ipc/channel.rs`:
 *   - `eval`:  serializes raw bytes as a JSON number array and delivers via
 *              `webview.eval("... new Uint8Array([...]).buffer ...")`
 *   - `fetch`: queues raw bytes in Rust/host memory and triggers a loopback
 *              `fetch` returning an `ArrayBuffer`
 *
 * Usage:
 *   node scripts/j2-channel-bench.mjs [--engine wkwebview|chrome] [--frames 60] [--sets 2] [--out docs/perf-data/j2-channel-bench.txt]
 *
 * Defaults:
 *   - sizes: 64, 256, 512, 1024, 4096 bytes
 *   - rates: interactive (60 fps), burst (500 fps)
 *   - ABBA interleaving per (rate, size) set: eval, fetch, fetch, eval
 *   - engine: `wkwebview` on macOS, `chrome` on Linux/other (headless Chrome via CDP)
 */

import { execFile, spawn } from "node:child_process";
import { writeFileSync, mkdirSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_SIZES = [64, 256, 512, 1024, 4096];
export const DEFAULT_RATES = [
  { name: "interactive", fps: 60 },
  { name: "burst", fps: 500 },
];

/**
 * @typedef {{ sizes: number[], rates: Array<{ name: string, fps: number }>, frames: number, sets: number }} BenchConfig
 */

/** @param {string[]} argv @param {string} name @param {string} fallback */
export function parseArg(argv, name, fallback) {
  const idx = argv.indexOf(`--${name}`);
  return idx === -1 || idx + 1 >= argv.length ? fallback : argv[idx + 1];
}

/** @param {number[]} values */
export function computeStats(values) {
  if (!values.length) {
    return { n: 0, min: 0, p50: 0, p99: 0, max: 0, mean: 0 };
  }
  const sorted = [...values].sort((a, b) => a - b);
  const pick = (/** @type {number} */ q) => sorted[Math.min(sorted.length - 1, Math.max(0, Math.ceil(q * sorted.length) - 1))];
  const mean = sorted.reduce((acc, v) => acc + v, 0) / sorted.length;
  return {
    n: sorted.length,
    min: sorted[0],
    p50: pick(0.5),
    p99: pick(0.99),
    max: sorted[sorted.length - 1],
    mean,
  };
}

/**
 * Recommends the crossover threshold (in bytes) below which `eval` beats `fetch`,
 * based on median per-frame JS/delivery latency across measured frame sizes.
 * Returns `0` if `fetch` wins at every size, or the smallest size where `fetch <= eval`.
 *
 * @param {Array<{ size: number, evalP50: number, fetchP50: number }>} rows
 */
export function recommendCrossover(rows) {
  const ordered = [...rows].sort((a, b) => a.size - b.size);
  for (const row of ordered) {
    if (row.fetchP50 <= row.evalP50) {
      return row.size;
    }
  }
  return ordered.length ? ordered[ordered.length - 1].size : 1024;
}

/**
 * Aggregates raw block measurements into a Markdown + plain-text report.
 * @param {{ engine: string, platform: string, cpu: string, loadavg: number[], frames: number, sets: number, command: string, blocks: Array<{ size: number, rate: string, fps: number, set: number, arm: string, frames: number, wallUsPerFrame: number, jsUs: number[] }> }} run
 */
export function renderReport(run) {
  const lines = [
    `date: ${new Date().toISOString()}`,
    `engine: ${run.engine}`,
    `platform: ${run.platform}`,
    `cpu: ${run.cpu}`,
    `loadavg: ${run.loadavg.map((v) => v.toFixed(2)).join(" ")}`,
    `command: ${run.command}`,
    `frames_per_block: ${run.frames}, abba_sets: ${run.sets}`,
    "",
  ];

  const rates = [...new Set(run.blocks.map((b) => b.rate))];
  const sizes = [...new Set(run.blocks.map((b) => b.size))].sort((a, b) => a - b);

  for (const rate of rates) {
    const fps = run.blocks.find((b) => b.rate === rate)?.fps ?? 0;
    lines.push(`## Rate: ${rate} (${fps} fps)`);
    lines.push("");
    lines.push("| size (B) | eval p50 (us) | eval p99 (us) | fetch p50 (us) | fetch p99 (us) | faster |");
    lines.push("| --- | --- | --- | --- | --- | --- |");
    const rateRows = [];
    for (const size of sizes) {
      const evalSamples = run.blocks
        .filter((b) => b.rate === rate && b.size === size && b.arm === "eval")
        .flatMap((b) => b.jsUs);
      const fetchSamples = run.blocks
        .filter((b) => b.rate === rate && b.size === size && b.arm === "fetch")
        .flatMap((b) => b.jsUs);
      const eStats = computeStats(evalSamples);
      const fStats = computeStats(fetchSamples);
      const winner = eStats.p50 <= fStats.p50 ? "eval" : "fetch";
      rateRows.push({ size, evalP50: eStats.p50, fetchP50: fStats.p50 });
      lines.push(
        `| ${size} | ${eStats.p50.toFixed(1)} | ${eStats.p99.toFixed(1)} | ${fStats.p50.toFixed(1)} | ${fStats.p99.toFixed(1)} | ${winner} |`,
      );
    }
    const crossover = recommendCrossover(rateRows);
    lines.push("");
    lines.push(`recommended_crossover_${rate}_bytes: ${crossover}`);
    lines.push("");
  }

  return lines.join("\n");
}

function buildBenchPageHtml() {
  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Waylode J2 Channel Bench</title></head>
<body>
<script>
  window.__j2Expected = 0;
  window.__j2Latencies = [];
  window.__j2Bytes = 0;
  window.__j2DonePromise = null;
  window.__j2ResolveDone = null;

  window.__j2Reset = function (expected) {
    window.__j2Expected = expected;
    window.__j2Latencies = [];
    window.__j2Bytes = 0;
    window.__j2DonePromise = new Promise((resolve) => {
      window.__j2ResolveDone = resolve;
    });
  };

  window.__j2Deliver = function (frame) {
    const start = performance.now();
    const view = new Uint8Array(frame.message);
    window.__j2Bytes += view.byteLength;
    const elapsedUs = (performance.now() - start) * 1000;
    window.__j2Latencies.push(typeof frame.hostStartMs === "number"
      ? Math.max(0, (performance.now() - frame.hostStartMs) * 1000)
      : elapsedUs);
    if (window.__j2Latencies.length >= window.__j2Expected) {
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.j2Done) {
        window.webkit.messageHandlers.j2Done.postMessage(window.__j2Latencies);
      }
      if (window.__j2ResolveDone) {
        window.__j2ResolveDone(window.__j2Latencies);
      }
    }
  };
</script>
</body>
</html>`;
}

/**
 * Runs the J2 benchmark inside headless Chrome via Chrome DevTools Protocol (CDP)
 * so the harness can be verified end-to-end on Linux where WKWebView is unavailable.
 */
/**
 * @param {string} baseUrl
 * @param {BenchConfig} config
 */
async function runChromeEngine(baseUrl, config) {
  const chromeBin = process.env.CHROME_BIN || "/usr/bin/google-chrome";
  const debugPort = 9222 + Math.floor(Math.random() * 1000);
  const chrome = spawn(
    chromeBin,
    [
      "--headless=new",
      "--no-sandbox",
      "--disable-gpu",
      `--remote-debugging-port=${debugPort}`,
      `${baseUrl}/__j2_page`,
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );

  try {
    // Poll CDP target list until ready
    let wsUrl = null;
    for (let attempt = 0; attempt < 50; attempt += 1) {
      try {
        const res = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
        const targets = await res.json();
        const page = targets.find((/** @type {any} */ t) => t.type === "page" && t.webSocketDebuggerUrl);
        if (page) {
          wsUrl = page.webSocketDebuggerUrl;
          break;
        }
      } catch {
        // retry
      }
      await new Promise((r) => setTimeout(r, 100));
    }
    if (!wsUrl) {
      throw new Error("Could not connect to headless Chrome CDP endpoint");
    }

    const ws = new WebSocket(wsUrl);
    await new Promise((resolve, reject) => {
      ws.addEventListener("open", resolve, { once: true });
      ws.addEventListener("error", reject, { once: true });
    });

    let nextId = 1;
    /** @type {Map<number, { resolve: Function, reject: Function }>} */
    const pending = new Map();
    ws.addEventListener("message", (event) => {
      const msg = JSON.parse(String(event.data));
      const entry = msg.id ? pending.get(msg.id) : undefined;
      if (entry) {
        const { resolve, reject } = entry;
        pending.delete(msg.id);
        if (msg.error) reject(new Error(msg.error.message));
        else resolve(msg.result);
      }
    });

    /**
     * @param {string} method
     * @param {Record<string, unknown>} [params]
     * @returns {Promise<any>}
     */
    const cdp = (method, params = {}) =>
      new Promise((resolve, reject) => {
        const id = nextId++;
        pending.set(id, { resolve, reject });
        ws.send(JSON.stringify({ id, method, params }));
      });

    // Wait until page script has loaded
    for (let i = 0; i < 30; i += 1) {
      const r = await cdp("Runtime.evaluate", {
        expression: "typeof window.__j2Reset === 'function'",
        returnByValue: true,
      });
      if (r?.result?.value === true) break;
      await new Promise((res) => setTimeout(res, 50));
    }

    const blocks = [];
    for (const rate of config.rates) {
      const intervalMs = 1000 / Math.max(1, rate.fps);
      for (const size of config.sizes) {
        const payload = Array.from({ length: size }, (_, i) => (i * 31 + 7) & 0xff);
        const jsonArray = JSON.stringify(payload);
        for (let setIdx = 0; setIdx < config.sets; setIdx += 1) {
          for (const arm of ["eval", "fetch", "fetch", "eval"]) {
            await cdp("Runtime.evaluate", {
              expression: `window.__j2Reset(${config.frames});`,
            });
            const blockStart = performance.now();
            const perFrameUs = [];
            for (let idx = 0; idx < config.frames; idx += 1) {
              const t0 = performance.now();
              const expr =
                arm === "eval"
                  ? `window.__j2Deliver({ message: new Uint8Array(${jsonArray}).buffer, index: ${idx} });`
                  : `fetch('/__j2_fetch?size=${size}&idx=${idx}').then(r => r.arrayBuffer()).then(b => window.__j2Deliver({ message: b, index: ${idx} }));`;
              await cdp("Runtime.evaluate", { expression: expr, awaitPromise: arm === "fetch" });
              perFrameUs.push((performance.now() - t0) * 1000);
              const sleepMs = intervalMs - (performance.now() - t0);
              if (sleepMs > 1 && rate.name === "interactive") {
                await new Promise((r) => setTimeout(r, Math.min(sleepMs, 16)));
              }
            }
            const wallUsPerFrame = ((performance.now() - blockStart) * 1000) / Math.max(1, config.frames);
            blocks.push({
              size,
              rate: rate.name,
              fps: rate.fps,
              set: setIdx,
              arm,
              frames: config.frames,
              wallUsPerFrame,
              jsUs: perFrameUs,
            });
          }
        }
      }
    }

    ws.close();
    return { engine: "chrome-cdp", blocks };
  } finally {
    chrome.kill("SIGKILL");
  }
}

/**
 * @param {string} baseUrl
 * @param {BenchConfig} config
 * @param {Promise<unknown>} donePromise
 */
async function runWkWebViewEngine(baseUrl, config, donePromise) {
  if (process.platform !== "darwin") {
    throw new Error("WKWebView engine requires macOS (use --engine chrome on Linux)");
  }
  const swiftPath = fileURLToPath(new URL("./j2-channel-bench.swift", import.meta.url));
  const child = execFile(
    "xcrun",
    ["swift", swiftPath, baseUrl, JSON.stringify(config), "300"],
    { maxBuffer: 8 * 1024 * 1024, killSignal: "SIGKILL" },
  );
  const exited = new Promise((_, reject) =>
    child.once("exit", (code) => {
      if (code !== 0) reject(new Error(`j2-channel-bench.swift exited with code ${code}`));
    }),
  );
  try {
    return await Promise.race([donePromise, exited]);
  } finally {
    if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
  }
}

async function main() {
  const defaultEngine = process.platform === "darwin" ? "wkwebview" : "chrome";
  const engine = parseArg(process.argv, "engine", defaultEngine);
  const frames = Number(parseArg(process.argv, "frames", "30"));
  const sets = Number(parseArg(process.argv, "sets", "2"));
  const outPath = parseArg(process.argv, "out", "");

  const config = {
    sizes: DEFAULT_SIZES,
    rates: DEFAULT_RATES,
    frames,
    sets,
  };

  /** @type {Map<number, Buffer>} */
  const payloadBuffers = new Map();
  for (const size of DEFAULT_SIZES) {
    const buf = Buffer.allocUnsafe(size);
    for (let i = 0; i < size; i += 1) buf[i] = (i * 31 + 7) & 0xff;
    payloadBuffers.set(size, buf);
  }

  /** @type {(report: unknown) => void} */
  let resolveReport = () => {};
  const reportPromise = new Promise((resolve) => {
    resolveReport = resolve;
  });

  const pageHtml = buildBenchPageHtml();
  const server = http.createServer((req, res) => {
    const url = new URL(req.url || "/", "http://127.0.0.1");
    // The request's route, not a filesystem path.
    const { pathname: route } = url;
    if (route === "/__j2_page") {
      res.writeHead(200, { "Content-Type": "text/html; charset=utf-8" });
      res.end(pageHtml);
      return;
    }
    if (route === "/__j2_fetch") {
      // Only a size the bench prepared is served: the request names the size,
      // and allocating whatever it names would let one request ask for any
      // amount of memory.
      const size = Number(url.searchParams.get("size") || "64");
      const buf = payloadBuffers.get(size);
      if (!buf) {
        res.writeHead(400, { "Content-Type": "text/plain; charset=utf-8" });
        res.end(`unknown payload size; expected one of ${[...payloadBuffers.keys()].join(", ")}`);
        return;
      }
      res.writeHead(200, {
        "Content-Type": "application/octet-stream",
        "Content-Length": String(buf.length),
        "Cache-Control": "no-store",
      });
      res.end(buf);
      return;
    }
    if (route === "/__j2_report" && req.method === "POST") {
      let body = "";
      req.setEncoding("utf8");
      req.on("data", (chunk) => {
        body += chunk;
      });
      req.on("end", () => {
        res.writeHead(200);
        res.end("ok");
        resolveReport(JSON.parse(body));
      });
      return;
    }
    res.writeHead(404);
    res.end("not found");
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve(undefined)));
  const address = server.address();
  if (!address || typeof address === "string") {
    server.close();
    throw new Error("Could not bind loopback benchmark server");
  }
  const baseUrl = `http://127.0.0.1:${address.port}`;

  try {
    const raw =
      engine === "wkwebview"
        ? await runWkWebViewEngine(baseUrl, config, reportPromise)
        : await runChromeEngine(baseUrl, config);

    const report = renderReport({
      engine: raw.engine,
      platform: `${os.platform()} ${os.release()} (${os.arch()})`,
      cpu: os.cpus()[0]?.model || "unknown",
      loadavg: os.loadavg(),
      frames,
      sets,
      command: `node scripts/j2-channel-bench.mjs --engine ${engine} --frames ${frames} --sets ${sets}`,
      blocks: raw.blocks,
    });

    if (outPath) {
      mkdirSync(path.dirname(outPath), { recursive: true });
      writeFileSync(outPath, `${report}\n`, "utf8");
    }
    console.log(report);
  } finally {
    server.close();
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((err) => {
    console.error(err);
    process.exit(1);
  });
}
