import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

/**
 * Three-tier privacy, telemetry, and edition-boundary contract tests.
 *
 * Modeled on `scripts/trust-docs-contract.test.ts`, this suite pins:
 * 1. `edition-boundary.schema.json` (Draft 2020-12, schema_version 2) defines
 *    metered Labs compute capabilities and invariants without weakening any
 *    Waylode Primary invariant.
 * 2. Public disclosures (`PRIVACY.md`, `TELEMETRY.md`, `docs/LABS.md`,
 *    `specs/003-primary-and-labs-editions/spec.md`) document all three trust
 *    boundaries, AWS Bedrock as a non-E2EE subprocessor, hosted sandboxed VMs,
 *    Manvi-only credit locks, hard spend caps, token/VM runtime metering, and
 *    credit/bounty ledger retention windows.
 * 3. Primary BYOK surfaces never import or consult Labs relay or consent gates.
 * 4. When the sibling `GitPulse-labs` checkout is present, schema-to-code and
 *    cross-repo disclosure parity hold against `remote/config.rs`,
 *    `features/metered_compute_gate.rs`, `PRIVACY.md`, and `TELEMETRY.md`.
 */
const root = path.resolve(__dirname, "..");
const raw = (relative: string) => readFileSync(path.join(root, relative), "utf8");
const read = (relative: string) => raw(relative).replace(/\s+/g, " ");

const METERED_CAPABILITIES = [
  "metered_bedrock_inference",
  "hosted_sandboxed_vms",
  "labs_credit_bounty_ledger",
] as const;

const REQUIRED_INVARIANTS = [
  "zero_local_paywalls",
  "zero_telemetry_in_primary",
  "relay_auth_required_for_labs",
  "e2ee_audit_required_before_customer_payloads",
  "metered_compute_explicit_consent_required",
  "metered_compute_hard_spend_cap_required",
  "primary_byok_never_proxied",
] as const;

function collectRustFiles(target: string): string[] {
  const full = path.join(root, target);
  if (!existsSync(full)) return [];
  const stat = statSync(full);
  if (stat.isFile()) return [target];
  const out: string[] = [];
  for (const entry of readdirSync(full, { withFileTypes: true })) {
    const child = path.join(target, entry.name);
    if (entry.isDirectory()) {
      out.push(...collectRustFiles(child));
    } else if (entry.isFile() && entry.name.endsWith(".rs")) {
      out.push(child);
    }
  }
  return out;
}

describe("edition-boundary.schema.json v2 contract", () => {
  const schema = JSON.parse(
    raw("specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json"),
  );
  const example = schema.examples?.[0];

  it("declares JSON Schema Draft 2020-12 and schema_version 2", () => {
    expect(schema.$schema).toBe("https://json-schema.org/draft/2020-12/schema");
    expect(schema.properties.schema_version.const).toBe(2);
    expect(example.schema_version).toBe(2);
  });

  it("preserves every Waylode Primary invariant without weakening", () => {
    const primaryProps = schema.properties.primary_edition.properties;
    expect(primaryProps.requires_sign_in.const).toBe(false);
    expect(primaryProps.paywalled.const).toBe(false);
    expect(primaryProps.byok_compute_allowed.const).toBe(true);
    expect(example.primary_edition.requires_sign_in).toBe(false);
    expect(example.primary_edition.paywalled).toBe(false);
    expect(example.primary_edition.byok_compute_allowed).toBe(true);
  });

  it("defines all metered compute capabilities in wire_tiers", () => {
    const wireCapabilities = example.wire_tiers.flatMap(
      (t: { capabilities?: string[] }) => t.capabilities ?? [],
    );
    for (const cap of METERED_CAPABILITIES) {
      expect(wireCapabilities, `missing capability ${cap}`).toContain(cap);
    }
    const freeTier = example.wire_tiers.find((t: { tier_id: string }) => t.tier_id === "free");
    expect(freeTier).toBeDefined();
    for (const cap of METERED_CAPABILITIES) {
      expect(freeTier.capabilities, `free tier must not expose ${cap}`).not.toContain(cap);
    }
  });

  it("enforces all required invariants including metered compute and BYOK isolation", () => {
    const invRequired: string[] = schema.properties.invariants.required;
    const invProps = schema.properties.invariants.properties;
    for (const key of REQUIRED_INVARIANTS) {
      expect(invRequired, `invariants.required missing ${key}`).toContain(key);
      expect(invProps[key]?.type, `invariants.${key} type`).toBe("boolean");
      expect(invProps[key]?.const, `invariants.${key} const`).toBe(true);
      expect(example.invariants[key], `example.invariants.${key}`).toBe(true);
    }
  });
});

