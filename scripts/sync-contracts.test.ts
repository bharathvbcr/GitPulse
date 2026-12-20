// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { CONTRACT_OWNERSHIP, sharedContractRows } from "./check-schema-parity.mjs";
import {
  parseArgs,
  renderChecksums,
  syncContracts,
  usage,
  verifyChecksumsCompleteness,
} from "./sync-contracts.mjs";

const tempDirs: string[] = [];
afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

function writeFile(root: string, rel: string, body: string) {
  const full = path.join(root, rel);
  mkdirSync(path.dirname(full), { recursive: true });
  writeFileSync(full, body, "utf8");
}

describe("sync-contracts", () => {
  it("copies canonical files to consumers, regenerates CHECKSUMS, and is idempotent", () => {
    const root = mkdtempSync(path.join(tmpdir(), "waylode-sync-contracts-"));
    tempDirs.push(root);
    const dc = path.join(root, "DevCouncil");
    const manvi = path.join(root, "Manvi");
    const gp = path.join(root, "GitPulse");
    const checkouts = { DevCouncil: dc, Manvi: manvi, GitPulse: gp };

    for (const entry of CONTRACT_OWNERSHIP.contracts) {
      writeFile(checkouts[entry.owner.repo], entry.owner.path, `canonical:${entry.id}\n`);
      for (const consumer of entry.consumers) {
        writeFile(checkouts[consumer.repo], consumer.path, `stale:${entry.id}\n`);
      }
    }
    // Add a locally-owned contract in GitPulse to ensure CHECKSUMS includes it too.
    writeFile(gp, "contracts/edition-boundary.schema.json", '{"local":true}\n');
    writeFile(gp, "contracts/CHECKSUMS", "");
    writeFile(manvi, "contracts/CHECKSUMS", "");

    // --check reports drift without modifying files.
    const dryRun = syncContracts({ checkouts, checkOnly: true });
    expect(dryRun.ok).toBe(false);
    expect(dryRun.updated.length).toBeGreaterThan(0);
    expect(readFileSync(path.join(gp, "packages/shared-contracts/serve.ops.schema.json"), "utf8")).toBe("stale:serve.ops.schema.json\n");

    // Actual sync copies all files and regenerates CHECKSUMS.
    const applied = syncContracts({ checkouts });
    expect(applied.ok).toBe(true);
    expect(applied.errors).toEqual([]);
    expect(sharedContractRows(checkouts).every((r) => r.verdict === "match")).toBe(true);
    expect(verifyChecksumsCompleteness(path.join(gp, "contracts"))).toEqual([]);
    expect(verifyChecksumsCompleteness(path.join(manvi, "contracts"))).toEqual([]);
    expect(readFileSync(path.join(gp, "contracts/CHECKSUMS"), "utf8")).toContain("devmap.mcp.schema.json");
    expect(readFileSync(path.join(gp, "contracts/CHECKSUMS"), "utf8")).toContain("edition-boundary.schema.json");

    // Second run under --check is clean and idempotent.
    const second = syncContracts({ checkouts, checkOnly: true });
    expect(second.ok).toBe(true);
    expect(second.updated).toEqual([]);
    expect(second.checksumsUpdated).toEqual([]);
  });

  it("fails CHECKSUMS completeness verification when an unlisted file is added to contracts/", () => {
    const root = mkdtempSync(path.join(tmpdir(), "waylode-checksums-complete-"));
    tempDirs.push(root);
    const contractsDir = path.join(root, "contracts");
    writeFile(root, "contracts/a.json", '{"a":1}\n');
    writeFile(root, "contracts/CHECKSUMS", renderChecksums(contractsDir));
    expect(verifyChecksumsCompleteness(contractsDir)).toEqual([]);

    writeFile(root, "contracts/unlisted.schema.json", '{"extra":true}\n');
    const problems = verifyChecksumsCompleteness(contractsDir);
    expect(problems.some((p) => p.includes("unlisted.schema.json: not recorded"))).toBe(true);
  });

  it("parses CLI flags and refuses unknown options", () => {
    expect(parseArgs(["--check", "--json", "--repo", "GitPulse"])).toEqual({
      checkOnly: true,
      json: true,
      repos: new Set(["GitPulse"]),
    });
    expect(parseArgs(["--repo", "Unknown"])).toHaveProperty("error");
    expect(parseArgs(["--bogus"])).toHaveProperty("error");
    expect(usage()).toContain("sync-contracts");
  });
});
