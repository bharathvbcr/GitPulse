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
    const versions = locked.get("glob") ?? [];
    expect(versions.length).toBeGreaterThan(0);
    for (const v of versions) {
      const affected = atLeast(v, "13.0.5") && !atLeast(v, "14.0.6");
      expect(affected, `glob@${v}`).toBe(false);
    }
  });

  it("keeps the glob entry points that the Expo config tooling calls", () => {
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

// GHSA-qr28-fpjm-wq7f (and GHSA-vcc3-ghjq-m6fr): decode-uri-component's fallback
// decoder is superlinear on malformed input with many distinct percent-encoded
// runs. Its only patched release (0.5.1) is ESM-only and breaks the require() in
// query-string@7, so apps/mobile carries a bun patch (patches/) that ports the
// 0.5.1 single-pass decoder to CommonJS. This resolves query-string the way
// expo-router does and times the advisory's payload shape against itself at a
// smaller size, so the bound is a growth ratio, not an absolute wall-clock limit.
describe("decode-uri-component advisory (GHSA-qr28-fpjm-wq7f)", () => {
  const mobileRoot = path.resolve(__dirname, "..");
  const requireFromRouter = createRequire(
    require.resolve("expo-router/package.json", { paths: [mobileRoot] }),
  );
  const queryString = requireFromRouter("query-string") as {
    parse(input: string): Record<string, string | string[] | null>;
  };

  // The advisory's proof of concept: k distinct runs, then %zz to force the fallback.
  function payload(k: number): string {
    let out = "";
    for (let i = 0; i < k; i += 1) {
      const high = Math.floor(i / 256).toString(16).padStart(2, "0");
      const low = (i % 256).toString(16).padStart(2, "0");
      out += `%${high}%${low}x`;
    }
    return `${out}%zz`;
  }

  function millis(k: number): number {
    const input = `a=${payload(k)}`;
    const start = performance.now();
    queryString.parse(input);
    return performance.now() - start;
  }

  it("grows linearly with the number of distinct percent-encoded runs", () => {
    const small = 3000;
    const factor = 4;
    millis(small); // warm the regex and decoder paths
    const baseline = Math.min(millis(small), millis(small), millis(small));
    const large = millis(small * factor);
    // Linear is about 4x the baseline; the quadratic replace loop is about 16x.
    // The constant absorbs timer jitter when the baseline is only a few ms.
    expect(large, `baseline ${baseline.toFixed(1)} ms, large ${large.toFixed(1)} ms`).toBeLessThan(
      factor * 2 * baseline + 50,
    );
  });

  it("decodes fallback cases one level per call, leaving invalid escapes literal", () => {
    const parse = (v: string) => queryString.parse(`a=${v}`).a;
    expect(parse("st%C3%A5le%zz")).toBe("st\u00e5le%zz");
    expect(parse("%C3%A5%ab")).toBe("\u00e5%ab");
    expect(parse("a%FE%FFb%zz")).toBe("a\uFFFD\uFFFDb%zz");
    expect(parse("%25C2%zz")).toBe("%C2%zz");
  });

  it("resolves the patched decode-uri-component 0.2.2 and records the patch", () => {
    const pkg = JSON.parse(readFileSync(path.join(mobileRoot, "package.json"), "utf8")) as {
      patchedDependencies?: Record<string, string>;
    };
    const patchFile = pkg.patchedDependencies?.["decode-uri-component@0.2.2"];
    expect(patchFile).toBeTruthy();
    const patch = readFileSync(path.join(mobileRoot, patchFile ?? ""), "utf8");
    expect(patch).toContain("single pass");

    const decoder = createRequire(requireFromRouter.resolve("query-string"))(
      "decode-uri-component/package.json",
    ) as { version: string };
    expect(decoder.version).toBe("0.2.2");
    const source = readFileSync(
      createRequire(requireFromRouter.resolve("query-string")).resolve("decode-uri-component"),
      "utf8",
    );
    expect(source).not.toContain("new RegExp(key");
  });
});
