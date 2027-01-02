// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFile } from "node:child_process";
import {
  chmodSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { promisify } from "node:util";
import { afterAll, describe, expect, it, vi } from "vitest";
import {
  ensureExtractedPackage,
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

    writeFileSync(path.join(clone, "contracts", "packages", "manvi-contracts-0.0.10.tgz"), "tampered\n");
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

describe("a contracts cache that lost files", () => {
  const PKG = "@bharathvbcr/devcouncil-contracts";
  const FILE = "contracts/devmap.mcp.schema.json";

  function extracted() {
    const cacheRoot = mkdtempSync(path.join(tmpdir(), "gitpulse-contracts-cache-"));
    tempDirs.push(cacheRoot);
    const { pkgDir } = ensureExtractedPackage(PKG, REPO, { cacheRoot });
    return { cacheRoot, pkgDir, extractRoot: path.dirname(pkgDir), good: readFileSync(path.join(pkgDir, FILE), "utf8") };
  }

  function removeFiles(dir: string) {
    for (const dirent of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, dirent.name);
      if (dirent.isDirectory()) removeFiles(full);
      else rmSync(full);
    }
  }

  const load = (cacheRoot: string) => loadContractText(PKG, FILE, REPO, { cacheRoot });

  it("is filled in again when only the folders are left", () => {
    const { cacheRoot, extractRoot, good } = extracted();
    removeFiles(extractRoot);
    expect(load(cacheRoot)).toBe(good);
    expect(readdirSync(cacheRoot)).toEqual([path.basename(extractRoot)]);
  });

  it.each(["CHECKSUMS", FILE])("gets a missing %s back", (rel) => {
    const { cacheRoot, pkgDir, good } = extracted();
    rmSync(path.join(pkgDir, rel));
    expect(load(cacheRoot)).toBe(good);
    expect(existsSync(path.join(pkgDir, rel))).toBe(true);
  });

  it.each(["CHECKSUMS", FILE])("replaces a changed %s", (rel) => {
    const { cacheRoot, pkgDir, good } = extracted();
    const before = readFileSync(path.join(pkgDir, rel), "utf8");
    writeFileSync(path.join(pkgDir, rel), "{}\n");
    expect(load(cacheRoot)).toBe(good);
    expect(readFileSync(path.join(pkgDir, rel), "utf8")).toBe(before);
  });

  it("still refuses a tarball that does not match its pin", () => {
    const { cacheRoot, extractRoot } = extracted();
    removeFiles(extractRoot);
    const clone = cloneConsumerSubset();
    writeFileSync(path.join(clone, "contracts", "packages", "devcouncil-contracts-0.2.5.tgz"), "tampered\n");
    expect(() => loadContractText(PKG, FILE, clone, { cacheRoot })).toThrow(/tarball SHA-256 mismatch/);
  });

  it("does not follow a link out of the cache", () => {
    const { cacheRoot, pkgDir } = extracted();
    const outside = mkdtempSync(path.join(tmpdir(), "gitpulse-contracts-outside-"));
    tempDirs.push(outside);
    rmSync(path.join(pkgDir, "contracts"), { recursive: true });
    symlinkSync(outside, path.join(pkgDir, "contracts"), "junction");
    expect(() => load(cacheRoot)).toThrow(/neither a file nor a folder/);
    expect(readdirSync(outside)).toEqual([]);
  });

  it("leaves a folder holding something else as it is, and says so", () => {
    const { cacheRoot, pkgDir } = extracted();
    rmSync(path.join(pkgDir, "CHECKSUMS"));
    writeFileSync(path.join(pkgDir, "not-ours.txt"), "keep\n");
    expect(() => load(cacheRoot)).toThrow(/not-ours\.txt, which the package does not/);
    expect(readFileSync(path.join(pkgDir, "not-ours.txt"), "utf8")).toBe("keep\n");
    expect(existsSync(path.join(pkgDir, "CHECKSUMS"))).toBe(false);
  });

  it("says which file it replaced, and nothing for one that was only missing", () => {
    const { cacheRoot, pkgDir, good } = extracted();
    const written = vi.spyOn(process.stderr, "write").mockReturnValue(true);
    // `tar`'s own (empty) stderr is passed through the same stream.
    const said = () => written.mock.calls.map(([line]) => String(line)).filter((line) => line !== "");
    try {
      rmSync(path.join(pkgDir, FILE));
      expect(load(cacheRoot)).toBe(good);
      expect(said()).toEqual([]);
      writeFileSync(path.join(pkgDir, FILE), "{}\n");
      expect(load(cacheRoot)).toBe(good);
      expect(said()).toEqual([expect.stringContaining(`replaced ${path.join(pkgDir, FILE)},`)]);
    } finally {
      written.mockRestore();
    }
  });

  it("refuses a cache folder that is a link", () => {
    const { cacheRoot } = extracted();
    const holder = mkdtempSync(path.join(tmpdir(), "gitpulse-contracts-link-"));
    tempDirs.push(holder);
    const link = path.join(holder, "cache");
    symlinkSync(cacheRoot, link, "junction");
    expect(() => load(link)).toThrow(/is not a folder/);
  });

  it.skipIf(process.getuid === undefined)("refuses a cache folder others can write", () => {
    const { cacheRoot } = extracted();
    for (const mode of [0o770, 0o702]) {
      chmodSync(cacheRoot, mode);
      expect(() => load(cacheRoot)).toThrow(/writable by group or others/);
    }
  });

  it.skipIf(process.getuid === undefined)("refuses a cache folder that belongs to another user", () => {
    const { cacheRoot } = extracted();
    const mine = process.getuid!();
    const asAnother = vi.spyOn(process, "getuid").mockReturnValue(mine + 1);
    try {
      expect(() => load(cacheRoot)).toThrow(/belongs to another user/);
    } finally {
      asAnother.mockRestore();
    }
  });

  it("serves several processes repairing it at once", async () => {
    const { cacheRoot, extractRoot, good } = extracted();
    removeFiles(extractRoot);
    const moduleUrl = pathToFileURL(path.join(REPO, "scripts", "contracts-package.mjs")).href;
    // Under `node -e`, the arguments after the script start at `process.argv[1]`.
    const script =
      "const [moduleUrl, pkg, file, repo, cacheRoot] = process.argv.slice(1); " +
      "import(moduleUrl).then((m) => process.stdout.write(m.loadContractText(pkg, file, repo, { cacheRoot })))";
    const args = ["-e", script, moduleUrl, PKG, FILE, REPO, cacheRoot];
    const run = () => promisify(execFile)(process.execPath, args, { maxBuffer: 8 * 1024 * 1024, timeout: 60_000 });
    const results = await Promise.all(Array.from({ length: 6 }, run));
    for (const { stdout } of results) expect(stdout).toBe(good);
    expect(readdirSync(cacheRoot)).toEqual([path.basename(extractRoot)]);
  }, 120_000);
});
