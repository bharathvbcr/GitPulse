import { afterEach, describe, expect, test } from "vitest";
import { spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  readCliSchema,
  readVendoredSchema,
  readVendoredSchemas,
  versionToken,
} from "./check-vendor-schema.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SCRIPT = path.join(REPO, "scripts", "check-vendor-schema.mjs");
const dirs: string[] = [];

afterEach(() => {
  while (dirs.length > 0) {
    const dir = dirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

function makeFakeDevmap(scriptBody: string): { dir: string; bin: string } {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-vendor-schema-"));
  dirs.push(dir);
  const bin = path.join(dir, "devmap");
  writeFileSync(bin, `#!/bin/sh\n${scriptBody}\n`, "utf8");
  chmodSync(bin, 0o755);
  return { dir, bin };
}

function runScript(args: string[], pathEnv: string) {
  return spawnSync(process.execPath, [SCRIPT, ...args], {
    cwd: REPO,
    encoding: "utf8",
    env: { ...process.env, PATH: pathEnv },
  });
}

// The fake devmap is a shell script with no extension, which Windows cannot spawn.
const FAKE_BIN_UNSUPPORTED = process.platform === "win32";

describe("check-vendor-schema", () => {
  test("readVendoredSchema reads CURRENT_SCHEMA_VERSION from vendored devmap-store", () => {
    const v = readVendoredSchema();
    expect(Number.isInteger(v)).toBe(true);
    expect(v).toBeGreaterThan(0);
  });

  test("readVendoredSchemas reads store, extract, and lease versions from vendored crates", () => {
    const schemas = readVendoredSchemas();
    expect(Number.isInteger(schemas.store)).toBe(true);
    expect(schemas.store).toBeGreaterThan(0);
    expect(Number.isInteger(schemas.extract)).toBe(true);
    expect(schemas.extract).toBeGreaterThan(0);
    expect(Number.isInteger(schemas.lease)).toBe(true);
    expect(schemas.lease).toBeGreaterThan(0);
  });

  test("versionToken parses standalone tokens and rejects glued or conflicting tokens", () => {
    expect(
      versionToken("devmap 0.9 (store schema 29, extract schema 102, stack lease format 2)", "extract schema"),
    ).toBe(102);
    expect(
      versionToken("devmap 0.9 (store schema 29, extract schema 102, stack lease format 2)", "stack lease format"),
    ).toBe(2);
    expect(versionToken("/tmp/extract schema 102/bin", "extract schema")).toBeNull();
    expect(versionToken("stack lease format 2a", "stack lease format")).toBeNull();
    expect(versionToken("extract schema 100, extract schema 102", "extract schema")).toBeNull();
    expect(versionToken("extract schema 102, extract schema 102", "extract schema")).toBe(102);
  });

  test.skipIf(FAKE_BIN_UNSUPPORTED)("readCliSchema prefers doctor --json and augments extract/lease from --version", () => {
    const { bin } = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": 29, "code_graph_schema_version": 4, "version": "0.9.1"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap 0.9.1 (store schema 29, extract schema 102, stack lease format 2)'
  exit 0
fi
exit 1
`);
    const cli = readCliSchema(bin);
    expect(cli.available).toBe(true);
    expect(cli.expected).toBe(29);
    expect(cli.extract).toBe(102);
    expect(cli.lease).toBe(2);
    expect(cli.source).toBe("doctor");
  });

  test.skipIf(FAKE_BIN_UNSUPPORTED)("readCliSchema falls back to --version when doctor fails", () => {
    const { bin } = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  exit 2
fi
if [ "$1" = "--version" ]; then
  echo 'devmap 0.8.0 (store schema 27, extract schema 99)'
  exit 0
fi
exit 1
`);
    const cli = readCliSchema(bin);
    expect(cli.available).toBe(true);
    expect(cli.expected).toBe(27);
    expect(cli.extract).toBe(99);
    expect(cli.lease).toBeNull();
    expect(cli.source).toBe("version");
  });

  test("readCliSchema reports unavailable when the binary is missing", () => {
    const missing = readCliSchema("/nonexistent/path/to/devmap-missing");
    expect(missing.available).toBe(false);
  });

  test.skipIf(FAKE_BIN_UNSUPPORTED)("readCliSchema reports unavailable when the output is unparseable", () => {
    const { bin } = makeFakeDevmap(`
if [ "$1" = "--version" ]; then
  echo 'devmap unknown'
  exit 0
fi
exit 1
`);
    const bad = readCliSchema(bin);
    expect(bad.available).toBe(false);
    expect(bad.reason).toContain("could not parse schema");
  });

  test.skipIf(FAKE_BIN_UNSUPPORTED)("CLI exits 0 on schema match and 1 on store, extract, lease mismatch or omission", () => {
    const vendored = readVendoredSchemas();

    const matching = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${vendored.store}, "version": "test"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap test (store schema ${vendored.store}, extract schema ${vendored.extract}, stack lease format ${vendored.lease})'
  exit 0
fi
exit 1
`);
    const okRun = runScript(["--json"], `${matching.dir}:/usr/bin:/bin`);
    expect(okRun.status).toBe(0);
    const okJson = JSON.parse(okRun.stdout);
    expect(okJson.ok).toBe(true);
    expect(okJson.vendored).toBe(vendored.store);
    expect(okJson.vendoredSchemas).toEqual(vendored);
    expect(okJson.cli.expected).toBe(vendored.store);
    expect(okJson.cli.extract).toBe(vendored.extract);
    expect(okJson.cli.lease).toBe(vendored.lease);

    const storeMismatch = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${vendored.store + 1}, "version": "future"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap future (store schema ${vendored.store + 1}, extract schema ${vendored.extract}, stack lease format ${vendored.lease})'
  exit 0
fi
exit 1
`);
    const failStore = runScript(["--json"], `${storeMismatch.dir}:/usr/bin:/bin`);
    expect(failStore.status).toBe(1);
    const failStoreJson = JSON.parse(failStore.stdout);
    expect(failStoreJson.ok).toBe(false);
    expect(failStoreJson.vendored).toBe(vendored.store);
    expect(failStoreJson.cli.expected).toBe(vendored.store + 1);

    const extractMismatch = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${vendored.store}, "version": "stale-extract"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap stale-extract (store schema ${vendored.store}, extract schema ${vendored.extract - 1}, stack lease format ${vendored.lease})'
  exit 0
fi
exit 1
`);
    const failExtract = runScript(["--json"], `${extractMismatch.dir}:/usr/bin:/bin`);
    expect(failExtract.status).toBe(1);
    const failExtractJson = JSON.parse(failExtract.stdout);
    expect(failExtractJson.ok).toBe(false);
    expect(failExtractJson.mismatches.join(" ")).toContain("extract schema");

    const leaseMismatch = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${vendored.store}, "version": "stale-lease"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap stale-lease (store schema ${vendored.store}, extract schema ${vendored.extract}, stack lease format ${vendored.lease + 1})'
  exit 0
fi
exit 1
`);
    const failLease = runScript(["--json"], `${leaseMismatch.dir}:/usr/bin:/bin`);
    expect(failLease.status).toBe(1);
    const failLeaseJson = JSON.parse(failLease.stdout);
    expect(failLeaseJson.ok).toBe(false);
    expect(failLeaseJson.mismatches.join(" ")).toContain("stack lease format");

    const missingTokens = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${vendored.store}, "version": "old-devmap"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap old-devmap (store schema ${vendored.store})'
  exit 0
fi
exit 1
`);
    const failMissingTokens = runScript(["--json"], `${missingTokens.dir}:/usr/bin:/bin`);
    expect(failMissingTokens.status).toBe(1);
    const failMissingJson = JSON.parse(failMissingTokens.stdout);
    expect(failMissingJson.ok).toBe(false);
    expect(failMissingJson.mismatches.join(" ")).toContain("extract schema: unverifiable");
    expect(failMissingJson.mismatches.join(" ")).toContain("stack lease format: unverifiable");
  });

  test("CLI enforces --allow-missing-cli and rejects unknown flags", () => {
    const emptyDir = mkdtempSync(path.join(tmpdir(), "waylode-empty-path-"));
    dirs.push(emptyDir);

    const failMissing = runScript(["--json"], emptyDir);
    expect(failMissing.status).toBe(1);
    expect(JSON.parse(failMissing.stdout).ok).toBe(false);

    const allowMissing = runScript(["--allow-missing-cli", "--json"], emptyDir);
    expect(allowMissing.status).toBe(0);
    const parsed = JSON.parse(allowMissing.stdout);
    expect(parsed.ok).toBe(true);
    expect(parsed.cli.available).toBe(false);

    const badFlag = runScript(["--bogus-flag"], emptyDir);
    expect(badFlag.status).toBe(2);

    const help = runScript(["--help"], emptyDir);
    expect(help.status).toBe(0);
    expect(help.stdout).toContain("check-vendor-schema");
  });
});
