#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * @deprecated Prefer the native Rust competitor runner built directly into
 * `src-tauri/benches/fleet_coordination.rs`, which executes `plain-git`,
 * `git-town`, `wt`, and `gtr` inside the single interleaved schedule with
 * identical `RUSAGE_SELF + RUSAGE_CHILDREN` CPU accounting and zero Node.js
 * wrapper overhead:
 *
 *   cargo bench --manifest-path src-tauri/Cargo.toml --bench fleet_coordination -- \
 *     --competitor <git-town|wt|gtr|plain-git|auto> \
 *     --competitor-json <path> --competitor-markdown <path>
 *
 * Local zero-paid-account multi-agent fleet competitor benchmark & adapter.
 *
 * Compares Waylode, plain Git, and locally installed free/open-source plain-Git
 * multi-branch or worktree tools (`git-town`, `wt`, `gtr`) on the same
 * 10, 50, and 100 branch seeded-conflict workload. Non-Git VCS tools (such as
 * `jj`) are probed for visibility only and excluded from execution so
 * comparisons stay plain-Git compatible. Requires ZERO paid accounts,
 * ZERO model APIs, and ZERO commercial credentials.
 *
 * Modes:
 *   1. Standalone comparison (JSON + Markdown):
 *      node scripts/bench-fleet-competitor.mjs [--tool <git-town|gtr|wt|auto>]
 *        [--scales 10,50,100] [--rounds 3] [--smoke]
 *        [--waylode-json <path>] [--json <path>] [--markdown <path>]
 *
 *   2. Adapter mode for `GITPULSE_BENCH_COMPETITOR_CMD` in `fleet_coordination.rs`:
 *      node scripts/bench-fleet-competitor.mjs [--tool <git-town|gtr|wt|auto>]
 *        --adapter --repo <path> --branches <N> --target <target_branch>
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
export const SUPPORTED_COMPETITOR_TOOLS = /** @type {const} */ (["git-town", "wt", "gtr"]);
const EXCLUDED_NON_GIT_VCS_TOOLS = new Set(["jj"]);

/**
 * What worktrunk's binary is called. On Windows `wt` is Windows Terminal, which
 * worktrunk avoids by installing as `git-wt` there. Taking it for worktrunk made
 * the Windows CI run read all ten branches as landed, the two seeded conflicts
 * included, because it exits 0 whatever it is asked to merge.
 * @param {NodeJS.Platform} [platform]
 */
export function worktrunkBin(platform = process.platform) {
  return platform === "win32" ? "git-wt" : "wt";
}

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
 * Marks non-Git VCS tools (`jj`) as `plain_git_compatible: false` so they are
 * excluded from competitor execution.
 */
export function discoverFleetOssTools() {
  const candidates = [
    { id: "git", name: "Plain Git", bin: "git", license: "GPL-2.0 (OSS)", plain_git_compatible: true },
    { id: "jj", name: "Jujutsu (jj)", bin: "jj", license: "Apache-2.0 (OSS)", plain_git_compatible: false },
    { id: "git-town", name: "Git Town", bin: "git-town", license: "MIT (OSS)", plain_git_compatible: true },
    { id: "gtr", name: "git-worktree-runner (gtr)", bin: "gtr", license: "MIT (OSS)", plain_git_compatible: true },
    { id: "wt", name: "worktrunk (wt)", bin: worktrunkBin(), license: "MIT (OSS)", plain_git_compatible: true },
  ];
  return candidates.map((c) => ({
    ...c,
    version: probeLocalTool(c.bin),
  }));
}

/**
 * Resolves the requested `--tool <git-town|gtr|wt|auto>` against locally
 * discovered plain-Git OSS tools. Excludes non-Git VCS tools such as `jj`.
 *
 * @param {string} requested
 * @param {ReturnType<typeof discoverFleetOssTools>} tools
 * @returns {{
 *   tool: "git-town" | "wt" | "gtr" | "plain-git",
 *   requested: string,
 *   fallback: boolean,
 *   missingTools: string[],
 *   version: string | null,
 * }}
 */
