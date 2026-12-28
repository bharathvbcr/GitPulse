// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const status = vi.fn();
vi.mock("../stores/modalStore", () => ({ askConfirm: vi.fn() }));
vi.mock("./client", () => ({ maviClient: { manviStatus: () => status() } }));

const { MANVI_MODES, confirmManviStart, isManviMode, manviThreadQuestion } = await import("./manviThread");

const cloud = { provider: "anthropic_api", model: "some-model" };
const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");

describe("a Manvi thread", () => {
  beforeEach(() => status.mockReset());

  it("is started only after its provider and model were shown and agreed to", async () => {
    status.mockResolvedValue({ enabled: true, ready: true, reason: null, target: cloud });
    const asked = vi.fn().mockResolvedValue(true);
    expect(await confirmManviStart(asked)).toEqual(cloud);
    expect(asked.mock.calls[0]![0].message).toContain("some-model through the Anthropic API");
    expect(asked.mock.calls[0]![0].message).toContain("billed to your account");
    expect(await confirmManviStart(vi.fn().mockResolvedValue(false))).toBeNull();
    expect(manviThreadQuestion({ provider: "loopback", model: "m" }).message).not.toContain("billed");
  });

  it("asks nothing when it is off or Manvi can't run one, and says why", async () => {
    const asked = vi.fn();
    status.mockResolvedValue({ enabled: false, ready: false, reason: null, target: null });
    await expect(confirmManviStart(asked)).rejects.toThrow("Manvi-run threads are off");
    status.mockResolvedValue({ enabled: true, ready: false, reason: "Update Manvi.", target: cloud });
    await expect(confirmManviStart(asked)).rejects.toThrow("Update Manvi.");
    expect(asked).not.toHaveBeenCalled();
  });

  it("offers only modes the host takes for it", () => {
    const host = read("../../../src-tauri/src/mavi/manvi.rs");
    const watched = /const WATCHED_MODES: \[&str; \d+\] = \[([^\]]*)\]/.exec(host)![1];
    for (const mode of MANVI_MODES) expect(watched).toContain(`"${mode}"`);
    for (const mode of ["auto_review", "preapproved", "bypass"]) {
      expect(watched).not.toContain(mode);
      expect(isManviMode(mode)).toBe(false);
    }
  });

  it("is in the new-thread form only with the setting on, and disabled with the reason", () => {
    const form = read("../components/mavi/MaviNewThread.svelte");
    expect(form).toMatch(/\{#if manvi\?\.enabled\}\s*\{@render agentChoice\("manvi"/);
    expect(form).toContain('(agent !== "manvi" || !!manvi?.ready)');
    // The answer is asked for before a worktree is made or an agent started.
    const start = form.slice(form.indexOf("async function start()"));
    const asks = start.indexOf("confirmManviStart()");
    expect(asks).toBeGreaterThan(0);
    // The first worktree is the Antigravity branch's, which returns before this.
    expect(asks).toBeLessThan(start.indexOf("createWorktree(", start.indexOf("let repoPath = startedRepo;\n      if (chosen.local")));
    expect(asks).toBeLessThan(start.indexOf("maviStore.create("));
  });
});
