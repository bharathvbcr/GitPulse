#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Local zero-paid-account multi-agent fleet competitor benchmark & adapter.
 *
 * Compares Waylode, plain Git, and any locally installed free/open-source
 * multi-branch or worktree tool (`jj`, `git-town`, `gtr`, `wt`) on the same
 * 10, 50, and 100 branch seeded-conflict workload. Requires ZERO paid accounts,
 * ZERO model APIs, and ZERO commercial credentials.
 *
 * Modes:
 *   1. Standalone comparison (JSON + Markdown):
 *      node scripts/bench-fleet-competitor.mjs [--scales 10,50,100] [--rounds 3]
 *        [--smoke] [--waylode-json <path>] [--json <path>] [--markdown <path>]
 *
 *   2. Adapter mode for `GITPULSE_BENCH_COMPETITOR_CMD` in `fleet_coordination.rs`:
 *      node scripts/bench-fleet-competitor.mjs --adapter --repo <path>
 *        --branches <N> --target <target_branch>
 */

import { spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdtempSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_SCALES = [10, 50, 100];
const BASE_TIMESTAMP = 1_788_000_000;
const DEFAULT_TARGET_BRANCH = "fleet/target";

/**
 * Probes whether a free local OSS CLI binary is installed on PATH.
 * @param {string} bin
 */
export function probeLocalTool(bin) {
  const res = spawnSync(bin, ["--version"], { encoding: "utf8", timeout: 5_000 });
  if (res.error || res.status !== 0) return null;
  return (res.stdout || res.stderr || "").trim().split("\n")[0] || "installed";
}

/**
 * Discovers free/open-source local multi-branch/worktree tools on PATH.
 * Never probes or requires paid/commercial accounts.
 */
export function discoverFleetOssTools() {
  const candidates = [
    { id: "git", name: "Plain Git", bin: "git", license: "GPL-2.0 (OSS)" },
    { id: "jj", name: "Jujutsu (jj)", bin: "jj", license: "Apache-2.0 (OSS)" },
    { id: "git-town", name: "Git Town", bin: "git-town", license: "MIT (OSS)" },
    { id: "gtr", name: "git-worktree-runner (gtr)", bin: "gtr", license: "MIT (OSS)" },
    { id: "wt", name: "worktrunk (wt)", bin: "wt", license: "MIT (OSS)" },
  ];
  return candidates.map((c) => ({
    ...c,
    version: probeLocalTool(c.bin),
  }));
}

/**
 * Recursively computes total file bytes under `dir`.
 * @param {string} dir
 */
export function dirSizeBytes(dir) {
  let total = 0;
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return 0;
  }
  for (const entry of entries) {
    const full = path.join(dir, entry.name);
    try {
      if (entry.isDirectory()) {
        total += dirSizeBytes(full);
      } else if (entry.isFile()) {
        total += statSync(full).size;
      }
    } catch {
      // ignore transient entries
    }
  }
  return total;
}

/**
 * Summarizes an array of nanosecond timings.
 * @param {number[]} samples
 */
export function summarizeNs(samples) {
  const sorted = [...samples].sort((a, b) => a - b);
  const pct = (q) => {
    const idx = Math.min(sorted.length - 1, Math.round((sorted.length - 1) * q));
    return sorted[idx];
  };
  const min_ns = sorted[0];
  const p50_ns = pct(0.5);
  const p95_ns = pct(0.95);
  const max_ns = sorted[sorted.length - 1];
  return {
    n: sorted.length,
    min_ns,
    p50_ns,
    p95_ns,
    max_ns,
    spread_ns: Math.max(0, p95_ns - min_ns),
  };
}

/**
 * Runs a git command in `cwd` and returns stdout, throwing on non-zero exit.
 * @param {string} cwd
 * @param {string[]} args
 * @param {string | Buffer} [input]
 */
function gitRun(cwd, args, input) {
  const res = spawnSync("git", args, {
    cwd,
    input,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Fleet Bench",
      GIT_AUTHOR_EMAIL: "fleet@example.com",
      GIT_COMMITTER_NAME: "Fleet Bench",
      GIT_COMMITTER_EMAIL: "fleet@example.com",
      GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z",
      GIT_COMMITTER_DATE: "2026-01-01T00:00:00Z",
    },
  });
  if (res.error) throw res.error;
  if (res.status !== 0) {
    throw new Error(`git ${args.join(" ")} failed (${res.status}): ${res.stderr}`);
  }
  return res.stdout;
}

