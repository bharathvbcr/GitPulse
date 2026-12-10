/**
 * Navigation action for jumping from any alert triage surface (TerminalPillMenu,
 * DockHeader) directly to the target repository and blocked/failed agent.
 *
 * Kept separate from `alertStore.svelte.ts` so the main entry chunk (which
 * mounts `RepoTabBar` and `TerminalPill`) does not eagerly pull terminal focus
 * and Mavi navigation modules.
 */

import { tick } from "svelte";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { isCaseInsensitiveFs, sameRepo, type PathIdentityOptions } from "../repos/paths";
import { showMaviThread } from "../mavi/navigate";
import { focusTerminalSession } from "../terminal/sessionFocus";
import { terminalSessions } from "../terminal/sessionRegistry";
import type { AgentAlert } from "./alerts";

export interface NextAlertOptions {
  currentRepoPath?: string | null;
  activeSessionId?: string | null;
  activeTabId?: string | null;
  /** True when the user is currently viewing the Shell section of the dock. */
  viewingShell?: boolean;
  paths?: PathIdentityOptions;
}

/**
 * Selects the highest-priority alert outside the user's currently focused tab.
 * Returns null when there are no alerts or when the only alert is already the
 * active visible shell tab.
 */
export function pickNextAlert(
  alerts: readonly AgentAlert[],
  options: NextAlertOptions = {},
): AgentAlert | null {
  const paths = options.paths ?? { caseInsensitive: isCaseInsensitiveFs() };
  const viewingShell = options.viewingShell ?? true;
  const currentRepoPath = options.currentRepoPath ?? null;

  for (const alert of alerts) {
    if (!alert.canReveal) continue;
    if (alert.source === "mavi") return alert;
    const isSameRepo = Boolean(currentRepoPath && alert.repoPath && sameRepo(alert.repoPath, currentRepoPath, paths));
    if (!isSameRepo) return alert;
    if (!viewingShell) return alert;
    const isCurrentActive =
      (options.activeSessionId && alert.sessionId === options.activeSessionId) ||
      (options.activeTabId && alert.terminalKey !== null && (alert.terminalKey === options.activeTabId || alert.terminalKey.endsWith(`:${options.activeTabId}`))) ||
      alert.isActive;
    if (!isCurrentActive) return alert;
  }
  return null;
}

export async function jumpToAgentAlert(alert: AgentAlert): Promise<boolean> {
  if (alert.source === "mavi" && alert.maviKey) {
    await showMaviThread(alert.maviKey);
    return true;
  }

  const sessions = get(terminalSessions);
  const record =
    (alert.terminalKey ? sessions.find((s) => s.key === alert.terminalKey) : undefined) ??
    (alert.sessionId ? sessions.find((s) => s.sessionId === alert.sessionId) : undefined);

  if (record && typeof record.reveal === "function") {
    const outcome = await focusTerminalSession(record);
    return outcome.ok;
  }

  if (alert.repoPath) {
    const paths = { caseInsensitive: isCaseInsensitiveFs() };
    interfaceStore.setGlobalSurface("repository");
    const state = get(repoStore);
    const target = state.openTabs.find((tab) => sameRepo(tab.path, alert.repoPath, paths));
    if (target) {
      if (target.id !== state.activeTabId) {
        await repoStore.activateTab(target.id);
      }
    } else {
      const opened = await repoStore.openRepo(alert.repoPath);
      if (!opened) return false;
    }
    repoStore.setTerminalOpen(true);
    await tick();
    return true;
  }

  return false;
}
