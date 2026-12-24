#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Rung 3 sidecar compatibility smoke check.
 *
 * Verifies the failure modes that break clean-machine Rung 3 source installs
 * and sidecar handshakes:
 * 1. `Manvi/manvi/go.mod` containing local `replace` directives (Go module
 *    mode unconditionally refuses `go install pkg@version` when the target
 *    module declares `replace` directives).
 * 2. Pinned `devmap` / DevCouncil schema drift against Waylode's vendored
 *    store schema (`CURRENT_SCHEMA_VERSION`) and workbench schema
 *    (`WORKBENCH_SCHEMA`).
 * 3. Pinned `Manvi` shared-contract drift against Waylode's vendored
 *    `packages/shared-contracts/{serve.ops.schema.json,schema-versions/v1.json}`, and against
 *    its `manifest.json`: every file Manvi's lists must be the same one here.
 *
 * Exit: 0 all requested checks passed · 1 compatibility failure · 2 usage error.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { computeManifestDigest } from "../packages/shared-contracts/index.mjs";
import { readCliSchema, readVendoredSchema } from "./check-vendor-schema.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const WORKBENCH_MOD_RS = path.join(
  REPO,
  "src-tauri",
  "vendored",
  "dc-store",
  "src",
  "workbench",
  "mod.rs",
);

