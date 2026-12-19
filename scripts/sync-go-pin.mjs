#!/usr/bin/env node
/**
 * Sync GitPulse's patch-level Go pins (and optional DEVCOUNCIL_PIN) when
 * DevCouncil bumps its Go patch version.
 *
 * Updates:
 *   - go/go.mod
 *   - plugins/waylode/skills/merge-train/failset/go.mod
 *   - Containerfile.linux-test (ARG GO_VERSION=...)
 *   - .github/workflows/ci.yml (DEVCOUNCIL_PIN, when --devcouncil-commit is provided)
 *
 * Usage:
 *   node scripts/sync-go-pin.mjs --go-version 1.27.6 [--devcouncil-commit <40-hex>] [--root DIR] [--dry-run]
 */
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const PATCH_VERSION_RE = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const SHA40_RE = /^[0-9a-f]{40}$/;

/**
 * Validate Go patch version string (X.Y.Z).
 *
 * @param {string} version
 */
export function validateGoVersion(version) {
  if (typeof version !== "string" || !PATCH_VERSION_RE.test(version)) {
    throw new Error(`invalid Go patch version ${JSON.stringify(version)} (expected X.Y.Z)`);
  }
}

/**
 * Apply Go patch version (and optional DevCouncil commit pin) updates.
 *
 * @param {object} opts
 * @param {string} [opts.root]
 * @param {string} opts.goVersion
 * @param {string} [opts.devcouncilCommit]
 * @param {boolean} [opts.dryRun]
 * @returns {{ goVersion: string, devcouncilCommit: string | null, updated: string[] }}
 */
export function applyGoPinSync({ root = DEFAULT_ROOT, goVersion, devcouncilCommit = "", dryRun = false }) {
  validateGoVersion(goVersion);
  const commit = devcouncilCommit ? devcouncilCommit.trim() : "";
  if (commit && !SHA40_RE.test(commit)) {
    throw new Error(`invalid 40-char DevCouncil commit SHA: ${JSON.stringify(commit)}`);
  }

  /** @type {string[]} */
  const updated = [];

  const goModFiles = [
    "go/go.mod",
    "plugins/waylode/skills/merge-train/failset/go.mod",
  ];

  for (const rel of goModFiles) {
    const filePath = path.join(root, rel);
    const text = readFileSync(filePath, "utf8");
    const re = /^(go\s+)(\S+)(\s*)$/m;
    if (!re.test(text)) {
      throw new Error(`could not locate go directive in ${rel}`);
    }
    const next = text.replace(re, `$1${goVersion}$3`);
    if (next !== text) {
      if (!dryRun) writeFileSync(filePath, next, "utf8");
      updated.push(rel);
    }
  }

  const containerRel = "Containerfile.linux-test";
  const containerPath = path.join(root, containerRel);
  const containerText = readFileSync(containerPath, "utf8");
  const containerRe = /^(ARG\s+GO_VERSION=)(\S+)(\s*)$/m;
  if (!containerRe.test(containerText)) {
    throw new Error(`could not locate ARG GO_VERSION in ${containerRel}`);
  }
  const nextContainer = containerText.replace(containerRe, `$1${goVersion}$3`);
  if (nextContainer !== containerText) {
    if (!dryRun) writeFileSync(containerPath, nextContainer, "utf8");
    updated.push(containerRel);
  }

  if (commit) {
    const ciRel = ".github/workflows/ci.yml";
    const ciPath = path.join(root, ciRel);
    const ciText = readFileSync(ciPath, "utf8");
    const pinRe = /^(\s*DEVCOUNCIL_PIN:\s+)([0-9a-f]{40})(\s*)$/m;
    if (!pinRe.test(ciText)) {
      throw new Error(`could not locate DEVCOUNCIL_PIN in ${ciRel}`);
    }
    const nextCi = ciText.replace(pinRe, `$1${commit}$3`);
    if (nextCi !== ciText) {
      if (!dryRun) writeFileSync(ciPath, nextCi, "utf8");
      updated.push(ciRel);
    }
  }

  return { goVersion, devcouncilCommit: commit || null, updated };
}

/**
 * @param {string[]} argv
 */
function main(argv) {
  let goVersion = "";
  let devcouncilCommit = "";
  let root = DEFAULT_ROOT;
  let dryRun = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--go-version") {
      goVersion = argv[++i] ?? "";
    } else if (arg === "--devcouncil-commit") {
      devcouncilCommit = argv[++i] ?? "";
    } else if (arg === "--root") {
      root = path.resolve(argv[++i] ?? "");
    } else if (arg === "--dry-run") {
      dryRun = true;
    } else {
      console.error(`sync-go-pin: unknown argument: ${arg}`);
      return 1;
    }
  }

  const summary = applyGoPinSync({ root, goVersion, devcouncilCommit, dryRun });
  console.log(JSON.stringify(summary));
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    process.exit(main(process.argv.slice(2)));
  } catch (err) {
    console.error(`ERROR: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
