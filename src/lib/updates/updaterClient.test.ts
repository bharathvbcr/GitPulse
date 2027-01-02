// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import * as invokeModule from "../ipc/invoke";

const listenMock = vi.fn();
vi.mock("@tauri-apps/api/event", () => ({
  listen: (...args: unknown[]) => listenMock(...args),
}));

import {
  OSS_RELEASE_CHANNELS,
  UPDATER_STATUS_EVENT,
  applyStagedUpdate,
  checkUpdaterChannel,
  getUpdaterChannelStatus,
  getUpdaterReadiness,
  onUpdaterStatusChanged,
  resetUpdaterStateForTests,
  resolveActiveUpdateChannel,
  rollbackLastUpdateSwap,
  setUpdaterChannel,
  stageVerifiedUpdate,
  updaterStatusEvent,
  type UpdaterChannelStatus,
  type UpdaterStatusEvent,
} from "./updaterClient";

const here = dirname(fileURLToPath(import.meta.url));
const clientSource = readFileSync(join(here, "updaterClient.ts"), "utf8");

describe("updaterClient", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    listenMock.mockReset();
    resetUpdaterStateForTests();
  });

  it("routes all IPC calls through src/lib/ipc/invoke.ts instead of @tauri-apps/api/core", () => {
    expect(clientSource).toContain('import { invoke } from "../ipc/invoke";');
    expect(clientSource).not.toContain("@tauri-apps/api/core");
  });

  it("exposes only OSS channels in OSS_RELEASE_CHANNELS", () => {
    expect(OSS_RELEASE_CHANNELS).toEqual(["oss-stable", "oss-beta"]);
    expect(OSS_RELEASE_CHANNELS).not.toContain("labs-stable");
    expect(OSS_RELEASE_CHANNELS).not.toContain("labs-beta");
  });

  it("invokes all seven cmd_updater_* commands with hardened target-free and workload-free payloads", async () => {
    const invokeSpy = vi.spyOn(invokeModule, "invoke").mockResolvedValue({} as never);

    await getUpdaterChannelStatus();
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_channel_status");

    await setUpdaterChannel("oss-beta");
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_set_channel", {
      channel: "oss-beta",
    });

    await checkUpdaterChannel({ channel: "oss-stable", manual: true });
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_check", {
      channel: "oss-stable",
      manual: true,
      confirmLabsToOssDowngrade: undefined,
    });

    // Target-free staging: never passes URLs, SHA-256 digests, or Ed25519 signatures from JS.
    await stageVerifiedUpdate();
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_download_and_stage");

    // Backend-computed readiness: never accepts workload overrides from JS.
    await getUpdaterReadiness();
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_readiness");

    // Hardened apply: never accepts install paths or workload overrides from JS.
    await applyStagedUpdate();
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_apply");

    await rollbackLastUpdateSwap();
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_rollback");
  });

  it("updates updaterStatusEvent store and notifies listener on updater-status-changed", async () => {
    const capturedCallbacks: Array<(ev: { payload: UpdaterStatusEvent }) => void> = [];
    const unlistenSpy = vi.fn();
    listenMock.mockImplementationOnce(async (_event: string, cb: (ev: { payload: UpdaterStatusEvent }) => void) => {
      capturedCallbacks.push(cb);
      return unlistenSpy;
    });

    const received: UpdaterStatusEvent[] = [];
    const unlisten = await onUpdaterStatusChanged((ev) => received.push(ev));
    expect(listenMock).toHaveBeenCalledWith(UPDATER_STATUS_EVENT, expect.any(Function));

    const payload: UpdaterStatusEvent = {
      phase: "staged",
      channel: "oss-beta",
      latestVersion: "0.2.0-beta.3",
      stagedVersion: "0.2.0-beta.3",
      readyToRestart: true,
      deferReasons: [],
      message: "Staged Waylode 0.2.0-beta.3",
      isDowngrade: false,
    };
    expect(capturedCallbacks).toHaveLength(1);
    capturedCallbacks[0]({ payload });

    expect(get(updaterStatusEvent)).toEqual(payload);
    expect(received).toEqual([payload]);

    unlisten();
    expect(unlistenSpy).toHaveBeenCalledTimes(1);
  });

  it("resolves active channel from canonical Rust UpdaterChannelStatus before falling back to local preference", () => {
    const baseStatus: UpdaterChannelStatus = {
      current_version: "0.2.0-beta.2",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_headless_suite",
      self_swap_supported: true,
      rollback_available: true,
      rollback_version: "0.2.0-beta.1",
    };

    expect(resolveActiveUpdateChannel(baseStatus, true)).toBe("stable");
    expect(resolveActiveUpdateChannel({ ...baseStatus, channel: "oss-beta" }, false)).toBe("beta");
    expect(resolveActiveUpdateChannel({ ...baseStatus, channel: "labs-beta" }, false)).toBe("beta");
    expect(resolveActiveUpdateChannel(null, false)).toBe("stable");
    expect(resolveActiveUpdateChannel(null, true)).toBe("beta");
    expect(resolveActiveUpdateChannel(undefined)).toBe("stable");
    expect(baseStatus.rollback_available).toBe(true);
    expect(baseStatus.rollback_version).toBe("0.2.0-beta.1");
  });
});
