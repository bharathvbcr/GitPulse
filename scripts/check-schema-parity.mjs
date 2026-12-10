#!/usr/bin/env node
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
 * - GitPulse serves 12 `devmap_*` tools through gitpulse-mcp without vendoring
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
 * Only `match` and `absent` pass. A row that could not be checked never
 * reads as one that matched, and the summary names absent rows rather than
 * folding them into a pass. `MIN_READER_SCHEMA_VERSION` is the oldest store
 * the writer still opens; it is not a tolerance for an old reader. A reader
 * below `CURRENT_SCHEMA_VERSION` is stale.
 *
 * Exit: 0 every present reader matches · 1 a reader is stale or unverifiable,
 * or the owner could not be read · 2 usage.
 */
import { spawn, spawnSync } from "node:child_process";
import { existsSync, readFileSync, realpathSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";
import { readCliSchema } from "./check-vendor-schema.mjs";
import { DEFAULT_TIMEOUT_MS, SERVER_BIN, probeServer, resolveOnPath } from "./check-mcp-install.mjs";
import { failOnGitBound, findSibling } from "./vendor-crates.mjs";

const LEGACY_SERVER_BIN = "gitpulse-mcp";
const DEFAULT_LEGACY_APP = "/Applications/GitPulse.app";
const DEFAULT_LEGACY_LABS_APP = "/Users/Shared/GitPulse-Labs/GitPulse-Labs.app";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * @typedef {{ binary: string, kind: string, field: string }} ProbeSpec
 * @typedef {{ label: string, constant: string, file: string, manifestPath: readonly string[], probe?: ProbeSpec }} SchemaSpec
 * @typedef {Record<string, SchemaSpec>} SchemaRegistry
 * @typedef {string} SchemaKey
 * @typedef {Record<string, number | undefined>} Schemas
 * @typedef {"match" | "stale" | "unverifiable" | "absent"} Verdict
 * @typedef {{ reader: string, keys: SchemaKey[], schemas?: Schemas, error?: string, absent?: string, note?: string }} Reading
 * @typedef {{ reader: string, verdict: Verdict, detail: string }} Row
 */

/**
 * Fallback schema inventory for historical DevCouncil checkouts or test
 * fixtures that predate `protocols/schema-versions/v1.json`'s `components`
 * registry. Live runs load the full inventory dynamically via
 * `loadSchemaRegistry(devcouncil)`.
 */
export const SCHEMAS = Object.freeze({
  store: Object.freeze({
    label: "devmap store",
    constant: "CURRENT_SCHEMA_VERSION",
    file: "devmap-store/src/schema.rs",
    manifestPath: Object.freeze(["devmap_store", "current_schema_version"]),
    probe: Object.freeze({ binary: "devmap", kind: "devmap", field: "expected" }),
  }),
  dcStore: Object.freeze({
    label: "dc-store",
    constant: "SCHEMA_VERSION",
    file: "dc-store/src/lib.rs",
    manifestPath: Object.freeze(["dc_store", "schema_version"]),
    probe: Object.freeze({ binary: "dcstore", kind: "json_version", field: "schema_version" }),
  }),
  workbench: Object.freeze({
    label: "workbench",
    constant: "WORKBENCH_SCHEMA",
    file: "dc-store/src/workbench/mod.rs",
    manifestPath: Object.freeze(["dc_store", "workbench_schema"]),
    probe: Object.freeze({ binary: "dcstore", kind: "json_version", field: "workbench_schema" }),
  }),
  extract: Object.freeze({
    label: "devmap-extract",
    constant: "EXTRACTION_SCHEMA_VERSION",
    file: "devmap-extract/src/cache.rs",
    manifestPath: Object.freeze(["devmap_formats", "extraction_schema_version"]),
    probe: Object.freeze({ binary: "devmap", kind: "devmap", field: "extract" }),
  }),
  lease: Object.freeze({
    label: "stack lease",
    constant: "STACK_FORMAT_VERSION",
    file: "devmap-query/src/stacked.rs",
    manifestPath: Object.freeze(["devmap_formats", "stack_lease_format"]),
    probe: Object.freeze({ binary: "devmap", kind: "devmap", field: "lease" }),
  }),
});

const OWNER_PREFIX = "rust";
const VENDORED_PREFIX = path.join("src-tauri", "vendored");
const SERVER_KEYS = /** @type {SchemaKey[]} */ (["store", "dcStore", "workbench", "extract", "lease"]);

/**
 * Builds a schema registry from a parsed `protocols/schema-versions/v1.json`
 * document. Falls back to `SCHEMAS` when the document predates the additive
 * `components` section.
 *
 * @param {any} doc
 * @returns {SchemaRegistry}
 */
export function parseSchemaManifest(doc) {
  const components = doc?.components;
  if (!components || typeof components !== "object" || Array.isArray(components)) {
    return SCHEMAS;
  }
  /** @type {SchemaRegistry} */
  const registry = {};
  for (const [key, raw] of Object.entries(components)) {
    if (!raw || typeof raw !== "object") continue;
    const { label, constant, file, manifest_path: manifestPath, probe } = /** @type {any} */ (raw);
    if (
      typeof label !== "string" || label.length === 0
      || typeof constant !== "string" || constant.length === 0
      || typeof file !== "string" || file.length === 0
      || !Array.isArray(manifestPath) || manifestPath.length === 0
      || !manifestPath.every((s) => typeof s === "string" && s.length > 0)
    ) {
      continue;
    }
    /** @type {SchemaSpec} */
    const spec = { label, constant, file, manifestPath: Object.freeze([...manifestPath]) };
    if (
      probe && typeof probe === "object"
      && typeof probe.binary === "string" && probe.binary.length > 0
      && typeof probe.kind === "string" && probe.kind.length > 0
      && typeof probe.field === "string" && probe.field.length > 0
    ) {
      spec.probe = Object.freeze({ binary: probe.binary, kind: probe.kind, field: probe.field });
    }
    registry[key] = Object.freeze(spec);
  }
  return Object.keys(registry).length > 0 ? Object.freeze(registry) : SCHEMAS;
}

/**
 * Loads the schema registry from `<devcouncil>/protocols/schema-versions/v1.json`,
 * falling back to `SCHEMAS` for older checkouts without `components`.
 *
 * @param {string} devcouncil
 * @returns {SchemaRegistry}
 */
export function loadSchemaRegistry(devcouncil) {
  const file = path.join(devcouncil, "protocols", "schema-versions", "v1.json");
  if (!existsSync(file)) return SCHEMAS;
  try {
    return parseSchemaManifest(JSON.parse(readFileSync(file, "utf8")));
  } catch {
    return SCHEMAS;
  }
}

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
 * @param {SchemaRegistry} [registry]
 * @returns {Record<string, number>}
 */
export function readSchemas(read, registry = SCHEMAS) {
  /** @type {Record<string, number>} */
  const out = {};
  for (const [key, { constant, file }] of Object.entries(registry)) {
    const value = rustConstant(read(file), constant);
    if (value === null) throw new Error(`${constant} not found in ${file}`);
    out[key] = value;
  }
  return out;
}

/**
 * @param {string} root a checkout whose crates live under `prefix`
 * @param {string} prefix
 * @param {SchemaRegistry} [registry]
 */
function schemasInTree(root, prefix, registry = SCHEMAS) {
  return readSchemas((file) => readFileSync(path.join(root, prefix, file), "utf8"), registry);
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
 * @param {SchemaRegistry} [registry]
 * @returns {Schemas}
 */
export function schemasAt(devcouncil, rev, run = spawnSync, registry = SCHEMAS) {
  const exists = run("git", ["cat-file", "-e", `${rev}^{commit}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
  if (exists.error || exists.status !== 0) {
    throw new Error(`DevCouncil has no commit ${rev} here; fetch it to check this pin`);
  }
  /** @type {Schemas} */
  const out = {};
  for (const [key, { constant, file }] of Object.entries(registry)) {
    const shown = run("git", ["show", `${rev}:${OWNER_PREFIX}/${file}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
    if (shown.error) throw new Error(`git show ${rev}:${OWNER_PREFIX}/${file} failed: ${shown.error.message}`);
    // A nonzero exit here means the path does not exist at that commit.
    const value = shown.status === 0 ? rustConstant(String(shown.stdout), constant) : null;
    if (value !== null) out[key] = value;
  }
  return out;
}

export const TOOL_NAMES_READER = "Waylode devmap tools (vs devmap-serve TOOL_NAMES)";
export const ENVELOPE_PARITY_READER = "Waylode MCP envelope (vs devmap-serve budgeted_envelope)";
export const STATUS_PARITY_READER = "Waylode MCP status readiness (vs devmap-serve status)";
export const GUIDED_TOOLS_READER = "Waylode guided devmap_* tools & impact layers";
export const TOOL_SCHEMAS_READER = "Waylode devmap tool schemas & status (vs devmap-serve)";
export const LIVE_TOOLS_LIST_READER = "Live tools/list (waylode-mcp vs devmap mcp)";
const UPSTREAM_TOOLS_FILE = "devmap-serve/src/mcp.rs";
const UPSTREAM_PROTOCOL_FILE = "devmap-serve/src/protocol.rs";
const GITPULSE_TOOLS_FILE = path.join("src-tauri", "src", "mcp", "devmap_parity.rs");
const GUIDED_DOC_FILES = [
  path.join(".agents", "skills", "devmap", "SKILL.md"),
  "AGENTS.md",
];

export const SHARED_ENVELOPE_KEYS = Object.freeze([
  "source_freshness",
  "items",
  "shown",
  "hidden",
  "total",
  "truncated",
  "walk_incomplete",
  "note",
]);

export const SHARED_STATUS_KEYS = Object.freeze([
  "source_freshness",
  "query_ready",
  "schema_outdated",
  "rebuild_required",
  "degraded_reason",
]);

/**
 * Finds the matching `}` for the `{` at `openIndex` in comment-blanked Rust
 * source, skipping string literals so braces inside descriptions are ignored.
 *
 * @param {string} code
 * @param {number} openIndex
 * @returns {number} index of matching `}`, or -1
 */
function findMatchingBrace(code, openIndex) {
  let depth = 0;
  for (let i = openIndex; i < code.length; i++) {
    const ch = code[i];
    if (ch === '"') {
      i++;
      while (i < code.length && code[i] !== '"') {
        if (code[i] === "\\") i++;
        i++;
      }
      continue;
    }
    if (ch === "{") depth++;
    else if (ch === "}") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

/**
 * Extracts top-level property names and their normalized JSON Schema `"type"`
 * from a Rust `json!({ ... "properties": { ... } ... })` block following
 * `anchor`.
 *
 * @param {string} source
 * @param {RegExp} anchor
 * @returns {Record<string, string> | null}
 */
export function extractSchemaProperties(source, anchor) {
  const code = withoutComments(source);
  const startMatch = anchor.exec(code);
  if (startMatch === null) return null;
  const propsMatch = /"properties"\s*:\s*\{/.exec(code.slice(startMatch.index));
  if (propsMatch === null) return null;
  const openBrace = startMatch.index + propsMatch.index + propsMatch[0].length - 1;
  const closeBrace = findMatchingBrace(code, openBrace);
  if (closeBrace === -1) return null;

  const body = code.slice(openBrace + 1, closeBrace);
  /** @type {Record<string, string>} */
  const out = {};
  let i = 0;
  while (i < body.length) {
    while (i < body.length && /[\s,]/.test(body[i])) i++;
    if (i >= body.length) break;
    const keyMatch = /^"([^"]+)"\s*:\s*\{/.exec(body.slice(i));
    if (keyMatch === null) {
      i++;
      continue;
    }
    const key = keyMatch[1];
    const propOpen = i + keyMatch[0].length - 1;
    const propClose = findMatchingBrace(body, propOpen);
    if (propClose === -1) return null;
    const propBody = body.slice(propOpen + 1, propClose);
    const single = /"type"\s*:\s*"([^"]+)"/.exec(propBody);
    const union = /"type"\s*:\s*\[([^\]]+)\]/.exec(propBody);
    if (single !== null) {
      out[key] = single[1];
    } else if (union !== null) {
      const types = [...union[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]).sort();
      if (types.length > 0) out[key] = types.join("|");
    }
    i = propClose + 1;
  }
  return Object.keys(out).length > 0 ? out : null;
}

/** @param {string} source */
export function waylodeEnvelopeProperties(source) {
  return extractSchemaProperties(source, /\bfn\s+envelope_schema\b/);
}

/** @param {string} source */
export function upstreamEnvelopeProperties(source) {
  return extractSchemaProperties(source, /\bfn\s+budgeted_envelope\b/);
}

/** @param {string} source */
export function waylodeStatusProperties(source) {
  return extractSchemaProperties(source, /\bfn\s+status_output_schema\b/);
}

/** @param {string} source */
export function upstreamStatusProperties(source) {
  return extractSchemaProperties(source, /"status"\s*=>\s*json!\s*\(\s*\{/);
}

/**
 * Compares required shared schema properties and types between Waylode and
 * DevCouncil's `devmap-serve`.
 *
 * @param {string} reader
 * @param {readonly string[]} keys
 * @param {Record<string, string> | null} waylode
 * @param {Record<string, string> | null} upstream
 * @returns {Row}
 */
export function schemaPropertiesParityRow(reader, keys, waylode, upstream) {
  if (waylode === null) {
    return { reader, verdict: "unverifiable", detail: `Waylode schema properties unreadable in ${GITPULSE_TOOLS_FILE}` };
  }
  if (upstream === null) {
    return { reader, verdict: "unverifiable", detail: `upstream schema properties unreadable in ${UPSTREAM_TOOLS_FILE}` };
  }
  /** @type {string[]} */
  const diffs = [];
  for (const key of keys) {
    const w = waylode[key];
    const u = upstream[key];
    if (w === undefined && u === undefined) {
      diffs.push(`${key} missing in both`);
    } else if (w === undefined) {
      diffs.push(`${key} missing in waylode-mcp (devmap-serve has ${u})`);
    } else if (u === undefined) {
      diffs.push(`${key} missing in devmap-serve (waylode-mcp has ${w})`);
    } else if (w !== u) {
      diffs.push(`${key}: waylode-mcp=${w} vs devmap-serve=${u}`);
    }
  }
  if (diffs.length > 0) {
    return { reader, verdict: "stale", detail: diffs.join("; ") };
  }
  return { reader, verdict: "match", detail: `${keys.length} shared properties match (${keys.join(", ")})` };
}

/**
 * @param {Record<string, string> | null} waylode
 * @param {Record<string, string> | null} upstream
 * @returns {Row}
 */
export function envelopeParityRow(waylode, upstream) {
  return schemaPropertiesParityRow(ENVELOPE_PARITY_READER, SHARED_ENVELOPE_KEYS, waylode, upstream);
}

/**
 * @param {Record<string, string> | null} waylode
 * @param {Record<string, string> | null} upstream
 * @returns {Row}
 */
export function statusParityRow(waylode, upstream) {
  return schemaPropertiesParityRow(STATUS_PARITY_READER, SHARED_STATUS_KEYS, waylode, upstream);
}

/**
 * Reads Waylode's `devmap_parity.rs` and DevCouncil's `devmap-serve/src/mcp.rs`
 * from disk and returns the envelope and status readiness parity rows.
 *
 * @param {string} devcouncil
 * @returns {[Row, Row]}
 */
export function mcpContractParityRowsIn(devcouncil) {
  /** @type {string | null} */
  let waylodeSrc = null;
  /** @type {string | null} */
  let upstreamSrc = null;
  try {
    waylodeSrc = readFileSync(path.join(REPO_ROOT, GITPULSE_TOOLS_FILE), "utf8");
  } catch {
    // reported as unverifiable
  }
  try {
    upstreamSrc = readFileSync(path.join(devcouncil, OWNER_PREFIX, UPSTREAM_TOOLS_FILE), "utf8");
  } catch {
    // reported as unverifiable
  }
  return [
    envelopeParityRow(
      waylodeSrc === null ? null : waylodeEnvelopeProperties(waylodeSrc),
      upstreamSrc === null ? null : upstreamEnvelopeProperties(upstreamSrc),
    ),
    statusParityRow(
      waylodeSrc === null ? null : waylodeStatusProperties(waylodeSrc),
      upstreamSrc === null ? null : upstreamStatusProperties(upstreamSrc),
    ),
  ];
}
const GITPULSE_CODEINTEL_FILE = path.join("src-tauri", "src", "codeintel", "mod.rs");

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
  const end = code.indexOf("]", start);
  if (end === -1) return null;
  const names = [...code.slice(start, end).matchAll(entry)].map((m) => m[1]);
  return names.length > 0 ? names : null;
}

/**
 * The tool names devmap-serve publishes, from its `TOOLS` table of
 * `("devmap_x", "cli_name")` pairs (`TOOL_NAMES` is built from it).
 *
 * @param {string} source
 * @returns {string[] | null}
 */
export function upstreamToolNames(source) {
  return rustListNames(source, /\bconst\s+TOOLS\b[^=]*=\s*&\[/, /\(\s*"([^"]+)"/g);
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
    return { reader, verdict: "stale", detail: `${missing.join(", ")} not in devmap-serve TOOL_NAMES; GitPulse serves a tool upstream does not` };
  }
  return { reader, verdict: "match", detail: `${gitpulse.length} of upstream's ${upstream.names.length} tools` };
}

/**
 * The tool-list row for a DevCouncil checkout: GitPulse's names against
 * devmap-serve's at `rev`, read from DevCouncil's object store.
 *
 * @param {string} devcouncil
 * @param {string | null} rev the DevCouncil commit GitPulse vendored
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
  const shown = run("git", ["show", `${rev}:${OWNER_PREFIX}/${UPSTREAM_TOOLS_FILE}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
  if (shown.error || shown.status !== 0) {
    return toolNamesRow(ours, { error: `git show ${rev}:${OWNER_PREFIX}/${UPSTREAM_TOOLS_FILE} failed: ${(shown.error?.message || String(shown.stderr)).trim()}` });
  }
  const names = upstreamToolNames(String(shown.stdout));
  return toolNamesRow(ours, names === null ? { error: `no TOOLS table in ${UPSTREAM_TOOLS_FILE} at ${rev.slice(0, 8)}` } : { names });
}

/**
 * Extract unique `devmap_<name>` MCP tool references from a Markdown guide or
 * skill file, excluding any line explicitly marked `standalone-only`.
 *
 * @param {string} markdown
 * @returns {string[]}
 */
export function citedDevmapTools(markdown) {
  /** @type {Set<string>} */
  const cited = new Set();
  for (const line of markdown.split(/\r?\n/)) {
    if (/\bstandalone-only\b/i.test(line)) continue;
    for (const match of line.matchAll(/\b(devmap_[a-z][a-z0-9_]*)\b/g)) {
      cited.add(match[1]);
    }
  }
  return [...cited].sort();
}

/**
 * Whether `ImpactArgs` in `devmap_parity.rs` declares the `layers` parameter.
 *
 * @param {string} source
 * @returns {boolean}
 */
export function impactHasLayers(source) {
  const code = withoutComments(source);
  const open = /\bstruct\s+ImpactArgs\s*\{/.exec(code);
  if (open === null) return false;
  const start = open.index + open[0].length;
  const end = code.indexOf("}", start);
  if (end === -1) return false;
  return /\blayers\s*:/.test(code.slice(start, end));
}

/**
 * Verify that every `devmap_*` tool cited in guided docs/skills (unless marked
 * `standalone-only`) is served by `waylode-mcp`, and that `devmap_impact`
 * exposes `layers`.
 *
 * @param {string | null} gitpulseSource
 * @param {Array<{ label: string, text: string | null }>} docs
 * @returns {Row}
 */
export function guidedToolsRow(gitpulseSource, docs) {
  const reader = GUIDED_TOOLS_READER;
  if (gitpulseSource === null) {
    return { reader, verdict: "unverifiable", detail: `unreadable ${GITPULSE_TOOLS_FILE}` };
  }
  const ours = gitpulseToolNames(gitpulseSource);
  if (ours === null) {
    return { reader, verdict: "unverifiable", detail: `no tool list in ${GITPULSE_TOOLS_FILE}` };
  }
  const unreadable = docs.filter((d) => d.text === null).map((d) => d.label);
  if (unreadable.length > 0) {
    return { reader, verdict: "unverifiable", detail: `unreadable guided docs: ${unreadable.join(", ")}` };
  }
  const served = new Set(ours);
  /** @type {string[]} */
  const problems = [];
  /** @type {Set<string>} */
  const allCited = new Set();
  for (const doc of docs) {
    const cited = citedDevmapTools(/** @type {string} */ (doc.text));
    for (const name of cited) {
      allCited.add(name);
      if (!served.has(name)) {
        problems.push(`${name} (cited in ${doc.label}) is not in waylode-mcp TOOL_NAMES`);
      }
    }
  }
  if (!impactHasLayers(gitpulseSource)) {
    problems.push("devmap_impact ImpactArgs does not expose layers");
  }
  if (problems.length > 0) {
    return { reader, verdict: "stale", detail: problems.join("; ") };
  }
  return {
    reader,
    verdict: "match",
    detail: `${allCited.size} guided tools served by waylode-mcp; devmap_impact exposes layers`,
  };
}

/**
 * Run {@link guidedToolsRow} against the repository's `devmap_parity.rs`,
 * `.agents/skills/devmap/SKILL.md`, and `AGENTS.md`.
 *
 * @param {string} [repoRoot]
 * @returns {Row}
 */
export function guidedToolsRowInRepo(repoRoot = REPO_ROOT) {
  /** @type {string | null} */
  let gitpulseSource = null;
  try {
    gitpulseSource = readFileSync(path.join(repoRoot, GITPULSE_TOOLS_FILE), "utf8");
  } catch {
    // reported as unverifiable
  }
  const docs = GUIDED_DOC_FILES.map((rel) => {
    try {
      return { label: rel, text: readFileSync(path.join(repoRoot, rel), "utf8") };
    } catch {
      return { label: rel, text: null };
    }
  });
  return guidedToolsRow(gitpulseSource, docs);
}

/**
 * Extracts the slice from `openIdx` (which must point at `openChar`) through
 * its matching `closeChar`, skipping string literals. Returns null if balanced
 * close is not found.
 *
 * @param {string} text
 * @param {number} openIdx
 * @param {string} openChar
 * @param {string} closeChar
 * @returns {{ body: string, end: number } | null}
 */
function extractBalanced(text, openIdx, openChar, closeChar) {
  if (text[openIdx] !== openChar) return null;
  let depth = 0;
  let i = openIdx;
  while (i < text.length) {
    const ch = text[i];
    if (ch === '"') {
      i++;
      while (i < text.length && text[i] !== '"') i += text[i] === "\\" ? 2 : 1;
      i++;
      continue;
    }
    if (ch === openChar) depth++;
    else if (ch === closeChar) {
      depth--;
      if (depth === 0) return { body: text.slice(openIdx + 1, i), end: i + 1 };
    }
    i++;
  }
  return null;
}

/**
 * Splits a comma-separated list of top-level entries (ignoring commas inside
 * `{}`, `[]`, `()`, or string literals).
 *
 * @param {string} text
 * @returns {string[]}
 */
function splitTopLevel(text) {
  /** @type {string[]} */
  const parts = [];
  let start = 0;
  let depth = 0;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === '"') {
      i++;
      while (i < text.length && text[i] !== '"') i += text[i] === "\\" ? 2 : 1;
      continue;
    }
    if (ch === "{" || ch === "[" || ch === "(") depth++;
    else if (ch === "}" || ch === "]" || ch === ")") depth--;
    else if (ch === "," && depth === 0) {
      const piece = text.slice(start, i).trim();
      if (piece) parts.push(piece);
      start = i + 1;
    }
  }
  const tail = text.slice(start).trim();
  if (tail) parts.push(tail);
  return parts;
}

/**
 * Known Rust numeric/boolean constants shared between DevCouncil and Waylode.
 *
 * @param {string} expr
 * @returns {number | boolean | undefined}
 */
function resolveRustScalar(expr) {
  const cleaned = expr.trim().replace(/\s+as\s+[a-z0-9_]+$/i, "").replace(/^(?:u64|i64|f64|f32|usize)::from\((.+)\)$/, "$1").trim();
  if (cleaned === "true") return true;
  if (cleaned === "false") return false;
  if (/^-?\d[\d_]*(?:\.\d[\d_]*)?$/.test(cleaned)) return Number(cleaned.replace(/_/g, ""));
  /** @type {Record<string, number>} */
  const known = {
    "devmap_query::MAX_TOKEN_BUDGET": 100_000,
    "MAX_TOKEN_BUDGET": 100_000,
    "BUDGET_MAX": 200_000,
    "devmap_query::Budget::EXPLORE": 8000,
    "devmap_query::ASK_DEFAULT_MIN_CONFIDENCE": 1.0,
    "devmap_query::PREVIEW_CALLER_MIN_CONFIDENCE": 0.5,
    "devmap_query::MAX_NEIGHBOR_TARGETS": 16,
    "crate::codeintel::MAX_NEIGHBOR_TARGETS": 16,
    "crate::protocol::MAX_EXPLORE_LIMIT": 100,
    "MCP_DEFAULT_WALK_DEPTH": 3,
    "u32::MAX": 4294967295,
  };
  return known[cleaned];
}

/**
 * @typedef {{ min?: number, max?: number, default?: number | boolean, enum?: string[], minItems?: number, maxItems?: number }} PropConstraint
 * @typedef {{ properties: string[], required: string[], constraints: Record<string, PropConstraint> }} StaticToolSchema
 */

/**
 * Parses top-level `"key": expr` pairs inside a `json!({ ... })` object body.
 *
 * @param {string} objBody
 * @returns {Array<[string, string]>}
 */
function parseJsonObjectEntries(objBody) {
  /** @type {Array<[string, string]>} */
  const entries = [];
  for (const part of splitTopLevel(objBody)) {
    const match = /^"([^"]+)"\s*:\s*([\s\S]+)$/.exec(part);
    if (match) entries.push([match[1], match[2].trim()]);
  }
  return entries;
}

