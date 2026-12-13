import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Unified privacy and edition-boundary contract for every project-directed
 * opt-in egress path in Waylode Primary.
 *
 * `specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.v2.json`
 * is the canonical registry for Primary opt-in egress (`release_update_check`,
 * `crash_report`, `referral_confirmation`). This suite prevents drift between
 * the v2 schema, the per-path contract tests, the strict wire payload schemas,
 * and the user-facing disclosures (`PRIVACY.md`, `TELEMETRY.md`,
 * `docs/SECURITY.md`, and the 003 edition spec/data-model).
 */

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (relative: string): string => readFileSync(path.join(ROOT, relative), "utf8");

interface JsonSchema {
  $schema?: string;
  $id?: string;
  type?: string;
  const?: unknown;
  enum?: unknown[];
  required?: string[];
  properties?: Record<string, JsonSchema>;
  additionalProperties?: boolean | JsonSchema;
  items?: JsonSchema;
  minItems?: number;
  maxItems?: number;
  uniqueItems?: boolean;
  minLength?: number;
  pattern?: string;
  examples?: unknown[];
}

interface EgressPathEntry {
  path_id: string;
  description?: string;
  default_enabled: boolean;
  requires_explicit_user_action: boolean;
  requires_sign_in: boolean;
  auto_background_send: boolean;
  opens_relay_socket?: boolean;
  destination_kind: string;
  payload_schema: JsonSchema;
  forbidden_data_classes: string[];
  contract_test_file: string;
}

interface EditionBoundaryV2Example {
  schema_version: number;
  primary_edition: {
    name: string;
    license: string;
    requires_sign_in: boolean;
    paywalled: boolean;
    byok_compute_allowed: boolean;
  };
  wire_tiers: Array<{
    tier_id: string;
    display_name: string;
    edition: string;
    requires_sign_in: boolean;
    paywalled: boolean;
    capabilities?: string[];
  }>;
  invariants: {
    zero_local_paywalls: boolean;
    zero_telemetry_in_primary: boolean;
    relay_auth_required_for_labs: boolean;
    e2ee_audit_required_before_customer_payloads: boolean;
    all_primary_egress_declared: boolean;
  };
  opt_in_egress_paths: EgressPathEntry[];
}

/**
 * Minimal, zero-dependency JSON Schema Draft 2020-12 validator covering the
 * keywords used by `edition-boundary.schema.v2.json` and inline wire
 * `payload_schema` blocks, so adversarial inputs can be validated without
 * adding an external schema-validator package to `package.json`.
 */
function validateAgainstSchema(
  schema: JsonSchema,
  value: unknown,
  instancePath = "$",
): string[] {
  const errors: string[] = [];

  if (schema.const !== undefined && value !== schema.const) {
    errors.push(`${instancePath}: expected const ${JSON.stringify(schema.const)}, got ${JSON.stringify(value)}`);
    return errors;
  }

  if (schema.enum !== undefined && !schema.enum.includes(value)) {
    errors.push(`${instancePath}: value ${JSON.stringify(value)} is not in enum ${JSON.stringify(schema.enum)}`);
    return errors;
  }

  if (schema.type === "integer") {
    if (typeof value !== "number" || !Number.isInteger(value)) {
      errors.push(`${instancePath}: expected integer`);
      return errors;
    }
  } else if (schema.type === "boolean") {
    if (typeof value !== "boolean") {
      errors.push(`${instancePath}: expected boolean`);
      return errors;
    }
  } else if (schema.type === "string") {
    if (typeof value !== "string") {
      errors.push(`${instancePath}: expected string`);
      return errors;
    }
    if (schema.minLength !== undefined && value.length < schema.minLength) {
      errors.push(`${instancePath}: string length ${value.length} < minLength ${schema.minLength}`);
    }
    if (schema.pattern !== undefined && !new RegExp(schema.pattern).test(value)) {
      errors.push(`${instancePath}: string ${JSON.stringify(value)} does not match /${schema.pattern}/`);
    }
  } else if (schema.type === "array") {
    if (!Array.isArray(value)) {
      errors.push(`${instancePath}: expected array`);
      return errors;
    }
    if (schema.minItems !== undefined && value.length < schema.minItems) {
      errors.push(`${instancePath}: array length ${value.length} < minItems ${schema.minItems}`);
    }
    if (schema.maxItems !== undefined && value.length > schema.maxItems) {
      errors.push(`${instancePath}: array length ${value.length} > maxItems ${schema.maxItems}`);
    }
    if (schema.uniqueItems) {
      const seen = new Set(value.map((item) => JSON.stringify(item)));
      if (seen.size !== value.length) {
        errors.push(`${instancePath}: array items must be unique`);
      }
    }
    if (schema.items) {
      for (let i = 0; i < value.length; i++) {
        errors.push(...validateAgainstSchema(schema.items, value[i], `${instancePath}[${i}]`));
      }
    }
  } else if (schema.type === "object") {
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      errors.push(`${instancePath}: expected object`);
      return errors;
    }
    const record = value as Record<string, unknown>;
    for (const key of schema.required ?? []) {
      if (!(key in record)) {
        errors.push(`${instancePath}: missing required property "${key}"`);
      }
    }
    const props = schema.properties ?? {};
    for (const [key, propValue] of Object.entries(record)) {
      if (key in props) {
        errors.push(...validateAgainstSchema(props[key], propValue, `${instancePath}.${key}`));
      } else if (schema.additionalProperties === false) {
        errors.push(`${instancePath}: unexpected additional property "${key}"`);
      } else if (typeof schema.additionalProperties === "object" && schema.additionalProperties !== null) {
        errors.push(
          ...validateAgainstSchema(schema.additionalProperties, propValue, `${instancePath}.${key}`),
        );
      }
    }
  }

  return errors;
}

