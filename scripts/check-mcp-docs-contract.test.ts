// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  DEFAULT_COUNT_TRACKED_FILES,
  checkRelativeLinksInFile,
  checkStaleResourceCounts,
  checkStaleToolCounts,
  checkToolCoverage,
  hasWholeToken,
  loadResourceCounts,
  runMcpDocsContract,
} from "./check-mcp-docs-contract.mjs";

const tempDirs: string[] = [];

function makeTempRepo(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-mcp-docs-contract-"));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("check-mcp-docs-contract", () => {
  it("passes on the live repository", () => {
    const result = runMcpDocsContract();
    expect(result.missingInDocs).toEqual([]);
    expect(result.missingInSkills).toEqual([]);
    expect(result.staleCounts).toEqual([]);
    expect(result.brokenLinks).toEqual([]);
    expect(result.ok).toBe(true);
    expect(result.staleResourceCounts).toEqual([]);
    expect(result.resources?.facets.length).toBeGreaterThan(0);
    expect(result.resources?.serverDocs).toEqual(["manifest", "health"]);
    expect(result.counts.total).toBeGreaterThan(0);
    expect(result.counts.waylodeCount + result.counts.devmapCount).toBe(result.counts.total);
  });

  it("enforces word-boundary tool matching and rejects false substring collisions", () => {
    const falseHit =
      "seed_devmap_clones_the_store_and_starts_the_worktrees_own_build";
    expect(hasWholeToken(falseHit, "devmap_clones")).toBe(false);
    expect(hasWholeToken("Call `devmap_clones` to find duplicates.", "devmap_clones")).toBe(
      true,
    );

    const missing = checkToolCoverage(
      ["devmap_clones", "waylode_pr_list"],
      [
        {
          absPath: "/tmp/doc.md",
          content: `${falseHit}\nUse waylode_pr_list for open PRs.`,
        },
      ],
    );
    expect(missing).toEqual(["devmap_clones"]);
  });

  it("detects missing tools in docs and skills in a synthetic fixture repo", () => {
    const root = makeTempRepo();
    mkdirSync(path.join(root, "src-tauri", "src", "mcp"), { recursive: true });
    mkdirSync(path.join(root, "docs"), { recursive: true });
    mkdirSync(path.join(root, "plugins", "waylode", "skills", "demo"), {
      recursive: true,
    });

    writeFileSync(
      path.join(root, "src-tauri", "src", "mcp", "tool_input_schemas.snapshot.json"),
      JSON.stringify({
        waylode_alpha: {},
        devmap_beta: {},
      }),
    );
    writeFileSync(
      path.join(root, "README.md"),
      "Waylode ships 2 MCP tools (1 `waylode_*` + 1 `devmap_*`).\nSee `waylode_alpha`.\n",
    );
    writeFileSync(
      path.join(root, "plugins", "waylode", "skills", "demo", "SKILL.md"),
      "Use `devmap_beta` here.\n",
    );

    const result = runMcpDocsContract({
      rootDir: root,
      countTrackedFiles: ["README.md"],
    });
    expect(result.ok).toBe(false);
    expect(result.missingInDocs).toEqual(["devmap_beta"]);
    expect(result.missingInSkills).toEqual(["waylode_alpha"]);
  });

  it("flags stale tool counts while preserving historical v0.2.0-beta.1 66-tool notes", () => {
    const root = makeTempRepo();
    writeFileSync(
      path.join(root, "README.md"),
      [
        "Waylode ships 86 MCP tools (77 `waylode_*` + 9 `devmap_*`).",
        "In v0.2.0-beta.1, the server shipped 66 `gitpulse_*` MCP tools.",
        "The beta.1 release had 66 MCP tools before the Waylode rename.",
      ].join("\n"),
    );

    const issues = checkStaleToolCounts({
      rootDir: root,
      trackedFiles: ["README.md"],
      total: 97,
      waylodeCount: 84,
      devmapCount: 13,
    });

    expect(issues.length).toBeGreaterThanOrEqual(3);
    expect(issues.every((item) => item.line === 1)).toBe(true);
  });

  // The shape of docs/WHY_WAYLODE.md: a colon instead of a bracket, on a line that also
  // speaks of beta.1, which used to exempt the whole line.
  it("flags a stale tool count in the colon form, on a line that mentions beta.1", () => {
    const root = makeTempRepo();
    const input = { rootDir: root, trackedFiles: ["README.md"], total: 112, waylodeCount: 99, devmapCount: 13 };
    const doc = path.join(root, "README.md");
    const colonForm = (tools: string) =>
      `over MCP (${tools}, or 99 with \`WAYLODE_MCP_NO_DEVMAP=1\`, plus 4 prompts; beta.1 ships 66 tools under \`gitpulse_*\` names).`;

    writeFileSync(doc, colonForm("110 tools: 97 `waylode_*` and 13 `devmap_*`"));
    expect(checkStaleToolCounts(input)).toEqual([
      expect.objectContaining({ line: 1, found: "110 tools", expected: "112 tools" }),
      expect.objectContaining({ line: 1, found: "97 `waylode_*", expected: "99 waylode_*" }),
    ]);
    // The total alone can be right while a part is not.
    writeFileSync(doc, colonForm("112 tools: 97 `waylode_*` and 13 `devmap_*`"));
    expect(checkStaleToolCounts(input)).toHaveLength(1);
    writeFileSync(doc, colonForm("112 tools: 99 `waylode_*` and 13 `devmap_*`"));
    expect(checkStaleToolCounts(input)).toEqual([]);
  });

  it("reports every count of the current server's tools in the tracked docs when it goes stale", () => {
    const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
    const { total, waylodeCount, devmapCount } = runMcpDocsContract().counts;
    const root = makeTempRepo();
    const tracked = path.join(root, "doc.md");
    // Any of the three counts with one of these nouns near it, whatever the punctuation between.
    // Wider than the checker's own patterns, so a new way to write a count fails here.
    const noun = /^[^\d\n;,]{0,30}?(?:\btools\b|waylode_\*|devmap_\*|WAYLODE_MCP_NO_DEVMAP|\(66 in beta\.1\))/;
    const missed: string[] = [];
    const perFile: Record<string, number> = {};
    for (const file of DEFAULT_COUNT_TRACKED_FILES) {
      const text = readFileSync(path.join(repo, file), "utf8");
      for (const m of text.matchAll(/(?<![\w.-])\d+(?![\w.-])/g)) {
        const end = m.index + m[0].length;
        if (![total, waylodeCount, devmapCount].includes(Number(m[0])) || !noun.test(text.slice(end))) continue;
        perFile[file] = (perFile[file] ?? 0) + 1;
        writeFileSync(tracked, `${text.slice(0, m.index)}4242${text.slice(end)}`);
        const line = text.slice(0, m.index).split("\n").length;
        const issues = checkStaleToolCounts({ rootDir: root, trackedFiles: ["doc.md"], total, waylodeCount, devmapCount });
        if (!issues.some((issue) => issue.line === line && issue.found.includes("4242"))) {
          missed.push(`${file}:${line} ${text.slice(m.index, end + 40)}`);
        }
      }
    }
    expect(missed).toEqual([]);
    // The pages that also speak of beta.1 are the ones a skipped line used to hide.
    for (const file of ["docs/FEATURES.md", "docs/WHY_WAYLODE.md", "docs/launch/MIGRATING_FROM_CONDUCTOR.md", "docs/launch/WHALE_FIELD_GUIDE.md", "wiki/MCP and Agents.md"]) {
      expect(perFile[file] ?? 0, file).toBeGreaterThanOrEqual(3);
    }
  });

  it("leaves beta.1's own counts and the do-not-say row alone", () => {
    const root = makeTempRepo();
    writeFileSync(
      path.join(root, "README.md"),
      [
        "| 77 or 87 MCP tools | 112 tools on `main` (99 `waylode_*` + 13 `devmap_*`); beta.1 ships 66 as `gitpulse_*` | Use 112 on `main` (66 in beta.1) |",
        "5 views on `main` (4 in beta.1); `gitpulse-mcp` in beta.1, 66 tools; protocol 6 on `main`, 4 in beta.1.",
      ].join("\n"),
    );
    expect(
      checkStaleToolCounts({ rootDir: root, trackedFiles: ["README.md"], total: 112, waylodeCount: 99, devmapCount: 13 }),
    ).toEqual([]);
  });

  it("flags stale resource and facet counts written with a colon", () => {
    const root = makeTempRepo();
    const check = (content: string) => {
      writeFileSync(path.join(root, "README.md"), content);
      return checkStaleResourceCounts({ rootDir: root, trackedFiles: ["README.md"], total: 17, facetCount: 15 });
    };
    expect(check("plus 4 prompts and 12 resources: 10 facets, a manifest")).toHaveLength(1);
    expect(check("plus 4 prompts and 17 resources: 10 facets, a manifest")).toHaveLength(1);
    expect(check("plus 4 prompts and 17 resources: 15 facets, a manifest")).toEqual([]);
  });

  it("counts facets and server documents from resources.rs, and refuses a source it cannot read", () => {
    const root = makeTempRepo();
    const file = path.join(root, "resources.rs");
    const facet = (name: string) => `    Facet {\n        name: "${name}",\n        title: "T",\n        description: "has a name: \\"decoy\\" in it",\n    },\n`;
    writeFileSync(
      file,
      `struct Facet { name: &'static str }\nconst FACETS: &[Facet] = &[\n${facet("status")}${facet("peers")}];\nconst SERVER_DOCS: &[Facet] = &[\n${facet("manifest")}];\nconst AFTER: &[Facet] = &[\n${facet("not-counted")}];\n`,
    );
    expect(loadResourceCounts(file)).toEqual({ facets: ["status", "peers"], serverDocs: ["manifest"], total: 3 });
    // A renamed table must fail the gate rather than count nothing.
    writeFileSync(file, "const OTHER: &[Facet] = &[];\n");
    expect(() => loadResourceCounts(file)).toThrow(/FACETS/);
  });

  it("flags a stale resource or facet count, across a wrapped line and in a do-not-say row", () => {
    const root = makeTempRepo();
    writeFileSync(
      path.join(root, "README.md"),
      [
        "4 prompts and 12 `waylode://`",
        "  resources (10 facets, a manifest and a health document).",
        "| 77 or 87 MCP tools | 4 prompts, 12 resources (10 facets, a manifest and a health document) |",
        "Now 17 resources (15 facets, a manifest and a health document).",
        "The insights snapshot reports 7 facets ok.",
        "4 prompts, and 12 `waylode://` resources. Now 17 `waylode://` resources.",
      ].join("\n"),
    );
    const issues = checkStaleResourceCounts({ rootDir: root, trackedFiles: ["README.md"], total: 17, facetCount: 15 });
    expect(issues.map((issue) => [issue.line, issue.expected])).toEqual([
      [1, "17 resources (15 facets"],
      [3, "17 resources (15 facets"],
      [6, "17 resources (15 facets"],
    ]);
  });

  it("reads the resource count of every document that states one", () => {
    expect(DEFAULT_COUNT_TRACKED_FILES).toEqual(expect.arrayContaining(["CONTRIBUTING.md", "docs/ARCHITECTURE.md"]));
  });

  it("checks relative links, skips fenced code blocks, and URL-decodes spaces", () => {
    const root = makeTempRepo();
    mkdirSync(path.join(root, "docs"), { recursive: true });
    mkdirSync(path.join(root, "wiki"), { recursive: true });
    writeFileSync(path.join(root, "wiki", "MCP and Agents.md"), "# MCP\n");
    writeFileSync(path.join(root, "docs", "PERFORMANCE.md"), "# Perf\n");

    const docPath = path.join(root, "docs", "FEATURES.md");
    const content = [
      "Valid space-encoded link: [MCP](../wiki/MCP%20and%20Agents.md#tools)",
      "Valid sibling link: [Perf](PERFORMANCE.md)",
      "External link: [GitHub](https://github.com/bharathvbcr/GitPulse)",
      "Inline code ignored: `[Not a link](docs/DOES_NOT_EXIST.md)`",
      "```markdown",
      "[Fenced example](docs/DOES_NOT_EXIST.md)",
      "```",
      "Broken link: [Old Perf](docs/PERFORMANCE.md)",
    ].join("\n");
    writeFileSync(docPath, content);

    const broken = checkRelativeLinksInFile({
      rootDir: root,
      absPath: docPath,
      content,
    });

    expect(broken).toHaveLength(1);
    expect(broken[0]).toMatchObject({
      file: path.join("docs", "FEATURES.md"),
      line: 8,
      target: "docs/PERFORMANCE.md",
    });
  });
});
