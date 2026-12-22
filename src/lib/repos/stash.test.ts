// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { IpcError } from "../ipc/invoke";
import {
  STASH_ACTIONS,
  parseStashList,
  stashEntryKey,
  isDestructiveStashAction,
  isStaleStackError,
  stashActionConsequence,
  stashActionLabel,
  stashClearConsequence,
  stashSubtitle,
  stashTitle,
  type StashEntry,
  type StashSaveOptions,
} from "./stash";

describe("stash listing contract", () => {
  it("preserves explicit truncation and duplicate objects at distinct positions", () => {
    const first = entry();
    const second = entry({ index: 1, selector: "stash@{1}" });
    expect(parseStashList({ entries: [first, second], truncated: true })).toEqual({ entries: [first, second], truncated: true });
    expect(stashEntryKey(first)).not.toBe(stashEntryKey(second));
  });
  it.each([null, [], {}, { entries: [], truncated: "false" }, { entries: Array(501).fill(entry()), truncated: false }])("rejects malformed or oversized listings (%j)", (value) => {
    expect(() => parseStashList(value)).toThrow("Invalid stash listing");
  });
  it.each([
    { index: -1 }, { index: 0.5 }, { selector: "stash@{9}" }, { oid: "--help" }, { timestamp: NaN }, { message: null },
  ])("refuses an invalid entry without fabricating defaults (%j)", (bad) => {
    expect(() => parseStashList({ entries: [{ ...entry(), ...bad }], truncated: false })).toThrow("Invalid stash entry");
  });
  it("rejects duplicate stack positions", () => {
    expect(() => parseStashList({ entries: [entry(), entry()], truncated: false })).toThrow("Invalid stash entry");
  });
});

function entry(extra: Partial<StashEntry> = {}): StashEntry {
  return {
    index: 0,
    selector: "stash@{0}",
    oid: "aabbccddeeff0011",
    subject: "On main: half-done parser",
    message: "half-done parser",
    branch: "main",
    timestamp: 1_700_000_000,
    ...extra,
  };
}

describe("labels", () => {
  it("covers every action with wording that stands alone", () => {
    for (const action of STASH_ACTIONS) {
      expect(stashActionLabel(action)).toBeTruthy();
      expect(stashActionConsequence(action)).toBeTruthy();
    }
  });

  it("does not use the word 'pop', which means nothing outside a terminal", () => {
    expect(stashActionLabel("pop")).toBe("Apply & remove");
    expect(stashActionLabel("apply")).toBe("Apply");
  });

  it("leads with whether the entry survives, the thing users get wrong", () => {
    expect(stashActionConsequence("apply")).toContain("keeps the stash entry");
    expect(stashActionConsequence("pop")).toContain("removes the stash entry");
    expect(stashActionConsequence("drop")).toContain("not recoverable");
  });
});

describe("destructiveness", () => {
  it("treats pop as destructive, not just drop", () => {
    // Pop removes the entry; if the restore then conflicts, the entry is gone
    // AND the changes are unresolved in the tree — the worst of both.
    expect(isDestructiveStashAction("pop")).toBe(true);
    expect(isDestructiveStashAction("drop")).toBe(true);
    expect(isDestructiveStashAction("apply")).toBe(false);
  });
});

describe("titles", () => {
  it("shows the user's message when there is one", () => {
    expect(stashTitle(entry())).toBe("half-done parser");
  });

  it("falls back through subject to selector rather than rendering blank", () => {
    expect(stashTitle(entry({ message: "  ", subject: "On main: something" }))).toBe(
      "On main: something",
    );
    expect(stashTitle(entry({ message: "", subject: "" }))).toBe("stash@{0}");
  });

  it("shows the branch and the short object id that actions are addressed by", () => {
    expect(stashSubtitle(entry())).toBe("on main · aabbccd");
  });

  it("omits the branch when git recorded none", () => {
    expect(stashSubtitle(entry({ branch: null }))).toBe("aabbccd");
  });
});

describe("isStaleStackError", () => {
  const stale = (message: string) => new IpcError("stale_stash", message);

  it("recognizes the backend's refusal by its kind so the UI can refresh instead of erroring", () => {
    expect(
      isStaleStackError(
        stale('Stash entry 2 changed since it was listed — it now holds "On main: other". Refresh the stash list and try again.'),
      ),
    ).toBe(true);
    expect(isStaleStackError(stale("any wording at all"))).toBe(true);
  });

  it("does not swallow unrelated failures", () => {
    expect(isStaleStackError(new IpcError("unclassified", "error: could not restore untracked files from stash"))).toBe(false);
    expect(isStaleStackError(undefined)).toBe(false);
  });

  it("never reads the wording: the same text without the kind is not the refusal", () => {
    const text = "Stash entry 5 no longer exists — the stash stack now holds 2 entries. Refresh the stash list and try again.";
    expect(isStaleStackError(text)).toBe(false);
    expect(isStaleStackError(new Error(text))).toBe(false);
    expect(isStaleStackError(new IpcError("unclassified", text))).toBe(false);
  });
});

describe("bulk clear and staged-only options", () => {
  it("names the exact entry count and unrecoverable consequence for bulk clear", () => {
    expect(stashClearConsequence(1)).toContain("all 1 stash entry");
    expect(stashClearConsequence(1)).toContain("not recoverable");
    expect(stashClearConsequence(4)).toContain("all 4 stash entries");
  });

  it("supports optional staged_only on StashSaveOptions", () => {
    const staged: StashSaveOptions = {
      include_untracked: false,
      keep_index: false,
      staged_only: true,
    };
    const defaultShape: StashSaveOptions = {
      include_untracked: true,
      keep_index: false,
    };
    expect(staged.staged_only).toBe(true);
    expect(defaultShape.staged_only).toBeUndefined();
  });
});
