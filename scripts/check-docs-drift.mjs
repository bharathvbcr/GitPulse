#!/usr/bin/env node
/**
 * Deterministic documentation drift & browser harness manifest gate.
 *
 * Canonical sources of truth:
 *   - `src-tauri/src/mcp/tool_input_schemas.snapshot.json` -> MCP tools table in `wiki/MCP and Agents.md`
 *   - `src-tauri/src/mcp/prompts.rs` -> valid MCP prompt names for skill validation
 *   - `src-tauri/src/terminal/host/proto.rs` -> `waylode-ptyd` `PROTOCOL` version across maintained docs
 *   - `docs/gaps.json` -> generated `docs/gaps.md` (with verified `file:line` citations & Labs separation)
 *   - `harness/manifest.json` -> every `harness/*.html` page, plus `scripts/webkit-regressions.swift`
 *     and `src-tauri/examples/webview_regressions.rs` allowlists
 *
 * Usage:
 *   node scripts/check-docs-drift.mjs --check   (default) verify all contracts, exit non-zero on drift
 *   node scripts/check-docs-drift.mjs --write   regenerate deterministic blocks/files and verify remaining checks
 */

import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DEFAULT_REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const MCP_TOOLS_START = "<!-- generated:mcp-tools:start -->";
export const MCP_TOOLS_END = "<!-- generated:mcp-tools:end -->";
export const VALID_HARNESS_KINDS = new Set(["ci-regression", "benchmark", "manual-probe"]);
export const VALID_GAP_STATUSES = new Set(["open", "in_progress", "mitigated", "closed"]);

/**
 * Labs-only or private/untracked draft patterns forbidden in public `docs/gaps.json` and `docs/gaps.md`
 * per `docs/LABS.md`.
 */
const LABS_FORBIDDEN_PATTERNS = [
  { label: "GitPulse-labs reference", re: /\bGitPulse-labs\b/i },
  { label: "gitpulse-relay reference", re: /\bgitpulse-relay\b/i },
  { label: "private relay URL/endpoint", re: /\b(?:relay\.waylode|relay\.gitpulse)\b/i },
  { label: "Labs-only path", re: /(?:^|[\s`"'(])(?:labs\/|apps\/labs\/|crates\/waylode-labs\/)/i },
  { label: "untracked draft path", re: /(?:^|[\s`"'(])(?:\.tmp\/|\/tmp\/|docs\/drafts\/|docs\/archive\/|docs\/QUALIFICATION\.md|docs\/AGENTIC_WORKSPACES_PLAN\.md)/ },
];

/**
 * Normalize path separators to POSIX slashes for deterministic output across platforms.
 * @param {string} p
 */
function toPosix(p) {
  return p.split(path.sep).join("/");
}

/**
 * Recursively collect files matching a predicate.
 * @param {string} dir
 * @param {(relPath: string) => boolean} predicate
 * @param {string} [root]
 * @returns {string[]}
 */
function walkFiles(dir, predicate, root = dir) {
  if (!existsSync(dir)) return [];
  /** @type {string[]} */
  const out = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...walkFiles(full, predicate, root));
    } else if (entry.isFile()) {
      const rel = toPosix(path.relative(root, full));
      if (predicate(rel)) out.push(full);
    }
  }
  return out.sort();
}

/**
 * Load canonical MCP tool schemas from `src-tauri/src/mcp/tool_input_schemas.snapshot.json`.
 * @param {string} repoRoot
 */
export function loadMcpSnapshot(repoRoot = DEFAULT_REPO_ROOT) {
  const snapshotPath = path.join(repoRoot, "src-tauri", "src", "mcp", "tool_input_schemas.snapshot.json");
  if (!existsSync(snapshotPath)) {
    throw new Error(`Missing MCP schema snapshot: ${snapshotPath}`);
  }
  const raw = JSON.parse(readFileSync(snapshotPath, "utf8"));
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("MCP schema snapshot must be a JSON object keyed by tool name");
  }
  return /** @type {Record<string, { properties?: Record<string, { description?: string, type?: string }>, required?: string[] }>} */ (raw);
}

/**
 * Parse canonical MCP prompt names from `src-tauri/src/mcp/prompts.rs`.
 * @param {string} repoRoot
 * @returns {Set<string>}
 */
