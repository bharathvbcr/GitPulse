/**
 * Managed Terminal Dock agent worktrees and shared checkout-holder registry.
 *
 * Routes Dock agent launches through the Rust backend (`runs.prepare_dock_session`)
 * so they reuse `agent_worktree::provision`, respect isolation policy and enterprise
 * floors, and share checkout-holder locks with `TaskHandoffForm.svelte`.
 */

import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { hostRequest } from "./hostRequest";
import { newID, type TaskRun } from "./client";
import { effectiveWorktreeIsolation, isolationStore } from "../stores/isolationStore";
import { askChoice } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import type { WorktreeInfo } from "../branches/types";
import type { EnterprisePostureFloor, WorktreeIsolationPolicy } from "../isolation/types";
import type { TabKind } from "../terminal/tabs";
import { identityKey, isCaseInsensitiveFs, pathSegments } from "../repos/paths";
import { plural } from "../format";
import { formatError } from "../ui/formatError";

export type DockAgentLauncher = "claude" | "codex" | "grok" | "agy" | "manvi";

export interface DockSessionRecord {
  id: string;
  provider: DockAgentLauncher | string;
  cwd: string;
  git_dir: string;
  git_common_dir: string;
  branch: string | null;
  base_branch: string | null;
  managed_worktree: boolean;
  created_at: number;
}

const holdersStore = writable<DockSessionRecord[]>([]);

export const dockCheckoutHolders: Readable<DockSessionRecord[]> = {
  subscribe: holdersStore.subscribe,
};

export function resetDockCheckoutHolders(): void {
  holdersStore.set([]);
}

export function isDockAgentLauncher(launcher: TabKind | string): launcher is DockAgentLauncher {
  return (
    launcher === "claude" ||
    launcher === "codex" ||
    launcher === "grok" ||
    launcher === "agy" ||
    launcher === "manvi"
  );
}

/**
 * Whether a Dock launch for `launcher` should request an isolated managed worktree
 * under the current worktree isolation policy, enterprise floor, and checkout occupancy.
 * Plain shell, browser, and file tabs never provision managed worktrees.
 */
export function shouldProvisionDockWorktree(input: {
  launcher: TabKind | string;
  policy: WorktreeIsolationPolicy;
  floor: EnterprisePostureFloor | null;
  checkoutBusy: boolean;
  forceWorktree?: boolean;
}): boolean {
  if (!isDockAgentLauncher(input.launcher)) return false;
  if (input.forceWorktree) return true;
  const effective = effectiveWorktreeIsolation(input.policy, input.floor);
  if (effective === "always_isolate") return true;
  if (effective === "isolate_when_busy") return input.checkoutBusy;
  return false;
}

/**
 * True when a worktree path was created by `prepare_dock_session` under
 * `<repo>/.gitpulse/worktrees/dock-...`.
 */
export function isManagedDockWorktreePath(cwd: string): boolean {
  const segments = pathSegments(cwd);
  if (segments.length < 3) return false;
  const [container, worktrees, name] = segments.slice(-3);
  return (
    container === ".gitpulse" &&
    worktrees === "worktrees" &&
    name.toLowerCase().startsWith("dock-")
  );
}

/**
 * Compact display branch label for the Dock lifecycle bar and tab strip.
 * Formats `gitpulse/dock-claude-a1b2c3d4` cleanly while preserving custom `wt/...` names.
 */
export function displayWorktreeBranch(branch: string | null | undefined): string {
  if (!branch) return "detached";
  if (branch.startsWith("gitpulse/dock-")) {
    return `wt/${branch.slice("gitpulse/dock-".length)}`;
  }
  return branch;
}

function parseDockSessionRecord(raw: unknown): DockSessionRecord | null {
  if (!raw || typeof raw !== "object") return null;
  const rec = raw as Record<string, unknown>;
  if (
    typeof rec.id !== "string" ||
    typeof rec.provider !== "string" ||
    typeof rec.cwd !== "string" ||
    typeof rec.git_dir !== "string" ||
    typeof rec.git_common_dir !== "string"
  ) {
    return null;
  }
  return {
    id: rec.id,
    provider: rec.provider,
    cwd: rec.cwd,
    git_dir: rec.git_dir,
    git_common_dir: rec.git_common_dir,
    branch: typeof rec.branch === "string" ? rec.branch : null,
    base_branch: typeof rec.base_branch === "string" ? rec.base_branch : null,
    managed_worktree: rec.managed_worktree === true,
    created_at: typeof rec.created_at === "number" ? rec.created_at : Math.floor(Date.now() / 1000),
  };
}

function recordLocalHolder(record: DockSessionRecord): void {
  holdersStore.update((list) => [
    ...list.filter((entry) => entry.id !== record.id),
    record,
  ]);
}

