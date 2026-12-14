import { describe, expect, it } from "vitest";
import {
  isShortcutAllowedInWindow,
  MAIN_WINDOW_SHORTCUTS,
  POPOUT_WINDOW_SHORTCUTS,
} from "./windowShortcuts";

describe("windowShortcuts main vs popout isolation", () => {
  it("allows window-local zoom and find shortcuts in popout windows", () => {
    for (const id of ["zoom.in", "zoom.out", "zoom.reset", "search.find"]) {
      expect(isShortcutAllowedInWindow(id, "popout")).toBe(true);
      expect(isShortcutAllowedInWindow(id, "main")).toBe(true);
    }
  });

  it("blocks main-only overlays and surface switches in popout windows", () => {
    const mainOnly = [
      "palette.open",
      "shortcuts.open",
      "settings.open",
      "dock.toggle",
      "zen.toggle",
      "surface.fleet",
      "surface.agents",
      "view.work",
      "view.code",
      "view.history",
      "view.insights",
      "view.mavi",
    ];
    for (const id of mainOnly) {
      expect(isShortcutAllowedInWindow(id, "popout")).toBe(false);
      expect(isShortcutAllowedInWindow(id, "main")).toBe(true);
    }
    expect(POPOUT_WINDOW_SHORTCUTS.size).toBeLessThan(MAIN_WINDOW_SHORTCUTS.size);
  });
});
