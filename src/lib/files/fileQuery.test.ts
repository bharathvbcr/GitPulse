// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  classifyExplorerPathInput,
  filterPathsByFileQuery,
  globToRegExp,
  matchesFileQuery,
  normalizeFilterRelativePath,
  parseFileQuery,
} from "./fileQuery";
import { wallClockBudget } from "../testing/wallClock";

const paths = ["src/lib/main.ts", "src/App.svelte", "README.md", "docs/guide.md"];

/** Nested-quantifier `/body/` strings, kept out of this file so CodeQL does not treat them as a regex. */
function nestedQuantifierFileQueries(): string[] {
  return readFileSync(
    join(dirname(fileURLToPath(import.meta.url)), "../text/testdata/nested-quantifier-file-query.txt"),
    "utf8",
  )
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.startsWith("#"));
}

describe("parseFileQuery", () => {
  it("treats empty and whitespace as match-all", () => {
    expect(parseFileQuery("").kind).toBe("all");
    expect(parseFileQuery("   ").kind).toBe("all");
  });

  it("parses substring, glob, regex, and fuzzy forms", () => {
    expect(parseFileQuery("Main").kind).toBe("substring");
    expect(parseFileQuery("Main").needle).toBe("main");
    expect(parseFileQuery("*.ts").kind).toBe("glob");
    expect(parseFileQuery("src/**/*.md").kind).toBe("glob");
    expect(parseFileQuery("/App\\./").kind).toBe("regex");
    expect(parseFileQuery("~sml").kind).toBe("fuzzy");
  });

  it("strips is: and ext: tokens from the path pattern", () => {
    const query = parseFileQuery("is:staged ext:ts src/**");
    expect(query.status).toBe("staged");
    expect(query.ext).toBe(".ts");
    expect(query.kind).toBe("glob");
    expect(query.needle).toBe("src/**");
  });

  it("fails closed on invalid or oversized regex", () => {
    expect(parseFileQuery("/(unclosed/").error).toBe("Invalid regular expression");
    const huge = `/${"a".repeat(250)}/`;
    expect(parseFileQuery(huge).error).toMatch(/longer than/);
    expect(filterPathsByFileQuery(paths, parseFileQuery("/(unclosed/")).paths).toEqual([]);
  });

  /**
   * A quantified group wrapping an unbounded quantifier backtracks
   * exponentially, and a JavaScript regex is not interruptible: once `test`
   * has started, no timeout or worker cancellation can shorten it. The only
   * thing that keeps the window responsive is refusing to compile it — the
   * same call `lineSearch` already makes for the diff and file-viewer search
   * boxes. Measured before this guard existed: ONE 45-character path took
   * 1.4 s for `(a+)+$` and 2.7 s for `(\w+)+$`, against a module whose own
   * contract is 100,000 paths.
   */
  it("refuses catastrophically backtracking patterns instead of hanging", () => {
    const patterns = nestedQuantifierFileQueries();
    expect(patterns.length).toBeGreaterThan(0);
    for (const pattern of patterns) {
      const query = parseFileQuery(pattern);
      expect(query.error ?? "<compiled, not refused>").toMatch(/backtrack/i);
      expect(query.regex, `${pattern} must not compile`).toBeNull();
    }
  });

  it("refuses them fast enough that the explorer never blocks", () => {
    // The shape that hangs: a long run the pattern can consume many ways,
    // ending in something it cannot match, so the engine explores every split.
    const hostile = Array.from(
      { length: 50 },
      (_, i) => `src/lib/components/${"a".repeat(24)}${i}.ts`,
    );
    const query = parseFileQuery(nestedQuantifierFileQueries()[0]);
    const started = performance.now();
    expect(filterPathsByFileQuery(hostile, query).paths).toEqual([]);
    // Generous by three orders of magnitude against the measured 70 s, so it
    // stays honest under machine load rather than flapping on a busy box.
    expect(performance.now() - started).toBeLessThan(wallClockBudget(1_000));
  });

  /**
   * The budget is the backstop behind the static refusal, because that
   * refusal cannot be complete — it is an approximation measured on V8 while
   * the app ships on JavaScriptCore. These pin that the backstop exists, is
   * honest about having fired, and does not fire on ordinary work.
   */
  it("stops a long scan at its budget and reports the result as partial", () => {
    const many = Array.from({ length: 200_000 }, (_, i) => `src/lib/file${i}.ts`);
    const started = Date.now();
    const result = filterPathsByFileQuery(many, parseFileQuery("~fl"), { maxMillis: 5 });
    expect(Date.now() - started).toBeLessThan(wallClockBudget(3_000));
    expect(result.truncated).toBe(true);
    expect(result.paths.length).toBeLessThan(many.length);
  });

  it("does not report truncation when the whole list was scanned", () => {
    const result = filterPathsByFileQuery(paths, parseFileQuery("~ts"));
    expect(result.truncated).toBe(false);
  });

  it("keeps match-all cheap: no budget scan when nothing narrows", () => {
    const many = Array.from({ length: 100_000 }, (_, i) => `f${i}.ts`);
    const result = filterPathsByFileQuery(many, parseFileQuery(""), { maxMillis: 1 });
    expect(result.truncated).toBe(false);
    expect(result.paths).toHaveLength(many.length);
  });

  it("still compiles ordinary regexes, including safe nesting", () => {
    expect(parseFileQuery("/App\\./").error).toBeNull();
    expect(parseFileQuery("/(foo|bar)+/").error).toBeNull();
    expect(parseFileQuery("/(\\d+)/").error).toBeNull();
    const query = parseFileQuery("/main\\.ts$/");
    expect(filterPathsByFileQuery(paths, query).paths).toEqual(["src/lib/main.ts"]);
  });
});

