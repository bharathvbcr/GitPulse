/**
 * Dock worktree isolation policy and auto-naming helpers.
 *
 * Pure on purpose: every decision about when a Dock agent launch gets a fresh
 * sibling worktree, what slug/path/branch it receives, and how its badge is
 * formatted is testable without a PTY, Tauri IPC, or Svelte runes.
 */

import { sameRepo, type PathIdentityOptions } from "../repos/paths";
import {
  isHandoffCapableLauncher,
  sanitizeWorktreeSlug,
  type AgentLauncherKind,
  type TabKind,
  type TerminalTab,
} from "./tabs";

export type DockWorktreeMode = "auto" | "always" | "main";

export interface DockWorktreeModeOption {
  readonly value: DockWorktreeMode;
  readonly label: string;
  readonly title: string;
  readonly detail: string;
}

export const DOCK_WORKTREE_MODES: readonly DockWorktreeModeOption[] = [
  {
    value: "auto",
    label: "Auto",
    title: "Auto: use the main checkout when idle, or create a sibling worktree when another agent is active or for multi-agent splits",
    detail: "Uses the main checkout when idle; creates a sibling worktree automatically when another agent is active or for multi-agent splits.",
  },
  {
    value: "always",
    label: "Worktree",
    title: "Worktree: always create a fresh sibling worktree for every new Dock agent launch",
    detail: "Always provisions a fresh sibling Git worktree for every new Dock agent launch.",
  },
  {
    value: "main",
    label: "Main",
    title: "Main: always launch Dock agents in the current repository checkout",
    detail: "Always launches Dock agents in the current repository checkout without provisioning worktrees.",
  },
];

export const DEFAULT_DOCK_WORKTREE_MODE: DockWorktreeMode = "auto";

export function isDockWorktreeMode(value: unknown): value is DockWorktreeMode {
  return value === "auto" || value === "always" || value === "main";
}

export function normalizeDockWorktreeMode(value: unknown): DockWorktreeMode {
  return isDockWorktreeMode(value) ? value : DEFAULT_DOCK_WORKTREE_MODE;
}

/**
 * True when any live coding-agent tab in `tabs` currently holds the panel's
 * main checkout (`repoPath`). Plain shells, browsers, file panes, exited or
 * errored tabs, and agents already isolated in another worktree do not count.
 */
export function hasLiveMainCheckoutAgent(
  tabs: readonly Pick<TerminalTab, "id" | "launcher" | "checkout">[],
  tabStatuses: Readonly<Record<string, string | undefined>>,
  repoPath: string,
  pathOpts: PathIdentityOptions = {},
): boolean {
  if (!repoPath.trim()) return false;
  return tabs.some((tab) => {
    if (!isHandoffCapableLauncher(tab.launcher)) return false;
    const status = tabStatuses[tab.id];
    if (status === "exited" || status === "error") return false;
    return !tab.checkout || sameRepo(tab.checkout, repoPath, pathOpts);
  });
}

/**
 * Decides whether a Dock launch should provision a fresh sibling worktree.
 *
 * Non-agent launchers (`shell`, `browser`, `file`) never trigger worktree
 * provisioning regardless of `mode`.
 */
export function shouldIsolateDockAgentLaunch(options: {
  mode: DockWorktreeMode;
  launcher: TabKind;
  mainCheckoutBusy: boolean;
  multiAgentPreset?: boolean;
}): boolean {
  if (!isHandoffCapableLauncher(options.launcher)) return false;
  if (options.mode === "main") return false;
  if (options.mode === "always") return true;
  return Boolean(options.multiAgentPreset) || options.mainCheckoutBusy;
}

function defaultShortId(): string {
  if (typeof globalThis.crypto?.getRandomValues === "function") {
    const bytes = new Uint8Array(2);
    globalThis.crypto.getRandomValues(bytes);
    return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  }
  return Math.floor(Math.random() * 0xffff)
    .toString(16)
    .padStart(4, "0");
}

/**
 * Generates an auto-named worktree slug `<agent>-<short-id>` (e.g. `claude-a1b2`)
 * that is safe for Git branch/directory names and avoids colliding with any
 * checkout path already open in the panel.
 */
