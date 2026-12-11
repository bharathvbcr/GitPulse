import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  DEFAULT_MANIFEST_PATH,
  inferDevmapAsset,
  inferManviAsset,
  parseSha256Sums,
  readVendoredSchemas,
  validateManifest,
} from "./verify-release-pins.mjs";

const GOOD_SHA = "a".repeat(64);

describe("verify-release-pins contract", () => {
  const vendored = readVendoredSchemas();

  it("validates the checked-in release_pins.json against vendored schemas", () => {
    const manifest = JSON.parse(readFileSync(DEFAULT_MANIFEST_PATH, "utf8"));
    expect(validateManifest(manifest, vendored)).toEqual([]);
  });

  it("accepts non-empty schema-compatible devmap and manvi pins with unique (tool, target)", () => {
    const manifest = {
      schema_version: 1,
      required_schemas: {
        devmap_min_reader_schema: vendored.devmapMinReaderSchema,
        dc_store_schema: vendored.dcStoreSchema,
      },
      pins: [
        {
          tool: "devmap",
          version: "v0.2.5",
          target: "aarch64-apple-darwin",
          asset_name: "devmap-cli-aarch64-apple-darwin.tar.xz",
          format: "tar_xz",
          sha256: GOOD_SHA,
          schema: { devmap_store_schema: vendored.devmapMinReaderSchema },
        },
        {
          tool: "manvi",
          version: "v0.0.6",
          target: "aarch64-apple-darwin",
          asset_name: "manvi-v0.0.6-darwin-arm64",
          format: "raw",
          sha256: GOOD_SHA,
          schema: { dc_store_schema: vendored.dcStoreSchema },
        },
      ],
    };
    expect(validateManifest(manifest, vendored)).toEqual([]);
  });

  it("fails when a shipped pin drifts below vendored schema versions", () => {
    const manifest = {
      schema_version: 1,
      required_schemas: {
        devmap_min_reader_schema: vendored.devmapMinReaderSchema,
        dc_store_schema: vendored.dcStoreSchema,
      },
      pins: [
        {
          tool: "devmap",
          version: "v0.2.3",
          target: "x86_64-unknown-linux-gnu",
          asset_name: "devmap-cli-x86_64-unknown-linux-gnu.tar.xz",
          format: "tar_xz",
          sha256: GOOD_SHA,
          schema: { devmap_store_schema: vendored.devmapMinReaderSchema - 1 },
        },
        {
          tool: "manvi",
          version: "v0.0.5",
          target: "x86_64-unknown-linux-gnu",
          asset_name: "manvi-v0.0.5-linux-amd64",
          format: "raw",
          sha256: GOOD_SHA,
          schema: { dc_store_schema: vendored.dcStoreSchema - 1 },
        },
      ],
    };
    const problems = validateManifest(manifest, vendored);
    expect(problems).toEqual(
      expect.arrayContaining([
        expect.stringContaining("below vendored reader minimum"),
        expect.stringContaining("behind vendored dc-store schema"),
      ]),
    );
  });

  it("fails on duplicate (tool, target), bad sha256, and Windows manvi pins", () => {
    const manifest = {
      schema_version: 1,
      required_schemas: {
        devmap_min_reader_schema: vendored.devmapMinReaderSchema,
        dc_store_schema: vendored.dcStoreSchema,
      },
      pins: [
        {
          tool: "devmap",
          version: "v0.2.5",
          target: "x86_64-unknown-linux-gnu",
          asset_name: "devmap-cli-x86_64-unknown-linux-gnu.tar.xz",
          format: "tar_xz",
          sha256: "short",
          schema: { devmap_store_schema: vendored.devmapMinReaderSchema },
        },
        {
          tool: "devmap",
          version: "v0.2.5",
          target: "x86_64-unknown-linux-gnu",
          asset_name: "devmap-cli-x86_64-unknown-linux-gnu.tar.xz",
          format: "tar_xz",
          sha256: GOOD_SHA,
          schema: { devmap_store_schema: vendored.devmapMinReaderSchema },
        },
        {
          tool: "manvi",
          version: "v0.0.6",
          target: "x86_64-pc-windows-msvc",
          asset_name: "manvi-v0.0.6-windows-amd64.exe",
          format: "raw",
          sha256: GOOD_SHA,
          schema: { dc_store_schema: vendored.dcStoreSchema },
        },
      ],
    };
    const problems = validateManifest(manifest, vendored);
    expect(problems).toEqual(
      expect.arrayContaining([
        expect.stringContaining("64-character hex"),
        expect.stringContaining("duplicates (tool, target)"),
        expect.stringContaining("Windows target"),
      ]),
    );
  });

  it("infers target triples and formats from DevCouncil and Manvi asset names", () => {
    expect(inferDevmapAsset("devmap-cli-aarch64-apple-darwin.tar.xz")).toEqual({
      target: "aarch64-apple-darwin",
      format: "tar_xz",
    });
    expect(inferDevmapAsset("devmap-cli-x86_64-unknown-linux-gnu.tar.gz")).toEqual({
      target: "x86_64-unknown-linux-gnu",
      format: "tar_gz",
    });
    expect(inferDevmapAsset("devmap-cli-x86_64-unknown-linux-gnu.tar.xz.sha256")).toBeNull();
    expect(inferManviAsset("manvi-v0.0.5-darwin-arm64")).toEqual({
      target: "aarch64-apple-darwin",
      format: "raw",
    });
    expect(inferManviAsset("manvi-v0.0.5-linux-amd64")).toEqual({
      target: "x86_64-unknown-linux-gnu",
      format: "raw",
    });
    expect(inferManviAsset("SHA256SUMS")).toBeNull();
  });

  it("parses GNU sha256sum / SHA256SUMS files", () => {
    const sums = parseSha256Sums(
      `# comment\n${GOOD_SHA}  devmap-cli-x86_64-unknown-linux-gnu.tar.xz\n${GOOD_SHA.toUpperCase()} *manvi-v0.0.5-linux-amd64\n`,
    );
    expect(sums.get("devmap-cli-x86_64-unknown-linux-gnu.tar.xz")).toBe(GOOD_SHA);
    expect(sums.get("manvi-v0.0.5-linux-amd64")).toBe(GOOD_SHA);
  });
});
