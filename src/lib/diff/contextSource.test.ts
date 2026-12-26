// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { PopoutDiffSelection } from "../windowing/popoutSelection";
import { contextLines, contextSourceFor } from "./contextSource";
import { parseUnifiedDiff } from "./wordDiff";

const pick = (over: Partial<PopoutDiffSelection>): PopoutDiffSelection => ({
  kind: "file",
  filePath: "src/a.ts",
  commitId: null,
  parentIndex: null,
  compareBase: null,
  staged: false,
  ...over,
});

describe("contextSourceFor", () => {
  it("reads a staged file from the index and an unstaged one from disk", () => {
    expect(contextSourceFor(pick({ staged: true }))).toEqual({ commitId: null, fromIndex: true });
    expect(contextSourceFor(pick({}))).toEqual({ commitId: null, fromIndex: false });
  });

  it("reads a branch range at its target, not from the working tree", () => {
    expect(contextSourceFor(pick({ kind: "range", compareBase: "main", commitId: "feature/x" }))).toEqual({
      commitId: "feature/x",
      fromIndex: false,
    });
    expect(contextSourceFor(pick({ kind: "range", compareBase: "main" }))).toBeNull();
    expect(contextSourceFor(pick({ kind: "stash", commitId: "abc" }))).toEqual({ commitId: "abc", fromIndex: false });
  });

  it("reads a commit and a comparison at the commit on screen", () => {
    expect(contextSourceFor(pick({ kind: "commit", commitId: "abc" }))?.commitId).toBe("abc");
    expect(contextSourceFor(pick({ kind: "compare", commitId: "def", compareBase: "abc" }))?.commitId).toBe("def");
    expect(contextSourceFor(null)).toBeNull();
  });

  it("is what the diff viewer asks for, staged files included", () => {
    const viewer = readFileSync(new URL("../components/DiffViewer.svelte", import.meta.url), "utf8");
    const expand = viewer.slice(viewer.indexOf("async function expandHunkContext"));
    expect(expand).toContain("contextSourceFor(shownDiff())");
    expect(expand).toContain("fromIndex: source.fromIndex");
    expect(expand).toContain("contextLines(raw, source, diffAtRequest)");
    expect(viewer).not.toContain("!(isWorkingTreeFile && isStaged)");
  });
});

describe("contextLines", () => {
  const disk = { commitId: null, fromIndex: false };
  const crlfRows = parseUnifiedDiff("@@ -2 +2 @@\n-old\r\n+new\r\n");
  // What git prints for a CRLF file on disk under core.autocrlf.
  const lfRows = parseUnifiedDiff("@@ -2 +2 @@\n-old\n+new\n");

  it("keeps a CRLF ending the diff's rows have", () => {
    expect(contextLines("one\r\nnew\r\n", disk, crlfRows)).toEqual(["one\r", "new\r"]);
  });

  it("drops the CRLF of a checked-out file whose diff has none, so the hunk still applies", () => {
    expect(contextLines("one\r\nnew\r\n", disk, lfRows)).toEqual(["one", "new"]);
    // Only the side on disk says so: here the CRLF is what was removed.
    const removed = parseUnifiedDiff("@@ -2 +2 @@\n-old\r\n+new\n");
    expect(contextLines("one\r\nnew\r\n", disk, removed)).toEqual(["one", "new"]);
  });

  it("leaves text Git stores as it is", () => {
    expect(contextLines("one\r\ntwo\n", { commitId: null, fromIndex: true }, lfRows)).toEqual(["one\r", "two"]);
    expect(contextLines("one\r\n\n", { commitId: "abc", fromIndex: false }, lfRows)).toEqual(["one\r", ""]);
    expect(contextLines("", disk, lfRows)).toEqual([]);
  });
});
