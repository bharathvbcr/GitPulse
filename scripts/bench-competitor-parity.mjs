#!/usr/bin/env node
/**
 * Optional open-source competitor-parity benchmark runner.
 *
 * Strictly limited to public open-source repositories and locally installed
 * free/open-source builds (e.g. `git`, `waylode`, and optionally locally
 * installed OSS tools like `gitui`, `lazygit`, `tig`, `delta` if present on
 * PATH). Requires ZERO paid accounts, ZERO credentials, and NEVER publishes
 * unmeasured app-versus-app numbers.
 *
 * Runs interleaved A/B trials of common Git read/history tasks (e.g., 5k
 * topological commit log, status, branch listing) across available local OSS
 * tools, records min-of-N, p50, p95, `spread_ns`, and `noise_floor_ns` in
 * schema-1 JSON, and optionally renders a side-by-side Markdown methodology
 * table.
 *
 * Usage:
 *   node scripts/bench-competitor-parity.mjs [--repo <path>] [--rounds 5]
 *     [--smoke] [--json <path>] [--markdown <path>]
 */

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { defaultWaylodeBinary, summarizeNs } from "./bench-startup.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Checks whether a free local CLI tool is installed on PATH.
 * @param {string} bin
 */
export function probeLocalBinary(bin) {
  const res = spawnSync(bin, ["--version"], { encoding: "utf8", timeout: 5_000 });
  if (res.error || res.status !== 0) return null;
  return (res.stdout || res.stderr || "").trim().split("\n")[0] || "installed";
}

/**
 * Discovers free/open-source local tools available for parity comparison.
 * Never probes or requires paid/commercial accounts.
 * @param {string} [waylodeBin]
 */
export function discoverLocalOssTools(waylodeBin = defaultWaylodeBinary()) {
  /** @type {{ id: string, name: string, binary: string, version: string | null, license: string, kind: string, headless_runnable: boolean }[]} */
  const tools = [];
  const gitVer = probeLocalBinary("git");
  tools.push({
    id: "git",
    name: "Git CLI",
    binary: "git",
    version: gitVer,
    license: "GPL-2.0 (OSS)",
    kind: "cli",
    headless_runnable: true,
  });

  const waylodeVer = existsSync(waylodeBin) ? "local build" : null;
  tools.push({
    id: "waylode",
    name: "Waylode (local build)",
    binary: waylodeBin,
    version: waylodeVer,
    license: "MIT OR Apache-2.0 (OSS)",
    kind: "app+cli",
    headless_runnable: true,
  });

  for (const candidate of [
    { id: "git-town", name: "git-town", license: "MIT (OSS)", kind: "cli", headless_runnable: true },
    { id: "gix", name: "gitoxide (gix)", license: "MIT OR Apache-2.0 (OSS)", kind: "cli", headless_runnable: true },
    { id: "tig", name: "tig", license: "GPL-2.0 (OSS)", kind: "tui", headless_runnable: false },
    { id: "lazygit", name: "lazygit", license: "MIT (OSS)", kind: "tui", headless_runnable: false },
    { id: "gitui", name: "gitui", license: "MIT (OSS)", kind: "tui", headless_runnable: false },
  ]) {
    const version = probeLocalBinary(candidate.id);
    if (version) {
      tools.push({
        id: candidate.id,
        name: candidate.name,
        binary: candidate.id,
        version,
        license: candidate.license,
        kind: candidate.kind,
        headless_runnable: candidate.headless_runnable,
      });
    }
  }
  return tools;
}

/**
 * Builds the ordered list of benchmark cases for the discovered tools.
 * Includes mandatory Waylode `status` and `commit-graph` cases when `waylode`
 * is present, plus runnable headless OSS competitors (`git-town`, `gix`).
 *
 * @param {{ id: string, binary: string, version: string | null, headless_runnable?: boolean }[]} tools
 * @param {string} repo
 * @param {{ requireWaylode?: boolean }} [options]
 */