function usage() {
  return formatUsage({
    name: "check-sidecar-smoke",
    summary: "Verify pinned Manvi go.mod has no replace directives, Manvi shared contracts are the ones here, and devmap/DevCouncil schemas match vendored store and workbench schemas.",
    flags: [
      { flag: "--manvi-go-mod <path>", description: "Path to pinned Manvi manvi/go.mod to scan for replace directives" },
      { flag: "--manvi-root <path>", description: "Path to pinned Manvi checkout root to verify its shared contracts against the ones here" },
      { flag: "--devmap-bin <bin>", description: "Path or name of devmap binary to probe (default: devmap)" },
      { flag: "--allow-missing-devmap", description: "Skip the live devmap CLI probe when devmap is not installed" },
      { flag: "--schema-manifest <path>", description: "Path to DevCouncil protocols/schema-versions/v1.json at DEVMAP_REV" },
      { flag: "--dcstore-bin <bin>", description: "Optional dcstore binary whose --version workbench_schema must match vendored WORKBENCH_SCHEMA" },
      { flag: "--json", description: "Machine-readable JSON output" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 pass · 1 compatibility failure · 2 usage / unreadable local manifest",
  });
}

/**
 * Reads `WORKBENCH_SCHEMA` from the vendored `dc-store` crate so this script
 * never hardcodes a schema number that drifts on re-vendor.
 */
export function readVendoredWorkbenchSchema() {
  if (!existsSync(WORKBENCH_MOD_RS)) {
    throw new Error(`missing ${WORKBENCH_MOD_RS}; run bun run vendor`);
  }
  const text = readFileSync(WORKBENCH_MOD_RS, "utf8");
  const match = /pub const WORKBENCH_SCHEMA:\s*i64\s*=\s*(\d+)/.exec(text);
  if (!match) {
    throw new Error(`WORKBENCH_SCHEMA not found in ${WORKBENCH_MOD_RS}`);
  }
  return Number(match[1]);
}

/**
 * Detects any `replace` directives (single-line or block) in a `go.mod` file,
 * ignoring `//` comments.
 *
 * Go module mode rejects `go install module/cmd@rev` whenever the target
 * `go.mod` contains any `replace` directive.
 *
 * @param {string} goModText
 * @returns {{ line: number, directive: string }[]}
 */
export function goModReplaceDirectives(goModText) {
  const hits = [];
  const lines = goModText.split(/\r?\n/);
  let inReplaceBlock = false;
  for (let i = 0; i < lines.length; i++) {
    const lineNumber = i + 1;
    const raw = lines[i];
    const commentIdx = raw.indexOf("//");
    const code = (commentIdx === -1 ? raw : raw.slice(0, commentIdx)).trim();
    if (!code) continue;

    if (inReplaceBlock) {
      if (code === ")" || code.startsWith(")")) {
        inReplaceBlock = false;
        continue;
      }
      hits.push({ line: lineNumber, directive: code });
      continue;
    }

    if (/^replace\s*\(\s*$/.test(code)) {
      inReplaceBlock = true;
      continue;
    }

    if (/^replace\s*\(/.test(code)) {
      // Single-line `replace ( a => b )` or `replace ( a => b`
      const inside = code.replace(/^replace\s*\(/, "").replace(/\)\s*$/, "").trim();
      if (inside) {
        hits.push({ line: lineNumber, directive: inside });
      }
      if (!code.includes(")")) {
        inReplaceBlock = true;
      }
      continue;
    }

    if (/^replace(?:\s+|$)/.test(code)) {
      hits.push({ line: lineNumber, directive: code });
    }
  }
  return hits;
}

/**
 * Verifies a `DevCouncil/protocols/schema-versions/v1.json` manifest against
 * Waylode's vendored store and workbench schema constants.
 *
 * @param {string} manifestPath
 * @param {number} expectedStore
 * @param {number} expectedWorkbench
 */
export function checkSchemaManifest(manifestPath, expectedStore, expectedWorkbench) {
  if (!existsSync(manifestPath)) {
    return {
      ok: false,
      path: manifestPath,
      expectedStore,
      expectedWorkbench,
      errors: [`schema manifest not found: ${manifestPath}`],
    };
  }
  /** @type {any} */
  let doc;
  try {
    doc = JSON.parse(readFileSync(manifestPath, "utf8"));
  } catch (err) {
    return {
      ok: false,
      path: manifestPath,
      expectedStore,
      expectedWorkbench,
      errors: [`could not parse ${manifestPath}: ${err instanceof Error ? err.message : String(err)}`],
    };
  }
  const store = doc?.devmap_store?.current_schema_version;
  const workbench = doc?.dc_store?.workbench_schema;
  const errors = [];
  if (store !== expectedStore) {
    errors.push(`schema manifest devmap_store.current_schema_version=${store} != vendored ${expectedStore}`);
  }
  if (workbench !== expectedWorkbench) {
    errors.push(`schema manifest dc_store.workbench_schema=${workbench} != vendored ${expectedWorkbench}`);
  }
  return {
    ok: errors.length === 0,
    path: manifestPath,
    store,
    workbench,
    expectedStore,
    expectedWorkbench,
    errors,
  };
}

/**
 * Probes `dcstore --version` for its reported `workbench_schema`.
 *
 * @param {string} [bin]
 */
export function readDcstoreWorkbenchSchema(bin = "dcstore") {
  const out = spawnSync(bin, ["--version"], { encoding: "utf8", timeout: 15_000 });
  if (out.error || out.status !== 0) {
    return {
      available: false,
      reason: out.stderr?.trim() || out.error?.message || `${bin} --version failed`,
    };
  }
  try {
    const parsed = JSON.parse((out.stdout || "").trim().split("\n").pop() || "");
    if (typeof parsed?.workbench_schema === "number") {
      return { available: true, workbench: parsed.workbench_schema };
    }
    return { available: false, reason: `${bin} --version did not report numeric workbench_schema` };
  } catch {
    return { available: false, reason: `${bin} --version output was not JSON` };
  }
}

export const MANVI_CONTRACT_FILES = [
  "packages/shared-contracts/serve.ops.schema.json",
  "packages/shared-contracts/manifest.json",
  "packages/shared-contracts/schema-versions/v1.json",
];

const CONTRACT_MANIFEST = "packages/shared-contracts/manifest.json";

/**
 * Where Manvi's contract manifest contradicts the one here. A contract that only
 * this side lists is no contradiction: Manvi has no copy that could differ, and
 * a new contract gets here before the pin can move to a Manvi that has it.
 *
 * @param {string} manviText
 * @param {string} localText
 * @returns {string[]}
 */
export function manifestContradictions(manviText, localText) {
  /** @type {any} */
  let manvi;
  /** @type {any} */
  let local;
  try {
    manvi = JSON.parse(manviText);
    local = JSON.parse(localText);
  } catch (err) {
    return [`not JSON: ${err instanceof Error ? err.message : String(err)}`];
  }
  const named = Object.entries(manvi?.files ?? {});
  if (named.length === 0) return ["Manvi's lists no files"];
  const problems = [];
  if (manvi.package !== local?.package) problems.push(`package ${local?.package} != Manvi ${manvi.package}`);
  if (manvi.digest !== computeManifestDigest(manvi)) problems.push("Manvi's digest is not that of the files it lists");
  for (const [file, sha] of named) {
    const here = local?.files?.[file];
    if (here === undefined) problems.push(`${file} is missing here`);
    else if (here !== sha) problems.push(`${file} local sha256=${here} != Manvi sha256=${sha}`);
  }
  return problems;
}

/**
 * Verifies that pinned `Manvi` shared-contract files match this repository's
 * vendored `packages/shared-contracts/` copies: byte-for-byte, and the manifest
 * by {@link manifestContradictions}.
 *
 * @param {string} manviRoot
 * @param {string} [localRepo]
 */
export function checkManviContracts(manviRoot, localRepo = REPO) {
  const errors = [];
  const files = [];
  for (const rel of MANVI_CONTRACT_FILES) {
    const manviPath = path.join(manviRoot, rel);
    const localPath = path.join(localRepo, rel);
    if (!existsSync(manviPath)) {
      const msg = `Manvi shared contract not found: ${manviPath}`;
      errors.push(msg);
      files.push({ file: rel, ok: false, error: msg });
      continue;
    }
    if (!existsSync(localPath)) {
      const msg = `local shared contract not found: ${localPath}`;
      errors.push(msg);
      files.push({ file: rel, ok: false, error: msg });
      continue;
    }
    const manviBytes = readFileSync(manviPath);
    const localBytes = readFileSync(localPath);
    const manviSha = createHash("sha256").update(manviBytes).digest("hex");
    const localSha = createHash("sha256").update(localBytes).digest("hex");
    const identical = Buffer.compare(manviBytes, localBytes) === 0;
    const contradictions =
      rel === CONTRACT_MANIFEST ? manifestContradictions(manviBytes.toString("utf8"), localBytes.toString("utf8")) : [];
    const ok = rel === CONTRACT_MANIFEST ? contradictions.length === 0 : identical;
    if (rel === CONTRACT_MANIFEST && !ok) {
      errors.push(`Manvi shared contract drift in ${rel}: ${contradictions.join("; ")}`);
    } else if (!ok) {
      errors.push(
        `Manvi shared contract drift in ${rel}: local sha256=${localSha} != Manvi sha256=${manviSha}`,
      );
    }
    files.push({ file: rel, ok, localSha, manviSha });
  }
  return {
    ok: errors.length === 0,
    manviRoot,
    files,
    errors,
  };
}

/** @param {string[]} argv */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }

  let manviGoMod = null;
  let manviRoot = null;
  let devmapBin = "devmap";
  let allowMissingDevmap = false;
  let schemaManifest = null;
  let dcstoreBin = null;
  let asJson = false;

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === "--manvi-go-mod") {
      manviGoMod = argv[++i] ?? null;
      if (!manviGoMod) {
        console.error("FAIL: --manvi-go-mod requires a path");
        return 2;
      }
    } else if (arg === "--manvi-root") {
      manviRoot = argv[++i] ?? null;
      if (!manviRoot) {
        console.error("FAIL: --manvi-root requires a path");
        return 2;
      }
    } else if (arg === "--devmap-bin") {
      devmapBin = argv[++i] ?? "";
      if (!devmapBin) {
        console.error("FAIL: --devmap-bin requires a binary path or name");
        return 2;
      }
    } else if (arg === "--allow-missing-devmap") {
      allowMissingDevmap = true;
    } else if (arg === "--schema-manifest") {
      schemaManifest = argv[++i] ?? null;
      if (!schemaManifest) {
        console.error("FAIL: --schema-manifest requires a path");
        return 2;
      }
    } else if (arg === "--dcstore-bin") {
      dcstoreBin = argv[++i] ?? null;
      if (!dcstoreBin) {
        console.error("FAIL: --dcstore-bin requires a binary path or name");
        return 2;
      }
    } else if (arg === "--json") {
      asJson = true;
    } else {
      console.error(`FAIL: unknown option ${JSON.stringify(arg)}\n`);
      console.error(usage());
      return 2;
    }
  }

  let vendoredStore;
  let vendoredWorkbench;
  try {
    vendoredStore = readVendoredSchema();
    vendoredWorkbench = readVendoredWorkbenchSchema();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    if (asJson) console.log(JSON.stringify({ ok: false, error: msg }));
    else console.error(`FAIL: ${msg}`);
    return 2;
  }

  const failures = [];
  /** @type {Record<string, unknown>} */
  const report = {
    ok: true,
    vendored: {
      store: vendoredStore,
      workbench: vendoredWorkbench,
    },
  };

  if (manviGoMod !== null) {
    if (!existsSync(manviGoMod)) {
      const msg = `manvi/go.mod not found at ${manviGoMod}`;
      failures.push(msg);
      report.manviGoMod = { ok: false, path: manviGoMod, error: msg };
    } else {
      const text = readFileSync(manviGoMod, "utf8");
      const replaces = goModReplaceDirectives(text);
      const ok = replaces.length === 0;
      if (!ok) {
        failures.push(
          `${manviGoMod} contains ${replaces.length} local replace directive(s) that break Rung 3 \`go install\`: ${replaces.map((r) => `L${r.line}: ${r.directive}`).join("; ")}`,
        );
      }
      report.manviGoMod = { ok, path: manviGoMod, replaceDirectives: replaces };
    }
  }

  if (manviRoot !== null) {
    const manviContracts = checkManviContracts(manviRoot);
    if (!manviContracts.ok) {
      failures.push(...manviContracts.errors);
    }
    report.manviContracts = manviContracts;
  }

  const cli = readCliSchema(devmapBin);
  if (!cli.available) {
    if (allowMissingDevmap) {
      report.devmap = { ok: true, skipped: true, reason: cli.reason };
    } else {
      failures.push(`devmap CLI unavailable (${cli.reason})`);
      report.devmap = { ok: false, available: false, reason: cli.reason };
    }
  } else {
    const ok = cli.expected === vendoredStore;
    if (!ok) {
      failures.push(`devmap store schema ${cli.expected} != vendored ${vendoredStore} (${cli.versionLine})`);
    }
    report.devmap = { ok, expected: cli.expected, vendored: vendoredStore, versionLine: cli.versionLine };
  }

  if (schemaManifest !== null) {
    const manifestResult = checkSchemaManifest(schemaManifest, vendoredStore, vendoredWorkbench);
    if (!manifestResult.ok) {
      failures.push(...manifestResult.errors);
    }
    report.schemaManifest = manifestResult;
  }

  if (dcstoreBin !== null) {
    const dcstore = readDcstoreWorkbenchSchema(dcstoreBin);
    if (!dcstore.available) {
      failures.push(`dcstore unavailable (${dcstore.reason})`);
      report.dcstore = { ok: false, available: false, reason: dcstore.reason };
    } else {
      const ok = dcstore.workbench === vendoredWorkbench;
      if (!ok) {
        failures.push(`dcstore workbench_schema ${dcstore.workbench} != vendored ${vendoredWorkbench}`);
      }
      report.dcstore = { ok, workbench: dcstore.workbench, vendored: vendoredWorkbench };
    }
  }

  report.ok = failures.length === 0;
  report.failures = failures;

  if (asJson) {
    console.log(JSON.stringify(report));
  } else if (report.ok) {
    console.log(
      `OK: sidecar smoke check passed (vendored store=${vendoredStore}, workbench=${vendoredWorkbench})`,
    );
  } else {
    for (const f of failures) {
      console.error(`FAIL: ${f}`);
    }
  }
  return report.ok ? 0 : 1;
}

if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("check-sidecar-smoke.mjs")) {
  process.exitCode = main();
}
