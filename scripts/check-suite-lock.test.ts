import { readFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  LINUX_SUITE_BINARIES,
  REQUIRED_TARGETS,
  SUITE_BINARIES,
  UNIX_SUITE_BINARIES,
  buildSuiteLock,
  checkRepositorySuiteLock,
  expectedSuiteBinaries,
  isSyntheticSha256,
  readSidecarPins,
  readSuiteSchemas,
  suiteArchiveName,
  validateSuiteLock,
} from "./check-suite-lock.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const CHECK_SCRIPT = fileURLToPath(new URL("./check-suite-lock.mjs", import.meta.url));

function makeValidLock() {
  const version = "0.2.0-beta.2";
  const tag = `v${version}`;
  const assets = REQUIRED_TARGETS.map((target) => {
    const name = suiteArchiveName(version, target);
    const digest = createHash("sha256").update(`fixture-bytes:${tag}:${name}`).digest("hex");
    return { name, digest: `sha256:${digest}` };
  });
  return buildSuiteLock({
    repo: "bharathvbcr/WayLode",
    tag,
    assets,
    schemas: readSuiteSchemas(REPO_ROOT),
    pins: readSidecarPins(REPO_ROOT),
  });
}

describe("suite-lock.json contract and validator", () => {
  it("passes full structural, checksum, target, binary, pin, and schema-compatibility validation", () => {
    const lock = makeValidLock();
    expect(validateSuiteLock(lock)).toEqual([]);
    expect(SUITE_BINARIES).toHaveLength(16);
    expect(SUITE_BINARIES).toContain("waylode-rustc");
    expect(SUITE_BINARIES).toContain("dc-compat");
    expect(LINUX_SUITE_BINARIES).toEqual(["manvi-proxy-bridge"]);
    expect(UNIX_SUITE_BINARIES).toEqual(["waylode-cred-broker"]);
    expect(REQUIRED_TARGETS).toHaveLength(5);
    expect(REQUIRED_TARGETS.filter((target) => target.endsWith("-apple-darwin"))).toEqual(["aarch64-apple-darwin"]);
    for (const target of REQUIRED_TARGETS) {
      const bins = lock.targets[target].assets[0].binaries;
      if (target.includes("linux")) {
        expect(bins).toHaveLength(18);
        expect(bins).toContain("manvi-proxy-bridge");
        expect(bins).toContain("waylode-cred-broker");
      } else if (target.includes("darwin")) {
        expect(bins).toHaveLength(17);
        expect(bins).toContain("waylode-cred-broker");
        expect(bins).not.toContain("manvi-proxy-bridge");
      } else {
        expect(bins).toHaveLength(16);
        expect(bins).not.toContain("manvi-proxy-bridge");
        expect(bins).not.toContain("waylode-cred-broker");
      }
      expect(bins).toEqual(expectedSuiteBinaries(target));
    }
    expect(lock.components.devcouncil.rev).toMatch(/^[0-9a-f]{40}$/);
    expect(lock.components.manvi.rev).toMatch(/^[0-9a-f]{40}$/);
    expect(Object.keys(lock.targets).sort()).toEqual([...REQUIRED_TARGETS].sort());
  });

  it("passes repository-level suite lockfile compatibility checks without a committed placeholder", () => {
    const result = checkRepositorySuiteLock(REPO_ROOT);
    expect(result.ok).toBe(true);
    if (!result.ok) throw new Error(result.errors.join("; "));
    expect(result.pins.devmap_rev).toMatch(/^[0-9a-f]{40}$/);
    expect(result.pins.dc_compat_rev).toBe(result.pins.devmap_rev);
    expect(result.pins.manvi_rev).toMatch(/^[0-9a-f]{40}$/);
  });

  it("rejects cross-repo devmap_store_schema mismatch", () => {
    const lock = makeValidLock();
    lock.components.devcouncil.schemas.devmap_store_schema += 1;
    const errors = validateSuiteLock(lock);
    expect(errors.some((e) => e.includes("schema incompatibility") && e.includes("devmap_store_schema"))).toBe(true);
  });

  it("rejects cross-repo dc_store_schema mismatch", () => {
    const lock = makeValidLock();
    lock.components.manvi.schemas.dc_store_schema += 1;
    const errors = validateSuiteLock(lock);
    expect(errors.some((e) => e.includes("schema incompatibility") && e.includes("dc_store_schema"))).toBe(true);
  });

  it("rejects cross-repo workbench_schema mismatch", () => {
    const lock = makeValidLock();
    lock.components.waylode.schemas.workbench_schema += 1;
    const errors = validateSuiteLock(lock);
    expect(errors.some((e) => e.includes("schema incompatibility") && e.includes("workbench_schema"))).toBe(true);
  });

  it("rejects non-HTTPS asset URLs and all-zero or synthetic SHA-256 digests", () => {
    const syntheticDigests = [
      "0".repeat(64),
      "a".repeat(64),
      "ab".repeat(32),
      "0123456789abcdef".repeat(4),
      `${"1".repeat(63)}2`,
    ];
    for (const digest of syntheticDigests) {
      expect(isSyntheticSha256(digest), digest).toBe(true);
      const lock = makeValidLock();
      lock.targets["x86_64-unknown-linux-musl"].assets[0].sha256 = digest;
      const errors = validateSuiteLock(lock);
      expect(errors.some((e) => e.includes("synthetic") || e.includes("non-zero")), digest).toBe(true);
    }

    const lock = makeValidLock();
    lock.targets["x86_64-unknown-linux-musl"].assets[0].url =
      "http://github.com/bharathvbcr/WayLode/releases/download/v0.2.0-beta.2/waylode-suite-0.2.0-beta.2-x86_64-unknown-linux-musl.tar.gz";
    const errors = validateSuiteLock(lock);
    expect(errors.some((e) => e.includes("must be an https:// URL"))).toBe(true);
  });

  it("rejects missing required suite binaries and enforces Linux-only manvi-proxy-bridge", () => {
    const lock = makeValidLock();
    lock.targets["x86_64-unknown-linux-musl"].assets[0].binaries = expectedSuiteBinaries(
      "x86_64-unknown-linux-musl",
    ).filter((b) => b !== "dcredact");
    const errors = validateSuiteLock(lock);
    expect(errors.some((e) => e.includes('missing required suite binary "dcredact"'))).toBe(true);

    const missingBridge = makeValidLock();
    missingBridge.targets["aarch64-unknown-linux-musl"].assets[0].binaries = [...SUITE_BINARIES];
    expect(
      validateSuiteLock(missingBridge).some((e) => e.includes('missing required suite binary "manvi-proxy-bridge"')),
    ).toBe(true);

    const extraBridge = makeValidLock();
    extraBridge.targets["aarch64-apple-darwin"].assets[0].binaries = [
      ...SUITE_BINARIES,
      ...UNIX_SUITE_BINARIES,
      "manvi-proxy-bridge",
    ];
    expect(
      validateSuiteLock(extraBridge).some((e) => e.includes('unexpected binary "manvi-proxy-bridge"')),
    ).toBe(true);

    const missingBrokerDarwin = makeValidLock();
    missingBrokerDarwin.targets["aarch64-apple-darwin"].assets[0].binaries = [...SUITE_BINARIES];
    expect(
      validateSuiteLock(missingBrokerDarwin).some((e) => e.includes('missing required suite binary "waylode-cred-broker"')),
    ).toBe(true);

    const extraBrokerWindows = makeValidLock();
    extraBrokerWindows.targets["x86_64-pc-windows-msvc"].assets[0].binaries = [
      ...SUITE_BINARIES,
      "waylode-cred-broker",
    ];
    expect(
      validateSuiteLock(extraBrokerWindows).some((e) => e.includes('unexpected binary "waylode-cred-broker"')),
    ).toBe(true);
  });

  it("exits non-zero from the CLI when given a lockfile with a synthetic repeated-character SHA-256", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-suite-lock-cli-"));
    try {
      const validFile = path.join(dir, "valid-lock.json");
      const validLock = makeValidLock();
      writeFileSync(validFile, `${JSON.stringify(validLock, null, 2)}\n`, "utf8");
      const ok = spawnSync(process.execPath, [CHECK_SCRIPT, validFile], { encoding: "utf8" });
      expect(ok.status, ok.stderr).toBe(0);

      const badFile = path.join(dir, "synthetic-lock.json");
      const badLock = makeValidLock();
      badLock.targets["aarch64-pc-windows-msvc"].assets[0].sha256 = "f".repeat(64);
      writeFileSync(badFile, `${JSON.stringify(badLock, null, 2)}\n`, "utf8");
      const bad = spawnSync(process.execPath, [CHECK_SCRIPT, badFile], { encoding: "utf8" });
      expect(bad.status).not.toBe(0);
      expect(bad.stderr).toContain("synthetic");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

it("is the list the release stages and the installer expects", () => {
  const read = (file: string) => readFileSync(new URL(`../${file}`, import.meta.url), "utf8");
  const staged = /expected=\(([^)]+)\)/.exec(read(".github/workflows/release.yml"))?.[1].trim().split(/\s+/);
  const installed = /^SUITE_BINARIES="([^"$]+)"$/m.exec(read("distribution/install.sh"))?.[1].split(" ");
  expect(staged).toEqual([...SUITE_BINARIES]);
  expect(installed).toEqual([...SUITE_BINARIES]);
});
