import { existsSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * Privacy contract for opt-in referral installation confirmation in Waylode Primary.
 *
 * `specs/003-primary-and-labs-editions/contracts/referral-signal.schema.json`
 * is the machine-checked wire allowlist. This suite verifies:
 *   1. The schema itself lives beside `edition-boundary.schema.json` (never in
 *      DevCouncil-vendored `contracts/`), uses Draft 2020-12, enforces
 *      `additionalProperties: false`, allowlists only the four approved wire
 *      fields, and locks `default_enabled`, `requires_sign_in`, and
 *      `auto_background_send` to `false`.
 *   2. `edition-boundary.schema.json` keeps `requires_sign_in: false` and
 *      `zero_telemetry_in_primary: true`.
 *   3. Conforming referral payloads pass schema validation while adversarial
 *      payloads carrying unknown keys, PII, repository paths, hardware IDs,
 *      bearer/credential tokens, or non-coarse versions are rejected.
 *   4. `PRIVACY.md`, `TELEMETRY.md`, and `docs/SECURITY.md` document the opt-in
 *      referral confirmation path consistently with the schema invariants.
 */

type JsonSchema = {
  $schema?: string;
  $id?: string;
  $ref?: string;
  $defs?: Record<string, JsonSchema>;
  type?: "object" | "string" | "boolean" | "integer" | "number" | "array";
  const?: unknown;
  required?: string[];
  additionalProperties?: boolean;
  properties?: Record<string, JsonSchema>;
  minLength?: number;
  maxLength?: number;
  pattern?: string;
  examples?: unknown[];
};

const referralSchemaUrl = new URL(
  "../specs/003-primary-and-labs-editions/contracts/referral-signal.schema.json",
  import.meta.url,
);
const editionBoundarySchemaUrl = new URL(
  "../specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json",
  import.meta.url,
);

const referralSchema = JSON.parse(readFileSync(referralSchemaUrl, "utf8")) as JsonSchema;
const editionBoundarySchema = JSON.parse(
  readFileSync(editionBoundarySchemaUrl, "utf8"),
) as JsonSchema;

const privacyDoc = readFileSync(new URL("../PRIVACY.md", import.meta.url), "utf8");
const telemetryDoc = readFileSync(new URL("../TELEMETRY.md", import.meta.url), "utf8");
const securityDoc = readFileSync(new URL("../docs/SECURITY.md", import.meta.url), "utf8");

/**
 * Resolves a local JSON Pointer `$ref` (`#/$defs/...`) against the root schema
 * and validates `value` against the Draft 2020-12 subset used by the contract.
 * Returns an empty array when valid, or human-readable violation messages.
 */
function validateAgainstSchema(
  value: unknown,
  schema: JsonSchema,
  rootSchema: JsonSchema = referralSchema,
  path = "$",
): string[] {
  if (schema.$ref) {
    const match = /^#\/\$defs\/([^/]+)$/.exec(schema.$ref);
    if (!match) {
      return [`${path}: unsupported $ref "${schema.$ref}"`];
    }
    const target = rootSchema.$defs?.[match[1]];
    if (!target) {
      return [`${path}: unresolved $ref "${schema.$ref}"`];
    }
    return validateAgainstSchema(value, target, rootSchema, path);
  }

  const errors: string[] = [];

  if (schema.type === "object") {
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      return [`${path}: expected object`];
    }
    const record = value as Record<string, unknown>;
    const allowedProps = schema.properties ?? {};

    if (schema.required) {
      for (const reqKey of schema.required) {
        if (!Object.prototype.hasOwnProperty.call(record, reqKey)) {
          errors.push(`${path}: missing required property "${reqKey}"`);
        }
      }
    }

    for (const [key, propValue] of Object.entries(record)) {
      if (Object.prototype.hasOwnProperty.call(allowedProps, key)) {
        errors.push(
          ...validateAgainstSchema(propValue, allowedProps[key], rootSchema, `${path}.${key}`),
        );
      } else if (schema.additionalProperties === false) {
        errors.push(`${path}: additional property "${key}" is not allowed`);
      }
    }
  } else if (schema.type === "string") {
    if (typeof value !== "string") {
      return [`${path}: expected string`];
    }
    if (schema.minLength !== undefined && value.length < schema.minLength) {
      errors.push(`${path}: length ${value.length} is less than minLength ${schema.minLength}`);
    }
    if (schema.maxLength !== undefined && value.length > schema.maxLength) {
      errors.push(`${path}: length ${value.length} exceeds maxLength ${schema.maxLength}`);
    }
    if (schema.pattern !== undefined && !new RegExp(schema.pattern).test(value)) {
      errors.push(`${path}: value "${value}" does not match pattern ${schema.pattern}`);
    }
  } else if (schema.type === "boolean") {
    if (typeof value !== "boolean") {
      return [`${path}: expected boolean`];
    }
  } else if (schema.type === "integer") {
    if (typeof value !== "number" || !Number.isInteger(value)) {
      return [`${path}: expected integer`];
    }
  }

  if ("const" in schema && value !== schema.const) {
    errors.push(`${path}: expected const ${JSON.stringify(schema.const)}, got ${JSON.stringify(value)}`);
  }

  return errors;
}

