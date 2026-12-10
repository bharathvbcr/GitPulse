#!/usr/bin/env node
/**
 * Contract checker: forbid deprecated `@lucide/svelte` icon aliases in `src/`.
 *
 * `@lucide/svelte` v1 re-exports legacy v0 icon names through its aliases
 * barrel (`dist/aliases/aliases.js`), which upstream marks `@deprecated` and
 * may remove in a future major release. Importing those aliases also splits
 * the frontend across two names for the same glyph (e.g. `AlertCircle` vs.
 * `CircleAlert`).
 *
 * This checker scans every `.svelte`, `.ts`, `.js`, and `.mjs` file under
 * `src/` and fails if any `@lucide/svelte` import specifier (including
 * multi-line blocks, `import type`, and `Foo as Bar` aliases) or
 * `import("@lucide/svelte").Foo` type reference uses a deprecated alias.
 *
 * Exit codes: 0 contract holds · 1 deprecated alias found · 2 invalid usage / internal error.
 */

import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_SRC_DIR = path.join(REPO_ROOT, "src");

/**
 * Deprecated `@lucide/svelte` v0 aliases mapped to their canonical v1 names.
 * Keep sorted by deprecated alias name.
 * @type {Readonly<Record<string, string>>}
 */
export const DEPRECATED_LUCIDE_ALIASES = Object.freeze({
  AlertCircle: "CircleAlert",
  AlertTriangle: "TriangleAlert",
  CheckCircle2: "CircleCheck",
  CircleHelp: "CircleQuestionMark",
  Columns: "Columns2",
  DownloadCloud: "CloudDownload",
  Edit3: "PenLine",
  Filter: "Funnel",
  GitCommit: "GitCommitHorizontal",
  HelpCircle: "CircleQuestionMark",
  Loader2: "LoaderCircle",
  MoreHorizontal: "Ellipsis",
  MoreVertical: "EllipsisVertical",
  PauseCircle: "CirclePause",
  ShieldQuestion: "ShieldQuestionMark",
  Sliders: "SlidersVertical",
  Unlock: "LockOpen",
  WrapText: "TextWrap",
  XCircle: "CircleX",
});

const SOURCE_FILE_RE = /\.(svelte|ts|js|mjs)$/;

/**
 * Compute 1-based line number for a character offset in `text`.
 * @param {string} text
 * @param {number} offset
 * @returns {number}
 */
function lineNumberAt(text, offset) {
  let line = 1;
  for (let i = 0; i < offset && i < text.length; i++) {
    if (text.charCodeAt(i) === 10) line++;
  }
  return line;
}

/**
 * Strip `//` and `/* ... *\/` comments inside an import specifier block while
 * preserving newlines so character offsets still map to accurate line numbers.
 * @param {string} block
 * @returns {string}
 */
function maskCommentsPreservingLines(block) {
  return block
    .replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, " "))
    .replace(/\/\/[^\n]*/g, (match) => " ".repeat(match.length));
}

/**
 * @typedef {{
 *   file: string,
 *   line: number,
 *   alias: string,
 *   canonical: string,
 * }} LucideImportViolation
 */

/**
 * Scan a single source file's text for deprecated `@lucide/svelte` alias
 * imports (named imports, multi-line imports, aliased `Foo as Bar` imports,
 * `import type` imports, and `import("@lucide/svelte").Foo` type queries).
 *
 * @param {string} text
 * @param {string} filePath
 * @returns {LucideImportViolation[]}
 */
