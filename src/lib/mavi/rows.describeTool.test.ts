// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { describeTool } from "./rows";

const tool = (name: string, input: Record<string, unknown>) => ({ name, input }) as never;

describe("describeTool", () => {
  it.each([
    ["Bash", { command: "ls -a" }, "ls -a"],
    ["Bash", {}, "Command"],
    ["Grep", { pattern: "TODO", path: "/repo/src" }, "TODO in src"],
    ["Glob", { pattern: "**/*.ts" }, "**/*.ts"],
    ["WebFetch", { url: "https://example.test/x" }, "https://example.test/x"],
    ["WebSearch", {}, "Search"],
    ["Agent", { description: "review" }, "review"],
    ["Task", {}, "Subagent"],
  ])("describes a %s call", (name, input, line) => {
    expect(describeTool(tool(name, input), "/repo")).toBe(line);
  });
});
