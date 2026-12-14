/**
 * Live per-machine supervisor connection state store (`runner-machine-state`).
 *
 * Hydrates from `cmd_runner_machine_states` and updates reactively as the Rust
 * `MachineSupervisorRegistry` emits connection transitions (`Connecting`,
 * `Connected`, `NeedsLogin`, `NeedsUpdate`, `Unreachable`).
 */

import { writable, type Readable } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export const MACHINE_STATE_EVENT = "runner-machine-state";

export type MachineConnectionState =
  | "connecting"
  | "connected"
  | "needs_login"
  | "needs_update"
  | "unreachable";

export type DisconnectCause =
  | "network_drop"
  | "silent_line_timeout"
  | "auth_denied"
  | "too_many_auth_failures"
  | "host_key_rejected"
  | "protocol_mismatch";

/**
 * Whether verified remote Manvi hooks gate commands on the machine: Rust
 * `waylode_runner_transport::RemotePosture`, serialized in snake_case.
 */
export type RemotePosture = "ungated" | "gated";

export interface MachineStatusSnapshot {
  machine_id: string;
  state: MachineConnectionState;
  posture: RemotePosture;
  posture_badge: string;
  consecutive_network_failures: number;
  consecutive_auth_failures: number;
  next_retry_after_ms: number | null;
  last_disconnect_cause: DisconnectCause | null;
  total_rx_bytes: number;
}

const CONNECTION_STATES: readonly MachineConnectionState[] = [
  "connecting",
  "connected",
  "needs_login",
  "needs_update",
  "unreachable",
];

const DISCONNECT_CAUSES: readonly DisconnectCause[] = [
  "network_drop",
  "silent_line_timeout",
  "auth_denied",
  "too_many_auth_failures",
  "host_key_rejected",
  "protocol_mismatch",
];

export function parseMachineStatusSnapshot(raw: unknown): MachineStatusSnapshot | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  if (typeof obj.machine_id !== "string" || !obj.machine_id) return null;
  const state = CONNECTION_STATES.find((candidate) => candidate === obj.state);
  if (!state) return null;
  const cause =
    obj.last_disconnect_cause === null || obj.last_disconnect_cause === undefined
      ? null
      : (DISCONNECT_CAUSES.find((candidate) => candidate === obj.last_disconnect_cause) ?? null);
  return {
    machine_id: obj.machine_id,
    state,
    // Anything but an explicit "gated" reads as ungated: fail closed.
    posture: obj.posture === "gated" ? "gated" : "ungated",
    posture_badge: typeof obj.posture_badge === "string" ? obj.posture_badge : "",
    consecutive_network_failures:
      typeof obj.consecutive_network_failures === "number" ? obj.consecutive_network_failures : 0,
    consecutive_auth_failures:
      typeof obj.consecutive_auth_failures === "number" ? obj.consecutive_auth_failures : 0,
    next_retry_after_ms:
      typeof obj.next_retry_after_ms === "number" ? obj.next_retry_after_ms : null,
    last_disconnect_cause: cause,
    total_rx_bytes: typeof obj.total_rx_bytes === "number" ? obj.total_rx_bytes : 0,
  };
}

export function machineStateLabel(state: MachineConnectionState): string {
  switch (state) {
    case "connected":
      return "Connected";
    case "connecting":
      return "Connecting";
    case "needs_login":
      return "Needs login";
    case "needs_update":
      return "Needs update";
    case "unreachable":
      return "Unreachable";
  }
}

export function machineStateTone(
  state: MachineConnectionState,
): "ok" | "warn" | "danger" | "neutral" {
  switch (state) {
    case "connected":
      return "ok";
    case "connecting":
      return "neutral";
    case "needs_login":
    case "needs_update":
      return "warn";
    case "unreachable":
      return "danger";
  }
}

const stateMap = writable<Readonly<Record<string, MachineStatusSnapshot>>>({});

export const machineStates: Readable<Readonly<Record<string, MachineStatusSnapshot>>> = {
  subscribe: stateMap.subscribe,
};

export function applyMachineStatusSnapshot(snapshot: MachineStatusSnapshot): void {
  stateMap.update((current) => ({ ...current, [snapshot.machine_id]: snapshot }));
}

export function replaceMachineStatusSnapshots(snapshots: readonly MachineStatusSnapshot[]): void {
  const next: Record<string, MachineStatusSnapshot> = {};
  for (const snap of snapshots) {
    next[snap.machine_id] = snap;
  }
  stateMap.set(next);
}

let listenerStarted = false;
let unlistenFn: UnlistenFn | null = null;

/**
 * Starts the singleton Tauri event listener for `runner-machine-state` and
 * hydrates the initial snapshots via `cmd_runner_machine_states`. Safe to call
 * from multiple components; failures in non-Tauri environments are ignored.
 */
export function ensureMachineStateListener(): void {
  if (listenerStarted) return;
  listenerStarted = true;
  void listen<unknown>(MACHINE_STATE_EVENT, (event) => {
    const parsed = parseMachineStatusSnapshot(event.payload);
    if (parsed) applyMachineStatusSnapshot(parsed);
  })
    .then((fn) => {
      unlistenFn = fn;
    })
    .catch(() => {
      /* non-Tauri / test environment */
    });
  void refreshMachineStates();
}

export async function refreshMachineStates(): Promise<void> {
  try {
    const raw = await invoke<unknown[]>("cmd_runner_machine_states");
    if (!Array.isArray(raw)) return;
    const parsed = raw
      .map(parseMachineStatusSnapshot)
      .filter((snap): snap is MachineStatusSnapshot => snap !== null);
    if (parsed.length > 0) {
      stateMap.update((current) => {
        const next = { ...current };
        for (const snap of parsed) next[snap.machine_id] = snap;
        return next;
      });
    }
  } catch {
    /* non-Tauri / older backend */
  }
}

export function resetMachineStatesForTest(): void {
  unlistenFn?.();
  unlistenFn = null;
  listenerStarted = false;
  stateMap.set({});
}
