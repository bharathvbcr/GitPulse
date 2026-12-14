import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  applyPinSync,
  readVendoredStoreSchema,
  renderPinnedReleasesConst,
  selectDevmapPins,
  validateCompatManifest,
} from "./sync-devcouncil-pin.mjs";

function sampleManifest(overrides = {}) {
  return {
    schema_version: 1,
    tag: "v0.3.0",
    version: "0.3.0",
    commit: "1d82b1cf63bbdeef76866bcbe1dace41d69eba58",
    generated_at: "2026-12-14T00:00:00Z",
    schemas: {
      devmap_store: { current_schema_version: 34, min_reader_schema_version: 30 },
      dc_store: { schema_version: 11, workbench_schema: 18 },
    },
    installers: [
      { name: "devmap-cli-installer.sh", sha256: "a".repeat(64) },
      { name: "devmap-cli-installer.ps1", sha256: "b".repeat(64) },
    ],
    archives: [
      {
        name: "devmap-cli-aarch64-apple-darwin.tar.xz",
        target: "aarch64-apple-darwin",
        format: "tar.xz",
        binaries: ["devmap"],
        sha256: "1".repeat(64),
      },
      {
        name: "devmap-cli-x86_64-apple-darwin.tar.xz",
        target: "x86_64-apple-darwin",
        format: "tar.xz",
        binaries: ["devmap"],
        sha256: "2".repeat(64),
      },
      {
        name: "devmap-cli-x86_64-unknown-linux-gnu.tar.xz",
        target: "x86_64-unknown-linux-gnu",
        format: "tar.xz",
        binaries: ["devmap"],
        sha256: "3".repeat(64),
      },
      {
        name: "devmap-cli-x86_64-pc-windows-msvc.zip",
        target: "x86_64-pc-windows-msvc",
        format: "zip",
        binaries: ["devmap.exe"],
        sha256: "4".repeat(64),
      },
    ],
    companion_binaries: ["dcstore", "dcverify", "dcgrep"],
    ...overrides,
  };
}

function makeFixtureRepo() {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-pin-sync-"));
  mkdirSync(path.join(dir, "src-tauri", "vendored", "devmap-store", "src"), { recursive: true });
  mkdirSync(path.join(dir, "src-tauri", "src", "tool_install"), { recursive: true });
  mkdirSync(path.join(dir, "src", "lib", "tools"), { recursive: true });

  writeFileSync(
    path.join(dir, "src-tauri", "vendored", "devmap-store", "src", "schema.rs"),
    "pub const CURRENT_SCHEMA_VERSION: i32 = 30;\npub const MIN_READER_SCHEMA_VERSION: i32 = 30;\n",
  );
  writeFileSync(
    path.join(dir, "src-tauri", "src", "tool_install", "release.rs"),
    "pub const PINNED_RELEASES: &[PinnedRelease] = &[];\n",
  );
  writeFileSync(
    path.join(dir, "src-tauri", "src", "tool_install", "mod.rs"),
    'pub const PUBLIC_DEVMAP_REV: &str = "5266e2c5e76f68af2d48f415d596c378f3d62d9a";\n',
  );
  writeFileSync(
    path.join(dir, "src", "lib", "tools", "devcouncilInstall.ts"),
    'export const PUBLIC_DEVMAP_RELEASE_TAG = "";\nexport const PUBLIC_DEVMAP_REV = "5266e2c5e76f68af2d48f415d596c378f3d62d9a";\n',
  );
  writeFileSync(
    path.join(dir, "src-tauri", "vendored", "VENDOR.json"),
    JSON.stringify(
      {
        crates: [
          { name: "devmap-store", origin: { repo: "devcouncil", commit: "50c59247868fa3ffa0a9958ffefe97ce8e29e918" } },
          { name: "manvi-other", origin: { repo: "manvi", commit: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" } },
        ],
      },
      null,
      2,
    ),
  );
  return dir;
}

describe("sync-devcouncil-pin", () => {
  it("refuses a release whose store schema is below MIN_READER_SCHEMA_VERSION", () => {
    const manifest = sampleManifest({
      tag: "v0.2.3",
      version: "0.2.3",
      schemas: { devmap_store: { current_schema_version: 22, min_reader_schema_version: 22 } },
    });
    expect(() => validateCompatManifest(manifest, { currentSchema: 30, minReaderSchema: 30 })).toThrow(
      /below Waylode MIN_READER_SCHEMA_VERSION/,
    );
  });

  it("updates PINNED_RELEASES, PUBLIC_DEVMAP_REV, devcouncilInstall.ts, and VENDOR.json", () => {
    const dir = makeFixtureRepo();
    try {
      const manifest = sampleManifest();
      const res = applyPinSync({ root: dir, manifest, updateVendorCommit: true });
      expect(res.pinsCount).toBe(3);
      expect(res.updated).toEqual([
        "src-tauri/src/tool_install/release.rs",
        "src-tauri/src/tool_install/mod.rs",
        "src/lib/tools/devcouncilInstall.ts",
        "src-tauri/vendored/VENDOR.json",
      ]);

      const releaseRs = readFileSync(path.join(dir, "src-tauri", "src", "tool_install", "release.rs"), "utf8");
      expect(releaseRs).toBe(`${renderPinnedReleasesConst(selectDevmapPins(manifest))}\n`);
      expect(releaseRs).toContain("devmap-cli-aarch64-apple-darwin.tar.xz");
      expect(releaseRs).toContain("1".repeat(64));

      const modRs = readFileSync(path.join(dir, "src-tauri", "src", "tool_install", "mod.rs"), "utf8");
      expect(modRs).toContain(manifest.commit);

      const installTs = readFileSync(path.join(dir, "src", "lib", "tools", "devcouncilInstall.ts"), "utf8");
      expect(installTs).toContain('PUBLIC_DEVMAP_RELEASE_TAG = "v0.3.0"');
      expect(installTs).toContain(`PUBLIC_DEVMAP_REV = "${manifest.commit}"`);

      const vendor = JSON.parse(readFileSync(path.join(dir, "src-tauri", "vendored", "VENDOR.json"), "utf8"));
      expect(vendor.crates[0].origin.commit).toBe(manifest.commit);
      expect(vendor.crates[1].origin.commit).toBe("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("reads the real repository's vendored store schema constants", () => {
    const repoRoot = path.resolve(path.dirname(new URL(import.meta.url).pathname), "..");
    const schema = readVendoredStoreSchema(repoRoot);
    expect(schema.minReaderSchema).toBeGreaterThanOrEqual(30);
    expect(schema.currentSchema).toBeGreaterThanOrEqual(schema.minReaderSchema);
  });
});
