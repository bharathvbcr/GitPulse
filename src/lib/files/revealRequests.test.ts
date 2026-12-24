// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import {
  clearReveal,
  consumeReveal,
  goToLineTarget,
  parseColonLineJump,
  parseGoToLineInput,
  requestReveal,
  revealIsFor,
  revealRequest,
  MAX_REVEAL_LINE,
  MAX_REVEAL_PATH,
  REVEAL_TTL_MS,
  clearTreeReveal,
  requestTreeReveal,
  treeRevealRequest,
} from "./revealRequests";

describe("tree reveal requests", () => {
  beforeEach(() => clearTreeReveal());

  it("carries the path with a sequence number, and a repeat of the same path is a new request", () => {
    expect(requestTreeReveal("src/a.ts", 1_000)).toBe(true);
    const first = get(treeRevealRequest);
    expect(first).toMatchObject({ path: "src/a.ts", at: 1_000 });
    requestTreeReveal("src/a.ts", 2_000);
    expect(get(treeRevealRequest)!.nonce).toBeGreaterThan(first!.nonce);
  });

  it("refuses an empty or oversized path and leaves the pending request alone", () => {
    requestTreeReveal("src/a.ts");
    const before = get(treeRevealRequest);
    expect(requestTreeReveal("")).toBe(false);
    expect(requestTreeReveal("x".repeat(MAX_REVEAL_PATH + 1))).toBe(false);
    expect(get(treeRevealRequest)).toBe(before);
  });

  it("does not disturb a pending line request", () => {
    clearReveal();
    requestReveal("src/a.ts", 4, null, 1_000);
    requestTreeReveal("src/a.ts");
    expect(consumeReveal("src/a.ts", 1_000)).toMatchObject({ line: 4 });
  });
});

describe("reveal requests", () => {
  beforeEach(() => clearReveal());

  /**
   * A request was matched by path alone, so a jump to README.md on the Code
   * page also moved a terminal pane showing a README.md (of any checkout),
   * and whichever viewer ran first took the line from the other.
   */
  it("is for the viewer it names: the Code page by default, a pane when the pane asked", () => {
    requestReveal("README.md", 7, null, 1_000);
    expect(revealIsFor(get(revealRequest), "README.md")).toBe(true);
    expect(revealIsFor(get(revealRequest), "README.md", "terminal-file:1")).toBe(false);
    expect(consumeReveal("README.md", 1_100, "terminal-file:1")).toBeNull();
    expect(consumeReveal("README.md", 1_100)).toMatchObject({ line: 7, scope: null });

    requestReveal("README.md", 9, null, 2_000, "terminal-file:1");
    expect(revealIsFor(get(revealRequest), "README.md")).toBe(false);
    expect(consumeReveal("README.md", 2_100)).toBeNull();
    expect(consumeReveal("README.md", 2_100, "terminal-file:2")).toBeNull();
    expect(consumeReveal("README.md", 2_100, "terminal-file:1")).toMatchObject({ line: 9 });
    expect(revealIsFor(null, "README.md")).toBe(false);
  });

  it("expires for every viewer, whoever it was for", () => {
    requestReveal("README.md", 7, null, 1_000, "terminal-file:1");
    expect(consumeReveal("other.md", 1_000 + REVEAL_TTL_MS + 1)).toBeNull();
    expect(get(revealRequest)).toBeNull();
  });

  it("hands the request to the file that asked for it", () => {
    expect(requestReveal("src/a.ts", 12, 5, 1_000)).toBe(true);
    expect(consumeReveal("src/a.ts", 1_100)).toMatchObject({ path: "src/a.ts", line: 12, column: 5 });
  });

  it("is collected exactly once", () => {
    requestReveal("src/a.ts", 3, null, 1_000);
    expect(consumeReveal("src/a.ts", 1_000)).not.toBeNull();
    expect(consumeReveal("src/a.ts", 1_000)).toBeNull();
  });

  it("will not let a different file swallow it", () => {
    requestReveal("src/a.ts", 3, null, 1_000);
    expect(consumeReveal("src/b.ts", 1_000)).toBeNull();
    // Still waiting for the file it named.
    expect(consumeReveal("src/a.ts", 1_000)).toMatchObject({ line: 3 });
  });

  it("keeps only the newest request", () => {
    requestReveal("src/a.ts", 3, null, 1_000);
    requestReveal("src/b.ts", 9, null, 1_010);
    expect(consumeReveal("src/a.ts", 1_020)).toBeNull();
    expect(consumeReveal("src/b.ts", 1_020)).toMatchObject({ line: 9 });
  });

  it("expires rather than firing later on an unrelated open", () => {
    requestReveal("src/a.ts", 3, null, 1_000);
    expect(consumeReveal("src/a.ts", 1_000 + REVEAL_TTL_MS + 1)).toBeNull();
    // And the expired request is gone, not merely skipped this once.
    expect(get(revealRequest)).toBeNull();
  });

  it("still collects at the edge of the window", () => {
    requestReveal("src/a.ts", 3, null, 1_000);
    expect(consumeReveal("src/a.ts", 1_000 + REVEAL_TTL_MS)).not.toBeNull();
  });

  it("refuses a request it cannot act on, without throwing", () => {
    expect(requestReveal("src/a.ts", null)).toBe(false);
    expect(requestReveal("", 3)).toBe(false);
    expect(requestReveal("a".repeat(MAX_REVEAL_PATH + 1), 3)).toBe(false);
    expect(requestReveal("src/a.ts", 0)).toBe(false);
    expect(requestReveal("src/a.ts", -1)).toBe(false);
    expect(requestReveal("src/a.ts", 1.5)).toBe(false);
    expect(requestReveal("src/a.ts", Number.NaN)).toBe(false);
    expect(requestReveal("src/a.ts", Number.POSITIVE_INFINITY)).toBe(false);
    expect(requestReveal("src/a.ts", MAX_REVEAL_LINE + 1)).toBe(false);
    // A refusal leaves nothing behind for a later file to pick up.
    expect(get(revealRequest)).toBeNull();
  });

  it("drops an unusable column but keeps the line", () => {
    requestReveal("src/a.ts", 4, 0, 1_000);
    expect(consumeReveal("src/a.ts", 1_000)).toMatchObject({ line: 4, column: null });
    requestReveal("src/a.ts", 4, 2.5, 1_000);
    expect(consumeReveal("src/a.ts", 1_000)).toMatchObject({ line: 4, column: null });
  });

  it("clears on demand", () => {
    requestReveal("src/a.ts", 3, null, 1_000);
    clearReveal();
    expect(consumeReveal("src/a.ts", 1_000)).toBeNull();
  });
});

