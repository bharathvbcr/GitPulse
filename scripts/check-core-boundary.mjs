#!/usr/bin/env node
/**
 * Boundary check for `@waylode/core` and desktop `src/lib/`.
 *
 * Ensures:
 *   1. `packages/waylode-core/src/` has zero Svelte, DOM, or Tauri imports or
 *      DOM global references (it is bundled by both desktop and React Native).
 *   2. Duplicate desktop implementations (`src/lib/diff/wordDiff.ts`,
 *      `src/lib/agents/plane.ts`) do not return.
 *   3. Consolidated helpers in `src/lib/` re-export from `@waylode/core`
 *      instead of duplicating implementations.
 *
 * Exit codes: 0 clean · 1 boundary violation.
 */
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const FORBIDDEN_IMPORT_PATTERNS = [
  { label: "Svelte import", re: /(?:^|[^a-zA-Z0-9_])(?:from|import|require)\s*\(?\s*["'](?:svelte(?:\/[^"']*)?|@sveltejs\/[^"']*|@lucide\/svelte(?:\/[^"']*)?|[^"']+\.svelte)["']/gm },
  { label: "Tauri import", re: /(?:^|[^a-zA-Z0-9_])(?:from|import|require)\s*\(?\s*["']@tauri-apps\/[^"']*["']/gm },
  { label: "DOM package import", re: /(?:^|[^a-zA-Z0-9_])(?:from|import|require)\s*\(?\s*["'](?:jsdom|happy-dom|@testing-library\/dom)["']/gm },
];

const FORBIDDEN_DOM_GLOBALS = /\b(?:window|document|navigator|localStorage|sessionStorage|HTMLElement|SVGElement|MutationObserver|ResizeObserver|IntersectionObserver)\b/g;

const FORBIDDEN_DUPLICATE_FILES = [
  "src/lib/diff/wordDiff.ts",
  "src/lib/agents/plane.ts",
];

const FORBIDDEN_LOCAL_DUPLICATES = [
  { file: "src/lib/repos/paths.ts", symbol: "normalizeRepoPath", re: /^\s*export\s+function\s+normalizeRepoPath\b/m },
  { file: "src/lib/agents/cwd.ts", symbol: "nearestContaining", re: /^\s*export\s+function\s+nearestContaining\b/m },
  { file: "src/lib/work/agentWorktree.ts", symbol: "agentLayout", re: /^\s*export\s+function\s+agentLayout\b/m },
  { file: "src/lib/terminal/sessionActivity.ts", symbol: "ATTENTION_EVENTS", re: /^\s*export\s+const\s+ATTENTION_EVENTS\s*=/m },
];

/**
 * Strips line comments, block comments, and string/template literals so DOM
 * global checks only flag executable identifier references.
 *
 * @param {string} source
 * @returns {string}
 */
function stripCommentsAndStrings(source) {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, " ")
    .replace(/\/\/[^\n]*/g, " ")
    .replace(/"(?:\\.|[^"\\\n])*"/g, "\"\"")
    .replace(/'(?:\\.|[^'\\\n])*'/g, "''")
    .replace(/`(?:\\.|[^`\\])*`/g, "``");
}

/**
 * Recursively lists `.ts`, `.tsx`, `.js`, and `.mjs` files under `dir`.
 *
 * @param {string} dir
 * @returns {string[]}
 */
function walkSourceFiles(dir) {
  if (!existsSync(dir)) return [];
  /** @type {string[]} */
  const files = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...walkSourceFiles(full));
    } else if (/\.(?:ts|tsx|js|mjs)$/.test(entry.name)) {
      files.push(full);
    }
  }
  return files.sort();
}

/**
 * Checks `@waylode/core` purity and desktop deduplication boundaries.
 *
 * @param {string} [rootDir]
 * @returns {string[]}
 */
export function checkCoreBoundary(rootDir = REPO_ROOT) {
  /** @type {string[]} */
  const violations = [];
  const coreSrcDir = path.join(rootDir, "packages", "waylode-core", "src");

  if (!existsSync(coreSrcDir)) {
    violations.push(`Missing core source directory: ${path.relative(rootDir, coreSrcDir)}`);
    return violations;
  }

  for (const file of walkSourceFiles(coreSrcDir)) {
    const rel = path.relative(rootDir, file).replaceAll("\\", "/");
    const source = readFileSync(file, "utf8");

    for (const { label, re } of FORBIDDEN_IMPORT_PATTERNS) {
      re.lastIndex = 0;
      const match = re.exec(source);
      if (match) {
        violations.push(`${rel}: forbidden ${label} (${match[0].trim()})`);
      }
    }

    const stripped = stripCommentsAndStrings(source);
    FORBIDDEN_DOM_GLOBALS.lastIndex = 0;
    const domMatch = FORBIDDEN_DOM_GLOBALS.exec(stripped);
    if (domMatch) {
      violations.push(`${rel}: forbidden DOM global reference (${domMatch[0]})`);
    }
  }

  for (const rel of FORBIDDEN_DUPLICATE_FILES) {
    if (existsSync(path.join(rootDir, rel))) {
      violations.push(`${rel}: duplicate desktop implementation must not exist (import from @waylode/core)`);
    }
  }

  for (const { file, symbol, re } of FORBIDDEN_LOCAL_DUPLICATES) {
    const full = path.join(rootDir, file);
    if (!existsSync(full)) continue;
    const source = readFileSync(full, "utf8");
    if (re.test(source)) {
      violations.push(`${file}: duplicates ${symbol} locally (re-export from @waylode/core instead)`);
    }
  }

  return violations;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const violations = checkCoreBoundary(REPO_ROOT);
  if (violations.length > 0) {
    console.error("Core boundary check failed:");
    for (const v of violations) console.error(`  - ${v}`);
    process.exit(1);
  }
  console.log("Core boundary check passed: @waylode/core is pure and desktop has zero duplicate copies.");
}
