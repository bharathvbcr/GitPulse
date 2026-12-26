// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Payloads for the events the backend emits about a repository.
 *
 * Events are a second wire surface, separate from command returns, and this
 * one was consumed as an anonymous `{ path?: string }` in App.svelte — which
 * also had it optional, though Rust always sends it.
 */

/** What a settled change touched; see `ChangeKind` in `watcher/mod.rs`. */
export type ChangeKind =
  | "refs"
  | "index"
  | "config"
  | "ignore"
  | "objects"
  | "git_state"
  | "worktree"
  | "documents"
  | "unknown";

/**
 * Read from the same paths the watcher's noise gate admitted. On Linux and
 * Windows `paths` names top-level worktree entries only (the worktree watch
 * is non-recursive there; on macOS it is recursive and `paths` names files),
 * so it means "at least these", never "only these".
 */
export interface RepoChange {
  kinds: ChangeKind[];
  paths: string[];
  paths_truncated: boolean;
}

/** Emitted when the filesystem watcher sees the repository change. */
export interface RepoChangedPayload {
  path: string;
  change: RepoChange;
}

/**
 * Emitted once when a watched repository's git directory disappears; its
 * watch has ended. `RepoGonePayload` in `watcher/mod.rs`.
 */
export interface RepoGonePayload {
  path: string;
}

/**
 * Emitted when a coverage report the scanner reads was written, gitignored or
 * not. Never accompanied by `repo-changed`. `CoverageArtifactsChangedPayload`
 * in `watcher/coverage_watch.rs`.
 */
export interface CoverageArtifactsChangedPayload {
  path: string;
  /** Repo-relative and bounded: "at least these". */
  artifacts: string[];
}

/**
 * Emitted once per repository and launch when a repository's Waylode hook folder
 * leaves hooks missing or out of date until the person acts. `GitHooksLost` in
 * `commands/repo.rs`.
 */
export interface GitHooksLostPayload {
  path: string;
  problem: string;
}
