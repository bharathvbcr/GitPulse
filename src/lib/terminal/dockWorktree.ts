/**
 * Sibling worktree planning, slug collision avoidance, and busy-checkout
 * collision guard for dock agent launches.
 *
 * Dock agents default to isolated sibling Git worktrees (`<repo>.wt-<slug>` on
 * branch `wt/<slug>`) so parallel agents never clobber the same working tree.
 * When isolation is toggled off, a running agent in the shared checkout
 * triggers a confirmation prompt offering to isolate or share.
 */

import { displayName, isCaseInsensitiveFs, sameRepo, type PathIdentityOptions } from "../repos/paths";
import { dockWorktreeDefault, type AgentDefaults } from "./agentDefaults";
import type { DockAgentRow } from "./dockAgents";
import {
  launcherLabel,
  sanitizeWorktreeSlug,
  type LauncherKind,
  type TerminalTab,
} from "./tabs";

export interface SiblingWorktreePlan {
  readonly path: string;
  readonly branch: string;
  readonly slug: string;
}

export interface CreateAgentWorktreeOutcome {
  ok: boolean;
  path?: string;
  error?: string | null;
}

export type CreateAgentWorktreeFn = (
  targetPath: string,
  newBranch: string,
) => Promise<CreateAgentWorktreeOutcome>;

export interface DockWorktreeConfirmOptions {
  title: string;
  message: string;
  confirmLabel: string;
  cancelLabel: string;
}

export interface DockWorktreeErrorFallback {
  readonly message: string;
  readonly fallbackLabel: string;
  readonly fallback: () => void;
}

export interface LaunchDockAgentResult {
  readonly launched: boolean;
  readonly mode: "worktree" | "shared" | "aborted" | "error";
  readonly checkoutPath?: string;
  readonly slug?: string;
  readonly error?: string;
}

/**
 * Computes the sibling worktree path (`<parent>/<repo>.wt-<slug>`) and branch
 * (`wt/<slug>`) for `repoPath` and `rawSlug`, or `null` if the slug is invalid
 * or `repoPath` has no parent directory.
 */
export function planSiblingWorktree(
  repoPath: string,
  rawSlug: string,
): SiblingWorktreePlan | null {
  const slug = sanitizeWorktreeSlug(rawSlug);
  if (!slug) return null;
  const trimmedRepo = repoPath.replace(/[\\/]+$/, "");
  const sep = trimmedRepo.includes("\\") ? "\\" : "/";
  const lastSep = Math.max(trimmedRepo.lastIndexOf("/"), trimmedRepo.lastIndexOf("\\"));
  if (lastSep <= 0) return null;
  const parentDir = trimmedRepo.slice(0, lastSep);
  const repoBase = trimmedRepo.slice(lastSep + 1);
  if (!repoBase) return null;
  return {
    path: `${parentDir}${sep}${repoBase}.wt-${slug}`,
    branch: `wt/${slug}`,
    slug,
  };
}

/**
 * Builds a short, readable base slug for an automatic dock worktree launch,
 * e.g. `claude-a1f2`.
 */
export function generateDockWorktreeSlug(
  launcher: LauncherKind,
  now: number = Date.now(),
): string {
  const stamp = Math.abs(Math.floor(now)).toString(36).slice(-4).padStart(4, "0");
  return sanitizeWorktreeSlug(`${launcher}-${stamp}`) ?? `${launcher}-1`;
}

/**
 * Plans a sibling worktree whose path does not collide with any path in
 * `existingPaths`. When `<repo>.wt-<baseSlug>` already exists, appends a
 * numeric suffix (`-2`, `-3`, …) until a free sibling path is found.
 */
export function planUniqueSiblingWorktree(
  repoPath: string,
  baseSlug: string,
  existingPaths: readonly string[] = [],
  pathOpts?: PathIdentityOptions,
): SiblingWorktreePlan | null {
  const cleanBase = sanitizeWorktreeSlug(baseSlug);
  if (!cleanBase) return null;
  const opts = pathOpts ?? { caseInsensitive: isCaseInsensitiveFs() };
  const collides = (candidatePath: string) =>
    existingPaths.some((existing) => Boolean(existing) && sameRepo(existing, candidatePath, opts));

  const first = planSiblingWorktree(repoPath, cleanBase);
  if (!first) return null;
  if (!collides(first.path)) return first;

  for (let suffix = 2; suffix <= 999; suffix++) {
    const suffixText = `-${suffix}`;
    const trimmedBase = cleanBase.slice(0, Math.max(1, 48 - suffixText.length)).replace(/[.-]+$/, "");
    const next = planSiblingWorktree(repoPath, `${trimmedBase}${suffixText}`);
    if (next && !collides(next.path)) return next;
  }
  return null;
}

/**
 * Returns true when at least one running agent row in `rows` is bound to the
 * shared `repoPath` checkout (either no `tab.checkout` or `tab.checkout` maps
 * to `repoPath`). Agents already isolated in sibling worktrees do not block
 * launching in `repoPath`.
 */
