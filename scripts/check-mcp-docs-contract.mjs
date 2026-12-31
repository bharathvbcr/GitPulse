#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * CI drift gate for Waylode MCP documentation, agent skills, and relative links.
 *
 * Verifies:
 *   1. Every canonical MCP tool in src-tauri/src/mcp/tool_input_schemas.snapshot.json
 *      is documented in user docs (README.md, docs/**\/*.md, wiki/**\/*.md) using
 *      word-boundary matching (so substring collisions cannot satisfy coverage).
 *   2. Every canonical MCP tool is surfaced in at least one agent skill/instruction
 *      file (AGENTS.md, CLAUDE.md, .agents/**, .claude/**, .claude-plugin/**, plugins/**).
 *   3. No tracked documentation file states a stale total, waylode_*, or devmap_*
 *      tool count (while preserving historical v0.2.0-beta.1 66-tool gitpulse_* notes),
 *      or a stale resource or facet count (src-tauri/src/mcp/resources.rs).
 *      Counts of waylode_* and devmap_*, and totals stated with them or "on `main`",
 *      are checked on beta.1 lines too: that release had neither prefix.
 *   4. Every relative Markdown link across README.md, docs/**\/*.md, and wiki/**\/*.md
 *      resolves to an existing file (skipping fenced code blocks and inline code spans,
 *      and URL-decoding encoded spaces such as %20).
 */

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const DEFAULT_ROOT = path.resolve(__dirname, "..");

export const DEFAULT_SNAPSHOT_REL = path.join(
  "src-tauri",
  "src",
  "mcp",
  "tool_input_schemas.snapshot.json",
);

export const DEFAULT_RESOURCES_REL = path.join("src-tauri", "src", "mcp", "resources.rs");

export const DEFAULT_USER_DOC_ENTRIES = ["README.md", "docs", "wiki"];

export const DEFAULT_SKILL_ENTRIES = [
  "AGENTS.md",
  "CLAUDE.md",
  ".agents",
  ".claude",
  ".claude-plugin",
  "plugins",
];

export const DEFAULT_COUNT_TRACKED_FILES = [
  "README.md",
  "CONTRIBUTING.md",
  "docs/AGENTS_GUIDE.md",
  "docs/ARCHITECTURE.md",
  "docs/FEATURES.md",
  "docs/WHY_WAYLODE.md",
  "docs/launch/MIGRATING_FROM_CONDUCTOR.md",
  "docs/launch/WHALE_FIELD_GUIDE.md",
  "wiki/MCP and Agents.md",
];

const IGNORED_DIRS = new Set([".git", "node_modules", "target", "dist", "build"]);
const SKILL_TEXT_EXTS = new Set([".md", ".json", ".txt", ".yaml", ".yml"]);

/** @param {string} value */
function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Word-boundary match for a tool name: rejects identifier characters ([A-Za-z0-9_])
 * immediately before or after the token.
 *
 * @param {string} text
 * @param {string} token
 */
export function hasWholeToken(text, token) {
  const pattern = new RegExp(`(?<![A-Za-z0-9_])${escapeRegExp(token)}(?![A-Za-z0-9_])`);
  return pattern.test(text);
}

/**
 * Parse canonical MCP tool names and counts from the schema snapshot.
 *
 * @param {string} snapshotPath
 */
export function loadCanonicalTools(snapshotPath) {
  const raw = readFileSync(snapshotPath, "utf8");
  const parsed = JSON.parse(raw);
  const tools = Object.keys(parsed).sort();
  const waylodeTools = tools.filter((name) => name.startsWith("waylode_"));
  const devmapTools = tools.filter((name) => name.startsWith("devmap_"));
  return {
    tools,
    waylodeTools,
    devmapTools,
    total: tools.length,
    waylodeCount: waylodeTools.length,
    devmapCount: devmapTools.length,
  };
}

/**
 * Read the advertised resources from the two tables in resources.rs: one URI
 * template per facet, and the server documents that need no repository.
 *
 * Throws when a table is missing or empty: a renamed table must fail this gate,
 * not count zero.
 *
 * @param {string} resourcesPath
 */
export function loadResourceCounts(resourcesPath) {
  const source = readFileSync(resourcesPath, "utf8");
  /** @param {string} table */
  const names = (table) => {
    const body = source.match(new RegExp(`^const ${table}: &\\[Facet\\] = &\\[\\n([\\s\\S]*?)^\\];`, "m"))?.[1] ?? "";
    // `name:` at the start of its line: a description may quote one.
    const found = [...body.matchAll(/^\s*name: "([^"]+)"/gm)].map((match) => match[1]);
    if (found.length === 0) throw new Error(`no ${table} table found in ${resourcesPath}`);
    return found;
  };
  const facets = names("FACETS");
  const serverDocs = names("SERVER_DOCS");
  return { facets, serverDocs, total: facets.length + serverDocs.length };
}

/**
 * Recursively collect files matching an extension predicate from a list of
 * relative files or directories.
 *
 * @param {string} rootDir
 * @param {string[]} entries
 * @param {Set<string> | null} [allowedExts] every extension when absent
 * @returns {string[]}
 */
export function collectFiles(rootDir, entries, allowedExts) {
  /** @type {string[]} */
  const results = [];

  /** @param {string} absPath */
  function walk(absPath) {
    if (!existsSync(absPath)) return;
    const stat = statSync(absPath);
    if (stat.isFile()) {
      const ext = path.extname(absPath).toLowerCase();
      if (!allowedExts || allowedExts.has(ext)) {
        results.push(absPath);
      }
      return;
    }
    if (!stat.isDirectory()) return;
    for (const entry of readdirSync(absPath, { withFileTypes: true })) {
      if (IGNORED_DIRS.has(entry.name)) continue;
      walk(path.join(absPath, entry.name));
    }
  }

  for (const rel of entries) {
    walk(path.join(rootDir, rel));
  }

  return results.sort();
}

/**
 * Verify every canonical tool appears with word boundaries in at least one file.
 *
 * @param {string[]} tools
 * @param {Array<{ absPath: string, content: string }>} fileRecords
 * @returns {string[]}
 */
export function checkToolCoverage(tools, fileRecords) {
  /** @type {string[]} */
  const missing = [];
  for (const tool of tools) {
    const found = fileRecords.some((rec) => hasWholeToken(rec.content, tool));
    if (!found) {
      missing.push(tool);
    }
  }
  return missing;
}

/**
 * Strip fenced code blocks line-by-line while preserving line numbers (replacing
 * fenced lines with empty strings).
 *
 * @param {string} content
 * @returns {string[]}
 */
export function maskFencedCodeLines(content) {
  const lines = content.split(/\r?\n/);
  /** @type {string[]} */
  const output = new Array(lines.length);
  /** @type {{ char: string, len: number } | null} */
  let activeFence = null;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trimStart();

    if (activeFence === null) {
      const openMatch = trimmed.match(/^(`{3,}|~{3,})/);
      if (openMatch) {
        activeFence = { char: openMatch[1][0], len: openMatch[1].length };
        output[i] = "";
      } else {
        output[i] = line;
      }
    } else {
      output[i] = "";
      const closeMatch = trimmed.match(/^(`{3,}|~{3,})\s*$/);
      if (
        closeMatch &&
        closeMatch[1][0] === activeFence.char &&
        closeMatch[1].length >= activeFence.len
      ) {
        activeFence = null;
      }
    }
  }

  return output;
}

