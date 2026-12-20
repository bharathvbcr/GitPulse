// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  GPUI_BRIDGED_COMMANDS,
  GPUI_BRIDGED_EVENTS,
  createTransportInvoke,
  getGpuiBridge,
  isGpuiShell,
  listenBridgeEvent,
  type BridgeEventEnvelope,
  type WaylodeGpuiBridge,
} from "./gpuiBridge";

function installMockBridge(overrides: Partial<WaylodeGpuiBridge> = {}): WaylodeGpuiBridge {
  const listeners = new Map<string, Set<(env: BridgeEventEnvelope<unknown>) => void>>();
  const bridge: WaylodeGpuiBridge = {
    version: "stage2-v1",
    commands: [...GPUI_BRIDGED_COMMANDS],
    events: [...GPUI_BRIDGED_EVENTS],
    supportsCommand: (cmd) => GPUI_BRIDGED_COMMANDS.has(cmd),
    supportsEvent: (event) => GPUI_BRIDGED_EVENTS.has(event),
    dispatch: vi.fn(async (cmd: string) => ({ bridged: true, cmd })) as unknown as WaylodeGpuiBridge["dispatch"],
    listen: vi.fn(async (event, handler) => {
      let set = listeners.get(event);
      if (!set) {
        set = new Set();
        listeners.set(event, set);
      }
      set.add(handler as (env: BridgeEventEnvelope<unknown>) => void);
      return () => {
        listeners.get(event)?.delete(handler as (env: BridgeEventEnvelope<unknown>) => void);
      };
    }),
    ...overrides,
  };
  (globalThis as unknown as { window?: { __WAYLODE_GPUI_BRIDGE__?: WaylodeGpuiBridge } }).window = {
    __WAYLODE_GPUI_BRIDGE__: bridge,
  };
  return bridge;
}

afterEach(() => {
  delete (globalThis as unknown as { window?: unknown }).window;
});

describe("gpuiBridge feature-detected transport adapter", () => {
  it("falls back cleanly to Tauri invoke when __WAYLODE_GPUI_BRIDGE__ is absent", async () => {
    expect(isGpuiShell()).toBe(false);
    expect(getGpuiBridge()).toBeNull();

    const tauriRaw = vi.fn(async (cmd: string) => ({ tauri: true, cmd }));
    const transport = createTransportInvoke(tauriRaw as never);

    const result = await transport("cmd_host_platform");
    expect(result).toEqual({ tauri: true, cmd: "cmd_host_platform" });
    expect(tauriRaw).toHaveBeenCalledTimes(1);
    expect(tauriRaw).toHaveBeenCalledWith("cmd_host_platform");
  });

  it("routes bridged Diagnostics/Health/Platform commands to the GPUI bridge when present", async () => {
    const bridge = installMockBridge();
    expect(isGpuiShell()).toBe(true);

    const tauriRaw = vi.fn(async () => ({ tauri: true }));
    const transport = createTransportInvoke(tauriRaw as never);

    const result = await transport("cmd_diagnostic_log_tail", { maxLines: 25 });
    expect(result).toEqual({ bridged: true, cmd: "cmd_diagnostic_log_tail" });
    expect(bridge.dispatch).toHaveBeenCalledWith("cmd_diagnostic_log_tail", { maxLines: 25 });
    expect(tauriRaw).not.toHaveBeenCalled();
  });

  it("falls back to Tauri invoke for unbridged commands even when GPUI bridge is active", async () => {
    const bridge = installMockBridge();
    const tauriRaw = vi.fn(async (cmd: string, args?: unknown) => ({ tauri: true, cmd, args }));
    const transport = createTransportInvoke(tauriRaw as never);

    const result = await transport("cmd_get_status", { repoPath: "/tmp/repo" });
    expect(result).toEqual({ tauri: true, cmd: "cmd_get_status", args: { repoPath: "/tmp/repo" } });
    expect(tauriRaw).toHaveBeenCalledWith("cmd_get_status", { repoPath: "/tmp/repo" });
    expect(bridge.dispatch).not.toHaveBeenCalled();
  });

  it("subscribes to bridged event channels via GPUI bridge and falls back for others", async () => {
    const bridge = installMockBridge();
    const tauriListen = vi.fn(async () => () => {});
    const handler = vi.fn();

    const unlistenBridged = await listenBridgeEvent("host-load-pulse", handler, tauriListen);
    expect(bridge.listen).toHaveBeenCalledWith("host-load-pulse", handler);
    expect(tauriListen).not.toHaveBeenCalled();
    unlistenBridged();

    const unlistenFallback = await listenBridgeEvent("repo-changed", handler, tauriListen);
    expect(tauriListen).toHaveBeenCalledWith("repo-changed", handler);
    unlistenFallback();
  });
});
