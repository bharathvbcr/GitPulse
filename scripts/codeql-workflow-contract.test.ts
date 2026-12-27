// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { beforeAll, describe, expect, it } from "vitest";

/**
 * CodeQL runs from `.github/workflows/codeql.yml` so that Rust test code stays
 * out of the scan. Both ways of leaving code out can go wrong without a sound: a
 * dropped option brings the test alerts back, and an ignore pattern that is too
 * wide stops scanning code that ships while the check stays green. The second is
 * the one nobody would notice, so every ignored Rust file is checked here.
 */
const REPO = fileURLToPath(new URL("..", import.meta.url));
const read = (file: string) => readFileSync(path.join(REPO, file), "utf8");
const CONFIG = ".github/codeql/codeql-config.yml";

/** For what reads every Rust file: about a second alone, but a busy macOS runner took it past vitest's 5 s default. */
const WHOLE_TREE_TIMEOUT_MS = 60_000;

/** The entries of the config's `paths-ignore` list. */
export function ignorePatterns(config: string): string[] {
  const block = /^paths-ignore:\n((?:[ \t]+.*\n?)*)/m.exec(config)?.[1] ?? "";
  return [...block.matchAll(/^\s*- (?:"([^"]+)"|(\S+))\s*$/gm)].map((match) => match[1] ?? match[2]);
}

/** A CodeQL path pattern: `**` spans folders, `*` stays inside one name. */
export function patternRegExp(pattern: string): RegExp {
  const source = pattern
    .split(/(\*\*\/|\/\*\*$|\*)/)
    .map((part) => {
      if (part === "**/") return "(?:.*/)?";
      if (part === "/**") return "/.*";
      if (part === "*") return "[^/]*";
      return part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    })
    .join("");
  return new RegExp(`^${source}$`);
}

/** Blanks comments and the contents of string literals, keeping every offset. */
export function blankRust(source: string): string {
  const blank = (text: string) => text.replace(/[^\n]/g, " ");
  return source.replace(
    /\/\/[^\n]*|\/\*[\s\S]*?\*\/|\bb?r(#*)"[\s\S]*?"\1|b?"(?:\\[\s\S]|[^"\\])*"|b?'(?:\\(?:u\{[^}]*\}|x..|.)|[^\\'\n])'/g,
    blank,
  );
}

/** The comma-separated terms of a cfg list, without splitting nested ones. */
function cfgTerms(list: string): string[] {
  let depth = 0;
  let term = "";
  const terms: string[] = [];
  for (const ch of list) {
    if (ch === "," && depth === 0) {
      terms.push(term);
      term = "";
      continue;
    }
    if (ch === "(") depth += 1;
    if (ch === ")") depth -= 1;
    term += ch;
  }
  return [...terms, term].filter((entry) => entry.trim() !== "");
}

/** True when a cfg predicate can hold only in a test build. */
export function requiresTest(predicate: string): boolean {
  const text = predicate.trim();
  if (text === "test") return true;
  const [, operator, list] = /^(all|any)\s*\(([\s\S]*)\)$/.exec(text) ?? [];
  if (operator === undefined) return false;
  const terms = cfgTerms(list);
  return operator === "all" ? terms.some(requiresTest) : terms.length > 0 && terms.every(requiresTest);
}

/** The paths rustc would try for one declaration, and whether only a test build reads it. */
interface Reference {
  candidates: string[];
  test: boolean;
}

/**
 * The files `file` pulls in: `mod name;` (with `#[path]` and inside inline
 * modules) and `include!("...")`. Paths are relative to the repository.
 */
export function fileReferences(file: string, source: string): Reference[] {
  // Most files declare no other file. Parsing all of them took longer than a
  // test may on a busy runner, so those are passed over before the slow part.
  if (!/\bmod\b[^;{]*;|\binclude!/.test(source)) return [];
  const code = blankRust(source);
  const dir = path.posix.dirname(file);
  const stem = path.posix.basename(file, ".rs");
  const own = ["lib", "main", "mod", "build"].includes(stem) ? dir : path.posix.join(dir, stem);
  const found: Reference[] = [];
  const scopes: Array<{ depth: number; name: string; test: boolean }> = [];
  let depth = 0;
  const token =
    /((?:#\s*\[(?:[^[\]]|\[[^\]]*\])*\]\s*)*)(?:(?:pub\s*(?:\([^)]*\)\s*)?)?\bmod\s+(?:r#)?(\w+)\s*([;{])|\binclude!\s*\()|[{}]/g;
  for (const match of code.matchAll(token)) {
    const inTest = scopes.some((scope) => scope.test);
    if (match[0] === "{") depth += 1;
    else if (match[0] === "}") {
      depth -= 1;
      if (scopes.at(-1)?.depth === depth) scopes.pop();
    }
    if (match[0] === "{" || match[0] === "}") continue;
    // Read cfg from the blanked copy, so that a commented-out one does not count.
    const cfgs = [...match[1].matchAll(/#\s*\[\s*cfg\s*\(([\s\S]*?)\)\s*\]/g)].map((cfg) => cfg[1]);
    const test = inTest || cfgs.some(requiresTest);
    if (match[2] === undefined) {
      const target = /^\s*"([^"]+)"/.exec(source.slice(match.index + match[0].length))?.[1];
      if (target?.endsWith(".rs")) found.push({ candidates: [path.posix.join(dir, target)], test });
    } else {
      // Attribute text comes from the source: the blanked copy has no strings.
      const attributes = source.slice(match.index, match.index + match[1].length);
      if (match[3] === "{") {
        scopes.push({ depth, name: match[2], test });
        depth += 1;
      } else {
        const nested = scopes.map((scope) => scope.name);
        const custom = [...attributes.matchAll(/\bpath\s*=\s*"([^"]+)"/g)].map((entry) => entry[1]);
        const base = path.posix.join(own, ...nested);
        const candidates = [
          ...custom.map((entry) => path.posix.join(nested.length > 0 ? base : dir, entry)),
          path.posix.join(base, `${match[2]}.rs`),
          path.posix.join(base, match[2], "mod.rs"),
        ];
        found.push({ candidates, test });
      }
    }
  }
  // A misread file could hide a shipped module inside a test scope.
  if (depth !== 0) throw new Error(`${file}: braces do not balance, so its modules cannot be read`);
  return found;
}

/** True for a file in the crate folder `folder` (such as `tests`), which Cargo builds as targets of their own. */
function isCrateTarget(file: string, folder: string): boolean {
  const at = file.indexOf(`/${folder}/`);
  return at !== -1 && existsSync(path.join(REPO, file.slice(0, at), "Cargo.toml"));
}

describe("the CodeQL workflow", () => {
  const workflow = read(".github/workflows/codeql.yml");
  const legs = workflow.split(/\n(?= {10}- language: )/).slice(1);

  it("scans every language default setup scanned, under the same categories", () => {
    expect(legs.map((leg) => /- language: (\S+)/.exec(leg)?.[1])).toEqual(["actions", "go", "javascript-typescript", "rust"]);
    expect(workflow).toContain('category: "/language:${{ matrix.language }}"');
  });

  it("turns cfg(test) off for the whole job, because extraction runs in the analyze step", () => {
    expect(workflow).toMatch(/^ {4}env:\n(?: {6}#.*\n)* {6}CODEQL_EXTRACTOR_RUST_OPTION_CARGO_CFG_OVERRIDES: "-test"$/m);
  });

  it("gives the config to the Rust job alone", () => {
    expect(workflow).toContain("config-file: ${{ matrix.config-file }}");
    const withConfig = legs.filter((leg) => leg.includes(`config-file: ./${CONFIG}`));
    expect(withConfig).toHaveLength(1);
    expect(withConfig[0]).toContain("- language: rust\n");
  });

  it("lets a scan of main finish when another merge lands", () => {
    expect(workflow).toContain("cancel-in-progress: ${{ github.event_name == 'pull_request' }}");
  });

  it("runs init and analyze from one release of the action, which refuses a mix", () => {
    const pins = [...workflow.matchAll(/github\/codeql-action\/(\w+)@([0-9a-f]{40})/g)];
    expect(pins.map((pin) => pin[1])).toEqual(["init", "analyze"]);
    expect(pins[0][2]).toBe(pins[1][2]);
  });
});

describe("the CodeQL ignore list", () => {
  const patterns = ignorePatterns(read(CONFIG));
  let files: string[] = [];
  let ignored = new Set<string>();

  beforeAll(() => {
    files = execFileSync("git", ["ls-files", "-z", "--", "*.rs"], { cwd: REPO, encoding: "utf8", maxBuffer: 1 << 26 })
      .split("\0")
      .filter((file) => file !== "" && existsSync(path.join(REPO, file)));
    ignored = new Set(files.filter((file) => patterns.some((pattern) => patternRegExp(pattern).test(file))));
  }, WHOLE_TREE_TIMEOUT_MS);

  it("has no pattern that matches nothing", () => {
    expect(patterns.length).toBeGreaterThan(0);
    for (const pattern of patterns) expect(files.some((file) => patternRegExp(pattern).test(file)), pattern).toBe(true);
  });

  it("keeps the framework ports, which ship, in the scan", () => {
    expect(files.some((file) => file.startsWith("src-tauri/framework/"))).toBe(true);
    expect([...ignored].filter((file) => file.startsWith("src-tauri/framework/"))).toEqual([]);
  });

  it("covers the integration tests in src-tauri/tests", () => {
    expect(files.filter((file) => file.startsWith("src-tauri/tests/") && !ignored.has(file))).toEqual([]);
  });

  it("ignores no file that a build without cfg(test) compiles", () => {
    // Every ignored file must be an integration test, or be declared by some
    // other file, and no scanned file may declare or include it outside a test.
    // Benchmarks and examples may: they are scanned, but they do not ship.
    const tracked = new Set(files);
    const declared = new Set<string>();
    const shipped: string[] = [];
    for (const file of files) {
      const kept = !ignored.has(file) && !isCrateTarget(file, "benches") && !isCrateTarget(file, "examples");
      for (const { candidates, test } of fileReferences(file, read(file))) {
        for (const candidate of candidates) declared.add(candidate);
        const target = candidates.find((candidate) => tracked.has(candidate));
        if (kept && !test && target !== undefined && ignored.has(target)) shipped.push(`${file} -> ${target}`);
      }
    }
    expect(shipped).toEqual([]);
    expect([...ignored].filter((file) => !isCrateTarget(file, "tests") && !declared.has(file))).toEqual([]);
  }, WHOLE_TREE_TIMEOUT_MS);
});

describe("the module reader behind that check", () => {
  const references = (source: string, file = "a/src/lib.rs") =>
    fileReferences(file, source).filter((entry) => !entry.test).map((entry) => entry.candidates[0]);

  it("reports a shipped module and passes over a test one", () => {
    expect(references("mod plain;\n#[cfg(test)]\nmod tests;\n")).toEqual(["a/src/plain.rs"]);
    expect(references("#[cfg(all(unix, test))] mod x_tests;")).toEqual([]);
    expect(references("mod child;", "a/src/engine.rs")).toEqual(["a/src/engine/child.rs"]);
    for (const cfg of ["all (unix, test)", "any(test, all(test, unix))", "any(test,)"]) {
      expect(references(`#[cfg(${cfg})]\nmod x_tests;`), cfg).toEqual([]);
    }
  });

  it("treats a module that some shipped build also has as shipped", () => {
    for (const cfg of ["not(test)", 'any(test, feature = "x")', "all(unix, not(test))", "unix", "any()"]) {
      expect(references(`#[cfg(${cfg})]\npub(crate) mod x_tests;`), cfg).toEqual(["a/src/x_tests.rs"]);
    }
  });

  it("follows #[path], include! and inline modules", () => {
    expect(references('#[path = "other/x_tests.rs"]\nmod x;')[0]).toBe("a/src/other/x_tests.rs");
    expect(references('include!("gen_tests.rs");')).toEqual(["a/src/gen_tests.rs"]);
    expect(references('#[cfg(test)]\ninclude!("gen_tests.rs");')).toEqual([]);
    expect(references('// #[cfg(test)]\ninclude!("gen_tests.rs");')).toEqual(["a/src/gen_tests.rs"]);
    expect(references("mod outer { fn f() {} mod inner; }\nmod after;")).toEqual(["a/src/outer/inner.rs", "a/src/after.rs"]);
    expect(references("#[cfg(test)]\nmod tests { fn f() {} mod inner; }\nmod after;")).toEqual(["a/src/after.rs"]);
  });

  it("is not misled by comments, strings or braces inside them", () => {
    expect(references('// mod a;\n/* mod b; */\nconst S: &str = "mod c; {";\nconst R: &str = r#"mod d; ""#;\nconst C: char = \'{\';\nmod e;')).toEqual(["a/src/e.rs"]);
  });

  it("refuses a file it cannot read to the end", () => {
    expect(() => references("mod a { mod b;")).toThrow("braces do not balance");
  });

  it("still names what a test module declares, so an ignored file nobody declares stands out", () => {
    expect(fileReferences("a/src/lib.rs", "#[cfg(test)]\nmod x_tests;")).toEqual([
      { candidates: ["a/src/x_tests.rs", "a/src/x_tests/mod.rs"], test: true },
    ]);
  });

  it("matches the pattern forms the config uses", () => {
    expect(patternRegExp("**/tests/**").test("src-tauri/tests/common/mod.rs")).toBe(true);
    expect(patternRegExp("**/tests/**").test("src-tauri/src/contests/mod.rs")).toBe(false);
    expect(patternRegExp("**/*_tests.rs").test("a/b/x_tests.rs")).toBe(true);
    expect(patternRegExp("**/tests.rs").test("a/my_tests.rs")).toBe(false);
  });
});