export function loadMcpPrompts(repoRoot = DEFAULT_REPO_ROOT) {
  const promptsPath = path.join(repoRoot, "src-tauri", "src", "mcp", "prompts.rs");
  const prompts = new Set();
  if (!existsSync(promptsPath)) return prompts;
  const text = readFileSync(promptsPath, "utf8");
  for (const match of text.matchAll(/\bname:\s*"((?:waylode|devmap)_[a-z0-9_]+)"/g)) {
    prompts.add(match[1]);
  }
  return prompts;
}

/**
 * Parse `pub const PROTOCOL: u32 = <N>;` from `src-tauri/src/terminal/host/proto.rs`.
 * @param {string} repoRoot
 * @returns {number}
 */
export function parseTerminalHostProtocol(repoRoot = DEFAULT_REPO_ROOT) {
  const protoPath = path.join(repoRoot, "src-tauri", "src", "terminal", "host", "proto.rs");
  if (!existsSync(protoPath)) {
    throw new Error(`Missing terminal host proto.rs: ${protoPath}`);
  }
  const text = readFileSync(protoPath, "utf8");
  const match = text.match(/pub\s+const\s+PROTOCOL\s*:\s*u32\s*=\s*(\d+)\s*;/);
  if (!match) {
    throw new Error("Could not parse `pub const PROTOCOL: u32 = <N>;` from proto.rs");
  }
  return Number.parseInt(match[1], 10);
}

/**
 * Format a concise parameter summary cell from a tool's JSON schema.
 * @param {string[]} names
 */
function formatParamList(names) {
  if (!names.length) return "—";
  return names.map((n) => `\`${n}\``).join(", ");
}

/**
 * Generate the deterministic Markdown block for `wiki/MCP and Agents.md`
 * directly from `tool_input_schemas.snapshot.json`.
 * @param {Record<string, { properties?: Record<string, { description?: string, type?: string }>, required?: string[] }>} snapshot
 * @returns {string}
 */
export function renderMcpToolsBlock(snapshot) {
  const toolNames = Object.keys(snapshot).sort();
  const waylodeCount = toolNames.filter((t) => t.startsWith("waylode_")).length;
  const devmapCount = toolNames.filter((t) => t.startsWith("devmap_")).length;

  const lines = [
    MCP_TOOLS_START,
    `<!-- Generated from src-tauri/src/mcp/tool_input_schemas.snapshot.json (${toolNames.length} tools: ${waylodeCount} waylode_* + ${devmapCount} devmap_*). Run \`bun run check:docs-drift -- --write\` to update. -->`,
    "",
    "| Tool | Required parameters | Optional parameters |",
    "| --- | --- | --- |",
  ];

  for (const name of toolNames) {
    const schema = snapshot[name] ?? {};
    const props = Object.keys(schema.properties ?? {}).sort();
    const reqSet = new Set(Array.isArray(schema.required) ? schema.required : []);
    const required = props.filter((p) => reqSet.has(p));
    const optional = props.filter((p) => !reqSet.has(p));
    lines.push(`| \`${name}\` | ${formatParamList(required)} | ${formatParamList(optional)} |`);
  }

  lines.push(MCP_TOOLS_END);
  return lines.join("\n");
}

/**
 * Check (and optionally rewrite) the generated MCP tools block in `wiki/MCP and Agents.md`.
 * @param {string} repoRoot
 * @param {Record<string, any>} snapshot
 * @param {{ write?: boolean }} [opts]
 * @returns {string[]} errors
 */
