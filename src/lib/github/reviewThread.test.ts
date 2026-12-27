// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { associationLabel, hiddenLabel, hunkTail, threadPlace } from "./reviewThread";

describe("a review thread's place and code", () => {
  it("shows the end of the hunk, without its header", () => {
    const hunk = ["@@ -1,9 +1,9 @@ fn", ...Array.from({ length: 8 }, (_, i) => ` line ${i}`), "-old", "+new"].join("\n");
    expect(hunkTail(hunk, 3)).toEqual([
      { text: " line 7", kind: "context" },
      { text: "-old", kind: "del" },
      { text: "+new", kind: "add" },
    ]);
    expect(hunkTail("")).toEqual([]);
    expect(hunkTail("@@ -1 +1 @@\r\n+a\r\n")).toEqual([{ text: "+a", kind: "add" }]);
  });

  it("names the line, the range, the line it was written on, or the whole file", () => {
    expect(threadPlace({ line: 9, original_line: 4, start_line: null })).toBe("Line 9");
    expect(threadPlace({ line: 9, original_line: 4, start_line: 7 })).toBe("Lines 7–9");
    expect(threadPlace({ line: 9, original_line: 4, start_line: 9 })).toBe("Line 9");
    // Outdated: a start line says nothing about the diff it was written on.
    expect(threadPlace({ line: null, original_line: 4, start_line: 2 })).toBe("Line 4");
    expect(threadPlace({ line: null, original_line: null, start_line: null })).toBe("Whole file");
  });
});

describe("what is said about a comment", () => {
  it("words the author's relation and why a comment is hidden, and guesses neither", () => {
    expect(associationLabel("FIRST_TIME_CONTRIBUTOR")).toBe("First-time contributor");
    expect(associationLabel("NONE")).toBe("");
    expect(hiddenLabel("OFF_TOPIC")).toBe("Hidden on GitHub as off topic");
    expect(hiddenLabel("hidden")).toBe("Hidden on GitHub");
  });
});
