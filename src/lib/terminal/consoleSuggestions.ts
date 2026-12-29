// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { overlapScanIncomplete, sharedScanIncomplete } from "../insights/collisionScan";
import type { CollisionRisk } from "../insights/types";
import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
import type { ConsoleContext, ConsoleScriptSuggestion } from "./consoleContext";
import { analyzeConsoleExecution, type ConsoleExecutionLike } from "./consoleDiagnostics";

export type ConsoleSuggestionCategory =
  | "recommended"
  | "git"
  | "scripts"
  | "verify"
  | "pinned"
  | "history";

export type ConsoleSuggestionTone =
  | "danger"
  | "warn"
  | "accent"
  | "ok"
  | "neutral";

export interface ConsoleSuggestion {
  id: string;
  command: string;
  label: string;
  reason: string;
  category: Exclude<ConsoleSuggestionCategory, "recommended">;
  recommended?: boolean;
  priority: number;
  tone: ConsoleSuggestionTone;
  mutates?: boolean;
  preferShell?: boolean;
  timeoutSecs?: number;
  source?: string;
}

export interface BuildConsoleSuggestionsInput {
  context: ConsoleContext | null;
  collision?: CollisionRisk | null;
  conflictedCount?: number;
  history?: readonly string[];
  pinned?: readonly string[];
  lastExecution?: ConsoleExecutionLike | null;
}

export interface FilterConsoleSuggestionsOptions {
  category?: ConsoleSuggestionCategory | "all";
  query?: string;
}

export const MAX_PINNED_COMMANDS = 24;
const PINNED_STORAGE_PREFIX = "waylode.console.pinned.v1:";
const RECOMMENDED_PRIORITY_THRESHOLD = 60;
const FALLBACK_RECOMMENDED_COUNT = 4;

export function normalizeConsoleCommand(command: string): string {
  return command.trim().replace(/\s+/g, " ");
}

function classifyCommandCategory(
  command: string,
  scriptKind?: ConsoleScriptSuggestion["kind"],
): Exclude<ConsoleSuggestionCategory, "recommended"> {
  if (scriptKind === "verify" || scriptKind === "test" || scriptKind === "lint") {
    return "verify";
  }
  if (scriptKind) return "scripts";
  const normalized = normalizeConsoleCommand(command);
  if (normalized.startsWith("git ")) return "git";
  if (normalized.startsWith("devmap ")) return "verify";
  return "scripts";
}

function isVerifyScript(script: ConsoleScriptSuggestion): boolean {
  return script.kind === "verify" || script.kind === "test" || script.kind === "lint";
}

function addConflictSuggestions(
  candidates: ConsoleSuggestion[],
  context: ConsoleContext | null,
  conflictedCount: number,
): void {
  const gitConflicts = context?.git?.conflicted ?? 0;
  const totalConflicts = Math.max(gitConflicts, conflictedCount);
  if (totalConflicts <= 0) return;

  const conflictReason = `${totalConflicts} conflicted ${totalConflicts === 1 ? "file" : "files"}`;
  candidates.push(
    {
      id: "conflict-diff-names",
      command: "git diff --name-only --diff-filter=U",
      label: "List conflicted files",
      reason: conflictReason,
      category: "git",
      priority: 100,
      tone: "danger",
    },
    {
      id: "conflict-status",
      command: "git status --short",
      label: "Inspect conflict status",
      reason: conflictReason,
      category: "git",
      priority: 100,
      tone: "danger",
    },
  );

  const op = (context?.git?.operation ?? "").toLowerCase();
  if (op.includes("rebase")) {
    candidates.push(
      {
        id: "conflict-rebase-continue",
        command: "git rebase --continue",
        label: "Continue rebase",
        reason: "Resume rebase after resolving conflicts",
        category: "git",
        priority: 100,
        tone: "danger",
        mutates: true,
      },
      {
        id: "conflict-rebase-abort",
        command: "git rebase --abort",
        label: "Abort rebase",
        reason: "Cancel the in-progress rebase",
        category: "git",
        priority: 100,
        tone: "danger",
        mutates: true,
      },
    );
  } else if (op.includes("merge")) {
    candidates.push({
      id: "conflict-merge-abort",
      command: "git merge --abort",
      label: "Abort merge",
      reason: "Cancel the in-progress merge",
      category: "git",
      priority: 100,
      tone: "danger",
      mutates: true,
    });
  }
}

