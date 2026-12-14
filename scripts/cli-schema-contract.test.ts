import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Contract tests for the Manvi CLI JSON seams (`manvi version --json` and
 * `manvi use --json`).
 *
 * Manvi generates `contracts/cli.version.schema.json` and
 * `contracts/cli.use.schema.json` from its Go structs (`versionReport` and
 * `useStatus`) and GitPulse vendors them via `scripts/vendor-crates.mjs`.
 *
 * This suite checks that:
 *  1. Both vendored schemas are Draft 2020-12 JSON Schemas matching Manvi's
 *     copies when Manvi is checked out (and failing under `CI=true` if absent).
 *  2. Every field `src-tauri/src/harness/sidecar.rs` reads from
 *     `manvi version --json` is declared in `cli.version.schema.json` with the
 *     expected JSON type.
 *  3. Every field `src-tauri/src/harness/manvi_use.rs` deserializes into
 *     `UseStatus`, `UseLocal`, and `UseCloud` is declared in
 *     `cli.use.schema.json` with the expected JSON type and requiredness.
 *  4. Representative payloads validate cleanly against both schemas.
 */

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (...parts: string[]) => readFileSync(path.join(REPO, ...parts), "utf8");

type JsonSchema = {
  $schema?: string;
  $id?: string;
  type?: string;
  required?: string[];
  additionalProperties?: boolean;
  properties?: Record<string, JsonSchema>;
  items?: JsonSchema;
};

const versionSchema = JSON.parse(read("contracts", "cli.version.schema.json")) as JsonSchema;
const useSchema = JSON.parse(read("contracts", "cli.use.schema.json")) as JsonSchema;
const sidecarRs = read("src-tauri", "src", "harness", "sidecar.rs");
const manviUseRs = read("src-tauri", "src", "harness", "manvi_use.rs");

function block(source: string, start: RegExp): string {
  const match = start.exec(source);
  expect(match, `pattern ${start} not found`).not.toBeNull();
  const open = source.indexOf("{", match!.index);
  expect(open).toBeGreaterThan(-1);
  let depth = 0;
  for (let i = open; i < source.length; i++) {
    if (source[i] === "{") depth++;
    else if (source[i] === "}") {
      depth--;
      if (depth === 0) return source.slice(open, i + 1);
    }
  }
  throw new Error(`unclosed block for ${start}`);
}

type RustField = { name: string; rustType: string; hasDefault: boolean };

function parseRustStructFields(source: string, structName: string): RustField[] {
  const body = block(source, new RegExp(`struct ${structName}\\b`));
  const lines = body.split("\n");
  const fields: RustField[] = [];
  let nextHasDefault = false;
  for (const raw of lines) {
    const line = raw.trim();
    if (line.startsWith("#[serde(") && line.includes("default")) {
      nextHasDefault = true;
      continue;
    }
    const m = /^pub\s+(\w+)\s*:\s*([^,]+),/.exec(line);
    if (m) {
      fields.push({ name: m[1], rustType: m[2].trim(), hasDefault: nextHasDefault });
      nextHasDefault = false;
    } else if (!line.startsWith("#[") && !line.startsWith("//") && line !== "" && line !== "{") {
      nextHasDefault = false;
    }
  }
  return fields;
}

function validateAgainstSchema(value: unknown, schema: JsonSchema, at = "$"): string[] {
  const errors: string[] = [];
  switch (schema.type) {
    case "object": {
      if (typeof value !== "object" || value === null || Array.isArray(value)) {
        return [`${at}: expected object`];
      }
      const obj = value as Record<string, unknown>;
      for (const req of schema.required ?? []) {
        if (!(req in obj)) errors.push(`${at}.${req}: missing required property`);
      }
      const props = schema.properties ?? {};
      for (const [k, v] of Object.entries(obj)) {
        if (!(k in props)) {
          if (schema.additionalProperties === false) {
            errors.push(`${at}.${k}: unexpected property`);
          }
          continue;
        }
        errors.push(...validateAgainstSchema(v, props[k], `${at}.${k}`));
      }
      return errors;
    }
    case "array": {
      if (!Array.isArray(value)) return [`${at}: expected array`];
      if (schema.items) {
        value.forEach((item, idx) => {
          errors.push(...validateAgainstSchema(item, schema.items!, `${at}[${idx}]`));
        });
      }
      return errors;
    }
    case "string":
      return typeof value === "string" ? [] : [`${at}: expected string`];
    case "integer":
      return typeof value === "number" && Number.isInteger(value) ? [] : [`${at}: expected integer`];
    case "boolean":
      return typeof value === "boolean" ? [] : [`${at}: expected boolean`];
    default:
      return errors;
  }
}

