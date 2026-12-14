#!/usr/bin/env node
/**
 * Git-replay CI:local calibration benchmark harness.
 *
 * Replays pinned commits across Go, Rust, and TypeScript/TSX repositories,
 * running DevMap affected-test scoping vs full-suite execution to measure:
 *   - Defect escape rate  (must be <= 5%)
 *   - Fallback rate       (must be <= 30%)
 *   - Wall-time savings   (must be >= 20%)
 *
 * Emits a machine-readable JSON calibration report and exits non-zero when
 * any falsification threshold fails.
 */

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const DEFAULT_CORPORA_PATH = path.join(HERE, "ci-local-replay-corpora.json");

export const DEFAULT_THRESHOLDS = {
  max_escape_rate: 0.05,
  max_fallback_rate: 0.30,
  min_wall_time_savings: 0.20,
};

function runCmd(cmd, args, cwd, timeoutMs = 600_000) {
  const started = Date.now();
  const res = spawnSync(cmd, args, {
    cwd,
    encoding: "utf8",
    timeout: timeoutMs,
    env: { ...process.env, CI: "1" },
  });
  const durationMs = Date.now() - started;
  return {
    ok: res.status === 0,
    status: res.status ?? 1,
    stdout: res.stdout || "",
    stderr: res.stderr || "",
    durationMs,
  };
}

export function evaluateReplayCalibration(corpusResults, thresholds = DEFAULT_THRESHOLDS, meta = {}) {
  let totalReplays = 0;
  let totalFallbacks = 0;
  let totalFailingFull = 0;
  let totalEscapes = 0;
  let totalScopedMs = 0;
  let totalFullMs = 0;

  for (const corpus of corpusResults) {
    totalReplays += corpus.replayed_commits;
    totalFallbacks += corpus.fallback_count;
    totalFailingFull += corpus.full_suite_failures;
    totalEscapes += corpus.escaped_defects;
    totalScopedMs += corpus.scoped_wall_ms;
    totalFullMs += corpus.full_wall_ms;
  }

  const escapeRate = totalFailingFull > 0 ? totalEscapes / totalFailingFull : 0;
  const fallbackRate = totalReplays > 0 ? totalFallbacks / totalReplays : 0;
  const wallTimeSavings = totalFullMs > 0 ? 1 - totalScopedMs / totalFullMs : 0;

  const failures = [];
  if (escapeRate > thresholds.max_escape_rate) {
    failures.push(
      `defect escape rate ${(escapeRate * 100).toFixed(2)}% exceeds ceiling ${(thresholds.max_escape_rate * 100).toFixed(2)}%`,
    );
  }
  if (fallbackRate > thresholds.max_fallback_rate) {
    failures.push(
      `fallback rate ${(fallbackRate * 100).toFixed(2)}% exceeds ceiling ${(thresholds.max_fallback_rate * 100).toFixed(2)}%`,
    );
  }
  if (wallTimeSavings < thresholds.min_wall_time_savings) {
    failures.push(
      `wall-time savings ${(wallTimeSavings * 100).toFixed(2)}% is below floor ${(thresholds.min_wall_time_savings * 100).toFixed(2)}%`,
    );
  }

  return {
    schema_version: 1,
    generated_at: new Date().toISOString(),
    devmap_version: meta.devmapVersion || "",
    thresholds,
    summary: {
      corpora_count: corpusResults.length,
      replayed_commits: totalReplays,
      fallback_count: totalFallbacks,
      fallback_rate: Number(fallbackRate.toFixed(4)),
      full_suite_failures: totalFailingFull,
      escaped_defects: totalEscapes,
      escape_rate: Number(escapeRate.toFixed(4)),
      scoped_wall_ms: totalScopedMs,
      full_wall_ms: totalFullMs,
      wall_time_savings: Number(wallTimeSavings.toFixed(4)),
      passed: failures.length === 0,
      failures,
    },
    corpora: corpusResults,
  };
}

