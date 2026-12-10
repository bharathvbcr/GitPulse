import { writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";

/**
 * Policy for `collision-guard` when another live session holds a fresh
 * (< 5 min) claim on the same file in a shared checkout.
 */
export type SharedCheckoutGuardMode = "off" | "ask" | "enforce";

export const SHARED_CHECKOUT_GUARD_MODES: readonly SharedCheckoutGuardMode[] = [
  "off",
  "ask",
  "enforce",
];

/**
 * Host-level agent safety & recovery settings persisted in `tools.json`.
 * Mirrors `AgentSafetySettings` in `src-tauri/src/commands/app.rs` field for field.
 */
export interface AgentSafetySettings {
  turn_checkpoints_enabled: boolean;
  shared_checkout_guard: SharedCheckoutGuardMode;
  mcp_awake: boolean;
}

/**
 * Shipped safe defaults matching `src-tauri/src/tool_config.rs`:
 * turn checkpoints off, shared checkout guard on `ask`, MCP Keep Awake off.
 */
export const DEFAULT_AGENT_SAFETY_SETTINGS: AgentSafetySettings = {
  turn_checkpoints_enabled: false,
  shared_checkout_guard: "ask",
  mcp_awake: false,
};

function isSharedCheckoutGuardMode(value: unknown): value is SharedCheckoutGuardMode {
  return (
    typeof value === "string" &&
    SHARED_CHECKOUT_GUARD_MODES.includes(value as SharedCheckoutGuardMode)
  );
}

/**
 * Narrows any IPC payload to safe, valid values so an unreadable or mismatched
 * backend response never leaves the UI in an invalid state.
 */
export function adoptAgentSafetySettings(
  raw: Partial<Record<keyof AgentSafetySettings, unknown>> | null | undefined,
): AgentSafetySettings {
  return {
    turn_checkpoints_enabled:
      typeof raw?.turn_checkpoints_enabled === "boolean"
        ? raw.turn_checkpoints_enabled
        : DEFAULT_AGENT_SAFETY_SETTINGS.turn_checkpoints_enabled,
    shared_checkout_guard: isSharedCheckoutGuardMode(raw?.shared_checkout_guard)
      ? raw.shared_checkout_guard
      : DEFAULT_AGENT_SAFETY_SETTINGS.shared_checkout_guard,
    mcp_awake:
      typeof raw?.mcp_awake === "boolean"
        ? raw.mcp_awake
        : DEFAULT_AGENT_SAFETY_SETTINGS.mcp_awake,
  };
}

const store = writable<AgentSafetySettings>(DEFAULT_AGENT_SAFETY_SETTINGS);

let snapshot: AgentSafetySettings = DEFAULT_AGENT_SAFETY_SETTINGS;
store.subscribe((value) => {
  snapshot = value;
});

let loaded = false;
let inFlight: Promise<AgentSafetySettings> | null = null;

/**
 * Loads agent safety settings once and caches the result. Pass `force = true`
 * to re-read from `tools.json` explicitly.
 */
export async function loadAgentSafetySettings(force = false): Promise<AgentSafetySettings> {
  if (loaded && !force) return snapshot;
  if (inFlight && !force) return inFlight;
  if (!isTauri()) {
    loaded = true;
    return snapshot;
  }
  const request = invoke<Partial<AgentSafetySettings>>("cmd_agent_safety_settings")
    .then((raw) => {
      const adopted = adoptAgentSafetySettings(raw);
      store.set(adopted);
      loaded = true;
      return adopted;
    })
    .catch(() => snapshot)
    .finally(() => {
      if (inFlight === request) inFlight = null;
    });
  inFlight = request;
  return request;
}

/**
 * Saves one or more agent safety settings atomically to `tools.json` and
 * updates all subscribers (`Settings -> Agents`, `TurnCheckpointsPanel`, etc.).
 */
export async function saveAgentSafetySettings(
  patch: Partial<AgentSafetySettings>,
): Promise<AgentSafetySettings> {
  const next = adoptAgentSafetySettings({ ...snapshot, ...patch });
  if (!isTauri()) {
    store.set(next);
    loaded = true;
    return next;
  }
  const saved = adoptAgentSafetySettings(
    await invoke<Partial<AgentSafetySettings>>("cmd_agent_safety_settings_save", {
      settings: next,
    }),
  );
  store.set(saved);
  loaded = true;
  return saved;
}

/** Synchronous snapshot for non-reactive callers and tests. */
export function agentSafetySnapshot(): AgentSafetySettings {
  return snapshot;
}

export const agentSafetyStore: Readable<AgentSafetySettings> = {
  subscribe: store.subscribe,
};

/** Test seam: restores the store to its uninitialized safe defaults. */
export function resetAgentSafetyForTests(initial?: Partial<AgentSafetySettings>): void {
  loaded = initial !== undefined;
  inFlight = null;
  store.set(initial ? adoptAgentSafetySettings(initial) : DEFAULT_AGENT_SAFETY_SETTINGS);
}