/**
 * Extracts normalized bounds/defaults from an upstream property expression in
 * `devmap-serve/src/mcp.rs`.
 *
 * @param {string} expr
 * @returns {PropConstraint}
 */
function parseUpstreamPropConstraint(expr) {
  /** @type {PropConstraint} */
  const out = {};
  const trimmed = expr.trim();
  const budgetCall = /^(?:fan_out_)?budget_prop\(([^)]+)\)$/.exec(trimmed);
  if (budgetCall) {
    out.min = 1;
    out.max = 100_000;
    const def = resolveRustScalar(budgetCall[1]);
    if (typeof def === "number") out.default = def;
    return out;
  }
  const depthCall = /^depth_prop\(([^)]+)\)$/.exec(trimmed);
  if (depthCall) {
    out.min = 1;
    out.max = 64;
    const def = resolveRustScalar(depthCall[1]);
    if (typeof def === "number") out.default = def;
    return out;
  }
  if (/^confidence_prop\(\s*\)$/.test(trimmed)) {
    out.min = 0;
    out.max = 1;
    out.default = 0;
    return out;
  }
  const confDefault = /^confidence_prop_defaulting\(([\s\S]+)\)$/.exec(trimmed);
  if (confDefault) {
    out.min = 0;
    out.max = 1;
    const def = resolveRustScalar(confDefault[1]);
    if (typeof def === "number") out.default = def;
    return out;
  }
  if (/^rung_prop\(\s*\)$/.test(trimmed)) {
    out.enum = ["deterministic", "high", "speculative"];
    return out;
  }
  if (trimmed.startsWith("{")) {
    const balanced = extractBalanced(trimmed, 0, "{", "}");
    if (balanced) {
      for (const [k, v] of parseJsonObjectEntries(balanced.body)) {
        if (k === "minimum") {
          const n = resolveRustScalar(v);
          if (typeof n === "number") out.min = n;
        } else if (k === "maximum") {
          const n = resolveRustScalar(v);
          if (typeof n === "number") out.max = n;
        } else if (k === "default") {
          const d = resolveRustScalar(v);
          if (typeof d === "number" || typeof d === "boolean") out.default = d;
        } else if (k === "minItems") {
          const n = resolveRustScalar(v);
          if (typeof n === "number") out.minItems = n;
        } else if (k === "maxItems") {
          const n = resolveRustScalar(v);
          if (typeof n === "number") out.maxItems = n;
        } else if (k === "enum" && v.startsWith("[")) {
          const arr = extractBalanced(v, 0, "[", "]");
          if (arr) out.enum = [...arr.body.matchAll(/"([^"]+)"/g)].map((m) => m[1]);
        }
      }
    }
  }
  return out;
}

