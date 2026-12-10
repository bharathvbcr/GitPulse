import type { SplitNode } from "./splitTree";

export interface SplitPaneResizeInfo {
  branchId: string;
  direction: "row" | "col";
  /** Fraction (0..1) of the branch currently belonging to this pane's side. */
  paneFraction: number;
  /** Which child of the branch holds this pane. */
  side: "a" | "b";
}

/**
 * Find the nearest split branch that owns `paneId`, returning the pane's
 * current share (`0..1`) so single-click resize controls can grow or shrink
 * that pane regardless of whether it sits in child `a` or child `b`.
 */
export function findSplitPaneResizeInfo(
  root: SplitNode | null,
  paneId: string,
): SplitPaneResizeInfo | null {
  if (!root || root.kind === "leaf") return null;

  const contains = (node: SplitNode): boolean => {
    if (node.kind === "leaf") return node.paneId === paneId;
    return contains(node.a) || contains(node.b);
  };

  if (root.a.kind === "leaf" && root.a.paneId === paneId) {
    return { branchId: root.id, direction: root.direction, paneFraction: root.ratio, side: "a" };
  }
  if (root.b.kind === "leaf" && root.b.paneId === paneId) {
    return { branchId: root.id, direction: root.direction, paneFraction: 1 - root.ratio, side: "b" };
  }

  if (contains(root.a)) return findSplitPaneResizeInfo(root.a, paneId);
  if (contains(root.b)) return findSplitPaneResizeInfo(root.b, paneId);
  return null;
}

/**
 * Convert a desired pane share percentage (15..85) back into the branch's
 * `a`-side ratio (`0.15..0.85`).
 */
export function splitBranchRatioForPanePercent(
  side: "a" | "b",
  panePercent: number,
): number {
  const frac = Math.min(0.85, Math.max(0.15, panePercent / 100));
  return side === "a" ? frac : 1 - frac;
}
