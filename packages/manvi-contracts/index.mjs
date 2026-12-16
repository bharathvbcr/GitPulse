import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const DIR = path.dirname(fileURLToPath(import.meta.url));
export const SERVE_OPS_SCHEMA_PATH = path.join(DIR, "serve.ops.schema.json");
export function readServeOpsSchemaText() {
  return readFileSync(SERVE_OPS_SCHEMA_PATH, "utf8");
}
export function readServeOpsSchema() {
  return JSON.parse(readServeOpsSchemaText());
}
