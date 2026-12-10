import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "svelte/compiler";
import { describe, expect, it } from "vitest";
import {
  buildReplaceTargets,
  DEFAULT_MAX_MATCHES,
  MAX_MATCHES_CEILING,
  matchSelectionKey,
  parseGlobList,
} from "../search/contentSearch";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "ContentSearch.svelte"), "utf8");

describe("ContentSearch helpers", () => {
  it("parses comma- and newline-delimited glob lists cleanly", () => {
    expect(parseGlobList("src/**, **/*.ts\n  packages/** , ")).toEqual([
      "src/**",
      "**/*.ts",
      "packages/**",
    ]);
    expect(parseGlobList("   ")).toEqual([]);
  });

  it("builds staged replace targets omitting unchecked per-match lines", () => {
    const matches = [
      { path: "src/a.ts", line: 1, column: 1, text: "foo", text_clipped: false },
      { path: "src/a.ts", line: 5, column: 3, text: "foo", text_clipped: false },
      { path: "src/b.ts", line: 2, column: 1, text: "foo", text_clipped: false },
    ];
    const excluded = new Set([matchSelectionKey("src/a.ts", 5)]);
    expect(buildReplaceTargets(matches, excluded)).toEqual([
      { path: "src/a.ts", lines: [1] },
      { path: "src/b.ts", lines: [2] },
    ]);
  });
});

describe("ContentSearch.svelte", () => {
  it("compiles with zero accessibility warnings", () => {
    const compiled = compile(source, { generate: "client" });
    const a11yWarnings = compiled.warnings.filter((w) => w.code.startsWith("a11y_"));
    expect(a11yWarnings).toEqual([]);
  });

  it("exposes whole-word toggle, collapsible include/exclude globs, and Load more up to 5000", () => {
    expect(DEFAULT_MAX_MATCHES).toBe(500);
    expect(MAX_MATCHES_CEILING).toBe(5_000);
    expect(source).toContain('ariaLabel="Whole word"');
    expect(source).toContain("word_regexp: submittedWordRegexp");
    expect(source).toContain("include_globs: parsedInclude");
    expect(source).toContain("exclude_globs: parsedExclude");
    expect(source).toContain("data-search-filters-toggle");
    expect(source).toContain("data-search-include-globs");
    expect(source).toContain("data-search-exclude-globs");
    expect(source).toContain("data-search-load-more");
    expect(source).toContain("await run(MAX_MATCHES_CEILING)");
  });

  it("supports staged repository-wide replace via cmd_replace_content and disables it on revisions", () => {
    expect(source).toContain('"cmd_replace_content"');
    expect(source).toContain("dry_run: true");
    expect(source).toContain("dry_run: false");
    expect(source).toContain("data-search-replace-toggle");
    expect(source).toContain("disabled={revisionActive}");
    expect(source).toContain("data-search-replace-preview");
    expect(source).toContain("data-search-replace-apply");
    expect(source).toContain("toggleGroupSelection");
    expect(source).toContain("toggleMatchSelection");
  });
});
