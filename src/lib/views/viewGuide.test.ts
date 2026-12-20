// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { REGISTERED_VIEWS, sectionsFor } from "./viewRegistry";
import { sectionForChord } from "./viewShortcuts";
import { sectionFeatureId } from "../features/catalog";
import { sectionOff } from "../features/clamp";
import {
  destinationGuide,
  parseTipGuideKey,
  tipGuideDescId,
  tipGuideKey,
} from "./viewGuide";

describe("destination guides", () => {
  it("resolves every registered view and section", () => {
    for (const view of REGISTERED_VIEWS) {
      const page = destinationGuide(tipGuideKey(view.id));
      expect(page, view.id).not.toBeNull();
      expect(page?.title).toBe(view.label);
      expect(page?.summary.length ?? 0).toBeGreaterThan(view.label.length);
      expect(page?.summary).not.toBe(view.label);
      expect(page?.chips.map((chip) => chip.id)).toEqual(
        sectionsFor(view.id).map((section) => section.id),
      );
      expect(page?.chips.every((chip) => !chip.active)).toBe(true);

      for (const section of sectionsFor(view.id)) {
        const lens = destinationGuide(tipGuideKey(view.id, section.id));
        expect(lens, `${view.id}:${section.id}`).not.toBeNull();
        expect(lens?.title).toBe(section.label);
        expect(lens?.summary.length ?? 0).toBeGreaterThan(section.label.length);
        expect(lens?.summary).not.toBe(section.label);
        expect(lens?.chips.some((chip) => chip.id === section.id && chip.active)).toBe(
          true,
        );
      }
    }
  });

  it("returns null for keys this build does not offer", () => {
    expect(destinationGuide("")).toBeNull();
    expect(destinationGuide("fleet")).toBeNull();
    expect(destinationGuide("agents")).toBeNull();
    expect(destinationGuide("work:missing")).toBeNull();
    expect(destinationGuide("work:")).toBeNull();
  });

  it("parses view and section keys the tabs actually write", () => {
    expect(parseTipGuideKey("history")).toEqual({ view: "history", section: null });
    expect(parseTipGuideKey("history:diff")).toEqual({
      view: "history",
      section: "diff",
    });
    expect(tipGuideKey("work", "remote")).toBe("work:remote");
    expect(tipGuideDescId("work:remote")).toBe("gitpulse-view-guide-work-remote");
  });

  it("keeps Work's F10 and Code's digit chord on the view cards", () => {
    expect(destinationGuide("work")?.shortcut).toBe("F10");
    expect(destinationGuide("code")?.shortcut).toBe("⌥⌘1");
    // Windows and Linux bind Ctrl+Shift, not a translation of the macOS chord.
    expect(destinationGuide("code", "windows")?.shortcut).toBe("Ctrl+Shift+1");
    expect(destinationGuide("work", "linux")?.shortcut).toBe("F10");
    expect(destinationGuide("work:overview", "macos", { activeView: "work" })?.shortcut).toBe("⌥1");
    expect(destinationGuide("work:remote", "macos", { activeView: "work" })?.shortcut).toBe("⌥2");
    // Resolve folded into Policy, so it has no card and no chord of its own.
    expect(destinationGuide("work:resolve")).toBeNull();
  });

  it("advertises a section's ⌥ digit only while its view is the open one", () => {
    // ⌥N selects the Nth section of whichever view is open. The header flyout
    // shows the cards of a view that is not open, where ⌥2 would select the
    // open view's second section instead of the one on the card.
    expect(destinationGuide("work:remote", "macos", { activeView: "history" })?.shortcut).toBeNull();
    // An unknown open view is not a licence to print it.
    expect(destinationGuide("work:remote")?.shortcut).toBeNull();
    expect(destinationGuide("work:remote", "macos", { activeView: "work" })?.shortcut).toBe("⌥2");
    // A view's own chord is global, so it stays whatever is open.
    expect(destinationGuide("code", "macos", { activeView: "history" })?.shortcut).toBe("⌥⌘1");
  });

  it("prints only a chord that selects the card's own section, whatever is turned off", () => {
    // Oracle: the key handler. A turned-off section takes its digit with it,
    // so the card must count the way `sectionForChord` counts, not by
    // position in the registry.
    let exercised = 0;
    for (const view of REGISTERED_VIEWS) {
      const all = sectionsFor(view.id);
      const offs: string[][] = [[]];
      for (const section of all) {
        const disabled = [sectionFeatureId(view.id, section.id)];
        if (sectionOff(view.id, section.id, disabled)) offs.push(disabled);
      }
      for (const disabled of offs) {
        for (const section of all) {
          const shortcut = destinationGuide(tipGuideKey(view.id, section.id), "macos", {
            activeView: view.id,
            disabled,
          })?.shortcut;
          const off = sectionOff(view.id, section.id, disabled);
          if (off) {
            expect(shortcut, `${view.id}:${section.id} off`).toBeNull();
            continue;
          }
          if (shortcut === null || shortcut === undefined) {
            // Only past the ninth digit is there no chord to print.
            const on = all.filter((entry) => !sectionOff(view.id, entry.id, disabled));
            expect(on.findIndex((entry) => entry.id === section.id), `${view.id}:${section.id}`).toBeGreaterThanOrEqual(9);
            continue;
          }
          const digit = /(\d+)$/.exec(shortcut)?.[1];
          const chosen = sectionForChord(
            view.id,
            { alt: true, ctrl: false, meta: false, shift: false, code: `Digit${digit}` },
            disabled,
          );
          expect(chosen?.id, `${view.id}:${section.id} with ${disabled.join(",") || "nothing"} off`).toBe(section.id);
          if (disabled.length > 0) exercised += 1;
        }
      }
    }
    // The control: at least one turned-off section moved another's digit.
    expect(exercised).toBeGreaterThan(0);
  });

  it("maps the sections the header lists, not every registered one", () => {
    const view = REGISTERED_VIEWS.find((entry) => sectionsFor(entry.id).length >= 3)!;
    const [landing, hidden, other] = sectionsFor(view.id);
    const chips = (context: Parameters<typeof destinationGuide>[2]) =>
      destinationGuide(tipGuideKey(view.id, other.id), "macos", context)?.chips.map((chip) => chip.id);
    // Hidden in Settings → Views: off the map.
    expect(chips({ hiddenSections: [`${view.id}:${hidden.id}`] })).not.toContain(hidden.id);
    // The control: with nothing hidden it is on the map.
    expect(chips({})).toContain(hidden.id);
    // The card's own section is always on its map, even when hidden.
    expect(chips({ hiddenSections: [`${view.id}:${other.id}`] })).toContain(other.id);
    expect(chips({})?.[0]).toBe(landing.id);
  });
});
