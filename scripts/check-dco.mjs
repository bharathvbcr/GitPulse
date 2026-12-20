#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Verifies Developer Certificate of Origin (DCO 1.1) `Signed-off-by:` trailers
 * on every non-merge commit in a git revision range (`BASE..TIP`).
 *
 * Usage:
 *   node scripts/check-dco.mjs [<tip> [<base>]]
 *
 * Defaults:
 *   <tip>  HEAD
 *   <base> origin/main
 *
 * Exit codes:
 *   0  every non-merge commit in BASE..TIP has a valid `Signed-off-by:` trailer
 *   1  one or more non-merge commits lack a valid `Signed-off-by:` trailer
 *   2  usage error or revision range could not be resolved
 */
import { execFileSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Matches a DCO 1.1 `Signed-off-by: Name <email@domain.tld>` trailer line.
 * Requires a non-empty name and a syntactically valid email address in angle brackets.
 */
export const DCO_SIGNOFF_RE = /^Signed-off-by:\s+\S.*\s+<[^<>\s@]+@[^<>\s@]+\.[^<>\s@]+>\s*$/m;

/**
 * Returns true when `message` contains a valid DCO 1.1 `Signed-off-by:` trailer.
 * @param {string} message
 * @returns {boolean}
 */
export function hasValidDcoSignoff(message) {
  return DCO_SIGNOFF_RE.test(message.replace(/\r\n/g, "\n"));
}

/**
 * Resolves a git revision to its full commit SHA, or returns null if invalid.
 * @param {string} rev
 * @param {string} cwd
 * @returns {string | null}
 */
function resolveCommit(rev, cwd) {
  try {
    return execFileSync("git", ["rev-parse", "--verify", "--quiet", "--end-of-options", `${rev}^{commit}`], {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
  } catch {
    return null;
  }
}

/**
 * Checks every non-merge commit reachable from `tip` and not from `base` for a
 * valid DCO 1.1 `Signed-off-by:` trailer.
 *
 * @param {{ tip: string, base: string, cwd?: string }} opts
 * @returns {{ ok: boolean, exitCode: 0 | 1 | 2, checkedCount: number, unsigned: Array<{ sha: string, shortSha: string, subject: string }>, error?: string }}
 */
export function checkDcoRange({ tip, base, cwd = REPO_ROOT }) {
  const tipSha = resolveCommit(tip, cwd);
  if (!tipSha) {
    return { ok: false, exitCode: 2, checkedCount: 0, unsigned: [], error: `tip revision '${tip}' is not a commit in this repository` };
  }
  const baseSha = resolveCommit(base, cwd);
  if (!baseSha) {
    return { ok: false, exitCode: 2, checkedCount: 0, unsigned: [], error: `base revision '${base}' is not a commit in this repository` };
  }

  let raw = "";
  try {
    raw = execFileSync(
      "git",
      ["log", "--no-merges", "--format=%H%x1f%h%x1f%s%x1f%B%x1e", tipSha, "--not", baseSha, "--"],
      { cwd, encoding: "utf8", maxBuffer: 16 * 1024 * 1024 },
    );
  } catch (err) {
    return {
      ok: false,
      exitCode: 2,
      checkedCount: 0,
      unsigned: [],
      error: `could not list commits in ${baseSha}..${tipSha}: ${err instanceof Error ? err.message : String(err)}`,
    };
  }

  const records = raw
    .split("\x1e")
    .map((r) => r.replace(/^\r?\n/, ""))
    .filter((r) => r.length > 0);

  /** @type {Array<{ sha: string, shortSha: string, subject: string }>} */
  const unsigned = [];
  for (const record of records) {
    const parts = record.split("\x1f");
    if (parts.length < 4) continue;
    const [sha, shortSha, subject, ...bodyParts] = parts;
    const body = bodyParts.join("\x1f");
    if (!hasValidDcoSignoff(body)) {
      unsigned.push({ sha, shortSha, subject });
    }
  }

  return {
    ok: unsigned.length === 0,
    exitCode: unsigned.length === 0 ? 0 : 1,
    checkedCount: records.length,
    unsigned,
  };
}

/**
 * Formats the failure output with remediation instructions matching CONTRIBUTING.md.
 * @param {Array<{ sha: string, shortSha: string, subject: string }>} unsigned
 * @returns {string}
 */
export function formatRemediation(unsigned) {
  const lines = [
    `FAIL: ${unsigned.length} commit(s) are missing a valid DCO 1.1 Signed-off-by trailer:`,
    ...unsigned.map((c) => `  - ${c.shortSha} ${c.subject}`),
    "",
    "Every non-merge commit must include a `Signed-off-by: Your Name <you@example.com>` trailer",
    "certifying the Developer Certificate of Origin 1.1 (see DCO.txt and CONTRIBUTING.md).",
    "",
    "To fix:",
    "  - Single commit:    git commit --amend -s --no-edit",
    "  - Multiple commits: git rebase --signoff main",
    "  - Then update your PR branch: git push --force-with-lease",
  ];
  return lines.join("\n");
}

export function usage() {
  return formatUsage({
    name: "check-dco",
    summary: "Verify that every non-merge commit in BASE..TIP carries a valid DCO 1.1 Signed-off-by trailer.",
    flags: [
      { flag: "<tip>", description: "Tip commit/ref to check (default: HEAD)" },
      { flag: "<base>", description: "Base commit/ref to exclude (default: origin/main)" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 all non-merge commits signed off · 1 unsigned commit(s) found · 2 usage or git range error",
  });
}

/**
 * @param {string[]} [argv]
 * @param {{ cwd?: string, stdout?: (line: string) => void, stderr?: (line: string) => void }} [io]
 * @returns {0 | 1 | 2}
 */
export function main(
  argv = process.argv.slice(2),
  io = { cwd: REPO_ROOT, stdout: console.log, stderr: console.error },
) {
  const stdout = io.stdout ?? console.log;
  const stderr = io.stderr ?? console.error;
  if (wantsHelp(argv)) {
    stdout(usage());
    return 0;
  }
  const positional = argv.filter((a) => !a.startsWith("-"));
  const unknown = argv.filter((a) => a.startsWith("-"));
  if (unknown.length > 0 || positional.length > 2) {
    stderr(`FAIL: unexpected arguments: ${argv.join(" ")}\n`);
    stderr(usage());
    return 2;
  }
  const tip = positional[0] ?? "HEAD";
  const base = positional[1] ?? "origin/main";
  const result = checkDcoRange({ tip, base, cwd: io.cwd ?? REPO_ROOT });
  if (result.exitCode === 2) {
    stderr(`FAIL: ${result.error}`);
    return 2;
  }
  if (!result.ok) {
    stderr(formatRemediation(result.unsigned));
    return 1;
  }
  stdout(`OK: ${result.checkedCount} non-merge commit(s) in ${base}..${tip} carry valid DCO 1.1 Signed-off-by trailers.`);
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
