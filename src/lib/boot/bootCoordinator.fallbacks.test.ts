// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { createBootCoordinator, type BootCoordinatorDeps } from "./bootCoordinator";
import type { BootSnapshot } from "./bootSnapshot";

const section = <T>(data: T | null) => ({ ok: data !== null, data, error: null });
const userConfigOnly = (mutedRepositoryIds: unknown) =>
  ({
    features: section(null),
    toolConfig: section(null),
    windowState: section(null),
    userConfig: section({ sessionAlerts: {}, mutedRepositoryIds }),
  }) as unknown as BootSnapshot;
const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
const refuse = (what: string) => () => Promise.reject(new Error(what));

function make(over: BootCoordinatorDeps = {}) {
  const errors: [string, string][] = [];
  const coordinator = createBootCoordinator({
    seedSessionAlertSettings: vi.fn(),
    installTransparency: async () => () => {},
    loadFeaturesFallback: async () => {},
    refreshToolConfigFallback: async () => {},
    loadHostPlatformFallback: async () => {},
    loadIdleMemoryModeFallback: async () => {},
    loadSessionAlertsFallback: async () => {},
    loadNotificationSettingsFallback: async () => ({ muted_repository_ids: [] }),
    onError: (step, err) => errors.push([step, (err as Error).message]),
    ...over,
  });
  return { coordinator, errors };
}

describe("post-ready fallbacks that fail", () => {
  it("names each failed step to onError", async () => {
    const { coordinator, errors } = make({
      installTransparency: refuse("t"),
      loadHostPlatformFallback: refuse("h"),
      refreshToolConfigFallback: refuse("c"),
      loadFeaturesFallback: refuse("f"),
      loadIdleMemoryModeFallback: refuse("i"),
    });
    coordinator.enterPostReadyIdle();
    await flush();
    expect(errors.sort()).toEqual([
      ["boot:features", "f"],
      ["boot:host-platform", "h"],
      ["boot:idle-memory", "i"],
      ["boot:tool-config", "c"],
      ["boot:transparency", "t"],
    ]);
  });

  it("does nothing after dispose", () => {
    const load = vi.fn(async () => {});
    const { coordinator } = make({ loadFeaturesFallback: load });
    expect(coordinator.disposed).toBe(false);
    coordinator.dispose();
    expect(coordinator.disposed).toBe(true);
    coordinator.enterPostReadyIdle();
    expect(load).not.toHaveBeenCalled();
    expect(coordinator.phase).toBe("pre-paint");
  });
});

describe("tracked cleanups and the snapshot request", () => {
  it("runs a tracked cleanup on dispose, and at once when tracked late", () => {
    const { coordinator } = make();
    const early = vi.fn();
    const late = vi.fn();
    coordinator.track(early);
    expect(early).not.toHaveBeenCalled();
    coordinator.dispose();
    expect(early).toHaveBeenCalledTimes(1);
    coordinator.track(late);
    expect(late).toHaveBeenCalledTimes(1);
  });

  it("shares one request, and asks again after a failed one", async () => {
    const good = userConfigOnly([]);
    const fetchBootSnapshot = vi.fn<() => Promise<BootSnapshot>>().mockRejectedValueOnce(new Error("ipc down")).mockResolvedValue(good);
    const { coordinator } = make({ fetchBootSnapshot });
    await expect(coordinator.fetchSnapshot()).rejects.toThrow("ipc down");
    expect(coordinator.phase).toBe("ready-gate");
    await expect(coordinator.fetchSnapshot()).resolves.toBe(good);
    await coordinator.fetchSnapshot();
    expect(fetchBootSnapshot).toHaveBeenCalledTimes(2);
  });
});

describe("muted repositories", () => {
  it("comes from the snapshot without a second request, as a copy", async () => {
    const notifications = vi.fn(async () => ({ muted_repository_ids: ["other"] }));
    const { coordinator } = make({ loadNotificationSettingsFallback: notifications });
    const next = userConfigOnly(["a"]);
    coordinator.applyBootSnapshot(next);
    expect(coordinator.getSnapshot()).toBe(next);
    expect(coordinator.hasSeeded("userConfig")).toBe(true);
    expect(coordinator.hasSeeded("features")).toBe(false);
    coordinator.getMutedRepositoryIds().push("mutated");
    (await coordinator.ensureNotificationConfig()).mutedRepositoryIds.push("mutated");
    expect(coordinator.getMutedRepositoryIds()).toEqual(["a"]);
    expect(notifications).not.toHaveBeenCalled();
  });

  it("reads them from notification settings when the snapshot had none", async () => {
    const { coordinator } = make({
      loadSessionAlertsFallback: refuse("alerts"),
      loadNotificationSettingsFallback: async () => ({ muted_repository_ids: ["b"] }),
    });
    await expect(coordinator.ensureNotificationConfig()).resolves.toEqual({ mutedRepositoryIds: ["b"] });
    expect(coordinator.getMutedRepositoryIds()).toEqual(["b"]);
  });

  it("answers with nothing muted, without rejecting, when the settings cannot be read", async () => {
    const { coordinator } = make({ loadNotificationSettingsFallback: refuse("down") });
    await expect(coordinator.ensureNotificationConfig()).resolves.toEqual({ mutedRepositoryIds: [] });
  });
});
