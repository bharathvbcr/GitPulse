import { afterEach, describe, expect, test } from "vitest";
import { spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { readVendoredSchema } from "./check-vendor-schema.mjs";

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

describe("check-vendor-schema (dc-parity wrapper)", () => {
  test("readVendoredSchema reads CURRENT_SCHEMA_VERSION via dc-parity", () => {
    const v = readVendoredSchema();
    expect(Number.isInteger(v)).toBe(true);
    expect(v).toBeGreaterThan(0);
  });

  test.skipIf(FAKE_BIN_UNSUPPORTED)("CLI exits 0 when store, extract, and lease match and 1 when any of them disagree", () => {
    const probe = runScript(["--allow-missing-cli", "--json"], "");
    expect(probe.status).toBe(0);
    const { store, extract, lease } = JSON.parse(probe.stdout).vendored_schemas;

    const matching = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${store}, "version": "test"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap test (store schema ${store}, extract schema ${extract}, stack lease format ${lease})'
  exit 0
fi
exit 1
`);
    const okRun = runScript(["--json"], `${matching.dir}:/usr/bin:/bin`);
    expect(okRun.status).toBe(0);
    const okJson = JSON.parse(okRun.stdout);
    expect(okJson.ok).toBe(true);
    expect(okJson.vendored).toBe(store);
    expect(okJson.cli.expected).toBe(store);
    expect(okJson.cli.extract).toBe(extract);
    expect(okJson.cli.lease).toBe(lease);

    // Store mismatch -> exit 1
    const storeMismatch = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${store + 1}, "version": "future"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap future (store schema ${store + 1}, extract schema ${extract}, stack lease format ${lease})'
  exit 0
fi
exit 1
`);
    const storeFail = runScript(["--json"], `${storeMismatch.dir}:/usr/bin:/bin`);
    expect(storeFail.status).toBe(1);
    expect(JSON.parse(storeFail.stdout).ok).toBe(false);

    // Extract mismatch -> exit 1
    const extractMismatch = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${store}, "version": "future"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap future (store schema ${store}, extract schema ${extract + 1}, stack lease format ${lease})'
  exit 0
fi
exit 1
`);
    const extractFail = runScript(["--json"], `${extractMismatch.dir}:/usr/bin:/bin`);
    expect(extractFail.status).toBe(1);
    expect(JSON.parse(extractFail.stdout).ok).toBe(false);

    // Lease mismatch -> exit 1
    const leaseMismatch = makeFakeDevmap(`
if [ "$1" = "doctor" ]; then
  echo '{"expected_schema_version": ${store}, "version": "future"}'
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo 'devmap future (store schema ${store}, extract schema ${extract}, stack lease format ${lease + 1})'
  exit 0
fi
exit 1
`);
    const leaseFail = runScript(["--json"], `${leaseMismatch.dir}:/usr/bin:/bin`);
    expect(leaseFail.status).toBe(1);
    expect(JSON.parse(leaseFail.stdout).ok).toBe(false);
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