describe("matchesFileQuery", () => {
  it("matches substring on basename or full path", () => {
    const query = parseFileQuery("MAIN");
    expect(paths.filter((p) => matchesFileQuery(p, query))).toEqual(["src/lib/main.ts"]);
  });

  it("matches globs against path and basename", () => {
    const ts = parseFileQuery("*.ts");
    expect(paths.filter((p) => matchesFileQuery(p, ts))).toEqual(["src/lib/main.ts"]);
    const nested = parseFileQuery("src/**/*.svelte");
    expect(paths.filter((p) => matchesFileQuery(p, nested))).toEqual(["src/App.svelte"]);
  });

  it("applies ext: even when the path pattern is empty", () => {
    const query = parseFileQuery("ext:md");
    expect(filterPathsByFileQuery(paths, query).paths).toEqual(["README.md", "docs/guide.md"]);
  });

  it("fuzzy-matches subsequence queries", () => {
    const query = parseFileQuery("~sma");
    expect(matchesFileQuery("src/lib/main.ts", query)).toBe(true);
    expect(matchesFileQuery("README.md", query)).toBe(false);
  });
});

describe("globToRegExp", () => {
  it("treats character classes as literals", () => {
    const { regex } = globToRegExp("[ab].ts");
    expect(regex?.test("[ab].ts")).toBe(true);
    expect(regex?.test("a.ts")).toBe(false);
  });

  it("does not let a single star cross directories", () => {
    const { regex } = globToRegExp("src/*.ts");
    expect(regex?.test("src/main.ts")).toBe(true);
    expect(regex?.test("src/lib/main.ts")).toBe(false);
  });

  it("matches exactly one non-separator character for ?", () => {
    const { regex } = globToRegExp("src/?.ts");
    expect(regex?.test("src/a.ts")).toBe(true);
    expect(regex?.test("src/ab.ts")).toBe(false);
    expect(regex?.test("src/.ts")).toBe(false);
    // `?` must not swallow a separator, for the same reason a single `*` does not.
    expect(globToRegExp("src?lib")?.regex?.test("src/lib")).toBe(false);
  });

  it("refuses a glob longer than the pattern cap instead of compiling it", () => {
    const { regex, error } = globToRegExp(`${"*".repeat(201)}.ts`);
    expect(regex).toBeNull();
    expect(error).toBe("Invalid glob");
  });

  /**
   * Globs are built by escaping every metacharacter, so a hostile glob cannot
   * become a hostile regex. This pins that property rather than trusting the
   * comment that claims it.
   */
  it("cannot be talked into emitting an unbounded nested quantifier", () => {
    for (const glob of ["(a+)+", "[a-z]*", "**/(x+)+*", "(a|a)*"]) {
      const { regex } = globToRegExp(glob);
      if (!regex) continue;
      const started = performance.now();
      regex.test("a".repeat(40) + "!");
      expect(performance.now() - started, glob).toBeLessThan(wallClockBudget(100));
    }
  });
});

describe("normalizeFilterRelativePath", () => {
  it("normalizes slashes, leading ./, quotes, duplicate separators, and :line:col", () => {
    expect(normalizeFilterRelativePath("./src/lib/files/fileQuery.ts")).toBe(
      "src/lib/files/fileQuery.ts",
    );
    expect(normalizeFilterRelativePath(".\\src\\lib\\files\\fileQuery.ts")).toBe(
      "src/lib/files/fileQuery.ts",
    );
    expect(normalizeFilterRelativePath("src\\lib//./main.ts:42:10")).toBe("src/lib/main.ts");
    expect(normalizeFilterRelativePath('"./src/lib/main.ts"')).toBe("src/lib/main.ts");
    expect(normalizeFilterRelativePath("'src/lib/main.ts':9")).toBe("src/lib/main.ts");
    expect(normalizeFilterRelativePath("./")).toBe("");
  });
});

