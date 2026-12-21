// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  checkRelativeLinksInFile,
  checkStaleToolCounts,
  checkToolCoverage,
  hasWholeToken,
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
