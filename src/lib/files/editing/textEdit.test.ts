// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  applyEdit,
  applyToTextarea,
  changeFromInput,
  composeChanges,
  lineOffsets,
  mapOffset,
  positionAt,
  selectedLines,
  selectionEdit,
  trimEdit,
  type EditTarget,
} from "./textEdit";

const state = (text: string, selectionStart: number, selectionEnd = selectionStart) => ({ text, selectionStart, selectionEnd });

describe("composeChanges", () => {
  it("folds separate changes into one span and carries the selection", () => {
    const s = state("aa\nbb\ncc", 1, 7);
    const edit = composeChanges(s, [
      { from: 0, to: 0, insert: "> " },
      { from: 3, to: 3, insert: "> " },
      { from: 6, to: 6, insert: "> " },
    ])!;
    const next = applyEdit(s, edit);
    expect(next.text).toBe("> aa\n> bb\n> cc");
    expect(next.text.slice(next.selectionStart, next.selectionEnd)).toBe("a\n> bb\n> c");
  });

  it("is null when nothing changes, so no empty undo step is made", () => {
    expect(composeChanges(state("a", 0), [])).toBeNull();
  });

  it("puts an offset inside a replaced span at the end of its replacement", () => {
    expect(mapOffset(3, [{ from: 1, to: 5, insert: "xy" }], "before")).toBe(3);
    expect(mapOffset(9, [{ from: 1, to: 5, insert: "xy" }], "before")).toBe(7);
  });
});

describe("selectedLines", () => {
  it("leaves out a last line the selection only touches", () => {
    expect(selectedLines(state("a\nb\nc", 0, 2))).toEqual({ from: 0, to: 1 });
    expect(selectedLines(state("a\nb\nc", 0, 3))).toEqual({ from: 0, to: 3 });
    expect(selectedLines(state("\nb", 0))).toEqual({ from: 0, to: 0 });
  });
});

describe("positionAt", () => {
  it("finds the line and column of any offset", () => {
    const text = "ab\n\ncde";
    const starts = lineOffsets(text.split("\n"));
    expect([0, 2, 3, 4, 7].map((o) => positionAt(starts, o))).toEqual([
      { line: 0, column: 0 },
      { line: 0, column: 2 },
      { line: 1, column: 0 },
      { line: 2, column: 0 },
      { line: 2, column: 3 },
    ]);
  });
});

describe("trimEdit", () => {
  it("keeps only what differs and never cuts a surrogate pair", () => {
    // U+1F600 and U+1F601 share their first half.
    const text = "x\u{1F600}y";
    const edit = trimEdit(text, { from: 0, to: text.length, insert: "x\u{1F601}y", selectionStart: 0, selectionEnd: 0 });
    expect(edit).toMatchObject({ from: 1, to: 3, insert: "\u{1F601}" });
  });

  it("trims to the same result for arbitrary edits", () => {
    const parts = ["a", "b", "\n", "\u{1F600}", "\u{1F601}", "\u{10600}"];
    let seed = 7;
    const pick = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
    const string = () => Array.from({ length: pick(7) }, () => parts[pick(parts.length)]).join("");
    for (let i = 0; i < 2_000; i += 1) {
      const head = string();
      const old = string();
      const tail = string();
      const text = head + old + tail;
      const edit = { from: head.length, to: head.length + old.length, insert: string(), selectionStart: 0, selectionEnd: 0 };
      const trimmed = trimEdit(text, edit);
      expect(applyEdit(state(text, 0), trimmed).text).toBe(applyEdit(state(text, 0), edit).text);
      expect(trimmed.insert.isWellFormed()).toBe(true);
    }
  });
});

describe("changeFromInput", () => {
  it("places a repeated character where the caret says it went", () => {
    expect(changeFromInput("aa", "aaa", 1)).toEqual({ from: 0, to: 0, insert: "a" });
    expect(changeFromInput("aa", "aaa", 3)).toEqual({ from: 2, to: 2, insert: "a" });
    expect(changeFromInput("abcd", "ad", 1)).toEqual({ from: 1, to: 3, insert: "" });
  });

  it("still describes a change the caret does not explain", () => {
    expect(changeFromInput("one two", "one 2", 0)).toEqual({ from: 4, to: 7, insert: "2" });
  });
});

