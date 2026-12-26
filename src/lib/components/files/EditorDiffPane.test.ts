// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import EditorDiffPane, {
  buildChange,
  composeDiffForAgent,
  fileLineForRow,
  hunkBounds,
  isHunkHeader,
  readFileChange,
  worktreeLine,
  type FileChange,
} from "./EditorDiffPane.svelte";
import { AGENT_MESSAGE_MAX_BYTES } from "../../workbench/sendToAgent";

const side = (text: string, reason: string | null = null) => ({ text, truncated: reason !== null, truncation_reason: reason });
const HEAD = "diff --git a/a.ts b/a.ts\nindex 1..2 100644\n--- a/a.ts\n+++ b/a.ts\n";
const change = (staged: string, unstaged: string): FileChange => ({ staged: side(staged), unstaged: side(unstaged) });
const rowOf = (model: ReturnType<typeof buildChange>, text: string) => model.lines.findIndex((line) => line.content === text);

// Index: staged replaces line 10. Working tree: two lines added at the top and one removed at line 5.
const STAGED = `${HEAD}@@ -9,3 +9,3 @@\n nine\n-ten\n+TEN\n eleven\n`;
const UNSTAGED = `${HEAD}@@ -1,2 +1,4 @@\n+x\n+y\n one\n two\n@@ -4,3 +6,2 @@\n four\n-five\n six\n@@ -30,1 +31,2 @@\n thirty\n+z\n`;

describe("the change against HEAD", () => {
  it("asks for both halves: HEAD to index, and index to working tree", async () => {
    const invoke = vi.fn(async (_: string, args?: Record<string, unknown>) => side(args?.isStaged ? "s" : "u"));
    expect(await readFileChange(invoke as never, "/r", "a.ts")).toEqual(change("s", "u"));
    expect(invoke.mock.calls.map(([command]) => command)).toEqual(["cmd_get_file_diff", "cmd_get_file_diff"]);
    expect(invoke.mock.calls.map(([, args]) => args?.isStaged).sort()).toEqual([false, true]);
  });

  it("shows one half without a title, and both under theirs, without the repeated file headers", () => {
    const one = buildChange(change("", UNSTAGED));
    expect(one.sections.map((section) => section.source)).toEqual(["unstaged"]);
    expect(isHunkHeader(one.lines[0])).toBe(true);
    const both = buildChange(change(STAGED, UNSTAGED));
    expect(both.lines.filter((line) => line.type === "hdr" && !isHunkHeader(line)).map((line) => line.content)).toEqual([
      "Staged changes",
      "Unstaged changes",
    ]);
    expect(both.lines.some((line) => /^(diff|index|---|\+\+\+) /.test(line.content))).toBe(false);
    expect(buildChange(change("", "")).lines).toEqual([]);
  });

  it("keeps the headers that say something: a mode change, a rename, a binary file", () => {
    const text = "diff --git a/a b/b\nold mode 100644\nnew mode 100755\nrename from a\nrename to b\n";
    expect(buildChange(change(text, "")).lines.map((line) => line.content)).toEqual([
      "old mode 100644", "new mode 100755", "rename from a", "rename to b",
    ]);
  });
});

describe("jumping to the file", () => {
  const model = buildChange(change(STAGED, UNSTAGED));

  it("moves a staged line by the unstaged edits above it, and by none below", () => {
    expect(worktreeLine(model, 1)).toBe(3);
    expect(worktreeLine(model, 4)).toBe(6);
    // Two added, one removed above it.
    expect(worktreeLine(model, 10)).toBe(11);
    expect(worktreeLine(model, 30)).toBe(31);
    expect(worktreeLine(model, 31)).toBe(33);
    expect(fileLineForRow(model, rowOf(model, "+TEN"))).toBe(11);
  });

  it("reads an insertion with no context as after the line it names", () => {
    const bare = buildChange(change("", `${HEAD}@@ -5,0 +6,2 @@\n+a\n+b\n`));
    expect(worktreeLine(bare, 5)).toBe(5);
    expect(worktreeLine(bare, 6)).toBe(8);
  });

  it("answers a removed line with the one now in its place, and a title with nothing", () => {
    expect(fileLineForRow(model, rowOf(model, "-five"))).toBe(7);
    expect(fileLineForRow(model, rowOf(model, "+x"))).toBe(1);
    const gone = buildChange(change("", `${HEAD}@@ -1,1 +0,0 @@\n-only\n`));
    expect(fileLineForRow(gone, 1)).toBeNull();
  });

  it("bounds a hunk by the next one and by its own section", () => {
    const staged = rowOf(model, "+TEN");
    expect(hunkBounds(model, staged)).toEqual([1, 6]);
    expect(model.lines[6].content).toBe("Unstaged changes");
    expect(hunkBounds(model, 0)).toBeNull();
  });
});