function removeLocalHolder(match: { id?: string; cwd?: string }): void {
  const opts = { caseInsensitive: isCaseInsensitiveFs() };
  const cwdKey = match.cwd ? identityKey(match.cwd, opts) : "";
  holdersStore.update((list) =>
    list.filter((entry) => {
      if (match.id && entry.id === match.id) return false;
      if (cwdKey && identityKey(entry.cwd, opts) === cwdKey) return false;
      return true;
    }),
  );
}

/**
 * Registers a Dock agent launch with the Rust workbench backend (provisioning a
 * managed linked worktree via `agent_worktree::provision` when policy, floor,
 * or checkout occupancy requires it) and updates the local checkout-holder store.
 */
export async function prepareDockSession(input: {
  provider: DockAgentLauncher;
  repoPath: string;
  forceWorktree?: boolean;
  slug?: string;
  id?: string;
}): Promise<DockSessionRecord> {
  const id = input.id ?? `dock-${newID().slice(0, 12)}`;
  const iso = get(isolationStore);
  const effectivePolicy = effectiveWorktreeIsolation(iso.worktreeIsolation, iso.floor);
  const worktree = Boolean(input.forceWorktree) || effectivePolicy === "always_isolate";

  if (!isTauri()) {
    const opts = { caseInsensitive: isCaseInsensitiveFs() };
    const repoKey = identityKey(input.repoPath, opts);
    const busy = get(holdersStore).some((h) => identityKey(h.cwd, opts) === repoKey);
    const isolate = shouldProvisionDockWorktree({
      launcher: input.provider,
      policy: iso.worktreeIsolation,
      floor: iso.floor,
      checkoutBusy: busy,
      forceWorktree: input.forceWorktree,
    });
    const shortId = id.replace(/[^A-Za-z0-9]/g, "").slice(0, 8).toLowerCase();
    const slug = input.slug?.trim() || `${input.provider}-${shortId}`;
    const record: DockSessionRecord = {
      id,
      provider: input.provider,
      cwd: isolate ? `${input.repoPath.replace(/[\\/]+$/, "")}/.gitpulse/worktrees/dock-${slug}` : input.repoPath,
      git_dir: isolate ? `${input.repoPath.replace(/[\\/]+$/, "")}/.git/worktrees/dock-${slug}` : `${input.repoPath.replace(/[\\/]+$/, "")}/.git`,
      git_common_dir: `${input.repoPath.replace(/[\\/]+$/, "")}/.git`,
      branch: isolate ? `gitpulse/dock-${slug}` : "main",
      base_branch: "main",
      managed_worktree: isolate,
      created_at: Math.floor(Date.now() / 1000),
    };
    recordLocalHolder(record);
    return record;
  }

  const resp = await hostRequest("runs.prepare_dock_session", {
    id,
    provider: input.provider,
    repo_path: input.repoPath,
    worktree,
    worktree_policy: effectivePolicy,
    ...(input.slug ? { slug: input.slug } : {}),
  });
  const parsed = parseDockSessionRecord(resp.item);
  if (!parsed) {
    throw new Error("Host returned an invalid Dock session preparation record.");
  }
  recordLocalHolder(parsed);
  return parsed;
}

/**
 * Releases a Dock agent's checkout-holder lock in the Rust backend and local store.
 */
export async function releaseDockSession(match: { id?: string; cwd?: string }): Promise<boolean> {
  removeLocalHolder(match);
  if (!isTauri()) return true;
  if (!match.id && !match.cwd) return false;
  try {
    const resp = await hostRequest("runs.release_dock_session", {
      ...(match.id ? { id: match.id } : {}),
      ...(match.cwd ? { cwd: match.cwd } : {}),
    });
    return resp.released === true;
  } catch {
    return false;
  }
}

/**
 * Queries active Dock checkout holders from the Rust backend and syncs the local store.
 */
export async function listDockSessions(repoPath?: string): Promise<DockSessionRecord[]> {
  if (!isTauri()) return get(holdersStore);
  try {
    const resp = await hostRequest(
      "runs.list_dock_sessions",
      repoPath ? { repo_path: repoPath } : {},
    );
    const items = Array.isArray(resp.items)
      ? resp.items.map(parseDockSessionRecord).filter((item): item is DockSessionRecord => item !== null)
      : [];
    if (!repoPath) {
      holdersStore.set(items);
    }
    return items;
  } catch {
    return get(holdersStore);
  }
}

/**
 * Converts local Dock checkout holders into `TaskRun`-shaped entries so
 * `TaskHandoffForm.svelte`'s `checkoutHolder(...)` detects occupied checkouts
 * synchronously even before a backend round-trip completes.
 */
