// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import {
  loadContractJson,
  loadContractText,
  verifyLocalChecksums,
  verifyPinnedConsumer,
} from "./contracts-package.mjs";

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const tempDirs: string[] = [];

afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

function cloneConsumerSubset(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-contracts-pkg-"));
  tempDirs.push(dir);
  cpSync(path.join(REPO, "contracts"), path.join(dir, "contracts"), { recursive: true });
  mkdirSync(path.join(dir, "src-tauri", "src", "isolation"), { recursive: true });
  cpSync(
    path.join(REPO, "src-tauri", "src", "isolation", "v1.schema.json"),
    path.join(dir, "src-tauri", "src", "isolation", "v1.schema.json"),
  );
  mkdirSync(path.join(dir, "protocols", "test-paths"), { recursive: true });
  cpSync(
    path.join(REPO, "protocols", "test-paths", "v1.json"),
    path.join(dir, "protocols", "test-paths", "v1.json"),
  );
  return dir;
}

describe("pinned contract packages", () => {
  it("resolves all migrated contracts from locked, digest-verified packages", () => {
    const serveText = loadContractText("@bharathvbcr/manvi-contracts", "serve.ops.schema.json", REPO);
    expect(serveText).toContain("completeness_envelope");

    const devmapText = loadContractText("@bharathvbcr/devcouncil-contracts", "contracts/devmap.mcp.schema.json", REPO);
    expect(devmapText).toContain("devmap_repo_map");

    const isolation = loadContractJson<{ $defs: { isolationPosture: { default: string } } }>(
      "@bharathvbcr/devcouncil-contracts",
      "protocols/isolation/v1.schema.json",
      REPO,
    );
    expect(isolation.$defs.isolationPosture.default).toBe("contained");

    const testPaths = loadContractText("@bharathvbcr/devcouncil-contracts", "protocols/test-paths/v1.json", REPO);
    expect(testPaths).toContain("src/foo_tests.rs");
    expect(testPaths).toContain("src/foo.tests.ts");
    expect(testPaths).toContain("src/foo-tests.js");
  });

  it("verifies pinned packages and local CHECKSUMS cleanly in standalone mode", () => {
    const consumer = verifyPinnedConsumer(REPO);
    expect(consumer.errors).toEqual([]);
    expect(consumer.ok).toBe(true);
    expect(consumer.verifiedFiles).toBeGreaterThanOrEqual(9);

    const checksums = verifyLocalChecksums(REPO);
    expect(checksums.errors).toEqual([]);
    expect(checksums.ok).toBe(true);
    expect(checksums.count).toBeGreaterThanOrEqual(10);
  });

  it("fails closed when any materialized contract file is manually altered", () => {
    const clone = cloneConsumerSubset();
    expect(verifyPinnedConsumer(clone).ok).toBe(true);

    writeFileSync(path.join(clone, "src-tauri", "src", "isolation", "v1.schema.json"), "{}\n");
    const result = verifyPinnedConsumer(clone);
    expect(result.ok).toBe(false);
    expect(result.errors.some((e) => e.includes("src-tauri/src/isolation/v1.schema.json") && e.includes("was altered"))).toBe(true);
  });

  it("fails closed when a locked tarball is tampered with or an unpinned file is requested", () => {
    const clone = cloneConsumerSubset();
    const cacheRoot = mkdtempSync(path.join(tmpdir(), "gitpulse-contracts-cache-"));
    tempDirs.push(cacheRoot);

    expect(() =>
      loadContractText("@bharathvbcr/devcouncil-contracts", "protocols/unpinned.json", clone, { cacheRoot }),
    ).toThrow(/unpinned contract file/);

    writeFileSync(path.join(clone, "contracts", "packages", "manvi-contracts-0.0.6.tgz"), "tampered\n");
    expect(() =>
      loadContractText("@bharathvbcr/manvi-contracts", "serve.ops.schema.json", clone, { cacheRoot }),
    ).toThrow(/tarball SHA-256 mismatch/);
  });

  it("fails closed when a contract file in contracts/ is omitted from contracts/CHECKSUMS", () => {
    const clone = cloneConsumerSubset();
    const checksumsPath = path.join(clone, "contracts", "CHECKSUMS");
    const withoutDevmap = readFileSync(checksumsPath, "utf8")
      .split("\n")
      .filter((line) => !line.endsWith("devmap.mcp.schema.json"))
      .join("\n");
    writeFileSync(checksumsPath, withoutDevmap, "utf8");

    const result = verifyLocalChecksums(clone);
    expect(result.ok).toBe(false);
    expect(result.errors.some((e) => e.includes("contracts/devmap.mcp.schema.json is untracked"))).toBe(true);
  });
});