describe("go-to-line target", () => {
  it("takes the number a number input binds", () => {
    // `<input type="number" bind:value>` hands over a number, not text: the
    // old handler called `.trim()` on it and threw on every Go.
    expect(goToLineTarget(42, 100)).toBe(42);
  });

  it("takes typed text, trimmed", () => {
    expect(goToLineTarget(" 7 ", 100)).toBe(7);
  });

  it("treats a cleared field as nothing to go to", () => {
    // A number input that is emptied binds null, not "".
    expect(goToLineTarget(null, 100)).toBeNull();
    expect(goToLineTarget(undefined, 100)).toBeNull();
    expect(goToLineTarget("", 100)).toBeNull();
    expect(goToLineTarget("   ", 100)).toBeNull();
  });

  it("refuses what is not a whole line number", () => {
    expect(goToLineTarget(0, 100)).toBeNull();
    expect(goToLineTarget(-3, 100)).toBeNull();
    expect(goToLineTarget(2.5, 100)).toBeNull();
    expect(goToLineTarget(Number.NaN, 100)).toBeNull();
    expect(goToLineTarget("12abc", 100)).toBeNull();
    expect(goToLineTarget("1e3", 100)).toBeNull();
  });

  it("clamps a line past the end to the last line, as a reveal does", () => {
    expect(goToLineTarget(500, 100)).toBe(100);
    expect(goToLineTarget(Number.POSITIVE_INFINITY, 100)).toBeNull();
  });

  it("has nowhere to go in an empty file", () => {
    expect(goToLineTarget(1, 0)).toBeNull();
  });
});

describe("parseGoToLineInput", () => {
  it("treats null, undefined, blank strings, and a lone colon as empty", () => {
    expect(parseGoToLineInput(null, 100)).toEqual({ target: null, column: null, empty: true, invalid: false });
    expect(parseGoToLineInput(undefined, 100)).toEqual({ target: null, column: null, empty: true, invalid: false });
    expect(parseGoToLineInput("", 100)).toEqual({ target: null, column: null, empty: true, invalid: false });
    expect(parseGoToLineInput("   ", 100)).toEqual({ target: null, column: null, empty: true, invalid: false });
    expect(parseGoToLineInput(" : ", 100)).toEqual({ target: null, column: null, empty: true, invalid: false });
  });

  it("parses numeric values and rejects non-positive or fractional numbers", () => {
    expect(parseGoToLineInput(42, 100)).toEqual({ target: 42, column: null, empty: false, invalid: false });
    expect(parseGoToLineInput(250, 100)).toEqual({ target: 100, column: null, empty: false, invalid: false });
    expect(parseGoToLineInput(0, 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput(-5, 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput(2.5, 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
  });

  it("accepts plain, :line, and :line:col notation and rejects invalid forms", () => {
    expect(parseGoToLineInput(" 15 ", 100)).toEqual({ target: 15, column: null, empty: false, invalid: false });
    expect(parseGoToLineInput(":42", 100)).toEqual({ target: 42, column: null, empty: false, invalid: false });
    expect(parseGoToLineInput(":42:10", 100)).toEqual({ target: 42, column: 10, empty: false, invalid: false });
    expect(parseGoToLineInput("500:2", 100)).toEqual({ target: 100, column: 2, empty: false, invalid: false });

    expect(parseGoToLineInput("abc", 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput(":abc", 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput(":0", 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput(":42:0", 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput(":42:", 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput({} as unknown, 100)).toEqual({ target: null, column: null, empty: false, invalid: true });
    expect(parseGoToLineInput("1", 0)).toEqual({ target: null, column: null, empty: false, invalid: true });
  });
});

describe("parseColonLineJump", () => {
  it("recognizes :line and :line:col queries and clamps to file length", () => {
    expect(parseColonLineJump(":42", 100)).toEqual({ line: 42, column: null });
    expect(parseColonLineJump("  :42:10  ", 100)).toEqual({ line: 42, column: 10 });
    expect(parseColonLineJump(":500", 100)).toEqual({ line: 100, column: null });
    expect(parseColonLineJump(":42:0", 100)).toBeNull();
  });

  it("ignores non-colon queries, invalid lines, regex mode, and queries with text matches", () => {
    expect(parseColonLineJump("42", 100)).toBeNull();
    expect(parseColonLineJump(":", 100)).toBeNull();
    expect(parseColonLineJump(":0", 100)).toBeNull();
    expect(parseColonLineJump(":abc", 100)).toBeNull();
    expect(parseColonLineJump(":42", 0)).toBeNull();
    expect(parseColonLineJump(":42", 100, { regex: true })).toBeNull();
    expect(parseColonLineJump(":42", 100, { hasMatches: true })).toBeNull();
  });
});
