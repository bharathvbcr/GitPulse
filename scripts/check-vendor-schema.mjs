#!/usr/bin/env node
/**
 * Fail when the linked / installed schema versions disagree.
 *
 * GitPulse vendors `devmap-store` and reads maps the CLI built. A silent drift
 * between those two is exactly how the panel went dead at schema 11 vs 19.
 * This check makes that a CI failure instead of a blank HealthPanel.
 *
 * When `devmap` is not on PATH the CLI half is reported as unavailable — never
 * as a pass. A check that could not run must not look like one that ran clean.
 *
 * Exit: 0 match · 1 mismatch or unavailable CLI when required · 2 usage error.
 */
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";
import { SCHEMAS, rustConstant } from "./check-schema-parity.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const VENDORED_DIR = path.join(REPO, "src-tauri", "vendored");
const SCHEMA_RS = path.join(VENDORED_DIR, "devmap-store", "src", "schema.rs");

function usage() {
  return formatUsage({
    name: "check-vendor-schema",
    summary: "Pin vendored CURRENT_SCHEMA_VERSION against the installed devmap CLI.",
    flags: [
      { flag: "--allow-missing-cli", description: "Pass when `devmap` is not installed (CI without the CLI)" },
      { flag: "--bin <path>", description: "Check a specific devmap binary instead of searching PATH" },
      { flag: "--json", description: "Machine-readable output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 match · 1 mismatch · 2 usage / could not read",
  });
}

export function readVendoredSchema() {
  if (!existsSync(SCHEMA_RS)) {
    throw new Error(`missing ${SCHEMA_RS}; run bun run vendor`);
  }
  const value = rustConstant(readFileSync(SCHEMA_RS, "utf8"), SCHEMAS.store.constant);
  if (value === null) {
    throw new Error(`${SCHEMAS.store.constant} not found in ${SCHEMA_RS}`);
  }
  return value;
}

/**
 * Reads the vendored `store`, `extract`, and `lease` schema constants using
 * the shared extractor and manifest mapping from `check-schema-parity.mjs`.
 *
 * @returns {{ store: number, extract: number, lease: number }}
 */
export function readVendoredSchemas() {
  /** @type {Record<string, number>} */
  const out = {};
  for (const key of /** @type {const} */ (["store", "extract", "lease"])) {
    const spec = SCHEMAS[key];
    const full = path.join(VENDORED_DIR, spec.file);
    if (!existsSync(full)) {
      throw new Error(`missing ${full}; run bun run vendor`);
    }
    const value = rustConstant(readFileSync(full, "utf8"), spec.constant);
    if (value === null) {
      throw new Error(`${spec.constant} not found in ${full}`);
    }
    out[key] = value;
  }
  return /** @type {{ store: number, extract: number, lease: number }} */ (out);
}

/**
 * The number a `--version` line prints after `label` (`extract schema N`,
 * `stack lease format N`), or null. The token must stand alone: not glued to a
 * path or word on its left, and ended by whitespace, `,`, `;`, `)` or the end
 * of the line, so `format 2a` and a phrase inside a path are not read. Two
 * occurrences that disagree say nothing, rather than letting the first win.
 *
 * @param {string} line
 * @param {string} label
 */
export function versionToken(line, label) {
  const found = new Set(
    [...line.matchAll(new RegExp(String.raw`(?<![\w./\\~-])${label} (\d+)(?=$|[\s,;)])`, "gi"))].map((match) => Number(match[1])),
  );
  return found.size === 1 ? [...found][0] : null;
}

const leaseFormat = (/** @type {string} */ line) => versionToken(line, "stack lease format");
const extractSchema = (/** @type {string} */ line) => versionToken(line, "extract schema");

/** @param {string} [bin] the devmap to ask; PATH's by default */
export function readCliSchema(bin = "devmap") {
  // Prefer `devmap doctor --json` (binary-declared expected_schema_version).
  // Fall back to `--version` prose only when doctor is absent (older installs).
  const doctor = spawnSync(bin, ["doctor", "--json"], {
    encoding: "utf8",
    cwd: REPO,
    timeout: 30_000,
  });
  if (!doctor.error && doctor.status === 0) {
    try {
      const parsed = JSON.parse((doctor.stdout || "").trim().split("\n").pop() || "");
      if (typeof parsed.expected_schema_version === "number") {
        // doctor does not name the extraction schema; the --version line may.
        const line = spawnSync(bin, ["--version"], { encoding: "utf8", timeout: 15_000 });
        const extract = line.status === 0 ? extractSchema(line.stdout || "") : null;
        return {
          available: true,
          extract,
          lease: line.status === 0 ? leaseFormat(line.stdout || "") : null,
          expected: parsed.expected_schema_version,
          versionLine: `doctor expected_schema_version ${parsed.expected_schema_version} (code_graph ${parsed.code_graph_schema_version ?? "?"}, version ${parsed.version ?? "?"})`,
          source: "doctor",
        };
      }
    } catch (e) {
      // Fall through to --version scrape.
    }
  }

  const which = spawnSync(bin, ["--version"], { encoding: "utf8" });
  if (which.error || which.status !== 0) {
    return {
      available: false,
      reason: which.stderr?.trim() || which.error?.message || "devmap not found",
    };
  }
  const versionLine = (which.stdout || "").trim();
  const fromVersion = /store schema (\d+)/i.exec(versionLine);
  // Optional: printed only by a devmap that names its extraction schema.
  const extract = extractSchema(versionLine);
  let expected = fromVersion ? Number(fromVersion[1]) : null;
  try {
    const status = execFileSync(bin, ["status", "--json", "--progress", "never"], {
      encoding: "utf8",
      cwd: REPO,
      timeout: 30_000,
    });
    const parsed = JSON.parse(status);
    if (typeof parsed.expected_schema_version === "number") {
      expected = parsed.expected_schema_version;
    } else if (typeof parsed.schema_version === "number" && expected == null) {
      expected = parsed.schema_version;
    }
  } catch {
    // status may fail with no store; the --version line is still authoritative for the binary.
  }
  if (expected == null) {
    return { available: false, reason: `could not parse schema from: ${versionLine}` };
  }
  return { available: true, expected, versionLine, source: "version", extract, lease: leaseFormat(versionLine) };
}

/** @param {string[]} argv */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  let allowMissing = false;
  let asJson = false;
  let binPath = "devmap";
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--allow-missing-cli") {
      allowMissing = true;
    } else if (arg === "--json") {
      asJson = true;
    } else if (arg === "--bin") {
      const next = argv[i + 1];
      if (!next || next.startsWith("-")) {
        console.error("FAIL: --bin requires a path argument\n");
        console.error(usage());
        return 2;
      }
      binPath = next;
      i += 1;
    } else if (arg.startsWith("--bin=")) {
      const value = arg.slice("--bin=".length);
      if (!value) {
        console.error("FAIL: --bin requires a path argument\n");
        console.error(usage());
        return 2;
      }
      binPath = value;
    } else if (arg !== "--help" && arg !== "-h") {
      console.error(`FAIL: unknown option ${JSON.stringify(arg)}\n`);
      console.error(usage());
      return 2;
    }
  }

  let vendoredSchemas;
  try {
    vendoredSchemas = readVendoredSchemas();
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    if (asJson) console.log(JSON.stringify({ ok: false, error: msg }));
    else console.error(`FAIL: ${msg}`);
    return 2;
  }
  const vendored = vendoredSchemas.store;

  const cli = readCliSchema(binPath);
  /** @type {string[]} */
  const mismatches = [];
  const result = {
    ok: false,
    vendored,
    vendoredSchemas,
    mismatches,
    cli,
  };

  if (!cli.available) {
    result.ok = allowMissing;
    if (asJson) console.log(JSON.stringify(result));
    else if (allowMissing) {
      console.log(`OK: vendored schema ${vendored}; CLI unavailable (${cli.reason}) — allowed`);
    } else {
      console.error(`FAIL: vendored schema ${vendored}; CLI unavailable (${cli.reason})`);
      console.error("Install `devmap` or pass --allow-missing-cli");
    }
    return result.ok ? 0 : 1;
  }

  if (cli.expected !== vendoredSchemas.store) {
    mismatches.push(`store: vendored ${vendoredSchemas.store} != CLI ${cli.expected}`);
  }
  if (cli.extract != null && cli.extract !== vendoredSchemas.extract) {
    mismatches.push(`extract: vendored ${vendoredSchemas.extract} != CLI ${cli.extract}`);
  }
  if (cli.lease != null && cli.lease !== vendoredSchemas.lease) {
    mismatches.push(`lease: vendored ${vendoredSchemas.lease} != CLI ${cli.lease}`);
  }

  result.ok = mismatches.length === 0;
  if (asJson) {
    console.log(JSON.stringify(result));
  } else if (result.ok) {
    console.log(`OK: vendored schema ${vendored} (extract ${vendoredSchemas.extract}, lease ${vendoredSchemas.lease}) matches CLI (${cli.versionLine})`);
  } else {
    console.error(`FAIL: ${mismatches.join("; ")} (${cli.versionLine})`);
    console.error("Re-vendor from DevCouncil: GITPULSE_DEVCOUNCIL_ROOT=… bun run vendor");
  }
  return result.ok ? 0 : 1;
}

if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("check-vendor-schema.mjs")) {
  process.exitCode = main();
}
