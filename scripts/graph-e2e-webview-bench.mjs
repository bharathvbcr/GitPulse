#!/usr/bin/env node
/**
 * Measures real browser / WebKit `JSON.parse` + canvas first-paint latency on
 * a 100,000-commit `CommitGraphPayload` and writes a schema-1 bench report JSON
 * compatible with `scripts/bench-compare.mjs`.
 *
 * Uses `chromeLaunch` from `scripts/browser-regressions.mjs` (and macOS
 * WKWebView via `scripts/webkit-regressions.swift` when `--engine webkit` is
 * passed).
 *
 * Usage:
 *   node scripts/graph-e2e-webview-bench.mjs [--smoke] [--engine chrome|webkit]
 *        [--payload <path>] [--json <path>]
 */
import { execFile, spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";
import { chromeBinary, chromeLaunch } from "./browser-regressions.mjs";
import { allowWebkitPage } from "./webkit-allow-list.mjs";

const BENCH_NAME = "graph_e2e_webview";
const TOTAL_COMMITS = 100_000;

/** @param {number[]} sorted @param {number} q */
function percentile(sorted, q) {
  const rank = Math.round((sorted.length - 1) * q);
  return sorted[Math.min(sorted.length - 1, Math.max(0, rank))];
}

/**
 * Generates a realistic 100,000-row `CommitGraphPayload` JSON buffer matching
 * `src-tauri/benches/graph_e2e.rs` when no pre-serialized payload file is given.
 */
function buildSyntheticPayloadJson(count = TOTAL_COMMITS) {
  const parts = ['{"rows":['];
  for (let i = 0; i < count; i += 1) {
    const id = (count - i).toString(16).padStart(40, "0");
    const isMerge = i % 12 === 0 && i + 4 < count;
    const lane = i % 12 >= 1 && i % 12 <= 3 ? 1 : 0;
    const nextId = i + 1 < count ? (count - i - 1).toString(16).padStart(40, "0") : null;
    const secondParent = isMerge ? (count - i - 4).toString(16).padStart(40, "0") : null;
    const parentIds = nextId
      ? secondParent
        ? `["${nextId}","${secondParent}"]`
        : `["${nextId}"]`
      : "[]";
    const connections = nextId
      ? isMerge
        ? `[{"from_lane":0,"to_lane":0,"to_row_offset":4,"is_merge":false,"color_index":0,"is_dangling":false},{"from_lane":0,"to_lane":1,"to_row_offset":1,"is_merge":true,"color_index":1,"is_dangling":false}]`
        : `[{"from_lane":${lane},"to_lane":${lane},"to_row_offset":1,"is_merge":false,"color_index":${lane},"is_dangling":false}]`
      : "[]";
    if (i > 0) parts.push(",");
    parts.push(
      `{"id":"${id}","parent_ids":${parentIds},"summary":"fix(graph): keep lane ${count - i} straight across the merge window","author_name":"Ada Lovelace","author_email":"ada.lovelace@example.com","timestamp":${1700000000 + (count - i) * 60},"lane":${lane},"color_index":${lane},"active_lanes":[0${lane ? ",1" : ""}],"active_lane_colors":[0${lane ? ",1" : ""}],"connections":${connections},"is_merge":${isMerge},"is_root":${i === count - 1},"is_mainline":${lane === 0}}`,
    );
  }
  const headId = count.toString(16).padStart(40, "0");
  parts.push(
    `],"head_id":"${headId}","refs":[{"name":"main","kind":"local","commit_id":"${headId}","is_head":true}],"has_more":false,"warnings":[],"notices":[],"mainline_id":"${headId}","mainline_name":"main","graph_token":null,"unchanged":false,"window_unchanged":false}`,
  );
  return Buffer.from(parts.join(""), "utf8");
}

function parseArgs(argv) {
  const out = {
    smoke: false,
    engine: process.platform === "darwin" ? "webkit" : "chrome",
    payload: process.env.GITPULSE_GRAPH_E2E_PAYLOAD || null,
    json: null,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--smoke") out.smoke = true;
    else if (arg === "--engine") out.engine = argv[++i];
    else if (arg === "--payload") out.payload = argv[++i];
    else if (arg === "--json") out.json = argv[++i];
    else throw new Error(`unknown argument ${arg}`);
  }
  if (!out.json && process.env.GITPULSE_BENCH_JSON_DIR) {
    out.json = path.join(process.env.GITPULSE_BENCH_JSON_DIR, `${BENCH_NAME}.json`);
  }
  return out;
}

async function run() {
  const args = parseArgs(process.argv.slice(2));
  const samples = args.smoke ? 3 : 7;
  const warmup = 1;
  const deadlineSeconds = 120;
  const startedAt = Date.now();

  const payloadBuf =
    args.payload && existsSync(args.payload)
      ? readFileSync(args.payload)
      : buildSyntheticPayloadJson(TOTAL_COMMITS);

  const profile = await mkdtemp(path.join(os.tmpdir(), "gitpulse-graph-e2e-"));
  const reportPath = `/__gp_result/${randomUUID()}`;
  /** @type {import("node:child_process").ChildProcess | undefined} */
  let browser;
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let timer;
  /** @type {(html: string) => void} */
  let deliver = () => {};
  const verdict = new Promise((resolve, reject) => {
    deliver = resolve;
    timer = setTimeout(
      () => reject(new Error(`no verdict in ${deadlineSeconds}s`)),
      deadlineSeconds * 1000,
    );
  });
  verdict.catch(() => {});

  /** @type {import("vite").Plugin} */
  const plugin = {
    name: "graph-e2e-webview-bench",
    configureServer(server) {
      server.middlewares.use("/__gp_payload", (_req, res) => {
        res.setHeader("content-type", "application/json; charset=utf-8");
        res.end(payloadBuf);
      });
      server.middlewares.use(reportPath, (req, res) => {
        let html = "";
        req.setEncoding("utf8");
        req.on("data", (chunk) => {
          html += chunk;
        });
        req.on("end", () => {
          res.end("ok");
          deliver(html);
        });
      });
    },
  };

  const server = await createServer({
    plugins: [plugin],
    cacheDir: path.join(profile, "vite-cache"),
    server: { host: "127.0.0.1", port: 0, strictPort: false, hmr: false },
    logLevel: "error",
  });

  try {
    await server.listen();
    const address = server.httpServer?.address();
    if (!address || typeof address === "string") throw new Error("Vite did not bind a port");
    const page = "/harness/graph-e2e-bench.html";
    const url = `http://127.0.0.1:${address.port}${page}?check=1&report=${reportPath}&samples=${samples}&warmup=${warmup}`;

    if (args.engine === "webkit") {
      if (process.platform !== "darwin") throw new Error("webkit engine requires macOS");
      const source = fileURLToPath(new URL("./webkit-regressions.swift", import.meta.url));
      const patched = allowWebkitPage(readFileSync(source, "utf8"), page);
      const copy = path.join(profile, "webkit-measure.swift");
      writeFileSync(copy, patched);
      browser = execFile(
        "xcrun",
        ["swift", copy, url, String(deadlineSeconds + 5)],
        { timeout: (deadlineSeconds + 5) * 1000, maxBuffer: 1 << 20, killSignal: "SIGKILL" },
      );
    } else {
      const launch = chromeLaunch(chromeBinary(), profile, url);
      browser = spawn(launch.file, launch.args, { stdio: "ignore", detached: true });
    }

    const html = await verdict;
    const encoded = /data-gp-result="([^"]*)"/.exec(html)?.[1];
    if (!encoded) throw new Error("browser did not report data-gp-result");
    const result = JSON.parse(decodeURIComponent(encoded));
    if (result.errors?.length) {
      throw new Error(`browser errors: ${result.errors.join("; ")}`);
    }
    const rawRows = JSON.parse(result.diagnostics);
    const loadavg = os.loadavg();
    const cpus = os.cpus().length || 1;
    const hostLoadRatio = loadavg[0] / cpus;
    const osName = process.platform === "darwin" ? "macos" : process.platform;
    const archName = process.arch === "arm64" ? "aarch64" : process.arch === "x64" ? "x86_64" : process.arch;
    const runnerClass = process.env.GITPULSE_BENCH_RUNNER_CLASS || `local-${osName}-${archName}`;

    /** @type {Record<string, any>} */
    const rows = {};
    for (const r of rawRows) {
      const sorted = [...r.ns].sort((a, b) => a - b);
      rows[r.name] = {
        n: sorted.length,
        time_gated: true,
        min_ns: sorted[0],
        p50_ns: percentile(sorted, 0.5),
        p95_ns: percentile(sorted, 0.95),
        max_ns: sorted[sorted.length - 1],
        counters: r.counters,
        metrics: {},
        metric_ranges: {},
      };
    }

    const report = {
      schema: 1,
      bench: BENCH_NAME,
      commit: process.env.GITHUB_SHA || null,
      dirty: false,
      os: osName,
      arch: archName,
      cpu_count: cpus,
      host_load_ratio: hostLoadRatio,
      host_loaded: hostLoadRatio > 1.0,
      runner_class: runnerClass,
      smoke: args.smoke,
      wall_seconds: (Date.now() - startedAt) / 1000,
      host: {
        start: { load: { status: "value", value: loadavg } },
        end: { load: { status: "value", value: os.loadavg() } },
      },
      notes: [
        `engine=${args.engine}, payload_bytes=${payloadBuf.byteLength}, source=${args.payload && existsSync(args.payload) ? "graph_e2e_payload" : "synthetic_100k"}`,
      ],
      rows,
    };

    console.log(`bench    : ${BENCH_NAME}${args.smoke ? " (smoke)" : ""} (${args.engine})`);
    for (const [name, row] of Object.entries(rows)) {
      console.log(
        `  ${name.padEnd(34)} n=${row.n}  min=${(row.min_ns / 1e6).toFixed(2)}ms  p50=${(row.p50_ns / 1e6).toFixed(2)}ms  p95=${(row.p95_ns / 1e6).toFixed(2)}ms`,
      );
    }

    if (args.json) {
      mkdirSync(path.dirname(args.json), { recursive: true });
      writeFileSync(args.json, `${JSON.stringify(report, null, 2)}\n`);
      console.log(`json     : ${args.json}`);
    }
  } finally {
    clearTimeout(timer);
    if (browser && browser.exitCode === null && browser.signalCode === null) {
      const closed = new Promise((resolve) => browser?.once("close", resolve));
      if (args.engine === "chrome" && browser.pid) {
        try {
          process.kill(-browser.pid, "SIGKILL");
        } catch {
          browser.kill("SIGKILL");
        }
      } else {
        browser.kill("SIGKILL");
      }
      await closed;
    }
    await server.close();
    await rm(profile, { recursive: true, force: true, maxRetries: 3 });
  }
}

run().catch((error) => {
  console.error(`graph-e2e-webview-bench: ${error instanceof Error ? error.message : String(error)}`);
  process.exitCode = 1;
});