export function checkMcpToolsDoc(repoRoot, snapshot, opts = {}) {
  const errors = [];
  const docPath = path.join(repoRoot, "wiki", "MCP and Agents.md");
  if (!existsSync(docPath)) {
    return [`Missing MCP documentation file: wiki/MCP and Agents.md`];
  }
  const content = readFileSync(docPath, "utf8");
  const expectedBlock = renderMcpToolsBlock(snapshot);
  const startIdx = content.indexOf(MCP_TOOLS_START);
  const endIdx = content.indexOf(MCP_TOOLS_END);

  if (startIdx === -1 || endIdx === -1 || endIdx < startIdx) {
    const allTools = Object.keys(snapshot).sort();
    const missing = allTools.filter((tool) => !content.includes(`\`${tool}\``));
    if (opts.write) {
      // Replace the legacy table under `## Tools` up to `Prompts:` if present.
      const tableStart = content.indexOf("| Tool | When |");
      const promptsIdx = content.indexOf("\nPrompts:", tableStart);
      if (tableStart !== -1 && promptsIdx !== -1) {
        const updated = `${content.slice(0, tableStart)}${expectedBlock}\n${content.slice(promptsIdx)}`;
        writeFileSync(docPath, updated, "utf8");
        return [];
      }
      errors.push("wiki/MCP and Agents.md is missing generated markers and could not locate legacy `| Tool | When |` table for --write");
      return errors;
    }
    errors.push(
      `wiki/MCP and Agents.md is missing ${MCP_TOOLS_START} ... ${MCP_TOOLS_END} generated block (${missing.length} snapshot tools not explicitly listed: ${missing.slice(0, 10).join(", ")}${missing.length > 10 ? ", ..." : ""})`,
    );
    return errors;
  }

  const currentBlock = content.slice(startIdx, endIdx + MCP_TOOLS_END.length);
  if (currentBlock !== expectedBlock) {
    if (opts.write) {
      const updated = `${content.slice(0, startIdx)}${expectedBlock}${content.slice(endIdx + MCP_TOOLS_END.length)}`;
      writeFileSync(docPath, updated, "utf8");
      return [];
    }
    const allTools = Object.keys(snapshot).sort();
    const missing = allTools.filter((tool) => !currentBlock.includes(`\`${tool}\``));
    const detail = missing.length ? ` (missing tools: ${missing.join(", ")})` : " (generated table out of date)";
    errors.push(`wiki/MCP and Agents.md generated MCP tool block is stale${detail}; run \`bun run check:docs-drift -- --write\``);
  }
  return errors;
}

/**
 * Validate every backticked `devmap_*` and `waylode_*` identifier across
 * `.agents/skills/` and `plugins/waylode/skills/` against the snapshot and MCP prompts.
 * @param {string} repoRoot
 * @param {Record<string, any>} snapshot
 * @param {Set<string>} prompts
 * @returns {string[]} errors
 */
export function checkSkillToolReferences(repoRoot, snapshot, prompts) {
  const errors = [];
  const validIds = new Set([...Object.keys(snapshot), ...prompts]);
  const skillDirs = [
    path.join(repoRoot, ".agents", "skills"),
    path.join(repoRoot, "plugins", "waylode", "skills"),
  ];
  const files = skillDirs.flatMap((dir) => walkFiles(dir, (rel) => rel.endsWith(".md")));

  for (const file of files) {
    const rel = toPosix(path.relative(repoRoot, file));
    const lines = readFileSync(file, "utf8").split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      for (const match of line.matchAll(/`((?:devmap|waylode)_[a-z0-9_]+)`/g)) {
        const id = match[1];
        if (!validIds.has(id)) {
          errors.push(`${rel}:${i + 1}: unknown MCP tool/prompt identifier \`${id}\` (not in tool_input_schemas.snapshot.json or prompts.rs)`);
        }
      }
    }
  }
  return errors;
}

/**
 * Verify all maintained docs agree with `PROTOCOL` in `src-tauri/src/terminal/host/proto.rs`.
 * @param {string} repoRoot
 * @param {number} expectedProtocol
 * @returns {string[]} errors
 */
export function checkTerminalProtocolDocs(repoRoot, expectedProtocol) {
  const errors = [];
  const candidates = [
    path.join(repoRoot, "README.md"),
    ...walkFiles(path.join(repoRoot, "docs"), (rel) => {
      if (!rel.endsWith(".md")) return false;
      if (rel.startsWith("archive/") || rel.startsWith("launch/")) return false;
      if (/^RELEASE_NOTES_/.test(rel)) return false;
      return true;
    }),
    ...walkFiles(path.join(repoRoot, "wiki"), (rel) => rel.endsWith(".md")),
  ].filter((p) => existsSync(p));

  const patterns = [
    /\bPROTOCOL\s*=\s*(\d+)\b/g,
    /`?waylode-ptyd`?[^.\n;]{0,80}?\bprotocol\s+\*{0,2}`?(\d+)`?\*{0,2}/gi,
  ];

  for (const file of candidates) {
    const rel = toPosix(path.relative(repoRoot, file));
    const lines = readFileSync(file, "utf8").split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      for (const re of patterns) {
        re.lastIndex = 0;
        let match;
        while ((match = re.exec(line)) !== null) {
          const found = Number.parseInt(match[1], 10);
          if (found !== expectedProtocol) {
            errors.push(`${rel}:${i + 1}: references waylode-ptyd protocol ${found}, expected ${expectedProtocol} (from src-tauri/src/terminal/host/proto.rs)`);
          }
        }
      }
    }
  }
  return errors;
}

