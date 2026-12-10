/**
 * Deep-link state for opening a specific Agent history category or
 * read-only conversation transcript (for example from an FTS5 search hit).
 */
import { writable } from "svelte/store";
import { repoStore } from "../stores/repoStore";
import type { AgentHistoryCategory } from "./types";

export interface AgentHistoryNavState {
  category: AgentHistoryCategory;
  conversationSessionId: string | null;
  conversationSource: string | null;
  nonce: number;
}

const initialState: AgentHistoryNavState = {
  category: "terminal-logs",
  conversationSessionId: null,
  conversationSource: null,
  nonce: 0,
};

export const agentHistoryNav = writable<AgentHistoryNavState>(initialState);

export function setAgentHistoryCategory(category: AgentHistoryCategory): void {
  agentHistoryNav.update((state) => ({
    ...state,
    category,
  }));
}

/**
 * Navigates to `History → Agent history → Conversations` and opens `sessionId`
 * in strictly read-only mode without starting or resuming any agent process.
 */
export function openConversationInHistory(
  sessionId: string,
  source?: string | null,
): void {
  const normalizedSource =
    source && source.toLowerCase().includes("codex")
      ? "codex"
      : source && source.toLowerCase().includes("claude")
        ? "claude"
        : null;
  agentHistoryNav.update((state) => ({
    category: "conversations",
    conversationSessionId: sessionId,
    conversationSource: normalizedSource,
    nonce: state.nonce + 1,
  }));
  repoStore.setViewSection("history", "agent-history");
  repoStore.setActiveTab("history");
}
