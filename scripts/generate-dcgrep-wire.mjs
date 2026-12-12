#!/usr/bin/env node
/**
 * Generate Waylode's Rust `dcgrep` wire types (`src-tauri/src/engine/dcgrep_wire.rs`)
 * from the canonical JSON Schema snapshot (`contracts/dcgrep.schema.json`).
 *
 * Deterministic across Linux, macOS, and Windows (sorted definitions, sorted
 * fields, LF line endings, rustfmt-clean output, zero network access).
 *
 * Usage:
 *   node scripts/generate-dcgrep-wire.mjs          # regenerate dcgrep_wire.rs
 *   node scripts/generate-dcgrep-wire.mjs --check  # fail if dcgrep_wire.rs is stale
 */
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "..");

export const DEFAULT_SCHEMA_PATH = path.join(REPO, "contracts", "dcgrep.schema.json");
export const DEFAULT_OUTPUT_PATH = path.join(REPO, "src-tauri", "src", "engine", "dcgrep_wire.rs");

/**
 * Map canonical schema $defs names to Waylode's idiomatic Rust wire names.
 * @type {Readonly<Record<string, string>>}
 */
const RUST_TYPE_NAME = Object.freeze({
  ErrorResponse: "ErrorResponse",
  HealthCapabilities: "HealthCapabilities",
  HealthLimits: "HealthLimits",
  HealthResponse: "HealthResponse",
  Hit: "SearchHit",
  IndexRequest: "IndexRequest",
  IndexResponse: "IndexResponse",
  LeftOut: "LeftOut",
  ListRequest: "ListRequest",
  ListResponse: "ListResponse",
  RankedHit: "RankedHit",
  RankedRequest: "RankedRequest",
  RankedResponse: "RankedResponse",
  Request: "SearchRequest",
  Response: "SearchReply",
  SearchIndex: "SearchIndex",
  Skipped: "SkippedCounts",
});

/** Response envelopes that may also decode `{"ok":false,"error":"..."}`. */
const RESPONSE_ENVELOPE_DEFS = new Set([
  "HealthResponse",
  "IndexResponse",
  "ListResponse",
  "RankedResponse",
  "Response",
]);

/** Request structs serialized by clients. */
const REQUEST_DEFS = new Set([
  "IndexRequest",
  "ListRequest",
  "RankedRequest",
  "Request",
]);

/**
 * Resolve a JSON Schema property node to a Rust type string.
 * @param {string} defName
 * @param {string} propName
 * @param {Record<string, any>} node
 * @returns {string}
 */