function addCollisionSuggestions(
  candidates: ConsoleSuggestion[],
  collision: CollisionRisk | null | undefined,
): void {
  if (!collision) return;
  const overlap = collision.overlapping_files ?? 0;
  const shared = collision.shared_worktree_files ?? 0;
  if (overlap <= 0 && shared <= 0) return;

  const atLeast = (floor: boolean) => (floor ? "at least " : "");
  const parts: string[] = [];
  if (overlap > 0) parts.push(`${atLeast(overlapScanIncomplete(collision))}${overlap} overlapping ${overlap === 1 ? "file" : "files"} across worktrees`);
  if (shared > 0) parts.push(`${atLeast(sharedScanIncomplete(collision))}${shared} dirty ${shared === 1 ? "file" : "files"} in shared worktree`);
  const reason = parts.join(" · ");

  candidates.push(
    {
      id: "collision-status",
      command: "git status --short",
      label: "Check local edits",
      reason,
      category: "git",
      priority: 92,
      tone: "warn",
    },
    {
      id: "collision-worktrees",
      command: "git worktree list",
      label: "List active worktrees",
      reason,
      category: "git",
      priority: 92,
      tone: "warn",
    },
    {
      id: "collision-diff-stat",
      command: "git diff --stat",
      label: "Review local diff",
      reason,
      category: "git",
      priority: 92,
      tone: "warn",
    },
  );
}

function addLastExecutionSuggestions(
  candidates: ConsoleSuggestion[],
  lastExecution: ConsoleExecutionLike | null | undefined,
  context: ConsoleContext | null,
): void {
  if (!lastExecution || lastExecution.running) return;
  const analysis = analyzeConsoleExecution(lastExecution, context);
  const isFailure =
    analysis.kind === "failed" ||
    analysis.kind === "timed_out" ||
    analysis.kind === "blocked" ||
    analysis.kind === "error";

  if (!isFailure) {
    if (analysis.kind === "ok") {
      for (const followUp of analysis.followUps) {
        candidates.push({
          id: `next-${followUp.id}`,
          command: followUp.command,
          label: followUp.label,
          reason: followUp.reason,
          category: classifyCommandCategory(followUp.command),
          priority: 76,
          tone: "accent",
          mutates: followUp.mutates,
          preferShell: followUp.preferShell,
          timeoutSecs: followUp.timeoutSecs,
        });
      }
    }
    return;
  }

  if (analysis.canRetryLonger && analysis.retryTimeoutSecs) {
    candidates.push({
      id: "diag-retry-longer",
      command: lastExecution.command,
      label: "Try again (15m)",
      reason: "Previous run timed out",
      category: classifyCommandCategory(lastExecution.command),
      priority: 85,
      tone: "warn",
      timeoutSecs: analysis.retryTimeoutSecs,
    });
  }

  for (const followUp of analysis.followUps) {
    candidates.push({
      id: `diag-${followUp.id}`,
      command: followUp.command,
      label: followUp.label,
      reason: followUp.reason,
      category: classifyCommandCategory(followUp.command),
      priority: 85,
      tone: "accent",
      mutates: followUp.mutates,
      preferShell: followUp.preferShell,
      timeoutSecs: followUp.timeoutSecs,
    });
  }
}

