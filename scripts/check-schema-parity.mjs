#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Does every installed reader agree with the schemas DevCouncil writes?
 *
 * DevCouncil owns five formats: the devmap store (`CURRENT_SCHEMA_VERSION`),
 * dc-store (`SCHEMA_VERSION`), the workbench (`WORKBENCH_SCHEMA`), the
 * extraction payload (devmap-extract's `EXTRACTION_SCHEMA_VERSION`, a string
 * constant; a stored graph written at another version is reported obsolete) and
 * the stacked-worktree lease (devmap-query's `STACK_FORMAT_VERSION`, which no
 * schema number tracks: a devmap that reads another lease format rejects every
 * stacked lane GitPulse provisions while the schemas all agree). Every
 * other app reads at least one of them, and each reads it through something
 * that can fall behind on its own:
 *
 * - GitPulse vendors copies of the crates, and its binaries embed them: the
 *   `gitpulse-mcp` on PATH, and the app, whose bundle ships a `gitpulse-mcp`
 *   from the same build.
 * - `devmap` and `dcstore` on PATH are what Manvi, Jarvis and GitPulse shell
 *   out to. Manvi's own binary links no store crate (its Rust engine is
 *   dc-glob), so its schema is whatever these two report.
 * - Manvi pins a DevCouncil commit in `scripts/module-pins.txt`, and Jarvis
 *   pins one in `upstream.lock.json`. A pin is a commit, not a schema, so
 *   those rows compare the constants *at the pinned commit* with the owner's.
 *   A pin behind HEAD with the same constants still reads what DevCouncil
 *   writes.
 *
 * - Manvi owns the serve contract (`contracts/serve.ops.schema.json`), and
 *   GitPulse keeps a copy it builds its side of the seam against. That row
 *   compares the two files byte for byte.
 *
 * - Manvi keeps a mirror of DevCouncil's `devmap.mcp.schema.json`. That row
 *   compares it, at Manvi's checked-out commit, with the file at the DevCouncil
 *   commit Manvi pins, both read from Git objects.
 *
 * - GitPulse serves 13 `devmap_*` tools through gitpulse-mcp without vendoring
 *   devmap-serve, so no Rust test can see upstream's `TOOL_NAMES`. That row
 *   asserts GitPulse's names are a subset of devmap-serve's at the vendored
 *   DevCouncil commit.
 *
 * Source parity alone is not enough. On 2026-10-11 the vendored copy said 27
 * while the installed `gitpulse-mcp` still read 26. This check exists so the
 * installed readers are asked as well as the source.
 *
 * Each row ends in one of four verdicts:
 * - `match`: it reports what the owner writes.
 * - `stale`: it reports something else.
 * - `unverifiable`: it is there but could not say.
 * - `absent`: it is not installed or not checked out here.
 *
 * Only `match` and `absent` pass. The Manvi mirror row is `absent` only under
 * `--source-only` with no Manvi checkout found or named. A row that could not
 * be checked never
 * reads as one that matched, and the summary names absent rows rather than
 * folding them into a pass. `MIN_READER_SCHEMA_VERSION` is the oldest store
 * the writer still opens; it is not a tolerance for an old reader. A reader
 * below `CURRENT_SCHEMA_VERSION` is stale.
 *
 * Exit: 0 every present reader matches · 1 a reader is stale or unverifiable,
 * or the owner could not be read · 2 usage.
 */
