// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Feature-detected frontend event bridge helpers for the Stage 2 GPUI + `wry`
 * shell (`crates/waylode-gpui-shell`).
 *
 * Kept separate from `gpuiBridge.ts` so modules reachable from the status
 * popover (`StatusApp.svelte` -> `transparencyPreference.ts`) can detect the
 * GPUI shell and subscribe to bridged events without pulling the bridged
 * command allowlist into the popover's value-import graph.
 */
import type { InvokeArgs } from "@tauri-apps/api/core";

/**
 * Typed event channels pushed directly by the Stage 2 GPUI shell bridge
 * (`crates/waylode-gpui-shell/src/bridge.rs::BRIDGED_EVENTS`).
 */
export const GPUI_BRIDGED_EVENTS: ReadonlySet<string> = new Set([
  "gitpulse-accessibility-display",
  "host-load-pulse",
]);

/** Shape of an event envelope delivered by the GPUI bridge or Tauri `listen`. */
export interface BridgeEventEnvelope<T = unknown> {
  readonly event: string;
  readonly payload: T;
}

/** Unsubscribe callback returned by `listenBridgeEvent`. */
export type UnlistenFn = () => void;

/** Global runtime contract injected by `waylode-gpui-shell` via `wry` init script. */
export interface WaylodeGpuiBridge {
  readonly version: string;
  readonly commands: readonly string[];
  readonly events: readonly string[];
  supportsCommand(cmd: string): boolean;
  supportsEvent(event: string): boolean;
  dispatch<T>(cmd: string, args?: InvokeArgs): Promise<T>;
  listen<T>(event: string, handler: (envelope: BridgeEventEnvelope<T>) => void): Promise<UnlistenFn>;
}

declare global {
  interface Window {
    __WAYLODE_GPUI_BRIDGE__?: WaylodeGpuiBridge;
  }
}

type RawListen = <T>(
  event: string,
  handler: (envelope: BridgeEventEnvelope<T>) => void,
) => Promise<UnlistenFn>;

/** Returns the injected GPUI shell bridge when running inside `waylode-gpui-shell`, or null in Tauri/browser. */
export function getGpuiBridge(): WaylodeGpuiBridge | null {
  if (typeof window === "undefined") return null;
  const candidate = window.__WAYLODE_GPUI_BRIDGE__;
  if (!candidate || typeof candidate.dispatch !== "function" || typeof candidate.supportsCommand !== "function") {
    return null;
  }
  return candidate;
}

/** True when the frontend is running inside the Stage 2 GPUI + `wry` shell. */
export function isGpuiShell(): boolean {
  return getGpuiBridge() !== null;
}

/**
 * Subscribes to a typed event channel via the GPUI bridge when running inside
 * `waylode-gpui-shell` and the channel is bridged; otherwise falls back to
 * Tauri's `listen`.
 */
export function listenBridgeEvent<T>(
  event: string,
  handler: (envelope: BridgeEventEnvelope<T>) => void,
  fallbackListen: RawListen,
): Promise<UnlistenFn> {
  const bridge = getGpuiBridge();
  if (bridge && GPUI_BRIDGED_EVENTS.has(event) && bridge.supportsEvent(event)) {
    return bridge.listen<T>(event, handler);
  }
  return fallbackListen<T>(event, handler);
}
