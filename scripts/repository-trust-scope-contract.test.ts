// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * The trust scopes Rust sends are the scopes the desktop matches on.
 *
 * `repository_trust::TrustScope` is serialised by name and read in
 * `repositoryTrust.ts` as a string union. A variant added on one side and not
 * the other does not fail anywhere a compiler looks: the desktop compares a
 * spelling it has never heard of against `"none"`, finds it different, and
 * treats the repository as admitted (or, spelled the other way round, asks
 * again for a repository that needs nothing). "Inert" is the first scope that
 * is neither trusted nor refused, which makes the drift a security question
 * and not a cosmetic one: a screen that called an inert repository trusted
 * would skip the prompt that its terminals and agents still need.
 *
 * Rust owns the enum and TypeScript owns the union. Only a test that reads both
 * can hold them together, so it matches on the source text.
 */
const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const TRUST_RS = path.join(ROOT, "src-tauri", "src", "repository_trust.rs");
const TRUST_TS = path.join(ROOT, "src", "lib", "repos", "repositoryTrust.ts");
const SECURITY = path.join(ROOT, "docs", "SECURITY.md");

const read = (file: string) => readFileSync(file, "utf8");

/** `CamelCase` to the `snake_case` serde writes. */
function snake(name: string): string {
  return name.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
}

function rustVariants(source: string, enumName: string): string[] {
  const body = source.match(new RegExp(`pub enum ${enumName} \\{([\\s\\S]*?)\\n\\}`));
  expect(body, `repository_trust.rs must declare ${enumName}`).not.toBeNull();
  return [...body![1].matchAll(/^\s{4}([A-Z][A-Za-z]+),\s*$/gm)].map((m) => snake(m[1]));
}

function tsUnion(source: string, typeName: string): string[] {
  const decl = source.match(new RegExp(`export type ${typeName} =([^;]+);`));
  expect(decl, `repositoryTrust.ts must declare ${typeName}`).not.toBeNull();
  return [...decl![1].matchAll(/"([a-z_]+)"/g)].map((m) => m[1]);
}

describe("the trust scope contract", () => {
  it("spells every Rust scope the way the desktop does, and no other", () => {
    const rust = rustVariants(read(TRUST_RS), "TrustScope");
    const ts = tsUnion(read(TRUST_TS), "TrustScope");
    expect(rust.length).toBeGreaterThanOrEqual(5);
    expect([...ts].sort()).toEqual([...rust].sort());
  });

  it("keeps inert admission out of the scopes that count as trusted", () => {
    const source = read(TRUST_TS);
    const fully = source.match(/export function isFullyTrusted[\s\S]*?\n\}/);
    expect(fully, "isFullyTrusted must exist").not.toBeNull();
    expect(fully![0]).not.toContain('"inert"');
    expect(fully![0]).not.toContain('"none"');
    for (const scope of ["checkout", "repository", "folder"]) expect(fully![0]).toContain(`"${scope}"`);
  });

  it("says the same thing about an inert repository everywhere it is said", () => {
    const notice = read(TRUST_TS).match(/export const INERT_NOTICE = "([^"]+)";/);
    expect(notice, "INERT_NOTICE must be a literal").not.toBeNull();
    expect(notice![1]).toBe("Allowed automatically: nothing in its Git setup runs code.");
    // The security document describes the same sentence, lower-cased in prose.
    expect(read(SECURITY).toLowerCase()).toContain("allowed automatically: nothing in its git setup runs code");
  });

  it("names the surfaces a grant can come from the way the settings panel shows them", () => {
    const rust = rustVariants(read(TRUST_RS), "GrantSource");
    expect([...rust].sort()).toEqual(["cli", "cli_scripted", "desktop", "unknown"]);
    const panel = read(path.join(ROOT, "src", "lib", "repos", "trustedFolders.ts"));
    for (const source of rust) {
      expect(panel, `trustedFolders.ts must say what ${source} means`).toMatch(
        source === "desktop" ? /default:/ : new RegExp(`case "${source}":`),
      );
    }
  });
});