/**
 * Reject `%20` in markdown links targeting `wiki/`.
 * @param {string} repoRoot
 * @returns {string[]} errors
 */
export function checkWikiPercentLinks(repoRoot) {
  const errors = [];
  const candidates = [
    path.join(repoRoot, "README.md"),
    ...walkFiles(path.join(repoRoot, "docs"), (rel) => rel.endsWith(".md")),
    ...walkFiles(path.join(repoRoot, "wiki"), (rel) => rel.endsWith(".md")),
    ...walkFiles(path.join(repoRoot, ".agents"), (rel) => rel.endsWith(".md")),
    ...walkFiles(path.join(repoRoot, "plugins"), (rel) => rel.endsWith(".md")),
  ].filter((p) => existsSync(p));

  for (const file of candidates) {
    const rel = toPosix(path.relative(repoRoot, file));
    const lines = readFileSync(file, "utf8").split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      for (const match of line.matchAll(/\]\(([^)\s]*wiki\/[^)\s]*%20[^)\s]*)\)/g)) {
        errors.push(`${rel}:${i + 1}: wiki link uses %20 encoding (${match[1]}); use angle-bracket link syntax instead`);
      }
    }
  }
  return errors;
}

/**
 * Render `docs/gaps.md` deterministically from `docs/gaps.json`.
 * @param {{ schema_version: number, gaps: Array<{ id: string, status: string, owning_loop: string, summary: string, evidence: string[] }> }} data
 * @returns {string}
 */
export function renderGapsMarkdown(data) {
  const gaps = [...data.gaps].sort((a, b) => a.id.localeCompare(b.id));
  const openCount = gaps.filter((g) => g.status === "open" || g.status === "in_progress").length;

  const lines = [
    "<!-- generated:gaps:start -->",
    "<!-- Generated from docs/gaps.json. Do not edit by hand; run `bun run check:docs-drift -- --write`. -->",
    "",
    "# Known Gaps & Verification Ledger",
    "",
    "Canonical structured inventory of public Waylode Primary gaps, generated deterministically from [`docs/gaps.json`](gaps.json).",
    `Tracked entries: **${gaps.length}** (${openCount} open/in-progress).`,
    "",
    "| ID | Status | Owning loop | Summary | Evidence |",
    "| --- | --- | --- | --- | --- |",
  ];

  for (const gap of gaps) {
    const evidenceCell = gap.evidence.map((e) => `\`${e}\``).join(", ");
    const safeSummary = gap.summary.replace(/\|/g, "\\|").replace(/\r?\n/g, " ");
    lines.push(`| \`${gap.id}\` | \`${gap.status}\` | \`${gap.owning_loop}\` | ${safeSummary} | ${evidenceCell} |`);
  }

  lines.push("", "<!-- generated:gaps:end -->", "");
  return lines.join("\n");
}

/**
 * Validate `docs/gaps.json`, verify all `file:line` citations, enforce Labs separation,
 * and verify or regenerate `docs/gaps.md`.
 * @param {string} repoRoot
 * @param {{ write?: boolean }} [opts]
 * @returns {string[]} errors
 */
