// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { nativeAccelerators } from "../keyboard/nativeAccelerators";
import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  classifyShortcut,
  menuItemOrDirect,
  offMacMenuChord,
  offMacMenuKey,
  resolveRepoTabCycleDirection,
  resolveRepoTabJumpDigit,
  shouldSkipWebviewShortcut,
  type ShortcutKeyState,
} from "./webviewShortcuts";
import { keymapStore } from "../stores/keymapStore";

function key(overrides: Partial<ShortcutKeyState> = {}): ShortcutKeyState {
  return {
    key: "",
    code: "",
    ctrlKey: false,
    altKey: false,
    metaKey: false,
    shiftKey: false,
    ...overrides,
  };
}

describe("classifyShortcut", () => {
  it("recognizes the close-tab chord on both Cmd and Ctrl variants", () => {
    expect(classifyShortcut(key({ key: "w", metaKey: true, shiftKey: true }))).toBe(
      "closeActiveTab",
    );
    expect(classifyShortcut(key({ key: "W", ctrlKey: true, shiftKey: true }))).toBe(
      "closeActiveTab",
    );
  });

  it("recognizes Ctrl+Tab cycling with and without Shift", () => {
    expect(classifyShortcut(key({ key: "Tab", code: "Tab", ctrlKey: true }))).toBe(
      "cycleTabs",
    );
    expect(
      classifyShortcut(key({ key: "Tab", code: "Tab", ctrlKey: true, shiftKey: true })),
    ).toBe("cycleTabs");
  });

  it("recognizes the host's command key plus a digit as a repository-tab jump", () => {
    // Command on macOS, Control elsewhere; no alias, because Control+digit on
    // macOS belongs to the terminal.
    expect(
      classifyShortcut(key({ key: "3", code: "Digit3", metaKey: true }), true),
    ).toBe("jumpToTab");
    expect(
      classifyShortcut(key({ key: "3", code: "Digit3", ctrlKey: true }), false),
    ).toBe("jumpToTab");
    expect(classifyShortcut(key({ key: "3", code: "Digit3", ctrlKey: true }), true)).toBeNull();
    expect(classifyShortcut(key({ key: "3", code: "Digit3", metaKey: true }), false)).toBeNull();
  });

  it("does not take the view chords or the old Ctrl+Alt jump for a tab jump", () => {
    // ⌥⌘digit on macOS, Ctrl+Shift+digit elsewhere select views.
    expect(
      classifyShortcut(key({ key: "3", code: "Digit3", metaKey: true, altKey: true }), true),
    ).toBeNull();
    expect(
      classifyShortcut(key({ key: "#", code: "Digit3", ctrlKey: true, shiftKey: true }), false),
    ).toBeNull();
    // Ctrl+Alt is AltGr on many layouts and no longer a chord at all.
    expect(
      classifyShortcut(key({ key: "3", code: "Digit3", ctrlKey: true, altKey: true }), false),
    ).toBeNull();
    // Digit zero is zoom reset, not a jump.
    expect(classifyShortcut(key({ key: "0", code: "Digit0", metaKey: true }), true)).toBe("zoom");
  });

  it("recognizes the new/open-repo chord (Cmd/Ctrl+T)", () => {
    expect(classifyShortcut(key({ key: "t", metaKey: true }))).toBe("openRepo");
    expect(classifyShortcut(key({ key: "t", ctrlKey: true }))).toBe("openRepo");
  });

  it("rejects near-misses for every family", () => {
    // Shift+T is not openRepo.
    expect(classifyShortcut(key({ key: "T", metaKey: true, shiftKey: true }))).toBeNull();
    // Alt+Tab without Ctrl is not cycleTabs; plain Tab neither.
    expect(classifyShortcut(key({ key: "Tab", code: "Tab", altKey: true }))).toBeNull();
    expect(classifyShortcut(key({ key: "Tab", code: "Tab" }))).toBeNull();
    // Ctrl+Alt+letter is not a jump.
    expect(
      classifyShortcut(key({ key: "a", code: "KeyA", ctrlKey: true, altKey: true })),
    ).toBeNull();
    // Plain keys are nothing.
    expect(classifyShortcut(key({ key: "w" }))).toBeNull();
  });
});

