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

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SCHEMA_RS = path.join(
  REPO,
  "src-tauri",
  "vendored",
  "devmap-store",
  "src",
  "schema.rs",
);
const EXTRACT_RS = path.join(
  REPO,
  "src-tauri",
  "vendored",
  "devmap-extract",
  "src",
  "cache.rs",
);
const LEASE_RS = path.join(
  REPO,
  "src-tauri",
  "vendored",
  "devmap-query",
  "src",
  "stacked.rs",
);

function usage() {
  return formatUsage({
    name: "check-vendor-schema",
    summary: "Pin vendored store, extract, and stack-lease schemas against the installed devmap CLI.",
    flags: [
      { flag: "--allow-missing-cli", description: "Pass when `devmap` is not installed (CI without the CLI)" },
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
  const text = readFileSync(SCHEMA_RS, "utf8");
  const match = /pub const CURRENT_SCHEMA_VERSION:\s*i32\s*=\s*(\d+)/.exec(text);
  if (!match) {
    throw new Error(`CURRENT_SCHEMA_VERSION not found in ${SCHEMA_RS}`);
  }
  return Number(match[1]);
}

export function readVendoredSchemas() {
  const store = readVendoredSchema();
  if (!existsSync(EXTRACT_RS)) {
    throw new Error(`missing ${EXTRACT_RS}; run bun run vendor`);
  }
  const extractText = readFileSync(EXTRACT_RS, "utf8");
  const extractMatch = /pub const EXTRACTION_SCHEMA_VERSION:\s*&(?:'static\s+)?str\s*=\s*"(\d+)"/.exec(extractText);
  if (!extractMatch) {
    throw new Error(`EXTRACTION_SCHEMA_VERSION not found in ${EXTRACT_RS}`);
  }
  if (!existsSync(LEASE_RS)) {
    throw new Error(`missing ${LEASE_RS}; run bun run vendor`);
  }
  const leaseText = readFileSync(LEASE_RS, "utf8");
  const leaseMatch = /pub const STACK_FORMAT_VERSION:\s*u32\s*=\s*(\d+)/.exec(leaseText);
  if (!leaseMatch) {
    throw new Error(`STACK_FORMAT_VERSION not found in ${LEASE_RS}`);
  }
  return {
    store,
    extract: Number(extractMatch[1]),
    lease: Number(leaseMatch[1]),
  };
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
  const allowMissing = argv.includes("--allow-missing-cli");
  const asJson = argv.includes("--json");
  const unknown = argv.find(
    (a) => a !== "--allow-missing-cli" && a !== "--json" && a !== "--help" && a !== "-h",
  );
  if (unknown) {
    console.error(`FAIL: unknown option ${JSON.stringify(unknown)}\n`);
    console.error(usage());
    return 2;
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

  const cli = readCliSchema();
  /** @type {string[]} */
  const mismatches = [];
  const result = {
    ok: false,
    vendored,
    vendoredSchemas,
    cli,
    mismatches,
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
    mismatches.push(`store schema: vendored ${vendoredSchemas.store} != CLI ${cli.expected}`);
  }
  if (cli.extract === null || cli.extract === undefined) {
    mismatches.push(`extract schema: unverifiable (devmap --version omitted \`extract schema N\`, vendored ${vendoredSchemas.extract})`);
  } else if (cli.extract !== vendoredSchemas.extract) {
    mismatches.push(`extract schema: vendored ${vendoredSchemas.extract} != CLI ${cli.extract}`);
  }
  if (cli.lease === null || cli.lease === undefined) {
    mismatches.push(`stack lease format: unverifiable (devmap --version omitted \`stack lease format N\`, vendored ${vendoredSchemas.lease})`);
  } else if (cli.lease !== vendoredSchemas.lease) {
    mismatches.push(`stack lease format: vendored ${vendoredSchemas.lease} != CLI ${cli.lease}`);
  }

  result.ok = mismatches.length === 0;
  if (asJson) {
    console.log(JSON.stringify(result));
  } else if (result.ok) {
    console.log(
      `OK: vendored schemas (store ${vendoredSchemas.store}, extract ${vendoredSchemas.extract}, lease ${vendoredSchemas.lease}) match CLI (${cli.versionLine})`,
    );
  } else {
    console.error(`FAIL: ${mismatches.join("; ")} (${cli.versionLine})`);
    console.error("Re-vendor from DevCouncil: GITPULSE_DEVCOUNCIL_ROOT=… bun run vendor");
  }
  return result.ok ? 0 : 1;
}

if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("check-vendor-schema.mjs")) {
  process.exitCode = main();
}
