import { describe, expect, it } from "vitest";
import { memoryStorage } from "../repos/persist";
import {
  createSingleGroupTree,
  openFileInGroup,
  splitGroup,
  updateSplitRatio,
} from "./editorGroupTree";
import {
  EDITOR_TAB_STORAGE_KEY,
  EDITOR_TAB_STORAGE_KEY_V2,
  loadPersistedEditorTabs,
  loadPersistedEditorTree,
  MAX_EDITOR_TABS,
  savePersistedEditorTabs,
  savePersistedEditorTree,
} from "./editorTabPersist";

const repo = "/Users/dev/Code/GitPulse";

function files(count: number) {
  return Array.from({ length: count }, (_, index) => ({
    path: `src/file-${index}.ts`,
    preview: index === count - 1,
  }));
}

describe("editor tab persistence", () => {
  it("restores open files and ignores a same-generation snapshot that drops half of them", () => {
    const storage = memoryStorage();
    expect(savePersistedEditorTabs(repo, { tabs: files(8), active: "src/file-3.ts" }, false, storage)).toBe(true);
    expect(savePersistedEditorTabs(repo, { tabs: files(4), active: "src/file-0.ts" }, false, storage)).toBe(false);
    const loaded = loadPersistedEditorTabs(repo, storage);
    expect(loaded?.tabs).toHaveLength(8);
    expect(loaded?.active).toBe("src/file-3.ts");
    expect(loaded?.tabs.filter((tab) => tab.preview).map((tab) => tab.path)).toEqual(["src/file-7.ts"]);
    // Draft text is never persisted; the open-file store holds it for the session.
    expect(loaded).not.toHaveProperty("drafts");
  });

  it("commits an explicit close", () => {
    const storage = memoryStorage();
    savePersistedEditorTabs(repo, { tabs: files(6), active: "src/file-1.ts" }, false, storage);
    expect(savePersistedEditorTabs(repo, { tabs: files(2), active: "src/file-1.ts" }, true, storage)).toBe(true);
    expect(loadPersistedEditorTabs(repo, storage)?.tabs.map((tab) => tab.path)).toEqual([
      "src/file-0.ts",
      "src/file-1.ts",
    ]);
  });

  it("drops hostile paths and keeps one preview", () => {
    const storage = memoryStorage();
    savePersistedEditorTabs(repo, {
      tabs: [
        { path: "../secrets.env", preview: false },
        { path: "/etc/passwd", preview: true },
        { path: "src/ok.ts", preview: true },
        { path: "src/also.ts", preview: true },
        { path: "bad\u0000name.ts", preview: false },
      ],
      active: "src/ok.ts",
    }, true, storage);
    const loaded = loadPersistedEditorTabs(repo, storage);
    expect(loaded?.tabs.map((tab) => tab.path)).toEqual(["src/ok.ts", "src/also.ts"]);
    expect(loaded?.tabs.filter((tab) => tab.preview)).toHaveLength(1);
  });

  it("does not adopt a prototype-polluting blob as tabs", () => {
    const storage = memoryStorage({
      [EDITOR_TAB_STORAGE_KEY]:
        '{"version":1,"repos":{"__proto__":{"polluted":true},"/Users/dev/Code/GitPulse":{"epoch":1,"tabs":[{"path":"src/a.ts","preview":false}],"active":"src/a.ts"}}}',
    });
    expect(({} as { polluted?: boolean }).polluted).toBeUndefined();
    expect(loadPersistedEditorTabs(repo, storage)?.tabs).toHaveLength(1);
  });

  it("caps a burst of files instead of growing without a bound", () => {
    const storage = memoryStorage();
    savePersistedEditorTabs(repo, { tabs: files(MAX_EDITOR_TABS + 30), active: null }, true, storage);
    expect(loadPersistedEditorTabs(repo, storage)?.tabs).toHaveLength(MAX_EDITOR_TABS);
  });

  it("upgrades v1 tab blobs cleanly to v2 EditorGroupTree on read", () => {
    const storage = memoryStorage({
      [EDITOR_TAB_STORAGE_KEY]: JSON.stringify({
        version: 1,
        repos: {
          [repo]: {
            epoch: 3,
            tabs: [
              { path: "src/a.ts", preview: false },
              { path: "src/b.ts", preview: true },
            ],
            active: "src/b.ts",
          },
        },
      }),
    });
    const tree = loadPersistedEditorTree(repo, storage);
    expect(tree).not.toBeNull();
    expect(tree?.root.kind).toBe("leaf");
    if (tree?.root.kind === "leaf") {
      expect(tree.root.tabs.tabs.map((t) => t.path)).toEqual(["src/a.ts", "src/b.ts"]);
      expect(tree.root.tabs.active).toBe("src/b.ts");
    }
  });

  it("persists and restores a multi-pane v2 split tree with ratios and focused group", () => {
    const storage = memoryStorage();
    let tree = createSingleGroupTree();
    tree = openFileInGroup(tree, tree.focusedGroupId, "src/spec.md", "pinned");
    tree = splitGroup(tree, tree.focusedGroupId, "horizontal", "src/impl.ts");
    if (tree.root.kind === "split") {
      tree = updateSplitRatio(tree, tree.root.id, 0.35);
    }
    expect(savePersistedEditorTree(repo, tree, true, storage)).toBe(true);
    expect(storage.getItem(EDITOR_TAB_STORAGE_KEY_V2)).toContain('"version":2');

    const restored = loadPersistedEditorTree(repo, storage);
    expect(restored?.root.kind).toBe("split");
    if (restored?.root.kind === "split") {
      expect(restored.root.direction).toBe("horizontal");
      expect(restored.root.ratio).toBeCloseTo(0.35);
      expect(restored.focusedGroupId).toBe(tree.focusedGroupId);
    }
  });
});