export function checkGapsInventory(repoRoot, opts = {}) {
  const errors = [];
  const jsonPath = path.join(repoRoot, "docs", "gaps.json");
  const mdPath = path.join(repoRoot, "docs", "gaps.md");

  if (!existsSync(jsonPath)) {
    errors.push("Missing canonical gap inventory: docs/gaps.json");
  }
  if (!existsSync(mdPath) && !opts.write) {
    errors.push("Missing generated gap inventory: docs/gaps.md");
  }
  if (!existsSync(jsonPath)) {
    return errors;
  }

  const rawText = readFileSync(jsonPath, "utf8");
  for (const { label, re } of LABS_FORBIDDEN_PATTERNS) {
    if (re.test(rawText)) {
      errors.push(`docs/gaps.json violates Labs/public boundary (${label})`);
    }
  }

  /** @type {any} */
  let parsed;
  try {
    parsed = JSON.parse(rawText);
  } catch (err) {
    return [...errors, `docs/gaps.json is not valid JSON: ${err instanceof Error ? err.message : String(err)}`];
  }

  if (!parsed || typeof parsed !== "object" || !Array.isArray(parsed.gaps)) {
    return [...errors, "docs/gaps.json must be an object with a `gaps` array"];
  }

  const seenIds = new Set();
  const lineCountCache = new Map();

  for (let i = 0; i < parsed.gaps.length; i++) {
    const gap = parsed.gaps[i];
    const prefix = `docs/gaps.json gaps[${i}]`;
    if (!gap || typeof gap !== "object") {
      errors.push(`${prefix}: entry must be an object`);
      continue;
    }
    for (const field of ["id", "status", "owning_loop", "summary"]) {
      if (typeof gap[field] !== "string" || !gap[field].trim()) {
        errors.push(`${prefix}: missing or empty string field \`${field}\``);
      }
    }
    if (typeof gap.id === "string") {
      if (seenIds.has(gap.id)) errors.push(`${prefix}: duplicate gap id \`${gap.id}\``);
      seenIds.add(gap.id);
    }
    if (typeof gap.status === "string" && !VALID_GAP_STATUSES.has(gap.status)) {
      errors.push(`${prefix}: invalid status \`${gap.status}\` (expected one of ${[...VALID_GAP_STATUSES].join(", ")})`);
    }
    if (!Array.isArray(gap.evidence) || gap.evidence.length === 0) {
      errors.push(`${prefix}: \`evidence\` must be a non-empty array of \`file:line\` strings`);
      continue;
    }

    for (const citation of gap.evidence) {
      if (typeof citation !== "string") {
        errors.push(`${prefix}: evidence entry must be a string`);
        continue;
      }
      const m = citation.match(/^([^:]+):(\d+)(?:-(\d+))?$/);
      if (!m || !m[1].trim()) {
        errors.push(`${prefix}: invalid evidence citation \`${citation}\` (expected \`relative/path:line\` or \`relative/path:start-end\`)`);
        continue;
      }
      const [, relFile, startStr, endStr] = m;
      const startLine = Number.parseInt(startStr, 10);
      const endLine = endStr ? Number.parseInt(endStr, 10) : startLine;
      if (path.isAbsolute(relFile) || relFile.startsWith("..")) {
        errors.push(`${prefix}: evidence path must be repo-relative: \`${citation}\``);
        continue;
      }
      const absFile = path.join(repoRoot, relFile);
      if (!existsSync(absFile)) {
        errors.push(`${prefix}: evidence file does not exist: \`${citation}\``);
        continue;
      }
      let totalLines = lineCountCache.get(absFile);
      if (totalLines === undefined) {
        totalLines = readFileSync(absFile, "utf8").split(/\r?\n/).length;
        lineCountCache.set(absFile, totalLines);
      }
      if (startLine < 1 || endLine < startLine || endLine > totalLines) {
        errors.push(`${prefix}: evidence line out of bounds for \`${citation}\` (file has ${totalLines} lines)`);
      }
    }
  }

  if (errors.length === 0) {
    const expectedMd = renderGapsMarkdown(parsed);
    for (const { label, re } of LABS_FORBIDDEN_PATTERNS) {
      if (re.test(expectedMd)) {
        errors.push(`docs/gaps.md violates Labs/public boundary (${label})`);
      }
    }
    if (opts.write) {
      writeFileSync(mdPath, expectedMd, "utf8");
    } else if (!existsSync(mdPath) || readFileSync(mdPath, "utf8") !== expectedMd) {
      errors.push("docs/gaps.md is out of date with docs/gaps.json; run `bun run check:docs-drift -- --write`");
    }
  }

  return errors;
}

/**
 * Render the Swift harness path allowlist line for `scripts/webkit-regressions.swift`.
 * @param {string[]} ciHarnesses
 */
export function renderSwiftHarnessAllowlist(ciHarnesses) {
  const entries = ciHarnesses.map((name) => `"/harness/${name}.html"`).join(", ");
  return `      [${entries}].contains(url.path) else {`;
}

/**
 * Render the Rust `ALLOWED_HARNESS_PATHS` block for `src-tauri/examples/webview_regressions.rs`.
 * @param {string[]} ciHarnesses
 */
