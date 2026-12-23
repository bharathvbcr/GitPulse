// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { computeManifestDigest, sha256Hex } from "../packages/shared-contracts/index.mjs";
import { syncSharedContracts } from "./sync-release-train-contracts.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));

describe("sync-release-train-contracts", () => {
  it("propagates a bumped @bharathvbcr/shared-contracts manifest cleanly across GitPulse", () => {
    const upstream = fs.mkdtempSync(path.join(os.tmpdir(), "gitpulse-upstream-contracts-"));
    const consumer = fs.mkdtempSync(path.join(os.tmpdir(), "gitpulse-consumer-contracts-"));
    try {
      fs.cpSync(path.join(REPO_ROOT, "packages/shared-contracts"), path.join(upstream, "packages/shared-contracts"), {
        recursive: true,
      });
      fs.cpSync(path.join(REPO_ROOT, "protocols/schema-versions"), path.join(upstream, "protocols/schema-versions"), {
        recursive: true,
      });
      fs.cpSync(path.join(REPO_ROOT, "packages/shared-contracts"), path.join(consumer, "packages/shared-contracts"), {
        recursive: true,
      });
      fs.cpSync(path.join(REPO_ROOT, "protocols/schema-versions"), path.join(consumer, "protocols/schema-versions"), {
        recursive: true,
      });

      const upPkgPath = path.join(upstream, "packages/shared-contracts/package.json");
      const upPkg = JSON.parse(fs.readFileSync(upPkgPath, "utf8"));
      upPkg.version = "1.0.1";
      fs.writeFileSync(upPkgPath, `${JSON.stringify(upPkg, null, 2)}\n`);

      const upManPath = path.join(upstream, "packages/shared-contracts/manifest.json");
      const upMan = JSON.parse(fs.readFileSync(upManPath, "utf8"));
      upMan.version = "1.0.1";
      upMan.digest = computeManifestDigest(upMan);
      fs.writeFileSync(upManPath, `${JSON.stringify(upMan, null, 2)}\n`);

      const res = syncSharedContracts({
        root: consumer,
        upstreamDir: upstream,
        expectedVersion: "1.0.1",
        expectedManifestDigest: upMan.digest,
        expectedSchemaVersionsDigest: upMan.files["schema-versions/v1.json"],
        expectedReleaseTrainDigest: upMan.files["release-train/v1.json"],
      });

      expect(res.ok).toBe(true);
      expect(res.version).toBe("1.0.1");
      expect(res.digest).toBe(upMan.digest);
      expect(res.release_train_digest).toBe(upMan.files["release-train/v1.json"]);
      expect(res.updated).toContain("packages/shared-contracts/manifest.json");
      expect(res.updated).toContain("protocols/release-train/v1.json");
      expect(
        sha256Hex(fs.readFileSync(path.join(consumer, "protocols/schema-versions/v1.json"))),
      ).toBe(upMan.files["schema-versions/v1.json"]);
      expect(
        sha256Hex(fs.readFileSync(path.join(consumer, "protocols/release-train/v1.json"))),
      ).toBe(upMan.files["release-train/v1.json"]);

      expect(() =>
        syncSharedContracts({
          root: consumer,
          upstreamDir: upstream,
          expectedManifestDigest: "0".repeat(64),
        }),
      ).toThrow(/expected contracts_manifest_digest/);

      // Fail closed, with nothing written, when the golden vectors are missing
      // upstream or package.json disagrees with the manifest.
      const before = fs.readFileSync(path.join(consumer, "packages/shared-contracts/manifest.json"));
      const goldenPath = path.join(upstream, "protocols/schema-versions/compat-golden-vectors.json");
      const golden = fs.readFileSync(goldenPath);
      fs.rmSync(goldenPath);
      expect(() => syncSharedContracts({ root: consumer, upstreamDir: upstream })).toThrow(
        /missing protocols\/schema-versions\/compat-golden-vectors\.json/,
      );
      fs.writeFileSync(goldenPath, golden);
      upPkg.version = "1.0.2";
      fs.writeFileSync(upPkgPath, `${JSON.stringify(upPkg, null, 2)}\n`);
      expect(() => syncSharedContracts({ root: consumer, upstreamDir: upstream })).toThrow(
        /package\.json version 1\.0\.2 differs/,
      );
      expect(fs.readFileSync(path.join(consumer, "packages/shared-contracts/manifest.json"))).toEqual(before);
    } finally {
      fs.rmSync(upstream, { recursive: true, force: true });
      fs.rmSync(consumer, { recursive: true, force: true });
    }
  });
});
