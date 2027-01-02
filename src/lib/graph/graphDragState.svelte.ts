// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Shared state and eligibility rules for commit-graph drag-and-drop and its
 * keyboard pick-and-drop route.
 *
 * Browsers hide `DataTransfer.getData()` during `dragover`, so the active
 * payload lives in reactive module state while the drag or keyboard pick is
 * in flight. This module never invokes Git commands; it only tracks what is
 * picked, validates drop targets, and publishes live-region announcements.
 */
import type { RefItem } from "./graphDecorations";

export const GRAPH_DRAG_MIME = "application/x-waylode-graph-drag";

export type GraphBranchKind = "current-branch" | "local-branch" | "remote-branch";

export interface GraphBranchPayload {
  kind: "branch";
  name: string;
  branchKind: GraphBranchKind;
  commitId: string;
}

export interface GraphCommitPayload {
  kind: "commit";
  commitId: string;
  summary: string;
}

export type GraphDragPayload = GraphBranchPayload | GraphCommitPayload;
export type GraphDragMode = "pointer" | "keyboard";

export interface GraphDropTarget {
  name: string;
  branchKind: GraphBranchKind;
  commitId: string;
}

export type GraphDropAction =
  | { kind: "branch-onto-branch"; source: GraphBranchPayload; target: GraphDropTarget }
  | { kind: "commit-onto-branch"; commit: GraphCommitPayload; target: GraphDropTarget };

export type GraphDragCancelReason = "escape" | "dragend" | "repo-switch" | "blur" | "complete";

/** Only local and remote branch chips participate in graph drag-and-drop. */
export function isDraggableBranchRef(
  ref: Pick<RefItem, "name" | "kind">,
): ref is Pick<RefItem, "name"> & { kind: GraphBranchKind } {
  return (
    ref.kind === "current-branch" ||
    ref.kind === "local-branch" ||
    ref.kind === "remote-branch"
  );
}

/** Converts a graph branch payload into the fully qualified ref `MergeBranchDialog` expects. */
export function graphBranchToMergeRef(
  branch: Pick<GraphBranchPayload, "name" | "branchKind">,
): string {
  return `${branch.branchKind === "remote-branch" ? "refs/remotes/" : "refs/heads/"}${branch.name}`;
}

/** Stable identifier for a single branch chip on a specific commit row. */
export function dropTargetKey(
  commitId: string,
  ref: Pick<RefItem, "name" | "kind">,
): string {
  return `${commitId}\u0000${ref.kind}\u0000${ref.name}`;
}

/**
 * Validates whether `payload` may be dropped onto `target`.
 *
 * Rejects self-drops (same branch name within the same local/remote scope)
 * and rejects dropping a commit onto a remote-tracking branch (cherry-pick
 * only applies onto a local branch).
 */
export function canDropOnTarget(
  payload: GraphDragPayload | null,
  target: GraphDropTarget | null,
): boolean {
  if (!payload || !target) return false;
  if (!target.name.trim()) return false;
  if (payload.kind === "branch") {
    const sameScope =
      (payload.branchKind === "remote-branch") === (target.branchKind === "remote-branch");
    if (sameScope && payload.name === target.name) return false;
    return true;
  }
  return target.branchKind === "current-branch" || target.branchKind === "local-branch";
}

export function serializeGraphDragPayload(payload: GraphDragPayload): string {
  return JSON.stringify(payload);
}

export function parseGraphDragPayload(raw: string | null | undefined): GraphDragPayload | null {
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return null;
    const candidate = parsed as Record<string, unknown>;
    if (candidate.kind === "branch") {
      const name = typeof candidate.name === "string" ? candidate.name : "";
      const commitId = typeof candidate.commitId === "string" ? candidate.commitId : "";
      const branchKind = candidate.branchKind;
      if (
        !name ||
        !commitId ||
        (branchKind !== "current-branch" &&
          branchKind !== "local-branch" &&
          branchKind !== "remote-branch")
      ) {
        return null;
      }
      return { kind: "branch", name, branchKind, commitId };
    }
    if (candidate.kind === "commit") {
      const commitId = typeof candidate.commitId === "string" ? candidate.commitId : "";
      const summary = typeof candidate.summary === "string" ? candidate.summary : "";
      if (!commitId) return null;
      return { kind: "commit", commitId, summary };
    }
    return null;
  } catch {
    return null;
  }
}

export function describePickedPayload(payload: GraphDragPayload): string {
  if (payload.kind === "branch") {
    return `branch ${payload.name}`;
  }
  return `commit ${payload.commitId.slice(0, 7)}`;
}

function createGraphDragState() {
  let payload = $state<GraphDragPayload | null>(null);
  let mode = $state<GraphDragMode | null>(null);
  let hoveredTargetKey = $state<string | null>(null);
  let announcement = $state("");

  return {
    get payload(): GraphDragPayload | null {
      return payload;
    },
    get mode(): GraphDragMode | null {
      return mode;
    },
    get hoveredTargetKey(): string | null {
      return hoveredTargetKey;
    },
    get announcement(): string {
      return announcement;
    },
    get isActive(): boolean {
      return payload !== null;
    },
    get isKeyboardPicking(): boolean {
      return payload !== null && mode === "keyboard";
    },
    startPointerDrag(next: GraphDragPayload): void {
      payload = next;
      mode = "pointer";
      hoveredTargetKey = null;
      announcement = "";
    },
    startKeyboardPick(next: GraphDragPayload): void {
      payload = next;
      mode = "keyboard";
      hoveredTargetKey = null;
      announcement = `Picked ${describePickedPayload(next)}. Move to a target branch with the arrow keys and press Enter to drop, or Escape to cancel.`;
    },
    setHoveredTarget(key: string | null): void {
      hoveredTargetKey = key;
    },
    announce(message: string): void {
      announcement = message;
    },
    canDropOn(target: GraphDropTarget | null): boolean {
      return canDropOnTarget(payload, target);
    },
    resolveDrop(
      target: GraphDropTarget,
      fallbackPayload?: GraphDragPayload | null,
    ): GraphDropAction | null {
      const active = payload ?? fallbackPayload ?? null;
      if (!active || !canDropOnTarget(active, target)) return null;
      if (active.kind === "branch") {
        return { kind: "branch-onto-branch", source: active, target };
      }
      return { kind: "commit-onto-branch", commit: active, target };
    },
    cancel(reason: GraphDragCancelReason = "escape"): void {
      const prev = payload;
      const prevMode = mode;
      payload = null;
      mode = null;
      hoveredTargetKey = null;
      if (reason === "escape" && prev) {
        announcement = `Cancelled ${prevMode === "keyboard" ? "pick" : "drag"} of ${describePickedPayload(prev)}.`;
      } else if (reason === "repo-switch" || reason === "blur" || reason === "dragend") {
        if (prevMode === "keyboard" && prev) {
          announcement = `Cancelled pick of ${describePickedPayload(prev)}.`;
        }
      }
    },
    resetForTests(): void {
      payload = null;
      mode = null;
      hoveredTargetKey = null;
      announcement = "";
    },
  };
}

export const graphDragState = createGraphDragState();