describe("classifyExplorerPathInput & path vs regex/fuzzy disambiguation", () => {
  const ROOT = "/Users/someone/Code/devtools/GitPulse";

  it("keeps single-segment /body/flags as regex and ~query as fuzzy", () => {
    for (const regexInput of ["/test/i", "/^src\\/lib\\/.+\\.ts$/i", "/foo/ms", "/[a/b]/i"]) {
      expect(classifyExplorerPathInput(regexInput, ROOT), regexInput).toBeNull();
      const parsed = parseFileQuery(regexInput, ROOT);
      expect(parsed.kind, regexInput).toBe("regex");
      expect(parsed.error, regexInput).toBeNull();
    }

    for (const fuzzyInput of ["~", "~sml", "~query", "~main"]) {
      expect(classifyExplorerPathInput(fuzzyInput, ROOT), fuzzyInput).toBeNull();
      expect(parseFileQuery(fuzzyInput, ROOT).kind, fuzzyInput).toBe("fuzzy");
    }

    expect(classifyExplorerPathInput("*.ts", ROOT)).toBeNull();
    expect(classifyExplorerPathInput("src/**/*.md", ROOT)).toBeNull();
    expect(classifyExplorerPathInput("is:staged ext:ts main", ROOT)).toBeNull();
    expect(classifyExplorerPathInput("main", ROOT)).toBeNull();
    expect(classifyExplorerPathInput("/App", ROOT)).toBeNull();
  });

  it("classifies external POSIX paths (including /etc/hosts and /tmp/notes.md) as filesystem paths, not regex", () => {
    const shorts = "/Users/someone/Code/content/shorts/111-how-i-build/SHORTS.md";
    expect(classifyExplorerPathInput(shorts, ROOT)).toEqual({
      kind: "external",
      rawPath: shorts,
      relativePath: null,
      displayFolder: "/Users/someone/Code/content/shorts/111-how-i-build",
      displayName: "SHORTS.md",
      line: null,
      column: null,
    });
    const parsedShorts = parseFileQuery(shorts, ROOT);
    expect(parsedShorts.kind).toBe("substring");
    expect(parsedShorts.error).toBeNull();

    expect(classifyExplorerPathInput("/Users/someone/Code/", ROOT)).toEqual({
      kind: "external",
      rawPath: "/Users/someone/Code",
      relativePath: null,
      displayFolder: "/Users/someone",
      displayName: "Code",
      line: null,
      column: null,
    });

    expect(classifyExplorerPathInput("/etc/hosts", ROOT)).toEqual({
      kind: "external",
      rawPath: "/etc/hosts",
      relativePath: null,
      displayFolder: "/etc",
      displayName: "hosts",
      line: null,
      column: null,
    });
    expect(parseFileQuery("/etc/hosts", ROOT).kind).toBe("substring");

    expect(classifyExplorerPathInput("/tmp/notes.md:12:4", ROOT)).toEqual({
      kind: "external",
      rawPath: "/tmp/notes.md",
      relativePath: null,
      displayFolder: "/tmp",
      displayName: "notes.md",
      line: 12,
      column: 4,
    });
  });

  it("classifies home paths (~/ and ~\\) as external paths rather than fuzzy queries", () => {
    expect(classifyExplorerPathInput("~/Code/content/shorts/SHORTS.md", ROOT)).toEqual({
      kind: "external",
      rawPath: "~/Code/content/shorts/SHORTS.md",
      relativePath: null,
      displayFolder: "~/Code/content/shorts",
      displayName: "SHORTS.md",
      line: null,
      column: null,
    });
    expect(parseFileQuery("~/Code/content/shorts/SHORTS.md", ROOT).kind).toBe("substring");

    expect(classifyExplorerPathInput("~\\Code\\notes.md", ROOT)?.rawPath).toBe("~/Code/notes.md");
    expect(classifyExplorerPathInput("~/", ROOT)).toEqual({
      kind: "external",
      rawPath: "~",
      relativePath: null,
      displayFolder: "~",
      displayName: "~",
      line: null,
      column: null,
    });
    expect(classifyExplorerPathInput("~\\", ROOT)?.rawPath).toBe("~");
  });

  it("handles outer quotes, spaces in paths, file:// URIs, Windows drives, and UNC paths", () => {
    expect(
      classifyExplorerPathInput('"/Users/someone/Code/My Shorts/SHORTS.md":42:8', ROOT),
    ).toEqual({
      kind: "external",
      rawPath: "/Users/someone/Code/My Shorts/SHORTS.md",
      relativePath: null,
      displayFolder: "/Users/someone/Code/My Shorts",
      displayName: "SHORTS.md",
      line: 42,
      column: 8,
    });

    expect(
      classifyExplorerPathInput(
        "file:///Users/someone/Code/My%20Shorts/SHORTS.md:15",
        ROOT,
      ),
    ).toEqual({
      kind: "external",
      rawPath: "/Users/someone/Code/My Shorts/SHORTS.md",
      relativePath: null,
      displayFolder: "/Users/someone/Code/My Shorts",
      displayName: "SHORTS.md",
      line: 15,
      column: null,
    });

    expect(classifyExplorerPathInput("file:///C:/Users/me/doc.md", ROOT)).toEqual({
      kind: "external",
      rawPath: "C:/Users/me/doc.md",
      relativePath: null,
      displayFolder: "C:/Users/me",
      displayName: "doc.md",
      line: null,
      column: null,
    });

    expect(classifyExplorerPathInput("C:\\Users\\me\\doc.md:7", ROOT)).toEqual({
      kind: "external",
      rawPath: "C:/Users/me/doc.md",
      relativePath: null,
      displayFolder: "C:/Users/me",
      displayName: "doc.md",
      line: 7,
      column: null,
    });

    expect(classifyExplorerPathInput("\\\\server\\share\\dir\\file.ts", ROOT)).toEqual({
      kind: "external",
      rawPath: "//server/share/dir/file.ts",
      relativePath: null,
      displayFolder: "//server/share/dir",
      displayName: "file.ts",
      line: null,
      column: null,
    });
  });

  it("detects in-root absolute and relative paths without prefix-collision bugs", () => {
    const absInRepo = `${ROOT}/src/lib/main.ts:24:3`;
    expect(classifyExplorerPathInput(absInRepo, `${ROOT}/`)).toEqual({
      kind: "in-root",
      rawPath: `${ROOT}/src/lib/main.ts`,
      relativePath: "src/lib/main.ts",
      displayFolder: "src/lib",
      displayName: "main.ts",
      line: 24,
      column: 3,
    });

    const filtered = filterPathsByFileQuery(paths, parseFileQuery(absInRepo, ROOT));
    expect(filtered.paths).toEqual(["src/lib/main.ts"]);

    // Exact current root matches all files.
    expect(classifyExplorerPathInput(ROOT, ROOT)?.relativePath).toBe("");
    expect(parseFileQuery(ROOT, ROOT).kind).toBe("all");

    // Sibling prefix must NOT be mistaken for in-root.
    expect(classifyExplorerPathInput(`${ROOT}-extra/src/lib/main.ts`, ROOT)?.kind).toBe("external");

    // `..` escape must resolve externally via backend.
    expect(classifyExplorerPathInput(`${ROOT}/../other/README.md`, ROOT)?.kind).toBe("external");
    expect(classifyExplorerPathInput("../other/README.md", ROOT)?.kind).toBe("external");

    // Relative `./` and Windows `\` paths filter cleanly inside the repo.
    expect(filterPathsByFileQuery(paths, parseFileQuery("./src/lib/main.ts", ROOT)).paths).toEqual([
      "src/lib/main.ts",
    ]);
    expect(
      filterPathsByFileQuery(paths, parseFileQuery(".\\src\\lib\\main.ts", ROOT)).paths,
    ).toEqual(["src/lib/main.ts"]);
    expect(filterPathsByFileQuery(paths, parseFileQuery("is:staged ./src/lib/main.ts", ROOT)).paths).toEqual([
      "src/lib/main.ts",
    ]);

    // Windows root prefix matches case-insensitively on drive letter.
    expect(classifyExplorerPathInput("c:\\work\\repo\\src\\a.ts", "C:\\work\\repo")).toMatchObject({
      kind: "in-root",
      relativePath: "src/a.ts",
    });
  });

  it("allows long filesystem paths (>200 chars) and regex metacharacters in paths without erroring", () => {
    const deepExternal = `/Users/someone/${"nested-directory-segment/".repeat(12)}Meeting (1)/[draft] SHORTS.md`;
    expect(deepExternal.length).toBeGreaterThan(200);
    expect(classifyExplorerPathInput(deepExternal, ROOT)?.kind).toBe("external");
    const parsed = parseFileQuery(deepExternal, ROOT);
    expect(parsed.error).toBeNull();
    expect(parsed.kind).toBe("substring");

    const deepInRoot = `${ROOT}/${"deep/".repeat(50)}file.ts`;
    expect(deepInRoot.length).toBeGreaterThan(200);
    const inRootParsed = parseFileQuery(deepInRoot, ROOT);
    expect(inRootParsed.error).toBeNull();
    expect(inRootParsed.needle).toBe(`${"deep/".repeat(50)}file.ts`);

    const absurd = `/Users/someone/${"a/".repeat(2100)}file.ts`;
    expect(classifyExplorerPathInput(absurd, ROOT)).toBeNull();
    expect(parseFileQuery(absurd, ROOT).error).toMatch(/longer than 4096/);
  });
});
