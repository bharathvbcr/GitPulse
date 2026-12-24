// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const { invoke, listen, isTauri } = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn(), isTauri: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen }));
vi.mock("../platform", async (importOriginal) => ({ ...(await importOriginal<typeof import("../platform")>()), isTauri }));

type Store = typeof import("./stewardStore");
let store: Store;
const status = () => ({ ...structuredClone(store.EMPTY_MANVI_STEWARD_STATUS), repo_common_dir: "/repo/.git" });

// The store keeps one subscription for its lifetime, so every test gets a store of its own.
beforeEach(async () => {
  invoke.mockReset();
  listen.mockReset().mockResolvedValue(() => {});
  isTauri.mockReset().mockReturnValue(true);
  vi.resetModules();
  store = await import("./stewardStore");
});

describe("steward overrides and manual runs", () => {
  it("subscribes again after a failed subscription, then applies pushed updates", async () => {
    listen.mockRejectedValueOnce(new Error("no events"));
    let push: (payload: unknown) => void = () => {};
    listen.mockImplementation(async (_event, handler) => {
      push = (payload) => (handler as (e: { payload: unknown }) => void)({ payload });
      return () => {};
    });
    invoke.mockResolvedValue(null);
    await store.runManviStewardNow();
    await new Promise((resolve) => setTimeout(resolve, 0));
    await store.runManviStewardNow();
    expect(listen).toHaveBeenCalledTimes(2);
    push({ nothing: true });
    expect(get(store.manviSteward)).toEqual(store.EMPTY_MANVI_STEWARD_STATUS);
    push(status());
    expect(get(store.manviSteward).settings).toEqual(status().settings);
  });

  it("saves a repository override and publishes the host's answer", async () => {
    invoke.mockResolvedValueOnce(status());
    await expect(store.saveManviStewardRepoOverride("/repo", null)).resolves.toMatchObject({ repo_common_dir: "/repo/.git" });
    expect(invoke).toHaveBeenCalledWith("cmd_manvi_steward_set_repo", { repoPath: "/repo", overridePolicy: null });
    expect(get(store.manviSteward).repo_common_dir).toBe("/repo/.git");
  });

  it("keeps the current status when the host answers nothing usable", async () => {
    invoke.mockResolvedValueOnce(status());
    await store.saveManviStewardRepoOverride("/repo", null);
    invoke.mockResolvedValueOnce({});
    await expect(store.saveManviStewardRepoOverride("/repo", null)).resolves.toMatchObject({ repo_common_dir: "/repo/.git" });
  });

  it("runs the steward for one repository", async () => {
    invoke.mockResolvedValueOnce(status());
    await expect(store.runManviStewardNow("/repo")).resolves.toMatchObject({ repo_common_dir: "/repo/.git" });
    expect(invoke).toHaveBeenCalledWith("cmd_manvi_steward_run_now", { repoPath: "/repo" });
  });

  it("does nothing outside the app", async () => {
    isTauri.mockReturnValue(false);
    await expect(store.saveManviStewardRepoOverride("/repo", null)).resolves.toBe(store.EMPTY_MANVI_STEWARD_STATUS);
    await expect(store.runManviStewardNow("/repo")).resolves.toBe(store.EMPTY_MANVI_STEWARD_STATUS);
    expect(invoke).not.toHaveBeenCalled();
  });
});