function addContextSuggestions(candidates: ConsoleSuggestion[], context: ConsoleContext): void {
  const git = context.git;
  const isDirty = git.staged > 0 || git.unstaged > 0 || git.untracked > 0;

  if (git.staged > 0) {
    candidates.push({
      id: "dirty-staged-diff",
      command: "git diff --cached --stat",
      label: "Review staged diff",
      reason: `${git.staged} staged ${git.staged === 1 ? "file" : "files"}`,
      category: "git",
      priority: 78,
      tone: "accent",
    });
  }

  if (git.unstaged > 0) {
    candidates.push({
      id: "dirty-unstaged-diff",
      command: "git diff --stat",
      label: "Review unstaged diff",
      reason: `${git.unstaged} unstaged ${git.unstaged === 1 ? "file" : "files"}`,
      category: "git",
      priority: 78,
      tone: "accent",
    });
  }

  if (git.untracked > 0) {
    candidates.push({
      id: "dirty-untracked-status",
      command: "git status --short --untracked-files=all",
      label: "Inspect untracked files",
      reason: `${git.untracked} untracked ${git.untracked === 1 ? "file" : "files"}`,
      category: "git",
      priority: 78,
      tone: "accent",
    });
  }

  if (isDirty) {
    for (const script of context.scripts) {
      if (!isVerifyScript(script)) continue;
      candidates.push({
        id: `verify-dirty-${script.command}`,
        command: script.command,
        label: script.label,
        reason: `Run ${script.kind} checks on current edits`,
        category: "verify",
        priority: 78,
        tone: "accent",
        preferShell: script.long_running || undefined,
        source: script.source,
      });
    }
  }

  if ((git.behind ?? 0) > 0) {
    const behind = git.behind ?? 0;
    candidates.push({
      id: "branch-behind-log",
      command: "git log --oneline HEAD..@{u}",
      label: "Inspect incoming commits",
      reason: `${behind} ${behind === 1 ? "commit" : "commits"} behind upstream`,
      category: "git",
      priority: 72,
      tone: "warn",
    });
  }

  if ((git.ahead ?? 0) > 0) {
    const ahead = git.ahead ?? 0;
    candidates.push({
      id: "branch-ahead-log",
      command: "git log --oneline @{u}..HEAD",
      label: "Inspect outgoing commits",
      reason: `${ahead} ${ahead === 1 ? "commit" : "commits"} ahead of upstream`,
      category: "git",
      priority: 72,
      tone: "accent",
    });
  }

  if (git.stash_count > 0) {
    candidates.push({
      id: "git-stash-list",
      command: "git stash list",
      label: "List stashes",
      reason: `${git.stash_count} ${git.stash_count === 1 ? "stash" : "stashes"} saved`,
      category: "git",
      priority: 65,
      tone: "neutral",
    });
  }

  if (context.code_map.available && (!context.code_map.ready || !context.code_map.fresh)) {
    candidates.push({
      id: "codemap-rebuild",
      command: "devmap build --manifest",
      label: "Rebuild code map",
      reason: context.code_map.ready ? "Code map is out of date" : "Code map isn't built yet",
      category: "verify",
      priority: 62,
      tone: "warn",
    });
  }

  if (git.worktree_count > 1) {
    candidates.push({
      id: "git-worktree-list",
      command: "git worktree list",
      label: "List worktrees",
      reason: `${git.worktree_count} worktrees active`,
      category: "git",
      priority: 55,
      tone: "neutral",
    });
  }

  for (const script of context.scripts) {
    candidates.push({
      id: `script-${script.source}-${script.command}`,
      command: script.command,
      label: script.label,
      reason: `${script.kind} script from ${script.source}`,
      category: classifyCommandCategory(script.command, script.kind),
      priority: 50,
      tone: "neutral",
      preferShell: script.long_running || undefined,
      source: script.source,
    });
  }
}

function addBaselineSuggestions(candidates: ConsoleSuggestion[]): void {
  const baseline: Array<{ command: string; label: string; reason: string }> = [
    { command: "git status --short", label: "Check working tree", reason: "Inspect modified and untracked files" },
    { command: "git diff --stat", label: "Review diff summary", reason: "Summarize unstaged edits" },
    { command: "git log -n 8 --oneline", label: "Recent commits", reason: "Inspect recent branch history" },
    { command: "git branch -vv", label: "Branch tracking", reason: "Check local branches and upstreams" },
    { command: "git worktree list", label: "List worktrees", reason: "Inspect checked-out worktrees" },
  ];

  for (const item of baseline) {
    candidates.push({
      id: `baseline-${item.command}`,
      command: item.command,
      label: item.label,
      reason: item.reason,
      category: "git",
      priority: 50,
      tone: "neutral",
    });
  }
}

