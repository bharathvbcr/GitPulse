#!/usr/bin/env node
/**
 * Deterministic cross-PR file and hunk-range collision gate for GitHub Actions.
 *
 * Compares the current pull request's changed files and base-anchored diff
 * hunks against fetched open peer PR refs using plain Git (`git diff` and
 * `git merge-base`). Emits GitHub Actions annotations and a Markdown job
 * summary without leaking author emails or source snippets.
 *
 * Exit codes:
 *   0 — clean, skipped (`--mode off`), or advisory findings (`--mode advisory`)
 *   1 — blocking hunk collision detected (`--mode enforce`)
 *   2 — usage error or fail-closed incomplete peer scan (`--mode enforce`)
 */

import { spawnSync } from "node:child_process";
import { appendFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const VALID_MODES = new Set(["advisory", "enforce", "off"]);

/**
 * Parse unified=0 diff output into base-coordinate line intervals `[start, end]`.
 *
 * In `@@ -oldStart[,oldCount] +newStart[,newCount] @@`:
 *   - `oldCount > 0` modifies/deletes `[oldStart, oldStart + oldCount - 1]`
 *   - `oldCount === 0` inserts at anchor `[max(1, oldStart), max(1, oldStart)]`
 *
 * @param {string} diffText
 * @returns {Array<{ start: number, end: number }>}
 */
export function parseUnifiedZeroBaseRanges(diffText) {
  /** @type {Array<{ start: number, end: number }>} */
  const ranges = [];
  const hunkRe = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/gm;
  let match;
  while ((match = hunkRe.exec(diffText)) !== null) {
    const oldStart = Number.parseInt(match[1], 10);
    const oldCount = match[2] === undefined ? 1 : Number.parseInt(match[2], 10);
    if (oldCount === 0) {
      const anchor = Math.max(1, oldStart);
      ranges.push({ start: anchor, end: anchor });
    } else {
      ranges.push({ start: oldStart, end: oldStart + oldCount - 1 });
    }
  }
  return ranges;
}

/**
 * Return overlapping intervals between two lists of `[start, end]` ranges.
 *
 * @param {Array<{ start: number, end: number }>} left
 * @param {Array<{ start: number, end: number }>} right
 * @returns {Array<{ start: number, end: number }>}
 */
export function findOverlappingRanges(left, right) {
  /** @type {Array<{ start: number, end: number }>} */
  const overlaps = [];
  for (const a of left) {
    for (const b of right) {
      if (a.start <= b.end && b.start <= a.end) {
        overlaps.push({
          start: Math.max(a.start, b.start),
          end: Math.min(a.end, b.end),
        });
      }
    }
  }
  return overlaps;
}

/**
 * Sanitize a string for safe inclusion in a GitHub Actions workflow command.
 *
 * @param {string} value
 * @returns {string}
 */
function sanitizeAnnotation(value) {
  return String(value).replace(/\r|\n/g, " ").replace(/%/g, "%25").replace(/::/g, " ");
}

/**
 * Run a git command safely without shell interpolation.
 *
 * @param {string} repo
 * @param {string[]} args
 * @returns {{ ok: boolean, stdout: string, stderr: string }}
 */
function runGit(repo, args) {
  const result = spawnSync("git", ["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", ...args], {
    cwd: repo,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  });
  return {
    ok: result.status === 0 && !result.error,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
}

/**
 * Parse and deduplicate comma-separated peer refs.
 *
 * @param {string} raw
 * @returns {string[]}
 */
export function parsePeerRefs(raw) {
  if (!raw) return [];
  const seen = new Set();
  const refs = [];
  for (const part of raw.split(",")) {
    const trimmed = part.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    refs.push(trimmed);
  }
  return refs;
}

/**
 * Evaluate cross-PR collisions in `repo` between `base..head` and `peerRefs`.
 *
 * @param {{
 *   repo: string,
 *   base: string,
 *   head: string,
 *   peerRefs: string[],
 *   maxPeers: number,
 *   mode: "advisory" | "enforce" | "off",
 *   incomplete?: boolean,
 *   incompleteReasons?: string[],
 * }} opts
 */
export function evaluatePrCollisions(opts) {
  const mode = opts.mode;
  const incompleteReasons = [...(opts.incompleteReasons ?? [])];
  let incomplete = Boolean(opts.incomplete);

  if (mode === "off") {
    return {
      mode,
      outcome: "skipped",
      exitCode: 0,
      peersChecked: 0,
      prChangedFiles: [],
      collisions: [],
      fileOverlaps: [],
      incomplete: false,
      incompleteReasons: [],
    };
  }

  if (!opts.base || opts.base.startsWith("-") || !opts.head || opts.head.startsWith("-")) {
    return {
      mode,
      outcome: "error",
      exitCode: 2,
      peersChecked: 0,
      prChangedFiles: [],
      collisions: [],
      fileOverlaps: [],
      incomplete: true,
      incompleteReasons: ["base and head refs must be non-empty and must not start with '-'"],
    };
  }

  const baseRes = runGit(opts.repo, ["rev-parse", "--verify", `${opts.base}^{commit}`]);
  const headRes = runGit(opts.repo, ["rev-parse", "--verify", `${opts.head}^{commit}`]);
  if (!baseRes.ok || !headRes.ok) {
    return {
      mode,
      outcome: "error",
      exitCode: 2,
      peersChecked: 0,
      prChangedFiles: [],
      collisions: [],
      fileOverlaps: [],
      incomplete: true,
      incompleteReasons: ["failed to resolve base or head commit"],
    };
  }

  const baseSha = baseRes.stdout.trim();
  const headSha = headRes.stdout.trim();
  const prMergeBaseRes = runGit(opts.repo, ["merge-base", baseSha, headSha]);
  if (!prMergeBaseRes.ok) {
    return {
      mode,
      outcome: "error",
      exitCode: 2,
      peersChecked: 0,
      prChangedFiles: [],
      collisions: [],
      fileOverlaps: [],
      incomplete: true,
      incompleteReasons: ["failed to compute merge-base between base and head"],
    };
  }
  const prMergeBase = prMergeBaseRes.stdout.trim();

  const prFilesRes = runGit(opts.repo, ["diff", "--name-only", "--no-renames", `${prMergeBase}..${headSha}`]);
  if (!prFilesRes.ok) {
    return {
      mode,
      outcome: "error",
      exitCode: 2,
      peersChecked: 0,
      prChangedFiles: [],
      collisions: [],
      fileOverlaps: [],
      incomplete: true,
      incompleteReasons: ["failed to list PR changed files"],
    };
  }

  const prChangedFiles = prFilesRes.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  const prFileSet = new Set(prChangedFiles);

  let peerRefs = [...opts.peerRefs];
  if (peerRefs.length > opts.maxPeers) {
    peerRefs = peerRefs.slice(0, opts.maxPeers);
    incomplete = true;
    incompleteReasons.push(`peer refs truncated to max-peers (${opts.maxPeers})`);
  }

  /** @type {Map<string, Array<{ start: number, end: number }>>} */
  const prRangesByFile = new Map();
  /** @type {Array<{ path: string, startLine: number, endLine: number, peerCount: number }>} */
  const collisions = [];
  /** @type {Set<string>} */
  const collidingFiles = new Set();
  /** @type {Set<string>} */
  const overlapFiles = new Set();
  /** @type {Map<string, { path: string, startLine: number, endLine: number, peers: Set<string> }>} */
  const collisionBuckets = new Map();

  let peersChecked = 0;

  for (const peerRef of peerRefs) {
    if (!peerRef || peerRef.startsWith("-")) {
      incomplete = true;
      incompleteReasons.push("skipped invalid peer ref");
      continue;
    }

    const peerCommitRes = runGit(opts.repo, ["rev-parse", "--verify", `${peerRef}^{commit}`]);
    if (!peerCommitRes.ok) {
      incomplete = true;
      incompleteReasons.push("failed to resolve one or more peer refs");
      continue;
    }
    const peerSha = peerCommitRes.stdout.trim();

    const peerMergeBaseRes = runGit(opts.repo, ["merge-base", baseSha, peerSha]);
    if (!peerMergeBaseRes.ok) {
      incomplete = true;
      incompleteReasons.push("failed to compute merge-base for one or more peer refs");
      continue;
    }
    const peerMergeBase = peerMergeBaseRes.stdout.trim();

    const peerFilesRes = runGit(opts.repo, ["diff", "--name-only", "--no-renames", `${peerMergeBase}..${peerSha}`]);
    if (!peerFilesRes.ok) {
      incomplete = true;
      incompleteReasons.push("failed to list changed files for one or more peer refs");
      continue;
    }

    peersChecked += 1;
    if (prFileSet.size === 0) continue;

    const sharedFiles = peerFilesRes.stdout
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((file) => file && prFileSet.has(file));

    for (const file of sharedFiles) {
      let prRanges = prRangesByFile.get(file);
      if (!prRanges) {
        const prDiffRes = runGit(opts.repo, ["diff", "--unified=0", "--no-renames", `${prMergeBase}..${headSha}`, "--", file]);
        if (!prDiffRes.ok) {
          incomplete = true;
          incompleteReasons.push("failed to diff overlapping file on PR branch");
          continue;
        }
        prRanges = parseUnifiedZeroBaseRanges(prDiffRes.stdout);
        prRangesByFile.set(file, prRanges);
      }

      const peerDiffRes = runGit(opts.repo, ["diff", "--unified=0", "--no-renames", `${peerMergeBase}..${peerSha}`, "--", file]);
      if (!peerDiffRes.ok) {
        incomplete = true;
        incompleteReasons.push("failed to diff overlapping file on peer branch");
        continue;
      }
      const peerRanges = parseUnifiedZeroBaseRanges(peerDiffRes.stdout);
      const overlaps = findOverlappingRanges(prRanges, peerRanges);

      if (overlaps.length > 0) {
        collidingFiles.add(file);
        for (const overlap of overlaps) {
          const key = `${file}:${overlap.start}:${overlap.end}`;
          let bucket = collisionBuckets.get(key);
          if (!bucket) {
            bucket = { path: file, startLine: overlap.start, endLine: overlap.end, peers: new Set() };
            collisionBuckets.set(key, bucket);
          }
          bucket.peers.add(peerRef);
        }
      } else {
        overlapFiles.add(file);
      }
    }
  }

  for (const bucket of collisionBuckets.values()) {
    collisions.push({
      path: bucket.path,
      startLine: bucket.startLine,
      endLine: bucket.endLine,
      peerCount: bucket.peers.size,
    });
  }
  collisions.sort((a, b) => a.path.localeCompare(b.path) || a.startLine - b.startLine || a.endLine - b.endLine);

  const fileOverlaps = [...overlapFiles].filter((file) => !collidingFiles.has(file)).sort();
  const uniqueReasons = [...new Set(incompleteReasons)];

  let outcome = "success";
  let exitCode = 0;
  if (mode === "enforce") {
    if (collisions.length > 0) {
      outcome = "failure";
      exitCode = 1;
    } else if (incomplete) {
      outcome = "error";
      exitCode = 2;
    }
  } else if (collisions.length > 0 || incomplete) {
    outcome = "advisory";
    exitCode = 0;
  }

  return {
    mode,
    outcome,
    exitCode,
    peersChecked,
    prChangedFiles,
    collisions,
    fileOverlaps,
    incomplete,
    incompleteReasons: uniqueReasons,
  };
}

/**
 * Render a concise, privacy-safe Markdown summary.
 *
 * @param {ReturnType<typeof evaluatePrCollisions>} report
 * @returns {string}
 */
export function renderMarkdownSummary(report) {
  const lines = [
    "## PR Symbol Collision Gate",
    "",
    `| Metric | Value |`,
    `| --- | --- |`,
    `| Mode | \`${report.mode}\` |`,
    `| Outcome | \`${report.outcome}\` |`,
    `| Peers compared | ${report.peersChecked} |`,
    `| Overlapping hunks | ${report.collisions.length} |`,
    `| Disjoint file overlaps | ${report.fileOverlaps.length} |`,
    `| Scan complete | ${report.incomplete ? "no" : "yes"} |`,
    "",
  ];

  if (report.collisions.length > 0) {
    lines.push("### Overlapping Regions", "");
    for (const item of report.collisions) {
      const span = item.startLine === item.endLine ? `L${item.startLine}` : `L${item.startLine}-L${item.endLine}`;
      lines.push(`- \`${item.path}\` (${span}, ${item.peerCount} peer PR${item.peerCount === 1 ? "" : "s"})`);
    }
    lines.push("");
  }

  if (report.fileOverlaps.length > 0) {
    lines.push("### Disjoint File Overlaps", "");
    for (const file of report.fileOverlaps) {
      lines.push(`- \`${file}\``);
    }
    lines.push("");
  }

  if (report.incompleteReasons.length > 0) {
    lines.push("### Incomplete Scan Notes", "");
    for (const reason of report.incompleteReasons) {
      lines.push(`- ${reason}`);
    }
    lines.push("");
  }

  return `${lines.join("\n")}\n`;
}

/**
 * Parse CLI arguments for `scripts/pr-symbol-gate.mjs`.
 *
 * @param {string[]} argv
 */
export function parseArgs(argv) {
  const opts = {
    repo: process.cwd(),
    base: "",
    head: "HEAD",
    peerRefs: [],
    maxPeers: 20,
    mode: "advisory",
    incomplete: false,
    incompleteReasons: [],
    summaryOut: process.env.GITHUB_STEP_SUMMARY ?? "",
    json: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) throw new Error(`missing value for ${arg}`);
      i += 1;
      return argv[i];
    };

    if (arg === "--repo") opts.repo = path.resolve(next());
    else if (arg === "--base") opts.base = next();
    else if (arg === "--head") opts.head = next();
    else if (arg === "--peer-refs") opts.peerRefs = parsePeerRefs(next());
    else if (arg === "--max-peers") {
      const parsed = Number.parseInt(next(), 10);
      if (!Number.isInteger(parsed) || parsed <= 0) {
        throw new Error("--max-peers must be a positive integer");
      }
      opts.maxPeers = parsed;
    } else if (arg === "--mode") {
      const value = next();
      if (!VALID_MODES.has(value)) {
        throw new Error(`invalid --mode '${value}' (expected advisory, enforce, or off)`);
      }
      opts.mode = value;
    } else if (arg === "--incomplete") {
      opts.incomplete = true;
    } else if (arg === "--incomplete-reason") {
      opts.incomplete = true;
      opts.incompleteReasons.push(next());
    } else if (arg === "--summary-out") {
      opts.summaryOut = next();
    } else if (arg === "--json") {
      opts.json = true;
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }

  return opts;
}

function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    console.error(`::error::PR Symbol Collision Gate: ${sanitizeAnnotation(err instanceof Error ? err.message : String(err))}`);
    process.exit(2);
  }

  const report = evaluatePrCollisions(opts);
  const summary = renderMarkdownSummary(report);

  if (opts.summaryOut) {
    appendFileSync(opts.summaryOut, summary, "utf8");
  }

  if (opts.json) {
    process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  } else {
    const level = report.mode === "enforce" ? "error" : "warning";
    for (const item of report.collisions) {
      const msg = sanitizeAnnotation(
        `PR Symbol Collision Gate: overlapping edit region in ${item.path} (L${item.startLine}-L${item.endLine}) with ${item.peerCount} open peer PR(s)`,
      );
      console.log(`::${level} file=${sanitizeAnnotation(item.path)},line=${item.startLine}::${msg}`);
    }
    if (report.incomplete) {
      const reasonText = sanitizeAnnotation(report.incompleteReasons.join("; ") || "peer collision scan was incomplete");
      console.log(`::${level}::PR Symbol Collision Gate: incomplete peer check (${reasonText})`);
    }
    if (report.collisions.length === 0 && !report.incomplete) {
      console.log(
        `PR Symbol Collision Gate (${report.mode}): clean across ${report.peersChecked} peer PR(s) (${report.fileOverlaps.length} disjoint file overlap(s)).`,
      );
    }
  }

  process.exit(report.exitCode);
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
  main();
}
