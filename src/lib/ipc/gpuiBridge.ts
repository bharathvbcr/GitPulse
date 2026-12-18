/**
 * Feature-detected frontend transport adapter for the Stage 2 GPUI + `wry`
 * shell (`crates/waylode-gpui-shell`).
 *
 * When the Svelte frontend is hosted inside `waylode-gpui-shell`, the shell
 * injects `window.__WAYLODE_GPUI_BRIDGE__` via `wry`'s initialization script.
 * Commands belonging to the bridged Diagnostics, Health & Platform family route
 * through the GPUI shell's direct Rust bridge; every other command, and every
 * command in the shipping Tauri app (where the global is absent), falls back
 * transparently to Tauri's `invoke` / `listen`.
 */
import type { InvokeArgs, InvokeOptions } from "@tauri-apps/api/core";

/**
 * The 12 Diagnostics, Health & Platform commands handled by the Stage 2 GPUI
 * shell bridge (`crates/waylode-gpui-shell/src/bridge.rs::BRIDGED_COMMANDS`).
 */
export const GPUI_BRIDGED_COMMANDS: ReadonlySet<string> = new Set([
  "cmd_host_platform",
  "cmd_get_accessibility_display",
  "cmd_diagnostic_log_tail",
  "cmd_diagnostic_persisted_log",
  "cmd_diagnostic_log_files",
  "cmd_diagnostic_log_forward",
  "cmd_diagnostic_set_detailed",
  "cmd_degraded_subsystems",
  "cmd_daemon_status",
  "cmd_crash_safe_mode_status",
  "cmd_idle_memory_settings",
  "cmd_idle_memory_settings_save",
]);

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

type RawTransport = <T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions) => Promise<T>;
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
 * Wraps Tauri's raw invoke transport so commands in `GPUI_BRIDGED_COMMANDS`
 * transparently route to `window.__WAYLODE_GPUI_BRIDGE__` when present, while
 * preserving exact argument arity on the Tauri fallback path.
 */
export function createTransportInvoke(fallback: RawTransport): RawTransport {
  return function transport<T>(
    cmd: string,
    ...rest: [args?: InvokeArgs, options?: InvokeOptions]
  ): Promise<T> {
    const bridge = getGpuiBridge();
    if (bridge && GPUI_BRIDGED_COMMANDS.has(cmd) && bridge.supportsCommand(cmd)) {
      return bridge.dispatch<T>(cmd, rest[0]);
    }
    return fallback<T>(cmd, ...rest);
  };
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
