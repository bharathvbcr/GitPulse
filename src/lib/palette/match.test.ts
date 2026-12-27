// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { wallClockBudget } from "../testing/wallClock";
import { fold, LABEL_EXACT, LABEL_PREFIX, markedChunks, matchPositions, scatteredMatch, scoreWord } from "./match";

const score = (word: string, label: string, detail = "") => scoreWord(word, label, fold(label), fold(detail));
const picked = (text: string, query: string) => matchPositions(text, query).map((at) => text[at]).join("");

describe("palette label matching", () => {
  it("orders the ways a word can match", () => {
    const ladder = [
      score("fetch", "Fetch"),
      score("fetch", "Fetch all remotes"),
      score("remotes", "Fetch all remotes"),
      score("etch", "Fetch all remotes"),
      score("network", "Fetch all remotes", "Network"),
      score("fa", "Fix Alpha"),
    ];
    expect(ladder[0]).toBe(LABEL_EXACT);
    expect(ladder[1]).toBe(LABEL_PREFIX);
    expect(ladder.every((value) => value !== null)).toBe(true);
    expect([...ladder].sort((a, b) => b! - a!)).toEqual(ladder);
  });

  it("takes letters from word starts, and refuses a coincidence", () => {
    expect(picked("Quick commit…", "qckcmt")).toBe("Qckcmt");
    expect(score("qckcmt", "Quick commit…")).not.toBeNull();
    expect(score("setings", "abuse/retain/aging/logs")).toBeNull();
    expect(scatteredMatch("abc", "acb", "acb")).toBeNull();
    expect(scatteredMatch("", "abc", "abc")).toBeNull();
  });

  it("marks every word of a query, preferring the start of a word", () => {
    expect(matchPositions("Recreate branch: create", "create")).toEqual([17, 18, 19, 20, 21, 22]);
    expect(picked("Create branch…", "branch crea")).toBe("Creabranch");
    expect(matchPositions("Create", "zzz")).toEqual([]);
  });

  it("folds without moving an offset", () => {
    for (const text of ["İstanbul", "ẞ", "ÉCOLE", "😀Ü"]) expect(fold(text)).toHaveLength(text.length);
  });

  it("splits text into runs and gives back the same text", () => {
    expect(markedChunks("abcd", [1, 2])).toEqual([{ text: "a", matched: false }, { text: "bc", matched: true }, { text: "d", matched: false }]);
    expect(markedChunks("", [])).toEqual([{ text: "", matched: false }]);
    for (const marks of [[], [0], [3], [0, 1, 2, 3], [1, 3], [9], [2, 3, 4, 5]]) {
      expect(markedChunks("abcd", marks).map((chunk) => chunk.text).join("")).toBe("abcd");
    }
  });

  it("stays quick on hostile text", () => {
    const started = performance.now();
    for (let i = 0; i < 200; i++) score("abababababababababababababababab", "ab-".repeat(2000), "a".repeat(5000));
    expect(performance.now() - started).toBeLessThan(wallClockBudget(2_000));
  });
});
