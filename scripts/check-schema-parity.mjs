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
import { spawnSync } from "node:child_process";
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

export const TOOL_NAMES_READER = "Waylode devmap tools (vs devmap-serve TOOL_NAMES)";
export const PARAM_CONTRACTS_READER = "DevMap parameter contracts (devmap-query, devmap-serve, waylode-mcp)";
const UPSTREAM_TOOLS_FILE = "devmap-serve/src/mcp.rs";
const PARAMS_FILE = "devmap-query/src/params.rs";
const GITPULSE_TOOLS_FILE = path.join("src-tauri", "src", "mcp", "devmap_parity.rs");
const GITPULSE_MCP_MOD_FILE = path.join("src-tauri", "src", "mcp", "mod.rs");

const PARAM_INT_CONSTS = [
  "DEFAULT_TOKEN_BUDGET",
  "MAX_TOKEN_BUDGET",
  "DEFAULT_WALK_DEPTH",
  "MAX_TRAVERSAL_DEPTH",
  "DEFAULT_EXPLORE_LIMIT",
  "MAX_EXPLORE_LIMIT",
  "MAX_LISTED_ALTERNATIVES",
  "NEIGHBOR_FAN_OUT_MULTIPLIER",
];

const PARAM_FLOAT_CONSTS = [
  "DEFAULT_MIN_CONFIDENCE",
  "ASK_DEFAULT_MIN_CONFIDENCE",
];

const PARAM_LIST_CONSTS = [
  "RUNG_LABELS",
  "SYMBOL_KIND_LABELS",
];

const ENGINE_FILE = "devmap-query/src/engine.rs";
const ASK_FILE = "devmap-query/src/ask.rs";
const RUNG_FILE = "devmap-query/src/rung.rs";

/**
 * Extracts a Rust integer constant (allowing `_` separators) from stripped code.
 *
 * @param {string} code
 * @param {string} name
 * @returns {number | null}
 */
function parseRustIntConst(code, name) {
  const match = new RegExp(String.raw`\bpub const ${name}:\s*[iu](?:8|16|32|64|size)\s*=\s*([0-9_]+)\s*;`).exec(code);
  if (!match) return null;
  const value = Number(match[1].replace(/_/g, ""));
  return Number.isSafeInteger(value) ? value : null;
}

/**
 * Extracts a Rust float constant from stripped code.
 *
 * @param {string} code
 * @param {string} name
 * @returns {number | null}
 */
function parseRustFloatConst(code, name) {
  const match = new RegExp(String.raw`\bpub const ${name}:\s*f(?:32|64)\s*=\s*([0-9]+(?:\.[0-9]+)?)\s*;`).exec(code);
  if (!match) return null;
  const value = Number(match[1]);
  return Number.isFinite(value) ? value : null;
}

/**
 * Parses canonical parameter constants and enum label lists from
 * `devmap-query/src/{params,engine,ask,rung}.rs` via `read(relativeFile)`.
 *
 * @param {(file: string) => string} read
 * @returns {{ ints: Record<string, number>, floats: Record<string, number>, lists: Record<string, string[]> } | { error: string }}
 */
