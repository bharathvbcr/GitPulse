/**
 * Primary build boundary contract for `waylode-audit`.
 *
 * Primary (`GitPulse`) must ONLY use the local-only feature set of `waylode-audit`
 * (hash-chaining, redaction, and local export formatters). This test fails CI if:
 * - `src-tauri/Cargo.toml` enables `enterprise-siem` or omits `default-features = false`
 *   on `waylode-audit`, or
 * - `src-tauri/crates/waylode-audit/Cargo.toml` enables any outbound HTTP client crate
 *   (`reqwest`, `hyper`, `ureq`, `surf`, `isahc`, `attohttpc`) by default or outside
 *   `enterprise-siem`.
 */
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const APP_CARGO = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
const AUDIT_CARGO = readFileSync(
  path.join(REPO_ROOT, "src-tauri", "crates", "waylode-audit", "Cargo.toml"),
  "utf8",
);

const OUTBOUND_HTTP_CRATES = ["reqwest", "hyper", "ureq", "surf", "isahc", "attohttpc"];

function extractTable(toml: string, name: string): string {
  const header = `[${name}]`;
  const lines = toml.split("\n");
  const start = lines.findIndex((line) => line.trim() === header);
  if (start < 0) return "";
  const body: string[] = [];
  for (const line of lines.slice(start + 1)) {
    if (/^\s*\[/.test(line)) break;
    if (!line.trim().startsWith("#")) body.push(line);
  }
  return body.join("\n");
}

describe("Primary waylode-audit local-only boundary", () => {
  it("depends on waylode-audit with default-features = false and without enterprise-siem", () => {
    const deps = extractTable(APP_CARGO, "dependencies");
    const match = /^\s*waylode-audit\s*=\s*(.+)$/m.exec(deps);
    expect(match, "src-tauri/Cargo.toml must declare waylode-audit").not.toBeNull();
    const spec = match![1];
    expect(spec).toContain("default-features = false");
    expect(spec).not.toContain("enterprise-siem");

    const features = extractTable(APP_CARGO, "features");
    expect(features).not.toContain("enterprise-siem");
    expect(features).not.toContain("waylode-audit/");
  });

  it("keeps waylode-audit default features empty and gates all outbound HTTP clients behind enterprise-siem", () => {
    const features = extractTable(AUDIT_CARGO, "features");
    expect(features).toMatch(/^\s*default\s*=\s*\[\s*\]/m);
    expect(features).toMatch(/^\s*enterprise-siem\s*=/m);

    const deps = extractTable(AUDIT_CARGO, "dependencies");
    for (const crate of OUTBOUND_HTTP_CRATES) {
      const entry = new RegExp(`^\\s*${crate}\\s*=\\s*(.+)$`, "m").exec(deps);
      if (entry) {
        expect(entry[1], `${crate} in waylode-audit must be optional`).toMatch(
          /optional\s*=\s*true/,
        );
      }
    }
  });
});