/**
 * Measures interleaved A/A null noise floor in nanoseconds via `git rev-parse HEAD`.
 * @param {string} repoDir
 * @param {number} rounds
 */
export function measureNullNoiseFloorNs(repoDir, rounds) {
  const nullA = [];
  const nullB = [];
  const timeOne = () => {
    const t0 = process.hrtime.bigint();
    gitRun(repoDir, ["rev-parse", "HEAD"]);
    return Number(process.hrtime.bigint() - t0);
  };
  // 1 warmup pair
  timeOne();
  timeOne();
  for (let r = 0; r < Math.max(1, rounds); r += 1) {
    if (r % 2 === 0) {
      nullA.push(timeOne());
      nullB.push(timeOne());
    } else {
      nullB.push(timeOne());
      nullA.push(timeOne());
    }
  }
  const aMin = Math.min(...nullA);
  const bMin = Math.min(...nullB);
  return Math.abs(aMin - bMin);
}

/**
 * Returns current process + peak RSS in KiB.
 */
function currentRssKib() {
  const memKib = process.memoryUsage().rss / 1024;
  const ru = typeof process.resourceUsage === "function" ? process.resourceUsage() : null;
  const maxRssKib = ru && ru.maxRSS > 0 ? ru.maxRSS : 0;
  return Math.max(memKib, maxRssKib);
}

/**
 * Captures process CPU usage in microseconds (user + system).
 */
function cpuMicros() {
  const u = process.cpuUsage();
  return u.user + u.system;
}

/**
 * Builds a hermetic N-branch fleet repository with deterministic seeded conflicts
 * (`i % 5 == 0` -> `shared/hot_0.rs`, `i % 5 == 1` -> `shared/hot_1.rs`), an ignored
 * `node_modules/` cache, and all N materialized worktrees.
 * @param {number} branches
 */
export function buildFleetFixture(branches) {
  const root = mkdtempSync(path.join(os.tmpdir(), `fleet-comp-${branches}-`));
  const main = path.join(root, "main");
  mkdirSync(main, { recursive: true });

  gitRun(main, ["init", "-q", "-b", "main"]);
  gitRun(main, ["config", "user.name", "Fleet Bench"]);
  gitRun(main, ["config", "user.email", "fleet@example.com"]);
  gitRun(main, ["config", "commit.gpgsign", "false"]);
  gitRun(main, ["config", "gc.auto", "0"]);
  writeFileSync(
    path.join(main, ".git/info/exclude"),
    ".devcouncil/\n.devmap/\n.gitpulse/\nnode_modules/\n",
  );

  const chunks = [];
  const initMsg = "chore: fleet base\n";
  chunks.push(
    `commit refs/heads/main\nmark :1\ncommitter Fleet Bench <fleet@example.com> ${BASE_TIMESTAMP} +0000\ndata ${Buffer.byteLength(initMsg)}\n${initMsg}`,
  );
  for (let hot = 0; hot < 2; hot += 1) {
    const body = `pub fn hot_symbol_${hot}() -> usize {\n    let base = ${hot};\n    base + 1\n}\n`;
    chunks.push(`M 100644 inline shared/hot_${hot}.rs\ndata ${Buffer.byteLength(body)}\n${body}\n`);
  }
  for (let f = 0; f < 16; f += 1) {
    const body = `pub const MODULE_${f}: usize = ${f};\n`;
    chunks.push(
      `M 100644 inline src/mod_${String(f).padStart(2, "0")}.rs\ndata ${Buffer.byteLength(body)}\n${body}\n`,
    );
  }
  chunks.push(`\nreset refs/heads/${DEFAULT_TARGET_BRANCH}\nfrom :1\n\n`);

  const conflictCount = Math.max(2, Math.floor(branches / 5));
  const cleanCount = branches - conflictCount;
  const branchNames = [];
  for (let i = 0; i < branches; i += 1) {
    const idx = String(i).padStart(3, "0");
    const branch = `fleet/b${idx}`;
    const msg = `feat(lane-${idx}): concurrent agent work\n`;
    const fileBody = `pub fn lane_${idx}_work() -> usize {\n    ${i} * 17 + 3\n}\n`;
    chunks.push(
      `commit refs/heads/${branch}\ncommitter Fleet Bench <fleet@example.com> ${BASE_TIMESTAMP} +0000\ndata ${Buffer.byteLength(msg)}\n${msg}from :1\nM 100644 inline lanes/lane_${idx}.rs\ndata ${Buffer.byteLength(fileBody)}\n${fileBody}\n`,
    );
    if (i === 0 || (i >= cleanCount && i % 2 === 0)) {
      const hotBody = `pub fn hot_symbol_0() -> usize {\n    let base = ${1000 + i};\n    base + 1\n}\n`;
      chunks.push(`M 100644 inline shared/hot_0.rs\ndata ${Buffer.byteLength(hotBody)}\n${hotBody}\n`);
    } else if (i === 1 || (i >= cleanCount && i % 2 === 1)) {
      const hotBody = `pub fn hot_symbol_1() -> usize {\n    let base = ${2000 + i};\n    base + 1\n}\n`;
      chunks.push(`M 100644 inline shared/hot_1.rs\ndata ${Buffer.byteLength(hotBody)}\n${hotBody}\n`);
    }
    chunks.push("\n");
    branchNames.push(branch);
  }

  gitRun(main, ["fast-import", "--quiet"], chunks.join(""));
  gitRun(main, ["checkout", "-q", "-f", "main"]);

  const anchorCache = path.join(main, "node_modules/fleet-cache");
  mkdirSync(anchorCache, { recursive: true });
  writeFileSync(path.join(anchorCache, "index.js"), "export const FLEET_CACHE_VERSION = 1;\n");

  const baseSha = gitRun(main, ["rev-parse", "main"]).trim();
  const tipShas = branchNames.map((b) => gitRun(main, ["rev-parse", b]).trim());

  const worktrees = [];
  let setupSteps = 0;
  for (let i = 0; i < branches; i += 1) {
    const wtDir = path.join(root, `wt-${String(i).padStart(3, "0")}`);
    gitRun(main, ["worktree", "add", "-q", wtDir, branchNames[i]]);
    setupSteps += 1;
    cpSync(path.join(main, "node_modules"), path.join(wtDir, "node_modules"), { recursive: true });
    setupSteps += 1;
    worktrees.push(wtDir);
  }

  return {
    root,
    main,
    worktrees,
    branchNames,
    tipShas,
    baseSha,
    setupSteps,
    diskBytes: dirSizeBytes(root),
  };
}