const wirePayloadSchema = referralSchema.$defs?.referral_wire_payload as JsonSchema;

const VALID_EPHEMERAL_PUB_KEY = Buffer.alloc(32, 0xab).toString("base64url");
const VALID_SIGNATURE = Buffer.alloc(64, 0xcd).toString("base64url");

// Build synthetic credential-shaped strings at runtime so static secret scanners
// (betterleaks / GitGuardian) never see hardcoded PAT or JWT literals in source.
const SYNTHETIC_GITHUB_PAT = ["ghp", "x".repeat(36)].join("_");
const SYNTHETIC_BEARER_SHORT = ["Bearer", "synthetic-auth-token"].join(" ");
const SYNTHETIC_BEARER_JWT = [
  "Bearer",
  [
    Buffer.from('{"alg":"none","typ":"JWT"}').toString("base64url"),
    Buffer.from('{"sub":"synthetic-test"}').toString("base64url"),
    "synthetic-signature-segment",
  ].join("."),
].join(" ");

function validPayload(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    ref_code: "wyl_9a8b7c6d5e4f",
    ephemeral_pub_key: VALID_EPHEMERAL_PUB_KEY,
    signature: VALID_SIGNATURE,
    app_version: "0.2.0",
    ...overrides,
  };
}

function validContract(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    schema_version: 1,
    payload: validPayload(),
    invariants: {
      default_enabled: false,
      requires_sign_in: false,
      auto_background_send: false,
    },
    ...overrides,
  };
}

