// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { alternatives, editsToPrefix, repairWords, vocabularyOf, withoutFiller } from "./wording";

const cases = JSON.parse(readFileSync(join(dirname(fileURLToPath(import.meta.url)), "../../../src-tauri/src/palette/spelling_cases.json"), "utf8")) as Array<[string, string, number | null]>;

describe("palette wording", () => {
  // The native file index has its own copy of this rule; one table holds both.
  it.each(cases)("counts the edits from %j to %j as the native index does", (typed, word, edits) => {
    expect(editsToPrefix(typed, word, 2)).toBe(edits);
  });

  it("knows other words and other forms of a word", () => {
    expect(alternatives("preferences")).toContain("settings");
    expect(alternatives("committing")).toContain("commit");
    expect(alternatives("rebasing")).toContain("rebase");
    expect(alternatives("branches")).toContain("branch");
    expect(alternatives("pushes")).toContain("push");
    expect(alternatives("syncing")).toContain("pull");
    for (const plain of ["commit", "status", "constructor", "__proto__", ""]) expect(alternatives(plain)).not.toContain(plain);
    expect(alternatives("constructor")).toEqual([]);
  });

  it("drops filler only when words are left", () => {
    expect(withoutFiller(["how", "do", "i", "undo", "a", "commit"])).toEqual(["undo", "commit"]);
    expect(withoutFiller(["undo", "commit"])).toBeNull();
    expect(withoutFiller(["how", "to"])).toBeNull();
  });

  it("repairs unknown words to the nearest known one, and leaves the rest", () => {
    const words = vocabularyOf(["Open Settings", "Create branch…", "Interactive rebase…", "Quick commit"]);
    expect(repairWords(["setitngs"], words)).toEqual(["settings"]);
    expect(repairWords(["craete", "brnach"], words)).toEqual(["create", "branch"]);
    expect(repairWords(["comit"], words)).toEqual(["commit"]);
    // Another word, not a slip: "pusher" must never become a push.
    for (const word of ["pusher", "pushd", "stager", "replay"]) expect(repairWords([word], vocabularyOf(["push pushes stage staged deploy"])), word).toBeNull();
    // Going past "check" is no reason to give up on "checkout".
    for (const slip of ["checkut", "checkotu", "checkoout", "checkoutt"]) expect(repairWords([slip], vocabularyOf(["check checkout"])), slip).toEqual(["checkout"]);
    // The word itself comes before a longer one that starts almost the same.
    for (const [slip, word] of [["puhs", "push"], ["cleann", "clean"], ["thme", "theme"]]) expect(repairWords([slip], vocabularyOf(["pulse pulse cleanup cleanup their their push clean theme"])), slip).toEqual([word]);
    for (const known of ["settings", "sett", "git", "kubernetes", "x".repeat(300), ""]) expect(repairWords([known], words)).toBeNull();
  });
});
