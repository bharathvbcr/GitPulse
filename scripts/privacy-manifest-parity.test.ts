import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  EDITION_SCHEMA_REL_PATH,
  MANIFEST_REL_PATH,
  SCHEMA_REL_PATH,
  computeMeteredManifestDigest,
  syncPrivacyManifest,
  validateManifest,
} from "./sync-privacy-manifest.mjs";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, "..");

const REQUIRED_METERED_CAPS = [
  "metered_bedrock_inference",
  "hosted_sandboxed_vms",
  "labs_credit_bounty_ledger",
] as const;

describe("privacy data-flow manifest parity contract", () => {
  const manifestRaw = readFileSync(path.join(REPO_ROOT, MANIFEST_REL_PATH), "utf8");
  const schemaRaw = readFileSync(path.join(REPO_ROOT, SCHEMA_REL_PATH), "utf8");
  const editionSchemaRaw = readFileSync(path.join(REPO_ROOT, EDITION_SCHEMA_REL_PATH), "utf8");
  const manifest = JSON.parse(manifestRaw);
  const schema = JSON.parse(schemaRaw);
  const editionSchema = JSON.parse(editionSchemaRaw);

  it("validates privacy-data-flows.json against its Draft 2020-12 JSON Schema", () => {
    expect(schema.$schema).toBe("https://json-schema.org/draft/2020-12/schema");
    expect(validateManifest(manifest, schema)).toEqual([]);

    const meteredFlows = manifest.flows.filter(
      (f: { edition_tier: string }) => f.edition_tier === "labs_metered",
    );
    expect(meteredFlows.map((f: { capability_id: string }) => f.capability_id).sort()).toEqual(
      [...REQUIRED_METERED_CAPS].sort(),
    );
    for (const flow of meteredFlows) {
      expect(flow.e2ee).toBe(false);
      expect(flow.hard_spend_cap_required).toBe(true);
      expect(flow.harness_lock).toBe("manvi");
      expect(flow.opt_in_requirement).toBe("labs_metered_digest_consent");
    }
  });

  it("keeps edition-boundary.schema.json aligned with metered capability IDs and invariants", () => {
    const schemaEnum = editionSchema.properties?.metered_compute_capabilities?.items?.enum ?? [];
    expect([...schemaEnum].sort()).toEqual([...REQUIRED_METERED_CAPS].sort());

    const example = editionSchema.examples?.[0];
    expect(example).toBeDefined();
    expect([...example.metered_compute_capabilities].sort()).toEqual([...REQUIRED_METERED_CAPS].sort());
    expect(example.invariants.zero_telemetry_in_primary).toBe(true);
    expect(example.invariants.metered_compute_requires_explicit_digest_consent).toBe(true);
    expect(example.invariants.metered_compute_requires_hard_spend_caps).toBe(true);
    expect(example.invariants.metered_compute_locked_to_manvi_harness).toBe(true);
  });

  it("passes sync-privacy-manifest --check with zero drift across present repositories", () => {
    const result = syncPrivacyManifest({ checkOnly: true, currentRepoRoot: REPO_ROOT });
    expect(result.diffs).toEqual([]);
    expect(result.digest).toMatch(/^sha256:[0-9a-f]{64}$/);
    expect(result.checkedTargets.length).toBeGreaterThanOrEqual(1);
  });

  it("fails --check when a generated disclosure file is manually edited out of sync", () => {
    const isLabsRepo = existsSync(path.join(REPO_ROOT, "src-tauri/src/features/registry.rs"));
    const tmpRoot = mkdtempSync(path.join(tmpdir(), "waylode-manifest-drift-"));
    try {
      const fakeRepo = path.join(tmpRoot, isLabsRepo ? "GitPulse-labs" : "GitPulse");
      cpSync(path.join(REPO_ROOT, "PRIVACY.md"), path.join(fakeRepo, "PRIVACY.md"));
      cpSync(path.join(REPO_ROOT, "TELEMETRY.md"), path.join(fakeRepo, "TELEMETRY.md"));
      cpSync(path.join(REPO_ROOT, "docs/LABS.md"), path.join(fakeRepo, "docs/LABS.md"));
      cpSync(
        path.join(REPO_ROOT, MANIFEST_REL_PATH),
        path.join(fakeRepo, MANIFEST_REL_PATH),
      );
      cpSync(
        path.join(REPO_ROOT, SCHEMA_REL_PATH),
        path.join(fakeRepo, SCHEMA_REL_PATH),
      );
      if (isLabsRepo) {
        cpSync(
          path.join(REPO_ROOT, "src-tauri/src/features/registry.rs"),
          path.join(fakeRepo, "src-tauri/src/features/registry.rs"),
        );
      }

      // Tamper with generated table in PRIVACY.md
      const privacyPath = path.join(fakeRepo, "PRIVACY.md");
      const needle = isLabsRepo ? "Amazon Web Services (AWS Bedrock)" : "Always local";
      const original = readFileSync(privacyPath, "utf8");
      expect(original).toContain(needle);
      const tampered = original.replace(needle, "Manual drift");
      writeFileSync(privacyPath, tampered, "utf8");

      const result = syncPrivacyManifest({
        checkOnly: true,
        currentRepoRoot: fakeRepo,
        primaryRoot: isLabsRepo ? path.join(tmpRoot, "missing-primary") : fakeRepo,
        labsRoot: isLabsRepo ? fakeRepo : path.join(tmpRoot, "missing-labs"),
        portfolioRoot: path.join(tmpRoot, "missing-portfolio"),
      });
      expect(result.diffs).toContain(privacyPath);
    } finally {
      rmSync(tmpRoot, { recursive: true, force: true });
    }
  });

  it("changes the metered SHA-256 digest when any metered subprocessor or retention field changes", () => {
    const baseDigest = computeMeteredManifestDigest(manifest);
    const mutated = JSON.parse(manifestRaw);
    const bedrock = mutated.flows.find(
      (f: { id: string }) => f.id === "metered_bedrock_inference",
    );
    bedrock.subprocessor = "Amazon Web Services (AWS Bedrock eu-central-1)";
    const mutatedDigest = computeMeteredManifestDigest(mutated);
    expect(mutatedDigest).not.toBe(baseDigest);
  });

  it("keeps Primary free of Labs metered consent gates while verifying Labs RelayCapability & digest parity when present", () => {
    const isLabsRepo = existsSync(path.join(REPO_ROOT, "src-tauri/src/features/registry.rs"));
    const primaryRoot = isLabsRepo ? path.resolve(REPO_ROOT, "../GitPulse") : REPO_ROOT;
    const labsRoot = isLabsRepo ? REPO_ROOT : path.resolve(REPO_ROOT, "../GitPulse-labs");

    // Primary must never embed or consult metered consent gates
    if (existsSync(path.join(primaryRoot, "src-tauri/src/remote/config.rs"))) {
      const primaryConfigRs = readFileSync(
        path.join(primaryRoot, "src-tauri/src/remote/config.rs"),
        "utf8",
      );
      expect(primaryConfigRs).not.toContain("METERED_COMPUTE_MANIFEST_DIGEST");
      expect(primaryConfigRs).not.toContain("MeteredConsentRequired");
    }

    // When Labs checkout is present, verify RelayCapability, build.rs, and registry.rs parity
    if (existsSync(path.join(labsRoot, "src-tauri/src/features/registry.rs"))) {
      const labsConfigRs = readFileSync(
        path.join(labsRoot, "src-tauri/src/remote/config.rs"),
        "utf8",
      );
      const labsRegistryRs = readFileSync(
        path.join(labsRoot, "src-tauri/src/features/registry.rs"),
        "utf8",
      );
      const labsBuildRs = readFileSync(path.join(labsRoot, "src-tauri/build.rs"), "utf8");

      expect(labsBuildRs).toContain("WAYLODE_METERED_COMPUTE_MANIFEST_DIGEST");
      expect(labsConfigRs).toContain("WAYLODE_METERED_COMPUTE_MANIFEST_DIGEST");
      expect(labsConfigRs).toContain("MeteredConsentRequired");
      expect(labsConfigRs).toContain("evaluate_metered_consent_gate");
      expect(labsRegistryRs).toContain("METERED_COMPUTE_MANIFEST_DIGEST");

      for (const capId of REQUIRED_METERED_CAPS) {
        expect(labsConfigRs).toContain(`"${capId}"`);
        expect(labsRegistryRs).toContain(`b"${capId}"`);
      }
    }
  });
});
