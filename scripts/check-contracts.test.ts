import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import { checkContracts } from "./check-contracts.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const tempDirs: string[] = [];

afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

function makeFixture(): string {
  const root = mkdtempSync(path.join(tmpdir(), "waylode-check-contracts-"));
  tempDirs.push(root);
  cpSync(path.join(REPO_ROOT, "packages", "shared-contracts"), path.join(root, "packages", "shared-contracts"), {
    recursive: true,
  });
  const filesToCopy = [
    "protocols/schema-versions/v1.json",
    "protocols/release-train/v1.json",
    "src-tauri/Cargo.toml",
    "src-tauri/tauri.conf.json",
    "src-tauri/src/harness/protocol.rs",
    "src-tauri/src/mcp/devmap_parity.rs",
    "src-tauri/src/tool_install/compat.rs",
    "src-tauri/vendored/devmap-store/src/schema.rs",
    "src-tauri/vendored/devmap-store/src/csr/graph.rs",
    "src-tauri/vendored/devmap-extract/src/cache.rs",
    "src-tauri/vendored/devmap-query/src/code_graph.rs",
    "src-tauri/vendored/devmap-query/src/stacked.rs",
    "src-tauri/vendored/devmap-query/src/contract.rs",
    "src-tauri/vendored/devmap-resolve/src/resolver/resolve_all.rs",
    "src-tauri/vendored/dc-store/src/lib.rs",
    "src-tauri/vendored/dc-store/src/workbench/mod.rs",
    "src-tauri/vendored/dc-evidence/src/lib.rs",
    "src-tauri/vendored/dc-grep/src/lib.rs",
    "src-tauri/vendored/dc-grep/src/index.rs",
    "src-tauri/vendored/dc-grep/src/lexical/store.rs",
    "src-tauri/vendored/dc-grep/src/lexical/ingest.rs",
  ];
  for (const rel of filesToCopy) {
    const dest = path.join(root, rel);
    mkdirSync(path.dirname(dest), { recursive: true });
    cpSync(path.join(REPO_ROOT, rel), dest);
  }
  return root;
}

