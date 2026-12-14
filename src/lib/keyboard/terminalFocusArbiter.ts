/**
 * Central focus ownership arbiter for terminal panes and adjacent dock surfaces.
 *
 * Keeps focus ownership out of scattered component booleans (`paneRevealPending`,
 * `explorerFocusOwed`, `focusTabStrip`) and separates layout refits from focus
 * handoff. No DOM nodes are stored here — only primitive owner metadata and a
 * monotonic request token so stale post-`tick()` callbacks cannot preempt newer
 * focus owners.
 */

import { isEditingElsewhere } from "./terminalFocus";

export type TerminalFocusOwner =
  | "terminal"
  | "composer"
  | "find"
  | "bypass-prompt"
  | "tab-strip"
  | "explorer-rail"
  | "external";

export type TerminalFocusMode = "explicit" | "passive";

export interface TerminalFocusState {
  readonly owner: TerminalFocusOwner;
  readonly tabId: string | null;
  readonly token: number;
  readonly reason: string;
}

export interface TerminalFocusRequest {
  owner: TerminalFocusOwner;
  tabId?: string | null;
  mode?: TerminalFocusMode;
  reason?: string;
  /**
   * Optional live DOM activeElement check for passive requests. When
   * `isEditingElsewhere(activeElement, host)` is true, the arbiter treats focus
   * as `external` and declines passive preemption.
   */
  activeElement?: unknown;
  host?: unknown;
}

export interface TerminalFocusGrant {
  readonly granted: boolean;
  readonly token: number;
  readonly owner: TerminalFocusOwner;
  readonly tabId: string | null;
  readonly reason: string;
}

/**
 * Interactive non-terminal surfaces that passive background events (PTY spawn,
 * async bypass acknowledgement, layout reveals) must never preempt.
 */
const PASSIVE_PROTECTED_OWNERS: ReadonlySet<TerminalFocusOwner> = new Set([
  "external",
  "composer",
  "find",
  "explorer-rail",
  "tab-strip",
]);

/** Interactive descendants living inside a terminal pane wrapper. */
const PANE_DESCENDANT_OWNERS: ReadonlySet<TerminalFocusOwner> = new Set([
  "composer",
  "find",
  "bypass-prompt",
]);

export interface TerminalFocusArbiter {
  getState(): TerminalFocusState;
  request(req: TerminalFocusRequest): TerminalFocusGrant;
  claim(owner: TerminalFocusOwner, tabId?: string | null, reason?: string): TerminalFocusGrant;
  isCurrent(token: number): boolean;
  canApply(token: number, expectedOwner?: TerminalFocusOwner, expectedTabId?: string | null): boolean;
  isOwnedByDescendant(tabId: string): boolean;
  reset(): void;
}

export function createTerminalFocusArbiter(): TerminalFocusArbiter {
  let state: TerminalFocusState = {
    owner: "terminal",
    tabId: null,
    token: 0,
    reason: "init",
  };

  function request(req: TerminalFocusRequest): TerminalFocusGrant {
    const mode: TerminalFocusMode = req.mode ?? "explicit";
    const tabId = req.tabId ?? null;
    const reason = req.reason ?? req.owner;

    if (mode === "passive") {
      if (req.activeElement !== undefined && isEditingElsewhere(req.activeElement, req.host)) {
        if (state.owner !== "external") {
          state = {
            owner: "external",
            tabId: null,
            token: state.token + 1,
            reason: "external-detected",
          };
        }
        return {
          granted: false,
          token: state.token,
          owner: state.owner,
          tabId: state.tabId,
          reason,
        };
      }
      if (PASSIVE_PROTECTED_OWNERS.has(state.owner)) {
        return {
          granted: false,
          token: state.token,
          owner: state.owner,
          tabId: state.tabId,
          reason,
        };
      }
    }

    const nextToken = state.token + 1;
    state = {
      owner: req.owner,
      tabId,
      token: nextToken,
      reason,
    };
    return {
      granted: true,
      token: nextToken,
      owner: state.owner,
      tabId: state.tabId,
      reason: state.reason,
    };
  }

  function claim(
    owner: TerminalFocusOwner,
    tabId: string | null = null,
    reason: string = owner,
  ): TerminalFocusGrant {
    return request({ owner, tabId, mode: "explicit", reason });
  }

  function isCurrent(token: number): boolean {
    return token === state.token;
  }

  function canApply(
    token: number,
    expectedOwner?: TerminalFocusOwner,
    expectedTabId?: string | null,
  ): boolean {
    if (token !== state.token) return false;
    if (expectedOwner !== undefined && state.owner !== expectedOwner) return false;
    if (expectedTabId !== undefined && state.tabId !== expectedTabId) return false;
    return true;
  }

  function isOwnedByDescendant(tabId: string): boolean {
    return state.tabId === tabId && PANE_DESCENDANT_OWNERS.has(state.owner);
  }

  function reset(): void {
    state = {
      owner: "terminal",
      tabId: null,
      token: 0,
      reason: "init",
    };
  }

  return {
    getState: () => state,
    request,
    claim,
    isCurrent,
    canApply,
    isOwnedByDescendant,
    reset,
  };
}

export const terminalFocusArbiter = createTerminalFocusArbiter();
