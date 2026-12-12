import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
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
) as {
  workspaces: Record<
    string,
    { dependencies?: Record<string, string>; devDependencies?: Record<string, string> }
  >;
};

const declared = (deps: Record<string, string> | undefined): string[] =>
  Object.keys(deps ?? {}).filter((name) => name.startsWith("@xterm/")).sort();

const SOURCE = /\.(?:ts|svelte|js|mjs|html)$/;
// `from "x"`, `import("x")`, `require("x")`: a specifier in a module position,
// not a package name in prose.
const IMPORTED = /(?:\bfrom\s*|\bimport\s*\(\s*|\brequire\s*\(\s*)["'](@xterm\/[a-z0-9-]+)["']/g;

/**
 * Source with its comments blanked, carried across lines: the house style wraps
 * block comments as indented prose with no gutter, so a per-line test cannot
 * tell a commented-out `import` from a live one. Strings are tracked so a `//`
 * inside a URL literal does not start a comment; the specifier itself survives.
 */
export function withoutComments(text: string): string {
  let out = "";
  let i = 0;
  let quote = "";
  while (i < text.length) {
    const ch = text[i];
    const two = text.slice(i, i + 2);
    if (quote) {
      out += ch;
      if (ch === "\\") out += text[i + 1] ?? "";
      if (ch === "\\") i += 1;
      else if (ch === quote) quote = "";
      i += 1;
    } else if (two === "//") {
      while (i < text.length && text[i] !== "\n") i += 1;
    } else if (two === "/*") {
      const end = text.indexOf("*/", i + 2);
      i = end === -1 ? text.length : end + 2;
    } else if (text.startsWith("<!--", i)) {
      const end = text.indexOf("-->", i + 4);
      i = end === -1 ? text.length : end + 3;
    } else {
      if (ch === '"' || ch === "'" || ch === "`") quote = ch;
      out += ch;
      i += 1;
    }
  }
  return out;
}

export function xtermImports(text: string): Set<string> {
  return new Set([...withoutComments(text).matchAll(IMPORTED)].map((match) => match[1]));
}

function importedXtermPackages(): Set<string> {
  const files = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "src", "scripts", "harness", "packages/waylode-ui/src"], {
    cwd: REPO,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  })
    .split("\0")
    .filter((file) => SOURCE.test(file) && !file.endsWith(".test.ts"));
  const found = new Set<string>();
  for (const file of files) {
    const full = join(REPO, file);
    if (!existsSync(full)) continue;
    for (const name of xtermImports(readFileSync(full, "utf8"))) found.add(name);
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

  it("declares every package that source loads", () => {
    const manifest = new Set(declared({ ...PKG.dependencies, ...PKG.devDependencies }));
    const undeclared = [...importedXtermPackages()].filter((name) => !manifest.has(name)).sort();
    expect(undeclared).toEqual([]);
  });

  it("matches the lockfile's workspace entry", () => {
    const workspace = BUN_LOCK.workspaces[""];
    expect(declared(workspace?.dependencies)).toEqual(declared(PKG.dependencies));
    expect(declared(workspace?.devDependencies)).toEqual(declared(PKG.devDependencies));
  });
});

describe("the import scan", () => {
  it("counts a live import in each module position", () => {
    const text = [
      'import { A } from "@xterm/addon-a";',
      'const b = await import("@xterm/addon-b");',
      'const c = require("@xterm/addon-c");',
    ].join("\n");
    expect([...xtermImports(text)].sort()).toEqual(["@xterm/addon-a", "@xterm/addon-b", "@xterm/addon-c"]);
  });

  it("ignores line, block and HTML comments, including prose-wrapped block lines", () => {
    const text = [
      '// import { A } from "@xterm/addon-a";',
      "/* the old path wrapped here:",
      '   import { B } from "@xterm/addon-b";',
      "   and carried on */",
      '<!-- import { C } from "@xterm/addon-c"; -->',
    ].join("\n");
    expect([...xtermImports(text)]).toEqual([]);
  });

  it("keeps an import that follows a URL literal or a closed comment", () => {
    const text = 'const u = "https://x.test/"; import { A } from "@xterm/addon-a"; /* c */ import("@xterm/addon-b");';
    expect([...xtermImports(text)].sort()).toEqual(["@xterm/addon-a", "@xterm/addon-b"]);
  });
});
