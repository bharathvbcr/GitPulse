// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { TOUR_STEPS } from "./productTour";
import { getTourChapters, powerTips, TOUR_CHAPTERS, workspaceSurfaces } from "./productTourContent";

describe("product tour content", () => {
  it("lists one chapter per tour step, in step order", () => {
    const chapters = getTourChapters();
    expect(chapters.map((chapter) => chapter.id)).toEqual([...TOUR_STEPS]);
    expect(chapters[0]).toBe(TOUR_CHAPTERS[TOUR_STEPS[0]]);
  });

  it("spells workspace-surface shortcuts for the reader's platform", () => {
    const mac = workspaceSurfaces("macos");
    expect(mac.map((card) => card.id)).toEqual(["fleet", "agents", "dock"]);
    expect(mac[0].shortcut).toBe("⌘⇧F");
    const windows = workspaceSurfaces("windows");
    expect(windows.map((card) => card.id)).toEqual(["fleet", "agents", "dock"]);
    for (const card of windows) expect(card.shortcut, card.id).not.toMatch(/[⌘⇧⌥⌃]/);
  });

  it("spells power-tip keys for the reader's platform", () => {
    const mac = powerTips("macos");
    expect(mac.map((tip) => tip.id)).toEqual(["palette", "nav-chords", "undo", "appearance"]);
    expect(mac[0].keys).toBe("⌘K");
    const linux = powerTips("linux");
    expect(linux[0].keys).not.toContain("⌘");
    expect(linux[1].keys).toContain("Ctrl+Shift+1–4");
  });
});
