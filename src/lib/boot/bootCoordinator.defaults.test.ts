// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What the coordinator reaches for when nothing is injected. */

import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BootSnapshot } from "./bootSnapshot";

const mocks = vi.hoisted(() => ({
  hydrate: vi.fn(),
  recordError: vi.fn(),
  load: vi.fn(async () => {}),
  stop: vi.fn(),
  installTransparency: vi.fn(),
  loadIdleMemoryMode: vi.fn(async () => "balanced"),
  seedIdleMemoryMode: vi.fn(),
  refreshToolConfig: vi.fn(async () => {}),
  seedToolConfig: vi.fn(),
  loadHostPlatform: vi.fn(async () => {}),
  seedHostPlatform: vi.fn(),
}));

vi.mock("../features/featureStore", () => ({
  featureStore: { hydrate: mocks.hydrate, recordError: mocks.recordError, load: mocks.load },
}));
vi.mock("../ui/transparencyPreference", () => ({
  installTransparencyPreference: mocks.installTransparency,
}));
vi.mock("../runtime/idleShedderWiring", () => ({
  loadIdleMemoryMode: mocks.loadIdleMemoryMode,
  seedIdleMemoryMode: mocks.seedIdleMemoryMode,
}));
vi.mock("../tools/onboardingStore", () => ({
  refreshToolConfig: mocks.refreshToolConfig,
  seedToolConfig: mocks.seedToolConfig,
}));
vi.mock("../stores/platformStore", () => ({
  loadHostPlatform: mocks.loadHostPlatform,
  seedHostPlatform: mocks.seedHostPlatform,
}));

import { createBootCoordinator } from "./bootCoordinator";

const section = <T>(data: T | null, error: string | null = null) => ({ ok: data !== null, data, error });
const snapshot = (over: Record<string, unknown>) =>
  ({
    features: section(null),
    toolConfig: section(null),
    windowState: section(null),
    userConfig: section(null),
    ...over,
  }) as unknown as BootSnapshot;
const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

beforeEach(() => {
  vi.clearAllMocks();
  mocks.installTransparency.mockResolvedValue(mocks.stop);
});

describe("default wiring of createBootCoordinator", () => {
  it("hydrates the feature store from a good section and records a bad one", () => {
    const view = { flags: [] };
    createBootCoordinator().applyBootSnapshot(snapshot({ features: section(view) }));
    expect(mocks.hydrate).toHaveBeenCalledExactlyOnceWith(view);
    createBootCoordinator().applyBootSnapshot(snapshot({ features: section(null, "corrupt") }));
    expect(mocks.recordError).toHaveBeenCalledExactlyOnceWith("corrupt");
  });

  it("installs transparency with the snapshot's display and stops it on dispose", async () => {
    const coordinator = createBootCoordinator();
    const display = { reduceTransparency: "reduced", seq: 3 };
    coordinator.applyBootSnapshot(
      snapshot({
        windowState: section({ hostPlatform: {}, accessibilityDisplay: display, idleMemory: { mode: "off" } }),
      }),
    );
    expect(mocks.installTransparency).toHaveBeenCalledExactlyOnceWith(undefined, { initialDisplay: display });
    expect(mocks.seedIdleMemoryMode).toHaveBeenCalledExactlyOnceWith("off");
    await flush();
    expect(mocks.stop).not.toHaveBeenCalled();
    coordinator.dispose();
    expect(mocks.stop).toHaveBeenCalledTimes(1);
  });

  it("loads every section a snapshot did not seed, once", () => {
    const coordinator = createBootCoordinator();
    coordinator.enterPostReadyIdle();
    coordinator.enterPostReadyIdle();
    expect(mocks.load).toHaveBeenCalledTimes(1);
    expect(mocks.loadIdleMemoryMode).toHaveBeenCalledExactlyOnceWith();
    expect(mocks.loadHostPlatform).toHaveBeenCalledTimes(1);
    expect(mocks.refreshToolConfig).toHaveBeenCalledTimes(1);
    expect(mocks.installTransparency).toHaveBeenCalledExactlyOnceWith(undefined, { initialDisplay: null });
  });

  it("with no error handler, a failing fallback leaves no unhandled rejection", async () => {
    const unhandled = vi.fn();
    process.on("unhandledRejection", unhandled);
    try {
      // Not a vi.fn: vitest handles the promises those return.
      createBootCoordinator({ loadHostPlatformFallback: () => Promise.reject(new Error("no host")) }).enterPostReadyIdle();
      await flush();
      expect(unhandled).not.toHaveBeenCalled();
    } finally {
      process.off("unhandledRejection", unhandled);
    }
  });
});
