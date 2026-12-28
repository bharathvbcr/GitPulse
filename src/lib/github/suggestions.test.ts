// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  applySuggestionToBuffer,
  applySuggestionToLocalFile,
  buildSuggestionDiffLines,
  extractOriginalLinesFromHunk,
  linesAboveInHunk,
  parseSuggestionBlocks,
} from "./suggestions";

const invokeMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock("../stores/harnessStore", () => ({
  harnessStore: {
    recordVerdict: vi.fn(),
  },
}));

describe("parseSuggestionBlocks", () => {
  it("parses fenced suggestion blocks while leaving regular code blocks as markdown", () => {
    const body = [
      "Please clamp the index:",
      "",
      "```suggestion",
      "const safe = Math.max(0, idx);",
      "return items[safe];",
      "```",
      "",
      "For reference:",
      "```ts",
      "const example = 1;",
      "```",
    ].join("\n");

    const segments = parseSuggestionBlocks(body);
    expect(segments).toEqual([
      { kind: "markdown", text: "Please clamp the index:\n" },
      {
        kind: "suggestion",
        lines: ["const safe = Math.max(0, idx);", "return items[safe];"],
        code: "const safe = Math.max(0, idx);\nreturn items[safe];",
        index: 0,
      },
      {
        kind: "markdown",
        text: "\nFor reference:\n```ts\nconst example = 1;\n```",
      },
    ]);
  });

  it("supports empty suggestion blocks (line deletions) and tilde fences", () => {
    const body = ["Remove dead line:", "~~~suggestion", "~~~"].join("\n");
    expect(parseSuggestionBlocks(body)).toEqual([
      { kind: "markdown", text: "Remove dead line:" },
      { kind: "suggestion", lines: [], code: "", index: 0 },
    ]);
  });
});

describe("extractOriginalLinesFromHunk & buildSuggestionDiffLines", () => {
  const hunk = [
    "@@ -10,3 +10,4 @@ export function check() {",
    "   const ok = true;",
    "-  return false;",
    "+  if (!ok) throw new Error('bad');",
    "+  return ok;",
    " }",
  ].join("\n");

  it("extracts single-line and multi-line original lines from a unified hunk", () => {
    expect(extractOriginalLinesFromHunk(hunk, null, 11, "RIGHT")).toEqual([
      "  if (!ok) throw new Error('bad');",
    ]);
    expect(extractOriginalLinesFromHunk(hunk, 11, 12, "RIGHT")).toEqual([
      "  if (!ok) throw new Error('bad');",
      "  return ok;",
    ]);
    expect(extractOriginalLinesFromHunk(hunk, null, 11, "LEFT")).toEqual(["  return false;"]);
  });

  it("builds removed and added diff preview lines", () => {
    const original = extractOriginalLinesFromHunk(hunk, null, 11, "RIGHT");
    expect(
      buildSuggestionDiffLines(original, ["  if (!ok) throw new DomainError('bad');"]),
    ).toEqual([
      { kind: "del", text: "  if (!ok) throw new Error('bad');" },
      { kind: "add", text: "  if (!ok) throw new DomainError('bad');" },
    ]);
  });
});

describe("applySuggestionToBuffer", () => {
  const localFile = [
    "export function check() {",
    "  const ok = true;",
    "  if (!ok) throw new Error('bad');",
    "  return ok;",
    "}",
    "",
  ].join("\n");

  it("applies a suggestion when local lines match and preserves trailing newline", () => {
    const res = applySuggestionToBuffer(localFile, {
      startLine: 3,
      endLine: 3,
      expectedOriginalLines: ["  if (!ok) throw new Error('bad');"],
      replacementLines: ["  if (!ok) throw new DomainError('bad');"],
    });
    expect(res).toEqual({
      ok: true,
      content: [
        "export function check() {",
        "  const ok = true;",
        "  if (!ok) throw new DomainError('bad');",
        "  return ok;",
        "}",
        "",
      ].join("\n"),
    });
  });

  it("preserves CRLF line endings when applying a multi-line suggestion", () => {
    const crlf = "line1\r\nline2\r\nline3\r\n";
    const res = applySuggestionToBuffer(crlf, {
      startLine: 2,
      endLine: 3,
      expectedOriginalLines: ["line2", "line3"],
      replacementLines: ["updated2"],
    });
    expect(res).toEqual({
      ok: true,
      content: "line1\r\nupdated2\r\n",
    });
  });

  it("fails safely when local lines have diverged from expected diff context", () => {
    const diverged = localFile.replace("Error('bad')", "Error('different')");
    const res = applySuggestionToBuffer(diverged, {
      startLine: 3,
      endLine: 3,
      expectedOriginalLines: ["  if (!ok) throw new Error('bad');"],
      replacementLines: ["  if (!ok) throw new DomainError('bad');"],
    });
    expect(res.ok).toBe(false);
    if (!res.ok) {
      expect(res.reason).toBe("diverged");
      expect(res.message).toContain("line 3");
    }
  });

  it("refuses to write when expected diff context is missing or out of range", () => {
    const noCtx = applySuggestionToBuffer(localFile, {
      startLine: 3,
      endLine: 3,
      expectedOriginalLines: null,
      replacementLines: ["x"],
    });
    expect(noCtx.ok).toBe(false);
    if (!noCtx.ok) expect(noCtx.reason).toBe("no_context");

    const oob = applySuggestionToBuffer(localFile, {
      startLine: 99,
      endLine: 99,
      expectedOriginalLines: ["missing"],
      replacementLines: ["x"],
    });
    expect(oob.ok).toBe(false);
    if (!oob.ok) expect(oob.reason).toBe("out_of_range");
  });
});