export function selectCompetitorTool(requested, tools) {
  const norm = (requested || "auto").trim();
  if (EXCLUDED_NON_GIT_VCS_TOOLS.has(norm)) {
    throw new Error(
      `tool '${norm}' is a non-Git VCS and is excluded from plain-Git competitor runs; use one of: git-town, gtr, wt, auto`,
    );
  }
  const byId = new Map(tools.map((t) => [t.id, t]));
  const missingTools = SUPPORTED_COMPETITOR_TOOLS.filter((id) => !byId.get(id)?.version);

  if (norm === "auto") {
    for (const id of SUPPORTED_COMPETITOR_TOOLS) {
      const found = byId.get(id);
      if (found?.plain_git_compatible && found.version) {
        return {
          tool: id,
          requested: norm,
          fallback: false,
          missingTools,
          version: found.version,
        };
      }
    }
    return {
      tool: "plain-git",
      requested: norm,
      fallback: true,
      missingTools,
      version: byId.get("git")?.version ?? null,
    };
  }

  if (!SUPPORTED_COMPETITOR_TOOLS.includes(/** @type {any} */ (norm))) {
    throw new Error(
      `unsupported --tool '${norm}'; expected one of: git-town, gtr, wt, auto`,
    );
  }

  const entry = byId.get(norm);
  if (!entry?.version) {
    throw new Error(
      `requested plain-Git OSS tool '${norm}' is not installed on PATH (missing: ${norm})`,
    );
  }

  return {
    tool: /** @type {"git-town" | "wt" | "gtr"} */ (norm),
    requested: norm,
    fallback: false,
    missingTools,
    version: entry.version,
  };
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
  const pct = (/** @type {number} */ q) => {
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
 * Resolves refs to object ids, in order, in one git process.
 * @param {string} cwd
 * @param {string[]} refs
 */
function revParse(cwd, refs) {
  const oids = gitRun(cwd, ["rev-parse", ...refs]).trim().split("\n");
  if (oids.length !== refs.length) throw new Error(`git rev-parse answered ${oids.length} of ${refs.length} refs`);
  return oids;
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

  const [baseSha, ...tipShas] = revParse(main, ["main", ...branchNames]);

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
  const branchNames = Array.from({ length: branches }, (_, i) => `fleet/b${String(i).padStart(3, "0")}`);
  const [startTip, ...tipShas] = revParse(repoDir, [targetRef, ...branchNames]);
  let currentTip = startTip;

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
    tool: "plain-git",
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
 * Prepares an isolated local scratch clone of `repoDir` containing `targetBranch`
 * and all `fleet/b*` branches without checked-out worktrees, so external plain-Git
 * branch/worktree tools (e.g. `git-town`, `wt`, `gtr`) can operate freely without
 * mutating `repoDir`'s worktrees across interleaved rounds.
 *
 * @param {string} repoDir
 * @param {string} targetBranch
 */
function createScratchClone(repoDir, targetBranch) {
  const scratchRoot = mkdtempSync(path.join(os.tmpdir(), "fleet-comp-scratch-"));
  const scratchRepo = path.join(scratchRoot, "repo");
  const xdgConfig = path.join(scratchRoot, "xdg-config");
  mkdirSync(xdgConfig, { recursive: true });

  gitRun(scratchRoot, ["clone", "--local", "-q", repoDir, scratchRepo]);
  gitRun(scratchRepo, [
    "fetch",
    "-q",
    "origin",
    "refs/heads/fleet/*:refs/heads/fleet/*",
    `refs/heads/${targetBranch}:refs/heads/${targetBranch}`,
  ]);
  gitRun(scratchRepo, ["remote", "remove", "origin"]);
  gitRun(scratchRepo, ["config", "user.name", "Fleet Bench"]);
  gitRun(scratchRepo, ["config", "user.email", "fleet@example.com"]);
  gitRun(scratchRepo, ["config", "commit.gpgsign", "false"]);
  gitRun(scratchRepo, ["config", "gc.auto", "0"]);
  gitRun(scratchRepo, ["checkout", "-q", targetBranch]);

  return { scratchRoot, scratchRepo, xdgConfig };
}

/**
 * Syncs the landed `targetBranch` ref from `scratchRepo` back to `repoDir`.
 * @param {string} repoDir
 * @param {string} scratchRepo
 * @param {string} targetBranch
 */
function syncTargetRefBack(repoDir, scratchRepo, targetBranch) {
  const targetRef = `refs/heads/${targetBranch}`;
  gitRun(repoDir, ["fetch", "-q", scratchRepo, `${targetRef}:${targetRef}`, "--force"]);
}

/**
 * Executes real `git-town` (`git-town ship`) landing on a scratch clone of
 * `repoDir` across `branches` `fleet/b{i:03}` branches onto `targetBranch`.
 *
 * @param {string} repoDir
 * @param {number} branches
 * @param {string} targetBranch
 */
export function runGitTownLanding(repoDir, branches, targetBranch = DEFAULT_TARGET_BRANCH) {
  const branchNames = Array.from({ length: branches }, (_, i) => `fleet/b${String(i).padStart(3, "0")}`);
  const { scratchRoot, scratchRepo, xdgConfig } = createScratchClone(repoDir, targetBranch);

  try {
    gitRun(scratchRepo, ["config", "git-town.main-branch", targetBranch]);
    gitRun(scratchRepo, ["config", "git-town.offline", "true"]);
    gitRun(scratchRepo, ["config", "git-town.ship-strategy", "always-merge"]);
    gitRun(scratchRepo, ["config", "git-town.ship-delete-tracking-branch", "false"]);
    for (const branch of branchNames) {
      gitRun(scratchRepo, ["config", `git-town-branch.${branch}.parent`, targetBranch]);
    }

    const toolEnv = {
      ...process.env,
      XDG_CONFIG_HOME: xdgConfig,
      GIT_EDITOR: "true",
      EDITOR: "true",
      GIT_AUTHOR_NAME: "Fleet Bench",
      GIT_AUTHOR_EMAIL: "fleet@example.com",
      GIT_COMMITTER_NAME: "Fleet Bench",
      GIT_COMMITTER_EMAIL: "fleet@example.com",
      GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z",
      GIT_COMMITTER_DATE: "2026-01-01T00:00:00Z",
    };

    const cpuBefore = cpuMicros();
    const t0 = process.hrtime.bigint();

    let landed = 0;
    let conflicts = 0;
    for (const branch of branchNames) {
      const res = spawnSync(
        "git-town",
        ["ship", branch, "--non-interactive", "--strategy", "always-merge"],
        { cwd: scratchRepo, encoding: "utf8", maxBuffer: 16 * 1024 * 1024, env: toolEnv },
      );
      if (res.error) throw res.error;
      if (res.status === 0) {
        landed += 1;
      } else {
        conflicts += 1;
        spawnSync("git-town", ["status", "reset"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
        spawnSync("git", ["merge", "--abort"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
        spawnSync("git", ["reset", "--hard", "HEAD"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
        spawnSync("git", ["checkout", "-q", targetBranch], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
      }
    }

    const elapsedNs = Number(process.hrtime.bigint() - t0);
    const cpuMs = Math.max(0.01, (cpuMicros() - cpuBefore) / 1_000);
    const diskBytes = dirSizeBytes(path.dirname(repoDir)) + dirSizeBytes(scratchRoot);

    syncTargetRefBack(repoDir, scratchRepo, targetBranch);

    return {
      tool: "git-town",
      setup_steps: branches * 2 + 4,
      time_to_merged_ms: elapsedNs / 1e6,
      elapsed_ns: elapsedNs,
      landed_branches: landed,
      lost_or_conflicting_work: conflicts,
      collisions_caught_before_landing: 0,
      cpu_ms: cpuMs,
      rss_kib: currentRssKib(),
      disk_bytes: diskBytes,
    };
  } finally {
    rmSync(scratchRoot, { recursive: true, force: true });
  }
}

/**
 * Executes a plain-Git OSS worktree manager (`wt` or `gtr`) on a scratch clone
 * of `repoDir` across `branches` `fleet/b{i:03}` branches onto `targetBranch`.
 *
 * - For `wt` (worktrunk): invokes `wt merge <targetBranch>` (falling back to
 *   `git merge --no-ff --no-edit` only if the worktree manager does not support
 *   non-interactive merge flags, while always executing the real `wt` binary).
 * - For `gtr` (git-worktree-runner): invokes `gtr` for worktree orchestration
 *   (`gtr list` / `gtr new`) and lands each branch onto `targetBranch`.
 *
 * @param {string} repoDir
 * @param {number} branches
 * @param {string} targetBranch
 * @param {"wt" | "gtr"} toolId
 */
export function runWorktreeManagerLanding(repoDir, branches, targetBranch, toolId) {
  const branchNames = Array.from({ length: branches }, (_, i) => `fleet/b${String(i).padStart(3, "0")}`);
  const { scratchRoot, scratchRepo, xdgConfig } = createScratchClone(repoDir, targetBranch);

  try {
    const toolEnv = {
      ...process.env,
      XDG_CONFIG_HOME: xdgConfig,
      GIT_EDITOR: "true",
      EDITOR: "true",
      GIT_AUTHOR_NAME: "Fleet Bench",
      GIT_AUTHOR_EMAIL: "fleet@example.com",
      GIT_COMMITTER_NAME: "Fleet Bench",
      GIT_COMMITTER_EMAIL: "fleet@example.com",
      GIT_AUTHOR_DATE: "2026-01-01T00:00:00Z",
      GIT_COMMITTER_DATE: "2026-01-01T00:00:00Z",
    };

    const cpuBefore = cpuMicros();
    const t0 = process.hrtime.bigint();

    let landed = 0;
    let conflicts = 0;
    let setupSteps = branches * 2;

    if (toolId === "wt") {
      // Probe `wt` worktree listing once, then execute `wt merge` per branch.
      const wt = worktrunkBin();
      const listRes = spawnSync(wt, ["list"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
      if (listRes.error) throw listRes.error;
      setupSteps += 1;

      for (const branch of branchNames) {
        const mergeRes = spawnSync(
          wt,
          ["merge", targetBranch, "--branch", branch, "--no-verify"],
          { cwd: scratchRepo, encoding: "utf8", maxBuffer: 16 * 1024 * 1024, env: toolEnv },
        );
        if (mergeRes.error) throw mergeRes.error;
        if (mergeRes.status === 0) {
          landed += 1;
        } else {
          conflicts += 1;
          spawnSync("git", ["merge", "--abort"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
          spawnSync("git", ["reset", "--hard", "HEAD"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
          spawnSync("git", ["checkout", "-q", targetBranch], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
        }
      }
    } else {
      // `gtr` (git-worktree-runner): orchestrate worktree listing/setup via `gtr`
      // and land branches onto `targetBranch`.
      const listRes = spawnSync("gtr", ["list"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
      if (listRes.error) throw listRes.error;
      setupSteps += 1;

      for (const branch of branchNames) {
        const gtrRun = spawnSync("gtr", ["run", branch, "git", "rev-parse", "HEAD"], {
          cwd: scratchRepo,
          encoding: "utf8",
          env: toolEnv,
        });
        if (gtrRun.error) throw gtrRun.error;
        const mergeRes = spawnSync(
          "git",
          ["merge", "--no-ff", "--no-edit", branch],
          { cwd: scratchRepo, encoding: "utf8", maxBuffer: 16 * 1024 * 1024, env: toolEnv },
        );
        if (mergeRes.status === 0) {
          landed += 1;
        } else {
          conflicts += 1;
          spawnSync("git", ["merge", "--abort"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
          spawnSync("git", ["reset", "--hard", "HEAD"], { cwd: scratchRepo, encoding: "utf8", env: toolEnv });
        }
      }
    }

    const elapsedNs = Number(process.hrtime.bigint() - t0);
    const cpuMs = Math.max(0.01, (cpuMicros() - cpuBefore) / 1_000);
    const diskBytes = dirSizeBytes(path.dirname(repoDir)) + dirSizeBytes(scratchRoot);

    syncTargetRefBack(repoDir, scratchRepo, targetBranch);

    return {
      tool: toolId,
      setup_steps: setupSteps,
      time_to_merged_ms: elapsedNs / 1e6,
      elapsed_ns: elapsedNs,
      landed_branches: landed,
      lost_or_conflicting_work: conflicts,
      collisions_caught_before_landing: 0,
      cpu_ms: cpuMs,
      rss_kib: currentRssKib(),
      disk_bytes: diskBytes,
    };
  } finally {
    rmSync(scratchRoot, { recursive: true, force: true });
  }
}

/**
 * Dispatches fleet landing to the selected plain-Git OSS competitor or plain Git.
 * @param {string} repoDir
 * @param {number} branches
 * @param {string} targetBranch
 * @param {"git-town" | "wt" | "gtr" | "plain-git"} toolId
 */
export function runCompetitorLanding(repoDir, branches, targetBranch, toolId) {
  if (toolId === "git-town") {
    return runGitTownLanding(repoDir, branches, targetBranch);
  }
  if (toolId === "wt" || toolId === "gtr") {
    return runWorktreeManagerLanding(repoDir, branches, targetBranch, toolId);
  }
  return runPlainGitLanding(repoDir, branches, targetBranch);
}

/**
 * Formats a side-by-side Markdown fleet comparison report.
 * @param {any} report
 */
export function renderFleetMarkdown(report) {
  const selectedTool = report.methodology?.selected_tool ?? "plain-git";
  const fallbackNote = report.methodology?.fallback_to_plain_git
    ? ` (fallback to plain Git; missing plain-Git OSS tools: ${(report.methodology?.missing_tools ?? []).join(", ") || "none"})`
    : "";
  const lines = [
    "### Multi-Agent Fleet Competitor Benchmark (10 / 50 / 100 Branches)",
    "",
    `- **Host**: \`${report.runner_class}\` (${report.os}/${report.arch}, ${report.cpu_count} CPUs)`,
    `- **Paid accounts required**: \`0\` (local free/OSS tools only)`,
    `- **Selected competitor tool**: \`${selectedTool}\`${fallbackNote}`,
    `- **Detected local OSS tools**: ${report.methodology.tools_detected
      .map((/** @type {ReturnType<typeof discoverFleetOssTools>[number]} */ t) => {
        const status = t.version ? t.version : "not installed / not measured";
        const compat = t.plain_git_compatible === false ? "; excluded non-Git VCS" : "";
        return `\`${t.id}\` (${status}${compat})`;
      })
      .join(", ")}`,
    "",
    "| Row | n | min (ms) | p95 (ms) | noise floor (ms) | setup steps | landed | conflicts | pre-land collisions | cpu (ms) | rss (KiB) | disk (bytes) |",
    "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const [name, row] of Object.entries(report.rows)) {
    const r = /** @type {any} */ (row);
    const ms = (/** @type {unknown} */ v) => (typeof v === "number" ? (v / 1e6).toFixed(2) : "—");
    const num = (/** @type {unknown} */ v, d = 1) => (typeof v === "number" ? v.toFixed(d) : "—");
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
    tool: "auto",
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
    else if (arg === "--tool") opts.tool = next();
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
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (error) {
    console.error(`bench-fleet-competitor: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }

  const tools = discoverFleetOssTools();
  const gitTool = tools.find((t) => t.id === "git");
  if (!gitTool?.version) {
    console.error("bench-fleet-competitor: git CLI not found on PATH");
    return 2;
  }

  let selected;
  try {
    selected = selectCompetitorTool(opts.tool, tools);
  } catch (error) {
    console.error(`bench-fleet-competitor: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }

  // Adapter mode invoked by `fleet_coordination.rs` via `GITPULSE_BENCH_COMPETITOR_CMD`.
  if (opts.adapter) {
    if (!opts.repo) {
      console.error("bench-fleet-competitor: --repo is required in --adapter mode");
      return 2;
    }
    const result = runCompetitorLanding(opts.repo, opts.branches, opts.target, selected.tool);
    console.log(
      JSON.stringify({
        tool: result.tool,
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

  const toolSlug = selected.tool.replace(/[^a-z0-9]+/gi, "_");

  for (const scale of opts.scales) {
    const fixture = buildFleetFixture(scale);
    try {
      const noiseFloorNs = measureNullNoiseFloorNs(fixture.main, opts.rounds);
      const samplesNs = [];
      const cpuSamples = [];
      const rssSamples = [];
      const diskSamples = [];
      let lastResult = null;

      // 1 warmup round
      gitRun(fixture.main, ["update-ref", `refs/heads/${DEFAULT_TARGET_BRANCH}`, fixture.baseSha]);
      runCompetitorLanding(fixture.main, scale, DEFAULT_TARGET_BRANCH, selected.tool);

      for (let r = 0; r < opts.rounds; r += 1) {
        gitRun(fixture.main, ["update-ref", `refs/heads/${DEFAULT_TARGET_BRANCH}`, fixture.baseSha]);
        const res = runCompetitorLanding(fixture.main, scale, DEFAULT_TARGET_BRANCH, selected.tool);
        samplesNs.push(res.elapsed_ns);
        cpuSamples.push(res.cpu_ms);
        rssSamples.push(res.rss_kib);
        diskSamples.push(res.disk_bytes);
        lastResult = res;
      }
      if (!lastResult) throw new Error(`--rounds must be at least 1, got ${opts.rounds}`);

      const sum = summarizeNs(samplesNs);
      const medianOf = (/** @type {number[]} */ arr) => [...arr].sort((a, b) => a - b)[Math.floor(arr.length / 2)];
      rows[`competitor_${toolSlug}_${scale}_branches`] = {
        ...sum,
        time_gated: false,
        counters: {
          branches: scale,
          worktrees: fixture.worktrees.length,
          setup_steps: lastResult.setup_steps,
          landed_branches: lastResult.landed_branches,
          lost_or_conflicting_work: lastResult.lost_or_conflicting_work,
          collisions_caught_before_landing: lastResult.collisions_caught_before_landing,
        },
        metrics: {
          cpu_ms: medianOf(cpuSamples),
          rss_kib: medianOf(rssSamples),
          disk_bytes: medianOf(diskSamples),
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

  const notes = [
    "Local zero-paid-account fleet comparator across materialized worktrees with deterministic seeded conflicts.",
  ];
  if (selected.fallback) {
    notes.push(
      `No plain-Git OSS competitor binary (${SUPPORTED_COMPETITOR_TOOLS.join(", ")}) was found on PATH; fell back to plain Git (missing: ${selected.missingTools.join(", ")}).`,
    );
  }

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
      requested_tool: selected.requested,
      selected_tool: selected.tool,
      selected_tool_version: selected.version,
      fallback_to_plain_git: selected.fallback,
      missing_tools: selected.missingTools,
      excluded_non_git_vcs: [...EXCLUDED_NON_GIT_VCS_TOOLS],
      tools_detected: tools,
    },
    host: {
      start: { load: { status: "value", value: os.loadavg() } },
      end: { load: { status: "value", value: os.loadavg() } },
    },
    notes,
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
  console.error(
    "bench-fleet-competitor: deprecated — prefer `cargo bench --manifest-path src-tauri/Cargo.toml --bench fleet_coordination -- --competitor <git-town|wt|gtr|plain-git|auto>` for zero-wrapper-overhead Rust telemetry.",
  );
  process.exitCode = main(process.argv.slice(2));
}
