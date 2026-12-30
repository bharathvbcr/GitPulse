// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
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

const locked = lockedPackages();

describe("production advisory floors (bun audit --prod)", () => {
  it("reads resolved packages out of the lockfile", () => {
    // Several checks below pass on an empty list, because absence is the expected state.
    // This one fails if the parser stops finding packages, which would turn them all green.
    expect(locked.get("expo") ?? []).not.toHaveLength(0);
    expect(locked.size).toBeGreaterThan(100);
  });

  it("resolves no zod below 4.6.6 (GHSA-mrhx-c7xc-m3w5)", () => {
    // Expo SDK 58 no longer pulls zod in at all, so an empty list is the expected state; the
    // override in package.json keeps any zod that returns at or above the floor.
    const versions = locked.get("zod") ?? [];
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

  it("has no minimatch in the affected 11.0.6 to 11.0.9 range (GHSA-3924-r96c-gp9w)", () => {
    for (const v of locked.get("minimatch") ?? []) {
      const affected = atLeast(v, "11.0.6") && !atLeast(v, "11.0.10");
      expect(affected, `minimatch@${v}`).toBe(false);
    }
  });

  it("has no minimatch 11.x below 11.0.25 (GHSA-p9q2-3w37-w9wr, GHSA-49wm-jrhm-7jr8, GHSA-2mvf-44v5-7m6v)", () => {
    for (const v of locked.get("minimatch") ?? []) {
      const affected = atLeast(v, "11.0.0") && !atLeast(v, "11.0.25");
      expect(affected, `minimatch@${v}`).toBe(false);
    }
  });

  it("has no js-yaml 4.x below 4.3.3 (GHSA-2xrw-5p2q-h55j)", () => {
    for (const v of locked.get("js-yaml") ?? []) {
      const affected = atLeast(v, "4.0.0") && !atLeast(v, "4.3.3");
      expect(affected, `js-yaml@${v}`).toBe(false);
    }
  });

  it("has no ws 7.x below 7.5.15 (GHSA-rx28-c24h-x234, GHSA-w7p6-25gg-jppr)", () => {
    for (const v of locked.get("ws") ?? []) {
      const affected = atLeast(v, "7.0.0") && !atLeast(v, "7.5.15");
      expect(affected, `ws@${v}`).toBe(false);
    }
  });

  it("has no cross-spawn 7.x below 7.1.1 (GHSA-w3gc-668g-rf8f)", () => {
    for (const v of locked.get("cross-spawn") ?? []) {
      const affected = Number(v.split(".")[0]) === 7 && !atLeast(v, "7.1.1");
      expect(affected, `cross-spawn@${v}`).toBe(false);
    }
  });

  it("has no node-forge below 1.5.0 (GHSA-4f24-j528-49r3)", () => {
    // Expo's command line and its code-signing tool pull it in.
    const versions = locked.get("node-forge") ?? [];
    expect(versions.length).toBeGreaterThan(0);
    for (const v of versions) expect(atLeast(v, "1.5.0"), `node-forge@${v}`).toBe(true);
  });

  it("has no semver below 6.3.2, or 7.x below 7.8.6 (GHSA-rfgr-cjwv-66j6)", () => {
    // 6.0.0 to 6.3.1 (Babel's line) is affected as well; 6.3.2 fixes it.
    const floors: Record<string, string> = { "6": "6.3.2", "7": "7.8.6" };
    const versions = locked.get("semver") ?? [];
    expect(versions.length).toBeGreaterThan(0);
    for (const v of versions) {
      const floor = floors[v.split(".")[0]];
      expect(floor === undefined || atLeast(v, floor), `semver@${v}`).toBe(true);
    }
  });

  it("has no cross-spawn in the affected 7.0.0 to 7.1.0 range (GHSA-ghv9-86vm-4v8m)", () => {
    // First patched release is 7.1.0; the advisory also covers everything below 6.0.7.
    const versions = locked.get("cross-spawn") ?? [];
    expect(versions.length).toBeGreaterThan(0);
    for (const v of versions) {
      const major = Number(v.split(".")[0]);
      const affected = major === 7 ? !atLeast(v, "7.1.0") : !atLeast(v, "6.0.7");
      expect(affected, `cross-spawn@${v}`).toBe(false);
    }
  });

  it("has no glob in the affected 13.0.5 to 14.0.5 range (GHSA-qxr8-q827-836c)", () => {
    // The only patched release is 14.0.6 (no 13.x fix). glob 7.x sits below the
    // affected range and must stay there: it is what rimraf@3 and test-exclude pin.
    // Expo SDK 58 (@expo/config-plugins 58) globs through tinyglobby, so no glob resolves at all;
    // the glob@^13 override stays to hold the floor if one returns.
    const versions = locked.get("glob") ?? [];
    for (const v of versions) {
      const affected = atLeast(v, "13.0.5") && !atLeast(v, "14.0.6");
      expect(affected, `glob@${v}`).toBe(false);
    }
  });

  // Only meaningful while some glob resolves for the config tooling (it does not under SDK 58);
  // vitest reports it skipped, not passed, when there is nothing to exercise.
  const globResolvable = (() => {
    try {
      createRequire(
        require.resolve("@expo/config-plugins/package.json", {
          paths: [path.resolve(__dirname, "..")],
        }),
      ).resolve("glob");
      return true;
    } catch {
      return false;
    }
  })();

  it.skipIf(!globResolvable)("keeps the glob entry points that the Expo config tooling calls", () => {
    // @expo/config-plugins and @expo/config call globSync, @expo/config calls
    // glob.sync, and expo-updates / @expo/fingerprint call the async glob.
    const mobileRoot = path.resolve(__dirname, "..");
    const requireFromPlugins = createRequire(
      require.resolve("@expo/config-plugins/package.json", { paths: [mobileRoot] }),
    );
    const globModule = requireFromPlugins("glob") as {
      globSync: (pattern: string, opts: { cwd: string }) => string[];
      glob: (pattern: string, opts: { cwd: string }) => Promise<string[]>;
      sync: (pattern: string, opts: { cwd: string }) => string[];
    };
    const cwd = path.join(mobileRoot, "__tests__");
    expect(globModule.globSync("dependency-advisories.test.@(ts|js)", { cwd })).toEqual([
      "dependency-advisories.test.ts",
    ]);
    expect(globModule.sync("dependency-advisories.test.ts", { cwd })).toHaveLength(1);
    return globModule.glob("dependency-advisories.test.ts", { cwd }).then((found) => {
      expect(found).toEqual(["dependency-advisories.test.ts"]);
    });
  });
});

// GHSA-qr28-fpjm-wq7f (and GHSA-vcc3-ghjq-m6fr): decode-uri-component <= 0.5.0 decodes
// malformed percent-encoded input in superlinear time. Through Expo SDK 55 it reached
// the app via expo-router > query-string@7 (its only patched release, 0.5.1, is ESM-only
// and broke that require(), so a bun patch ported the fix). Expo SDK 58's expo-router no
// longer depends on query-string, so nothing resolves the package any more; this keeps it
// that way, and keeps the retired patch from lingering as a dead patchedDependencies entry.
describe("decode-uri-component advisory (GHSA-qr28-fpjm-wq7f)", () => {
  const mobileRoot = path.resolve(__dirname, "..");

  it("does not resolve decode-uri-component at all", () => {
    // Absence, not a version floor: the patched 0.5.1 is ESM-only, so any entry means the
    // decoder-free tree regressed even when the version clears the advisory.
    expect(locked.get("decode-uri-component") ?? []).toEqual([]);
  });

  it("expo-router no longer pulls in query-string", () => {
    const router = JSON.parse(
      readFileSync(
        require.resolve("expo-router/package.json", { paths: [mobileRoot] }),
        "utf8",
      ),
    ) as { dependencies?: Record<string, string> };
    expect(Object.keys(router.dependencies ?? {})).not.toContain("query-string");
    expect(locked.get("query-string") ?? []).toEqual([]);
  });

  it("carries no stale decode-uri-component patch", () => {
    const pkg = JSON.parse(readFileSync(path.join(mobileRoot, "package.json"), "utf8")) as {
      patchedDependencies?: Record<string, string>;
    };
    const patched = Object.keys(pkg.patchedDependencies ?? {}).filter((k) =>
      k.startsWith("decode-uri-component@"),
    );
    // A patch is only legitimate while the patched version is what the lockfile resolves.
    for (const key of patched) {
      expect(locked.get("decode-uri-component") ?? [], key).toContain(key.split("@").pop());
    }
  });
});