function checkoutPinnedRepo(corpus, cacheDir, workDir) {
  const mirror = path.join(cacheDir, `${corpus.name}.git`);
  if (!existsSync(mirror)) {
    mkdirSync(cacheDir, { recursive: true });
    const clone = runCmd("git", ["clone", "--bare", corpus.repo_url, mirror], cacheDir);
    if (!clone.ok) {
      throw new Error(`git clone ${corpus.repo_url} failed: ${clone.stderr.trim()}`);
    }
  } else {
    runCmd("git", ["--git-dir", mirror, "fetch", "--all", "--tags", "--quiet"], cacheDir);
  }

  const repoDir = path.join(workDir, corpus.name);
  rmSync(repoDir, { recursive: true, force: true });
  const localClone = runCmd("git", ["clone", mirror, repoDir], workDir);
  if (!localClone.ok) {
    throw new Error(`local clone of ${corpus.name} failed: ${localClone.stderr.trim()}`);
  }

  const targetRef = corpus.ref || corpus.commit;
  let co = runCmd("git", ["checkout", "--detach", targetRef], repoDir);
  if (!co.ok) {
    co = runCmd("git", ["checkout", "--detach", corpus.commit], repoDir);
    if (!co.ok) {
      throw new Error(`git checkout ${targetRef} in ${corpus.name} failed: ${co.stderr.trim()}`);
    }
  }

  if (Array.isArray(corpus.setup_cmd) && corpus.setup_cmd.length > 0) {
    const setup = runCmd(corpus.setup_cmd[0], corpus.setup_cmd.slice(1), repoDir);
    if (!setup.ok) {
      throw new Error(`setup_cmd for ${corpus.name} failed: ${setup.stderr.trim()}`);
    }
  }

  return repoDir;
}

function buildScopedCommand(language, affectedPaths, fullTestCmd) {
  if (!affectedPaths.length) return null;
  if (language === "go") {
    const pkgs = [...new Set(affectedPaths.map((p) => {
      const dir = path.posix.dirname(p.replace(/\\/g, "/"));
      return dir === "." ? "." : `./${dir}`;
    }))].sort();
    return ["go", "test", ...pkgs];
  }
  if (language === "typescript") {
    return ["npx", "vitest", "run", ...affectedPaths];
  }
  if (language === "rust") {
    if (affectedPaths.length === 1) {
      const stem = path.posix.basename(affectedPaths[0], ".rs");
      if (stem && !["lib", "main", "mod"].includes(stem)) {
        return ["cargo", "test", stem];
      }
    }
    return null;
  }
  return fullTestCmd;
}