describe("offMacMenuChord", () => {
  it("answers Ctrl+O, Ctrl+F and Ctrl+R off macOS, where the menu does not bind them", () => {
    expect(offMacMenuChord(key({ key: "o", ctrlKey: true }), false)).toBe("open");
    expect(offMacMenuChord(key({ key: "f", ctrlKey: true }), false)).toBe("focus-filter");
    // Caps Lock reports the capital.
    expect(offMacMenuChord(key({ key: "R", ctrlKey: true }), false)).toBe("refresh");
    for (const value of ["o", "f", "r"]) {
      expect(shouldSkipWebviewShortcut(key({ key: value, ctrlKey: true }), true, false)).toBe(false);
    }
  });

  it("reads the key's position on a layout that types no Latin letter there", () => {
    expect(offMacMenuChord(key({ key: "щ", code: "KeyO", ctrlKey: true }), false)).toBe("open");
    expect(offMacMenuChord(key({ key: "а", code: "KeyF", ctrlKey: true }), false)).toBe("focus-filter");
    expect(offMacMenuChord(key({ key: "К", code: "KeyR", ctrlKey: true }), false)).toBe("refresh");
    // Dvorak types "p" on the R key: the letter decides.
    expect(offMacMenuChord(key({ key: "p", code: "KeyR", ctrlKey: true }), false)).toBeNull();
  });

  it("leaves them alone on macOS, where the menu owns ⌘ and the shell owns Control", () => {
    for (const value of ["o", "f", "r"]) {
      expect(offMacMenuChord(key({ key: value, metaKey: true }), true)).toBeNull();
      expect(offMacMenuChord(key({ key: value, ctrlKey: true }), true)).toBeNull();
    }
  });

  it("takes no other modifier and no other key", () => {
    for (const extra of [{ shiftKey: true }, { altKey: true }, { metaKey: true }]) {
      expect(offMacMenuChord(key({ key: "r", ctrlKey: true, ...extra }), false)).toBeNull();
    }
    expect(offMacMenuChord(key({ key: "r" }), false)).toBeNull();
    expect(offMacMenuChord(key({ key: "e", ctrlKey: true }), false)).toBeNull();
  });
});

describe("offMacMenuKey", () => {
  afterEach(() => keymapStore.resetToDefaults());

  it("keeps naming the keys WebView2 acts on after their action moved or was unbound", () => {
    keymapStore.rebindAction("global", "git.refresh", "F5");
    keymapStore.unbindAction("global", "repo.open");
    for (const [value, item] of [["r", "refresh"], ["o", "open"], ["f", "focus-filter"]] as const) {
      expect(offMacMenuKey(key({ key: value, ctrlKey: true }), false)).toBe(item);
      expect(offMacMenuKey(key({ key: value, ctrlKey: true }), true)).toBeNull();
      expect(offMacMenuKey(key({ key: value, ctrlKey: true, shiftKey: true }), false)).toBeNull();
    }
    expect(offMacMenuChord(key({ key: "r", ctrlKey: true }), false)).toBeNull();
    expect(offMacMenuChord(key({ key: "f", ctrlKey: true }), false)).toBe("focus-filter");
  });

  it("is what App's key handler suppresses, while only a default chord runs the item", () => {
    const app = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    const handler = app.slice(
      app.indexOf("const handleGlobalKeydown"),
      app.indexOf('window.addEventListener("keydown", handleGlobalKeydown)'),
    );
    expect(handler).toContain("const menuChord = isTauri() ? offMacMenuKey(e, macos) : null;");
    const fallback = handler.slice(handler.indexOf("if (menuChord && !e.defaultPrevented) {"));
    const prevented = fallback.indexOf("e.preventDefault();");
    const gated = fallback.indexOf("if (isImeComposition(e) || !offMacMenuChord(e, macos)) return;");
    expect(prevented).toBeGreaterThan(-1);
    expect(gated).toBeGreaterThan(prevented);
    expect(fallback.indexOf("runMenuItem(")).toBeGreaterThan(gated);
    // A disabled native item lets the key through to the page.
    expect(handler).toMatch(/if \(shouldSkipWebviewShortcut\(e, isTauri\(\)\)\) \{[^}]*if \(menuChord\) e\.preventDefault\(\);\s*return;/);
  });
});