const V1_SCHEMA_PATH = "specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json";
const V2_SCHEMA_PATH = "specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.v2.json";

const v1Schema = JSON.parse(read(V1_SCHEMA_PATH)) as JsonSchema;
const v2Schema = JSON.parse(read(V2_SCHEMA_PATH)) as JsonSchema;
const v2Example = (v2Schema.examples?.[0] ?? null) as EditionBoundaryV2Example;

const REQUIRED_EGRESS_ENTRY_FIELDS = [
  "path_id",
  "default_enabled",
  "requires_explicit_user_action",
  "requires_sign_in",
  "auto_background_send",
  "destination_kind",
  "payload_schema",
  "forbidden_data_classes",
  "contract_test_file",
] as const;

const REQUIRED_FORBIDDEN_DATA_CLASSES = [
  "pii",
  "repository_paths_or_hashes",
  "hardware_ids",
  "auto_background_telemetry",
] as const;

const VALID_REFERRAL_PAYLOAD = {
  ref_code: "WAYLODE_REF_2026",
  ephemeral_pub_key: "MCowBQYDK2VwAyEAb3F4Z1N2a0p5eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4",
  signature:
    "QWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXowMTIzNDU2Nzg5QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=",
  app_version: "0.2",
} as const;

describe("edition boundary schema v2 and side-by-side coexistence", () => {
  it("keeps v1 intact side by side with v2", () => {
    expect(existsSync(path.join(ROOT, V1_SCHEMA_PATH))).toBe(true);
    expect(v1Schema.properties?.schema_version?.const).toBe(1);
    expect(v2Schema.$schema).toBe("https://json-schema.org/draft/2020-12/schema");
    expect(v2Schema.$id).toBe("https://gitpulse.vbcr.dev/schemas/edition-boundary.schema.v2.json");
    expect(v2Schema.properties?.schema_version?.const).toBe(2);
  });

  it("preserves Primary invariants and adds all_primary_egress_declared", () => {
    expect(v2Schema.properties?.primary_edition?.properties?.requires_sign_in?.const).toBe(false);
    expect(v2Schema.properties?.primary_edition?.properties?.paywalled?.const).toBe(false);
    expect(v2Schema.properties?.primary_edition?.properties?.byok_compute_allowed?.const).toBe(true);

    const invariantProps = v2Schema.properties?.invariants?.properties;
    expect(invariantProps?.zero_local_paywalls?.const).toBe(true);
    expect(invariantProps?.zero_telemetry_in_primary?.const).toBe(true);
    expect(invariantProps?.relay_auth_required_for_labs?.const).toBe(true);
    expect(invariantProps?.e2ee_audit_required_before_customer_payloads?.const).toBe(true);
    expect(invariantProps?.all_primary_egress_declared?.const).toBe(true);
    expect(v2Schema.properties?.invariants?.required).toContain("all_primary_egress_declared");
  });

  it("defines strict opt_in_egress_paths entry rules", () => {
    expect(v2Schema.required).toContain("opt_in_egress_paths");
    const entrySchema = v2Schema.properties?.opt_in_egress_paths?.items;
    expect(entrySchema?.additionalProperties).toBe(false);
    for (const field of REQUIRED_EGRESS_ENTRY_FIELDS) {
      expect(entrySchema?.required, `opt_in_egress_paths.items must require ${field}`).toContain(field);
    }
    expect(entrySchema?.properties?.default_enabled?.const).toBe(false);
    expect(entrySchema?.properties?.requires_explicit_user_action?.const).toBe(true);
    expect(entrySchema?.properties?.requires_sign_in?.const).toBe(false);
    expect(entrySchema?.properties?.auto_background_send?.const).toBe(false);
    expect(entrySchema?.properties?.opens_relay_socket?.const).toBe(false);
  });

  it("validates examples[0] cleanly against the v2 schema", () => {
    expect(v2Example).not.toBeNull();
    expect(validateAgainstSchema(v2Schema, v2Example)).toEqual([]);
  });
});

