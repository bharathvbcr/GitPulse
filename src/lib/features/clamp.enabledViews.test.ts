// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { enabledViews } from "./clamp";
import { createFeatureStore, type FeaturesView } from "./featureStore";
import { REGISTERED_VIEWS } from "../views/viewRegistry";

const answer = (disabled: string[]): FeaturesView => ({ disabled, managed: [], unreadable: false, error: null, knownBackground: [] });

describe("enabledViews", () => {
  it("lists the views that are on, in the header's order", () => {
    const all = REGISTERED_VIEWS.map((view) => view.id);
    expect(enabledViews([])).toEqual(all);
    expect(enabledViews(["view:history", "view:code"])).toEqual(all.filter((id) => id !== "history" && id !== "code"));
  });

  it("never loses Work, and is not misled by a section or an unknown name", () => {
    expect(enabledViews(REGISTERED_VIEWS.map((view) => `view:${view.id}`))).toEqual(["work"]);
    expect(enabledViews(["section:code:tests", "view:nope"])).toHaveLength(REGISTERED_VIEWS.length);
  });
});

describe("the feature store's queue", () => {
  it("goes on after a save that failed before it was sent", async () => {
    const invoke = vi.fn(async (_command: string, args?: Record<string, unknown>) =>
      answer((args?.disabled as string[] | undefined) ?? []),
    );
    const store = createFeatureStore({ invoke: invoke as never, storage: null });
    await store.load();
    const unreadable = Object.defineProperty([""], 0, {
      get() {
        throw new Error("the list cannot be read");
      },
    });
    const failed = store.save(unreadable);
    const next = store.setFeature("view:code", false);
    await expect(failed).rejects.toThrow("the list cannot be read");
    expect(await next).toBe(true);
    expect(get(store).disabled).toEqual(["view:code"]);
    expect(invoke.mock.calls.map(([command]) => command)).toEqual(["cmd_features", "cmd_features_save"]);
  });
});