export function dockHoldersAsRuns(
  holders: readonly DockSessionRecord[],
  repositoryId: string,
): TaskRun[] {
  return holders.map((holder) => {
    const provider =
      holder.provider === "claude" ||
      holder.provider === "codex" ||
      holder.provider === "grok" ||
      holder.provider === "agy"
        ? holder.provider
        : "claude";
    return {
      id: holder.id,
      revision: 1,
      updated_at: holder.created_at,
      kind: "external_terminal",
      task_id: "dock-session",
      source_revision: 1,
      task_title: `Terminal Dock (${provider})`,
      repository_id: repositoryId,
      provider,
      permission_mode: "ask",
      state: "running",
      cwd: holder.cwd,
      created_at: holder.created_at,
      expires_at: holder.created_at + 86_400,
      session_id: null,
      exit_code: null,
      reason: "",
      outcome_uncertain: false,
      git_dir: holder.git_dir,
      git_common_dir: holder.git_common_dir,
    };
  });
}

const reconciledRepos = new Set<string>();

export function resetReconciledRepos(): void {
  reconciledRepos.clear();
}

/**
 * Reconciles orphaned managed Dock worktrees (`.gitpulse/worktrees/dock-*`) on
 * startup by checking which ones have no active terminal session and prompting
 * the user to keep or discard them.
 */
export async function reconcileOrphanedDockWorktrees(
  repoPath: string,
  activeCheckouts: readonly string[],
): Promise<{ orphansFound: number; discarded: number }> {
  if (!isTauri() || !repoPath) return { orphansFound: 0, discarded: 0 };
  const opts = { caseInsensitive: isCaseInsensitiveFs() };
  const repoKey = identityKey(repoPath, opts);
  if (!repoKey || reconciledRepos.has(repoKey)) return { orphansFound: 0, discarded: 0 };
  reconciledRepos.add(repoKey);

  try {
    const [worktrees, backendSessions] = await Promise.all([
      invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath, depth: "dirty" }),
      listDockSessions(repoPath),
    ]);
    const liveKeys = new Set<string>();
    for (const cwd of activeCheckouts) {
      const k = identityKey(cwd, opts);
      if (k) liveKeys.add(k);
    }
    for (const s of backendSessions) {
      const k = identityKey(s.cwd, opts);
      if (k) liveKeys.add(k);
    }

    const orphans = worktrees.filter((wt) => {
      if (wt.is_main) return false;
      if (!isManagedDockWorktreePath(wt.path)) return false;
      const k = identityKey(wt.path, opts);
      return Boolean(k) && !liveKeys.has(k);
    });
    if (orphans.length === 0) return { orphansFound: 0, discarded: 0 };

    const totalDirty = orphans.reduce((sum, wt) => sum + (wt.dirty_files ?? 0), 0);
    const branchList = orphans
      .slice(0, 4)
      .map((wt) => displayWorktreeBranch(wt.branch))
      .join(", ");
    const more = orphans.length > 4 ? ` and ${orphans.length - 4} more` : "";
    const dirtyNote =
      totalDirty > 0
        ? ` ${plural(totalDirty, "uncommitted file")} will be lost if discarded.`
        : " None have uncommitted changes.";

    const choice = await askChoice({
      title: `Reconcile ${plural(orphans.length, "orphaned Dock worktree")}?`,
      message: `Found ${plural(orphans.length, "managed Dock worktree")} with no active terminal session (${branchList}${more}).${dirtyNote}`,
      confirmLabel: "Keep worktrees",
      alternateLabel: orphans.length === 1 ? "Discard worktree" : `Discard ${orphans.length} worktrees`,
      destructive: totalDirty > 0,
    });
    if (choice !== "alternate") {
      return { orphansFound: orphans.length, discarded: 0 };
    }

    const target = await repoStore.targetForPath(repoPath, { open: false });
    let discarded = 0;
    for (const wt of orphans) {
      const force = (wt.dirty_files ?? 0) > 0;
      const removed = await repoStore.removeWorktree(wt.path, force, target ?? undefined, true);
      if (removed.ok) {
        discarded += 1;
        if (wt.branch?.startsWith("gitpulse/")) {
          await repoStore.deleteBranch(wt.branch, false, target ?? undefined, true);
        }
      }
    }
    if (discarded > 0) {
      toastStore.info(`Discarded ${plural(discarded, "orphaned Dock worktree")}.`);
    }
    return { orphansFound: orphans.length, discarded };
  } catch (cause) {
    // Non-fatal startup check; leave worktrees untouched if inspection failed.
    void formatError(cause);
    return { orphansFound: 0, discarded: 0 };
  }
}