describe("registered opt_in_egress_paths entries", () => {
  const entries = v2Example.opt_in_egress_paths;
  const byId = new Map(entries.map((entry) => [entry.path_id, entry]));

  it("registers release_update_check, crash_report, and referral_confirmation with unique IDs", () => {
    const ids = entries.map((entry) => entry.path_id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(ids).toEqual(["release_update_check", "crash_report", "referral_confirmation"]);
  });

  it("links every registered path to an existing contract test file", () => {
    expect(byId.get("release_update_check")?.contract_test_file).toBe(
      "scripts/update-privacy-contract.test.ts",
    );
    expect(byId.get("crash_report")?.contract_test_file).toBe(
      "scripts/crash-report-contract.test.ts",
    );
    expect(byId.get("referral_confirmation")?.contract_test_file).toBe(
      "scripts/primary-egress-privacy-contract.test.ts",
    );

    for (const entry of entries) {
      expect(
        existsSync(path.join(ROOT, entry.contract_test_file)),
        `${entry.path_id} references missing test file ${entry.contract_test_file}`,
      ).toBe(true);
    }
  });

  it("enforces default-off, explicit-action, zero-sign-in, no-background, no-relay, and forbidden data classes on every entry", () => {
    for (const entry of entries) {
      expect(entry.default_enabled, `${entry.path_id}.default_enabled`).toBe(false);
      expect(entry.requires_explicit_user_action, `${entry.path_id}.requires_explicit_user_action`).toBe(
        true,
      );
      expect(entry.requires_sign_in, `${entry.path_id}.requires_sign_in`).toBe(false);
      expect(entry.auto_background_send, `${entry.path_id}.auto_background_send`).toBe(false);
      expect(entry.opens_relay_socket, `${entry.path_id}.opens_relay_socket`).toBe(false);
      expect(entry.payload_schema.additionalProperties, `${entry.path_id}.payload_schema`).toBe(false);
      for (const forbidden of REQUIRED_FORBIDDEN_DATA_CLASSES) {
        expect(
          entry.forbidden_data_classes,
          `${entry.path_id} must prohibit ${forbidden}`,
        ).toContain(forbidden);
      }
    }
  });
});

describe("referral_confirmation payload schema and adversarial checks", () => {
  const referralEntry = v2Example.opt_in_egress_paths.find(
    (entry) => entry.path_id === "referral_confirmation",
  )!;
  const referralPayloadSchema = referralEntry.payload_schema;

  it("pins the strict four-field allowlist on referral_confirmation", () => {
    expect(referralPayloadSchema.additionalProperties).toBe(false);
    expect(Object.keys(referralPayloadSchema.properties ?? {}).sort()).toEqual([
      "app_version",
      "ephemeral_pub_key",
      "ref_code",
      "signature",
    ]);
    expect([...(referralPayloadSchema.required ?? [])].sort()).toEqual([
      "app_version",
      "ephemeral_pub_key",
      "ref_code",
      "signature",
    ]);
  });

  it("accepts a valid four-field referral confirmation payload", () => {
    expect(validateAgainstSchema(referralPayloadSchema, VALID_REFERRAL_PAYLOAD)).toEqual([]);
  });

  it("rejects extra properties including PII, repository paths/hashes, and hardware IDs", () => {
    const adversarialAdditions: Array<[string, Record<string, unknown>]> = [
      ["PII email", { email: "dev@example.com" }],
      ["PII user_name", { user_name: "Ada Lovelace" }],
      ["PII github_login", { github_login: "octocat" }],
      ["repository path", { repo_path: "/Users/dev/secret-repo" }],
      ["repository hash", { repo_hash: "a3f1c9e2b4d5" }],
      ["hardware ID", { hardware_id: "HW-001122334455" }],
      ["machine ID", { machine_id: "550e8400-e29b-41d4-a716-446655440000" }],
      ["MAC address", { mac_address: "aa:bb:cc:dd:ee:ff" }],
      ["arbitrary extra field", { extra_field: "unexpected" }],
    ];

    for (const [label, extra] of adversarialAdditions) {
      const errors = validateAgainstSchema(referralPayloadSchema, {
        ...VALID_REFERRAL_PAYLOAD,
        ...extra,
      });
      expect(errors.length, `expected rejection for ${label}`).toBeGreaterThan(0);
    }
  });

  it("rejects missing required fields and non-coarse app_version values", () => {
    for (const key of ["ref_code", "ephemeral_pub_key", "signature", "app_version"] as const) {
      const partial = { ...VALID_REFERRAL_PAYLOAD } as Record<string, unknown>;
      delete partial[key];
      expect(
        validateAgainstSchema(referralPayloadSchema, partial).length,
        `missing ${key} must fail`,
      ).toBeGreaterThan(0);
    }

    for (const nonCoarse of ["0.2.0", "0.2.0-beta.2", "0.2.0+deadbeef", "v0.2", "0.2-darwin-arm64"]) {
      const errors = validateAgainstSchema(referralPayloadSchema, {
        ...VALID_REFERRAL_PAYLOAD,
        app_version: nonCoarse,
      });
      expect(errors.length, `non-coarse app_version ${nonCoarse} must fail`).toBeGreaterThan(0);
    }
  });

  it("rejects undocumented egress paths, background send, sign-in, relay sockets, and weakened invariants in v2 documents", () => {
    const withUndocumentedPath = structuredClone(v2Example);
    withUndocumentedPath.opt_in_egress_paths.push({
      ...referralEntry,
      path_id: "undocumented_beacon",
    });
    expect(validateAgainstSchema(v2Schema, withUndocumentedPath).length).toBeGreaterThan(0);

    const withExtraEntryProp = structuredClone(v2Example) as unknown as Record<string, unknown>;
    const clonedPaths = structuredClone(v2Example.opt_in_egress_paths) as unknown as Array<
      Record<string, unknown>
    >;
    clonedPaths[2].undocumented_flag = true;
    withExtraEntryProp.opt_in_egress_paths = clonedPaths;
    expect(validateAgainstSchema(v2Schema, withExtraEntryProp).length).toBeGreaterThan(0);

    const withBackgroundSend = structuredClone(v2Example);
    withBackgroundSend.opt_in_egress_paths[2].auto_background_send = true;
    expect(validateAgainstSchema(v2Schema, withBackgroundSend).length).toBeGreaterThan(0);

    const withDefaultEnabled = structuredClone(v2Example);
    withDefaultEnabled.opt_in_egress_paths[2].default_enabled = true;
    expect(validateAgainstSchema(v2Schema, withDefaultEnabled).length).toBeGreaterThan(0);

    const withSignInRequired = structuredClone(v2Example);
    withSignInRequired.opt_in_egress_paths[2].requires_sign_in = true;
    expect(validateAgainstSchema(v2Schema, withSignInRequired).length).toBeGreaterThan(0);

    const withRelaySocket = structuredClone(v2Example);
    withRelaySocket.opt_in_egress_paths[2].opens_relay_socket = true;
    expect(validateAgainstSchema(v2Schema, withRelaySocket).length).toBeGreaterThan(0);

    const withWeakenedInvariant = structuredClone(v2Example);
    withWeakenedInvariant.invariants.all_primary_egress_declared = false;
    expect(validateAgainstSchema(v2Schema, withWeakenedInvariant).length).toBeGreaterThan(0);
  });
});

describe("documentation parity with edition-boundary.schema.v2.json", () => {
  const privacy = read("PRIVACY.md");
  const telemetry = read("TELEMETRY.md");
  const security = read("docs/SECURITY.md");
  const dataModel = read("specs/003-primary-and-labs-editions/data-model.md");
  const spec = read("specs/003-primary-and-labs-editions/spec.md");

  it("documents all three registered Primary opt-in egress paths in PRIVACY.md", () => {
    const egressSection = privacy.slice(
      privacy.indexOf("## 1. Network Egress & Data Flow Summary"),
      privacy.indexOf("## 2. On-Device Secret & Key Storage"),
    );
    expect(egressSection).toContain("| **Release Update Check** |");
    expect(egressSection).toContain("| **Crash Report (after a crash)** |");
    expect(egressSection).toContain("| **Referral Confirmation** |");
    expect(egressSection).toContain("`ref_code`");
    expect(egressSection).toContain("`ephemeral_pub_key`");
    expect(egressSection).toContain("`signature`");
    expect(egressSection).toContain("`app_version`");
    expect(egressSection).toContain("edition-boundary.schema.v2.json");
    expect(egressSection).toContain("scripts/primary-egress-privacy-contract.test.ts");
  });

  it("documents release check, crash report, referral confirmation, and unified verification in TELEMETRY.md", () => {
    expect(telemetry).toContain("## 2. Opt-In Release Check");
    expect(telemetry).toContain("## 2a. User-Initiated Crash Report");
    expect(telemetry).toContain("## 2b. Opt-In Referral Confirmation");

    const referralSection = telemetry.slice(
      telemetry.indexOf("## 2b. Opt-In Referral Confirmation"),
      telemetry.indexOf("## 3. Local-Only Operational Metrics"),
    );
    expect(referralSection).toContain("`auto_background_send: false`");
    expect(referralSection).toContain("`requires_sign_in: false`");
    expect(referralSection).toContain("`ref_code`");
    expect(referralSection).toContain("`ephemeral_pub_key`");
    expect(referralSection).toContain("`signature`");
    expect(referralSection).toContain("`app_version`");
    expect(referralSection).toContain("edition-boundary.schema.v2.json");
    expect(referralSection).toContain("scripts/primary-egress-privacy-contract.test.ts");

    const verificationSection = telemetry.slice(telemetry.indexOf("## 4. Verification Commands"));
    expect(verificationSection).toContain("scripts/primary-egress-privacy-contract.test.ts");
  });

  it("documents referral confirmation and the v2 egress registry in docs/SECURITY.md", () => {
    const postureSection = security.slice(
      security.indexOf("### Telemetry Posture & Network Behavior"),
      security.indexOf("### Explicit Repository Trust"),
    );
    expect(postureSection).toContain("edition-boundary.schema.v2.json");
    expect(postureSection).toContain("scripts/primary-egress-privacy-contract.test.ts");
    expect(postureSection).toContain("release_update_check");
    expect(postureSection).toContain("crash_report");
    expect(postureSection).toContain("referral_confirmation");
    expect(postureSection).toContain("`requires_sign_in: false`");
    expect(postureSection).toContain("opens no relay socket in Primary");
  });

  it("documents schema v2 and side-by-side coexistence with v1 in spec 003 data-model.md and spec.md", () => {
    expect(dataModel).toContain("contracts/edition-boundary.schema.json");
    expect(dataModel).toContain("contracts/edition-boundary.schema.v2.json");
    expect(dataModel).toContain("opt_in_egress_paths");
    expect(dataModel).toContain("all_primary_egress_declared");
    expect(dataModel).toContain("side by side with v2");

    expect(spec).toContain("edition-boundary.schema.json");
    expect(spec).toContain("edition-boundary.schema.v2.json");
    expect(spec).toContain("opt_in_egress_paths");
    expect(spec).toContain("scripts/primary-egress-privacy-contract.test.ts");
  });
});
