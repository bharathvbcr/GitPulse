// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const invokeMock = vi.fn();
vi.mock("../../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import { listCustomLaunchers, type CustomLauncherProfile } from "../../settings/platformOps";
import { formatError } from "../../ui/formatError";
import CustomLaunchersEditor from "./CustomLaunchersEditor.svelte";

const source = readFileSync("src/lib/components/settings/CustomLaunchersEditor.svelte", "utf8");

describe("CustomLaunchersEditor", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("guards automatic loading with !error and does not duplicate load() in onMount", () => {
    expect(source).toMatch(/\$effect\(\(\)\s*=>\s*\{[\s\S]*?if\s*\(active\s*&&\s*!loaded\s*&&\s*!loading\s*&&\s*!error\)\s*void\s+load\(\);/);
    expect(source).not.toContain("onMount(");
  });

  it("renders an explicit loading indicator and suppresses empty-list copy while loading or errored", () => {
    expect(source).toContain('data-testid="custom-launchers-loading"');
    expect(source).toContain("Loading custom CLI launchers");
    expect(source).toMatch(/\{#if loading\}[\s\S]*?\{:else if profiles\.length > 0\}[\s\S]*?\{:else if !error\}[\s\S]*?No custom CLI launchers configured\./);

    const { body } = render(CustomLaunchersEditor, { props: { active: false } });
    expect(body).toContain('data-testid="custom-launchers-editor"');
    expect(body).toContain('data-testid="custom-launchers-reload-btn"');
    expect(body).toContain("No custom CLI launchers configured.");
    expect(body).not.toContain('role="alert"');
  });

  it("invokes IPC once on rejection, keeps alert state, and succeeds on manual Reload", async () => {
    const profile: CustomLauncherProfile = {
      id: "opencode",
      label: "OpenCode",
      binary: "opencode",
      args: ["--stdio"],
      env: {},
      mode: "acp",
      ready_pattern: null,
    };

    invokeMock
      .mockRejectedValueOnce(new Error("tools.json unreadable"))
      .mockResolvedValueOnce([profile]);

    // Mirror the exact reactive state and $effect guard in CustomLaunchersEditor.svelte.
    let active = true;
    let loaded = false;
    let loading = false;
    let error: string | null = null;
    let profiles: CustomLauncherProfile[] = [];

    async function load() {
      loading = true;
      error = null;
      try {
        profiles = await listCustomLaunchers();
        loaded = true;
      } catch (err) {
        error = formatError(err);
      } finally {
        loading = false;
      }
    }

    function runEffect() {
      if (active && !loaded && !loading && !error) void load();
    }

    // Initial activation triggers exactly one IPC call.
    runEffect();
    await vi.waitFor(() => expect(loading).toBe(false));
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_custom_launchers_list");
    expect(error).toContain("tools.json unreadable");
    expect(loaded).toBe(false);

    // Subsequent $effect re-runs (after loading resets to false) must NOT retry.
    runEffect();
    runEffect();
    expect(invokeMock).toHaveBeenCalledTimes(1);
    expect(error).toContain("tools.json unreadable");

    // Manual Reload invokes load() directly and recovers.
    await load();
    expect(invokeMock).toHaveBeenCalledTimes(2);
    expect(error).toBeNull();
    expect(loaded).toBe(true);
    expect(profiles).toEqual([profile]);
  });
});
