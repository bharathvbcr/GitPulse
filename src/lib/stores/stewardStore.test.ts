// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import {
  EMPTY_MANVI_STEWARD_STATUS,
  manviSteward,
  resetManviStewardForTests,
  runManviStewardNow,
  saveManviStewardRepoOverride,
} from "./stewardStore";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("../platform", async (importOriginal) => ({ ...(await importOriginal<typeof import("../platform")>()), isTauri: vi.fn(() => true) }));

const status = () => ({ ...structuredClone(EMPTY_MANVI_STEWARD_STATUS), repo_common_dir: "/repo/.git" });

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  vi.mocked(isTauri).mockReturnValue(true);
  resetManviStewardForTests();
});

describe("steward overrides and manual runs", () => {
  // Runs first: the store keeps one subscription for its lifetime, and a failed one must be retried.
  it("subscribes again after a failed subscription, then applies pushed updates", async () => {
    vi.mocked(listen).mockRejectedValueOnce(new Error("no events"));
    let push: (payload: unknown) => void = () => {};
    vi.mocked(listen).mockImplementation(async (_event, handler) => {
      push = (payload) => (handler as (e: { payload: unknown }) => void)({ payload });
      return () => {};
    });
    vi.mocked(invoke).mockResolvedValue(null);
    await runManviStewardNow();
    await new Promise((resolve) => setTimeout(resolve, 0));
    await runManviStewardNow();
    expect(listen).toHaveBeenCalledTimes(2);
    push({ nothing: true });
    expect(get(manviSteward)).toEqual(EMPTY_MANVI_STEWARD_STATUS);
    push(status());
    expect(get(manviSteward).settings).toEqual(status().settings);
  });

  it("saves a repository override and publishes the host's answer", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(status());
    await expect(saveManviStewardRepoOverride("/repo", null)).resolves.toMatchObject({ repo_common_dir: "/repo/.git" });
    expect(invoke).toHaveBeenCalledWith("cmd_manvi_steward_set_repo", { repoPath: "/repo", overridePolicy: null });
    expect(get(manviSteward).repo_common_dir).toBe("/repo/.git");
  });

  it("keeps the current status when the host answers nothing usable", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(status());
    await saveManviStewardRepoOverride("/repo", null);
    vi.mocked(invoke).mockResolvedValueOnce({});
    await expect(saveManviStewardRepoOverride("/repo", null)).resolves.toMatchObject({ repo_common_dir: "/repo/.git" });
  });

  it("runs the steward for one repository", async () => {
    vi.mocked(invoke).mockResolvedValueOnce(status());
    await expect(runManviStewardNow("/repo")).resolves.toMatchObject({ repo_common_dir: "/repo/.git" });
    expect(invoke).toHaveBeenCalledWith("cmd_manvi_steward_run_now", { repoPath: "/repo" });
  });

  it("does nothing outside the app", async () => {
    vi.mocked(isTauri).mockReturnValue(false);
    await expect(saveManviStewardRepoOverride("/repo", null)).resolves.toBe(EMPTY_MANVI_STEWARD_STATUS);
    await expect(runManviStewardNow("/repo")).resolves.toBe(EMPTY_MANVI_STEWARD_STATUS);
    expect(invoke).not.toHaveBeenCalled();
  });
});