export function buildAutoWorktreeSlug(
  launcher: AgentLauncherKind,
  existingCheckouts: readonly string[] = [],
  shortIdFn: () => string = defaultShortId,
): string {
  const lowered = existingCheckouts.map((c) => c.toLowerCase());
  for (let attempt = 0; attempt < 8; attempt++) {
    const rawId = shortIdFn().trim().toLowerCase().replace(/[^a-z0-9]/g, "").slice(0, 6) || "1";
    const candidate = sanitizeWorktreeSlug(`${launcher}-${rawId}`) ?? `${launcher}-${attempt + 1}`;
    const suffix = `.wt-${candidate}`;
    if (!lowered.some((entry) => entry.endsWith(suffix))) {
      return candidate;
    }
  }
  const fallback = Date.now().toString(36).slice(-4);
  return sanitizeWorktreeSlug(`${launcher}-${fallback}`) ?? `${launcher}-wt`;
}

/**
 * Resolves the sibling directory (`<parent>/<repo>.wt-<slug>`) and branch name
 * (`wt/<slug>`) for a newly provisioned agent worktree.
 */
export function buildSiblingWorktreeTarget(
  repoPath: string,
  slug: string,
): { targetPath: string; newBranch: string } | null {
  const cleanSlug = sanitizeWorktreeSlug(slug);
  if (!cleanSlug) return null;
  const trimmedRepo = repoPath.replace(/[\\/]+$/, "");
  const sep = trimmedRepo.includes("\\") ? "\\" : "/";
  const lastSep = Math.max(trimmedRepo.lastIndexOf("/"), trimmedRepo.lastIndexOf("\\"));
  if (lastSep <= 0) return null;
  const parentDir = trimmedRepo.slice(0, lastSep);
  const repoBase = trimmedRepo.slice(lastSep + 1);
  if (!repoBase) return null;
  return {
    targetPath: `${parentDir}${sep}${repoBase}.wt-${cleanSlug}`,
    newBranch: `wt/${cleanSlug}`,
  };
}

/**
 * Formats a compact worktree badge for a tab or pane header.
 *
 * Returns `wt/<slug>` when the checkout folder follows Waylode's `<repo>.wt-<slug>`
 * convention, otherwise the folder basename. Returns `null` when the tab runs in
 * the panel's main checkout.
 */
export function formatWorktreeBadge(
  checkout: string | null | undefined,
  repoPath: string | null | undefined,
  pathOpts: PathIdentityOptions = {},
): string | null {
  const trimmed = checkout?.trim();
  if (!trimmed) return null;
  if (repoPath && sameRepo(trimmed, repoPath, pathOpts)) return null;
  const base = trimmed.split(/[\\/]/).filter(Boolean).pop() ?? trimmed;
  const wtMarker = base.lastIndexOf(".wt-");
  if (wtMarker > 0 && wtMarker + 4 < base.length) {
    return `wt/${base.slice(wtMarker + 4)}`;
  }
  return base;
}

/**
 * True when `tab` is bound to an isolated non-main worktree checkout.
 */
export function isWorktreeTab(
  tab: Pick<TerminalTab, "checkout">,
  repoPath: string | null | undefined,
  pathOpts: PathIdentityOptions = {},
): boolean {
  const trimmed = tab.checkout?.trim();
  if (!trimmed || !repoPath) return false;
  return !sameRepo(trimmed, repoPath, pathOpts);
}

/**
 * True when `tab`'s worktree can safely be removed from the Dock tab context
 * menu: the tab is bound to a non-main worktree and no live process tab in the
 * strip is still running inside that worktree.
 */
export function canRemoveTabWorktree(
  tab: Pick<TerminalTab, "id" | "checkout">,
  allTabs: readonly Pick<TerminalTab, "id" | "launcher" | "checkout">[],
  tabStatuses: Readonly<Record<string, string | undefined>>,
  repoPath: string | null | undefined,
  pathOpts: PathIdentityOptions = {},
): boolean {
  if (!isWorktreeTab(tab, repoPath, pathOpts) || !tab.checkout) return false;
  const targetCheckout = tab.checkout;
  return !allTabs.some((candidate) => {
    if (candidate.launcher === "file" || candidate.launcher === "browser") return false;
    if (!candidate.checkout || !sameRepo(candidate.checkout, targetCheckout, pathOpts)) return false;
    const status = tabStatuses[candidate.id];
    return status !== "exited" && status !== "error";
  });
}