/**
 * Strip inline backtick code spans from a single Markdown line so code examples
 * do not trigger link checks.
 *
 * @param {string} line
 */
function stripInlineCodeSpans(line) {
  return line.replace(/(`+)[^`]*?\1/g, (/** @type {string} */ match) => " ".repeat(match.length));
}

/** @param {string} target */
function isExternalTarget(target) {
  return /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(target) || target.startsWith("//");
}

/** @param {string} rawTarget */
function normalizeLinkTarget(rawTarget) {
  let target = rawTarget.trim();
  if (target.startsWith("<") && target.endsWith(">")) {
    target = target.slice(1, -1).trim();
  } else {
    // Strip optional title suffix: path "title" or path 'title'
    const spaceIdx = target.search(/\s+["']/);
    if (spaceIdx !== -1) {
      target = target.slice(0, spaceIdx).trim();
    }
  }
  return target;
}

/**
 * Check all relative Markdown links in a file, skipping fenced code blocks and
 * inline code spans, and URL-decoding percent-encoded paths.
 *
 * @param {{ rootDir: string, absPath: string, content: string }} input
 * @returns {Array<{ file: string, line: number, target: string, resolved: string }>}
 */
export function checkRelativeLinksInFile({ rootDir, absPath, content }) {
  /** @type {Array<{ file: string, line: number, target: string, resolved: string }>} */
  const broken = [];
  const relFile = path.relative(rootDir, absPath);
  const fileDir = path.dirname(absPath);
  const maskedLines = maskFencedCodeLines(content);

  const linkRegex = /!?\[[^\]]*\]\(([^)]+)\)/g;

  for (let idx = 0; idx < maskedLines.length; idx++) {
    const line = stripInlineCodeSpans(maskedLines[idx]);
    if (!line.includes("](")) continue;

    linkRegex.lastIndex = 0;
    let match;
    while ((match = linkRegex.exec(line)) !== null) {
      const target = normalizeLinkTarget(match[1]);
      if (!target || target.startsWith("#") || isExternalTarget(target)) {
        continue;
      }

      const pathOnly = target.split("#")[0].split("?")[0];
      if (!pathOnly) continue;

      let decodedPath = pathOnly;
      try {
        decodedPath = decodeURIComponent(pathOnly);
      } catch {
        // Leave undecodable sequences as-is so broken % escapes fail clearly.
      }

      const resolved = decodedPath.startsWith("/")
        ? path.join(rootDir, decodedPath)
        : path.resolve(fileDir, decodedPath);

      if (!existsSync(resolved)) {
        broken.push({
          file: relFile,
          line: idx + 1,
          target,
          resolved: path.relative(rootDir, resolved),
        });
      }
    }
  }

  return broken;
}

