/**
 * Canonical Waylode internal event names shared across Tauri IPC listeners
 * and ephemeral frontend DOM `CustomEvent` producers/consumers.
 *
 * `scripts/event-contract.test.ts` validates that every `TAURI_EVENTS` entry
 * is both emitted by Rust and subscribed to by a production `listen(...)` call.
 */

export const TAURI_EVENTS = {
  MENU: "waylode:menu",
  OPEN_REPO: "waylode:open-repo",
  OPEN_ERROR: "waylode:open-error",
  EXIT_REQUESTED: "waylode:exit-requested",
  PEER_INBOX: "waylode:peer-inbox",
  AGENT_KICKOFF: "waylode:agent-kickoff",
  STATUS_STATE: "waylode:status-state",
  ACCESSIBILITY_DISPLAY: "waylode:accessibility-display",
  BROWSE: "waylode:browse",
  SESSION_ATTENTION: "waylode:session-attention",
  SESSION_NOTIFICATION_OPEN: "waylode:session-notification-open",
} as const;

export type TauriEventName = (typeof TAURI_EVENTS)[keyof typeof TAURI_EVENTS];

export const DOM_EVENTS = {
  BRANCH_CLEANUP: "waylode:branch-cleanup",
  CLONE: "waylode:clone",
  DIAGNOSTICS: "waylode:diagnostics",
  ESCAPE_BROWSER: "waylode:escape-browser",
  FILTER_LANG: "waylode:filter-lang",
  FOCUS_PAGE_SEARCH: "waylode:focus-page-search",
  FOCUS_SUSPECTS_SYMPTOM: "waylode:focus-suspects-symptom",
  INBOX_CHANGED: "waylode:inbox-changed",
  PALETTE: "waylode:palette",
  REBASE: "waylode:rebase",
  SETTINGS: "waylode:settings",
  SETUP_TOOLS: "waylode:setup-tools",
  SHORTCUTS: "waylode:shortcuts",
} as const;

export type DomEventName = (typeof DOM_EVENTS)[keyof typeof DOM_EVENTS];
