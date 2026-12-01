import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * `@xterm/addon-fit` stayed in package.json after the device-cell fit
 * (`cellAdvance.ts` `fitCell`) replaced it, so every install fetched a package
 * nothing loaded. Each `@xterm/*` package the manifest names must be imported
 * by a tracked source file, and bun.lock's workspace entry must list exactly
 * the manifest's `@xterm/*` set.
 */
const REPO = join(dirname(fileURLToPath(import.meta.url)), "..");
const PKG = JSON.parse(readFileSync(join(REPO, "package.json"), "utf8")) as {
  dependencies?: Record<string, string>;
  devDependencies?: Record<string, string>;
};
const BUN_LOCK = JSON.parse(
  readFileSync(join(REPO, "bun.lock"), "utf8").replace(/,(\s*[}\]])/g, "$1"),
) as { workspaces: Record<string, { dependencies?: Record<string, string> }> };

const declared = (deps: Record<string, string> | undefined): string[] =>
  Object.keys(deps ?? {}).filter((name) => name.startsWith("@xterm/")).sort();

const SOURCE = /\.(?:ts|svelte|js|mjs|html)$/;
// `from "x"`, `import("x")`, `require("x")`: a specifier in a module position,
// not a package name in prose.
const IMPORTED = /(?:\bfrom\s*|\bimport\s*\(\s*|\brequire\s*\(\s*)["'](@xterm\/[a-z0-9-]+)["']/g;

function importedXtermPackages(): Set<string> {
  const files = execFileSync("git", ["ls-files", "-z", "--", "src", "scripts", "harness"], {
    cwd: REPO,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  })
    .split("\0")
    .filter((file) => SOURCE.test(file) && !file.endsWith(".test.ts"));
  const found = new Set<string>();
  for (const file of files) {
    const text = readFileSync(join(REPO, file), "utf8");
    for (const match of text.matchAll(IMPORTED)) found.add(match[1]);
  }
  return found;
}

describe("@xterm dependencies", () => {
  it("names only packages that source loads", () => {
    const imported = importedXtermPackages();
    const unused = declared({ ...PKG.dependencies, ...PKG.devDependencies }).filter(
      (name) => !imported.has(name),
    );
    expect(unused).toEqual([]);
  });

  it("matches the lockfile's workspace entry", () => {
    expect(declared(BUN_LOCK.workspaces[""]?.dependencies)).toEqual(declared(PKG.dependencies));
  });
});