export function renderRustHarnessAllowlist(ciHarnesses) {
  const rows = ciHarnesses.map((name) => `    "/harness/${name}.html",`).join("\n");
  return `const ALLOWED_HARNESS_PATHS: &[&str] = &[\n${rows}\n];`;
}

/**
 * Validate `harness/manifest.json` against every `harness/*.html` file,
 * and verify/regenerate `scripts/webkit-regressions.swift` and `src-tauri/examples/webview_regressions.rs`.
 * @param {string} repoRoot
 * @param {{ write?: boolean }} [opts]
 * @returns {string[]} errors
 */
export function checkHarnessManifest(repoRoot, opts = {}) {
  const errors = [];
  const harnessDir = path.join(repoRoot, "harness");
  const manifestPath = path.join(harnessDir, "manifest.json");
  const htmlFiles = existsSync(harnessDir)
    ? readdirSync(harnessDir)
        .filter((f) => f.endsWith(".html"))
        .map((f) => f.replace(/\.html$/, ""))
        .sort()
    : [];

  if (!existsSync(manifestPath)) {
    const brPath = path.join(repoRoot, "scripts", "browser-regressions.mjs");
    let unregistered = htmlFiles;
    if (existsSync(brPath)) {
      const br = readFileSync(brPath, "utf8");
      const m = br.match(/BROWSER_HARNESSES\s*=\s*Object\.freeze\(\[([^\]]+)\]\)/);
      if (m) {
        const reg = new Set([...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]));
        unregistered = htmlFiles.filter((h) => !reg.has(h));
      }
    }
    errors.push(
      `Missing canonical harness manifest: harness/manifest.json (${unregistered.length} unclassified harness/*.html files: ${unregistered.join(", ")})`,
    );
    return errors;
  }

  /** @type {any} */
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  } catch (err) {
    return [`harness/manifest.json is not valid JSON: ${err instanceof Error ? err.message : String(err)}`];
  }

  if (!manifest || typeof manifest !== "object" || !manifest.harnesses || typeof manifest.harnesses !== "object" || Array.isArray(manifest.harnesses)) {
    return ["harness/manifest.json must be an object with a `harnesses` map"];
  }

  const manifestEntries = Object.keys(manifest.harnesses);
  const manifestSet = new Set(manifestEntries);
  const htmlSet = new Set(htmlFiles);

  const unclassified = htmlFiles.filter((name) => !manifestSet.has(name));
  if (unclassified.length > 0) {
    errors.push(`Unclassified harness/*.html files missing from harness/manifest.json: ${unclassified.join(", ")}`);
  }

  const orphans = manifestEntries.filter((name) => !htmlSet.has(name));
  if (orphans.length > 0) {
    errors.push(`Orphan entries in harness/manifest.json without matching harness/*.html: ${orphans.join(", ")}`);
  }

  /** @type {string[]} */
  const ciHarnesses = [];
  for (const name of manifestEntries) {
    const entry = manifest.harnesses[name];
    if (!entry || typeof entry !== "object") {
      errors.push(`harness/manifest.json: entry \`${name}\` must be an object`);
      continue;
    }
    if (!VALID_HARNESS_KINDS.has(entry.kind)) {
      errors.push(`harness/manifest.json: entry \`${name}\` has invalid kind \`${entry.kind}\` (expected ${[...VALID_HARNESS_KINDS].join(", ")})`);
    }
    if (typeof entry.deadline_seconds !== "number" || !Number.isInteger(entry.deadline_seconds) || entry.deadline_seconds < 1 || entry.deadline_seconds > 600) {
      errors.push(`harness/manifest.json: entry \`${name}\` must have integer deadline_seconds in [1, 600]`);
    }
    if (!Array.isArray(entry.components) || entry.components.length === 0 || entry.components.some((/** @type {unknown} */ c) => typeof c !== "string" || !c.trim())) {
      errors.push(`harness/manifest.json: entry \`${name}\` must have a non-empty string array \`components\``);
    } else {
      for (const comp of entry.components) {
        if (!existsSync(path.join(repoRoot, comp))) {
          errors.push(`harness/manifest.json: entry \`${name}\` references missing component \`${comp}\``);
        }
      }
    }
    if (entry.kind === "ci-regression") {
      ciHarnesses.push(name);
    }
  }

  // Sync / verify scripts/webkit-regressions.swift
  const swiftPath = path.join(repoRoot, "scripts", "webkit-regressions.swift");
  if (existsSync(swiftPath)) {
    const swiftText = readFileSync(swiftPath, "utf8");
    const swiftLineRe = /^[ \t]*\[(?:"\/harness\/[^"]+\.html"(?:,\s*)?)+\]\.contains\(url\.path\) else \{$/m;
    const swiftMatch = swiftText.match(swiftLineRe);
    if (!swiftMatch) {
      errors.push("scripts/webkit-regressions.swift: could not locate harness path allowlist line");
    } else {
      const expectedSwiftLine = renderSwiftHarnessAllowlist(ciHarnesses);
      if (swiftMatch[0] !== expectedSwiftLine) {
        if (opts.write) {
          writeFileSync(swiftPath, swiftText.replace(swiftLineRe, expectedSwiftLine), "utf8");
        } else {
          errors.push("scripts/webkit-regressions.swift harness allowlist differs from harness/manifest.json `ci-regression` entries; run `bun run check:docs-drift -- --write`");
        }
      }
    }
  }

  // Sync / verify src-tauri/examples/webview_regressions.rs
  const rustPath = path.join(repoRoot, "src-tauri", "examples", "webview_regressions.rs");
  if (existsSync(rustPath)) {
    const rustText = readFileSync(rustPath, "utf8");
    const rustBlockRe = /const ALLOWED_HARNESS_PATHS: &\[&str\] = &\[[\s\S]*?\];/;
    const rustMatch = rustText.match(rustBlockRe);
    if (!rustMatch) {
      errors.push("src-tauri/examples/webview_regressions.rs: could not locate ALLOWED_HARNESS_PATHS block");
    } else {
      const expectedRustBlock = renderRustHarnessAllowlist(ciHarnesses);
      if (rustMatch[0] !== expectedRustBlock) {
        if (opts.write) {
          writeFileSync(rustPath, rustText.replace(rustBlockRe, expectedRustBlock), "utf8");
        } else {
          errors.push("src-tauri/examples/webview_regressions.rs ALLOWED_HARNESS_PATHS differs from harness/manifest.json `ci-regression` entries; run `bun run check:docs-drift -- --write`");
        }
      }
    }
  }

  return errors;
}

