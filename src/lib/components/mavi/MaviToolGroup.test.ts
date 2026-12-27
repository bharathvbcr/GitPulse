// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { describe, expect, it, vi } from "vitest";
import { applyLine, emptyThread } from "../../mavi/reduce";
import MaviTimeline from "./MaviTimeline.svelte";

const source = readFileSync(new URL("./MaviToolGroup.svelte", import.meta.url), "utf8");

describe("MaviToolGroup", () => {
  it("says on a Task's line how many calls its subagent made", () => {
    const thread = emptyThread();
    const call = (id: string, name: string, input: object, parent?: string) =>
      applyLine(thread, JSON.stringify({ type: "assistant", parent_tool_use_id: parent, message: { id: `m${id}`, content: [{ type: "tool_use", id, name, input }] } }));
    call("task", "Task", { description: "Check the tests" });
    call("a", "Bash", { command: "npm test" }, "task");
    call("b", "Read", { file_path: "/repo/a.ts" }, "task");
    const { body } = render(MaviTimeline, {
      props: { thread, root: "/repo", working: false, expandTools: true, onAnswer: vi.fn(), onShowTurn: vi.fn(), onOpenFile: vi.fn() },
    });
    expect(body).toContain("Check the tests");
    expect(body).toMatch(/title="Calls its subagent made"[^>]*>\s*2 calls/);
    // The calls themselves wait for the Task's line to be opened.
    expect(body).not.toContain("npm test");
  });

  it("opens a call onto its input, its output and its subagent's calls together", () => {
    expect(source).toContain('{@render section(`${tool.id}:input`, "Input", inputText)}');
    expect(source).toContain('{@render section(`${tool.id}:output`, "Output", tool.result)}');
    expect(source).toContain("{@render callList(children, true)}");
    // One open call must not close the Task it sits under.
    expect(source).toContain("openCalls[tool.id] = !open");
  });
});
