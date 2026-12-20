// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import type { PolicyVerdict } from "../stores/harnessStore";

export type ConsoleScriptKind =
  | "verify"
  | "test"
  | "build"
  | "lint"
  | "dev"
  | "script";

/** Wire shape of `crate::terminal::console_context::ConsoleScriptSuggestion`. */
export interface ConsoleScriptSuggestion {
  command: string;
  label: string;
  source: string;
  kind: ConsoleScriptKind;
  long_running: boolean;
}

/** Wire shape of `crate::terminal::console_context::ConsoleGitState`. */
export interface ConsoleGitState {
  ok: boolean;
  branch: string | null;
  detached: boolean;
  staged: number;
  unstaged: number;
  untracked: number;
  conflicted: number;
  ahead: number | null;
  behind: number | null;
  stash_count: number;
  operation: string | null;
  worktree_count: number;
  dirty_worktrees: number;
}

/** Wire shape of `crate::terminal::console_context::ConsoleCodeMapState`. */
export interface ConsoleCodeMapState {
  available: boolean;
  ready: boolean;
  fresh: boolean;
}

/** Wire shape of `crate::terminal::console_context::ConsoleContext`. */
export interface ConsoleContext {
  repo_path: string;
  stacks: string[];
  package_manager: string | null;
  git: ConsoleGitState;
  code_map: ConsoleCodeMapState;
  scripts: ConsoleScriptSuggestion[];
}

/**
 * Reads live repository, Git, code map, and script context for the Dock Console.
 * Returns `null` on missing path or IPC failure so the Console degrades cleanly.
 */
export async function getConsoleContext(repoPath: string): Promise<ConsoleContext | null> {
  if (!repoPath || !repoPath.trim()) return null;
  try {
    return await invoke<ConsoleContext>("cmd_terminal_console_context", { repoPath });
  } catch {
    return null;
  }
}

/**
 * Requests a read-only Manvi policy preview for a tokenized Console command.
 * Returns `null` for empty input, non-git commands, or IPC errors.
 */
export async function previewConsolePolicy(
  repoPath: string,
  args: string[],
): Promise<PolicyVerdict | null> {
  if (!repoPath || !repoPath.trim() || args.length === 0) return null;
  try {
    return await invoke<PolicyVerdict | null>("cmd_terminal_policy_preview", {
      repoPath,
      args,
    });
  } catch {
    return null;
  }
}