export function buildParityCases(tools, repo, options = {}) {
  const waylodeTool = tools.find((t) => t.id === "waylode");
  if (options.requireWaylode && !waylodeTool?.version) {
    throw new Error(
      `waylode binary not found at ${waylodeTool?.binary ?? "(unset)"}; pass --waylode-bin <path> or build waylode before running CI parity`,
    );
  }

  /** @type {{ name: string, tool: string, bin: string, args: string[] }[]} */
  const cases = [
    {
      name: "git log --topo-order -n 2000",
      tool: "git",
      bin: "git",
      args: ["log", "--topo-order", "-n", "2000", "--format=%H%x01%P%x01%ct%x01%s"],
    },
    {
      name: "git status --porcelain=v2",
      tool: "git",
      bin: "git",
      args: ["status", "--porcelain=v2", "--branch"],
    },
  ];

  if (waylodeTool?.version) {
    cases.push(
      {
        name: "waylode status --json",
        tool: "waylode",
        bin: waylodeTool.binary,
        args: ["status", "--repo", repo, "--json"],
      },
      {
        name: "waylode commit-graph --limit 2000 --json",
        tool: "waylode",
        bin: waylodeTool.binary,
        args: ["commit-graph", "--repo", repo, "--limit", "2000", "--json"],
      },
    );
  }

  const gitTown = tools.find((t) => t.id === "git-town" && t.version);
  if (gitTown) {
    cases.push({
      name: "git-town status",
      tool: "git-town",
      bin: gitTown.binary,
      args: ["status"],
    });
  }

  const gix = tools.find((t) => t.id === "gix" && t.version);
  if (gix) {
    cases.push({
      name: "gix status",
      tool: "gix",
      bin: gix.binary,
      args: ["status"],
    });
  }

  return cases;
}

/**
 * Measures one invocation of a command in nanoseconds.
 * @param {string} bin
 * @param {string[]} args
 * @param {string} cwd
 */
function timeCommand(bin, args, cwd) {
  const start = process.hrtime.bigint();
  const res = spawnSync(bin, args, { cwd, encoding: "utf8", maxBuffer: 64 * 1024 * 1024, timeout: 60_000 });
  const elapsedNs = Number(process.hrtime.bigint() - start);
  if (res.error) throw res.error;
  if (res.status !== 0) {
    throw new Error(`${bin} ${args.join(" ")} failed (exit ${res.status}): ${res.stderr}`);
  }
  return { elapsedNs, bytes: Buffer.byteLength(res.stdout ?? "", "utf8") };
}

/**
 * Formats a side-by-side Markdown methodology table from a parity report.
 * Only prints actually measured rows; unmeasured tools are explicitly marked
 * `not installed / not measured`.
 * @param {any} report
 */
export function renderParityMarkdown(report) {
  const lines = [
    "### Local Open-Source Parity Benchmark (Free / No-Account)",
    "",
    `- **Repository**: \`${report.methodology.repo}\` (HEAD \`${(report.commit ?? "unknown").slice(0, 12)}\`)`,
    `- **Host**: \`${report.runner_class}\` (${report.os}/${report.arch}, ${report.cpu_count} CPUs)`,
    `- **Interleaved A/B**: \`${report.methodology.interleaved_ab}\` · **Noise floor**: \`${(report.methodology.noise_floor_ns / 1e6).toFixed(2)} ms\``,
    `- **Paid accounts required**: \`0\` (local open-source tools only)`,
    "",
    "| Row | n | min | p50 | p95 | spread (p95 - min) | output bytes |",
    "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const [name, row] of Object.entries(report.rows)) {
    const r = /** @type {any} */ (row);
    const fmtMs = (/** @type {number} */ ns) => `${(ns / 1e6).toFixed(2)} ms`;
    lines.push(
      `| \`${name}\` | ${r.n} | ${fmtMs(r.min_ns)} | ${fmtMs(r.p50_ns)} | ${fmtMs(r.p95_ns)} | ${fmtMs(r.spread_ns)} | ${r.counters?.output_bytes ?? "—"} |`,
    );
  }
  lines.push("");
  return `${lines.join("\n")}\n`;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const opts = {
    repo: REPO_ROOT,
    rounds: 5,
    smoke: false,
    json: /** @type {string | null} */ (null),
    markdown: /** @type {string | null} */ (null),
    waylodeBin: defaultWaylodeBinary(),
    requireWaylode: process.env.CI === "true" || process.env.GITHUB_ACTIONS === "true",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--repo") opts.repo = path.resolve(next());
    else if (arg === "--rounds") opts.rounds = Number(next());
    else if (arg === "--smoke") {
      opts.smoke = true;
      opts.rounds = Math.min(opts.rounds, 3);
    } else if (arg === "--json") opts.json = path.resolve(next());
    else if (arg === "--markdown") opts.markdown = path.resolve(next());
    else if (arg === "--waylode-bin") opts.waylodeBin = path.resolve(next());
    else if (arg === "--require-waylode") opts.requireWaylode = true;
    else if (arg === "--allow-missing-waylode") opts.requireWaylode = false;
    else throw new Error(`unknown argument: ${arg}`);
  }
  return opts;
}

