import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  DEVCOUNCIL_CRATES,
  MARKDEV_CRATES,
  readLockedCrateRev,
  resolveLockedCrateFile,
} from "./locked-crates.mjs";

/**
 * GitPulse must build standalone from its own checkout without vendored crate
 * mirrors or manual schema copies.
 *
 * Previously this repository vendored DevCouncil and MarkDev crates under
 * `src-tauri/vendored/` and manually copied `contracts/serve.ops.schema.json`
 * from Manvi. Those crates are now pinned directly via Cargo git dependencies
 * in `src-tauri/Cargo.toml` and `src-tauri/Cargo.lock`, and the Manvi serve
 * contract is consumed via the versioned `@bharathvbcr/manvi-contracts`
 * package.
 */
const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const CARGO_TOML = path.join(REPO, "src-tauri", "Cargo.toml");
const VENDOR_DIR = path.join(REPO, "src-tauri", "vendored");

/**
 * Every inline-table dependency `path` in a Cargo manifest, in source order.
 * Bare `path = "..."` lines belong to `[[bin]]` targets, not crate deps.
 */
function pathDependencies(manifest: string): string[] {
  return manifest
    .split("\n")
    .filter((line) => line.includes("{"))
    .flatMap((line) => [...line.matchAll(/\bpath\s*=\s*"([^"]+)"/g)].map((m) => m[1]));
}

describe("GitPulse builds standalone from locked packages", () => {
  const manifest = readFileSync(CARGO_TOML, "utf8");

  it("has removed the vendored crate mirror and manual serve.ops.schema.json copy", () => {
    expect(existsSync(VENDOR_DIR), "src-tauri/vendored/ should be removed").toBe(false);
    expect(
      existsSync(path.join(REPO, "scripts", "vendor-crates.mjs")),
      "scripts/vendor-crates.mjs should be removed",
    ).toBe(false);
    expect(
      existsSync(path.join(REPO, "contracts", "serve.ops.schema.json")),
      "manual contracts/serve.ops.schema.json copy should be removed",
    ).toBe(false);
  });

  it("has no path dependency that leaves the repository or points at vendored/", () => {
    for (const dep of pathDependencies(manifest)) {
      expect(dep.startsWith(".."), `${dep} reaches outside src-tauri`).toBe(false);
      expect(dep.startsWith("vendored/"), `${dep} still points at vendored/`).toBe(false);
      const resolved = path.resolve(path.dirname(CARGO_TOML), dep);
      expect(resolved.startsWith(REPO + path.sep), `${dep} resolves outside the repository`).toBe(true);
      expect(existsSync(path.join(resolved, "Cargo.toml")), `${dep} has no manifest`).toBe(true);
    }
  });

  it("locks all 12 DevCouncil crates to a single 40-char commit SHA in Cargo.lock", () => {
    const revs = new Map<string, string | null>();
    for (const crate of DEVCOUNCIL_CRATES) {
      revs.set(crate, readLockedCrateRev(crate));
    }
    const missing = [...revs.entries()].filter(([, rev]) => !rev).map(([crate]) => crate);
    expect(missing, `DevCouncil crates missing git lock: ${missing.join(", ")}`).toEqual([]);

    const unique = new Set(revs.values());
    expect(unique.size, `DevCouncil crates span multiple commits: ${[...unique].join(", ")}`).toBe(1);
    const [rev] = unique;
    expect(rev).toMatch(/^[0-9a-f]{40}$/);
  });

  it("locks all 4 MarkDev crates to a single 40-char commit SHA in Cargo.lock", () => {
    const revs = new Map<string, string | null>();
    for (const crate of MARKDEV_CRATES) {
      revs.set(crate, readLockedCrateRev(crate));
    }
    const missing = [...revs.entries()].filter(([, rev]) => !rev).map(([crate]) => crate);
    expect(missing, `MarkDev crates missing git lock: ${missing.join(", ")}`).toEqual([]);

    const unique = new Set(revs.values());
    expect(unique.size, `MarkDev crates span multiple commits: ${[...unique].join(", ")}`).toBe(1);
    const [rev] = unique;
    expect(rev).toMatch(/^[0-9a-f]{40}$/);
  });

  it("resolves dc-redact contextual redaction and devmap-extract schema >= 135 from locked crates", () => {
    const contextual = resolveLockedCrateFile("dc-redact", path.join("src", "contextual.rs"));
    expect(existsSync(contextual), "dc-redact/src/contextual.rs must exist in locked crate").toBe(true);

    const cacheRs = readFileSync(resolveLockedCrateFile("devmap-extract", path.join("src", "cache.rs")), "utf8");
    const match = /pub const EXTRACTION_SCHEMA_VERSION:\s*&str\s*=\s*"(\d+)"/.exec(cacheRs);
    expect(match, "EXTRACTION_SCHEMA_VERSION not found in locked devmap-extract").not.toBeNull();
    expect(Number(match![1])).toBeGreaterThanOrEqual(135);
  });

  it("declares @bharathvbcr/manvi-contracts in package.json with versioned metadata", () => {
    const rootPkg = JSON.parse(readFileSync(path.join(REPO, "package.json"), "utf8")) as {
      devDependencies?: Record<string, string>;
    };
    expect(rootPkg.devDependencies?.["@bharathvbcr/manvi-contracts"]).toBeDefined();

    const contractsPkg = JSON.parse(
      readFileSync(path.join(REPO, "packages", "manvi-contracts", "package.json"), "utf8"),
    ) as { name?: string; version?: string; manvi?: { serve_ops_schema_sha256?: string } };
    expect(contractsPkg.name).toBe("@bharathvbcr/manvi-contracts");
    expect(contractsPkg.version).toMatch(/^\d+\.\d+\.\d+/);
    expect(contractsPkg.manvi?.serve_ops_schema_sha256).toMatch(/^[0-9a-f]{64}$/);
  });
});