/**
 * Run all docs-drift and harness-manifest checks (or --write regeneration).
 * @param {{ repoRoot?: string, write?: boolean }} [opts]
 */
export function runDocsDrift(opts = {}) {
  const repoRoot = opts.repoRoot ?? DEFAULT_REPO_ROOT;
  const write = Boolean(opts.write);
  const snapshot = loadMcpSnapshot(repoRoot);
  const prompts = loadMcpPrompts(repoRoot);
  const protocol = parseTerminalHostProtocol(repoRoot);

  const errors = [
    ...checkMcpToolsDoc(repoRoot, snapshot, { write }),
    ...checkSkillToolReferences(repoRoot, snapshot, prompts),
    ...checkTerminalProtocolDocs(repoRoot, protocol),
    ...checkWikiPercentLinks(repoRoot),
    ...checkGapsInventory(repoRoot, { write }),
    ...checkHarnessManifest(repoRoot, { write }),
  ];

  return {
    ok: errors.length === 0,
    errors,
    stats: {
      mcpTools: Object.keys(snapshot).length,
      mcpPrompts: prompts.size,
      terminalProtocol: protocol,
    },
  };
}

function main() {
  const args = process.argv.slice(2);
  if (args.includes("--help") || args.includes("-h")) {
    console.log("Usage: node scripts/check-docs-drift.mjs [--check | --write]");
    process.exit(0);
  }
  const write = args.includes("--write");
  const check = !write;

  const result = runDocsDrift({ write });
  if (!result.ok) {
    console.error(`docs-drift gate failed with ${result.errors.length} issue(s):`);
    for (const err of result.errors) {
      console.error(`  - ${err}`);
    }
    process.exit(1);
  }

  const mode = write ? "wrote & verified" : check ? "verified" : "ok";
  console.log(
    `docs-drift ${mode}: ${result.stats.mcpTools} MCP tools, ${result.stats.mcpPrompts} prompts, waylode-ptyd protocol ${result.stats.terminalProtocol}`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
