// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { buildSavedProfile, PROFILE_SCHEMA_ID, validateProfileImport } from "./profiles";

afterEach(() => {
  vi.useRealTimers();
  interfaceStore.reset();
});

const imported = (settings: Record<string, unknown>) =>
  validateProfileImport({ schema: PROFILE_SCHEMA_ID, name: "Shared", settings });

describe("the hidden views of an imported profile", () => {
  it("are skipped as a whole when one of them is no view, and say so", () => {
    const result = imported({ hiddenViews: ["insights", "nowhere"] });
    expect(result.ok).toBe(true);
    expect(result.patch.hiddenViews).toBeUndefined();
    expect(result.skippedFields).toEqual(["hiddenViews"]);
  });

  it("are taken when each is a view, one that is named twice included", () => {
    const result = imported({ hiddenViews: ["insights", "insights"] });
    expect(result.patch.hiddenViews).toEqual(["insights"]);
    expect(result.skippedFields).toEqual([]);
  });
});

describe("buildSavedProfile", () => {
  it("saves what an import takes back unchanged", () => {
    vi.useFakeTimers({ now: 1_700_000_000_000 });
    interfaceStore.setSidebarSide("right");
    const saved = buildSavedProfile(get(interfaceStore), "mine", "  Desk  ", ["view:mavi"]);
    expect(saved).toMatchObject({
      id: "mine",
      name: "Desk",
      schema: PROFILE_SCHEMA_ID,
      createdAt: 1_700_000_000_000,
    });
    const back = validateProfileImport({ schema: saved.schema, name: saved.name, settings: saved.payload });
    expect(back.ok).toBe(true);
    expect(back.skippedFields).toEqual([]);
    expect(back.patch.sidebarSide).toBe("right");
    expect(back.disabledFeatures).toEqual(["view:mavi"]);
  });

  it("gives a profile without a name one, and turns nothing off by itself", () => {
    const saved = buildSavedProfile(get(interfaceStore), "x", "   ");
    expect(saved.name).toBe("Custom Profile");
    expect((saved.payload as Record<string, unknown>).disabledFeatures).toEqual([]);
  });
});