function addPinnedAndHistory(
  candidates: ConsoleSuggestion[],
  pinned: readonly string[],
  history: readonly string[],
): void {
  for (const raw of pinned) {
    const command = raw.trim();
    if (!command) continue;
    candidates.push({
      id: `pinned-${command}`,
      command,
      label: "Pinned command",
      reason: "Saved for quick access",
      category: "pinned",
      priority: 40,
      tone: "neutral",
    });
  }

  for (let i = history.length - 1; i >= 0; i--) {
    const command = history[i]?.trim();
    if (!command) continue;
    candidates.push({
      id: `history-${i}-${command}`,
      command,
      label: "Recent command",
      reason: "From console history",
      category: "history",
      priority: 40,
      tone: "neutral",
    });
  }
}

/**
 * Builds deduplicated, prioritized proactive Console suggestions from live
 * repository context, cross-worktree collisions, diagnostics, pinned items,
 * and command history.
 */
export function buildConsoleSuggestions(
  input: BuildConsoleSuggestionsInput,
): ConsoleSuggestion[] {
  const {
    context,
    collision = null,
    conflictedCount = 0,
    history = [],
    pinned = [],
    lastExecution = null,
  } = input;

  const candidates: ConsoleSuggestion[] = [];

  addConflictSuggestions(candidates, context, conflictedCount);
  addCollisionSuggestions(candidates, collision);
  addLastExecutionSuggestions(candidates, lastExecution, context);

  if (context) {
    addContextSuggestions(candidates, context);
  } else {
    addBaselineSuggestions(candidates);
  }

  addPinnedAndHistory(candidates, pinned, history);

  const byCommand = new Map<string, ConsoleSuggestion>();
  for (const item of candidates) {
    const key = normalizeConsoleCommand(item.command);
    if (!key) continue;
    const existing = byCommand.get(key);
    if (!existing || item.priority > existing.priority) {
      byCommand.set(key, item);
    }
  }

  const deduped = Array.from(byCommand.values()).sort((a, b) => b.priority - a.priority);
  const hasHighPriority = deduped.some((item) => item.priority >= RECOMMENDED_PRIORITY_THRESHOLD);

  return deduped.map((item, index) => ({
    ...item,
    recommended: hasHighPriority
      ? item.priority >= RECOMMENDED_PRIORITY_THRESHOLD
      : index < FALLBACK_RECOMMENDED_COUNT,
  }));
}

/** Filters Console suggestions by category tab and search query. */
export function filterConsoleSuggestions(
  suggestions: readonly ConsoleSuggestion[],
  options: FilterConsoleSuggestionsOptions = {},
): ConsoleSuggestion[] {
  const { category = "all", query = "" } = options;
  let filtered = suggestions;

  if (category === "recommended") {
    filtered = filtered.filter((item) => item.recommended === true);
  } else if (category !== "all") {
    filtered = filtered.filter((item) => item.category === category);
  }

  const trimmed = query.trim().toLowerCase();
  if (!trimmed) return [...filtered];

  const terms = trimmed.split(/\s+/).filter(Boolean);
  return filtered.filter((item) => {
    const haystack = [item.command, item.label, item.reason, item.source ?? ""]
      .join(" ")
      .toLowerCase();
    return terms.every((term) => haystack.includes(term));
  });
}

/**
 * Matches typeahead autocomplete candidates against suggestions and recent history.
 * Returns empty when the input is blank so ArrowUp/Down preserves history navigation.
 */
