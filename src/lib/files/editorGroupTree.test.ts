import { describe, expect, it } from "vitest";
import {
  allOpenTabPaths,
  canSplitGroup,
  closeGroup,
  closeTabInGroup,
  countLeafGroups,
  createSingleGroupTree,
  cycleFocusGroup,
  focusGroup,
  getFocusedGroup,
  horizontalPaneSpan,
  listLeafGroups,
  MAX_EDITOR_LEAF_PANES,
  MAX_SPLIT_RATIO,
  MIN_SPLIT_RATIO,
  openFileInGroup,
  openFileInSplit,
  splitGroup,
  updateSplitRatio,
} from "./editorGroupTree";

describe("EditorGroupTree", () => {
  it("supports horizontal and vertical splits up to MAX_EDITOR_LEAF_PANES", () => {
    let tree = createSingleGroupTree();
    tree = openFileInGroup(tree, tree.focusedGroupId, "src/a.ts", "pinned");
    expect(countLeafGroups(tree.root)).toBe(1);
    expect(canSplitGroup(tree)).toBe(true);

    tree = splitGroup(tree, tree.focusedGroupId, "horizontal", "src/b.ts");
    expect(countLeafGroups(tree.root)).toBe(2);
    expect(horizontalPaneSpan(tree.root)).toBe(2);
    expect(getFocusedGroup(tree).tabs.active).toBe("src/b.ts");

    tree = splitGroup(tree, tree.focusedGroupId, "vertical", "src/c.ts");
    expect(countLeafGroups(tree.root)).toBe(3);
    expect(horizontalPaneSpan(tree.root)).toBe(2);

    tree = splitGroup(tree, tree.focusedGroupId, "horizontal", "src/d.ts");
    expect(countLeafGroups(tree.root)).toBe(MAX_EDITOR_LEAF_PANES);
    expect(canSplitGroup(tree)).toBe(false);

    // Further splits are refused cleanly at cap.
    const unchanged = splitGroup(tree, tree.focusedGroupId, "horizontal", "src/e.ts");
    expect(unchanged).toBe(tree);
    expect(countLeafGroups(unchanged.root)).toBe(MAX_EDITOR_LEAF_PANES);
  });

  it("clamps split ratios and collapses parent split when closing a leaf", () => {
    let tree = createSingleGroupTree();
    tree = openFileInGroup(tree, tree.focusedGroupId, "src/a.ts", "pinned");
    tree = splitGroup(tree, tree.focusedGroupId, "horizontal", "src/b.ts");
    expect(tree.root.kind).toBe("split");
    if (tree.root.kind !== "split") return;

    const splitId = tree.root.id;
    tree = updateSplitRatio(tree, splitId, 0.02);
    expect(tree.root.kind === "split" && tree.root.ratio).toBe(MIN_SPLIT_RATIO);

    tree = updateSplitRatio(tree, splitId, 0.99);
    expect(tree.root.kind === "split" && tree.root.ratio).toBe(MAX_SPLIT_RATIO);

    const leaves = listLeafGroups(tree.root);
    tree = closeGroup(tree, leaves[1]!.id);
    expect(tree.root.kind).toBe("leaf");
    expect(getFocusedGroup(tree).id).toBe(leaves[0]!.id);
    expect(getFocusedGroup(tree).tabs.active).toBe("src/a.ts");
  });

  it("cycles focus across leaves and opens files into adjacent splits", () => {
    let tree = createSingleGroupTree();
    tree = openFileInGroup(tree, tree.focusedGroupId, "src/a.ts", "pinned");
    const firstId = tree.focusedGroupId;

    tree = openFileInSplit(tree, "src/b.ts", "horizontal");
    expect(countLeafGroups(tree.root)).toBe(2);
    const secondId = tree.focusedGroupId;
    expect(secondId).not.toBe(firstId);

    // Calling openFileInSplit again reuses the adjacent leaf instead of creating a 3rd.
    tree = openFileInSplit(tree, "src/c.ts", "horizontal");
    expect(countLeafGroups(tree.root)).toBe(2);
    expect(tree.focusedGroupId).toBe(firstId);
    expect(getFocusedGroup(tree).tabs.active).toBe("src/c.ts");

    tree = cycleFocusGroup(tree, 1);
    expect(tree.focusedGroupId).toBe(secondId);
    tree = focusGroup(tree, firstId);
    expect(tree.focusedGroupId).toBe(firstId);

    // Deduplicated open tabs across leaves, focused group first.
    expect(allOpenTabPaths(tree)).toEqual(["src/c.ts", "src/a.ts", "src/b.ts"]);

    // Closing the last tab in a secondary group collapses that group.
    tree = closeTabInGroup(tree, secondId, "src/b.ts");
    expect(countLeafGroups(tree.root)).toBe(1);
  });
});