describe("check-contracts", () => {
  it("passes on the real Waylode repository without sibling checkouts", () => {
    const res = checkContracts(REPO_ROOT);
    expect(res.ok, res.errors.join("\n")).toBe(true);
    expect(res.version).toBe("1.4.0");
    expect(res.digest).toMatch(/^[0-9a-f]{64}$/);
  });

  it("fails when manifest.json is tampered with", () => {
    const root = makeFixture();
    const manifestPath = path.join(root, "packages", "shared-contracts", "manifest.json");
    const doc = JSON.parse(readFileSync(manifestPath, "utf8"));
    doc.digest = "0".repeat(64);
    writeFileSync(manifestPath, `${JSON.stringify(doc, null, 2)}\n`);
    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(res.errors.some((e) => e.includes("manifest digest mismatch"))).toBe(true);
  });

  it("fails when legacy duplicated contracts/serve.ops.schema.json is re-introduced", () => {
    const root = makeFixture();
    const legacy = path.join(root, "contracts", "serve.ops.schema.json");
    mkdirSync(path.dirname(legacy), { recursive: true });
    writeFileSync(legacy, "{}\n");
    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(res.errors.some((e) => e.includes("contracts/serve.ops.schema.json still exists"))).toBe(true);
  });

  it("fails when a vendored schema constant drifts from v1.json", () => {
    const root = makeFixture();
    const schemaRs = path.join(root, "src-tauri/vendored/devmap-store/src/schema.rs");
    const text = readFileSync(schemaRs, "utf8").replace(/CURRENT_SCHEMA_VERSION:\s*i32\s*=\s*\d+;/, "CURRENT_SCHEMA_VERSION: i32 = 999;");
    writeFileSync(schemaRs, text);
    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(res.errors.some((e) => e.includes("CURRENT_SCHEMA_VERSION"))).toBe(true);
  });

  it("fails when tauri.conf.json omits the bundled contract manifest resource", () => {
    const root = makeFixture();
    const confPath = path.join(root, "src-tauri", "tauri.conf.json");
    const conf = JSON.parse(readFileSync(confPath, "utf8"));
    delete conf.bundle.resources["../packages/shared-contracts/manifest.json"];
    writeFileSync(confPath, `${JSON.stringify(conf, null, 2)}\n`);
    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(res.errors.some((e) => e.includes("tauri.conf.json"))).toBe(true);
  });

  it("fails when compat.rs hardcodes COMPAT_MANIFEST_DIGEST instead of deriving it from build.rs", () => {
    const root = makeFixture();
    const compatPath = path.join(root, "src-tauri", "src", "tool_install", "compat.rs");
    const text = readFileSync(compatPath, "utf8").replace(
      /pub const COMPAT_MANIFEST_DIGEST:\s*&str\s*=\s*env!\("WAYLODE_COMPAT_MANIFEST_DIGEST"\);/,
      `pub const COMPAT_MANIFEST_DIGEST: &str = "${"a".repeat(64)}";`,
    );
    writeFileSync(compatPath, text);
    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(res.errors.some((e) => e.includes("WAYLODE_COMPAT_MANIFEST_DIGEST"))).toBe(true);
  });

  it("fails when protocols/schema-versions/v1.json host_contract_version drifts from shared contracts", () => {
    const root = makeFixture();
    const protoPath = path.join(root, "protocols", "schema-versions", "v1.json");
    const doc = JSON.parse(readFileSync(protoPath, "utf8"));
    doc.devmap_formats.host_contract_version = 3;
    writeFileSync(protoPath, `${JSON.stringify(doc, null, 2)}\n`);
    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(res.errors.some((e) => e.includes("protocols/schema-versions/v1.json") && e.includes("host_contract_version"))).toBe(true);
  });

  it("fails when protocols/release-train/v1.json drifts from packages/shared-contracts or references unknown schema keys", async () => {
    const shared = await import("../packages/shared-contracts/index.mjs");
    expect(typeof shared.verifyReleaseTrainManifest).toBe("function");

    const root = makeFixture();
    const rtPath = path.join(root, "protocols", "release-train", "v1.json");
    const doc = JSON.parse(readFileSync(rtPath, "utf8"));
    doc.repositories.GitPulse.required_schema_keys.push("unknown_schema_key");
    writeFileSync(rtPath, `${JSON.stringify(doc, null, 2)}\n`);

    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(res.errors.some((e) => e.includes("release-train/v1.json"))).toBe(true);

    const direct = shared.verifyReleaseTrainManifest({
      train: doc,
      schemaVersions: shared.readSchemaVersions(path.join(root, "packages", "shared-contracts")),
    });
    expect(direct.ok).toBe(false);
    expect(direct.errors.some((e) => e.includes("unknown_schema_key"))).toBe(true);
  });

  it("fails closed when protocols/release-train/v1.json replaces an _aarch64 asset with _universal", async () => {
    const shared = await import("../packages/shared-contracts/index.mjs");
    const root = makeFixture();
    const rtPath = path.join(root, "protocols", "release-train", "v1.json");
    const pkgRtPath = path.join(root, "packages", "shared-contracts", "release-train", "v1.json");
    const manifestPath = path.join(root, "packages", "shared-contracts", "manifest.json");

    const doc = JSON.parse(readFileSync(rtPath, "utf8"));
    doc.repositories.GitPulse.required_assets = doc.repositories.GitPulse.required_assets.map((asset: string) =>
      asset.replace("_aarch64.dmg", "_universal.dmg"),
    );
    const updatedText = `${JSON.stringify(doc, null, 2)}\n`;
    writeFileSync(rtPath, updatedText);
    writeFileSync(pkgRtPath, updatedText);

    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    manifest.files["release-train/v1.json"] = shared.sha256Hex(updatedText);
    manifest.digest = shared.computeManifestDigest(manifest);
    writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);

    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(
      res.errors.some(
        (e) => e.includes("required_assets") && e.includes("Waylode_0.2.0-beta.2_universal.dmg"),
      ),
    ).toBe(true);
  });

  it("fails closed when protocols/release-train/v1.json reverts repositories.GitPulse.repo to bharathvbcr/GitPulse", async () => {
    const shared = await import("../packages/shared-contracts/index.mjs");
    const root = makeFixture();
    const rtPath = path.join(root, "protocols", "release-train", "v1.json");
    const pkgRtPath = path.join(root, "packages", "shared-contracts", "release-train", "v1.json");
    const manifestPath = path.join(root, "packages", "shared-contracts", "manifest.json");

    const doc = JSON.parse(readFileSync(rtPath, "utf8"));
    doc.repositories.GitPulse.repo = "bharathvbcr/GitPulse";
    const updatedText = `${JSON.stringify(doc, null, 2)}\n`;
    writeFileSync(rtPath, updatedText);
    writeFileSync(pkgRtPath, updatedText);

    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    manifest.files["release-train/v1.json"] = shared.sha256Hex(updatedText);
    manifest.digest = shared.computeManifestDigest(manifest);
    writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);

    const res = checkContracts(root);
    expect(res.ok).toBe(false);
    expect(
      res.errors.some(
        (e) =>
          e.includes("repositories.GitPulse.repo") &&
          e.includes("bharathvbcr/GitPulse") &&
          e.includes("bharathvbcr/WayLode"),
      ),
    ).toBe(true);
  });

  it("rejects simulated v1.2.0 digest collisions, in-place semver mutations, and foreign-owned file edits", async () => {
    const shared = await import("../packages/shared-contracts/index.mjs");
    const root = makeFixture();
    const pkgDir = path.join(root, "packages", "shared-contracts");
    const manPath = path.join(pkgDir, "manifest.json");
    const pkgJsonPath = path.join(pkgDir, "package.json");

    // 1. Simulated v1.2.0 collision must fail closed
    const collided = JSON.parse(readFileSync(manPath, "utf8"));
    collided.version = "1.2.0";
    collided.digest = shared.computeManifestDigest(collided);
    writeFileSync(manPath, `${JSON.stringify(collided, null, 2)}\n`);
    const pkgJson = JSON.parse(readFileSync(pkgJsonPath, "utf8"));
    pkgJson.version = "1.2.0";
    writeFileSync(pkgJsonPath, `${JSON.stringify(pkgJson, null, 2)}\n`);

    const collidedRes = checkContracts(root);
    expect(collidedRes.ok).toBe(false);
    expect(
      collidedRes.errors.some((e) => e.includes("1.2.0") && (e.includes("immutable") || e.includes("collision") || e.includes("retired"))),
    ).toBe(true);

    // 2. In-place mutation of a published version digest without a semver bump must fail closed
    expect(typeof (shared as Record<string, unknown>).verifyContractGovernance).toBe("function");
    const baseManifest = shared.readManifest(path.join(REPO_ROOT, "packages", "shared-contracts"));
    const mutated = structuredClone(baseManifest);
    mutated.files["serve.ops.schema.json"] = "b".repeat(64);
    mutated.digest = shared.computeManifestDigest(mutated);
    const inPlaceRes = (shared as any).verifyContractGovernance(pkgDir, {
      repoName: "GitPulse",
      manifest: mutated,
      packageVersion: mutated.version,
      baseManifest,
    });
    expect(inPlaceRes.ok).toBe(false);
    expect(inPlaceRes.errors.some((e: string) => e.includes("semver") || e.includes("immutable"))).toBe(true);

    // 3. Consumer repo editing foreign-owned serve.ops.schema.json to an unverified digest must fail closed
    const foreignEdit = structuredClone(baseManifest);
    foreignEdit.version = "1.4.0";
    foreignEdit.files["serve.ops.schema.json"] = "c".repeat(64);
    foreignEdit.digest = shared.computeManifestDigest(foreignEdit);
    const foreignRes = (shared as any).verifyContractGovernance(pkgDir, {
      repoName: "GitPulse",
      manifest: foreignEdit,
      packageVersion: "1.4.0",
      baseManifest,
    });
    expect(foreignRes.ok).toBe(false);
    expect(foreignRes.errors.some((e: string) => e.includes("serve.ops.schema.json") && e.includes("Manvi"))).toBe(true);
  });
});