export function parseParamsModule(read) {
  let paramsCode;
  let engineCode;
  let askCode;
  let rungCode;
  try {
    paramsCode = withoutTestItems(withoutComments(read(PARAMS_FILE)));
    engineCode = withoutTestItems(withoutComments(read(ENGINE_FILE)));
    askCode = withoutTestItems(withoutComments(read(ASK_FILE)));
    rungCode = withoutTestItems(withoutComments(read(RUNG_FILE)));
  } catch (err) {
    return { error: err instanceof Error ? err.message : String(err) };
  }

  /** @type {Record<string, number>} */
  const ints = {};
  for (const name of ["DEFAULT_TOKEN_BUDGET", "DEFAULT_WALK_DEPTH", "DEFAULT_EXPLORE_LIMIT", "MAX_EXPLORE_LIMIT", "MAX_LISTED_ALTERNATIVES"]) {
    const value = parseRustIntConst(paramsCode, name);
    if (value === null) return { error: `missing integer constant ${name} in ${PARAMS_FILE}` };
    ints[name] = value;
  }

  for (const name of ["MAX_TOKEN_BUDGET", "MAX_TRAVERSAL_DEPTH"]) {
    const direct = parseRustIntConst(paramsCode, name);
    const delegated = new RegExp(String.raw`\bpub const ${name}\b[^;]*=`).test(paramsCode)
      ? parseRustIntConst(engineCode, name)
      : null;
    const value = direct ?? delegated;
    if (value === null) return { error: `missing integer constant ${name}` };
    ints[name] = value;
  }

  const directFanOut = parseRustIntConst(paramsCode, "NEIGHBOR_FAN_OUT_MULTIPLIER");
  if (directFanOut !== null) {
    ints.NEIGHBOR_FAN_OUT_MULTIPLIER = directFanOut;
  } else {
    const mulMatch = /\bpub const NEIGHBOR_FAN_OUT_MULTIPLIER:\s*usize\s*=\s*MAX_NEIGHBOR_TARGETS\s*\*\s*(\d+)\s*;/.exec(paramsCode);
    const maxTargets = parseRustIntConst(engineCode, "MAX_NEIGHBOR_TARGETS");
    if (!mulMatch || maxTargets === null) return { error: "missing NEIGHBOR_FAN_OUT_MULTIPLIER" };
    ints.NEIGHBOR_FAN_OUT_MULTIPLIER = maxTargets * Number(mulMatch[1]);
  }

  /** @type {Record<string, number>} */
  const floats = {};
  const defaultConf = parseRustFloatConst(paramsCode, "DEFAULT_MIN_CONFIDENCE");
  if (defaultConf === null) return { error: `missing float constant DEFAULT_MIN_CONFIDENCE in ${PARAMS_FILE}` };
  floats.DEFAULT_MIN_CONFIDENCE = defaultConf;

  const directAskConf = parseRustFloatConst(paramsCode, "ASK_DEFAULT_MIN_CONFIDENCE");
  if (directAskConf !== null) {
    floats.ASK_DEFAULT_MIN_CONFIDENCE = directAskConf;
  } else if (/\bpub const ASK_DEFAULT_MIN_CONFIDENCE\b/.test(paramsCode)) {
    const askLiteral = parseRustFloatConst(askCode, "ASK_DEFAULT_MIN_CONFIDENCE");
    if (askLiteral !== null) {
      floats.ASK_DEFAULT_MIN_CONFIDENCE = askLiteral;
    } else if (/Rung::Deterministic\.floor_millis\(\)\s*as\s*f32\s*\/\s*1000\.0/.test(askCode)) {
      floats.ASK_DEFAULT_MIN_CONFIDENCE = 1.0;
    } else {
      return { error: `unreadable ASK_DEFAULT_MIN_CONFIDENCE in ${ASK_FILE}` };
    }
  } else {
    return { error: `missing ASK_DEFAULT_MIN_CONFIDENCE in ${PARAMS_FILE}` };
  }

  /** @type {Record<string, string[]>} */
  const lists = {};
  const directRungs = rustListNames(paramsCode, /\bpub const RUNG_LABELS\b[^=]*=\s*&\[/, /"([^"]+)"/g);
  if (directRungs !== null) {
    lists.RUNG_LABELS = directRungs;
  } else {
    const variantRefs = rustListNames(paramsCode, /\bpub const RUNG_LABELS\b[^=]*=\s*&\[/, /Rung::([A-Za-z0-9_]+)\.label\(\)/g);
    if (variantRefs === null) return { error: `missing list constant RUNG_LABELS in ${PARAMS_FILE}` };
    const labelBlock = /pub const fn label\s*\(self\)\s*->\s*&'static str\s*\{[\s\S]*?\n\s*\}/.exec(rungCode)?.[0] ?? "";
    /** @type {Record<string, string>} */
    const variantMap = {};
    for (const m of labelBlock.matchAll(/Rung::([A-Za-z0-9_]+)\s*=>\s*"([^"]+)"/g)) {
      variantMap[m[1]] = m[2];
    }
    const resolved = variantRefs.map((v) => variantMap[v]);
    if (resolved.some((v) => !v)) return { error: `unresolved RUNG_LABELS variants in ${RUNG_FILE}` };
    lists.RUNG_LABELS = resolved;
  }

  const kinds = rustListNames(paramsCode, /\bpub const SYMBOL_KIND_LABELS\b[^=]*=\s*&\[/, /"([^"]+)"/g);
  if (kinds === null) return { error: `missing list constant SYMBOL_KIND_LABELS in ${PARAMS_FILE}` };
  lists.SYMBOL_KIND_LABELS = kinds;

  return { ints, floats, lists };
}

