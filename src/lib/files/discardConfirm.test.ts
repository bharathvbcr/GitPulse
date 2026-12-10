import { describe, expect, it, vi, beforeEach } from "vitest";
import {
  activeMaviAgentForPath,
  discardFileConfirmOptions,
  discardPatchConfirmOptions,
} from "./discardConfirm";
import { maviStore } from "../mavi/store.svelte";

describe("discardConfirm", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  it("returns standard destructive confirmation when no active Mavi thread is editing the file", () => {
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([]);
    const options = discardFileConfirmOptions("src/app.ts", "/repo");
    expect(options.title).toBe("Discard changes");
    expect(options.confirmLabel).toBe("Discard changes");
    expect(options.destructive).toBe(true);
    expect(options.message).toBe(
      "Discard all uncommitted changes to src/app.ts? This cannot be undone.",
    );
  });

  it("includes the active Mavi thread warning when a working agent is editing the file", () => {
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([
      { path: "src/app.ts", key: "t1", title: "Refactor auth", working: true },
    ]);
    expect(activeMaviAgentForPath("/repo", "src/app.ts")).toEqual({
      title: "Refactor auth",
      working: true,
    });
    const fileOpts = discardFileConfirmOptions("src/app.ts", "/repo");
    expect(fileOpts.message).toContain('The Mavi thread "Refactor auth" is editing src/app.ts right now.');
    expect(fileOpts.message).toContain("This cannot be undone");

    const patchOpts = discardPatchConfirmOptions("src/app.ts", "/repo", "this hunk");
    expect(patchOpts.message).toContain('The Mavi thread "Refactor auth" is editing src/app.ts right now.');
    expect(patchOpts.message).toContain("Discard this hunk in src/app.ts anyway?");
  });

  it("ignores idle (non-working) Mavi edits when building confirmation copy", () => {
    vi.spyOn(maviStore, "touchedIn").mockReturnValue([
      { path: "src/app.ts", key: "t1", title: "Finished task", working: false },
    ]);
    expect(activeMaviAgentForPath("/repo", "src/app.ts")).toBeNull();
    const patchOpts = discardPatchConfirmOptions("src/app.ts", "/repo", "2 selected lines");
    expect(patchOpts.message).toBe(
      "Discard 2 selected lines in src/app.ts? This cannot be undone.",
    );
  });
});
