// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

/**
 * Text an agent reads must name a tool as `tools/list` names it.
 *
 * `gitpulse_<tool>` still dispatches as an alias of `waylode_<tool>`, but it is
 * listed only under `WAYLODE_MCP_EXPOSE_LEGACY`, and a client that calls
 * nothing outside the advertised list cannot follow advice that names it.
 * Comments and tests may use the old name; code may not.
 */
const root = path.resolve(__dirname, "..");
const read = (relative: string) => readFileSync(path.join(root, relative), "utf8");

/** Tool names, without their prefix, as the MCP server spells them. */
const tools = [
  ...new Set(
    [...read("src-tauri/src/mcp/mod.rs").matchAll(/"waylode_([a-z][a-z_]*[a-z])"/g)].map(
      ([, name]) => name,
    ),
  ),
];
const alias = new RegExp(`\\bgitpulse_(?:${tools.join("|")})\\b`);

/** An inline `#[cfg(test)] mod x { ... }`, which closes at column zero. */
const TEST_MODULE =
  /^#\[cfg\((?:test|all\(test\b.*)\)\]\n(?:#\[.*\]\n)*(?:pub(?:\(.*\))? )?mod \w+ \{\n[\s\S]*?^\}/gm;

/** Lines of code (no comments, no test modules) that name a tool by its alias. */
function aliasesIn(source: string): string[] {
  return source
    .replace(TEST_MODULE, "")
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => !/^(?:\/\/|\/\*|\*|<!--|-- )/.test(line))
    .map((line) => line.replace(/\s\/\/ .*$/, ""))
    .filter((line) => alias.test(line));
}

const sources = execFileSync("git", ["ls-files", "src-tauri/src", "src"], {
  cwd: root,
  encoding: "utf8",
  maxBuffer: 16 * 1024 * 1024,
})
  .split("\n")
  .filter((file) => /\.(?:rs|ts|svelte)$/.test(file))
  .filter((file) => !/(?:\.test\.ts|_tests?\.rs|\/tests\.rs|\/tests\/.*|\/test_support\/.*)$/.test(file));

describe("agent-facing text names the tools tools/list shows", () => {
  it("reads the tool names and the sources", () => {
    expect(tools).toEqual(expect.arrayContaining(["get_task", "add_task", "collision_risk"]));
    expect(tools.length).toBeGreaterThan(50);
    expect(sources).toEqual(
      expect.arrayContaining([
        "src-tauri/src/workbench/intake.rs",
        "src/lib/workbench/taskCompose.ts",
      ]),
    );
  });

  it("sees an alias in a message, and not one in a comment or a test module", () => {
    expect(aliasesIn('format!("Re-read it with gitpulse_get_task."),')).toHaveLength(1);
    expect(aliasesIn("     gitpulse_worktree_release, or the person removes it")).toHaveLength(1);
    expect(aliasesIn("/// What `gitpulse_get_task` returns.\n-- `gitpulse_get_task`")).toEqual([]);
    expect(
      aliasesIn('#[cfg(test)]\nmod tests {\n    call("gitpulse_get_task");\n}\nlet a = 1;'),
    ).toEqual([]);
    expect(
      aliasesIn('#[cfg(test)]\nmod tests {\n    x();\n}\nlet a = "gitpulse_get_task";'),
    ).toHaveLength(1);
  });

  it("no live source names a tool by its hidden alias", () => {
    const found = sources.flatMap((file) => aliasesIn(read(file)).map((line) => `${file}: ${line}`));
    expect(found, "write waylode_<tool>: tools/list does not show gitpulse_<tool>").toEqual([]);
  });
});