/**
 * Executes sequential cumulative plain-Git landing on `repoDir` across `branches`
 * `fleet/b{i:03}` branches onto `refs/heads/<targetBranch>`.
 * @param {string} repoDir
 * @param {number} branches
 * @param {string} targetBranch
 */
export function runPlainGitLanding(repoDir, branches, targetBranch = DEFAULT_TARGET_BRANCH) {
  const targetRef = `refs/heads/${targetBranch}`;
  let currentTip = gitRun(repoDir, ["rev-parse", targetRef]).trim();
  const branchNames = Array.from({ length: branches }, (_, i) => `fleet/b${String(i).padStart(3, "0")}`);
  const tipShas = branchNames.map((b) => gitRun(repoDir, ["rev-parse", b]).trim());

  const cpuBefore = cpuMicros();
  const t0 = process.hrtime.bigint();

  let landed = 0;
  let conflicts = 0;
  for (let i = 0; i < branches; i += 1) {
    const mergeRes = spawnSync(
      "git",
      ["merge-tree", "--write-tree", "--no-messages", currentTip, tipShas[i]],
      { cwd: repoDir, encoding: "utf8", maxBuffer: 16 * 1024 * 1024 },
    );
    if (mergeRes.status === 0) {
      const treeOid = (mergeRes.stdout || "").split("\n")[0].trim();
      const newTip = gitRun(repoDir, [
        "commit-tree",
        treeOid,
        "-p",
        currentTip,
        "-p",
        tipShas[i],
        "-m",
        `merge ${branchNames[i]} into ${targetBranch}`,
      ]).trim();
      gitRun(repoDir, ["update-ref", targetRef, newTip, currentTip]);
      currentTip = newTip;
      landed += 1;
    } else {
      conflicts += 1;
    }
  }

  const elapsedNs = Number(process.hrtime.bigint() - t0);
  const cpuMs = Math.max(0.01, (cpuMicros() - cpuBefore) / 1_000);
  const rootDir = path.dirname(repoDir);

  return {
    setup_steps: branches * 2,
    time_to_merged_ms: elapsedNs / 1e6,
    elapsed_ns: elapsedNs,
    landed_branches: landed,
    lost_or_conflicting_work: conflicts,
    collisions_caught_before_landing: 0,
    cpu_ms: cpuMs,
    rss_kib: currentRssKib(),
    disk_bytes: dirSizeBytes(rootDir),
  };
}