export function scanSourceForDeprecatedLucideImports(text, filePath) {
  /** @type {LucideImportViolation[]} */
  const violations = [];

  // 1. Named import statements (single-line or multi-line, optional `type`).
  const importRe = /\bimport\s+(?:type\s+)?\{([^}]*)\}\s*from\s*["']@lucide\/svelte["']/gs;
  for (const match of text.matchAll(importRe)) {
    const rawBlock = match[1];
    const blockStart = (match.index ?? 0) + match[0].indexOf("{") + 1;
    const masked = maskCommentsPreservingLines(rawBlock);

    let cursor = 0;
    for (const part of masked.split(",")) {
      const partStart = cursor;
      cursor += part.length + 1;

      const trimmed = part.trim();
      if (!trimmed) continue;

      // Match optional `type` modifier, the imported symbol name, and optional `as LocalName`.
      const specMatch = part.match(/^\s*(?:type\s+)?([A-Za-z_$][A-Za-z0-9_$]*)(?:\s+as\s+[A-Za-z_$][A-Za-z0-9_$]*)?\s*$/);
      if (!specMatch) continue;

      const importedName = specMatch[1];
      const canonical = DEPRECATED_LUCIDE_ALIASES[importedName];
      if (!canonical) continue;

      const nameOffsetInPart = part.indexOf(importedName);
      const absoluteOffset = blockStart + partStart + Math.max(0, nameOffsetInPart);
      violations.push({
        file: filePath,
        line: lineNumberAt(text, absoluteOffset),
        alias: importedName,
        canonical,
      });
    }
  }

  // 2. Inline `import("@lucide/svelte").Symbol` type queries.
  const inlineImportRe = /\bimport\(\s*["']@lucide\/svelte["']\s*\)\s*\.\s*([A-Za-z_$][A-Za-z0-9_$]*)/g;
  for (const match of text.matchAll(inlineImportRe)) {
    const importedName = match[1];
    const canonical = DEPRECATED_LUCIDE_ALIASES[importedName];
    if (!canonical) continue;
    const absoluteOffset = (match.index ?? 0) + match[0].lastIndexOf(importedName);
    violations.push({
      file: filePath,
      line: lineNumberAt(text, absoluteOffset),
      alias: importedName,
      canonical,
    });
  }

  return violations;
}

/**
 * Recursively list matching source files under `dir` in sorted order.
 * @param {string} dir
 * @returns {string[]}
 */
function collectSourceFiles(dir) {
  /** @type {string[]} */
  const files = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...collectSourceFiles(fullPath));
    } else if (entry.isFile() && SOURCE_FILE_RE.test(entry.name)) {
      files.push(fullPath);
    }
  }
  return files.sort();
}

/**
 * Scan every source file under `srcDir` for deprecated `@lucide/svelte` aliases.
 *
 * @param {{ srcDir?: string, rootDir?: string }} [options]
 * @returns {{ filesChecked: number, violations: LucideImportViolation[] }}
 */
export function checkLucideImports(options = {}) {
  const srcDir = path.resolve(options.srcDir ?? DEFAULT_SRC_DIR);
  const rootDir = path.resolve(options.rootDir ?? path.dirname(srcDir));
  const files = collectSourceFiles(srcDir);
  /** @type {LucideImportViolation[]} */
  const violations = [];

  for (const fullPath of files) {
    const relPath = path.relative(rootDir, fullPath).split(path.sep).join("/");
    const text = readFileSync(fullPath, "utf8");
    violations.push(...scanSourceForDeprecatedLucideImports(text, relPath));
  }

  return { filesChecked: files.length, violations };
}

const USAGE = {
  name: "check-lucide-imports",
  summary: "Verify that no file under src/ imports deprecated @lucide/svelte icon aliases.",
  flags: [
    { flag: "--src <dir>", description: "alternate source directory to scan (default: src/)" },
    { flag: "--help, -h", description: "show this help and exit 0" },
  ],
  exits: "0 no deprecated aliases · 1 deprecated alias found · 2 invalid usage or I/O error",
};

/**
 * @param {string[]} argv
 * @returns {{ help: boolean, srcDir: string }}
 */
function parseArgs(argv) {
  if (wantsHelp(argv)) return { help: true, srcDir: DEFAULT_SRC_DIR };
  let srcDir = DEFAULT_SRC_DIR;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--src") {
      const value = argv[++i];
      if (!value) throw new Error("--src requires a directory path");
      srcDir = path.resolve(value);
    } else {
      throw new Error(`unknown option: ${arg}`);
    }
  }
  return { help: false, srcDir };
}

/**
 * CLI entry point.
 * @param {string[]} [argv]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2)) {
  let parsed;
  try {
    parsed = parseArgs(argv);
  } catch (err) {
    console.error(`check-lucide-imports: ${err instanceof Error ? err.message : String(err)}`);
    console.error("Run with --help for usage.");
    return 2;
  }

  if (parsed.help) {
    console.log(formatUsage(USAGE));
    return 0;
  }

  try {
    if (!statSync(parsed.srcDir).isDirectory()) {
      console.error(`check-lucide-imports: not a directory: ${parsed.srcDir}`);
      return 2;
    }
  } catch (err) {
    console.error(`check-lucide-imports: cannot read ${parsed.srcDir}: ${err instanceof Error ? err.message : String(err)}`);
    return 2;
  }

  const { filesChecked, violations } = checkLucideImports({
    srcDir: parsed.srcDir,
    rootDir: parsed.srcDir === DEFAULT_SRC_DIR ? REPO_ROOT : parsed.srcDir,
  });

  if (violations.length === 0) {
    console.log(`Lucide import contract holds (${filesChecked} files checked, 0 deprecated aliases).`);
    return 0;
  }

  console.error(`Found ${violations.length} deprecated @lucide/svelte alias import(s):`);
  for (const v of violations) {
    console.error(`  ${v.file}:${v.line}  ${v.alias} -> use ${v.canonical}`);
  }
  return 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