describe("referral signal privacy contract", () => {
  it("lives beside edition-boundary.schema.json and never inside vendored contracts/", () => {
    expect(existsSync(referralSchemaUrl)).toBe(true);
    expect(existsSync(new URL("../contracts/referral-signal.schema.json", import.meta.url))).toBe(
      false,
    );
  });

  it("uses Draft 2020-12, locks additionalProperties: false, and allowlists only four wire fields", () => {
    expect(referralSchema.$schema).toBe("https://json-schema.org/draft/2020-12/schema");
    expect(referralSchema.additionalProperties).toBe(false);

    expect(wirePayloadSchema, "$defs.referral_wire_payload must exist").toBeDefined();
    expect(wirePayloadSchema.additionalProperties).toBe(false);

    const expectedFields = ["app_version", "ephemeral_pub_key", "ref_code", "signature"];
    expect(Object.keys(wirePayloadSchema.properties ?? {}).sort()).toEqual(expectedFields);
    expect([...(wirePayloadSchema.required ?? [])].sort()).toEqual(expectedFields);
  });

  it("pins default_enabled, requires_sign_in, and auto_background_send to false", () => {
    const invariants = referralSchema.properties?.invariants;
    expect(invariants?.additionalProperties).toBe(false);
    expect(invariants?.properties?.default_enabled?.const).toBe(false);
    expect(invariants?.properties?.requires_sign_in?.const).toBe(false);
    expect(invariants?.properties?.auto_background_send?.const).toBe(false);

    expect(validateAgainstSchema(validContract(), referralSchema)).toEqual([]);
    for (const key of ["default_enabled", "requires_sign_in", "auto_background_send"] as const) {
      const tampered = validContract({
        invariants: {
          default_enabled: false,
          requires_sign_in: false,
          auto_background_send: false,
          [key]: true,
        },
      });
      const errors = validateAgainstSchema(tampered, referralSchema);
      expect(errors.length, `tampering ${key} to true must fail`).toBeGreaterThan(0);
    }
  });

  it("validates every schema example against the schema itself", () => {
    expect(Array.isArray(referralSchema.examples)).toBe(true);
    expect(referralSchema.examples!.length).toBeGreaterThan(0);
    for (const example of referralSchema.examples!) {
      expect(validateAgainstSchema(example, referralSchema)).toEqual([]);
    }
  });

  it("keeps requires_sign_in: false and zero_telemetry_in_primary: true in edition-boundary.schema.json", () => {
    const primaryEdition = editionBoundarySchema.properties?.primary_edition;
    const invariants = editionBoundarySchema.properties?.invariants;

    expect(primaryEdition?.properties?.requires_sign_in?.const).toBe(false);
    expect(invariants?.properties?.zero_telemetry_in_primary?.const).toBe(true);

    const example = editionBoundarySchema.examples?.[0] as
      | {
          primary_edition?: { requires_sign_in?: boolean };
          invariants?: { zero_telemetry_in_primary?: boolean };
        }
      | undefined;
    expect(example?.primary_edition?.requires_sign_in).toBe(false);
    expect(example?.invariants?.zero_telemetry_in_primary).toBe(true);
  });

  it("accepts conforming referral wire payload fixtures", () => {
    const validFixtures = [
      validPayload(),
      validPayload({ ref_code: "REF-2026-ALPHA", app_version: "1.0.0" }),
      validPayload({ ref_code: "abcdef", app_version: "12.34.56" }),
    ];

    for (const fixture of validFixtures) {
      expect(validateAgainstSchema(fixture, wirePayloadSchema)).toEqual([]);
      expect(validateAgainstSchema(validContract({ payload: fixture }), referralSchema)).toEqual(
        [],
      );
    }
  });

  it("rejects payloads with unknown or extra fields", () => {
    const extraFields: Array<[string, unknown]> = [
      ["username", "alice"],
      ["email", "alice@example.com"],
      ["repo_path", "/Users/alice/src/private-repo"],
      ["repo_hash", "e3b0c44298fc1c149afbf4c8996fb924"],
      ["machine_id", "550e8400-e29b-41d4-a716-446655440000"],
      ["hardware_id", "IOPlatformUUID-1234"],
      ["device_id", "macbook-pro-01"],
      ["authorization", SYNTHETIC_BEARER_SHORT],
      ["token", SYNTHETIC_GITHUB_PAT],
      ["telemetry_id", "anon-1234"],
    ];

    for (const [key, value] of extraFields) {
      const payload = validPayload({ [key]: value });
      const errors = validateAgainstSchema(payload, wirePayloadSchema);
      expect(errors, `extra field "${key}" must be rejected`).toContain(
        `$: additional property "${key}" is not allowed`,
      );
    }
  });

  it("rejects payloads missing any required allowlisted field", () => {
    for (const requiredKey of ["ref_code", "ephemeral_pub_key", "signature", "app_version"]) {
      const payload = validPayload();
      delete payload[requiredKey];
      const errors = validateAgainstSchema(payload, wirePayloadSchema);
      expect(errors, `missing "${requiredKey}" must fail`).toContain(
        `$: missing required property "${requiredKey}"`,
      );
    }
  });

  it("rejects PII, repository paths, hardware IDs, bearer tokens, and non-coarse versions in allowlisted fields", () => {
    const adversarialCases: Array<{ name: string; overrides: Record<string, unknown> }> = [
      { name: "email PII in ref_code", overrides: { ref_code: "alice@example.com" } },
      { name: "full name PII with space in ref_code", overrides: { ref_code: "Alice Smith" } },
      { name: "Unix repo path in ref_code", overrides: { ref_code: "/Users/alice/src/app" } },
      {
        name: "Windows repo path in ref_code",
        overrides: { ref_code: "C:\\Users\\alice\\repo" },
      },
      { name: "Bearer token in ref_code", overrides: { ref_code: SYNTHETIC_BEARER_SHORT } },
      {
        name: "GitHub PAT token in ref_code",
        overrides: { ref_code: SYNTHETIC_GITHUB_PAT },
      },
      { name: "trailing newline in ref_code", overrides: { ref_code: "abcdef\n" } },
      {
        name: "MAC address hardware ID in ephemeral_pub_key",
        overrides: { ephemeral_pub_key: "00:1A:2B:3C:4D:5E" },
      },
      {
        name: "UUID hardware ID in ephemeral_pub_key",
        overrides: { ephemeral_pub_key: "550e8400-e29b-41d4-a716-446655440000" },
      },
      {
        name: "Bearer JWT in ephemeral_pub_key",
        overrides: { ephemeral_pub_key: SYNTHETIC_BEARER_JWT },
      },
      {
        name: "noncanonical trailing bits in ephemeral_pub_key",
        overrides: { ephemeral_pub_key: `${"A".repeat(42)}B` },
      },
      {
        name: "Repository path in signature",
        overrides: {
          signature: "/Users/alice/projects/secret-repo/AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
        },
      },
      {
        name: "Authorization bearer header in signature",
        overrides: {
          signature: SYNTHETIC_BEARER_JWT,
        },
      },
      {
        name: "noncanonical trailing bits in signature",
        overrides: { signature: `${"A".repeat(85)}9` },
      },
      { name: "prerelease tag in app_version", overrides: { app_version: "0.2.0-beta.2" } },
      { name: "commit SHA in app_version", overrides: { app_version: "0.2.0+a1b2c3d" } },
      { name: "dirty flag in app_version", overrides: { app_version: "0.2.0-dirty" } },
      { name: "v-prefix in app_version", overrides: { app_version: "v0.2.0" } },
      { name: "OS username in app_version", overrides: { app_version: "0.2.0-alice" } },
      { name: "path in app_version", overrides: { app_version: "/Users/alice/0.2.0" } },
      { name: "leading zero in app_version", overrides: { app_version: "01.2.0" } },
      { name: "trailing newline in app_version", overrides: { app_version: "0.2.0\n" } },
    ];

    for (const testCase of adversarialCases) {
      const errors = validateAgainstSchema(validPayload(testCase.overrides), wirePayloadSchema);
      expect(errors.length, `${testCase.name} must be rejected`).toBeGreaterThan(0);
    }
  });

  it("documents the opt-in referral confirmation path consistently in PRIVACY.md, TELEMETRY.md, and docs/SECURITY.md", () => {
    expect(privacyDoc).toContain("**Referral Installation Confirmation**");
    expect(privacyDoc).toContain("`ref_code`");
    expect(privacyDoc).toContain("`ephemeral_pub_key`");
    expect(privacyDoc).toContain("`signature`");
    expect(privacyDoc).toContain("`app_version`");
    expect(privacyDoc).toContain("referral-signal.schema.json");

    expect(telemetryDoc).toContain("## 2b. Opt-In Referral Installation Confirmation");
    expect(telemetryDoc).toContain("scripts/referral-privacy-contract.test.ts");
    expect(telemetryDoc).toContain("referral-signal.schema.json");

    expect(securityDoc).toMatch(/referral confirmation/i);
    expect(securityDoc).toMatch(/explicit user action/i);
    expect(securityDoc).toMatch(/no cloud account/i);
    expect(securityDoc).toMatch(/opens no relay socket/i);
  });
});
