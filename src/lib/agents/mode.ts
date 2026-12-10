/**
 * Active mode inside the unified Agents hub (`Overview`, `Conversations`, `Inbox`).
 *
 * Session-only, alongside `agentsRepositoryScope`: any surface, toast, keyboard
 * shortcut, or command palette alias that opens Mavi conversations or the Inbox
 * routes through this store so `AgentsView` switches mode without remounting
 * live PTY sessions or conversation threads.
 */
import { get, writable, type Readable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { agentsRepositoryScope, setAgentsRepositoryScope } from "./scope";

export type AgentsHubMode = "overview" | "conversations" | "inbox";

const mode = writable<AgentsHubMode>("overview");

export const agentsHubMode: Readable<AgentsHubMode> = { subscribe: mode.subscribe };

export function setAgentsHubMode(next: AgentsHubMode): void {
  mode.set(next);
}

/**
 * Opens the unified Agents hub in `Conversations` mode.
 *
 * When `repoPath` is explicitly passed, narrows the hub to that repository
 * (or clears scope when `null`). Otherwise, preserves any existing hub scope
 * or seeds it from the currently active repository so repository context is
 * never lost when jumping from a repository view via shortcut or palette.
 */
export function openAgentsConversations(options: {
  repoPath?: string | null;
  preserveScope?: boolean;
} = {}): void {
  if ("repoPath" in options) {
    setAgentsRepositoryScope(options.repoPath ?? null);
  } else if (!options.preserveScope && !get(agentsRepositoryScope)) {
    const currentRepo = get(repoStore).currentPath;
    if (currentRepo) setAgentsRepositoryScope(currentRepo);
  }
  mode.set("conversations");
  interfaceStore.setAgentsOpen(true);
}