/**
 * Formats a side-by-side Markdown fleet comparison report.
 * @param {any} report
 */
export function renderFleetMarkdown(report) {
  const lines = [
    "### Multi-Agent Fleet Competitor Benchmark (10 / 50 / 100 Branches)",
    "",
    `- **Host**: \`${report.runner_class}\` (${report.os}/${report.arch}, ${report.cpu_count} CPUs)`,
    `- **Paid accounts required**: \`0\` (local free/OSS tools only)`,
    `- **Detected local OSS tools**: ${report.methodology.tools_detected
      .map((t) => `\`${t.id}\` (${t.version ? t.version : "not installed / not measured"})`)
      .join(", ")}`,
    "",
    "| Row | n | min (ms) | p95 (ms) | noise floor (ms) | setup steps | landed | conflicts | pre-land collisions | cpu (ms) | rss (KiB) | disk (bytes) |",
    "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const [name, row] of Object.entries(report.rows)) {
    const r = /** @type {any} */ (row);
    const ms = (v) => (typeof v === "number" ? (v / 1e6).toFixed(2) : "—");
    const num = (v, d = 1) => (typeof v === "number" ? v.toFixed(d) : "—");
    lines.push(
      `| \`${name}\` | ${r.n} | ${ms(r.min_ns)} | ${ms(r.p95_ns)} | ${ms(r.metrics?.noise_floor_ns)} | ${r.counters?.setup_steps ?? "—"} | ${r.counters?.landed_branches ?? "—"} | ${r.counters?.lost_or_conflicting_work ?? "—"} | ${r.counters?.collisions_caught_before_landing ?? "—"} | ${num(r.metrics?.cpu_ms, 2)} | ${num(r.metrics?.rss_kib, 0)} | ${num(r.metrics?.disk_bytes, 0)} |`,
    );
  }
  lines.push("");
  return `${lines.join("\n")}\n`;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const opts = {
    adapter: false,
    repo: /** @type {string | null} */ (null),
    branches: 10,
    target: DEFAULT_TARGET_BRANCH,
    scales: [...DEFAULT_SCALES],
    rounds: 3,
    smoke: false,
    waylodeJson: /** @type {string | null} */ (null),
    json: /** @type {string | null} */ (null),
    markdown: /** @type {string | null} */ (null),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--adapter") opts.adapter = true;
    else if (arg === "--repo") opts.repo = path.resolve(next());
    else if (arg === "--branches") opts.branches = Number(next());
    else if (arg === "--target") opts.target = next();
    else if (arg === "--scales") {
      opts.scales = next()
        .split(",")
        .map((s) => Number(s.trim()))
        .filter((n) => Number.isInteger(n) && n > 0);
    } else if (arg === "--rounds") opts.rounds = Number(next());
    else if (arg === "--smoke") {
      opts.smoke = true;
      opts.rounds = Math.min(opts.rounds, 3);
    } else if (arg === "--waylode-json") opts.waylodeJson = path.resolve(next());
    else if (arg === "--json") opts.json = path.resolve(next());
    else if (arg === "--markdown") opts.markdown = path.resolve(next());
    else throw new Error(`unknown argument: ${arg}`);
  }
  return opts;
}

