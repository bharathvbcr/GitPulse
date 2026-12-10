/**
 * Pure helpers for one-click isolated worktree launches and the Terminal Dock's
 * busy-checkout contention guard.
 *
 * Kept pure so every rule — which launchers count as coding agents, when the
 * main checkout is occupied, how auto-named sibling worktree slugs and paths
 * are computed — can be tested without mounting xterm or spawning a PTY.
 */

import { sanitizeWorktreeSlug, type LauncherKind, type TabKind, type TerminalTab } from "./tabs";

export type AgentDockLauncher = Exclude<LauncherKind, "shell">;

export type GuardedSplitPreset = "agent-shell-pair" | "agent-diff" | "pair-split" | "fullstack";

export type PendingCheckoutGuard =
  | {
      kind: "single";
      launcher: AgentDockLauncher;
      requestedLabel: string;
      occupantLabel: string;
    }
  | {
      kind: "preset";
      preset: GuardedSplitPreset;
      agentKind: AgentDockLauncher;
      requestedLabel: string;
      occupantLabel: string;
    };

export interface SiblingWorktreeSpec {
  targetPath: string;
  newBranch: string;
}

/**
 * Returns true when a dock tab kind is a coding agent CLI that edits files in
 * the checkout. Plain shells, browsers, and file panes never trigger the
 * busy-checkout contention guard.
 */
export function isAgentDockLauncher(kind: TabKind): kind is AgentDockLauncher {
  return kind !== "shell" && kind !== "browser" && kind !== "file";
}

/**
 * Finds the first live coding agent tab running in the main repository checkout
 * (`!tab.checkout`). Tabs that have exited or errored, tabs already isolated in
 * their own worktree (`tab.checkout`), and non-agent tabs (shell/browser/file)
 * do not occupy the main checkout.
 */
export function findMainCheckoutAgentOccupant(
  tabs: readonly TerminalTab[],
  tabStatuses: Readonly<Record<string, string>>,
): TerminalTab | null {
  for (const tab of tabs) {
    if (!isAgentDockLauncher(tab.launcher)) continue;
    if (tab.checkout) continue;
    const status = tabStatuses[tab.id];
    if (status === "exited" || status === "error") continue;
    return tab;
  }
  return null;
}

/**
 * Resolves the sibling directory (`<parent>/<repo>.wt-<slug>`) and branch name
 * (`wt/<slug>`) for an isolated agent worktree, preserving POSIX or Windows
 * path separators. Returns `null` when `baseRepo` has no parent directory or
 * the slug is invalid.
 */
export function siblingWorktreeSpec(baseRepo: string, rawSlug: string): SiblingWorktreeSpec | null {
  const slug = sanitizeWorktreeSlug(rawSlug);
  if (!slug) return null;
  const trimmedRepo = baseRepo.replace(/[\\/]+$/, "");
  const sep = trimmedRepo.includes("\\") ? "\\" : "/";
  const lastSep = Math.max(trimmedRepo.lastIndexOf("/"), trimmedRepo.lastIndexOf("\\"));
  if (lastSep <= 0) return null;
  const parentDir = trimmedRepo.slice(0, lastSep);
  const repoBase = trimmedRepo.slice(lastSep + 1);
  if (!repoBase) return null;
  return {
    targetPath: `${parentDir}${sep}${repoBase}.wt-${slug}`,
    newBranch: `wt/${slug}`,
  };
}

/**
 * Generates a short, collision-resistant worktree slug for one-click isolated
 * launches without prompting the user for a slug.
 *
 * Uses a 4-character base36 timestamp suffix paired with the agent kind (e.g.
 * `claude-k9m2`) and steps a numeric suffix if any open tab already targets a
 * worktree with that slug.
 */
export function generateIsolatedWorktreeSlug(
  agentKind: AgentDockLauncher,
  existingTabs: readonly TerminalTab[],
  now: number = Date.now(),
): string {
  const prefix = sanitizeWorktreeSlug(agentKind) ?? "agent";
  const stamp = Math.abs(Math.trunc(now)).toString(36).slice(-4).padStart(4, "0");
  const base = sanitizeWorktreeSlug(`${prefix}-${stamp}`) ?? `${prefix}-1`;

  const taken = (candidate: string): boolean => {
    const marker = `.wt-${candidate}`;
    return existingTabs.some(
      (tab) =>
        (typeof tab.checkout === "string" && tab.checkout.endsWith(marker)) ||
        (typeof tab.name === "string" && tab.name.includes(candidate)),
    );
  };

  if (!taken(base)) return base;
  for (let i = 2; i <= 99; i += 1) {
    const next = sanitizeWorktreeSlug(`${base}-${i}`);
    if (next && !taken(next)) return next;
  }
  return `${base}-${Math.floor(Math.random() * 900 + 100)}`;
}