function resolveRustType(defName, propName, node) {
  if (node.$ref) {
    const refName = node.$ref.replace(/^#\/\$defs\//, "");
    const mapped = RUST_TYPE_NAME[refName] ?? refName;
    if (defName === "HealthResponse" && (propName === "capabilities" || propName === "limits")) {
      return `Option<${mapped}>`;
    }
    return mapped;
  }

  const types = Array.isArray(node.type) ? node.type : [node.type];
  const nullable = types.includes("null");
  const primary = types.find((t) => t !== "null");

  let base;
  switch (primary) {
    case "string":
      base = "String";
      break;
    case "boolean":
      base = "bool";
      break;
    case "number":
      base = node.format === "float" ? "f32" : "f64";
      break;
    case "integer":
      if (node.format === "uint32") base = "u32";
      else if (node.format === "uint64") base = "u64";
      else base = "usize";
      break;
    case "array": {
      const elem = node.items ? resolveRustType(defName, propName, node.items) : "serde_json::Value";
      base = `Vec<${elem}>`;
      break;
    }
    case "object": {
      if (node.additionalProperties && typeof node.additionalProperties === "object") {
        const valType = resolveRustType(defName, propName, node.additionalProperties);
        base = `std::collections::BTreeMap<String, ${valType}>`;
      } else {
        base = "std::collections::BTreeMap<String, serde_json::Value>";
      }
      break;
    }
    default:
      throw new Error(`unsupported schema type for ${defName}.${propName}: ${JSON.stringify(node.type)}`);
  }

  return nullable ? `Option<${base}>` : base;
}

/**
 * Render `dcgrep_wire.rs` from parsed JSON Schema text.
 * @param {string} schemaText
 * @returns {string}
 */
export function renderDcgrepWire(schemaText) {
  const doc = JSON.parse(schemaText);
  const defs = doc.$defs;
  if (!defs || typeof defs !== "object") {
    throw new Error("dcgrep.schema.json contains no $defs");
  }

  const lines = [
    "// @generated from contracts/dcgrep.schema.json by scripts/generate-dcgrep-wire.mjs; DO NOT EDIT.",
    "#![allow(dead_code)]",
    "",
    "use serde::{Deserialize, Serialize};",
    "",
  ];

  const schemaVersion = doc["x-dcgrep-schema-version"];
  if (typeof schemaVersion === "number") {
    lines.push(`pub const SCHEMA_VERSION: u32 = ${schemaVersion};`, "");
  }

  for (const defName of Object.keys(defs).sort()) {
    const def = defs[defName];
    const rustName = RUST_TYPE_NAME[defName] ?? defName;
    const isReq = REQUEST_DEFS.has(defName);
    const isResp = RESPONSE_ENVELOPE_DEFS.has(defName);
    const required = new Set(def.required ?? []);

    if (isReq) {
      lines.push("#[derive(Debug, Default, Clone, Serialize, Deserialize)]");
    } else {
      lines.push("#[derive(Debug, Default, Clone, Serialize, Deserialize)]");
    }
    lines.push(`pub struct ${rustName} {`);

    const propNames = Object.keys(def.properties ?? {}).sort();
    let wroteError = false;
    for (const propName of propNames) {
      const prop = def.properties[propName];
      const rustType = resolveRustType(defName, propName, prop);

      if (isReq && !required.has(propName)) {
        lines.push("    #[serde(default)]");
        if (rustType.startsWith("Option<")) {
          lines.push('    #[serde(skip_serializing_if = "Option::is_none")]');
        }
      } else if (!isReq) {
        lines.push("    #[serde(default)]");
      }

      lines.push(`    pub ${propName}: ${rustType},`);

      if (isResp && propName === "ok") {
        lines.push("    #[serde(default)]");
        lines.push("    pub error: Option<String>,");
        wroteError = true;
      }
    }

    if (isResp && !wroteError) {
      lines.push("    #[serde(default)]");
      lines.push("    pub error: Option<String>,");
    }

    lines.push("}", "");
  }

  return `${lines.join("\n").trimEnd()}\n`;
}

/**
 * Generate or check `dcgrep_wire.rs` on disk.
 * @param {{ check?: boolean, schemaPath?: string, outputPath?: string }} [options]
 * @returns {{ changed: boolean }}
 */
export function generateDcgrepWire({
  check = false,
  schemaPath = DEFAULT_SCHEMA_PATH,
  outputPath = DEFAULT_OUTPUT_PATH,
} = {}) {
  const schemaText = readFileSync(schemaPath, "utf8");
  const generated = renderDcgrepWire(schemaText);

  if (check) {
    let existing = "";
    try {
      existing = readFileSync(outputPath, "utf8").replace(/\r\n/g, "\n");
    } catch (err) {
      throw new Error(
        `failed to read ${outputPath}: ${err instanceof Error ? err.message : String(err)}\n` +
          "Regenerate with: bun run generate:dcgrep-wire",
      );
    }
    if (existing !== generated) {
      throw new Error(
        `${outputPath} is stale relative to ${schemaPath}.\n` +
          "Regenerate with: bun run generate:dcgrep-wire",
      );
    }
    return { changed: false };
  }

  writeFileSync(outputPath, generated, "utf8");
  return { changed: true };
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const args = new Set(process.argv.slice(2));
  const check = args.has("--check");
  try {
    generateDcgrepWire({ check });
  } catch (err) {
    console.error(`FAIL: ${err instanceof Error ? err.message : String(err)}`);
    process.exit(1);
  }
}