/** @param {string} line */
function isHistoricalOrDoNotSayLine(line) {
  // Preserve historical v0.2.0-beta.1 (66 gitpulse_* tools) notes.
  if (/\bv?0\.2\.0-beta\.1\b/i.test(line) || /\bbeta\.1\b/i.test(line)) {
    return true;
  }
  if (/\bgitpulse_\*/i.test(line)) {
    return true;
  }
  // Ignore "Do not say / Say instead" anti-pattern rows in field guides.
  if (/\b77\s+or\s+87\b/i.test(line) || /\bDon't say\b/i.test(line)) {
    return true;
  }
  return false;
}

/**
 * Detect stale MCP tool counts in tracked documentation files.
 *
 * @param {{
 *   rootDir: string,
 *   trackedFiles: string[],
 *   total: number,
 *   waylodeCount: number,
 *   devmapCount: number,
 * }} input
 * @returns {Array<{ file: string, line: number, found: string, expected: string }>}
 */
export function checkStaleToolCounts({
  rootDir,
  trackedFiles,
  total,
  waylodeCount,
  devmapCount,
}) {
  // Counts that are always about the current server, also on a line that mentions
  // beta.1: that release's tools were `gitpulse_*`, and it had no waylode_* or devmap_*.
  /** @type {Array<{ pattern: RegExp, count: number, unit: string }>} */
  const current = [
    // "<N> tools (<W> waylode_*", "<N> tools: <W> waylode_*" and "<N> tools on `main`"
    {
      pattern: /\b(\d+)\s+(?:MCP\s+)?tools\b(?=\*{0,2}(?:\s+on\s+`main`|\s*[(:]\s*`?\d+\s+`?waylode_\*))/gi,
      count: total,
      unit: "tools",
    },
    // "<N> on `main` (66 in beta.1)", the short form next to the older count
    { pattern: /\b(\d+)\s+on\s+`main`(?=\s+\(66 in beta\.1\))/gi, count: total, unit: "tools on `main`" },
    { pattern: /\b(\d+)\s+`?waylode_\*/gi, count: waylodeCount, unit: "waylode_*" },
    { pattern: /\b(\d+)\s+`?devmap_\*/gi, count: devmapCount, unit: "devmap_*" },
    // What is left when the devmap_* tools are turned off
    {
      pattern: /\b(\d+)\s+with\s+`WAYLODE_MCP_NO_DEVMAP=1`/gi,
      count: waylodeCount,
      unit: "with `WAYLODE_MCP_NO_DEVMAP=1`",
    },
  ];
  // "<N> MCP tools" alone can be about beta.1, so it is read only where the line is not.
  const anyRelease = {
    pattern: /\b(\d+)\s+(?:canonical\s+)?(?:Waylode\s+)?MCP\s+tools\b/gi,
    count: total,
    unit: "MCP tools",
  };

  /** @type {Array<{ file: string, line: number, found: string, expected: string }>} */
  const issues = [];

  for (const relPath of trackedFiles) {
    const absPath = path.join(rootDir, relPath);
    if (!existsSync(absPath)) continue;
    const lines = maskFencedCodeLines(readFileSync(absPath, "utf8"));

    for (let idx = 0; idx < lines.length; idx++) {
      const line = lines[idx];
      if (!line) continue;
      const rules = isHistoricalOrDoNotSayLine(line) ? current : [...current, anyRelease];
      /** @type {Set<number>} one report per number, though two patterns can match it */
      const reported = new Set();
      for (const { pattern, count, unit } of rules) {
        for (const m of line.matchAll(pattern)) {
          if (Number(m[1]) === count || reported.has(m.index)) continue;
          reported.add(m.index);
          issues.push({ file: relPath, line: idx + 1, found: m[0], expected: `${count} ${unit}` });
        }
      }
    }
  }

  return issues;
}

/**
 * Detect stale "<N> resources (<F> facets" and "<N> `waylode://` resources" counts
 * in tracked documentation files.
 *
 * Matched over the whole text, because the phrase wraps across lines, and in every
 * row: no published build is described with a count of its own, so there is no
 * historical number to preserve.
 *
 * @param {{ rootDir: string, trackedFiles: string[], total: number, facetCount: number }} input
 * @returns {Array<{ file: string, line: number, found: string, expected: string }>}
 */
export function checkStaleResourceCounts({ rootDir, trackedFiles, total, facetCount }) {
  /** @type {Array<{ file: string, line: number, found: string, expected: string }>} */
  const issues = [];
  for (const relPath of trackedFiles) {
    const absPath = path.join(rootDir, relPath);
    if (!existsSync(absPath)) continue;
    const text = maskFencedCodeLines(readFileSync(absPath, "utf8")).join("\n");
    // A count of `waylode://` resources is read with or without its facets.
    const claims = /\b(\d+)\s+(?:`?waylode:\/\/`?\s+resources\b(?:(?:\s+\(|\s*:\s*)(\d+)\s+facets\b)?|resources(?:\s+\(|\s*:\s*)(\d+)\s+facets\b)/g;
    for (const m of text.matchAll(claims)) {
      const facets = m[2] ?? m[3];
      if (Number(m[1]) === total && (facets === undefined || Number(facets) === facetCount)) continue;
      issues.push({
        file: relPath,
        line: text.slice(0, m.index).split("\n").length,
        found: m[0].replace(/\s+/g, " "),
        expected: `${total} resources (${facetCount} facets`,
      });
    }
  }
  return issues;
}

/**
 * Run the full MCP documentation & links contract check.
 */
export function runMcpDocsContract({
  rootDir = DEFAULT_ROOT,
  snapshotPath = path.join(rootDir, DEFAULT_SNAPSHOT_REL),
  resourcesPath = path.join(rootDir, DEFAULT_RESOURCES_REL),
  userDocEntries = DEFAULT_USER_DOC_ENTRIES,
  skillEntries = DEFAULT_SKILL_ENTRIES,
  countTrackedFiles = DEFAULT_COUNT_TRACKED_FILES,
} = {}) {
  const counts = loadCanonicalTools(snapshotPath);

  const userDocPaths = collectFiles(rootDir, userDocEntries, new Set([".md"]));
  const userDocRecords = userDocPaths.map((absPath) => ({
    absPath,
    content: readFileSync(absPath, "utf8"),
  }));

  const skillPaths = collectFiles(rootDir, skillEntries, SKILL_TEXT_EXTS);
  const skillRecords = skillPaths.map((absPath) => ({
    absPath,
    content: readFileSync(absPath, "utf8"),
  }));

  const missingInDocs = checkToolCoverage(counts.tools, userDocRecords);
  const missingInSkills = checkToolCoverage(counts.tools, skillRecords);
  const staleCounts = checkStaleToolCounts({
    rootDir,
    trackedFiles: countTrackedFiles,
    total: counts.total,
    waylodeCount: counts.waylodeCount,
    devmapCount: counts.devmapCount,
  });

  // Absent only in a synthetic fixture: the live-repository test pins that this ran.
  const resources = existsSync(resourcesPath) ? loadResourceCounts(resourcesPath) : null;
  const staleResourceCounts = resources
    ? checkStaleResourceCounts({
        rootDir,
        trackedFiles: countTrackedFiles,
        total: resources.total,
        facetCount: resources.facets.length,
      })
    : [];

  const brokenLinks = [];
  for (const rec of userDocRecords) {
    brokenLinks.push(
      ...checkRelativeLinksInFile({
        rootDir,
        absPath: rec.absPath,
        content: rec.content,
      }),
    );
  }

  const ok =
    missingInDocs.length === 0 &&
    missingInSkills.length === 0 &&
    staleCounts.length === 0 &&
    staleResourceCounts.length === 0 &&
    brokenLinks.length === 0;

  return {
    ok,
    counts,
    missingInDocs,
    missingInSkills,
    staleCounts,
    resources,
    staleResourceCounts,
    brokenLinks,
  };
}

function main() {
  const result = runMcpDocsContract();
  if (!result.resources) {
    console.error(`FAIL: ${DEFAULT_RESOURCES_REL} not found, so the resource counts were not checked.`);
    process.exit(1);
  }

  if (result.ok) {
    console.log(
      `OK: ${result.counts.total} MCP tools (${result.counts.waylodeCount} waylode_* + ${result.counts.devmapCount} devmap_*) and ${result.resources.total} resources documented in docs & skills, 0 stale counts, 0 broken relative links.`,
    );
    return;
  }

  if (result.missingInDocs.length > 0) {
    console.error(
      `FAIL: ${result.missingInDocs.length} canonical MCP tool(s) missing from user docs (README.md, docs/**/*.md, wiki/**/*.md):`,
    );
    for (const tool of result.missingInDocs) {
      console.error(`  - ${tool}`);
    }
  }

  if (result.missingInSkills.length > 0) {
    console.error(
      `FAIL: ${result.missingInSkills.length} canonical MCP tool(s) missing from agent skills/instructions:`,
    );
    for (const tool of result.missingInSkills) {
      console.error(`  - ${tool}`);
    }
  }

  if (result.staleCounts.length > 0) {
    console.error(`FAIL: ${result.staleCounts.length} stale MCP tool count(s) found:`);
    for (const item of result.staleCounts) {
      console.error(
        `  - ${item.file}:${item.line} found "${item.found}" (expected "${item.expected}")`,
      );
    }
  }

  if (result.staleResourceCounts.length > 0) {
    console.error(`FAIL: ${result.staleResourceCounts.length} stale MCP resource count(s) found:`);
    for (const item of result.staleResourceCounts) {
      console.error(
        `  - ${item.file}:${item.line} found "${item.found}" (expected "${item.expected}")`,
      );
    }
  }

  if (result.brokenLinks.length > 0) {
    console.error(`FAIL: ${result.brokenLinks.length} broken relative Markdown link(s) found:`);
    for (const link of result.brokenLinks) {
      console.error(
        `  - ${link.file}:${link.line} -> "${link.target}" (resolved: ${link.resolved})`,
      );
    }
  }

  process.exit(1);
}

const isDirectRun =
  process.argv[1] && path.resolve(process.argv[1]) === path.resolve(__filename);
if (isDirectRun) {
  main();
}