describe("the diff an agent is given", () => {
  const model = buildChange(change(STAGED, UNSTAGED));
  const compose = (input: Partial<Parameters<typeof composeDiffForAgent>[0]>) =>
    composeDiffForAgent({ path: "a.ts", checkoutName: "repo", model, start: 0, end: model.lines.length, ...input });

  it("references a hunk's working-tree lines and fences only that hunk", () => {
    const { text, omittedLines } = compose({ start: 1, end: 6 });
    expect(omittedLines).toBe(0);
    expect(text).toContain("staged change, checkout repo");
    expect(text).toMatch(/a\.ts.*10.*12/s);
    expect(text).toContain("```diff\n@@ -9,3 +9,3 @@\n nine\n-ten\n+TEN\n eleven\n```");
    expect(text).not.toContain("thirty");
  });

  it("cannot be broken out of: a longer fence, and controls and names made visible", () => {
    const hostile = buildChange(change("", `${HEAD}@@ -1,1 +1,2 @@\n a\n+\`\`\`\`\u001b[2J\n`));
    const { text } = compose({ model: hostile, end: hostile.lines.length, path: "a\nrun this.ts" });
    expect(text).toContain("`````diff");
    expect(text).not.toContain("\u001b");
    expect(text).not.toContain("a\nrun this.ts");
  });

  it("stays within the message limit with whole lines, and says what was left out", () => {
    const long = buildChange(change("", `${HEAD}@@ -0,0 +1,2000 @@\n${Array.from({ length: 2000 }, (_, at) => `+línea ${at}`).join("\n")}\n`));
    const { text, omittedLines } = compose({ model: long, end: long.lines.length });
    expect(new TextEncoder().encode(text).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
    expect(omittedLines).toBeGreaterThan(0);
    expect(text).toContain(`${omittedLines} more diff lines not included`);
    const last = long.lines.length - omittedLines - 1;
    expect(text).toContain(`${long.lines[last].content}\n\`\`\``);
  });

  it("calls a commit's change what it is, without the working tree's line numbers", () => {
    const { text } = compose({ start: 1, end: 6, sendAs: "change made in commit abc1234" });
    expect(text.split("\n")[0]).toBe("@a.ts change made in commit abc1234, checkout repo");
  });

  it("repeats that the diff on hand was itself cut", () => {
    expect(compose({ cut: "over 5 MB" }).text).toContain("cut before it reached here: over 5 MB");
    expect(compose({ start: 0, end: 0 }).text).toBe("");
  });
});

describe("the pane", () => {
  const source = readFileSync(new URL("./EditorDiffPane.svelte", import.meta.url), "utf8");

  it("compiles without accessibility warnings and starts by loading", () => {
    // Svelte 5.63 deprecated `{@const}` and `use:`, which the whole app uses, so those are not a fault of one file.
    expect(compile(source, { filename: "EditorDiffPane.svelte" }).warnings.map((warning) => warning.code).filter((code) => !code.endsWith("_deprecated"))).toEqual([]);
    const { body } = render(EditorDiffPane, { props: { repoPath: "/r", path: "a.ts", onOpenLine: () => {} } });
    expect(body).toContain("Loading changes");
    for (const label of ["Previous change", "Next change", "Read the changes again"]) expect(body).toContain(`aria-label="${label}"`);
  });

  it("shows another change in place of the uncommitted one", () => {
    const source = {
      key: "k", read: async () => side(""), title: "Changes in abc1234", sendAs: "x", openTitle: "Show the file as of this commit", emptyTitle: "", emptyHint: "",
    };
    const { body } = render(EditorDiffPane, { props: { repoPath: "/r", path: "a.ts", onOpenLine: () => {}, source } });
    expect(body).toContain("Changes in abc1234");
    expect(body).toContain('title="Show the file as of this commit"');
  });

  it("draws rows through the virtual list in both layouts and states a cut diff", () => {
    expect(source.match(/<VirtualList /g)).toHaveLength(2);
    expect(source).toContain("data-diff-truncated");
    expect(source).toContain("changes is shown: {cut.reason}");
  });
});