/**
 * Checks that `waylode-mcp` wires its parameter defaults, bounds, enums,
 * aliases, and `file::symbol` guidance to `devmap_query::params`.
 *
 * @param {string} devmapParitySrc
 * @param {string} mcpModSrc
 * @returns {{ issues: string[] }}
 */
export function inspectWaylodeParamContract(devmapParitySrc, mcpModSrc) {
  const parityCode = withoutTestItems(withoutComments(devmapParitySrc));
  const modCode = withoutTestItems(withoutComments(mcpModSrc));
  /** @type {string[]} */
  const issues = [];

  if (!/\bconst\s+BUDGET_MAX\s*:\s*u32\s*=\s*devmap_query::params::MAX_TOKEN_BUDGET\s*;/.test(modCode)) {
    issues.push("waylode-mcp BUDGET_MAX must reference devmap_query::params::MAX_TOKEN_BUDGET");
  }
  if (!/fn\s+budget_spec\b[\s\S]*?Spec::int_default\([\s\S]*?DEFAULT_TOKEN_BUDGET/.test(modCode)) {
    issues.push("waylode-mcp budget_spec must emit DEFAULT_TOKEN_BUDGET default");
  }

  const requiredRefs = [
    ["DEFAULT_WALK_DEPTH", "depth_spec default"],
    ["MAX_TRAVERSAL_DEPTH", "depth_spec maximum"],
    ["DEFAULT_MIN_CONFIDENCE", "confidence_spec default"],
    ["ASK_DEFAULT_MIN_CONFIDENCE", "ask_confidence_spec default"],
    ["RUNG_LABELS", "min_rung_spec enum"],
    ["SYMBOL_KIND_LABELS", "kind/kinds enum"],
  ];
  for (const [token, label] of requiredRefs) {
    if (!parityCode.includes(token)) {
      issues.push(`waylode-mcp missing devmap_query::params::${token} (${label})`);
    }
  }
  if (!/fn\s+fan_out_budget_spec\b[\s\S]*?32x/.test(parityCode)) {
    issues.push("waylode-mcp fan_out_budget_spec missing 32x fan-out warning");
  }

  const askBlock = /struct\s+AskEvidenceArgs\s*\{[\s\S]*?\}/.exec(parityCode)?.[0] ?? "";
  for (const field of ["ask_confidence_spec()", "min_rung:", "path:", "language:"]) {
    if (!askBlock.includes(field)) {
      issues.push(`waylode-mcp AskEvidenceArgs missing ${field}`);
    }
  }

  const neighborsBlock = /struct\s+NeighborsArgs\s*\{[\s\S]*?\}/.exec(parityCode)?.[0] ?? "";
  for (const field of ["fan_out_budget_spec()", "min_rung:", "min_confidence:"]) {
    if (!neighborsBlock.includes(field)) {
      issues.push(`waylode-mcp NeighborsArgs missing ${field}`);
    }
  }

  for (const structName of ["DependenciesArgs", "ImpactArgs", "TraceArgs", "ExploreArgs", "AffectedTestsArgs"]) {
    const block = new RegExp(String.raw`struct\s+${structName}\s*\{[\s\S]*?\}`).exec(parityCode)?.[0] ?? "";
    if (!block.includes("min_rung:") || !block.includes("min_confidence:")) {
      issues.push(`waylode-mcp ${structName} must expose both min_confidence and min_rung`);
    }
  }

  if (!parityCode.includes("file::symbol")) {
    issues.push("waylode-mcp traversal target descriptions missing file::symbol guidance");
  }

  return { issues };
}

/**
 * Checks that `devmap-serve/src/mcp.rs` wires its parameter defaults, bounds,
 * enums, aliases, and `file::symbol` guidance to `devmap_query::params`.
 *
 * @param {string} mcpSrc
 * @returns {{ issues: string[] }}
 */
export function inspectDevmapServeParamContract(mcpSrc) {
  const code = withoutTestItems(withoutComments(mcpSrc));
  /** @type {string[]} */
  const issues = [];

  const requiredRefs = [
    ["DEFAULT_TOKEN_BUDGET", "budget default"],
    ["MAX_TOKEN_BUDGET", "budget maximum"],
    ["DEFAULT_WALK_DEPTH", "depth default"],
    ["MAX_TRAVERSAL_DEPTH", "depth maximum"],
    ["DEFAULT_MIN_CONFIDENCE", "confidence default"],
    ["ASK_DEFAULT_MIN_CONFIDENCE", "ask confidence default"],
    ["NEIGHBOR_FAN_OUT_MULTIPLIER", "neighbors fan-out warning"],
    ["RUNG_LABELS", "min_rung enum"],
    ["SYMBOL_KIND_LABELS", "kind/kinds enum"],
  ];
  for (const [token, label] of requiredRefs) {
    if (!code.includes(token)) {
      issues.push(`devmap-serve missing devmap_query::params::${token} (${label})`);
    }
  }

  if (!code.includes("file::symbol")) {
    issues.push("devmap-serve traversal target descriptions missing file::symbol guidance");
  }
  if (!/confidence_prop_defaulting\([\s\S]*?ASK_DEFAULT_MIN_CONFIDENCE\)/.test(code)) {
    issues.push("devmap-serve missing confidence_prop_defaulting(ASK_DEFAULT_MIN_CONFIDENCE) for ask/ask_evidence");
  }
  if (!/fan_out_budget_prop\([\s\S]*?DEFAULT_TOKEN_BUDGET\)/.test(code)) {
    issues.push("devmap-serve missing fan_out_budget_prop(DEFAULT_TOKEN_BUDGET) for neighbors");
  }
  if (!/singular_kind_prop\b/.test(code)) {
    issues.push("devmap-serve missing singular_kind_prop() with SYMBOL_KIND_LABELS enum");
  }

  return { issues };
}

/**
 * Compares canonical `devmap-query::params` constants across DevCouncil and
 * GitPulse's vendored copy, plus the `devmap-serve` and `waylode-mcp` schema
 * wiring.
 *
 * @param {ReturnType<typeof parseParamsModule>} upstreamParams
 * @param {ReturnType<typeof parseParamsModule>} vendoredParams
 * @param {{ issues: string[] } | { error: string }} upstreamServe
 * @param {{ issues: string[] } | { error: string }} waylode
 * @returns {Row}
 */
export function parameterContractRow(upstreamParams, vendoredParams, upstreamServe, waylode) {
  const reader = PARAM_CONTRACTS_READER;
  if ("error" in upstreamParams) return { reader, verdict: "unverifiable", detail: `DevCouncil params.rs unreadable: ${upstreamParams.error}` };
  if ("error" in vendoredParams) return { reader, verdict: "unverifiable", detail: `vendored params.rs unreadable: ${vendoredParams.error}` };
  if ("error" in upstreamServe) return { reader, verdict: "unverifiable", detail: `devmap-serve mcp.rs unreadable: ${upstreamServe.error}` };
  if ("error" in waylode) return { reader, verdict: "unverifiable", detail: `waylode-mcp unreadable: ${waylode.error}` };

  /** @type {string[]} */
  const diffs = [];
  for (const name of PARAM_INT_CONSTS) {
    if (vendoredParams.ints[name] !== upstreamParams.ints[name]) {
      diffs.push(`${name} vendored=${vendoredParams.ints[name]} vs upstream=${upstreamParams.ints[name]}`);
    }
  }
  for (const name of PARAM_FLOAT_CONSTS) {
    if (vendoredParams.floats[name] !== upstreamParams.floats[name]) {
      diffs.push(`${name} vendored=${vendoredParams.floats[name]} vs upstream=${upstreamParams.floats[name]}`);
    }
  }
  for (const name of PARAM_LIST_CONSTS) {
    const a = vendoredParams.lists[name];
    const b = upstreamParams.lists[name];
    if (a.length !== b.length || a.some((v, idx) => v !== b[idx])) {
      diffs.push(`${name} vendored=[${a.join(", ")}] vs upstream=[${b.join(", ")}]`);
    }
  }
  diffs.push(...upstreamServe.issues, ...waylode.issues);

  if (diffs.length > 0) {
    return { reader, verdict: "stale", detail: diffs.join("; ") };
  }
  return {
    reader,
    verdict: "match",
    detail: `budget ${upstreamParams.ints.DEFAULT_TOKEN_BUDGET}/${upstreamParams.ints.MAX_TOKEN_BUDGET}, depth ${upstreamParams.ints.DEFAULT_WALK_DEPTH}/${upstreamParams.ints.MAX_TRAVERSAL_DEPTH}, ask min_confidence ${upstreamParams.floats.ASK_DEFAULT_MIN_CONFIDENCE}, ${upstreamParams.lists.RUNG_LABELS.length} rungs, ${upstreamParams.lists.SYMBOL_KIND_LABELS.length} symbol kinds`,
  };
}

/**
 * Runs parameter contract parity checks against a DevCouncil checkout and
 * GitPulse's working tree.
 *
 * @param {string} devcouncil
 * @returns {Row}
 */
export function parameterContractRowAt(devcouncil) {
  /** @param {string} file */
  const readOrErr = (file) => {
    try {
      return { text: readFileSync(file, "utf8") };
    } catch (err) {
      return { error: `${file}: ${err instanceof Error ? err.message : String(err)}` };
    }
  };

  const upstreamParams = parseParamsModule((file) => readFileSync(path.join(devcouncil, OWNER_PREFIX, file), "utf8"));
  const vendoredParams = parseParamsModule((file) => readFileSync(path.join(REPO_ROOT, VENDORED_PREFIX, file), "utf8"));
  const upServeFile = readOrErr(path.join(devcouncil, OWNER_PREFIX, UPSTREAM_TOOLS_FILE));
  const gpParityFile = readOrErr(path.join(REPO_ROOT, GITPULSE_TOOLS_FILE));
  const gpModFile = readOrErr(path.join(REPO_ROOT, GITPULSE_MCP_MOD_FILE));

  const upstreamServe = "error" in upServeFile ? upServeFile : inspectDevmapServeParamContract(upServeFile.text);
  const waylode = "error" in gpParityFile
    ? gpParityFile
    : "error" in gpModFile
      ? gpModFile
      : inspectWaylodeParamContract(gpParityFile.text, gpModFile.text);

  return parameterContractRow(upstreamParams, vendoredParams, upstreamServe, waylode);
}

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
 * @param {{ app: string, timeoutMs: number, env?: NodeJS.ProcessEnv }} options
 * @returns {Promise<{ owner: Required<Schemas> | null, ownerError: string | null, devcouncil: string | null, rows: Row[] }>}
 */
export async function collect({ app, timeoutMs, env = process.env }) {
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
  const manvi = checkout("Manvi", env.WAYLODE_MANVI_ROOT ?? env.GITPULSE_MANVI_ROOT);
  readings.push(pinReading("Manvi pin (scripts/module-pins.txt)", devcouncil, head, manvi, path.join("scripts", "module-pins.txt"), manviPin));
  readings.push(pinReading("Jarvis pin (upstream.lock.json)", devcouncil, head, checkout("Jarvis", env.WAYLODE_JARVIS_ROOT ?? env.GITPULSE_JARVIS_ROOT), "upstream.lock.json", jarvisPin));

  const rows = readings.map((reading) => judge(owner, reading));
  rows.push(contractRow("Waylode copy of Manvi's serve contract", path.join(REPO_ROOT, SERVE_CONTRACT), manvi));
  rows.push(toolNamesRowAt(devcouncil, vendoredDevmapRev()));
  rows.push(parameterContractRowAt(devcouncil));
  return { owner, ownerError: null, devcouncil, rows };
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