describe("CLI JSON contract schemas", () => {
  it("uses Draft 2020-12 JSON Schema for cli.version and cli.use", () => {
    expect(versionSchema.$schema).toBe("https://json-schema.org/draft/2020-12/schema");
    expect(useSchema.$schema).toBe("https://json-schema.org/draft/2020-12/schema");
    expect(versionSchema.type).toBe("object");
    expect(useSchema.type).toBe("object");
  });

  it("matches Manvi's copies when Manvi is checked out (and requires Manvi under CI=true)", () => {
    const roots = process.env.GITPULSE_MANVI_ROOT
      ? [process.env.GITPULSE_MANVI_ROOT]
      : [path.resolve(REPO, "..", "Manvi"), path.resolve(REPO, "..", "..", "..", "..", "Manvi")];
    const manvi = roots.find(
      (root) =>
        root &&
        existsSync(path.join(root, "contracts", "cli.version.schema.json")) &&
        existsSync(path.join(root, "contracts", "cli.use.schema.json")),
    );
    if (!manvi) {
      if (process.env.CI === "true") {
        expect.fail(
          "Manvi checkout not found under CI=true: set GITPULSE_MANVI_ROOT or check out Manvi beside this repo",
        );
      }
      return;
    }
    expect(read("contracts", "cli.version.schema.json")).toBe(
      readFileSync(path.join(manvi, "contracts", "cli.version.schema.json"), "utf8"),
    );
    expect(read("contracts", "cli.use.schema.json")).toBe(
      readFileSync(path.join(manvi, "contracts", "cli.use.schema.json"), "utf8"),
    );
  });
});

describe("manvi version --json contract (sidecar.rs)", () => {
  it("declares every field sidecar.rs reads from `manvi version --json`", () => {
    const acceptsFn = block(sidecarRs, /fn accepts_credential_fd\(/);
    const credFn = block(sidecarRs, /fn claude_credential_with\(/);
    const fields = [
      ...new Set(
        [...`${acceptsFn}\n${credFn}`.matchAll(/version\s*\.get\("([a-z0-9_]+)"\)/g)].map((m) => m[1]),
      ),
    ].sort();

    expect(fields).toEqual([
      "accepts_credential_fd",
      "withheld_provider_env",
      "withholds_provider_credentials",
    ]);

    const props = versionSchema.properties ?? {};
    const required = new Set(versionSchema.required ?? []);
    for (const field of fields) {
      expect(props[field], `cli.version.schema.json missing property ${field}`).toBeDefined();
      expect(required.has(field), `cli.version.schema.json should require ${field}`).toBe(true);
    }

    expect(props.accepts_credential_fd.type).toBe("integer");
    expect(props.withholds_provider_credentials.type).toBe("boolean");
    expect(props.withheld_provider_env).toEqual({ type: "array", items: { type: "string" } });
  });

  it("validates a representative `manvi version --json` payload", () => {
    const sample = {
      name: "manvi",
      version: "0.1.0",
      version_from: "build",
      module: "manvi",
      go: "go1.25.0",
      platform: "darwin/arm64",
      withholds_provider_credentials: true,
      withheld_provider_env: ["ANTHROPIC_API_KEY"],
      accepts_credential_fd: 1,
    };
    expect(validateAgainstSchema(sample, versionSchema)).toEqual([]);
  });
});

describe("manvi use --json contract (manvi_use.rs)", () => {
  function assertRustStructMatchesSchema(structName: string, schema: JsonSchema) {
    const fields = parseRustStructFields(manviUseRs, structName);
    expect(fields.length, `parsed no fields for ${structName}`).toBeGreaterThan(0);

    const props = schema.properties ?? {};
    const required = new Set(schema.required ?? []);

    for (const field of fields) {
      const prop = props[field.name];
      expect(prop, `${structName}.${field.name} is not declared in cli.use.schema.json`).toBeDefined();
      if (!field.hasDefault) {
        expect(
          required.has(field.name),
          `${structName}.${field.name} has no #[serde(default)] so cli.use.schema.json must require it`,
        ).toBe(true);
      }
      if (field.rustType === "String") {
        expect(prop.type, `${structName}.${field.name} type`).toBe("string");
      } else if (field.rustType === "Vec<String>") {
        expect(prop, `${structName}.${field.name} type`).toEqual({
          type: "array",
          items: { type: "string" },
        });
      } else if (field.rustType === "UseLocal" || field.rustType === "UseCloud") {
        expect(prop.type, `${structName}.${field.name} type`).toBe("object");
      }
    }
  }

  it("declares every field of UseStatus, UseLocal, and UseCloud with matching types", () => {
    assertRustStructMatchesSchema("UseStatus", useSchema);
    assertRustStructMatchesSchema("UseLocal", useSchema.properties!.local);
    assertRustStructMatchesSchema("UseCloud", useSchema.properties!.cloud);
  });

  it("validates a representative `manvi use --json` payload", () => {
    const sample = {
      mode: "cloud",
      provider: "claude",
      provider_from: "default",
      user_config: "/tmp/config.json",
      shadowed_by: [],
      model: "claude-sonnet-4-6",
      model_from: "default",
      local: {
        base_url: "http://localhost:11434/v1",
        base_url_from: "default",
        model: "",
        model_from: "default",
      },
      cloud: {
        model: "claude-sonnet-4-6",
        model_from: "default",
      },
      bedrock: {
        region: "",
        region_from: "default",
        model: "",
        model_from: "default",
      },
      warnings: [],
    };
    expect(validateAgainstSchema(sample, useSchema)).toEqual([]);
  });
});