export function matchConsoleAutocomplete(
  suggestions: readonly ConsoleSuggestion[],
  history: readonly string[],
  input: string,
  limit = 6,
): ConsoleSuggestion[] {
  const needle = input.trim().toLowerCase();
  if (!needle || limit <= 0) return [];

  const pool = new Map<string, ConsoleSuggestion>();
  for (const item of suggestions) {
    const key = normalizeConsoleCommand(item.command);
    if (!key) continue;
    const existing = pool.get(key);
    if (!existing || item.priority > existing.priority) {
      pool.set(key, item);
    }
  }
  for (let i = history.length - 1; i >= 0; i--) {
    const command = history[i]?.trim();
    if (!command) continue;
    const key = normalizeConsoleCommand(command);
    if (!pool.has(key)) {
      pool.set(key, {
        id: `auto-history-${i}-${command}`,
        command,
        label: "Recent command",
        reason: "From console history",
        category: "history",
        priority: 40,
        tone: "neutral",
      });
    }
  }

  const scored: Array<{ item: ConsoleSuggestion; rank: number }> = [];
  for (const item of pool.values()) {
    const cmdLower = item.command.toLowerCase();
    const labelLower = item.label.toLowerCase();
    const reasonLower = item.reason.toLowerCase();
    let rank = 0;

    if (cmdLower.startsWith(needle)) {
      rank = 3;
    } else if (cmdLower.includes(needle)) {
      rank = 2;
    } else if (labelLower.includes(needle) || reasonLower.includes(needle)) {
      rank = 1;
    }

    if (rank > 0) scored.push({ item, rank });
  }

  scored.sort((a, b) => b.rank - a.rank || b.item.priority - a.item.priority);
  return scored.slice(0, limit).map((entry) => entry.item);
}

/**
 * Detects `tokenizeCommand` shell-syntax refusals so the Console UI can offer
 * an "Open in Shell" escape hatch.
 */
export function isShellSyntaxError(errorMessage: string | null): boolean {
  if (!errorMessage) return false;
  return /shell syntax|without a shell/i.test(errorMessage);
}

function pinnedStorageKey(repoPath: string | null | undefined): string | null {
  if (!repoPath || !repoPath.trim()) return null;
  const key = identityKey(repoPath, { caseInsensitive: isCaseInsensitiveFs() }) || repoPath.trim();
  return `${PINNED_STORAGE_PREFIX}${key}`;
}

function sanitizePinnedList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<string>();
  const result: string[] = [];
  for (const entry of raw) {
    if (typeof entry !== "string") continue;
    const trimmed = entry.trim();
    if (!trimmed) continue;
    const key = normalizeConsoleCommand(trimmed);
    if (seen.has(key)) continue;
    seen.add(key);
    result.push(trimmed);
    if (result.length >= MAX_PINNED_COMMANDS) break;
  }
  return result;
}

/** Loads pinned Console commands for a repository from localStorage safely. */
export function loadPinnedCommands(repoPath: string | null | undefined): string[] {
  const storageKey = pinnedStorageKey(repoPath);
  if (!storageKey) return [];
  try {
    const raw = globalThis.localStorage?.getItem(storageKey);
    if (!raw) return [];
    return sanitizePinnedList(JSON.parse(raw));
  } catch {
    return [];
  }
}

/** Toggles a command in the repository's pinned Console list (max 24). */
export function togglePinnedCommand(
  repoPath: string | null | undefined,
  command: string,
): string[] {
  const trimmed = command.trim();
  const current = loadPinnedCommands(repoPath);
  const storageKey = pinnedStorageKey(repoPath);
  if (!storageKey || !trimmed) return current;

  const targetKey = normalizeConsoleCommand(trimmed);
  const exists = current.some((item) => normalizeConsoleCommand(item) === targetKey);
  const next = exists
    ? current.filter((item) => normalizeConsoleCommand(item) !== targetKey)
    : [trimmed, ...current].slice(0, MAX_PINNED_COMMANDS);

  try {
    globalThis.localStorage?.setItem(storageKey, JSON.stringify(next));
  } catch {
    /* ignore storage quota / private mode failures */
  }
  return next;
}