function replayCorpus(corpus, repoDir, devmapBin) {
  const logRes = runCmd(
    "git",
    ["rev-list", "--no-merges", `-${corpus.replay_commits || 5}`, "HEAD"],
    repoDir,
  );
  if (!logRes.ok) {
    throw new Error(`git rev-list failed in ${corpus.name}: ${logRes.stderr}`);
  }
  const commits = logRes.stdout.trim().split(/\r?\n/).filter(Boolean);
  let fallbackCount = 0;
  let fullSuiteFailures = 0;
  let escapedDefects = 0;
  let scopedWallMs = 0;
  let fullWallMs = 0;

  const dbTmp = mkdtempSync(path.join(os.tmpdir(), `waylode-replay-${corpus.name}-`));
  const dbPath = path.join(dbTmp, "devmap.sqlite");

  try {
    for (const sha of commits) {
      const diffRes = runCmd("git", ["diff-tree", "--no-commit-id", "--name-only", "-r", sha], repoDir);
      const changed = diffRes.stdout.trim().split(/\r?\n/).filter(Boolean);
      if (!changed.length) {
        fallbackCount += 1;
        continue;
      }

      runCmd("git", ["checkout", "--detach", sha], repoDir);
      runCmd(devmapBin, ["--db", dbPath, "--root", repoDir, "--no-daemon", "build", "."], repoDir);

      const affRes = runCmd(
        devmapBin,
        ["--db", dbPath, "--root", repoDir, "--no-daemon", "--json", "affected", ...changed],
        repoDir,
      );
      let affectedPaths = [];
      let failClosed = !affRes.ok;
      if (affRes.ok) {
        try {
          const parsed = JSON.parse(affRes.stdout);
          failClosed = Boolean(parsed.walk_incomplete || parsed.truncated);
          affectedPaths = (parsed.items || []).map((i) => i.file_path || i.path).filter(Boolean);
        } catch {
          failClosed = true;
        }
      }

      const fullRun = runCmd(corpus.full_test_cmd[0], corpus.full_test_cmd.slice(1), repoDir);
      fullWallMs += fullRun.durationMs;
      if (!fullRun.ok) fullSuiteFailures += 1;

      const scopedCmd = failClosed ? null : buildScopedCommand(corpus.language, affectedPaths, corpus.full_test_cmd);
      if (!scopedCmd) {
        fallbackCount += 1;
        scopedWallMs += fullRun.durationMs;
      } else {
        const scopedRun = runCmd(scopedCmd[0], scopedCmd.slice(1), repoDir);
        scopedWallMs += scopedRun.durationMs;
        if (!fullRun.ok && scopedRun.ok) {
          escapedDefects += 1;
        }
      }
    }
  } finally {
    rmSync(dbTmp, { recursive: true, force: true });
  }

  return {
    name: corpus.name,
    language: corpus.language,
    replayed_commits: commits.length,
    fallback_count: fallbackCount,
    full_suite_failures: fullSuiteFailures,
    escaped_defects: escapedDefects,
    scoped_wall_ms: scopedWallMs,
    full_wall_ms: fullWallMs,
  };
}

function main(argv) {
  let corporaPath = DEFAULT_CORPORA_PATH;
  let cacheDir = path.join(os.tmpdir(), "waylode-replay-cache");
  let outputPath = null;
  let devmapBin = process.env.DEVMAP_BIN || "devmap";

  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--corpora" && argv[i + 1]) {
      corporaPath = argv[i + 1];
      i += 1;
    } else if (argv[i] === "--cache-dir" && argv[i + 1]) {
      cacheDir = argv[i + 1];
      i += 1;
    } else if (argv[i] === "--output" && argv[i + 1]) {
      outputPath = argv[i + 1];
      i += 1;
    } else if (argv[i] === "--devmap-bin" && argv[i + 1]) {
      devmapBin = argv[i + 1];
      i += 1;
    }
  }

  const cfg = JSON.parse(readFileSync(corporaPath, "utf8"));
  const thresholds = { ...DEFAULT_THRESHOLDS, ...(cfg.thresholds || {}) };
  const ver = runCmd(devmapBin, ["--version"], process.cwd());
  const workDir = mkdtempSync(path.join(os.tmpdir(), "waylode-replay-work-"));
  const results = [];

  try {
    for (const corpus of cfg.corpora) {
      const repoDir = checkoutPinnedRepo(corpus, cacheDir, workDir);
      results.push(replayCorpus(corpus, repoDir, devmapBin));
    }
  } finally {
    rmSync(workDir, { recursive: true, force: true });
  }

  const report = evaluateReplayCalibration(results, thresholds, {
    devmapVersion: ver.stdout.trim(),
  });
  const rendered = `${JSON.stringify(report, null, 2)}\n`;
  if (outputPath) {
    mkdirSync(path.dirname(outputPath), { recursive: true });
    writeFileSync(outputPath, rendered, "utf8");
  } else {
    process.stdout.write(rendered);
  }

  if (!report.summary.passed) {
    for (const failure of report.summary.failures) {
      process.stderr.write(`FAIL: ${failure}\n`);
    }
    return 1;
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv.slice(2)));
}
