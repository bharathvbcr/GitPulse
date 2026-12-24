// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauri = vi.hoisted(() => vi.fn<(command: string, ...rest: unknown[]) => Promise<unknown>>());
vi.mock("@tauri-apps/api/core", async (original) => ({
  ...(await original<typeof import("@tauri-apps/api/core")>()),
  invoke: tauri,
}));

import { configureTransportInvoke, invoke, IpcError, ipcErrorKind } from "./invoke";

beforeEach(() => {
  tauri.mockReset();
  tauri.mockImplementation(async (command) => `tauri:${command}`);
});
afterEach(() => configureTransportInvoke(null));

describe("configureTransportInvoke", () => {
  it("lets another shell answer its commands and hands the rest to Tauri", async () => {
    const bridge = vi.fn(async (command: string, ..._rest: unknown[]) => `bridge:${command}`);
    configureTransportInvoke(
      (fallback) =>
        ((command: string, ...rest: []) =>
          command === "cmd_host_platform" ? bridge(command, ...rest) : fallback(command, ...rest)) as typeof fallback,
    );
    expect(await invoke("cmd_host_platform", { fresh: true })).toBe("bridge:cmd_host_platform");
    expect(bridge).toHaveBeenCalledExactlyOnceWith("cmd_host_platform", { fresh: true });
    expect(tauri).not.toHaveBeenCalled();
    expect(await invoke("cmd_get_status", { repoPath: "/work/repo" })).toBe("tauri:cmd_get_status");
    expect(tauri).toHaveBeenCalledExactlyOnceWith("cmd_get_status", { repoPath: "/work/repo" });
  });

  it("goes back to Tauri when it is taken away", async () => {
    configureTransportInvoke(() => (async () => "bridge") as never);
    expect(await invoke("cmd_host_platform")).toBe("bridge");
    configureTransportInvoke(null);
    expect(await invoke("cmd_host_platform")).toBe("tauri:cmd_host_platform");
  });

  it("reads another shell's typed refusal as it reads Tauri's", async () => {
    const refusal = { kind: "read_cancelled", message: "The read was stopped." };
    configureTransportInvoke(() => (async () => Promise.reject(refusal)) as never);
    const error: unknown = await invoke("cmd_host_platform").catch((cause: unknown) => cause);
    expect(error).toBeInstanceOf(IpcError);
    expect([ipcErrorKind(error), String(error)]).toEqual(["read_cancelled", "The read was stopped."]);
  });
});