/** A textarea stand-in; `mode` is how its `execCommand` behaves. */
function fakeArea(value: string, mode: "works" | "refuses" | "throws" | "alters") {
  const calls: string[] = [];
  const area = {
    value,
    selectionStart: 0,
    selectionEnd: 0,
    calls,
    focus: () => void calls.push("focus"),
    setSelectionRange(start: number, end: number) {
      area.selectionStart = start;
      area.selectionEnd = end;
    },
    setRangeText(text: string, start: number, end: number) {
      calls.push("setRangeText");
      area.value = area.value.slice(0, start) + text + area.value.slice(end);
    },
    dispatchEvent: (event: Event) => {
      calls.push(`event:${event.type}`);
      return true;
    },
    ownerDocument: {
      execCommand(command: string, _ui?: boolean, text = "") {
        calls.push(command);
        if (mode === "throws") throw new Error("no");
        if (mode === "refuses") return false;
        const typed = mode === "alters" ? text.toUpperCase() : text;
        area.value = area.value.slice(0, area.selectionStart) + typed + area.value.slice(area.selectionEnd);
        return true;
      },
    },
  };
  return area satisfies EditTarget & { calls: string[] };
}

describe("applyToTextarea", () => {
  const edit = { from: 1, to: 2, insert: "xy", selectionStart: 3, selectionEnd: 3 };

  it("types through the browser's own command, so its undo history holds the edit", () => {
    const area = fakeArea("abc", "works");
    expect(applyToTextarea(area, edit)).toBe("native");
    expect(area.value).toBe("axyc");
    expect(area.selectionStart).toBe(3);
    expect(area.calls).toEqual(["focus", "insertText"]);
  });

  it("deletes with the delete command: inserting nothing is refused by some engines", () => {
    const area = fakeArea("abc", "works");
    applyToTextarea(area, { from: 1, to: 2, insert: "", selectionStart: 1, selectionEnd: 1 });
    expect(area.calls).toEqual(["focus", "delete"]);
    expect(area.value).toBe("ac");
  });

  it.each(["refuses", "throws", "alters"] as const)("ends on the right text and says so when the command %s", (mode) => {
    const area = fakeArea("abc", mode);
    expect(applyToTextarea(area, edit)).toBe("scripted");
    expect(area.value).toBe("axyc");
    // The page must hear of it, or the draft keeps the old text.
    expect(area.calls).toContain("event:input");
  });

  /** A browser whose `insertHTML` behaves as measured: WebKit loses one final line break. */
  function htmlArea(value: string, html: "chromium" | "webkit" | "refuses") {
    const calls: string[] = [];
    const history: string[] = [];
    const area = {
      value,
      selectionStart: 0,
      selectionEnd: 0,
      focus: () => {},
      setSelectionRange(start: number, end: number) {
        area.selectionStart = start;
        area.selectionEnd = end;
      },
      setRangeText: (text: string, from: number, to: number) => {
        area.value = area.value.slice(0, from) + text + area.value.slice(to);
      },
      dispatchEvent: () => true,
      ownerDocument: {
        execCommand(command: string, _ui?: boolean, text = "") {
          calls.push(command);
          if (command === "undo") area.value = history.pop() ?? area.value;
          else {
            if (command === "insertHTML") {
              if (html === "refuses") return false;
              text = text.replace(/&lt;/g, "<").replace(/&amp;/g, "&");
              if (html === "webkit") text = text.replace(/\n$/, "");
            }
            history.push(area.value);
            area.setRangeText(text, area.selectionStart, area.selectionEnd);
          }
          return true;
        },
      },
    };
    return { area: area satisfies EditTarget, calls, history };
  }
  const long = (lines: number) => ({ from: 1, to: 2, insert: "x < y && z\n".repeat(lines), selectionStart: 1, selectionEnd: 1 });

  it("puts many lines in as one undo step without typing each line break", () => {
    for (const engine of ["chromium", "webkit"] as const) {
      const { area, calls, history } = htmlArea("abc", engine);
      expect(applyToTextarea(area, long(5000))).toBe("native");
      expect(area.value).toBe(`a${long(5000).insert}c`);
      expect(history).toEqual(["abc"]);
      expect(calls).not.toContain("insertText");
    }
  });

  it("types a middling edit where insertHTML is refused, and never one that would hang", () => {
    const small = htmlArea("abc", "refuses");
    expect(applyToTextarea(small.area, long(50))).toBe("native");
    expect(small.calls.at(-1)).toBe("insertText");
    const large = htmlArea("abc", "refuses");
    expect(applyToTextarea(large.area, long(5000))).toBe("scripted");
    expect(large.calls).not.toContain("insertText");
    expect(large.area.value).toBe(`a${long(5000).insert}c`);
  });

  it("moves the selection without an undo step when the text stays", () => {
    const area = fakeArea("abc", "works");
    expect(applyToTextarea(area, selectionEdit(0, 2))).toBe("unchanged");
    expect(area.calls).toEqual([]);
    expect([area.selectionStart, area.selectionEnd]).toEqual([0, 2]);
  });
});
