// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
import {
  GPUI_BRIDGED_EVENTS,
  getGpuiBridge,
  isGpuiShell,
  listenBridgeEvent,
  type BridgeEventEnvelope,
  type UnlistenFn,
  type WaylodeGpuiBridge,
} from "./gpuiEvents";

export {
  GPUI_BRIDGED_EVENTS,
  getGpuiBridge,
  isGpuiShell,
  listenBridgeEvent,
  type BridgeEventEnvelope,
  type UnlistenFn,
  type WaylodeGpuiBridge,
};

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
  "cmd_turn_checkpoint_settings",
  "cmd_turn_checkpoint_settings_save",
  "cmd_turn_checkpoint_mavi_save",
  "cmd_claim_guard_settings",
  "cmd_claim_guard_settings_save",
]);

type RawTransport = <T>(cmd: string, args?: InvokeArgs, options?: InvokeOptions) => Promise<T>;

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
