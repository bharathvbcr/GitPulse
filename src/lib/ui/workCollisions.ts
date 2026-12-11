import { get, writable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";

/** DOM id of the inline Collision Triage card inside WorkView. */
export const WORK_COLLISIONS_ID = "work-collision-triage";

export interface CollisionFocusTarget {
  readonly filePath?: string;
  readonly worktreePath?: string;
}

const pending = writable<CollisionFocusTarget | null>(null);

/** Read-only view for WorkView, which consumes pending triage focus requests. */
export const collisionFocusRequest = { subscribe: pending.subscribe };

/** Queue a focus request for the Collision Triage card (and optionally a row). */
export function requestCollisionFocus(target: CollisionFocusTarget = {}): void {
  pending.set(target);
}

/** Take and clear the pending focus target so later visits do not re-jump. */
export function takeCollisionFocus(): CollisionFocusTarget | null {
  const current = get(pending);
  if (current !== null) pending.set(null);
  return current;
}

/**
 * Navigate directly to the Collision Triage panel in WorkView, opening
 * `repoPath` first when the user clicked from a different repository.
 */
export function openCollisionTriage(options: {
  readonly repoPath?: string | null;
  readonly filePath?: string;
  readonly worktreePath?: string;
} = {}): void {
  requestCollisionFocus({
    ...(options.filePath ? { filePath: options.filePath } : {}),
    ...(options.worktreePath ? { worktreePath: options.worktreePath } : {}),
  });
  interfaceStore.setGlobalSurface("repository");
  const currentRepo = get(repoStore).currentPath;
  if (options.repoPath && options.repoPath !== currentRepo) {
    void repoStore.openRepo(options.repoPath, {
      onReady: () => {
        repoStore.setActiveTab("work", "overview");
      },
    });
    return;
  }
  repoStore.setActiveTab("work", "overview");
}
