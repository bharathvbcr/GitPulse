import { getContext, setContext, type Snippet } from "svelte";

/**
 * Typed host adapter and Svelte 5 snippet slot contracts for `@waylode/ui`.
 *
 * Keeps all shared Svelte components 100% MIT OR Apache-2.0 and decoupled from
 * Labs-only Tauri IPC commands, billing stores, or Space/Account overlays.
 *
 * - Waylode Primary (`GitPulse`) uses the default no-op adapter and renders
 *   clean local-first views with zero proprietary code or sign-in prompts.
 * - Waylode Labs (`GitPulse-labs`) registers a Labs adapter and injects Labs
 *   badges, feature gates, and `account_cloud` settings panels via typed slots.
 */

export interface WaylodeUiFeatureGateAdapter {
  /** Returns whether a named feature or surface should be visible in the UI. */
  isFeatureVisible(featureId: string): boolean;
  /** Returns whether a named feature is currently enabled and ready. */
  isFeatureEnabled(featureId: string): boolean;
}

export interface AgentInboxPeerContext {
  fromAgent: string;
  latestBody?: string | null;
  threadKey: string;
  repoPath: string;
}

export interface AgentInboxLabsAdapter {
  /** Returns true when a thread originated from an untrusted external Space peer. */
  isUntrustedSpacePeer?(fromAgent: string, latestBody?: string | null): boolean;
  /** Extracts a Space origin label (if any) from a thread body or sender. */
  extractSpaceOrigin?(fromAgent: string, latestBody?: string | null): string | null;
  /** Optional click handler to focus a Team Space from an inbox thread. */
  focusSpace?(spaceId: string): void;
}

export interface SettingsSectionExtension {
  id: string;
  label: string;
  description?: string;
  badge?: string;
  /** Optional Svelte 5 snippet rendered when this section is active. */
  render?: Snippet<[{ isOpen: boolean; activeSection: string }]>;
}

export interface SettingsModalLabsSlots {
  /** Extra sidebar navigation entries (e.g. `account_cloud`, `features`). */
  extraSections?: readonly SettingsSectionExtension[];
  /** Optional snippet rendered inside the sidebar nav after core entries. */
  navExtra?: Snippet<[{ activeSection: string; selectSection: (id: string) => void }]>;
  /** Optional snippet rendered inside the main content pane for non-core sections. */
  sectionContent?: Snippet<[{ activeSection: string; isOpen: boolean }]>;
  /** Optional snippet rendered inside the Safety/Agents section for Enterprise policy cards. */
  safetyExtra?: Snippet;
}

export interface AgentInboxLabsSlots {
  /** Optional snippet rendered inline beside sender metadata in the thread list. */
  peerBadge?: Snippet<[AgentInboxPeerContext]>;
  /** Optional snippet rendered inline in the selected thread detail header. */
  detailPeerBadge?: Snippet<[AgentInboxPeerContext]>;
  /** Optional snippet rendered above the message stream (e.g. proposal approval card). */
  proposalPanel?: Snippet<[{ threadKey: string; repoPath: string; sendAnswer: (body: string) => Promise<void> }]>;
}

export interface TaskEditorLabsSlots {
  /** Optional snippet rendered in the task editor header (e.g. share button). */
  headerExtra?: Snippet<[{ taskId: string | null }]>;
  /** Optional snippet rendered below task metadata (e.g. email/cloud sync). */
  syncSection?: Snippet<[{ taskId: string | null }]>;
}

export interface TerminalPanelLabsSlots {
  /** Optional snippet rendered for Labs-only terminal overlays (e.g. peek / go-to-agent). */
  overlays?: Snippet;
}

export interface WaylodeUiHostAdapter {
  readonly edition: "primary" | "labs";
  readonly features?: WaylodeUiFeatureGateAdapter;
  readonly agentInbox?: AgentInboxLabsAdapter;
}

const WAYLODE_UI_ADAPTER_KEY = Symbol("waylode-ui-host-adapter");

const DEFAULT_PRIMARY_ADAPTER: WaylodeUiHostAdapter = Object.freeze({
  edition: "primary",
  features: {
    isFeatureVisible: () => true,
    isFeatureEnabled: () => true,
  },
});

let registeredAdapter: WaylodeUiHostAdapter = DEFAULT_PRIMARY_ADAPTER;

/**
 * Registers the process-wide host adapter (used by lazily mounted components
 * that may not share a direct parent context boundary).
 */
export function registerWaylodeUiAdapter(adapter: WaylodeUiHostAdapter): void {
  registeredAdapter = adapter;
}

/** Resets the registered adapter back to the default Primary adapter (useful in tests). */
export function resetWaylodeUiAdapter(): void {
  registeredAdapter = DEFAULT_PRIMARY_ADAPTER;
}

/** Sets the host adapter in Svelte 5 component context. */
export function setWaylodeUiAdapter(adapter: WaylodeUiHostAdapter): WaylodeUiHostAdapter {
  setContext(WAYLODE_UI_ADAPTER_KEY, adapter);
  return adapter;
}

/** Reads the host adapter from Svelte 5 context, falling back to the registered adapter. */
export function getWaylodeUiAdapter(): WaylodeUiHostAdapter {
  try {
    const ctx = getContext<WaylodeUiHostAdapter | undefined>(WAYLODE_UI_ADAPTER_KEY);
    if (ctx) return ctx;
  } catch {
    // Called outside component initialization (e.g. plain helper/unit test).
  }
  return registeredAdapter;
}
