// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { readable } from "svelte/store";
import RemoteOpCancelPill from "./RemoteOpCancelPill.svelte";
import StatusBar from "./StatusBar.svelte";

const state = vi.hoisted(() => ({ path: "/r/a" as string | null, activity: {} as Record<string, string[]> }));

vi.mock("../stores/repoStore", async (importOriginal) => {
  const real = await importOriginal<typeof import("../stores/repoStore")>();
  return {
    ...real,
    currentRepoPath: {
      subscribe: (run: (value: string | null) => void) => readable(state.path).subscribe(run),
    },
    repoStore: {
      ...real.repoStore,
      mutationActivity: {
        subscribe: (run: (value: Record<string, string[]>) => void) => readable(state.activity).subscribe(run),
      },
    },
  };
});

const pill = () => render(RemoteOpCancelPill).body;

describe("RemoteOpCancelPill", () => {
  beforeEach(() => {
    state.path = "/r/a";
    state.activity = {};
  });

  it.each([
    ["fetch", "Fetching…"],
    ["pull", "Pulling…"],
    ["pull-rebase", "Pulling (rebase)…"],
    ["push", "Pushing…"],
    ["push-force", "Force pushing…"],
  ])("names a running %s and offers to stop it", (kind, label) => {
    state.activity = { "/r/a": ["commit", kind] };
    expect(pill()).toContain(label);
    expect(pill()).toContain("Stop");
  });

  it("is absent for a local command, another repository's fetch, and no repository", () => {
    state.activity = { "/r/a": ["commit"], "/r/b": ["fetch"] };
    expect(pill()).not.toContain("remote-op-status");
    state.path = null;
    expect(pill()).not.toContain("remote-op-status");
  });

  it("is on the status bar", () => {
    state.activity = { "/r/a": ["fetch"] };
    expect(render(StatusBar).body).toContain('data-testid="remote-op-status"');
  });
});
