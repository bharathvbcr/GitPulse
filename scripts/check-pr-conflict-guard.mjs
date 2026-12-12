#!/usr/bin/env node
/**
 * CI conflict-guard rule for active PR visibility consolidation.
 *
 * When a pull request carries an active consolidation label (default:
 * `pr-visibility-consolidation` or `consolidation`), touching shared
 * registration files is flagged so feature branches stay isolated to their
 * dedicated submodules and registries.
 */
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

/** @type {readonly string[]} */
export const SHARED_REGISTRATION_FILES = Object.freeze([
  "src-tauri/src/lib.rs",
  "src-tauri/src/commands/forge.rs",
  "src/lib/github/types.ts",
]);

/** @type {readonly string[]} */
export const DEFAULT_CONSOLIDATION_LABELS = Object.freeze([
  "pr-visibility-consolidation",
  "consolidation",
]);

/**
 * Normalizes a repository-relative path for cross-platform comparison.
 * @param {string} filePath
 * @returns {string}
 */
export function normalizeRepoPath(filePath) {
  return String(filePath ?? "")
    .trim()
    .replaceAll("\\", "/")
    .replace(/^\.\//, "");
}

/**
 * Parses labels from a JSON array string, label objects, or comma/newline-separated list.
 * @param {string | readonly (string | { name?: string })[]} raw
 * @returns {string[]}
 */
export function parseLabels(raw) {
  if (Array.isArray(raw)) {
    return raw
      .map((item) => (typeof item === "string" ? item : item?.name ?? ""))
      .map((name) => name.trim())
      .filter(Boolean);
  }
  const text = String(raw ?? "").trim();
  if (!text) return [];
  if (text.startsWith("[")) {
    try {
      const parsed = JSON.parse(text);
      if (Array.isArray(parsed)) return parseLabels(parsed);
    } catch {
      // Fall back to delimiter splitting below.
    }
  }
  return text
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter(Boolean);
}

/**
 * Evaluates whether a PR violates the shared registration file conflict guard.
 * @param {{
 *   labels?: string | readonly (string | { name?: string })[];
 *   changedFiles?: readonly string[];
 *   consolidationLabels?: readonly string[];
 *   sharedFiles?: readonly string[];
 * }} options
 */
export function evaluateConflictGuard({
  labels = [],
  changedFiles = [],
  consolidationLabels = DEFAULT_CONSOLIDATION_LABELS,
  sharedFiles = SHARED_REGISTRATION_FILES,
}) {
  const normalizedLabels = parseLabels(labels);
  const activeSet = new Set(consolidationLabels.map((l) => l.toLowerCase()));
  const matchedLabels = normalizedLabels.filter((l) => activeSet.has(l.toLowerCase()));

  if (matchedLabels.length === 0) {
    return {
      active: false,
      flagged: false,
      matchedLabels: /** @type {string[]} */ ([]),
      flaggedFiles: /** @type {string[]} */ ([]),
      message: "Conflict guard inactive: no active consolidation label present.",
    };
  }

  const protectedSet = new Set(sharedFiles.map(normalizeRepoPath));
  const flaggedFiles = [
    ...new Set(changedFiles.map(normalizeRepoPath).filter((f) => protectedSet.has(f))),
  ];

  if (flaggedFiles.length === 0) {
    return {
      active: true,
      flagged: false,
      matchedLabels,
      flaggedFiles: /** @type {string[]} */ ([]),
      message: `Conflict guard passed (${matchedLabels.join(", ")}): no shared registration files modified.`,
    };
  }

  return {
    active: true,
    flagged: true,
    matchedLabels,
    flaggedFiles,
    message:
      `Conflict guard flagged (${matchedLabels.join(", ")}): PR modifies shared registration file(s): ` +
      `${flaggedFiles.join(", ")}. Isolate feature changes to dedicated submodules/registries or coordinate a seam PR.`,
  };
}

/**
 * @param {string} baseRef
 * @param {string} headRef
 * @returns {string[]}
 */
function readChangedFilesFromGit(baseRef, headRef) {
  const output = execFileSync("git", ["diff", "--name-only", `${baseRef}...${headRef}`], {
    encoding: "utf8",
  });
  return output
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

function main() {
  const labels = parseLabels(process.env.PR_LABELS ?? "");
  const consolidationLabels = process.env.CONSOLIDATION_LABELS
    ? parseLabels(process.env.CONSOLIDATION_LABELS)
    : DEFAULT_CONSOLIDATION_LABELS;

  /** @type {string[]} */
  let changedFiles = [];
  if (process.env.CHANGED_FILES !== undefined) {
    changedFiles = process.env.CHANGED_FILES.split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
  } else if (process.env.BASE_SHA && process.env.HEAD_SHA) {
    changedFiles = readChangedFilesFromGit(process.env.BASE_SHA, process.env.HEAD_SHA);
  }

  const result = evaluateConflictGuard({
    labels,
    changedFiles,
    consolidationLabels,
  });

  if (result.flagged) {
    for (const file of result.flaggedFiles) {
      console.error(`::error file=${file}::${result.message}`);
    }
    process.exitCode = 1;
    return;
  }

  console.log(result.message);
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  main();
}