describe("the lines above a suggestion", () => {
  const hunk = "@@ -10,4 +10,5 @@ fn a\n const one = 1;\n-const old = 2;\n+const two = 2;\n+const three = 3;\n }";

  it("come from the hunk, nearest last, and are fewer where it starts sooner", () => {
    expect(linesAboveInHunk(hunk, 13, "RIGHT")).toEqual(["const one = 1;", "const two = 2;", "const three = 3;"]);
    expect(linesAboveInHunk(hunk, 11, "RIGHT")).toEqual(["const one = 1;"]);
    expect(linesAboveInHunk(hunk, 10, "RIGHT")).toEqual([]);
  });

  it("keep a common line from matching somewhere else in the file", () => {
    const target = { startLine: 2, endLine: 2, expectedOriginalLines: ["}"], replacementLines: ["};"], expectedLinesAbove: ["const three = 3;"] };
    expect(applySuggestionToBuffer("const three = 3;\n}\n", target)).toEqual({ ok: true, content: "const three = 3;\n};\n" });
    expect(applySuggestionToBuffer("return other;\n}\n", target)).toMatchObject({ ok: false, reason: "diverged" });
  });
});

describe("applySuggestionToLocalFile", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("writes nothing when a suggested line holds a character nobody can see", async () => {
    const apply = (line: string) => {
      invokeMock.mockReset();
      invokeMock.mockResolvedValueOnce({ is_binary: false, text: "old\n", invalid_utf8_bytes: 0, disk_base: "sha256:abc" });
      invokeMock.mockResolvedValueOnce({ output: { disk_base: "sha256:def" }, policy: null });
      return applySuggestionToLocalFile("/repo", {
        filePath: "a.ts",
        startLine: 1,
        endLine: 1,
        expectedOriginalLines: ["old"],
        replacementLines: ["fine", line],
      });
    };
    for (const line of ["a\u202Eb", "a\u200Db", "a\rb", "\u0007"]) {
      const outcome = await apply(line);
      expect(outcome.ok, JSON.stringify(line)).toBe(false);
      expect(outcome.message).toContain("characters that can't be seen");
      expect(invokeMock.mock.calls.map(([command]) => command)).not.toContain("cmd_write_file_content");
    }
    for (const line of ["\tindented", "ends\r", "\u{1F469}\u200D\u{1F467}"]) {
      expect((await apply(line)).ok, JSON.stringify(line)).toBe(true);
    }
  });

  it("reads local file, verifies lines, and writes through cmd_write_file_content with expectedBase", async () => {
    invokeMock
      .mockResolvedValueOnce({
        path: "src/auth.ts",
        is_binary: false,
        is_image: false,
        mime: "text/typescript",
        text: "const a = 1;\nconst b = 2;\n",
        invalid_utf8_bytes: 0,
        disk_base: "sha256:abc",
      })
      .mockResolvedValueOnce({
        output: { disk_base: "sha256:def" },
        policy: null,
      });

    const outcome = await applySuggestionToLocalFile("/repo", {
      filePath: "src/auth.ts",
      startLine: 2,
      endLine: 2,
      expectedOriginalLines: ["const b = 2;"],
      replacementLines: ["const b = 3;"],
    });

    expect(outcome.ok).toBe(true);
    expect(invokeMock).toHaveBeenNthCalledWith(1, "cmd_get_file_blob", {
      repoPath: "/repo",
      filePath: "src/auth.ts",
      commitId: null,
      withDigest: true,
    });
    expect(invokeMock).toHaveBeenNthCalledWith(2, "cmd_write_file_content", {
      repoPath: "/repo",
      filePath: "src/auth.ts",
      content: "const a = 1;\nconst b = 3;\n",
      expectedBase: "sha256:abc",
      outsideText: true,
    });
  });

  it("refuses path traversal and diverged local files without calling cmd_write_file_content", async () => {
    const traversal = await applySuggestionToLocalFile("/repo", {
      filePath: "../outside.ts",
      startLine: 1,
      endLine: 1,
      expectedOriginalLines: ["x"],
      replacementLines: ["y"],
    });
    expect(traversal.ok).toBe(false);
    expect(invokeMock).not.toHaveBeenCalled();

    invokeMock.mockResolvedValueOnce({
      path: "src/auth.ts",
      is_binary: false,
      is_image: false,
      mime: "text/typescript",
      text: "const a = 1;\nconst b = 999;\n",
      invalid_utf8_bytes: 0,
      disk_base: "sha256:abc",
    });

    const diverged = await applySuggestionToLocalFile("/repo", {
      filePath: "src/auth.ts",
      startLine: 2,
      endLine: 2,
      expectedOriginalLines: ["const b = 2;"],
      replacementLines: ["const b = 3;"],
    });
    expect(diverged.ok).toBe(false);
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });
});