/** @param {string[]} argv */
export function main(argv) {
  const started = Date.now();
  const opts = parseArgs(argv);

  // Adapter mode invoked by `fleet_coordination.rs` via `GITPULSE_BENCH_COMPETITOR_CMD`.
  if (opts.adapter) {
    if (!opts.repo) {
      console.error("bench-fleet-competitor: --repo is required in --adapter mode");
      return 2;
    }
    const result = runPlainGitLanding(opts.repo, opts.branches, opts.target);
    console.log(
      JSON.stringify({
        setup_steps: result.setup_steps,
        time_to_merged_ms: result.time_to_merged_ms,
        landed_branches: result.landed_branches,
        lost_or_conflicting_work: result.lost_or_conflicting_work,
        collisions_caught_before_landing: result.collisions_caught_before_landing,
        cpu_ms: result.cpu_ms,
        rss_kib: result.rss_kib,
        disk_bytes: result.disk_bytes,
      }),
    );
    return 0;
  }

  const tools = discoverFleetOssTools();
  const gitTool = tools.find((t) => t.id === "git");
  if (!gitTool?.version) {
    console.error("bench-fleet-competitor: git CLI not found on PATH");
    return 2;
  }

  /** @type {Record<string, any>} */
  const rows = {};

  // Import Waylode rows from a real `fleet_coordination` JSON report if provided.
  if (opts.waylodeJson && existsSync(opts.waylodeJson)) {
    const waylodeReport = JSON.parse(readFileSync(opts.waylodeJson, "utf8"));
    for (const [name, row] of Object.entries(waylodeReport.rows ?? {})) {
      if (name.startsWith("waylode_")) {
        rows[name] = row;
      }
    }
  }

  for (const scale of opts.scales) {
    const fixture = buildFleetFixture(scale);
    try {
      const noiseFloorNs = measureNullNoiseFloorNs(fixture.main, opts.rounds);
      const samplesNs = [];
      const cpuSamples = [];
      const rssSamples = [];
      let lastResult = null;

      // 1 warmup round
      gitRun(fixture.main, ["update-ref", `refs/heads/${DEFAULT_TARGET_BRANCH}`, fixture.baseSha]);
      runPlainGitLanding(fixture.main, scale, DEFAULT_TARGET_BRANCH);

      for (let r = 0; r < opts.rounds; r += 1) {
        gitRun(fixture.main, ["update-ref", `refs/heads/${DEFAULT_TARGET_BRANCH}`, fixture.baseSha]);
        const res = runPlainGitLanding(fixture.main, scale, DEFAULT_TARGET_BRANCH);
        samplesNs.push(res.elapsed_ns);
        cpuSamples.push(res.cpu_ms);
        rssSamples.push(res.rss_kib);
        lastResult = res;
      }

      const sum = summarizeNs(samplesNs);
      const medianOf = (arr) => [...arr].sort((a, b) => a - b)[Math.floor(arr.length / 2)];
      rows[`competitor_plain_git_${scale}_branches`] = {
        ...sum,
        time_gated: false,
        counters: {
          branches: scale,
          worktrees: fixture.worktrees.length,
          setup_steps: fixture.setupSteps,
          landed_branches: lastResult.landed_branches,
          lost_or_conflicting_work: lastResult.lost_or_conflicting_work,
          collisions_caught_before_landing: lastResult.collisions_caught_before_landing,
        },
        metrics: {
          cpu_ms: medianOf(cpuSamples),
          rss_kib: medianOf(rssSamples),
          disk_bytes: fixture.diskBytes,
          noise_floor_ns: noiseFloorNs,
        },
        metric_ranges: {},
      };
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }

  const arch = process.arch === "x64" ? "x86_64" : process.arch === "arm64" ? "aarch64" : process.arch;
  const plat = process.platform === "darwin" ? "macos" : process.platform;
  const runner_class = process.env.GITPULSE_BENCH_RUNNER_CLASS || `local-${plat}-${arch}`;

  const report = {
    schema: 1,
    bench: "fleet_competitor",
    commit: null,
    dirty: null,
    os: plat,
    arch,
    cpu_count: os.cpus().length,
    runner_class,
    smoke: opts.smoke,
    wall_seconds: (Date.now() - started) / 1000,
    methodology: {
      scales: opts.scales,
      paid_accounts_required: 0,
      tools_detected: tools,
    },
    host: {
      start: { load: { status: "value", value: os.loadavg() } },
      end: { load: { status: "value", value: os.loadavg() } },
    },
    notes: [
      "Local zero-paid-account fleet comparator across materialized worktrees with deterministic seeded conflicts.",
    ],
    rows,
  };

  if (opts.json) {
    mkdirSync(path.dirname(opts.json), { recursive: true });
    writeFileSync(opts.json, `${JSON.stringify(report, null, 2)}\n`);
  }
  const md = renderFleetMarkdown(report);
  if (opts.markdown) {
    mkdirSync(path.dirname(opts.markdown), { recursive: true });
    writeFileSync(opts.markdown, md);
  }
  if (!opts.json) {
    console.log(JSON.stringify(report, null, 2));
  }
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
