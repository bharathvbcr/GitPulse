// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, test } from "vitest";
import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  MANVI_CONTRACT_FILES,
  checkManviContracts,
  checkSchemaManifest,
  goModReplaceDirectives,
  manifestContradictions,
  readVendoredWorkbenchSchema,
} from "./check-sidecar-smoke.mjs";
import { readVendoredSchema } from "./check-vendor-schema.mjs";
import { computeManifestDigest } from "../packages/shared-contracts/index.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SCRIPT = path.join(REPO, "scripts", "check-sidecar-smoke.mjs");
const dirs: string[] = [];

afterEach(() => {
  while (dirs.length > 0) {
    const dir = dirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

function makeFakeBin(dir: string, name: string, scriptBody: string): string {
  const bin = path.join(dir, name);
  writeFileSync(bin, `#!/bin/sh\n${scriptBody}\n`, "utf8");
  chmodSync(bin, 0o755);
  return bin;
}

function runScript(args: string[], pathEnv?: string) {
  return spawnSync(process.execPath, [SCRIPT, ...args], {
    cwd: REPO,
    encoding: "utf8",
    env: pathEnv ? { ...process.env, PATH: pathEnv } : process.env,
  });
}

const FAKE_BIN_UNSUPPORTED = process.platform === "win32";

describe("check-sidecar-smoke", () => {
  test("readVendoredWorkbenchSchema reads WORKBENCH_SCHEMA from vendored dc-store", () => {
    const wb = readVendoredWorkbenchSchema();
    expect(Number.isInteger(wb)).toBe(true);
    expect(wb).toBeGreaterThan(0);
  });

  test("goModReplaceDirectives accepts clean go.mod and ignores comments mentioning replace", () => {
    const clean = `module github.com/bharathvbcr/Manvi/manvi

go 1.27.5

// Do not add replace directives here; go install pkg@rev rejects them.
require (
\tgithub.com/bharathvbcr/DevCouncil/backend/go_orchestrator v0.0.0-20261218204238-a123c9ee5ba1
\tgithub.com/bharathvbcr/gusset v0.0.4-0.20261205023559-4bf426aeaa18
)
`;
    expect(goModReplaceDirectives(clean)).toEqual([]);
  });

  test("goModReplaceDirectives detects single-line and block replace directives", () => {
    const singleLine = `module github.com/bharathvbcr/Manvi/manvi

go 1.27.5

replace github.com/bharathvbcr/DevCouncil/backend/go_orchestrator => ../../DevCouncil/backend/go_orchestrator
replace github.com/bharathvbcr/gusset => ../../gusset
`;
    const singleHits = goModReplaceDirectives(singleLine);
    expect(singleHits).toHaveLength(2);
    expect(singleHits[0].line).toBe(5);
    expect(singleHits[1].line).toBe(6);

    const block = `module github.com/bharathvbcr/Manvi/manvi

replace (
\t// local dev override
\tgithub.com/bharathvbcr/DevCouncil/backend/go_orchestrator => ../../DevCouncil/backend/go_orchestrator
\tgithub.com/bharathvbcr/gusset => ../../gusset
)
`;
    const blockHits = goModReplaceDirectives(block);
    expect(blockHits).toHaveLength(2);
    expect(blockHits[0].directive).toContain("go_orchestrator");
    expect(blockHits[1].directive).toContain("gusset");
  });

  test("checkSchemaManifest validates both store and workbench schemas", () => {
    const dir = makeTempDir("waylode-schema-manifest-");
    const store = readVendoredSchema();
    const workbench = readVendoredWorkbenchSchema();

    const okPath = path.join(dir, "ok.json");
    writeFileSync(
      okPath,
      JSON.stringify({
        devmap_store: { current_schema_version: store },
        dc_store: { workbench_schema: workbench },
      }),
      "utf8",
    );
    expect(checkSchemaManifest(okPath, store, workbench).ok).toBe(true);

    // Old on purpose: numbers no vendored crate writes any more.
    const stalePath = path.join(dir, "stale.json");
    writeFileSync(
      stalePath,
      JSON.stringify({
        devmap_store: { current_schema_version: 29 },
        dc_store: { workbench_schema: 17 },
      }),
      "utf8",
    );
    const stale = checkSchemaManifest(stalePath, store, workbench);
    expect(stale.ok).toBe(false);
    expect(stale.errors.join("\n")).toContain("current_schema_version");
    expect(stale.errors.join("\n")).toContain("workbench_schema");
  });

  test.skipIf(FAKE_BIN_UNSUPPORTED)("CLI passes when go.mod is clean and devmap + schema manifest + dcstore match vendored schemas", () => {
    const dir = makeTempDir("waylode-sidecar-smoke-ok-");
    const store = readVendoredSchema();
    const workbench = readVendoredWorkbenchSchema();

    const goModPath = path.join(dir, "go.mod");
    writeFileSync(goModPath, "module github.com/bharathvbcr/Manvi/manvi\n\ngo 1.27.5\n", "utf8");

    const manifestPath = path.join(dir, "v1.json");
    writeFileSync(
      manifestPath,
      JSON.stringify({
        devmap_store: { current_schema_version: store },
        dc_store: { workbench_schema: workbench },
      }),
      "utf8",
    );

    const devmapBin = makeFakeBin(
      dir,
      "devmap",
      `if [ "$1" = "doctor" ]; then echo '{"expected_schema_version": ${store}, "version": "test"}'; exit 0; fi
if [ "$1" = "--version" ]; then echo 'devmap test (store schema ${store})'; exit 0; fi
exit 1`,
    );
    const dcstoreBin = makeFakeBin(
      dir,
      "dcstore",
      `if [ "$1" = "--version" ]; then echo '{"workbench_schema": ${workbench}}'; exit 0; fi
exit 1`,
    );

    const res = runScript([
      "--manvi-go-mod",
      goModPath,
      "--devmap-bin",
      devmapBin,
      "--schema-manifest",
      manifestPath,
      "--dcstore-bin",
      dcstoreBin,
      "--json",
    ]);
    expect(res.status).toBe(0);
    const parsed = JSON.parse(res.stdout);
    expect(parsed.ok).toBe(true);
    expect(parsed.vendored).toEqual({ store, workbench });
  });

  test.skipIf(FAKE_BIN_UNSUPPORTED)("CLI fails when go.mod contains a replace directive or schema mismatches", () => {
    const dir = makeTempDir("waylode-sidecar-smoke-fail-");
    const store = readVendoredSchema();
    const workbench = readVendoredWorkbenchSchema();

    const badGoMod = path.join(dir, "go.mod");
    writeFileSync(
      badGoMod,
      "module github.com/bharathvbcr/Manvi/manvi\n\nreplace github.com/bharathvbcr/gusset => ../../gusset\n",
      "utf8",
    );

    // Old on purpose, here and in the fake devmap below: both must be refused.
    const badManifest = path.join(dir, "v1.json");
    writeFileSync(
      badManifest,
      JSON.stringify({
        devmap_store: { current_schema_version: 29 },
        dc_store: { workbench_schema: 17 },
      }),
      "utf8",
    );

    const staleDevmap = makeFakeBin(
      dir,
      "devmap",
      `if [ "$1" = "doctor" ]; then echo '{"expected_schema_version": 29, "version": "old"}'; exit 0; fi
if [ "$1" = "--version" ]; then echo 'devmap old (store schema 29)'; exit 0; fi
exit 1`,
    );

    const res = runScript([
      "--manvi-go-mod",
      badGoMod,
      "--devmap-bin",
      staleDevmap,
      "--schema-manifest",
      badManifest,
      "--json",
    ]);
    expect(res.status).toBe(1);
    const parsed = JSON.parse(res.stdout);
    expect(parsed.ok).toBe(false);
    expect(parsed.vendored).toEqual({ store, workbench });
    expect(parsed.failures.join("\n")).toContain("replace directive");
    expect(parsed.failures.join("\n")).toContain("devmap store schema 29");
    expect(parsed.failures.join("\n")).toContain("workbench_schema=17");
  });

  function makeMatchingManviContracts(root: string): void {
    for (const rel of MANVI_CONTRACT_FILES) {
      const dest = path.join(root, rel);
      mkdirSync(path.dirname(dest), { recursive: true });
      copyFileSync(path.join(REPO, rel), dest);
    }
  }

  test("checkManviContracts passes when all shared contracts match byte-for-byte", () => {
    const manviRoot = makeTempDir("waylode-manvi-contracts-ok-");
    makeMatchingManviContracts(manviRoot);

    const result = checkManviContracts(manviRoot);
    expect(result.ok).toBe(true);
    expect(result.errors).toEqual([]);
    expect(result.files).toHaveLength(MANVI_CONTRACT_FILES.length);
  });

  test("checkManviContracts fails on serve.ops.schema.json mismatch", () => {
    const manviRoot = makeTempDir("waylode-manvi-serve-drift-");
    makeMatchingManviContracts(manviRoot);

    const servePath = path.join(manviRoot, "packages/shared-contracts/serve.ops.schema.json");
    writeFileSync(servePath, `${readFileSync(servePath, "utf8")}\n`, "utf8");

    const result = checkManviContracts(manviRoot);
    expect(result.ok).toBe(false);
    expect(result.errors.join("\n")).toContain("packages/shared-contracts/serve.ops.schema.json");
  });

  test("checkManviContracts fails on manifest.json digest mismatch", () => {
    const manviRoot = makeTempDir("waylode-manvi-manifest-drift-");
    makeMatchingManviContracts(manviRoot);

    const manifestPath = path.join(manviRoot, "packages/shared-contracts/manifest.json");
    const doc = JSON.parse(readFileSync(manifestPath, "utf8"));
    doc.digest = "0".repeat(64);
    writeFileSync(manifestPath, `${JSON.stringify(doc, null, 2)}\n`, "utf8");

    const result = checkManviContracts(manviRoot);
    expect(result.ok).toBe(false);
    expect(result.errors.join("\n")).toContain("packages/shared-contracts/manifest.json");
  });

  describe("the contract manifests of two versions", () => {
    const manifest = (files: Record<string, string>, change: object = {}) => {
      const doc = { package: "@bharathvbcr/shared-contracts", version: "1.0.0", files };
      return JSON.stringify({ ...doc, digest: computeManifestDigest(doc), ...change });
    };
    const [a, b, c] = ["a", "b", "c"].map((digit) => digit.repeat(64));
    const manvi = manifest({ "one.json": a, "two.json": b });

    test("agree when they list the same, also under another version", () => {
      expect(manifestContradictions(manvi, manifest({ "one.json": a, "two.json": b }, { version: "9.0.0" }))).toEqual([]);
    });

    test("agree when there are more contracts here", () => {
      expect(manifestContradictions(manvi, manifest({ "one.json": a, "two.json": b, "new/v1.json": c }))).toEqual([]);
    });

    test("contradict each other when one is missing here", () => {
      expect(manifestContradictions(manvi, manifest({ "one.json": a, "new/v1.json": c }))).toEqual(["two.json is missing here"]);
    });

    test("contradict each other when one is different", () => {
      expect(manifestContradictions(manvi, manifest({ "one.json": a, "two.json": c }))).toEqual([
        `two.json local sha256=${c} != Manvi sha256=${b}`,
      ]);
    });

    test("are refused when Manvi's cannot be trusted or read", () => {
      const local = manifest({ "one.json": a });
      expect(manifestContradictions(manifest({ "one.json": a }, { digest: c }), local)).toEqual([
        "Manvi's digest is not that of the files it lists",
      ]);
      expect(manifestContradictions(manifest({}), local)).toEqual(["Manvi's lists no files"]);
      expect(manifestContradictions("{", local)[0]).toMatch(/^not JSON/);
      expect(manifestContradictions(manifest({ "one.json": a }, { package: "other" }), local)[0]).toMatch(/^package /);
    });
  });

  test("CLI --manvi-root passes on parity and fails on serve schema or manifest drift", () => {
    const manviRoot = makeTempDir("waylode-manvi-cli-parity-");
    makeMatchingManviContracts(manviRoot);
    // Nothing on PATH: a devmap installed on this machine may have another schema.
    const noTools = makeTempDir("waylode-no-tools-");

    const okRes = runScript(["--manvi-root", manviRoot, "--allow-missing-devmap", "--json"], noTools);
    expect(okRes.status).toBe(0);
    expect(JSON.parse(okRes.stdout).ok).toBe(true);

    const manifestPath = path.join(manviRoot, "packages/shared-contracts/manifest.json");
    const doc = JSON.parse(readFileSync(manifestPath, "utf8"));
    doc.digest = "f".repeat(64);
    writeFileSync(manifestPath, `${JSON.stringify(doc, null, 2)}\n`, "utf8");

    const failRes = runScript(["--manvi-root", manviRoot, "--allow-missing-devmap", "--json"], noTools);
    expect(failRes.status).toBe(1);
    const parsed = JSON.parse(failRes.stdout);
    expect(parsed.ok).toBe(false);
    expect(parsed.failures.join("\n")).toContain("packages/shared-contracts/manifest.json");
  });
});
