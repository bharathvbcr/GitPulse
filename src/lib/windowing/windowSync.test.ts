import { afterEach, describe, expect, it, vi } from "vitest";
import {
  POPOUT_KINDS,
  buildPopoutUrl,
  isPopoutKind,
  isTearOffDragOutsideViewport,
  parsePopoutQuery,
  popoutHeaderLabel,
  popoutWindowTitle,
} from "./popout";
import {
  clearEditorDraftRegistryForTests,
  clearRemoteWindowDrafts,
  hasUnsavedEditorDrafts,
  recordEditorDrafts,
  remoteDraftOwner,
  setRemoteWindowDrafts,
  unsavedEditorDrafts,
} from "../files/editorDraftRegistry";
import {
  clearRemoteFileSavesForTests,
  editorFileSaveQueue,
  noteRemoteFileSave,
} from "../files/serialSave";

describe("multi-window PopoutKind coverage", () => {
  it("supports all 10 priority surfaces with query round-tripping and titles", () => {
    expect(POPOUT_KINDS).toEqual([
      "diff",
      "terminal",
      "files",
      "agents",
      "mavi",
      "fleet",
      "browser",
      "markdown",
      "html",
      "svg",
    ]);

    for (const kind of POPOUT_KINDS) {
      expect(isPopoutKind(kind)).toBe(true);
      expect(popoutHeaderLabel(kind).length).toBeGreaterThan(0);
      expect(popoutWindowTitle(kind, "/Users/dev/GitPulse")).toContain("GitPulse");

      const url = buildPopoutUrl(kind, "/Users/dev/GitPulse", "http://localhost:5173/", {
        filePath: "src/App.svelte",
        tabId: "tab-1",
      });
      const parsed = parsePopoutQuery(new URL(url).search);
      expect(parsed).toMatchObject({
        kind,
        repoPath: "/Users/dev/GitPulse",
        filePath: "src/App.svelte",
        tabId: "tab-1",
      });
    }

    expect(isPopoutKind("unknown")).toBe(false);
    expect(parsePopoutQuery("?popout=unknown")).toBeNull();
  });

  it("detects tear-off drag outside viewport bounds", () => {
    expect(isTearOffDragOutsideViewport(600, 400, 1200, 800)).toBe(false);
    expect(isTearOffDragOutsideViewport(-30, 400, 1200, 800)).toBe(true);
    expect(isTearOffDragOutsideViewport(1230, 400, 1200, 800)).toBe(true);
    expect(isTearOffDragOutsideViewport(600, -30, 1200, 800)).toBe(true);
    expect(isTearOffDragOutsideViewport(600, 830, 1200, 800)).toBe(true);
  });
});

describe("cross-window draft and serial save coordination", () => {
  afterEach(() => {
    clearEditorDraftRegistryForTests();
    clearRemoteFileSavesForTests();
  });

  it("merges remote window drafts into unsaved draft checks and tracks ownership", () => {
    expect(hasUnsavedEditorDrafts()).toBe(false);

    setRemoteWindowDrafts("waylode-popout-files-1", "/repo/a", ["src/main.ts"]);

    expect(hasUnsavedEditorDrafts()).toBe(true);
    expect(remoteDraftOwner("/repo/a", "src/main.ts")).toEqual({
      windowLabel: "waylode-popout-files-1",
      repo: "/repo/a",
      path: "src/main.ts",
    });
    expect(unsavedEditorDrafts()).toEqual([{ repo: "/repo/a", paths: ["src/main.ts"] }]);

    // Local draft for the same file is deduplicated while preserving visibility.
    recordEditorDrafts("/repo/a", ["src/main.ts"], "files");
    expect(unsavedEditorDrafts()).toEqual([{ repo: "/repo/a", paths: ["src/main.ts"] }]);
    recordEditorDrafts("/repo/a", [], "files");

    clearRemoteWindowDrafts("waylode-popout-files-1");
    expect(hasUnsavedEditorDrafts()).toBe(false);
    expect(remoteDraftOwner("/repo/a", "src/main.ts")).toBeNull();
  });

  it("waits for an in-flight remote save on the same key before executing a local save", async () => {
    const key = "/repo/a::src/app.ts";
    const order: string[] = [];

    noteRemoteFileSave(key, "start");
    const localRun = editorFileSaveQueue.run(key, async () => {
      order.push("local-start");
      await Promise.resolve();
      order.push("local-end");
      return "saved";
    });

    await vi.waitFor(() => {
      expect(order).toEqual([]);
    });

    order.push("remote-done");
    noteRemoteFileSave(key, "finish");

    const result = await localRun;
    expect(result).toBe("saved");
    expect(order).toEqual(["remote-done", "local-start", "local-end"]);
  });
});