export function hasRunningAgentInCheckout(
  rows: readonly DockAgentRow[],
  tabs: readonly Pick<TerminalTab, "id" | "checkout">[],
  repoPath: string,
  pathOpts?: PathIdentityOptions,
): boolean {
  if (!repoPath) return false;
  const opts = pathOpts ?? { caseInsensitive: isCaseInsensitiveFs() };
  const tabById = new Map(tabs.map((tab) => [tab.id, tab]));
  return rows.some((row) => {
    if (!row.running) return false;
    const tab = tabById.get(row.id);
    if (!tab) return true;
    return !tab.checkout || sameRepo(tab.checkout, repoPath, opts);
  });
}

export interface ProvisionWorktreeResult {
  readonly ok: true;
  readonly path: string;
  readonly slug: string;
}

export interface ProvisionWorktreeFailure {
  readonly ok: false;
  readonly error: string;
}

/**
 * Creates a unique sibling worktree for `launcher` under `repoPath`.
 * Returns the provisioned path and slug on success, or an error string on
 * failure or missing `createWorktree` handler.
 */
export async function provisionDockWorktree(params: {
  repoPath: string;
  launcher: LauncherKind;
  existingPaths: readonly string[];
  createWorktree?: CreateAgentWorktreeFn;
  pathOpts?: PathIdentityOptions;
  now?: number;
  describeError?: (err: unknown) => string;
}): Promise<ProvisionWorktreeResult | ProvisionWorktreeFailure> {
  if (!params.createWorktree) {
    return {
      ok: false,
      error: "Worktree creation is unavailable in this window.",
    };
  }
  const baseSlug = generateDockWorktreeSlug(params.launcher, params.now);
  const plan = planUniqueSiblingWorktree(
    params.repoPath,
    baseSlug,
    params.existingPaths,
    params.pathOpts,
  );
  if (!plan) {
    return {
      ok: false,
      error: "Couldn't resolve the parent directory for the sibling worktree.",
    };
  }
  try {
    const outcome = await params.createWorktree(plan.path, plan.branch);
    if (!outcome.ok || !outcome.path) {
      return {
        ok: false,
        error: outcome.error
          ? `Couldn't create the isolated worktree: ${outcome.error}`
          : "Couldn't create the isolated worktree.",
      };
    }
    return { ok: true, path: outcome.path, slug: plan.slug };
  } catch (err) {
    const detail = params.describeError ? params.describeError(err) : String(err);
    return {
      ok: false,
      error: `Couldn't create the isolated worktree: ${detail}`,
    };
  }
}

/**
 * Orchestrates launching a dock agent tab with worktree isolation when
 * `dock_worktree_default` is enabled, or with a busy-checkout confirmation
 * guard when disabled.
 */
export async function launchDockAgentWithWorktree(params: {
  repoPath: string;
  launcher: LauncherKind;
  defaults: AgentDefaults;
  agentRowsHere: readonly DockAgentRow[];
  tabs: readonly Pick<TerminalTab, "id" | "checkout">[];
  existingPaths: readonly string[];
  createWorktree?: CreateAgentWorktreeFn;
  askConfirm: (options: DockWorktreeConfirmOptions) => Promise<boolean>;
  openInWorktree: (checkoutPath: string, slug: string) => boolean;
  openInSharedCheckout: () => boolean;
  onError: (fallback: DockWorktreeErrorFallback) => void;
  isStillActiveRepo?: () => boolean;
  pathOpts?: PathIdentityOptions;
  now?: number;
  describeError?: (err: unknown) => string;
}): Promise<LaunchDockAgentResult> {
  const stillHere = () => (params.isStillActiveRepo ? params.isStillActiveRepo() : true);
  const isolateByDefault = dockWorktreeDefault(params.defaults);

  const runWorktreeLaunch = async (): Promise<LaunchDockAgentResult> => {
    const provisioned = await provisionDockWorktree({
      repoPath: params.repoPath,
      launcher: params.launcher,
      existingPaths: params.existingPaths,
      createWorktree: params.createWorktree,
      pathOpts: params.pathOpts,
      now: params.now,
      describeError: params.describeError,
    });
    if (!stillHere()) return { launched: false, mode: "aborted" };
    if (!provisioned.ok) {
      params.onError({
        message: provisioned.error,
        fallbackLabel: "Run in current worktree",
        fallback: () => {
          params.openInSharedCheckout();
        },
      });
      return { launched: false, mode: "error", error: provisioned.error };
    }
    const opened = params.openInWorktree(provisioned.path, provisioned.slug);
    return {
      launched: opened,
      mode: opened ? "worktree" : "aborted",
      checkoutPath: provisioned.path,
      slug: provisioned.slug,
    };
  };

  if (isolateByDefault) {
    return runWorktreeLaunch();
  }

  const busy = hasRunningAgentInCheckout(
    params.agentRowsHere,
    params.tabs,
    params.repoPath,
    params.pathOpts,
  );
  if (busy) {
    const name = launcherLabel(params.launcher);
    const repoLabel = displayName(params.repoPath);
    const isolateInstead = await params.askConfirm({
      title: "Another agent is running in this checkout",
      message:
        `Starting ${name} in ${repoLabel} shares the same working tree and can cause file collisions. ` +
        "Isolate it in a sibling worktree instead?",
      confirmLabel: "Isolate in worktree",
      cancelLabel: "Share checkout",
    });
    if (!stillHere()) return { launched: false, mode: "aborted" };
    if (isolateInstead) {
      return runWorktreeLaunch();
    }
  }

  const opened = params.openInSharedCheckout();
  return { launched: opened, mode: opened ? "shared" : "aborted" };
}