import { spawnSync } from "node:child_process";
import { existsSync, readFileSync, realpathSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";
import { readCliSchema } from "./check-vendor-schema.mjs";
import { DEFAULT_TIMEOUT_MS, SERVER_BIN, probeServer, resolveOnPath } from "./check-mcp-install.mjs";
import { failOnGitBound, findSibling } from "./vendor-crates.mjs";
import { readDevmapTools, readSchemaVersions, verifyManifest } from "../packages/shared-contracts/index.mjs";
import {
  LOCKFILE_REL,
  ensureExtractedPackage,
  readContractLock,
  sha256File,
  verifyLocalChecksums,
} from "./contracts-package.mjs";

const LEGACY_SERVER_BIN = "gitpulse-mcp";
const DEFAULT_LEGACY_APP = "/Applications/GitPulse.app";
const DEFAULT_LEGACY_LABS_APP = "/Users/Shared/GitPulse-Labs/GitPulse-Labs.app";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** The schemas DevCouncil owns: where each constant is declared, by key. */
export const SCHEMAS = Object.freeze({
  store: { label: "devmap store", constant: "CURRENT_SCHEMA_VERSION", file: "devmap-store/src/schema.rs" },
  dcStore: { label: "dc-store", constant: "SCHEMA_VERSION", file: "dc-store/src/lib.rs" },
  workbench: { label: "workbench", constant: "WORKBENCH_SCHEMA", file: "dc-store/src/workbench/mod.rs" },
  extract: { label: "devmap-extract", constant: "EXTRACTION_SCHEMA_VERSION", file: "devmap-extract/src/cache.rs" },
  lease: { label: "stack lease", constant: "STACK_FORMAT_VERSION", file: "devmap-query/src/stacked.rs" },
});

/** @typedef {keyof typeof SCHEMAS} SchemaKey */
/** @typedef {Partial<Record<SchemaKey, number>>} Schemas */
/** @typedef {"match" | "stale" | "unverifiable" | "absent"} Verdict */
/**
 * @typedef {{ reader: string, keys: SchemaKey[], schemas?: Schemas, error?: string, absent?: string, note?: string }} Reading
 * @typedef {{ reader: string, verdict: Verdict, detail: string }} Row
 */

const OWNER_PREFIX = "rust";
const VENDORED_PREFIX = path.join("src-tauri", "vendored");
const ALL_KEYS = /** @type {SchemaKey[]} */ (Object.keys(SCHEMAS));

/**
 * Rust source with its comments blanked: line comments (including doc
 * comments) to end of line, and block comments (which nest in Rust) to their
 * close, each replaced by one space with
 * newlines kept. String and char literals are copied through untouched, so a
 * `//` inside a string is not a comment. Only live declarations remain.
 *
 * With `blankStrings`, string contents are blanked as well (quotes and
 * newlines kept), so a declaration quoted inside a string is not one. The one
 * literal kept is a bare `"123"` right after `=`: devmap-extract declares its
 * version as such a string.
 *
 * @param {string} text
 * @param {boolean} [blankStrings]
 * @returns {string}
 */
export function withoutComments(text, blankStrings = false) {
  const blank = (/** @type {string} */ literal, /** @type {string} */ before) => {
    if (!blankStrings || (/^"\d+"$/.test(literal) && /=\s*$/.test(before))) return literal;
    const open = literal.indexOf('"');
    const close = literal.lastIndexOf('"');
    return close <= open ? literal : literal.slice(0, open + 1) + literal.slice(open + 1, close).replace(/[^\n]/g, " ") + literal.slice(close);
  };
  let out = "";
  let i = 0;
  while (i < text.length) {
    const two = text.slice(i, i + 2);
    if (two === "//") {
      while (i < text.length && text[i] !== "\n") i++;
      out += " ";
    } else if (two === "/*") {
      let depth = 0;
      do {
        const pair = text.slice(i, i + 2);
        if (pair === "/*") { depth++; i += 2; }
        else if (pair === "*/") { depth--; i += 2; }
        else { if (text[i] === "\n") out += "\n"; i++; }
      } while (depth > 0 && i < text.length);
      out += " ";
    } else if (text[i] === "r" && /^r(#*)"/.test(text.slice(i, i + 40)) && !/[A-Za-z0-9_]/.test(text[i - 1] ?? "")) {
      const hashes = /^r(#*)"/.exec(text.slice(i, i + 40))?.[1] ?? "";
      const close = text.indexOf(`"${hashes}`, i + 2 + hashes.length);
      const end = close === -1 ? text.length : close + 1 + hashes.length;
      out += blank(text.slice(i, end), out);
      i = end;
    } else if (text[i] === '"') {
      let end = i + 1;
      while (end < text.length && text[end] !== '"') end += text[end] === "\\" ? 2 : 1;
      out += blank(text.slice(i, end + 1), out);
      i = end + 1;
    } else if (text[i] === "'" && /^'(?:\\.[^']*|[^\\'])'/.test(text.slice(i, i + 12))) {
      const literal = /^'(?:\\.[^']*|[^\\'])'/.exec(text.slice(i, i + 12))?.[0] ?? "'";
      out += literal;
      i += literal.length;
    } else {
      out += text[i++];
    }
  }
  return out;
}

/**
 * Rust source (comments and string contents already blanked) without the
 * items gated by `#[cfg(test)]`: a test module's copy of a constant is not the
 * one the build ships. The item runs to its matching `}`, or to `;` when it
 * has no body.
 *
 * @param {string} text
 * @returns {string}
 */
function withoutTestItems(text) {
  const gate = /#\[cfg\(\s*test\s*\)\]/g;
  let out = "";
  let at = 0;
  for (let match = gate.exec(text); match !== null; match = gate.exec(text)) {
    if (match.index < at) continue;
    out += text.slice(at, match.index);
    let i = match.index + match[0].length;
    while (i < text.length && text[i] !== "{" && text[i] !== ";") i++;
    if (text[i] === "{") {
      let depth = 0;
      do {
        const quoted = /^'(?:\\.[^']*|[^\\'])'/.exec(text.slice(i, i + 12));
        if (text[i] === "'" && quoted) i += quoted[0].length;
        else {
          if (text[i] === "{") depth++;
          else if (text[i] === "}") depth--;
          i++;
        }
      } while (depth > 0 && i < text.length);
    } else i++;
    at = i;
    gate.lastIndex = i;
  }
  return out + text.slice(at);
}

/**
 * One `pub const NAME: <int type> = N;` from a Rust source file, or the
 * `pub const NAME: &str = "N";` form devmap-extract declares its version in.
 * A string that is not a whole number is not found, and so is a constant
 * declared twice with different values: either would be a guess.
 *
 * @param {string} text
 * @param {string} constant
 * @returns {number | null}
 */
export function rustConstant(text, constant) {
  text = withoutTestItems(withoutComments(text, true));
  const integer = String.raw`[iu](?:8|16|32|64|size)\s*=\s*(\d+)`;
  const string = String.raw`&(?:'static\s+)?str\s*=\s*"(\d+)"`;
  const found = [...text.matchAll(new RegExp(String.raw`pub const ${constant}:\s*(?:${integer}|${string})\s*;`, "g"))].map((match) => Number(match[1] ?? match[2]));
  if (found.length === 0 || found.some((value) => value !== found[0] || !Number.isSafeInteger(value))) return null;
  return found[0];
}

/**
 * Every schema constant, read through `read(relativeFile)`. A file that is
 * missing or a constant that is not found throws: an unreadable owner must
 * stop the check rather than leave a key undefined.
 *
 * @param {(file: string) => string} read
 * @returns {Required<Schemas>}
 */
export function readSchemas(read) {
  /** @type {Schemas} */
  const out = {};
  for (const key of ALL_KEYS) {
    const { constant, file } = SCHEMAS[key];
    const value = rustConstant(read(file), constant);
    if (value === null) throw new Error(`${constant} not found in ${file}`);
    out[key] = value;
  }
  return /** @type {Required<Schemas>} */ (out);
}

/**
 * @param {string} root a checkout whose crates live under `prefix`
 * @param {string} prefix
 */
function schemasInTree(root, prefix) {
  return readSchemas((file) => readFileSync(path.join(root, prefix, file), "utf8"));
}

/**
 * The owner's constants as they were at `rev`, read from DevCouncil's own
 * object store.
 *
 * A commit the local clone does not have throws: it is reported as such, not
 * guessed at. A constant the commit does not declare is left out of the
 * answer, because older DevCouncil commits predate some of these schemas (the
 * workbench was not versioned before late September 2026). That leaves the
 * key for `judge` to report, and the constants the commit does declare are
 * still compared.
 *
 * @param {string} devcouncil
 * @param {string} rev
 * @param {typeof spawnSync} [run]
 * @returns {Schemas}
 */
export function schemasAt(devcouncil, rev, run = spawnSync) {
  const exists = run("git", ["cat-file", "-e", `${rev}^{commit}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
  if (exists.error || exists.status !== 0) {
    throw new Error(`DevCouncil has no commit ${rev} here; fetch it to check this pin`);
  }
  /** @type {Schemas} */
  const out = {};
  for (const key of ALL_KEYS) {
    const { constant, file } = SCHEMAS[key];
    const shown = run("git", ["show", `${rev}:${OWNER_PREFIX}/${file}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
    if (shown.error) throw new Error(`git show ${rev}:${OWNER_PREFIX}/${file} failed: ${shown.error.message}`);
    // A nonzero exit here means the path does not exist at that commit.
    const value = shown.status === 0 ? rustConstant(String(shown.stdout), constant) : null;
    if (value !== null) out[key] = value;
  }
  return out;
}

export const TOOL_NAMES_READER = "Waylode devmap tools (vs devmap.mcp.schema.json)";
const UPSTREAM_TOOLS_FILE = "backend/contracts/devmap.mcp.schema.json";
const GITPULSE_TOOLS_FILE = path.join("src-tauri", "src", "mcp", "devmap_parity.rs");
export const WAYLODE_SCHEMA_SNAPSHOT = path.join("src-tauri", "src", "mcp", "tool_input_schemas.snapshot.json");
export const VENDORED_DEVMAP_SCHEMA = path.join("contracts", "devmap.mcp.schema.json");
export const CANONICAL_DEVMAP_SCHEMA = path.join("backend", "contracts", "devmap.mcp.schema.json");

/**
 * The quoted strings in the `[...]` that follows `declaration`, or null when
 * the declaration is absent or its list is empty or unterminated. Comments are
 * blanked first, so a commented-out entry is not a tool.
 *
 * @param {string} text
 * @param {RegExp} declaration matches up to and including the opening `[`
 * @param {RegExp} entry captures one name per match
 * @returns {string[] | null}
 */
function rustListNames(text, declaration, entry) {
  const code = withoutComments(text);
  const open = declaration.exec(code);
  if (open === null) return null;
  const start = open.index + open[0].length;
  // The bracket that closes this list, not the first one after it: a table of
  // structs carries nested slices (`narrowing_params: &["summary"]`), and
  // stopping at the first `]` read devmap-serve's `ToolDef` table as one tool.
  // String literals are skipped so a bracket inside one does not count.
  let depth = 1;
  let end = -1;
  for (let i = start; i < code.length && end === -1; i++) {
    const ch = code[i];
    if (ch === '"') {
      for (i++; i < code.length && code[i] !== '"'; i++) if (code[i] === "\\") i++;
    } else if (ch === "[") depth++;
    else if (ch === "]" && --depth === 0) end = i;
  }
  if (end === -1) return null;
  const names = [...code.slice(start, end).matchAll(entry)].map((m) => m[1]);
  return names.length > 0 ? names : null;
}

/**
 * The tool names devmap-serve publishes, parsed directly from
 * `backend/contracts/devmap.mcp.schema.json` (`tools[].name`).
 *
 * @param {string} source
 * @returns {string[] | null}
 */
export function upstreamToolNames(source) {
  /** @type {any} */
  let doc;
  try {
    doc = JSON.parse(source);
  } catch {
    return null;
  }
  if (!doc || !Array.isArray(doc.tools) || doc.tools.length === 0) return null;
  /** @type {string[]} */
  const names = [];
  for (const tool of doc.tools) {
    if (!tool || typeof tool !== "object" || typeof tool.name !== "string" || tool.name.length === 0) {
      return null;
    }
    names.push(tool.name);
  }
  return names;
}

/**
 * The tool names GitPulse serves, from `TOOL_NAMES` in devmap_parity.rs.
 *
 * @param {string} source
 * @returns {string[] | null}
 */
export function gitpulseToolNames(source) {
  return rustListNames(source, /\bconst\s+TOOL_NAMES\b[^=]*=\s*&\[/, /"([^"]+)"/g);
}

/**
 * Is every tool GitPulse serves one devmap-serve publishes? A subset, not
 * equality: GitPulse serves 11 of upstream's tools by design. Order is not
 * compared: a `tools/list` client looks tools up by name and `tools/call`
 * dispatches by name, so order carries no behavior.
 *
 * A side that could not be read is `unverifiable`, never a match: a check that
 * could not run must not read as one that passed.
 *
 * @param {string[] | null} gitpulse
 * @param {{ names: string[] } | { error: string }} upstream
 * @returns {Row}
 */
export function toolNamesRow(gitpulse, upstream) {
  const reader = TOOL_NAMES_READER;
  if (gitpulse === null) return { reader, verdict: "unverifiable", detail: `no tool list in ${GITPULSE_TOOLS_FILE}` };
  if ("error" in upstream) return { reader, verdict: "unverifiable", detail: `upstream tool list unreadable: ${upstream.error}` };
  const published = new Set(upstream.names);
  const missing = gitpulse.filter((name) => !published.has(name));
  if (missing.length > 0) {
    return { reader, verdict: "stale", detail: `${missing.join(", ")} not in devmap.mcp.schema.json; Waylode serves a tool upstream does not` };
  }
  return { reader, verdict: "match", detail: `${gitpulse.length} of upstream's ${upstream.names.length} tools` };
}

/**
 * The tool-list row for a DevCouncil checkout: Waylode's names against
 * `backend/contracts/devmap.mcp.schema.json` at `rev`, read from DevCouncil's object store.
 *
 * @param {string} devcouncil
 * @param {string | null} rev the DevCouncil commit Waylode vendored
 * @param {typeof spawnSync} [run]
 * @returns {Row}
 */
export function toolNamesRowAt(devcouncil, rev, run = spawnSync) {
  /** @type {string | null} */
  let gitpulse = null;
  try {
    gitpulse = readFileSync(path.join(REPO_ROOT, GITPULSE_TOOLS_FILE), "utf8");
  } catch {
    // reported by toolNamesRow as an unreadable GitPulse list
  }
  const ours = gitpulse === null ? null : gitpulseToolNames(gitpulse);
  if (rev === null) return toolNamesRow(ours, { error: "VENDOR.json names no DevCouncil commit for devmap-query" });
  const shown = run("git", ["show", `${rev}:${UPSTREAM_TOOLS_FILE}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
  if (shown.error || shown.status !== 0) {
    return toolNamesRow(ours, { error: `git show ${rev}:${UPSTREAM_TOOLS_FILE} failed: ${(shown.error?.message || String(shown.stderr)).trim()}` });
  }
  const names = upstreamToolNames(String(shown.stdout));
  return toolNamesRow(ours, names === null ? { error: `no tools array in ${UPSTREAM_TOOLS_FILE} at ${rev.slice(0, 8)}` } : { names });
}

/**
 * Compare one property schema in Waylode's snapshot against the canonical
 * property schema from `devmap.mcp.schema.json`.
 *
 * @param {string} toolName
 * @param {string} propPath
 * @param {any} waylodeProp
 * @param {any} canonicalProp
 * @param {{ allowVendoredAffectedTestsTargetsMaxItems?: boolean }} opts
 * @param {string[]} diffs
 */
function comparePropertySchema(toolName, propPath, waylodeProp, canonicalProp, opts, diffs) {
  if (!waylodeProp || typeof waylodeProp !== "object") {
    diffs.push(`${toolName}.${propPath}: missing schema object`);
    return;
  }
  if (!canonicalProp || typeof canonicalProp !== "object") {
    diffs.push(`${toolName}.${propPath}: canonical schema object missing`);
    return;
  }
  if (canonicalProp.type !== undefined && waylodeProp.type !== canonicalProp.type) {
    diffs.push(`${toolName}.${propPath}: type ${JSON.stringify(waylodeProp.type)} != canonical ${JSON.stringify(canonicalProp.type)}`);
  }
  if (canonicalProp.enum !== undefined) {
    if (JSON.stringify(waylodeProp.enum) !== JSON.stringify(canonicalProp.enum)) {
      diffs.push(`${toolName}.${propPath}: enum ${JSON.stringify(waylodeProp.enum)} != canonical ${JSON.stringify(canonicalProp.enum)}`);
    }
  } else if (waylodeProp.enum !== undefined) {
    diffs.push(`${toolName}.${propPath}: unexpected enum ${JSON.stringify(waylodeProp.enum)}`);
  }
  if (canonicalProp.minimum !== undefined) {
    if (waylodeProp.minimum !== canonicalProp.minimum) {
      diffs.push(`${toolName}.${propPath}: minimum ${JSON.stringify(waylodeProp.minimum)} != canonical ${JSON.stringify(canonicalProp.minimum)}`);
    }
  } else if (canonicalProp.exclusiveMinimum !== undefined) {
    if (waylodeProp.exclusiveMinimum !== canonicalProp.exclusiveMinimum && waylodeProp.minimum !== canonicalProp.exclusiveMinimum) {
      diffs.push(`${toolName}.${propPath}: minimum ${JSON.stringify(waylodeProp.minimum)} != canonical exclusiveMinimum ${JSON.stringify(canonicalProp.exclusiveMinimum)}`);
    }
  }
  if (canonicalProp.maximum !== undefined && waylodeProp.maximum !== canonicalProp.maximum) {
    diffs.push(`${toolName}.${propPath}: maximum ${JSON.stringify(waylodeProp.maximum)} != canonical ${JSON.stringify(canonicalProp.maximum)}`);
  }
  if (canonicalProp.minLength !== undefined && waylodeProp.minLength !== canonicalProp.minLength) {
    diffs.push(`${toolName}.${propPath}: minLength ${JSON.stringify(waylodeProp.minLength)} != canonical ${JSON.stringify(canonicalProp.minLength)}`);
  }
  if (canonicalProp.maxLength !== undefined && waylodeProp.maxLength !== canonicalProp.maxLength) {
    diffs.push(`${toolName}.${propPath}: maxLength ${JSON.stringify(waylodeProp.maxLength)} != canonical ${JSON.stringify(canonicalProp.maxLength)}`);
  }
  if (canonicalProp.minItems !== undefined && waylodeProp.minItems !== canonicalProp.minItems) {
    diffs.push(`${toolName}.${propPath}: minItems ${JSON.stringify(waylodeProp.minItems)} != canonical ${JSON.stringify(canonicalProp.minItems)}`);
  }
  if (canonicalProp.maxItems !== undefined) {
    const expectedMaxItems =
      opts.allowVendoredAffectedTestsTargetsMaxItems &&
      toolName === "devmap_affected_tests" &&
      propPath === "targets" &&
      canonicalProp.maxItems === 16
        ? 512
        : canonicalProp.maxItems;
    if (waylodeProp.maxItems !== expectedMaxItems) {
      diffs.push(`${toolName}.${propPath}: maxItems ${JSON.stringify(waylodeProp.maxItems)} != expected ${JSON.stringify(expectedMaxItems)}`);
    }
  }
  if (canonicalProp.items !== undefined) {
    comparePropertySchema(toolName, `${propPath}[]`, waylodeProp.items, canonicalProp.items, opts, diffs);
  }
  if (canonicalProp.properties !== undefined && typeof canonicalProp.properties === "object") {
    const wProps = waylodeProp.properties && typeof waylodeProp.properties === "object" ? waylodeProp.properties : {};
    const cProps = canonicalProp.properties;
    const wKeys = Object.keys(wProps).sort();
    const cKeys = Object.keys(cProps).sort();
    for (const k of cKeys) {
      if (!(k in wProps)) diffs.push(`${toolName}.${propPath}: missing nested property ${k}`);
    }
    for (const k of wKeys) {
      if (!(k in cProps)) diffs.push(`${toolName}.${propPath}: unexpected nested property ${k}`);
    }
    for (const k of cKeys) {
      if (k in wProps) {
        comparePropertySchema(toolName, `${propPath}.${k}`, wProps[k], cProps[k], opts, diffs);
      }
    }
    const wReq = Array.isArray(waylodeProp.required) ? [...waylodeProp.required].sort() : [];
    const cReq = Array.isArray(canonicalProp.required) ? [...canonicalProp.required].sort() : [];
    if (JSON.stringify(wReq) !== JSON.stringify(cReq)) {
      diffs.push(`${toolName}.${propPath}: required ${JSON.stringify(wReq)} != canonical ${JSON.stringify(cReq)}`);
    }
    if (canonicalProp.additionalProperties !== undefined && waylodeProp.additionalProperties !== canonicalProp.additionalProperties) {
      diffs.push(`${toolName}.${propPath}: additionalProperties ${JSON.stringify(waylodeProp.additionalProperties)} != canonical ${JSON.stringify(canonicalProp.additionalProperties)}`);
    }
  }
}

/**
 * Compares all `devmap_*` tool input schemas in Waylode's
 * `tool_input_schemas.snapshot.json` against a `devmap.mcp.schema.json`
 * contract document. Returns an array of drift descriptions (empty = match).
 *
 * @param {Record<string, any>} snapshot
 * @param {{ tools?: Array<{ name?: string, inputSchema?: any }> }} contractDoc
 * @param {{ allowVendoredAffectedTestsTargetsMaxItems?: boolean }} [opts]
 * @returns {string[]}
 */
export function compareDevmapInputSchemas(snapshot, contractDoc, opts = {}) {
  /** @type {string[]} */
  const diffs = [];
  const devmapTools = Object.keys(snapshot)
    .filter((name) => name.startsWith("devmap_"))
    .sort();
  if (devmapTools.length === 0) {
    return ["no devmap_* tools found in Waylode tool_input_schemas.snapshot.json"];
  }
  /** @type {Map<string, any>} */
  const byName = new Map();
  for (const tool of contractDoc.tools ?? []) {
    if (tool && typeof tool.name === "string") byName.set(tool.name, tool.inputSchema);
  }
  for (const toolName of devmapTools) {
    const waylodeSchema = snapshot[toolName];
    const canonicalSchema = byName.get(toolName);
    if (!canonicalSchema) {
      diffs.push(`${toolName}: absent from devmap.mcp.schema.json`);
      continue;
    }
    if (canonicalSchema.additionalProperties !== undefined && waylodeSchema?.additionalProperties !== canonicalSchema.additionalProperties) {
      diffs.push(`${toolName}: additionalProperties ${JSON.stringify(waylodeSchema?.additionalProperties)} != canonical ${JSON.stringify(canonicalSchema.additionalProperties)}`);
    }
    const wProps = waylodeSchema?.properties && typeof waylodeSchema.properties === "object" ? waylodeSchema.properties : {};
    const cProps = canonicalSchema?.properties && typeof canonicalSchema.properties === "object" ? canonicalSchema.properties : {};
    if (!("repo_path" in wProps)) {
      diffs.push(`${toolName}: missing Waylode-required repo_path property`);
    } else if (wProps.repo_path?.type !== "string") {
      diffs.push(`${toolName}.repo_path: type ${JSON.stringify(wProps.repo_path?.type)} != "string"`);
    }
    const cKeys = Object.keys(cProps).filter((k) => k !== "repo_path").sort();
    const wKeysNoRepo = Object.keys(wProps).filter((k) => k !== "repo_path").sort();
    for (const k of cKeys) {
      if (!(k in wProps)) diffs.push(`${toolName}: missing property ${k}`);
    }
    for (const k of wKeysNoRepo) {
      if (!(k in cProps)) diffs.push(`${toolName}: unexpected property ${k}`);
    }
    const expectedReq = [...new Set([...(Array.isArray(canonicalSchema.required) ? canonicalSchema.required : []), "repo_path"])].sort();
    const actualReq = [...new Set(Array.isArray(waylodeSchema?.required) ? waylodeSchema.required : [])].sort();
    if (JSON.stringify(actualReq) !== JSON.stringify(expectedReq)) {
      diffs.push(`${toolName}: required ${JSON.stringify(actualReq)} != expected ${JSON.stringify(expectedReq)}`);
    }
    for (const k of cKeys) {
      if (k in wProps) {
        comparePropertySchema(toolName, k, wProps[k], cProps[k], opts, diffs);
      }
    }
  }
  return diffs;
}

/**
 * Verifies Waylode's `devmap_*` tool input schemas (from
 * `tool_input_schemas.snapshot.json`) against a `devmap.mcp.schema.json`
 * contract file.
 *
 * @param {{
 *   reader: string,
 *   snapshotPath: string,
 *   contractPath: string | null,
 *   absentReason?: string,
 *   allowVendoredAffectedTestsTargetsMaxItems?: boolean,
 * }} spec
 * @returns {Row}
 */
export function devmapInputSchemasRow(spec) {
  const { reader, snapshotPath, contractPath, absentReason, allowVendoredAffectedTestsTargetsMaxItems = false } = spec;
  if (contractPath === null) {
    return { reader, verdict: "absent", detail: absentReason ?? "no contract checkout found" };
  }
  if (!existsSync(snapshotPath)) {
    return { reader, verdict: "unverifiable", detail: `${snapshotPath} is missing` };
  }
  if (!existsSync(contractPath)) {
    return { reader, verdict: "unverifiable", detail: `${contractPath} is missing` };
  }
  /** @type {any} */
  let snapshot;
  /** @type {any} */
  let contractDoc;
  try {
    snapshot = JSON.parse(readFileSync(snapshotPath, "utf8"));
  } catch (err) {
    return { reader, verdict: "unverifiable", detail: `${snapshotPath} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  try {
    contractDoc = JSON.parse(readFileSync(contractPath, "utf8"));
  } catch (err) {
    return { reader, verdict: "unverifiable", detail: `${contractPath} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  if (!contractDoc || !Array.isArray(contractDoc.tools) || contractDoc.tools.length === 0) {
    return { reader, verdict: "unverifiable", detail: `${contractPath} has no tools array` };
  }
  const diffs = compareDevmapInputSchemas(snapshot, contractDoc, { allowVendoredAffectedTestsTargetsMaxItems });
  if (diffs.length > 0) {
    return { reader, verdict: "stale", detail: diffs.join("; ") };
  }
  const count = Object.keys(snapshot).filter((name) => name.startsWith("devmap_")).length;
  return { reader, verdict: "match", detail: `${count} devmap_* input schemas match ${path.basename(contractPath)}` };
}

/**
 * The DevCouncil commit GitPulse vendored devmap-query at: devmap-serve is not
 * vendored, and devmap-query is the crate its tools call into.
 *
 * @returns {string | null}
 */
export function vendoredDevmapRev() {
  try {
    const manifest = JSON.parse(readFileSync(path.join(REPO_ROOT, VENDORED_PREFIX, "VENDOR.json"), "utf8"));
    const commit = manifest?.crates?.find((/** @type {{ name?: string }} */ c) => c?.name === "devmap-query")?.origin?.commit;
    return typeof commit === "string" && /^[0-9a-f]{40}$/.test(commit) ? commit : null;
  } catch {
    return null;
  }
}

/**
 * The verdict for one reading against the owner's constants.
 *
 * @param {Required<Schemas>} owner
 * @param {Reading} reading
 * @returns {Row}
 */
export function judge(owner, reading) {
  const { reader } = reading;
  if (reading.absent) return { reader, verdict: "absent", detail: reading.absent };
  if (reading.error) return { reader, verdict: "unverifiable", detail: reading.error };
  const schemas = reading.schemas ?? {};
  // A reading that is not a safe integer (NaN, a float) did not say; it is
  // never compared, so it cannot read as stale or as a match.
  const reported = (/** @type {SchemaKey} */ key) => Number.isSafeInteger(schemas[key]);
  const missing = reading.keys.filter((key) => !reported(key));
  const unreported = missing.length > 0 ? `does not report ${missing.map((key) => SCHEMAS[key].label).join(", ")}` : "";
  // A known mismatch outranks an unknown: a reader that is provably behind on
  // one schema is stale whatever it failed to say about another.
  const differs = reading.keys.filter((key) => reported(key) && schemas[key] !== owner[key]);
  if (differs.length > 0) {
    const why = [
      ...differs.map((key) => `${SCHEMAS[key].label} ${schemas[key]}, DevCouncil writes ${owner[key]}`),
      ...(unreported ? [unreported] : []),
    ].join("; ");
    return { reader, verdict: "stale", detail: reading.note ? `${why} (${reading.note})` : why };
  }
  if (missing.length > 0) {
    return { reader, verdict: "unverifiable", detail: reading.note ? `${unreported} (${reading.note})` : unreported };
  }
  const shown = reading.keys.map((key) => `${SCHEMAS[key].label} ${schemas[key]}`).join(", ");
  return { reader, verdict: "match", detail: reading.note ? `${shown} (${reading.note})` : shown };
}

/**
 * @param {Row[]} rows
 * @returns {{ ok: boolean, summary: string }}
 */
export function summarize(rows) {
  /** @type {Record<Verdict, number>} */
  const counts = { match: 0, stale: 0, unverifiable: 0, absent: 0 };
  for (const row of rows) counts[row.verdict] += 1;
  const ok = counts.stale === 0 && counts.unverifiable === 0 && counts.match > 0;
  const parts = /** @type {Verdict[]} */ (["match", "stale", "unverifiable", "absent"])
    .filter((verdict) => counts[verdict] > 0)
    .map((verdict) => `${counts[verdict]} ${verdict === "absent" ? "absent (not checked)" : verdict}`);
  return { ok, summary: `${ok ? "OK" : "FAIL"}: ${parts.join(" · ") || "nothing checked"}` };
}

/** @param {string} pins text of Manvi's scripts/module-pins.txt */
export function manviPin(pins) {
  for (const line of pins.split(/\r?\n/)) {
    const [name, , rev] = line.trim().split("\t");
    if (name === "DevCouncil" && /^[0-9a-f]{40}$/.test(rev ?? "")) return rev;
  }
  return null;
}

/** @param {string} lock text of Jarvis's upstream.lock.json */
export function jarvisPin(lock) {
  const rev = JSON.parse(lock)?.devcouncil?.revision;
  return typeof rev === "string" && /^[0-9a-f]{40}$/.test(rev) ? rev : null;
}

/**
 * A pin row: the constants at the pinned commit.
 *
 * @param {string} reader
 * @param {string | null} devcouncil
 * @param {string} head
 * @param {string | null} checkout the consumer's checkout, or null when not found
 * @param {string} file the pin file, relative to the checkout
 * @param {(text: string) => string | null} parse
 * @returns {Reading}
 */
export function pinReading(reader, devcouncil, head, checkout, file, parse) {
  if (checkout === null) return { reader, keys: ALL_KEYS, absent: "no checkout found" };
  const full = path.join(checkout, file);
  if (!existsSync(full)) return { reader, keys: ALL_KEYS, error: `${full} is missing` };
  let rev;
  try {
    rev = parse(readFileSync(full, "utf8"));
  } catch (err) {
    return { reader, keys: ALL_KEYS, error: `${file} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  if (rev === null) return { reader, keys: ALL_KEYS, error: `${file} names no DevCouncil commit` };
  if (devcouncil === null) return { reader, keys: ALL_KEYS, error: "no DevCouncil checkout to read the pin from" };
  try {
    const note = rev === head ? `pins DevCouncil HEAD ${rev.slice(0, 8)}` : `pins ${rev.slice(0, 8)}, DevCouncil HEAD is ${head.slice(0, 8)}`;
    return { reader, keys: ALL_KEYS, schemas: schemasAt(devcouncil, rev), note };
  } catch (err) {
    return { reader, keys: ALL_KEYS, error: err instanceof Error ? err.message : String(err) };
  }
}

/** The contract Manvi owns, relative to Manvi's checkout. */
export const SERVE_CONTRACT = path.join("contracts", "serve.ops.schema.json");
/** The pinned shared-contracts copy of Manvi's serve contract inside Waylode. */
export const SHARED_CONTRACTS_SERVE_SCHEMA = path.join("packages", "shared-contracts", "serve.ops.schema.json");
const SHARED_CONTRACTS_DIR = path.join(REPO_ROOT, "packages", "shared-contracts");

/**
 * Verifies the vendored `@bharathvbcr/shared-contracts` package manifest and file digests.
 * @param {string} [pkgDir]
 * @returns {Row}
 */
export function sharedContractsManifestRow(pkgDir = SHARED_CONTRACTS_DIR) {
  const reader = "Waylode @bharathvbcr/shared-contracts manifest";
  if (!existsSync(path.join(pkgDir, "manifest.json"))) {
    return { reader, verdict: "unverifiable", detail: `missing ${path.join(pkgDir, "manifest.json")}` };
  }
  const result = verifyManifest(pkgDir);
  if (!result.ok) {
    return { reader, verdict: "stale", detail: result.errors.join("; ") };
  }
  return { reader, verdict: "match", detail: `v${result.version} (${result.digest.slice(0, 12)})` };
}

/**
 * Reads Waylode's pinned `packages/shared-contracts/schema-versions/v1.json`.
 * @param {string} [pkgDir]
 * @returns {Reading}
 */
export function sharedContractsSchemasReading(pkgDir = SHARED_CONTRACTS_DIR) {
  const reader = "Waylode @bharathvbcr/shared-contracts schema-versions/v1.json";
  const file = path.join(pkgDir, "schema-versions", "v1.json");
  if (!existsSync(file)) return { reader, keys: ALL_KEYS, error: `${file} is missing` };
  /** @type {any} */
  let doc;
  try {
    doc = readSchemaVersions(pkgDir);
  } catch (err) {
    return { reader, keys: ALL_KEYS, error: `${file} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  /** @type {Schemas} */
  const schemas = {};
  const toInt = (/** @type {unknown} */ v) => {
    if (typeof v === "number" && Number.isSafeInteger(v) && v > 0) return v;
    if (typeof v === "string" && /^\d+$/.test(v)) return Number(v);
    return undefined;
  };
  const store = toInt(doc?.devmap_store?.current_schema_version);
  const dcStore = toInt(doc?.dc_store?.schema_version);
  const workbench = toInt(doc?.dc_store?.workbench_schema);
  const extract = toInt(doc?.devmap_formats?.extraction_schema_version);
  const lease = toInt(doc?.devmap_formats?.stack_lease_format);
  if (store !== undefined) schemas.store = store;
  if (dcStore !== undefined) schemas.dcStore = dcStore;
  if (workbench !== undefined) schemas.workbench = workbench;
  if (extract !== undefined) schemas.extract = extract;
  if (lease !== undefined) schemas.lease = lease;
  return { reader, keys: ALL_KEYS, schemas };
}

/**
 * Compares Waylode's `TOOL_NAMES` against the pinned `packages/shared-contracts/devmap-tools.json`.
 * @param {string} [pkgDir]
 * @returns {Row}
 */
export function sharedContractsToolsRow(pkgDir = SHARED_CONTRACTS_DIR) {
  const reader = "Waylode devmap tools (vs @bharathvbcr/shared-contracts devmap-tools.json)";
  /** @type {string[] | null} */
  let ours = null;
  try {
    ours = gitpulseToolNames(readFileSync(path.join(REPO_ROOT, GITPULSE_TOOLS_FILE), "utf8"));
  } catch {
    // handled below
  }
  if (ours === null) return { reader, verdict: "unverifiable", detail: `no tool list in ${GITPULSE_TOOLS_FILE}` };
  try {
    const doc = readDevmapTools(pkgDir);
    const upstream = Array.isArray(doc?.upstream_tools) ? doc.upstream_tools : null;
    if (!upstream || upstream.length === 0) {
      return { reader, verdict: "unverifiable", detail: "devmap-tools.json has no upstream_tools" };
    }
    const published = new Set(upstream);
    const missing = ours.filter((name) => !published.has(name));
    if (missing.length > 0) {
      return { reader, verdict: "stale", detail: `${missing.join(", ")} not in shared-contracts devmap-tools.json` };
    }
    return { reader, verdict: "match", detail: `${ours.length} of ${upstream.length} upstream tools` };
  } catch (err) {
    return { reader, verdict: "unverifiable", detail: `devmap-tools.json unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
}

/** The sidecar manifest golden fixture DevCouncil owns and Waylode copies, relative to either checkout. */
export const SIDECAR_MANIFEST_GOLDEN = path.join("protocols", "sidecar-manifest", "golden.v1.json");

/**
 * @typedef {"DevCouncil" | "Manvi" | "GitPulse"} ContractRepo
 * @typedef {{ repo: ContractRepo, path: string, reader: string }} ContractConsumer
 * @typedef {{ id: string, owner: { repo: ContractRepo, path: string }, consumers: ContractConsumer[] }} ContractOwnershipEntry
 * @typedef {{ schema_version: number, note?: string, contracts: ContractOwnershipEntry[] }} ContractOwnershipMap
 */

/** Committed single-owner map of shared contracts and protocols across DevCouncil, Manvi, and GitPulse. */
export const CONTRACT_OWNERSHIP = /** @type {ContractOwnershipMap} */ (
  JSON.parse(readFileSync(new URL("./contract-ownership.json", import.meta.url), "utf8"))
);

/**
 * A copied contract against its owner's file, byte for byte. Unlike a schema
 * number, there is nothing to compare but the bytes, so any difference is
 * stale: the copy no longer describes what the owner speaks.
 *
 * @param {string} reader
 * @param {string} copy consumer's copied file path
 * @param {string | null} ownerCheckout the owning app's checkout, or null when not found
 * @param {string} [ownerRelPath] path within `ownerCheckout` (defaults to `SERVE_CONTRACT`)
 * @returns {Row}
 */
export function contractRow(reader, copy, ownerCheckout, ownerRelPath = SERVE_CONTRACT) {
  if (ownerCheckout === null) return { reader, verdict: "absent", detail: "no owner checkout found" };
  const owned = path.join(ownerCheckout, ownerRelPath);
  if (!existsSync(owned)) return { reader, verdict: "unverifiable", detail: `${owned} is missing` };
  if (!existsSync(copy)) return { reader, verdict: "unverifiable", detail: `${copy} is missing` };
  return readFileSync(copy).equals(readFileSync(owned))
    ? { reader, verdict: "match", detail: `identical to ${owned}` }
    : { reader, verdict: "stale", detail: `differs from ${owned}; run node scripts/sync-contracts.mjs to sync consumer copies and regenerate CHECKSUMS` };
}

/**
 * Compares every shared contract and protocol copy declared in `ownership`
 * against its single canonical owner, byte for byte. A missing owner or
 * consumer checkout reports `absent` explicitly and never `match`.
 *
 * @param {Partial<Record<ContractRepo, string | null>>} checkouts
 * @param {ContractOwnershipMap} [ownership]
 * @returns {Row[]}
 */
export function sharedContractRows(checkouts, ownership = CONTRACT_OWNERSHIP) {
  /** @type {Row[]} */
  const rows = [];
  for (const entry of ownership.contracts) {
    const ownerCheckout = checkouts[entry.owner.repo] ?? null;
    for (const consumer of entry.consumers) {
      const consumerCheckout = checkouts[consumer.repo] ?? null;
      if (ownerCheckout === null) {
        rows.push({ reader: consumer.reader, verdict: "absent", detail: `no ${entry.owner.repo} checkout found` });
      } else if (consumerCheckout === null) {
        rows.push({ reader: consumer.reader, verdict: "absent", detail: `no ${consumer.repo} checkout found` });
      } else {
        rows.push(contractRow(consumer.reader, path.join(consumerCheckout, consumer.path), ownerCheckout, entry.owner.path));
      }
    }
  }
  return rows;
}

/**
 * Every format key in DevCouncil's `protocols/schema-versions/v1.json` under
 * `devmap_store`, `devmap_formats`, and `dc_store`, mapped to its Rust constant.
 * Checked dynamically against `v1.json` so new format keys (like
 * `csr_graph_version` and `resolution_reuse_epoch`) cannot drift silently.
 */
export const V1_MANIFEST_FORMATS = Object.freeze({
  "devmap_store.current_schema_version": { label: "devmap store", constant: "CURRENT_SCHEMA_VERSION", file: "devmap-store/src/schema.rs" },
  "devmap_store.min_reader_schema_version": { label: "min reader store", constant: "MIN_READER_SCHEMA_VERSION", file: "devmap-store/src/schema.rs" },
  "devmap_formats.extraction_schema_version": { label: "devmap-extract", constant: "EXTRACTION_SCHEMA_VERSION", file: "devmap-extract/src/cache.rs" },
  "devmap_formats.code_graph_schema_version": { label: "code graph", constant: "CODE_GRAPH_SCHEMA_VERSION", file: "devmap-query/src/code_graph.rs" },
  "devmap_formats.resolution_reuse_epoch": { label: "resolution reuse epoch", constant: "RESOLUTION_REUSE_EPOCH", file: "devmap-resolve/src/resolver/resolve_all.rs" },
  "devmap_formats.stack_lease_format": { label: "stack lease", constant: "STACK_FORMAT_VERSION", file: "devmap-query/src/stacked.rs" },
  "devmap_formats.host_contract_version": { label: "host contract", constant: "HOST_CONTRACT_VERSION", file: "devmap-query/src/contract.rs" },
  "devmap_formats.csr_graph_version": { label: "csr graph", constant: "DC_GRAPH_VERSION", file: "devmap-store/src/csr/graph.rs" },
  "dc_store.schema_version": { label: "dc-store", constant: "SCHEMA_VERSION", file: "dc-store/src/lib.rs" },
  "dc_store.workbench_schema": { label: "workbench", constant: "WORKBENCH_SCHEMA", file: "dc-store/src/workbench/mod.rs" },
});

/**
 * Validates every format key declared in DevCouncil's `protocols/schema-versions/v1.json`
 * (`devmap_store`, `devmap_formats`, `dc_store`) against both DevCouncil's Rust source
 * and Waylode's vendored crates. Any unmapped key in `v1.json` is reported `unverifiable`
 * so newly added format versions can never be silently ignored.
 *
 * @param {string} devcouncil
 * @param {string} [repoRoot]
 * @returns {Row}
 */
export function manifestFormatsRow(devcouncil, repoRoot = REPO_ROOT) {
  const reader = "Waylode vendored crates (v1.json full format vector)";
  const file = path.join(devcouncil, "protocols", "schema-versions", "v1.json");
  if (!existsSync(file)) return { reader, verdict: "absent", detail: `${file} not present` };
  /** @type {any} */
  let doc;
  try {
    doc = JSON.parse(readFileSync(file, "utf8"));
  } catch (err) {
    return { reader, verdict: "unverifiable", detail: `${file} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  const toInt = (/** @type {unknown} */ v) => {
    if (typeof v === "number" && Number.isSafeInteger(v) && v > 0) return v;
    if (typeof v === "string" && /^\d+$/.test(v)) return Number(v);
    return null;
  };
  const sections = ["devmap_store", "devmap_formats", "dc_store"];
  /** @type {string[]} */
  const stale = [];
  /** @type {string[]} */
  const unverifiable = [];
  /** @type {string[]} */
  const matched = [];
  for (const section of sections) {
    const obj = doc?.[section];
    if (!obj || typeof obj !== "object") {
      unverifiable.push(`v1.json missing section ${section}`);
      continue;
    }
    for (const [key, rawVal] of Object.entries(obj)) {
      if (key === "description" || key === "schema_path") continue;
      const dotted = `${section}.${key}`;
      const spec = V1_MANIFEST_FORMATS[/** @type {keyof typeof V1_MANIFEST_FORMATS} */ (dotted)];
      if (!spec) {
        unverifiable.push(`unmapped v1.json key ${dotted}`);
        continue;
      }
      const manifestVal = toInt(rawVal);
      if (manifestVal === null) {
        unverifiable.push(`${dotted} has non-integer value ${JSON.stringify(rawVal)}`);
        continue;
      }
      const ownerPath = path.join(devcouncil, OWNER_PREFIX, spec.file);
      const vendoredPath = path.join(repoRoot, VENDORED_PREFIX, spec.file);
      if (!existsSync(ownerPath)) {
        unverifiable.push(`DevCouncil missing ${spec.file}`);
        continue;
      }
      const ownerVal = rustConstant(readFileSync(ownerPath, "utf8"), spec.constant);
      if (ownerVal === null) {
        unverifiable.push(`${spec.constant} not found in DevCouncil ${spec.file}`);
        continue;
      }
      if (ownerVal !== manifestVal) {
        stale.push(`${spec.label} (${dotted}): v1.json=${manifestVal}, DevCouncil source=${ownerVal}`);
        continue;
      }
      if (!existsSync(vendoredPath)) {
        unverifiable.push(`Waylode vendored missing ${spec.file}`);
        continue;
      }
      const vendoredVal = rustConstant(readFileSync(vendoredPath, "utf8"), spec.constant);
      if (vendoredVal === null) {
        unverifiable.push(`${spec.constant} not found in vendored ${spec.file}`);
        continue;
      }
      if (vendoredVal !== manifestVal) {
        stale.push(`${spec.label} (${dotted}): vendored=${vendoredVal}, DevCouncil v1.json=${manifestVal}`);
        continue;
      }
      matched.push(`${key}=${manifestVal}`);
    }
  }
  if (stale.length > 0) {
    return { reader, verdict: "stale", detail: [...stale, ...unverifiable].join("; ") };
  }
  if (unverifiable.length > 0) {
    return { reader, verdict: "unverifiable", detail: unverifiable.join("; ") };
  }
  return { reader, verdict: "match", detail: `${matched.length} keys (${matched.join(", ")})` };
}

/**
 * Verify one pinned contract file in a consumer repository against its
 * canonical producer file.
 *
 * Fails with `stale` when:
 * - the consumer has no `contracts/packages/contracts.lock.json` or does not
 *   pin the contract package/file,
 * - the locked package tarball or extracted file fails SHA-256 verification,
 * - the consumer's materialized file on disk differs from the pinned package,
 * - or the pinned package digest lags behind the canonical producer file.
 *
 * @param {{
 *   reader: string,
 *   consumerRoot: string | null,
 *   consumerLabel: string,
 *   pkgName: string,
 *   pkgFile: string,
 *   consumerPath: string,
 *   producerRoot: string | null,
 *   producerPath: string,
 * }} spec
 * @returns {Row}
 */
export function pinnedContractRow(spec) {
  const { reader, consumerRoot, consumerLabel, pkgName, pkgFile, consumerPath, producerRoot, producerPath } = spec;
  if (consumerRoot === null) return { reader, verdict: "absent", detail: `no ${consumerLabel} checkout found` };
  if (producerRoot === null) return { reader, verdict: "absent", detail: "no owner checkout found" };

  const canonicalAbs = path.join(producerRoot, producerPath);
  if (!existsSync(canonicalAbs)) return { reader, verdict: "unverifiable", detail: `${canonicalAbs} is missing` };
  const canonicalSha = sha256File(canonicalAbs);

  const consumerAbs = path.join(consumerRoot, consumerPath);
  const consumerSha = existsSync(consumerAbs) ? sha256File(consumerAbs) : null;

  /** @type {ReturnType<typeof readContractLock> | null} */
  let lock = null;
  try {
    lock = readContractLock(consumerRoot);
  } catch {
    // Missing or invalid lockfile -> report stale with drift context.
  }

  const pkgEntry = lock?.packages?.[pkgName];
  const fileSpec = pkgEntry?.files?.[pkgFile];
  if (!pkgEntry || !fileSpec) {
    const driftNote =
      consumerSha === null
        ? `${consumerPath} is missing`
        : consumerSha === canonicalSha
          ? `${consumerPath} matches producer bytes but is unpinned`
          : `${consumerPath} (${consumerSha.slice(0, 12)}) drifted from canonical ${producerPath} (${canonicalSha.slice(0, 12)})`;
    return {
      reader,
      verdict: "stale",
      detail: `not pinned in ${consumerLabel}/${LOCKFILE_REL} (${pkgName}:${pkgFile}); ${driftNote}`,
    };
  }

  try {
    ensureExtractedPackage(pkgName, consumerRoot);
  } catch (err) {
    return {
      reader,
      verdict: "stale",
      detail: `pinned package ${pkgName} failed integrity check: ${err instanceof Error ? err.message : String(err)}`,
    };
  }

  if (consumerSha === null) {
    return { reader, verdict: "stale", detail: `${consumerPath} is missing on disk` };
  }
  if (consumerSha !== fileSpec.sha256) {
    return {
      reader,
      verdict: "stale",
      detail: `${consumerPath} (${consumerSha.slice(0, 12)}) was manually altered vs pinned ${pkgName}@${pkgEntry.version} (${fileSpec.sha256.slice(0, 12)})`,
    };
  }
  if (fileSpec.sha256 !== canonicalSha) {
    return {
      reader,
      verdict: "stale",
      detail: `pinned ${pkgName}@${pkgEntry.version} has ${fileSpec.sha256.slice(0, 12)}, canonical ${producerPath} is ${canonicalSha.slice(0, 12)}`,
    };
  }

  return {
    reader,
    verdict: "match",
    detail: `${pkgName}@${pkgEntry.version} sha256 ${canonicalSha.slice(0, 12)} matches ${producerPath}`,
  };
}

/**
 * The blob at `rev:file` in the repository at `repo`. `null` means the commit
 * holds nothing at that path; anything that stops the question being answered
 * throws.
 *
 * @param {string} repo
 * @param {string} rev a full commit id
 * @param {string} file the path within the repository, with `/` separators
 * @returns {Buffer | null}
 */
function blobAt(repo, rev, file) {
  const git = (/** @type {string[]} */ ...args) => {
    const out = spawnSync("git", ["--no-replace-objects", ...args], { cwd: repo, timeout: 15_000 });
    if (out.error) throw new Error(`git ${args[0]} in ${repo} failed: ${out.error.message}`);
    if (out.status !== 0) throw new Error(`git ${args[0]} in ${repo} failed: ${String(out.stderr).trim()}`);
    return out.stdout;
  };
  const entry = String(git("ls-tree", "--full-tree", rev, "--", file)).trim();
  if (entry === "") return null;
  const [mode, type, oid] = entry.split(/\s+/);
  if (type !== "blob" || (mode !== "100644" && mode !== "100755")) {
    throw new Error(`${rev.slice(0, 8)}:${file} is not a regular file`);
  }
  return git("cat-file", "blob", oid);
}

/**
 * The full id of the commit `rev` names in `repo`, or a throw.
 *
 * @param {string} repo
 * @param {string} rev
 * @param {string} label
 */
function commitAt(repo, rev, label) {
  const out = spawnSync("git", ["--no-replace-objects", "rev-parse", "--verify", "--quiet", `${rev}^{commit}`], { cwd: repo, encoding: "utf8", timeout: 15_000 });
  if (out.error) throw new Error(`git rev-parse in ${label} failed: ${out.error.message}`);
  if (out.status !== 0) throw new Error(`${label} has no commit ${rev} here; fetch it to check this row`);
  return String(out.stdout).trim();
}

/**
 * Manvi keeps a mirror of DevCouncil's `devmap.mcp.schema.json` and no package
 * of it: what holds the two together is the DevCouncil commit Manvi pins. So the
 * mirror at Manvi's checked-out commit is compared, byte for byte, with the
 * producer file at the DevCouncil commit that same Manvi commit names in
 * `scripts/module-pins.txt`. Both are read from Git objects, never from a
 * working copy.
 *
 * Should Manvi come to hold a contract lockfile, this row no longer says enough
 * on its own (nothing here would check the lockfile against the mirror), so it
 * turns `unverifiable` until it is changed to read it.
 *
 * A comparison that could not be made is `unverifiable`, with one exception:
 * under `--source-only`, with no Manvi checkout found and none named, the row
 * is `absent` like the other Manvi rows (hosted CI has no Manvi checkout).
 *
 * @param {{ manviRoot: string | null, devcouncilRoot: string | null, sourceOnly?: boolean, manviNamed?: string }} roots
 *   `manviNamed` is the checkout path the caller was told to use, if any
 * @returns {Row}
 */
export function manviMirrorRow({ manviRoot, devcouncilRoot, sourceOnly = false, manviNamed }) {
  const reader = "Manvi mirror of DevCouncil's devmap.mcp.schema.json, at the commit Manvi pins";
  const mirror = "contracts/devmap.mcp.schema.json";
  const producer = "backend/contracts/devmap.mcp.schema.json";
  const unverifiable = (/** @type {string} */ detail) => /** @type {Row} */ ({ reader, verdict: "unverifiable", detail });
  if (manviRoot === null) {
    if (manviNamed !== undefined) return unverifiable(`no Manvi checkout at ${JSON.stringify(manviNamed)}, the path named for it`);
    if (sourceOnly) return { reader, verdict: "absent", detail: "no Manvi checkout found" };
    return unverifiable("no Manvi checkout found, so the mirror was not compared: set WAYLODE_MANVI_ROOT, or use --source-only for a check without the companion programs");
  }
  if (devcouncilRoot === null) return unverifiable("no DevCouncil checkout found, so the mirror was not compared");
  try {
    const manviRev = commitAt(manviRoot, "HEAD", "Manvi");
    const at = `Manvi ${manviRev.slice(0, 8)}`;
    if (blobAt(manviRoot, manviRev, LOCKFILE_REL.split(path.sep).join("/")) !== null) {
      return unverifiable(`${at} holds ${LOCKFILE_REL}, which this row does not read; change the row to check it`);
    }
    const pins = blobAt(manviRoot, manviRev, "scripts/module-pins.txt");
    if (pins === null) return unverifiable(`${at} has no scripts/module-pins.txt`);
    const pin = manviPin(pins.toString("utf8"));
    if (pin === null) return unverifiable(`${at}: scripts/module-pins.txt names no DevCouncil commit`);
    const ours = blobAt(manviRoot, manviRev, mirror);
    if (ours === null) return unverifiable(`${at} has no ${mirror}`);
    const devcouncilRev = commitAt(devcouncilRoot, pin, "DevCouncil");
    const theirs = blobAt(devcouncilRoot, devcouncilRev, producer);
    if (theirs === null) return unverifiable(`DevCouncil ${devcouncilRev.slice(0, 8)} has no ${producer}`);
    const where = `${at}:${mirror} and DevCouncil ${devcouncilRev.slice(0, 8)}:${producer}`;
    return ours.equals(theirs)
      ? { reader, verdict: "match", detail: `${where} are identical` }
      : { reader, verdict: "stale", detail: `${where} differ` };
  } catch (err) {
    return unverifiable(err instanceof Error ? err.message : String(err));
  }
}

/**
 * Verify all five cross-repo contracts across GitPulse and Manvi against their
 * canonical producers in Manvi and DevCouncil: four through the consumer's
 * pinned package, and Manvi's mirror through Manvi's DevCouncil pin.
 *
 * @param {{ gitpulseRoot: string, devcouncilRoot: string | null, manviRoot: string | null, sourceOnly?: boolean, manviNamed?: string }} roots
 * @returns {Row[]}
 */
export function pinnedContractRows({ gitpulseRoot, devcouncilRoot, manviRoot, sourceOnly, manviNamed }) {
  return [
    pinnedContractRow({
      reader: "GitPulse pinned @bharathvbcr/manvi-contracts (serve.ops.schema.json)",
      consumerRoot: gitpulseRoot,
      consumerLabel: "GitPulse",
      pkgName: "@bharathvbcr/manvi-contracts",
      pkgFile: "serve.ops.schema.json",
      consumerPath: path.join("packages", "shared-contracts", "serve.ops.schema.json"),
      producerRoot: manviRoot,
      producerPath: path.join("contracts", "serve.ops.schema.json"),
    }),
    pinnedContractRow({
      reader: "GitPulse pinned @bharathvbcr/devcouncil-contracts (devmap.mcp.schema.json)",
      consumerRoot: gitpulseRoot,
      consumerLabel: "GitPulse",
      pkgName: "@bharathvbcr/devcouncil-contracts",
      pkgFile: "contracts/devmap.mcp.schema.json",
      consumerPath: path.join("contracts", "devmap.mcp.schema.json"),
      producerRoot: devcouncilRoot,
      producerPath: path.join("backend", "contracts", "devmap.mcp.schema.json"),
    }),
    manviMirrorRow({ manviRoot, devcouncilRoot, sourceOnly, manviNamed }),
    pinnedContractRow({
      reader: "GitPulse pinned @bharathvbcr/devcouncil-contracts (protocols/isolation/v1.schema.json)",
      consumerRoot: gitpulseRoot,
      consumerLabel: "GitPulse",
      pkgName: "@bharathvbcr/devcouncil-contracts",
      pkgFile: "protocols/isolation/v1.schema.json",
      consumerPath: path.join("src-tauri", "src", "isolation", "v1.schema.json"),
      producerRoot: devcouncilRoot,
      producerPath: path.join("protocols", "isolation", "v1.schema.json"),
    }),
    pinnedContractRow({
      reader: "GitPulse pinned @bharathvbcr/devcouncil-contracts (protocols/test-paths/v1.json)",
      consumerRoot: gitpulseRoot,
      consumerLabel: "GitPulse",
      pkgName: "@bharathvbcr/devcouncil-contracts",
      pkgFile: "protocols/test-paths/v1.json",
      consumerPath: path.join("protocols", "test-paths", "v1.json"),
      producerRoot: devcouncilRoot,
      producerPath: path.join("protocols", "test-paths", "v1.json"),
    }),
  ];
}

/**
 * Verify every regular contract file in `contracts/` is tracked and matches
 * `contracts/CHECKSUMS` (preventing untracked files like `serve.ops.schema.json`).
 *
 * @param {string} repoRoot
 * @returns {Row}
 */
export function localChecksumsRow(repoRoot = REPO_ROOT) {
  const reader = "GitPulse contracts/CHECKSUMS coverage";
  const result = verifyLocalChecksums(repoRoot);
  if (!result.ok) {
    return { reader, verdict: "stale", detail: result.errors.join("; ") };
  }
  return { reader, verdict: "match", detail: `${result.count} contract files verified in contracts/CHECKSUMS` };
}

/**
 * Reads DevCouncil's `protocols/schema-versions/v1.json` manifest (including
 * `devmap_formats.extraction_schema_version` and `stack_lease_format`) so drift
 * between the Rust source constants and the shared protocol JSON is caught.
 *
 * @param {string} devcouncil
 * @returns {Reading}
 */
export function protocolManifestReading(devcouncil) {
  const reader = "DevCouncil protocols/schema-versions/v1.json";
  const file = path.join(devcouncil, "protocols", "schema-versions", "v1.json");
  if (!existsSync(file)) return { reader, keys: ALL_KEYS, absent: `${file} not present` };
  /** @type {any} */
  let doc;
  try {
    doc = JSON.parse(readFileSync(file, "utf8"));
  } catch (err) {
    return { reader, keys: ALL_KEYS, error: `${file} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  /** @type {Schemas} */
  const schemas = {};
  const toInt = (/** @type {unknown} */ v) => {
    if (typeof v === "number" && Number.isSafeInteger(v) && v > 0) return v;
    if (typeof v === "string" && /^\d+$/.test(v)) return Number(v);
    return undefined;
  };
  const store = toInt(doc?.devmap_store?.current_schema_version);
  const dcStore = toInt(doc?.dc_store?.schema_version);
  const workbench = toInt(doc?.dc_store?.workbench_schema);
  const extract = toInt(doc?.devmap_formats?.extraction_schema_version);
  const lease = toInt(doc?.devmap_formats?.stack_lease_format);
  if (store !== undefined) schemas.store = store;
  if (dcStore !== undefined) schemas.dcStore = dcStore;
  if (workbench !== undefined) schemas.workbench = workbench;
  if (extract !== undefined) schemas.extract = extract;
  if (lease !== undefined) schemas.lease = lease;
  return { reader, keys: ALL_KEYS, schemas };
}

/**
 * An installed `waylode-mcp` or legacy `gitpulse-mcp`: what its manifest says
 * it reads. A binary from before the manifest named dc-store and the workbench
 * reports only the store, and is unverifiable for the other two rather than
 * assumed to match.
 *
 * @param {string} reader
 * @param {string | null} bin
 * @param {string} absent
 * @param {number} timeoutMs
 * @param {{ allowLegacyManifestUri?: boolean }} [opts]
 * @returns {Promise<Reading>}
 */
export async function serverReading(reader, bin, absent, timeoutMs, opts = {}) {
  if (bin === null || !existsSync(bin)) return { reader, keys: ALL_KEYS, absent };
  const probe = await probeServer(bin, timeoutMs, opts);
  if (probe.error !== null && probe.storeSchema === null) return { reader, keys: ALL_KEYS, error: `${bin}: ${probe.error}` };
  /** @type {Schemas} */
  const schemas = {};
  if (probe.storeSchema !== null) schemas.store = probe.storeSchema;
  if (probe.dcStoreSchema !== null) schemas.dcStore = probe.dcStoreSchema;
  if (probe.workbenchSchema !== null) schemas.workbench = probe.workbenchSchema;
  if (probe.extractSchema !== null) schemas.extract = probe.extractSchema;
  if (probe.leaseSchema !== null) schemas.lease = probe.leaseSchema;
  // A binary built before the manifest named `stackLeaseFormatVersion` is
  // unverifiable for the lease format, never assumed to match.
  return schemas.lease === undefined
    ? { reader, keys: ALL_KEYS, schemas, note: "the MCP server manifest does not name its stack lease format" }
    : { reader, keys: ALL_KEYS, schemas };
}

/** @param {string | null} a @param {string | null} b */
function sameRealPath(a, b) {
  if (!a || !b) return false;
  try {
    return realpathSync(a) === realpathSync(b);
  } catch {
    return path.resolve(a) === path.resolve(b);
  }
}

/**
 * `devmap` on PATH. Its `--version` line names the store schema, and names the
 * extraction schema and the lease format only once DevCouncil prints them
 * (`extract schema N`, `stack lease format N`); a build that does not is
 * unverifiable for them, never assumed to match.
 *
 * @param {ReturnType<typeof readCliSchema> | null} [cli]
 * @returns {Reading}
 */
export function devmapReading(cli = resolveOnPath("devmap") === null ? null : readCliSchema()) {
  const reader = "devmap (PATH)";
  /** @type {SchemaKey[]} */
  const keys = ["store", "extract", "lease"];
  if (cli === null) return { reader, keys, absent: "not on PATH" };
  if (!cli.available) return { reader, keys, error: cli.reason };
  /** @type {Schemas} */
  const schemas = { store: cli.expected };
  if (typeof cli.extract === "number") schemas.extract = cli.extract;
  if (typeof cli.lease === "number") schemas.lease = cli.lease;
  const unprinted = [
    ...(schemas.extract === undefined ? ["the extraction schema (`extract schema N`)"] : []),
    ...(schemas.lease === undefined ? ["the stack lease format (`stack lease format N`)"] : []),
  ];
  return {
    reader,
    keys,
    schemas,
    ...(unprinted.length > 0 ? { note: `devmap --version does not print ${unprinted.join(" or ")}; DevCouncil must add it` } : {}),
  };
}

/**
 * `dcstore --version` names the workbench schema it opens; it does not name
 * dc-store's own `SCHEMA_VERSION`, so that key is source parity only.
 *
 * @returns {Reading}
 */
function dcstoreReading() {
  const reader = "dcstore (PATH)";
  const bin = resolveOnPath("dcstore");
  if (bin === null) return { reader, keys: ["workbench"], absent: "not on PATH" };
  const out = spawnSync(bin, ["--version"], { encoding: "utf8", timeout: 15_000 });
  if (out.error || out.status !== 0) return { reader, keys: ["workbench"], error: `${bin} --version failed: ${(out.stderr || out.error?.message || "").toString().trim()}` };
  try {
    const parsed = JSON.parse(String(out.stdout).trim().split("\n").pop() ?? "");
    const workbench = parsed?.workbench_schema;
    return typeof workbench === "number"
      ? { reader, keys: ["workbench"], schemas: { workbench } }
      : { reader, keys: ["workbench"], error: `${bin} --version names no workbench_schema` };
  } catch {
    return { reader, keys: ["workbench"], error: `${bin} --version is not JSON` };
  }
}

/** @param {string} devcouncil */
function headOf(devcouncil) {
  const out = spawnSync("git", ["rev-parse", "HEAD"], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
  return out.status === 0 ? String(out.stdout).trim() : "";
}

/** @param {string} name @param {string | undefined} override */
function checkout(name, override) {
  const found = override ?? findSibling(name, REPO_ROOT);
  return existsSync(found) ? found : null;
}

/**
 * @param {{ app: string, timeoutMs: number, sourceOnly?: boolean, env?: NodeJS.ProcessEnv }} options
 * @returns {Promise<{ owner: Required<Schemas> | null, ownerError: string | null, devcouncil: string | null, rows: Row[] }>}
 */
export async function collect({ app, timeoutMs, sourceOnly = false, env = process.env }) {
  const devcouncil = checkout("DevCouncil", env.WAYLODE_DEVCOUNCIL_ROOT ?? env.GITPULSE_DEVCOUNCIL_ROOT);
  if (devcouncil === null) {
    return { owner: null, ownerError: "no DevCouncil checkout (set WAYLODE_DEVCOUNCIL_ROOT or GITPULSE_DEVCOUNCIL_ROOT)", devcouncil, rows: [] };
  }
  /** @type {Required<Schemas>} */
  let owner;
  try {
    owner = schemasInTree(devcouncil, OWNER_PREFIX);
  } catch (err) {
    return { owner: null, ownerError: `DevCouncil's schema constants are unreadable: ${err instanceof Error ? err.message : String(err)}`, devcouncil, rows: [] };
  }
  const head = headOf(devcouncil);

  /** @type {Reading[]} */
  const readings = [];
  try {
    readings.push({ reader: "Waylode vendored crates", keys: ALL_KEYS, schemas: schemasInTree(REPO_ROOT, VENDORED_PREFIX) });
  } catch (err) {
    readings.push({ reader: "Waylode vendored crates", keys: ALL_KEYS, error: err instanceof Error ? err.message : String(err) });
  }
  readings.push(protocolManifestReading(devcouncil));
  readings.push(sharedContractsSchemasReading());
  if (!sourceOnly) {
    readings.push(devmapReading());
    readings.push(dcstoreReading());
    const waylodeOnPath = resolveOnPath(SERVER_BIN);
    readings.push(await serverReading(`${SERVER_BIN} (PATH)`, waylodeOnPath, "not on PATH", timeoutMs));
    const legacyOnPath = resolveOnPath(LEGACY_SERVER_BIN);
    if (legacyOnPath !== null && !sameRealPath(legacyOnPath, waylodeOnPath)) {
      readings.push(await serverReading(
        `${LEGACY_SERVER_BIN} (PATH, distinct legacy binary)`,
        legacyOnPath,
        "not on PATH",
        timeoutMs,
        { allowLegacyManifestUri: true },
      ));
    }
    readings.push(await serverReading(
      `Waylode.app (its bundled ${SERVER_BIN})`,
      path.join(app, "Contents", "MacOS", SERVER_BIN),
      `no ${app}`,
      timeoutMs,
    ));
    const legacyApp = env.WAYLODE_LEGACY_APP ?? DEFAULT_LEGACY_APP;
    const legacyAppBin = path.join(legacyApp, "Contents", "MacOS", LEGACY_SERVER_BIN);
    if (existsSync(legacyAppBin)) {
      readings.push(await serverReading(
        `GitPulse.app (legacy bundled ${LEGACY_SERVER_BIN})`,
        legacyAppBin,
        `no ${legacyApp}`,
        timeoutMs,
        { allowLegacyManifestUri: true },
      ));
    }
    const legacyLabsApp = env.WAYLODE_LEGACY_LABS_APP ?? env.GITPULSE_LABS_APP ?? DEFAULT_LEGACY_LABS_APP;
    const legacyLabsBin = path.join(legacyLabsApp, "Contents", "MacOS", LEGACY_SERVER_BIN);
    if (existsSync(legacyLabsBin)) {
      readings.push(await serverReading(
        `GitPulse-Labs.app (legacy bundled ${LEGACY_SERVER_BIN})`,
        legacyLabsBin,
        `no ${legacyLabsApp}`,
        timeoutMs,
        { allowLegacyManifestUri: true },
      ));
    }
  }
  const manviNamed = env.WAYLODE_MANVI_ROOT ?? env.GITPULSE_MANVI_ROOT;
  const manvi = checkout("Manvi", manviNamed);
  readings.push(pinReading("Manvi pin (scripts/module-pins.txt)", devcouncil, head, manvi, path.join("scripts", "module-pins.txt"), manviPin));
  readings.push(pinReading("Jarvis pin (upstream.lock.json)", devcouncil, head, checkout("Jarvis", env.WAYLODE_JARVIS_ROOT ?? env.GITPULSE_JARVIS_ROOT), "upstream.lock.json", jarvisPin));

  const rows = readings.map((reading) => judge(owner, reading));
  rows.push(sharedContractsManifestRow());
  rows.push(sharedContractsToolsRow());
  rows.push(manifestFormatsRow(devcouncil, REPO_ROOT));
  rows.push(...sharedContractRows({ DevCouncil: devcouncil, Manvi: manvi, GitPulse: REPO_ROOT }));
  rows.push(contractRow("Waylode copy of DevCouncil's sidecar manifest golden fixture", path.join(REPO_ROOT, SIDECAR_MANIFEST_GOLDEN), devcouncil, SIDECAR_MANIFEST_GOLDEN));
  rows.push(...pinnedContractRows({ gitpulseRoot: REPO_ROOT, devcouncilRoot: devcouncil, manviRoot: manvi, sourceOnly, manviNamed }));
  rows.push(localChecksumsRow(REPO_ROOT));
  const vendoredRev = vendoredDevmapRev();
  rows.push(toolNamesRowAt(devcouncil, vendoredRev));
  rows.push(devmapInputSchemasRow({
    reader: "Waylode devmap_* input schemas (vs vendored contracts/devmap.mcp.schema.json)",
    snapshotPath: path.join(REPO_ROOT, WAYLODE_SCHEMA_SNAPSHOT),
    contractPath: path.join(REPO_ROOT, VENDORED_DEVMAP_SCHEMA),
    allowVendoredAffectedTestsTargetsMaxItems: true,
  }));
  const devcouncilHead = vendoredRev === null
    ? null
    : (() => {
        const res = spawnSync("git", ["rev-parse", "HEAD"], { cwd: devcouncil, encoding: "utf8", timeout: 10_000 });
        return res.status === 0 ? String(res.stdout).trim() : null;
      })();
  rows.push(devmapInputSchemasRow({
    reader: "Waylode devmap_* input schemas (vs DevCouncil backend/contracts/devmap.mcp.schema.json)",
    snapshotPath: path.join(REPO_ROOT, WAYLODE_SCHEMA_SNAPSHOT),
    contractPath: path.join(devcouncil, CANONICAL_DEVMAP_SCHEMA),
    allowVendoredAffectedTestsTargetsMaxItems: vendoredRev !== null && devcouncilHead === vendoredRev,
  }));
  return { owner, ownerError: null, devcouncil, rows };
}

export function usage() {
  return formatUsage({
    name: "check-schema-parity",
    summary: "Ask every installed reader which DevCouncil schemas it reads, and compare them with what DevCouncil writes.",
    flags: [
      { flag: "--source-only", description: "Check only source trees, v1.json manifest, pins, and contracts (skip installed-binary probes; safe for hosted CI)" },
      { flag: "--app <path>", description: "The Waylode.app bundle to ask (default /Applications/Waylode.app)" },
      { flag: "--timeout <ms>", description: `Per-server handshake budget (default ${DEFAULT_TIMEOUT_MS})` },
      { flag: "--json", description: "Machine-readable result" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 every present reader matches · 1 stale, unverifiable, or owner unreadable · 2 usage",
  });
}

/**
 * @param {string[]} argv
 * @returns {{ app: string, timeoutMs: number, json: boolean, sourceOnly: boolean } | { error: string }}
 */
export function parseArgs(argv) {
  let app = "/Applications/Waylode.app";
  let timeoutMs = DEFAULT_TIMEOUT_MS;
  let json = false;
  let sourceOnly = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--json") json = true;
    else if (arg === "--source-only") sourceOnly = true;
    else if (arg === "--app" && argv[i + 1]) app = argv[++i];
    else if (arg === "--timeout" && argv[i + 1]) {
      timeoutMs = Number(argv[++i]);
      if (!Number.isSafeInteger(timeoutMs) || timeoutMs <= 0) return { error: "--timeout takes a positive whole number of milliseconds" };
    } else return { error: `unknown option ${JSON.stringify(arg)}` };
  }
  return { app, timeoutMs, json, sourceOnly };
}

/** @param {string[]} argv */
export async function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  const args = parseArgs(argv);
  if ("error" in args) {
    console.error(`FAIL: ${args.error}\n`);
    console.error(usage());
    return 2;
  }
  return failOnGitBound(() => report(args));
}

/** @param {{ app: string, timeoutMs: number, json: boolean }} args */
async function report(args) {
  const result = await collect(args);
  if (result.owner === null) {
    if (args.json) console.log(JSON.stringify({ ok: false, error: result.ownerError, rows: [] }));
    else console.error(`FAIL: ${result.ownerError}`);
    return 1;
  }
  const { ok, summary } = summarize(result.rows);
  if (args.json) {
    console.log(JSON.stringify({ ok, owner: result.owner, devcouncil: result.devcouncil, rows: result.rows, summary }));
    return ok ? 0 : 1;
  }
  const owner = ALL_KEYS.map((key) => `${SCHEMAS[key].label} ${result.owner?.[key]}`).join(", ");
  console.log(`DevCouncil writes ${owner} (${result.devcouncil})\n`);
  const width = Math.max(...result.rows.map((row) => row.reader.length));
  for (const row of result.rows) {
    console.log(`  ${row.reader.padEnd(width)}  ${row.verdict.padEnd(12)}  ${row.detail}`);
  }
  console.log(`\n${summary}`);
  return ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main();
}
