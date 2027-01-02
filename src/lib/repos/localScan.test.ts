// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import type { InvokeFn } from "../stores/graphStore";
import { findLocalRepositories, scanNotes, scanSummary, type LocalRepositoryScan } from "./localScan";

const clean: LocalRepositoryScan = {
  roots: ["/h/code"],
  repositories: [{ name: "app", path: "/h/code/app" }],
  max_depth: 3,
  repository_limit_reached: false,
  entry_limit_reached: false,
  timed_out: false,
  unreadable: 0,
  skipped_protected: 0,
  skipped_links: [],
};

describe("findLocalRepositories", () => {
  it("names no path: it only says whether to ask for a folder", async () => {
    const invokeFn = vi.fn(async () => null);
    await findLocalRepositories(true, invokeFn as unknown as InvokeFn);
    expect(invokeFn).toHaveBeenCalledWith("cmd_find_local_repositories", { chooseFolder: true });
  });
});

describe("scanSummary and scanNotes", () => {
  it("says where it looked and how deep, and adds nothing to a complete search", () => {
    expect(scanSummary(clean)).toBe("1 repository found, up to 3 folders deep in /h/code.");
    expect(scanNotes(clean)).toEqual([]);
  });

  it("says when no folder was there to search", () => {
    expect(scanSummary({ ...clean, roots: [], repositories: [] })).toBe("No folder was searched.");
  });

  it("names every limit that cut the list short", () => {
    const [note] = scanNotes({ ...clean, entry_limit_reached: true, timed_out: true });
    expect(note).toBe("The search stopped at the file limit and the time limit, so this list may be incomplete.");
  });

  it("says what was passed over", () => {
    const notes = scanNotes({ ...clean, skipped_protected: 2, skipped_links: ["/h/src"], unreadable: 1 });
    expect(notes).toHaveLength(3);
    expect(notes[0]).toContain("Desktop, Documents and Downloads");
    expect(notes[1]).toContain("/h/src is a link");
    expect(notes[2]).toBe("Couldn't read 1 folder.");
  });
});