/**
 * Parses upstream `devmap-serve/src/mcp.rs` (`TOOLS` + `fn describe`) into per-tool
 * properties, required fields, and key bounds/defaults.
 *
 * @param {string} source
 * @returns {Record<string, StaticToolSchema> | null}
 */
export function upstreamToolSchemas(source) {
  const code = withoutComments(source);
  const toolsOpen = /\bconst\s+TOOLS\b[^=]*=\s*&\[/.exec(code);
  if (!toolsOpen) return null;
  const toolsBlock = extractBalanced(code, toolsOpen.index + toolsOpen[0].length - 1, "[", "]");
  if (!toolsBlock) return null;
  /** @type {Array<[string, string]>} */
  const toolPairs = [...toolsBlock.body.matchAll(/\(\s*"([^"]+)"\s*,\s*"([^"]+)"\s*\)/g)].map((m) => [m[1], m[2]]);
  if (toolPairs.length === 0) return null;

  const describeHead = /\bfn\s+describe\s*\(\s*cmd\s*:\s*&str\s*\)/.exec(code);
  if (!describeHead) return null;
  const braceIdx = code.indexOf("{", describeHead.index + describeHead[0].length);
  if (braceIdx === -1) return null;
  const describeBlock = extractBalanced(code, braceIdx, "{", "}");
  if (!describeBlock) return null;

  /** @type {Record<string, StaticToolSchema>} */
  const byTag = {};
  const armRe = /"([a-z0-9_]+)"\s*=>\s*\(/g;
  for (let m = armRe.exec(describeBlock.body); m !== null; m = armRe.exec(describeBlock.body)) {
    const tag = m[1];
    const tuple = extractBalanced(describeBlock.body, m.index + m[0].length - 1, "(", ")");
    if (!tuple) continue;
    const jsonMatch = /json!\s*\(\s*\{/.exec(tuple.body);
    if (!jsonMatch) continue;
    const objIdx = jsonMatch.index + jsonMatch[0].length - 1;
    const obj = extractBalanced(tuple.body, objIdx, "{", "}");
    if (!obj) continue;

    /** @type {string[]} */
    const properties = [];
    /** @type {string[]} */
    const required = [];
    /** @type {Record<string, PropConstraint>} */
    const constraints = {};

    for (const [key, val] of parseJsonObjectEntries(obj.body)) {
      if (key === "properties" && val.startsWith("{")) {
        const propsObj = extractBalanced(val, 0, "{", "}");
        if (!propsObj) continue;
        for (const [propName, propExpr] of parseJsonObjectEntries(propsObj.body)) {
          if (propName === "repo_path") continue;
          properties.push(propName);
          const c = parseUpstreamPropConstraint(propExpr);
          if (Object.keys(c).length > 0) constraints[propName] = c;
        }
      } else if (key === "required" && val.startsWith("[")) {
        const reqArr = extractBalanced(val, 0, "[", "]");
        if (!reqArr) continue;
        for (const rm of reqArr.body.matchAll(/"([^"]+)"/g)) {
          if (rm[1] !== "repo_path") required.push(rm[1]);
        }
      }
    }
    byTag[tag] = { properties: properties.sort(), required: required.sort(), constraints };
  }

  /** @type {Record<string, StaticToolSchema>} */
  const out = {};
  for (const [toolName, tag] of toolPairs) {
    if (byTag[tag]) out[toolName] = byTag[tag];
  }
  return Object.keys(out).length > 0 ? out : null;
}

/**
 * Extracts the top-level JSON keys emitted by `IpcCommand::Status` in
 * `devmap-serve/src/protocol.rs`.
 *
 * @param {string} source
 * @returns {string[] | null}
 */
export function upstreamStatusFields(source) {
  const code = withoutComments(source);
  const armRe = /IpcCommand::Status\s*=>\s*\{/g;
  for (let m = armRe.exec(code); m !== null; m = armRe.exec(code)) {
    const block = extractBalanced(code, m.index + m[0].length - 1, "{", "}");
    if (!block) continue;
    const jsonMatch = /json!\s*\(\s*\{/.exec(block.body);
    if (!jsonMatch) continue;
    const obj = extractBalanced(block.body, jsonMatch.index + jsonMatch[0].length - 1, "{", "}");
    if (!obj) continue;
    const keys = parseJsonObjectEntries(obj.body).map(([k]) => k);
    if (keys.length > 0) return keys;
  }
  return null;
}

/**
 * Extracts a `PropConstraint` from a `Spec::*` call expression in
 * `src-tauri/src/mcp/devmap_parity.rs`.
 *
 * @param {string} expr
 * @param {Record<string, PropConstraint>} helperSpecs
 * @param {Record<string, string[]>} stringLists
 * @returns {PropConstraint}
 */
function parseGitpulseSpecConstraint(expr, helperSpecs, stringLists) {
  const trimmed = expr.trim();
  const helperCall = /^([a-z0-9_]+)\(\s*\)$/.exec(trimmed);
  if (helperCall && helperSpecs[helperCall[1]]) return { ...helperSpecs[helperCall[1]] };

  const confDefault = /^confidence_spec_defaulting\(([\s\S]+)\)$/.exec(trimmed);
  if (confDefault) {
    /** @type {PropConstraint} */
    const out = { min: 0, max: 1 };
    const def = resolveRustScalar(confDefault[1]);
    if (typeof def === "number") out.default = def;
    return out;
  }

  const intDefault = /^Spec::int_default\(([\s\S]+)\)$/.exec(trimmed);
  if (intDefault) {
    const args = splitTopLevel(intDefault[1]);
    /** @type {PropConstraint} */
    const out = {};
    const min = args[1] !== undefined ? resolveRustScalar(args[1]) : undefined;
    const max = args[2] !== undefined ? resolveRustScalar(args[2]) : undefined;
    const def = args[3] !== undefined ? resolveRustScalar(args[3]) : undefined;
    if (typeof min === "number") out.min = min;
    if (typeof max === "number") out.max = max;
    if (typeof def === "number") out.default = def;
    return out;
  }

  const intSpec = /^Spec::int\(([\s\S]+)\)$/.exec(trimmed);
  if (intSpec) {
    const args = splitTopLevel(intSpec[1]);
    /** @type {PropConstraint} */
    const out = {};
    const min = args[1] !== undefined ? resolveRustScalar(args[1]) : undefined;
    const max = args[2] !== undefined ? resolveRustScalar(args[2]) : undefined;
    if (typeof min === "number") out.min = min;
    if (typeof max === "number") out.max = max;
    return out;
  }

  const numDefault = /^Spec::num_default\(([\s\S]+)\)$/.exec(trimmed);
  if (numDefault) {
    const args = splitTopLevel(numDefault[1]);
    /** @type {PropConstraint} */
    const out = {};
    const min = args[1] !== undefined ? resolveRustScalar(args[1]) : undefined;
    const max = args[2] !== undefined ? resolveRustScalar(args[2]) : undefined;
    const def = args[3] !== undefined ? resolveRustScalar(args[3]) : undefined;
    if (typeof min === "number") out.min = min;
    if (typeof max === "number") out.max = max;
    if (typeof def === "number") out.default = def;
    return out;
  }

  const flagDefault = /^Spec::flag_default\(([\s\S]+)\)$/.exec(trimmed);
  if (flagDefault) {
    const args = splitTopLevel(flagDefault[1]);
    const def = args[1] !== undefined ? resolveRustScalar(args[1]) : undefined;
    return typeof def === "boolean" ? { default: def } : {};
  }

  const oneOf = /^Spec::one_of\(([\s\S]+)\)$/.exec(trimmed);
  if (oneOf) {
    const args = splitTopLevel(oneOf[1]);
    const listExpr = args[1]?.trim() ?? "";
    if (stringLists[listExpr]) return { enum: [...stringLists[listExpr]] };
    const inline = /&\[([\s\S]+)\]/.exec(listExpr);
    if (inline) return { enum: [...inline[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]) };
  }

  const strArray = /^Spec::StrArray\s*\{([\s\S]+)\}$/.exec(trimmed);
  if (strArray) {
    /** @type {PropConstraint} */
    const out = {};
    for (const entry of splitTopLevel(strArray[1])) {
      const m = /^([a-z0-9_]+)\s*:\s*([\s\S]+)$/.exec(entry);
      if (!m) continue;
      if (m[1] === "min_items") {
        const n = resolveRustScalar(m[2]);
        if (typeof n === "number") out.minItems = n;
      } else if (m[1] === "max_items") {
        const n = resolveRustScalar(m[2]);
        if (typeof n === "number") out.maxItems = n;
      }
    }
    return out;
  }

  if (/^budget_spec\(\s*\)$/.test(trimmed)) return { min: 1, max: 200_000 };
  return {};
}

/**
 * Parses Waylode's `src-tauri/src/mcp/devmap_parity.rs` (`tool_args!` structs
 * and `tool_definitions()`) into per-tool properties, required fields, and key
 * bounds/defaults (excluding Waylode's shared `repo_path`).
 *
 * @param {string} source
 * @returns {Record<string, StaticToolSchema> | null}
 */
export function gitpulseToolSchemas(source) {
  const code = withoutComments(source);

  /** @type {Record<string, string[]>} */
  const stringLists = {};
  const listRe = /\bconst\s+([A-Z0-9_]+)\s*:\s*&\[&str\]\s*=\s*&\[/g;
  for (let m = listRe.exec(code); m !== null; m = listRe.exec(code)) {
    const block = extractBalanced(code, m.index + m[0].length - 1, "[", "]");
    if (block) stringLists[m[1]] = [...block.body.matchAll(/"([^"]+)"/g)].map((x) => x[1]);
  }

  /** @type {Record<string, PropConstraint>} */
  const helperSpecs = {};
  const fnRe = /\bfn\s+([a-z0-9_]+)\s*\(\s*\)\s*->\s*Spec\s*\{/g;
  for (let m = fnRe.exec(code); m !== null; m = fnRe.exec(code)) {
    const block = extractBalanced(code, m.index + m[0].length - 1, "{", "}");
    if (!block) continue;
    const c = parseGitpulseSpecConstraint(block.body.trim(), helperSpecs, stringLists);
    if (Object.keys(c).length > 0) helperSpecs[m[1]] = c;
  }

  /** @type {Record<string, StaticToolSchema>} */
  const structs = {
    RepoArgs: { properties: [], required: [], constraints: {} },
  };
  const macroRe = /\btool_args!\s*\{/g;
  for (let m = macroRe.exec(code); m !== null; m = macroRe.exec(code)) {
    const block = extractBalanced(code, m.index + m[0].length - 1, "{", "}");
    if (!block) continue;
    const structHead = /\bstruct\s+([A-Za-z0-9_]+)\s*\{/.exec(block.body);
    if (!structHead) continue;
    const fieldsBlock = extractBalanced(block.body, structHead.index + structHead[0].length - 1, "{", "}");
    if (!fieldsBlock) continue;

    /** @type {string[]} */
    const properties = [];
    /** @type {string[]} */
    const required = [];
    /** @type {Record<string, PropConstraint>} */
    const constraints = {};

    for (const entry of splitTopLevel(fieldsBlock.body)) {
      const fm = /^([a-z0-9_]+)\s*:\s*([^=]+?)\s*=\s*([\s\S]+)$/.exec(entry);
      if (!fm) continue;
      const [, fieldName, fieldType, specExpr] = fm;
      if (fieldName === "repo_path") continue;
      properties.push(fieldName);
      if (!fieldType.trim().startsWith("Option<")) required.push(fieldName);
      const c = parseGitpulseSpecConstraint(specExpr, helperSpecs, stringLists);
      if (Object.keys(c).length > 0) constraints[fieldName] = c;
    }
    structs[structHead[1]] = { properties: properties.sort(), required: required.sort(), constraints };
  }

  const defsHead = /\bfn\s+tool_definitions\s*\(\s*\)/.exec(code);
  if (!defsHead) return null;
  const defsBrace = code.indexOf("{", defsHead.index + defsHead[0].length);
  if (defsBrace === -1) return null;
  const defsBlock = extractBalanced(code, defsBrace, "{", "}");
  if (!defsBlock) return null;

  /** @type {Record<string, StaticToolSchema>} */
  const out = {};
  const toolRe = /\btool\s*\(/g;
  for (let m = toolRe.exec(defsBlock.body); m !== null; m = toolRe.exec(defsBlock.body)) {
    const call = extractBalanced(defsBlock.body, m.index + m[0].length - 1, "(", ")");
    if (!call) continue;
    const args = splitTopLevel(call.body);
    const nameMatch = /^"([^"]+)"$/.exec(args[0]?.trim() ?? "");
    const schemaMatch = /^([A-Za-z0-9_]+)::(?:properties|schema)\(\s*\)$/.exec(args[3]?.trim() ?? args[2]?.trim() ?? "");
    if (!nameMatch || !schemaMatch) continue;
    const structSchema = structs[schemaMatch[1]];
    if (structSchema) out[nameMatch[1]] = structSchema;
  }
  return Object.keys(out).length > 0 ? out : null;
}

/**
 * Extracts the top-level JSON keys emitted by `pub fn status_upstream` in
 * `src-tauri/src/codeintel/mod.rs`.
 *
 * @param {string} source
 * @returns {string[] | null}
 */
export function gitpulseStatusFields(source) {
  const code = withoutComments(source);
  const fnHead = /\bpub\s+fn\s+status_upstream\s*\(/.exec(code);
  if (!fnHead) return null;
  const braceIdx = code.indexOf("{", fnHead.index + fnHead[0].length);
  if (braceIdx === -1) return null;
  const block = extractBalanced(code, braceIdx, "{", "}");
  if (!block) return null;
  const jsonRe = /json!\s*\(\s*\{/g;
  for (let m = jsonRe.exec(block.body); m !== null; m = jsonRe.exec(block.body)) {
    const obj = extractBalanced(block.body, m.index + m[0].length - 1, "{", "}");
    if (!obj) continue;
    const keys = parseJsonObjectEntries(obj.body).map(([k]) => k);
    if (keys.includes("generation_id")) return keys;
  }
  return null;
}

/**
 * Compares two constraint objects (upstream vs Waylode) and returns a list of
 * human-readable drift descriptions.
 *
 * @param {string} toolName
 * @param {string} propName
 * @param {PropConstraint} upstream
 * @param {PropConstraint} ours
 * @returns {string[]}
 */
function diffConstraints(toolName, propName, upstream, ours) {
  /** @type {string[]} */
  const diffs = [];
  const prefix = `${toolName}.${propName}`;
  if (upstream.min !== undefined && ours.min !== upstream.min) {
    diffs.push(`${prefix} minimum ${ours.min ?? "unset"} != upstream ${upstream.min}`);
  }
  if (upstream.max !== undefined && ours.max !== upstream.max) {
    diffs.push(`${prefix} maximum ${ours.max ?? "unset"} != upstream ${upstream.max}`);
  }
  if (upstream.default !== undefined && ours.default !== upstream.default) {
    diffs.push(`${prefix} default ${JSON.stringify(ours.default ?? null)} != upstream ${JSON.stringify(upstream.default)}`);
  }
  if (upstream.minItems !== undefined && ours.minItems !== upstream.minItems) {
    diffs.push(`${prefix} minItems ${ours.minItems ?? "unset"} != upstream ${upstream.minItems}`);
  }
  if (upstream.maxItems !== undefined && ours.maxItems !== upstream.maxItems) {
    diffs.push(`${prefix} maxItems ${ours.maxItems ?? "unset"} != upstream ${upstream.maxItems}`);
  }
  if (upstream.enum !== undefined) {
    const oursEnum = ours.enum ? [...ours.enum].sort().join(",") : "";
    const upEnum = [...upstream.enum].sort().join(",");
    if (oursEnum !== upEnum) {
      diffs.push(`${prefix} enum [${oursEnum || "unset"}] != upstream [${upEnum}]`);
    }
  }
  return diffs;
}

/**
 * Compares Waylode's static devmap tool schemas and `devmap_status` response
 * fields against upstream `devmap-serve`.
 *
 * @param {{ tools: Record<string, StaticToolSchema> | null, statusFields: string[] | null }} gitpulse
 * @param {{ tools: Record<string, StaticToolSchema>, statusFields: string[] } | { error: string }} upstream
 * @returns {Row}
 */
export function toolSchemasRow(gitpulse, upstream) {
  const reader = TOOL_SCHEMAS_READER;
  if (gitpulse.tools === null) return { reader, verdict: "unverifiable", detail: `no tool schemas parsed from ${GITPULSE_TOOLS_FILE}` };
  if (gitpulse.statusFields === null) return { reader, verdict: "unverifiable", detail: `no status_upstream fields parsed from ${GITPULSE_CODEINTEL_FILE}` };
  if ("error" in upstream) return { reader, verdict: "unverifiable", detail: `upstream schemas unreadable: ${upstream.error}` };

  /** @type {string[]} */
  const diffs = [];
  const toolNames = Object.keys(gitpulse.tools).sort();
  for (const name of toolNames) {
    const ours = gitpulse.tools[name];
    const up = upstream.tools[name];
    if (!up) {
      diffs.push(`${name}: not in upstream describe()`);
      continue;
    }
    const upProps = new Set(up.properties);
    const ourProps = new Set(ours.properties);
    for (const p of up.properties) {
      if (!ourProps.has(p)) diffs.push(`${name}: missing property "${p}"`);
    }
    for (const p of ours.properties) {
      if (!upProps.has(p)) diffs.push(`${name}: extra property "${p}"`);
    }
    const upReq = up.required.join(",");
    const ourReq = ours.required.join(",");
    if (upReq !== ourReq) {
      diffs.push(`${name}: required [${ourReq}] != upstream [${upReq}]`);
    }
    for (const p of up.properties) {
      if (!ourProps.has(p)) continue;
      diffs.push(...diffConstraints(name, p, up.constraints[p] ?? {}, ours.constraints[p] ?? {}));
    }
  }

  const ourStatus = new Set(gitpulse.statusFields);
  const missingStatus = upstream.statusFields.filter((f) => !ourStatus.has(f));
  if (missingStatus.length > 0) {
    diffs.push(`devmap_status: missing upstream fields ${missingStatus.join(", ")}`);
  }

  if (diffs.length > 0) {
    return { reader, verdict: "stale", detail: diffs.join("; ") };
  }
  return {
    reader,
    verdict: "match",
    detail: `${toolNames.length} tool schemas and ${upstream.statusFields.length} status fields match devmap-serve`,
  };
}

/**
 * Static schema & status-field parity row for a DevCouncil checkout at `rev`.
 *
 * @param {string} devcouncil
 * @param {string | null} rev
 * @param {typeof spawnSync} [run]
 * @returns {Row}
 */
export function toolSchemasRowAt(devcouncil, rev, run = spawnSync) {
  /** @type {Record<string, StaticToolSchema> | null} */
  let ourTools = null;
  /** @type {string[] | null} */
  let ourStatus = null;
  try {
    ourTools = gitpulseToolSchemas(readFileSync(path.join(REPO_ROOT, GITPULSE_TOOLS_FILE), "utf8"));
  } catch {
    // handled as unverifiable by toolSchemasRow
  }
  try {
    ourStatus = gitpulseStatusFields(readFileSync(path.join(REPO_ROOT, GITPULSE_CODEINTEL_FILE), "utf8"));
  } catch {
    // handled as unverifiable by toolSchemasRow
  }
  if (rev === null) {
    return toolSchemasRow({ tools: ourTools, statusFields: ourStatus }, { error: "VENDOR.json names no DevCouncil commit for devmap-query" });
  }
  const mcpShown = run("git", ["show", `${rev}:${OWNER_PREFIX}/${UPSTREAM_TOOLS_FILE}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
  if (mcpShown.error || mcpShown.status !== 0) {
    return toolSchemasRow(
      { tools: ourTools, statusFields: ourStatus },
      { error: `git show ${rev}:${OWNER_PREFIX}/${UPSTREAM_TOOLS_FILE} failed: ${(mcpShown.error?.message || String(mcpShown.stderr)).trim()}` },
    );
  }
  const protoShown = run("git", ["show", `${rev}:${OWNER_PREFIX}/${UPSTREAM_PROTOCOL_FILE}`], { cwd: devcouncil, encoding: "utf8", timeout: 15_000 });
  if (protoShown.error || protoShown.status !== 0) {
    return toolSchemasRow(
      { tools: ourTools, statusFields: ourStatus },
      { error: `git show ${rev}:${OWNER_PREFIX}/${UPSTREAM_PROTOCOL_FILE} failed: ${(protoShown.error?.message || String(protoShown.stderr)).trim()}` },
    );
  }
  const upTools = upstreamToolSchemas(String(mcpShown.stdout));
  if (upTools === null) {
    return toolSchemasRow({ tools: ourTools, statusFields: ourStatus }, { error: `no describe() schemas in ${UPSTREAM_TOOLS_FILE} at ${rev.slice(0, 8)}` });
  }
  const upStatus = upstreamStatusFields(String(protoShown.stdout));
  if (upStatus === null) {
    return toolSchemasRow({ tools: ourTools, statusFields: ourStatus }, { error: `no IpcCommand::Status fields in ${UPSTREAM_PROTOCOL_FILE} at ${rev.slice(0, 8)}` });
  }
  return toolSchemasRow({ tools: ourTools, statusFields: ourStatus }, { tools: upTools, statusFields: upStatus });
}

/**
 * Spawns an MCP stdio server and returns its `tools/list` result keyed by tool name.
 *
 * @param {string} bin
 * @param {string[]} args
 * @param {number} timeoutMs
 * @returns {Promise<{ tools: Record<string, any> } | { error: string }>}
 */
export function probeToolsList(bin, args, timeoutMs = DEFAULT_TIMEOUT_MS) {
  return new Promise((resolve) => {
    let settled = false;
    let buf = "";
    let stderr = "";
    const child = spawn(bin, args, { stdio: ["pipe", "pipe", "pipe"] });

    /** @param {{ tools: Record<string, any> } | { error: string }} result */
    const finish = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try {
        child.kill();
      } catch {
        // already exited
      }
      resolve(result);
    };

    const timer = setTimeout(() => {
      finish({ error: `timed out after ${timeoutMs}ms waiting for tools/list` });
    }, timeoutMs);

    child.on("error", (err) => finish({ error: err.message }));
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      if (stderr.length < 4096) stderr += chunk;
    });
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      buf += chunk;
      let nl;
      while ((nl = buf.indexOf("\n")) >= 0) {
        const line = buf.slice(0, nl).trim();
        buf = buf.slice(nl + 1);
        if (!line.startsWith("{")) continue;
        let msg;
        try {
          msg = JSON.parse(line);
        } catch {
          continue;
        }
        if (msg?.id === 2) {
          if (msg.error) {
            finish({ error: `tools/list error: ${msg.error.message ?? JSON.stringify(msg.error)}` });
            return;
          }
          const list = msg?.result?.tools;
          if (!Array.isArray(list)) {
            finish({ error: "tools/list reply had no tools array" });
            return;
          }
          /** @type {Record<string, any>} */
          const tools = {};
          for (const t of list) {
            if (typeof t?.name === "string") tools[t.name] = t;
          }
          finish({ tools });
          return;
        }
      }
    });
    child.on("close", (code) => {
      if (!settled) {
        const detail = stderr.trim() ? `: ${stderr.trim()}` : "";
        finish({ error: `exited with code ${code ?? "null"} before tools/list reply${detail}` });
      }
    });

    const init = JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "initialize",
      params: { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "check-schema-parity", version: "1.0.0" } },
    });
    const initialized = JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" });
    const listReq = JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list", params: {} });
    child.stdin.write(`${init}\n${initialized}\n${listReq}\n`);
  });
}

/**
 * Compares live `tools/list` definitions for every `devmap_*` tool served by
 * `waylode-mcp` against `devmap mcp`.
 *
 * @param {Record<string, any>} waylodeTools
 * @param {Record<string, any>} devmapTools
 * @returns {string[]}
 */
export function compareLiveToolsList(waylodeTools, devmapTools) {
  /** @type {string[]} */
  const diffs = [];
  const shared = Object.keys(waylodeTools).filter((name) => name.startsWith("devmap_")).sort();
  if (shared.length === 0) {
    diffs.push("waylode-mcp published no devmap_* tools");
    return diffs;
  }
  for (const name of shared) {
    const ours = waylodeTools[name]?.inputSchema;
    const up = devmapTools[name]?.inputSchema;
    if (!up) {
      diffs.push(`${name}: absent from devmap mcp tools/list`);
      continue;
    }
    const ourProps = ours?.properties ?? {};
    const upProps = up?.properties ?? {};
    const ourKeys = Object.keys(ourProps).filter((k) => k !== "repo_path").sort();
    const upKeys = Object.keys(upProps).filter((k) => k !== "repo_path").sort();
    for (const k of upKeys) {
      if (!(k in ourProps)) diffs.push(`${name}: missing property "${k}"`);
    }
    for (const k of ourKeys) {
      if (!(k in upProps)) diffs.push(`${name}: extra property "${k}"`);
    }
    const ourReq = (Array.isArray(ours?.required) ? ours.required : []).filter((/** @type {string} */ k) => k !== "repo_path").sort().join(",");
    const upReq = (Array.isArray(up?.required) ? up.required : []).filter((/** @type {string} */ k) => k !== "repo_path").sort().join(",");
    if (ourReq !== upReq) {
      diffs.push(`${name}: required [${ourReq}] != devmap [${upReq}]`);
    }
    for (const k of upKeys) {
      if (!(k in ourProps)) continue;
      const op = ourProps[k] ?? {};
      const upP = upProps[k] ?? {};
      if (upP.type !== undefined && op.type !== upP.type) {
        diffs.push(`${name}.${k}: type ${JSON.stringify(op.type)} != devmap ${JSON.stringify(upP.type)}`);
      }
      if (upP.default !== undefined && op.default !== upP.default) {
        diffs.push(`${name}.${k}: default ${JSON.stringify(op.default)} != devmap ${JSON.stringify(upP.default)}`);
      }
      if (Array.isArray(upP.enum)) {
        const oe = Array.isArray(op.enum) ? [...op.enum].sort().join(",") : "";
        const ue = [...upP.enum].sort().join(",");
        if (oe !== ue) diffs.push(`${name}.${k}: enum [${oe || "unset"}] != devmap [${ue}]`);
      }
      for (const bound of ["minimum", "maximum", "minItems", "maxItems", "minLength", "maxLength"]) {
        if (upP[bound] !== undefined && op[bound] !== upP[bound]) {
          diffs.push(`${name}.${k}: ${bound} ${op[bound] ?? "unset"} != devmap ${upP[bound]}`);
        }
      }
    }
  }
  return diffs;
}

/**
 * Live `tools/list` comparison row when both `devmap` and `waylode-mcp` binaries
 * are installed. Reports `absent` when either binary is missing, `unverifiable`
 * when either server fails to answer, `stale` on any schema drift, and `match`
 * only when all shared `devmap_*` schemas agree.
 *
 * @param {string | null} devmapBin
 * @param {string | null} waylodeBin
 * @param {number} [timeoutMs]
 * @returns {Promise<Row>}
 */
export async function liveToolsListRow(devmapBin, waylodeBin, timeoutMs = DEFAULT_TIMEOUT_MS) {
  const reader = LIVE_TOOLS_LIST_READER;
  const hasDevmap = devmapBin !== null && existsSync(devmapBin);
  const hasWaylode = waylodeBin !== null && existsSync(waylodeBin);
  if (!hasDevmap && !hasWaylode) return { reader, verdict: "absent", detail: "neither devmap nor waylode-mcp on PATH" };
  if (!hasDevmap) return { reader, verdict: "absent", detail: "devmap not on PATH" };
  if (!hasWaylode) return { reader, verdict: "absent", detail: `${SERVER_BIN} not on PATH` };

  const [waylodeRes, devmapRes] = await Promise.all([
    probeToolsList(waylodeBin, [], timeoutMs),
    probeToolsList(devmapBin, ["mcp"], timeoutMs),
  ]);
  if ("error" in waylodeRes) return { reader, verdict: "unverifiable", detail: `${waylodeBin}: ${waylodeRes.error}` };
  if ("error" in devmapRes) return { reader, verdict: "unverifiable", detail: `${devmapBin} mcp: ${devmapRes.error}` };

  const diffs = compareLiveToolsList(waylodeRes.tools, devmapRes.tools);
  if (diffs.length > 0) return { reader, verdict: "stale", detail: diffs.join("; ") };
  const count = Object.keys(waylodeRes.tools).filter((n) => n.startsWith("devmap_")).length;
  return { reader, verdict: "match", detail: `${count} shared devmap_* tools match live tools/list` };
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
 * @param {Record<string, number>} owner
 * @param {Reading} reading
 * @param {SchemaRegistry} [registry]
 * @returns {Row}
 */
export function judge(owner, reading, registry = SCHEMAS) {
  const { reader } = reading;
  if (reading.absent) return { reader, verdict: "absent", detail: reading.absent };
  if (reading.error) return { reader, verdict: "unverifiable", detail: reading.error };
  const labelOf = (/** @type {SchemaKey} */ key) => (registry[key] ?? /** @type {SchemaRegistry} */ (SCHEMAS)[key])?.label ?? key;
  const schemas = reading.schemas ?? {};
  // A reading that is not a safe integer (NaN, a float) did not say; it is
  // never compared, so it cannot read as stale or as a match.
  const reported = (/** @type {SchemaKey} */ key) => Number.isSafeInteger(schemas[key]);
  const missing = reading.keys.filter((key) => !reported(key));
  const unreported = missing.length > 0 ? `does not report ${missing.map(labelOf).join(", ")}` : "";
  // A known mismatch outranks an unknown: a reader that is provably behind on
  // one schema is stale whatever it failed to say about another.
  const differs = reading.keys.filter((key) => reported(key) && schemas[key] !== owner[key]);
  if (differs.length > 0) {
    const why = [
      ...differs.map((key) => `${labelOf(key)} ${schemas[key]}, DevCouncil writes ${owner[key]}`),
      ...(unreported ? [unreported] : []),
    ].join("; ");
    return { reader, verdict: "stale", detail: reading.note ? `${why} (${reading.note})` : why };
  }
  if (missing.length > 0) {
    return { reader, verdict: "unverifiable", detail: reading.note ? `${unreported} (${reading.note})` : unreported };
  }
  const shown = reading.keys.map((key) => `${labelOf(key)} ${schemas[key]}`).join(", ");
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
 * @param {SchemaRegistry} [registry]
 * @returns {Reading}
 */
export function pinReading(reader, devcouncil, head, checkout, file, parse, registry = SCHEMAS) {
  const keys = Object.keys(registry);
  if (checkout === null) return { reader, keys, absent: "no checkout found" };
  const full = path.join(checkout, file);
  if (!existsSync(full)) return { reader, keys, error: `${full} is missing` };
  let rev;
  try {
    rev = parse(readFileSync(full, "utf8"));
  } catch (err) {
    return { reader, keys, error: `${file} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  if (rev === null) return { reader, keys, error: `${file} names no DevCouncil commit` };
  if (devcouncil === null) return { reader, keys, error: "no DevCouncil checkout to read the pin from" };
  try {
    const note = rev === head ? `pins DevCouncil HEAD ${rev.slice(0, 8)}` : `pins ${rev.slice(0, 8)}, DevCouncil HEAD is ${head.slice(0, 8)}`;
    return { reader, keys, schemas: schemasAt(devcouncil, rev, spawnSync, registry), note };
  } catch (err) {
    return { reader, keys, error: err instanceof Error ? err.message : String(err) };
  }
}

/** The contract Manvi owns and GitPulse copies, relative to either checkout. */
export const SERVE_CONTRACT = path.join("contracts", "serve.ops.schema.json");

/**
 * A copied contract against its owner's file, byte for byte. Unlike a schema
 * number, there is nothing to compare but the text, so any difference is
 * stale: the copy no longer describes what the owner speaks.
 *
 * @param {string} reader
 * @param {string} copy GitPulse's file
 * @param {string | null} ownerCheckout the owning app's checkout, or null when not found
 * @returns {Row}
 */
export function contractRow(reader, copy, ownerCheckout) {
  if (ownerCheckout === null) return { reader, verdict: "absent", detail: "no owner checkout found" };
  const owned = path.join(ownerCheckout, SERVE_CONTRACT);
  if (!existsSync(owned)) return { reader, verdict: "unverifiable", detail: `${owned} is missing` };
  if (!existsSync(copy)) return { reader, verdict: "unverifiable", detail: `${copy} is missing` };
  return readFileSync(copy, "utf8") === readFileSync(owned, "utf8")
    ? { reader, verdict: "match", detail: `identical to ${owned}` }
    : { reader, verdict: "stale", detail: `differs from ${owned}; copy Manvi's file over GitPulse's and update the Rust side to it` };
}

/**
 * Reads DevCouncil's `protocols/schema-versions/v1.json` manifest dynamically
 * using every entry registered in `components` (or the legacy 5-key fallback
 * for historical manifests without `components`).
 *
 * @param {string} devcouncil
 * @param {SchemaRegistry} [registry]
 * @returns {Reading}
 */
export function protocolManifestReading(devcouncil, registry) {
  const reader = "DevCouncil protocols/schema-versions/v1.json";
  const file = path.join(devcouncil, "protocols", "schema-versions", "v1.json");
  const fallbackKeys = Object.keys(registry ?? SCHEMAS);
  if (!existsSync(file)) return { reader, keys: fallbackKeys, absent: `${file} not present` };
  /** @type {any} */
  let doc;
  try {
    doc = JSON.parse(readFileSync(file, "utf8"));
  } catch (err) {
    return { reader, keys: fallbackKeys, error: `${file} is unreadable: ${err instanceof Error ? err.message : String(err)}` };
  }
  const effective = registry ?? parseSchemaManifest(doc);
  const keys = Object.keys(effective);
  /** @type {Schemas} */
  const schemas = {};
  const toInt = (/** @type {unknown} */ v) => {
    if (typeof v === "number" && Number.isSafeInteger(v) && v > 0) return v;
    if (typeof v === "string" && /^\d+$/.test(v)) return Number(v);
    return undefined;
  };
  for (const [key, spec] of Object.entries(effective)) {
    let cur = doc;
    for (const segment of spec.manifestPath) cur = cur?.[segment];
    const parsed = toInt(cur);
    if (parsed !== undefined) schemas[key] = parsed;
  }
  return { reader, keys, schemas };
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
  if (bin === null || !existsSync(bin)) return { reader, keys: SERVER_KEYS, absent };
  const probe = await probeServer(bin, timeoutMs, opts);
  if (probe.error !== null && probe.storeSchema === null) return { reader, keys: SERVER_KEYS, error: `${bin}: ${probe.error}` };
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
    ? { reader, keys: SERVER_KEYS, schemas, note: "the MCP server manifest does not name its stack lease format" }
    : { reader, keys: SERVER_KEYS, schemas };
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
 * Probes a JSON `--version` helper binary (`dcstore`, `dcverify`, `dcgrep`, ...)
 * for every schema field declared under its `probe` entries in the manifest.
 *
 * @param {string} binary
 * @param {Array<{ key: SchemaKey, field: string }>} entries
 * @param {(name: string) => string | null} [resolve]
 * @param {typeof spawnSync} [run]
 * @returns {Reading}
 */
export function jsonBinaryReading(binary, entries, resolve = resolveOnPath, run = spawnSync) {
  const reader = `${binary} (PATH)`;
  const keys = entries.map((entry) => entry.key);
  const bin = resolve(binary);
  if (bin === null) return { reader, keys, absent: "not on PATH" };
  const out = run(bin, ["--version"], { encoding: "utf8", timeout: 15_000 });
  if (out.error || out.status !== 0) {
    return {
      reader,
      keys,
      error: `${bin} --version failed: ${(out.stderr || out.error?.message || "").toString().trim()}`,
    };
  }
  let parsed;
  try {
    const line = String(out.stdout ?? "").trim().split("\n").pop() ?? "";
    parsed = JSON.parse(line);
  } catch {
    return { reader, keys, error: `${bin} --version is not JSON` };
  }
  /** @type {Schemas} */
  const schemas = {};
  for (const { key, field } of entries) {
    const value = parsed?.[field];
    if (typeof value === "number" && Number.isSafeInteger(value)) {
      schemas[key] = value;
    } else if (typeof value === "string" && /^\d+$/.test(value)) {
      const asNum = Number(value);
      if (Number.isSafeInteger(asNum)) schemas[key] = asNum;
    }
  }
  return { reader, keys, schemas };
}

/**
 * Builds one `Reading` per distinct binary declaring `probe.kind === "json_version"`
 * in `registry`.
 *
 * @param {SchemaRegistry} registry
 * @param {(name: string) => string | null} [resolve]
 * @param {typeof spawnSync} [run]
 * @returns {Reading[]}
 */
export function jsonBinaryReadings(registry, resolve = resolveOnPath, run = spawnSync) {
  /** @type {Map<string, Array<{ key: SchemaKey, field: string }>>} */
  const byBinary = new Map();
  for (const [key, spec] of Object.entries(registry)) {
    if (spec.probe?.kind !== "json_version") continue;
    const list = byBinary.get(spec.probe.binary) ?? [];
    list.push({ key, field: spec.probe.field });
    byBinary.set(spec.probe.binary, list);
  }
  return [...byBinary.entries()].map(([binary, entries]) => jsonBinaryReading(binary, entries, resolve, run));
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
 * @param {{ app: string, timeoutMs: number, env?: NodeJS.ProcessEnv }} options
 * @returns {Promise<{ owner: Record<string, number> | null, ownerError: string | null, devcouncil: string | null, registry: SchemaRegistry, rows: Row[] }>}
 */
export async function collect({ app, timeoutMs, env = process.env }) {
  const devcouncil = checkout("DevCouncil", env.WAYLODE_DEVCOUNCIL_ROOT ?? env.GITPULSE_DEVCOUNCIL_ROOT);
  if (devcouncil === null) {
    return { owner: null, ownerError: "no DevCouncil checkout (set WAYLODE_DEVCOUNCIL_ROOT or GITPULSE_DEVCOUNCIL_ROOT)", devcouncil, registry: SCHEMAS, rows: [] };
  }
  const registry = loadSchemaRegistry(devcouncil);
  /** @type {Record<string, number>} */
  let owner;
  try {
    owner = schemasInTree(devcouncil, OWNER_PREFIX, registry);
  } catch (err) {
    return { owner: null, ownerError: `DevCouncil's schema constants are unreadable: ${err instanceof Error ? err.message : String(err)}`, devcouncil, registry, rows: [] };
  }
  const head = headOf(devcouncil);

  /** @type {SchemaRegistry} */
  const vendoredRegistry = {};
  for (const [key, spec] of Object.entries(registry)) {
    const crateDir = spec.file.split("/")[0];
    if (crateDir && existsSync(path.join(REPO_ROOT, VENDORED_PREFIX, crateDir))) {
      vendoredRegistry[key] = spec;
    }
  }
  const vendoredKeys = Object.keys(vendoredRegistry);

  /** @type {Reading[]} */
  const readings = [];
  try {
    readings.push({ reader: "Waylode vendored crates", keys: vendoredKeys, schemas: schemasInTree(REPO_ROOT, VENDORED_PREFIX, vendoredRegistry) });
  } catch (err) {
    readings.push({ reader: "Waylode vendored crates", keys: vendoredKeys, error: err instanceof Error ? err.message : String(err) });
  }
  readings.push(protocolManifestReading(devcouncil, registry));
  readings.push(devmapReading());
  readings.push(...jsonBinaryReadings(registry));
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
  const manvi = checkout("Manvi", env.WAYLODE_MANVI_ROOT ?? env.GITPULSE_MANVI_ROOT);
  readings.push(pinReading("Manvi pin (scripts/module-pins.txt)", devcouncil, head, manvi, path.join("scripts", "module-pins.txt"), manviPin, registry));
  readings.push(pinReading("Jarvis pin (upstream.lock.json)", devcouncil, head, checkout("Jarvis", env.WAYLODE_JARVIS_ROOT ?? env.GITPULSE_JARVIS_ROOT), "upstream.lock.json", jarvisPin, registry));

  const rows = readings.map((reading) => judge(owner, reading, registry));
  rows.push(contractRow("Waylode copy of Manvi's serve contract", path.join(REPO_ROOT, SERVE_CONTRACT), manvi));
  const vendoredRev = vendoredDevmapRev();
  rows.push(toolNamesRowAt(devcouncil, vendoredRev));
  rows.push(toolSchemasRowAt(devcouncil, vendoredRev));
  rows.push(...mcpContractParityRowsIn(devcouncil));
  rows.push(guidedToolsRowInRepo());
  rows.push(await liveToolsListRow(resolveOnPath("devmap"), waylodeOnPath, timeoutMs));
  return { owner, ownerError: null, devcouncil, registry, rows };
}

export function usage() {
  return formatUsage({
    name: "check-schema-parity",
    summary: "Ask every installed reader which DevCouncil schemas it reads, and compare them with what DevCouncil writes.",
    flags: [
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
 * @returns {{ app: string, timeoutMs: number, json: boolean } | { error: string }}
 */
export function parseArgs(argv) {
  let app = "/Applications/Waylode.app";
  let timeoutMs = DEFAULT_TIMEOUT_MS;
  let json = false;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--json") json = true;
    else if (arg === "--app" && argv[i + 1]) app = argv[++i];
    else if (arg === "--timeout" && argv[i + 1]) {
      timeoutMs = Number(argv[++i]);
      if (!Number.isSafeInteger(timeoutMs) || timeoutMs <= 0) return { error: "--timeout takes a positive whole number of milliseconds" };
    } else return { error: `unknown option ${JSON.stringify(arg)}` };
  }
  return { app, timeoutMs, json };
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
  const owner = Object.entries(result.registry).map(([key, spec]) => `${spec.label} ${result.owner?.[key]}`).join(", ");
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
