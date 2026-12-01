import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

// The mobile lockfile is what ships, so the advisory floors are asserted on the
// resolved versions it records rather than on the ranges in package.json: an
// override that bun silently drops (or a transitive that re-resolves) must turn
// this red, the same way `bun audit --prod` would.

type LockEntry = [ident: string, ...rest: unknown[]];

function lockedPackages(): Map<string, string[]> {
  const raw = readFileSync(path.resolve(__dirname, "../bun.lock"), "utf8");
  // bun.lock is JSONC: trailing commas only.
  const lock = JSON.parse(raw.replace(/,(\s*[}\]])/g, "$1")) as {
    packages: Record<string, LockEntry>;
  };
  const byName = new Map<string, string[]>();
  for (const entry of Object.values(lock.packages)) {
    const ident = entry[0];
    const at = ident.lastIndexOf("@");
    const name = ident.slice(0, at);
    byName.set(name, [...(byName.get(name) ?? []), ident.slice(at + 1)]);
  }
  return byName;
}

function atLeast(version: string, floor: string): boolean {
  const a = version.split(".").map(Number);
  const b = floor.split(".").map(Number);
  for (let i = 0; i < 3; i += 1) {
    if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) > (b[i] ?? 0);
  }
  return true;
}

describe("production advisory floors (bun audit --prod)", () => {
  const locked = lockedPackages();

  it("resolves zod at or above 4.6.6 (GHSA-mrhx-c7xc-m3w5)", () => {
    const versions = locked.get("zod") ?? [];
    expect(versions.length).toBeGreaterThan(0);
    for (const v of versions) expect(atLeast(v, "4.6.6"), `zod@${v}`).toBe(true);
  });

  it("has no minimatch in the affected 7.0.0 to 11.0.0 range (GHSA-g3hv-75wg-m249)", () => {
    // minimatch 3.x (glob@7) sits below the affected range and must stay there:
    // 11.x drops the callable default export that glob@7 relies on.
    for (const v of locked.get("minimatch") ?? []) {
      const major = Number(v.split(".")[0]);
      const affected = major >= 7 && !atLeast(v, "11.0.1");
      expect(affected, `minimatch@${v}`).toBe(false);
    }
  });
});