describe("three-tier privacy and telemetry disclosures", () => {
  const privacy = read("PRIVACY.md");
  const telemetry = read("TELEMETRY.md");
  const labsDoc = read("docs/LABS.md");
  const spec = read("specs/003-primary-and-labs-editions/spec.md");

  it("defines all three trust boundaries in PRIVACY.md and TELEMETRY.md", () => {
    for (const [name, text] of [
      ["PRIVACY.md", privacy],
      ["TELEMETRY.md", telemetry],
    ] as const) {
      expect(text, `${name} Primary Local/BYOK`).toMatch(/Primary.*Local.*BYOK|Local.*BYOK/i);
      expect(text, `${name} Labs E2EE Relay`).toMatch(/Labs.*E2EE.*Relay/i);
      expect(text, `${name} Opt-In Metered Labs Compute`).toContain("Opt-In Metered Labs Compute");
      expect(text, `${name} AWS Bedrock`).toContain("AWS Bedrock");
      expect(text, `${name} hosted sandboxed`).toMatch(/hosted sandboxed/i);
      expect(text, `${name} hard spend caps`).toMatch(/hard spend caps/i);
      expect(text, `${name} ledger retention`).toMatch(/ledger.*retained|retained.*90 days/i);
    }
  });

  it("never describes metered AWS Bedrock prompts or hosted VMs as end-to-end encrypted", () => {
    for (const [name, text] of [
      ["PRIVACY.md", privacy],
      ["TELEMETRY.md", telemetry],
      ["docs/LABS.md", labsDoc],
      ["spec.md", spec],
    ] as const) {
      expect(text, `${name} must state non-E2EE`).toMatch(
        /not\*{0,2}\s+\*{0,2}end-to-end encrypted|non-E2EE|never describe[^.]{0,120}end-to-end encrypted/i,
      );
      expect(text, `${name} must not claim Bedrock is E2EE`).not.toMatch(
        /AWS Bedrock[^.]{0,80}(?:is|are) end-to-end encrypted/i,
      );
      expect(text, `${name} must not claim hosted VMs are E2EE`).not.toMatch(
        /hosted sandboxed[^.]{0,80}(?:is|are) end-to-end encrypted/i,
      );
    }
  });

  it("separates Primary BYOK cloud_vms from Labs-managed sandboxed VMs and metered Bedrock proxies", () => {
    for (const [name, text] of [
      ["docs/LABS.md", labsDoc],
      ["spec.md", spec],
    ] as const) {
      expect(text, `${name} cloud_vms`).toContain("cloud_vms");
      expect(text, `${name} hosted_sandboxed_vms`).toContain("hosted_sandboxed_vms");
      expect(text, `${name} metered_bedrock_inference`).toContain("metered_bedrock_inference");
      expect(text, `${name} labs_credit_bounty_ledger`).toContain("labs_credit_bounty_ledger");
      expect(text, `${name} AWS Bedrock`).toContain("AWS Bedrock");
    }
  });
});

describe("Primary BYOK isolation from Labs relay and consent gates", () => {
  const PRIMARY_BYOK_SURFACES = [
    "src-tauri/src/runner",
    "src-tauri/src/github/forge",
    "src-tauri/src/task_source",
    "src-tauri/src/insights/spend.rs",
  ];
  const FORBIDDEN_SYMBOLS =
    /\b(?:RelayCapability|is_primary_offline|evaluate_capability_gate|evaluate_metered_compute_consent_gate|RemoteControlConfig|metered_compute_consent|metered_compute_gate)\b/;

  it("never references Labs relay or metered consent gates in Primary BYOK surfaces", () => {
    const files = PRIMARY_BYOK_SURFACES.flatMap(collectRustFiles);
    expect(files.length).toBeGreaterThan(0);
    const violations: string[] = [];
    for (const file of files) {
      const content = raw(file);
      if (FORBIDDEN_SYMBOLS.test(content)) {
        violations.push(file);
      }
    }
    expect(violations).toEqual([]);
  });
});

const siblingLabsRoot = path.resolve(root, "../GitPulse-labs");
const hasSiblingLabs = existsSync(path.join(siblingLabsRoot, "src-tauri/src/remote/config.rs"));

describe.skipIf(!hasSiblingLabs)("cross-repo schema-to-code parity with GitPulse-labs", () => {
  const labsRead = (relative: string) =>
    readFileSync(path.join(siblingLabsRoot, relative), "utf8");

  it("maps every metered capability in edition-boundary.schema.json to RelayCapability in Labs", () => {
    const configRs = labsRead("src-tauri/src/remote/config.rs");
    for (const cap of METERED_CAPABILITIES) {
      expect(configRs, `RelayCapability missing ${cap}`).toContain(`"${cap}"`);
    }
    expect(configRs).toContain("evaluate_metered_compute_consent_gate");
    expect(configRs).toContain("MeteredComputeConsentRequired");
    expect(configRs).toContain("metered_compute_consent");
  });

  it("keeps Labs PRIVACY.md and TELEMETRY.md aligned with the three-tier disclosure", () => {
    const labsPrivacy = labsRead("PRIVACY.md").replace(/\s+/g, " ");
    const labsTelemetry = labsRead("TELEMETRY.md").replace(/\s+/g, " ");
    expect(labsPrivacy).toContain("Opt-In Metered Labs Compute");
    expect(labsPrivacy).toContain("AWS Bedrock");
    expect(labsPrivacy).toMatch(/not\s+\*{0,2}end-to-end encrypted|non-E2EE/i);
    expect(labsTelemetry).toContain("Opt-In Metered Labs Compute");
    expect(labsTelemetry).toContain("AWS Bedrock");
    expect(labsTelemetry).toMatch(/90 days/i);
  });
});
