// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { PathIdentityOptions } from "../../repos/paths";
import type { Repository } from "../../workbench/client";
import { registeredIdForPath } from "../../workbench/openMembership";

/**
 * Resolves the default Task Board repository ID for tracker imports.
 *
 * Priority:
 * 1. An explicit `repositoryIdProp` passed by the caller (when boards have not
 *    loaded yet, or when it matches one of the registered boards).
 * 2. The registered board matching `currentRepoPath` via its git common dir.
 * 3. The first registered board in `boards`.
 */
export function resolveDefaultBoardId(
  boards: readonly Repository[],
  boardsLoaded: boolean,
  repositoryIdProp: string | null,
  currentRepoPath: string | null,
  pathOptions: PathIdentityOptions,
): string | null {
  if (repositoryIdProp) {
    if (!boardsLoaded || boards.some((board) => board.id === repositoryIdProp)) {
      return repositoryIdProp;
    }
  }
  if (currentRepoPath && boards.length > 0) {
    const matched = registeredIdForPath(currentRepoPath, boards, pathOptions);
    if (matched) return matched;
  }
  return boards[0]?.id ?? null;
}

/**
 * Resolves the active target Task Board ID, honouring a user's explicit
 * selection while it remains present in the loaded board list.
 */
export function resolveEffectiveBoardId(
  selectedBoardId: string | null,
  boards: readonly Repository[],
  boardsLoaded: boolean,
  repositoryIdProp: string | null,
  currentRepoPath: string | null,
  pathOptions: PathIdentityOptions,
): string | null {
  if (selectedBoardId) {
    if (!boardsLoaded || boards.some((board) => board.id === selectedBoardId)) {
      return selectedBoardId;
    }
  }
  return resolveDefaultBoardId(boards, boardsLoaded, repositoryIdProp, currentRepoPath, pathOptions);
}

/**
 * Inline explanation shown next to the disabled "Import selected onto Task Board"
 * button whenever no target Task Board repository is available or selected.
 */
export function importDisabledHint(
  effectiveRepositoryId: string | null,
  boardsCount: number,
  boardsLoading: boolean,
  boardsError: string | null,
): string | null {
  if (effectiveRepositoryId) return null;
  if (boardsLoading) return "Loading registered Task Boards…";
  if (boardsError) return `Couldn't load Task Boards: ${boardsError}`;
  if (boardsCount === 0) {
    return "No registered Task Board repositories yet. Open a repository on the Task Board first.";
  }
  return "Select a target Task Board before importing.";
}

export interface RequestGuard {
  /** Whether the owning component has been torn down. */
  readonly disposed: boolean;
  /** Latest monotonic request token issued or invalidated. */
  readonly token: number;
  /** Advance the monotonic token if not disposed; returns null once disposed. */
  nextToken(): number | null;
  /** True only while the component is live and `token` is still the latest. */
  isCurrent(token: number): boolean;
  /** Mark the guard disposed and invalidate any in-flight tokens. */
  dispose(): void;
}

/**
 * Tracks disposal and a monotonic request token for async modal handlers so
 * settled promises from an unmounted or superseded epoch cannot mutate state.
 */
export function createRequestGuard(): RequestGuard {
  let disposed = false;
  let token = 0;
  return {
    get disposed() {
      return disposed;
    },
    get token() {
      return token;
    },
    nextToken() {
      if (disposed) return null;
      token += 1;
      return token;
    },
    isCurrent(candidate: number) {
      return !disposed && candidate === token;
    },
    dispose() {
      disposed = true;
      token += 1;
    },
  };
}