describe("menuItemOrDirect", () => {
  it("never does the work directly after the native menu's gate refused it", () => {
    const direct = vi.fn(() => true);
    expect(menuItemOrDirect(() => false, true, direct)).toBe(true);
    expect(menuItemOrDirect(() => true, false, direct)).toBe(true);
    expect(direct).not.toHaveBeenCalled();
  });

  it("does the work directly where there is no native menu", () => {
    expect(menuItemOrDirect(() => false, false, () => true)).toBe(true);
    expect(menuItemOrDirect(() => false, false, () => false)).toBe(false);
  });

  it("is the only way App's key actions run a menu item", () => {
    const app = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    const dispatch = app.slice(app.indexOf("const dispatchKeyAction ="), app.indexOf("let runMenuItem:"));
    expect(dispatch).not.toContain("runMenuItem(");
    for (const id of ["toggle-theme", "open", "clone", "reopen-repo-tab", "refresh"]) {
      expect(dispatch).toContain(`return menuOrDirect("${id}", () => {`);
    }
    expect(app).toMatch(/menuItemOrDirect\(\(\) => runMenuItem\([^\n]*, isTauri\(\), direct\);/);
  });
});

describe("shouldSkipWebviewShortcut", () => {
  it("lets the native menu own its new zoom and shortcuts chords exactly once", () => {
    for (const value of ["=", "-", "0", "/"]) {
      for (const modifier of [{ metaKey: true }, { ctrlKey: true }]) {
        const event = key({ key: value, ...modifier });
        expect(shouldSkipWebviewShortcut(event, true, "metaKey" in modifier)).toBe(true);
        expect(shouldSkipWebviewShortcut(event, true, !("metaKey" in modifier))).toBe(false);
        expect(shouldSkipWebviewShortcut(event, false)).toBe(false);
        expect(shouldSkipWebviewShortcut({ ...event, altKey: true }, true, "metaKey" in modifier)).toBe(false);
        expect(shouldSkipWebviewShortcut({ ...event, shiftKey: true }, true, "metaKey" in modifier)).toBe(false);
      }
    }
    // Shift+= is an existing webview alias; the menu binds the unshifted key.
    expect(shouldSkipWebviewShortcut(key({ key: "+", metaKey: true, shiftKey: true }), true)).toBe(false);
    expect(shouldSkipWebviewShortcut(key({ key: "?", shiftKey: true }), true)).toBe(false);
  });
  it("stands down for native-owned chords under Tauri (double-fire guard)", () => {
    expect(
      shouldSkipWebviewShortcut(key({ key: "w", metaKey: true, shiftKey: true }), true, true),
    ).toBe(true);
    expect(
      shouldSkipWebviewShortcut(key({ key: "Tab", code: "Tab", ctrlKey: true }), true),
    ).toBe(true);
    expect(
      shouldSkipWebviewShortcut(
        key({ key: "Tab", code: "Tab", ctrlKey: true, shiftKey: true }),
        true,
      ),
    ).toBe(true);
  });

  it("stands down for the repository-tab digits the native menu binds, on the host's own modifier only", () => {
    const command = (macOS: boolean) =>
      key({ key: "3", code: "Digit3", ...(macOS ? { metaKey: true } : { ctrlKey: true }) });
    expect(shouldSkipWebviewShortcut(command(true), true, true)).toBe(true);
    expect(shouldSkipWebviewShortcut(command(false), true, false)).toBe(true);
    // Plain browser builds have no native menu, so the webview handles it.
    expect(shouldSkipWebviewShortcut(command(true), false, true)).toBe(false);
    // The view chords are native-only too: they never classify as a repo-tab jump,
    // and under Tauri the webview stands down because view.insights is native-owned.
    const viewChord = key({ key: "3", code: "Digit3", metaKey: true, altKey: true });
    expect(classifyShortcut(viewChord, true)).toBe(null);
    expect(shouldSkipWebviewShortcut(viewChord, true, true)).toBe(true);
    expect(shouldSkipWebviewShortcut(viewChord, false, true)).toBe(false);
  });

  it("keeps webview-only families alive under Tauri", () => {
    expect(shouldSkipWebviewShortcut(key({ key: "t", metaKey: true }), true)).toBe(
      false,
    );
  });

  it("does not swallow a webview alias the native menu cannot receive", () => {
    expect(shouldSkipWebviewShortcut(key({ key: "w", ctrlKey: true, shiftKey: true }), true, true)).toBe(false);
    expect(shouldSkipWebviewShortcut(key({ key: "w", metaKey: true, shiftKey: true }), true, false)).toBe(false);
    expect(shouldSkipWebviewShortcut(key({ key: "w", metaKey: true, shiftKey: true, altKey: true }), true, true)).toBe(false);
  });

  it("never skips in plain browser builds", () => {
    expect(
      shouldSkipWebviewShortcut(key({ key: "w", metaKey: true, shiftKey: true }), false),
    ).toBe(false);
    expect(
      shouldSkipWebviewShortcut(key({ key: "Tab", code: "Tab", ctrlKey: true }), false),
    ).toBe(false);
    expect(shouldSkipWebviewShortcut(key({ key: "x", ctrlKey: true }), false)).toBe(
      false,
    );
  });

  describe("dynamic keymapStore override and unbind tracking", () => {
    afterEach(() => {
      keymapStore.resetToDefaults();
    });

    it("stands down for a custom rebound chord under Tauri and releases the old default", () => {
      keymapStore.rebindAction("global", "repo.close_tab", "CmdOrCtrl+Alt+W");
      const oldDefault = key({ key: "w", metaKey: true, shiftKey: true });
      const customChord = key({ key: "w", metaKey: true, altKey: true });

      expect(shouldSkipWebviewShortcut(oldDefault, true, true)).toBe(false);
      expect(classifyShortcut(oldDefault, true)).toBe(null);
      expect(shouldSkipWebviewShortcut(customChord, true, true)).toBe(true);
      expect(classifyShortcut(customChord, true)).toBe("closeActiveTab");
      // Browser builds still never skip.
      expect(shouldSkipWebviewShortcut(customChord, false, true)).toBe(false);
    });

    it("stops standing down when a native menu action is explicitly unbound", () => {
      keymapStore.unbindAction("global", "repo.close_tab");
      const oldDefault = key({ key: "w", metaKey: true, shiftKey: true });
      expect(shouldSkipWebviewShortcut(oldDefault, true, true)).toBe(false);
      expect(classifyShortcut(oldDefault, true)).toBe(null);
    });

    it("resolves custom repo tab jump and cycle overrides dynamically", () => {
      keymapStore.rebindAction("global", "repo.tab_3", "CmdOrCtrl+Alt+9");
      keymapStore.rebindAction("global", "repo.next_tab", "Alt+PageDown");
      keymapStore.rebindAction("global", "repo.prev_tab", "Alt+PageUp");

      const oldDigit3 = key({ key: "3", code: "Digit3", metaKey: true });
      const newDigit3 = key({ key: "9", code: "Digit9", metaKey: true, altKey: true });
      expect(resolveRepoTabJumpDigit(oldDigit3, true)).toBe(null);
      expect(shouldSkipWebviewShortcut(oldDigit3, true, true)).toBe(false);
      expect(resolveRepoTabJumpDigit(newDigit3, true)).toBe(3);
      expect(shouldSkipWebviewShortcut(newDigit3, true, true)).toBe(true);

      const nextEv = key({ key: "PageDown", code: "PageDown", altKey: true });
      const prevEv = key({ key: "PageUp", code: "PageUp", altKey: true });
      expect(resolveRepoTabCycleDirection(nextEv, true)).toBe(1);
      expect(resolveRepoTabCycleDirection(prevEv, true)).toBe(-1);
      // These keys work while typing, so the menu takes no chord without Cmd or Ctrl.
      // The webview has to answer this one, or nothing would.
      expect(shouldSkipWebviewShortcut(nextEv, true, true)).toBe(false);
      keymapStore.rebindAction("global", "repo.next_tab", "CmdOrCtrl+Alt+PageDown");
      expect(shouldSkipWebviewShortcut(key({ key: "PageDown", code: "PageDown", altKey: true, metaKey: true }), true, true)).toBe(true);
    });

    it("runs the action that took a freed chord, whichever side answers the key", () => {
      keymapStore.unbindAction("global", "repo.close_tab");
      keymapStore.rebindAction("global", "git.fetch", "CmdOrCtrl+Shift+W");
      const sent = nativeAccelerators(keymapStore.getState().keys.global, "macos");
      expect(sent["close-tab"]).toBe("unbind");
      expect(sent["fetch"]).toMatch(/Shift.*W$/);
      expect(shouldSkipWebviewShortcut(key({ key: "w", metaKey: true, shiftKey: true }), true, true)).toBe(true);
    });

    it("stands down only for the chord the menu item holds when an action has two", () => {
      const keys = structuredClone(keymapStore.getState().keys);
      keys.global["CmdOrCtrl+Alt+F"] = "fleet.open";
      keys.global["CmdOrCtrl+Alt+/"] = "shortcuts.open";
      keymapStore.applyKeys(keys);
      for (const macOS of [true, false]) {
        const primary = macOS ? { metaKey: true } : { ctrlKey: true };
        const skip = (over: Partial<ShortcutKeyState>) =>
          shouldSkipWebviewShortcut(key({ ...primary, ...over }), true, macOS);
        expect(nativeAccelerators(keys.global, macOS ? "macos" : "linux").fleet).toMatch(/Alt.*F$/);
        expect(skip({ key: "f", code: "KeyF", altKey: true })).toBe(true);
        expect(skip({ key: "F", code: "KeyF", shiftKey: true })).toBe(false);
        // The Help item keeps its fixed chord; the menu knows nothing of the other.
        expect(skip({ key: "/", code: "Slash" })).toBe(true);
        expect(skip({ key: "/", code: "Slash", altKey: true })).toBe(false);
      }
    });

    it("resolves an action's alias in a hand-written file like the store does", () => {
      const keys = structuredClone(keymapStore.getState().keys);
      keys.global["CmdOrCtrl+Shift+F"] = "fleet";
      delete keys.global["CmdOrCtrl+Shift+A"];
      keys.global["CmdOrCtrl+Alt+A"] = "agents";
      keymapStore.applyKeys(keys);
      const sent = nativeAccelerators(keys.global, "linux");
      // Fleet is at its default, so the menu keeps it; Agents moved.
      expect(sent.fleet).toBeUndefined();
      expect(sent.agents).toBe("Ctrl+Alt+A");
      expect(shouldSkipWebviewShortcut(key({ key: "F", ctrlKey: true, shiftKey: true }), true, false)).toBe(true);
    });

    it("sends the menu a real key for a chord on the plus key", () => {
      expect(nativeAccelerators({ "CmdOrCtrl+Alt+=": "zoom.in" }, "linux")["zoom-in"]).toBe("Ctrl+Alt+Equal");
    });

    it("retires off-macOS default fallback chords when repo.open or git.refresh is rebound", () => {
      expect(offMacMenuChord(key({ key: "o", code: "KeyO", ctrlKey: true }), false)).toBe("open");
      expect(offMacMenuChord(key({ key: "r", code: "KeyR", ctrlKey: true }), false)).toBe("refresh");

      keymapStore.rebindAction("global", "repo.open", "Ctrl+Alt+O");
      keymapStore.unbindAction("global", "git.refresh");

      expect(offMacMenuChord(key({ key: "o", code: "KeyO", ctrlKey: true }), false)).toBe(null);
      expect(offMacMenuChord(key({ key: "r", code: "KeyR", ctrlKey: true }), false)).toBe(null);
      // Rebound repo.open is synced to the native menu, so webview stands down for it under Tauri.
      expect(
        shouldSkipWebviewShortcut(key({ key: "o", code: "KeyO", ctrlKey: true, altKey: true }), true, false),
      ).toBe(true);
    });
  });
});
