import { describe, expect, it, vi } from "vitest";
import { confirmAndApplyExclude, excludeConfirmText } from "./confirmExclude";
import type { InitReport } from "./types";

function addedReport(): InitReport {
  return {
    repo: "/repo",
    state_dir: "/repo/.devmap",
    exclude: { status: "added", file: "/repo/.git/info/exclude", pattern: "/.devmap/" },
    workspace_registry: "/repo/.devmap/workspace.json",
    workspace_reason: null,
    skipped_untrusted: [],
    skipped_unavailable: [],
    devmap_available: true,
  };
}

describe("confirmExclude", () => {
  it("formats target exclude file and pattern clearly", () => {
    const msg = excludeConfirmText({ file: "/repo/.git/info/exclude", pattern: "/.devmap/" });
    expect(msg).toContain("/repo/.git/info/exclude");
    expect(msg).toContain("/.devmap/");
    expect(msg).toContain(".gitignore");
  });

  it("canceling askConfirm performs zero writes and returns null", async () => {
    const askConfirm = vi.fn(async () => false);
    const initializeDevcouncil = vi.fn(async () => addedReport());

    const result = await confirmAndApplyExclude(
      "/repo",
      ["/repo"],
      { file: "/repo/.git/info/exclude", pattern: "/.devmap/" },
      { askConfirm, initializeDevcouncil },
    );

    expect(result).toBeNull();
    expect(askConfirm).toHaveBeenCalledTimes(1);
    expect(initializeDevcouncil).not.toHaveBeenCalled();
  });

  it("confirming askConfirm calls initializeDevcouncil with applyExclude true", async () => {
    const askConfirm = vi.fn(async () => true);
    const initializeDevcouncil = vi.fn(async () => addedReport());

    const result = await confirmAndApplyExclude(
      "/repo",
      ["/repo", "/other"],
      { file: "/repo/.git/info/exclude", pattern: "/.devmap/" },
      { askConfirm, initializeDevcouncil },
    );

    expect(result?.exclude.status).toBe("added");
    expect(initializeDevcouncil).toHaveBeenCalledWith("/repo", ["/repo", "/other"], true);
  });
});