/** @param {string[]} argv */
export function main(argv) {
  const started = Date.now();
  const opts = parseArgs(argv);
  const tools = discoverLocalOssTools(opts.waylodeBin);
  const gitTool = tools.find((t) => t.id === "git");
  if (!gitTool?.version) {
    console.error("bench-competitor-parity: git CLI not found on PATH");
    return 2;
  }

  let cases;
  try {
    cases = buildParityCases(tools, opts.repo, { requireWaylode: opts.requireWaylode });
  } catch (error) {
    console.error(`bench-competitor-parity: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }

  const headRes = spawnSync("git", ["rev-parse", "HEAD"], { cwd: opts.repo, encoding: "utf8" });
  const commit = headRes.status === 0 ? headRes.stdout.trim() : null;

  // Null A/A interleaved rounds on `git rev-parse HEAD` for noise floor.
  const nullA = [];
  const nullB = [];
  for (let r = 0; r < opts.rounds; r += 1) {
    if (r % 2 === 0) {
      nullA.push(timeCommand("git", ["rev-parse", "HEAD"], opts.repo).elapsedNs);
      nullB.push(timeCommand("git", ["rev-parse", "HEAD"], opts.repo).elapsedNs);
    } else {
      nullB.push(timeCommand("git", ["rev-parse", "HEAD"], opts.repo).elapsedNs);
      nullA.push(timeCommand("git", ["rev-parse", "HEAD"], opts.repo).elapsedNs);
    }
  }
  const nullASum = summarizeNs(nullA);
  const nullBSum = summarizeNs(nullB);
  const noiseFloorNs = Math.abs(nullASum.min_ns - nullBSum.min_ns);

  /** @type {Map<string, { ns: number[], bytes: number }>} */
  const collected = new Map(cases.map((c) => [c.name, { ns: [], bytes: 0 }]));

  // Interleaved rotating rounds.
  for (let r = 0; r < opts.rounds; r += 1) {
    for (let step = 0; step < cases.length; step += 1) {
      const c = cases[(r + step) % cases.length];
      const sample = timeCommand(c.bin, c.args, opts.repo);
      const bucket = collected.get(c.name);
      if (bucket) {
        bucket.ns.push(sample.elapsedNs);
        bucket.bytes = sample.bytes;
      }
    }
  }

  const arch = process.arch === "x64" ? "x86_64" : process.arch === "arm64" ? "aarch64" : process.arch;
  const plat = process.platform === "darwin" ? "macos" : process.platform;
  const runner_class = process.env.GITPULSE_BENCH_RUNNER_CLASS || `local-${plat}-${arch}`;

  /** @type {Record<string, any>} */
  const rows = {};
  for (const [name, bucket] of collected.entries()) {
    const sum = summarizeNs(bucket.ns);
    rows[name] = {
      ...sum,
      time_gated: false,
      counters: { output_bytes: bucket.bytes },
      metrics: {
        spread_ns: sum.spread_ns,
        noise_floor_ns: noiseFloorNs,
        ab_interleaved: 1,
      },
      metric_ranges: {},
    };
  }
  rows["noise_floor null A"] = {
    ...nullASum,
    time_gated: false,
    counters: {},
    metrics: { spread_ns: nullASum.spread_ns },
    metric_ranges: {},
  };
  rows["noise_floor null B"] = {
    ...nullBSum,
    time_gated: false,
    counters: {},
    metrics: { spread_ns: nullBSum.spread_ns },
    metric_ranges: {},
  };

  const report = {
    schema: 1,
    bench: "competitor_parity_oss",
    commit,
    dirty: null,
    os: plat,
    arch,
    cpu_count: os.cpus().length,
    runner_class,
    smoke: opts.smoke,
    wall_seconds: (Date.now() - started) / 1000,
    methodology: {
      interleaved_ab: true,
      noise_floor_ns: noiseFloorNs,
      repo: path.basename(opts.repo),
      paid_accounts_required: 0,
      tools_detected: tools,
    },
    host: {
      start: { load: { status: "value", value: os.loadavg() } },
      end: { load: { status: "value", value: os.loadavg() } },
    },
    notes: [
      "Strictly public open-source repositories and locally installed free tools; zero paid accounts or credentials.",
    ],
    rows,
  };

  if (opts.json) {
    mkdirSync(path.dirname(opts.json), { recursive: true });
    writeFileSync(opts.json, `${JSON.stringify(report, null, 2)}\n`);
  }
  const md = renderParityMarkdown(report);
  if (opts.markdown) {
    mkdirSync(path.dirname(opts.markdown), { recursive: true });
    writeFileSync(opts.markdown, md);
  }
  console.log(JSON.stringify(report, null, 2));
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
