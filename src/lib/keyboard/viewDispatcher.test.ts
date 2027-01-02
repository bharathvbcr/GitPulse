// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  dispatchViewShortcutEvent,
  registerViewScope,
  resetViewScopesForTests,
} from "./viewDispatcher";
import {
  DEFAULT_KEYS,
  eventToChord,
  eventToConfigChord,
  keymapStore,
  keysAsLoaded,
  type UserKeysConfig,
} from "../stores/keymapStore";
import { UNIFIED_ACTION_CATALOG } from "./keymap";

interface MockElOptions {
  tagName?: string;
  isContentEditable?: boolean;
  matchesClosest?: string[];
  containsTarget?: boolean;
}

function mockElement(opts: MockElOptions = {}): Element {
  const matches = new Set(opts.matchesClosest ?? []);
  return {
    tagName: opts.tagName ?? "DIV",
    isContentEditable: opts.isContentEditable ?? false,
    closest(selector: string) {
      for (const s of matches) {
        if (selector.includes(s)) return this;
      }
      return null;
    },
    contains() {
      return opts.containsTarget ?? true;
    },
  } as unknown as Element;
}

function mockDocument(opts: { modalOpen?: boolean; activeElement?: Element | null; body?: Element } = {}): Document {
  const body = opts.body ?? mockElement({ tagName: "BODY" });
  return {
    body,
    activeElement: opts.activeElement ?? body,
    querySelector(selector: string) {
      if (opts.modalOpen && (selector.includes("aria-modal") || selector.includes("dialog"))) {
        return mockElement({ tagName: "DIV" });
      }
      return null;
    },
  } as unknown as Document;
}

function mockKeyEvent(init: {
  key: string;
  code?: string;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  isComposing?: boolean;
  keyCode?: number;
  defaultPrevented?: boolean;
  target?: EventTarget | null;
}): KeyboardEvent & { prevented: boolean } {
  const event = {
    key: init.key,
    code: init.code,
    metaKey: init.metaKey ?? false,
    ctrlKey: init.ctrlKey ?? false,
    altKey: init.altKey ?? false,
    shiftKey: init.shiftKey ?? false,
    isComposing: init.isComposing ?? false,
    keyCode: init.keyCode ?? 0,
    defaultPrevented: init.defaultPrevented ?? false,
    target: init.target ?? mockElement({ tagName: "DIV" }),
    prevented: false,
    preventDefault() {
      this.prevented = true;
      this.defaultPrevented = true;
    },
  };
  return event as unknown as KeyboardEvent & { prevented: boolean };
}

describe("viewDispatcher", () => {
  afterEach(() => {
    resetViewScopesForTests();
    keymapStore.resetToDefaults();
  });

  it("dispatches all 33 catalogued view actions through registered scopes", () => {
    const viewScopes = new Set(["tasks", "view:code", "view:conflicts", "view:github", "view:mavi"]);
    const viewSpecs = UNIFIED_ACTION_CATALOG.filter((s) => viewScopes.has(s.scope));
    expect(viewSpecs).toHaveLength(33);

    const calls: string[] = [];
    const root = mockElement();
    const doc = mockDocument();

    const byScope = new Map<string, Record<string, () => boolean>>();
    for (const spec of viewSpecs) {
      const bucket = byScope.get(spec.scope) ?? {};
      bucket[spec.id] = () => {
        calls.push(spec.id);
        return true;
      };
      byScope.set(spec.scope, bucket);
    }

    const chordInputs: Record<string, Parameters<typeof mockKeyEvent>[0]> = {
      "code.toggle_explorer": { key: "b", metaKey: true },
      "code.toggle_dashboard": { key: "d", metaKey: true, shiftKey: true },
      "code.split_editor": { key: "\\", metaKey: true },
      "code.reopen_closed_tab": { key: "ˇ", code: "KeyT", altKey: true, shiftKey: true },
      "code.next_group": { key: "˝", code: "KeyG", altKey: true, shiftKey: true },
      "code.toggle_history": { key: "Ó", code: "KeyH", altKey: true, shiftKey: true },
      "code.history_older": { key: "”", code: "BracketLeft", altKey: true, shiftKey: true },
      "code.history_newer": { key: "’", code: "BracketRight", altKey: true, shiftKey: true },
      "code.open_in_editor": { key: "o" },
      "code.find": { key: "f", metaKey: true },
      "code.goto_line": { key: "g", metaKey: true },
      "tasks.toggle_select": { key: "x" },
      "tasks.toggle_select_space": { key: " " },
      "tasks.delete_selected": { key: "Delete" },
      "tasks.quick_enhance": { key: "e" },
      "tasks.nudge_up": { key: "ArrowUp", altKey: true },
      "tasks.nudge_down": { key: "ArrowDown", altKey: true },
      "tasks.move_prev_column": { key: "ArrowLeft" },
      "tasks.move_next_column": { key: "ArrowRight" },
      "tasks.focus_search": { key: "/" },
      "tasks.create": { key: "n" },
      "tasks.focus_quick_add": { key: "a" },
      "tasks.copy_for_agent": { key: "c", metaKey: true, shiftKey: true },
      "tasks.open_selected": { key: "o" },
      "conflicts.save": { key: "s", metaKey: true },
      "conflicts.next": { key: "ArrowDown", altKey: true },
      "conflicts.prev": { key: "ArrowUp", altKey: true },
      "github.focus_filter": { key: "/" },
      "github.next_pr": { key: "j" },
      "github.prev_pr": { key: "k" },
      "mavi.find_in_thread": { key: "f", metaKey: true },
      "mavi.rail_next_thread": { key: "j" },
      "mavi.rail_prev_thread": { key: "k" },
    };

    for (const [scope, handlers] of byScope.entries()) {
      resetViewScopesForTests();
      registerViewScope({
        scope: scope as "tasks" | "view:code" | "view:conflicts" | "view:github" | "view:mavi",
        getRoot: () => root,
        handlers,
      });
      for (const actionId of Object.keys(handlers)) {
        const input = chordInputs[actionId];
        expect(input, `missing test input for ${actionId}`).toBeDefined();
        const ev = mockKeyEvent(input);
        const handled = dispatchViewShortcutEvent(ev, { doc, os: "macos", mac: true });
        expect(handled, `${actionId} should be handled`).toBe(true);
        expect(ev.prevented, `${actionId} should preventDefault`).toBe(true);
      }
    }

    expect(calls).toHaveLength(33);
    expect(new Set(calls).size).toBe(33);
  });

  it("enforces scope priority and falls through when a higher-priority handler returns false", () => {
    const root = mockElement();
    const doc = mockDocument();
    const order: string[] = [];

    registerViewScope({
      scope: "view:code",
      priority: 1,
      getRoot: () => root,
      handlers: {
        "code.find": () => {
          order.push("low");
          return true;
        },
      },
    });
    registerViewScope({
      scope: "view:mavi",
      priority: 10,
      getRoot: () => root,
      handlers: {
        "mavi.find_in_thread": () => {
          order.push("high");
          return true;
        },
      },
    });

    const ev = mockKeyEvent({ key: "f", metaKey: true });
    expect(dispatchViewShortcutEvent(ev, { doc, os: "macos", mac: true })).toBe(true);
    expect(order).toEqual(["high"]);

    // Fallthrough when higher priority declines (returns false)
    resetViewScopesForTests();
    order.length = 0;
    registerViewScope({
      scope: "view:code",
      priority: 1,
      getRoot: () => root,
      handlers: {
        "code.find": () => {
          order.push("fallback");
          return true;
        },
      },
    });
    registerViewScope({
      scope: "view:mavi",
      priority: 10,
      getRoot: () => root,
      handlers: {
        "mavi.find_in_thread": () => {
          order.push("declined");
          return false;
        },
      },
    });

    const ev2 = mockKeyEvent({ key: "f", metaKey: true });
    expect(dispatchViewShortcutEvent(ev2, { doc, os: "macos", mac: true })).toBe(true);
    expect(order).toEqual(["declined", "fallback"]);
  });

  it("blocks dispatch on inert/hidden surfaces, open modals, editable inputs, and IME composition", () => {
    const fn = vi.fn(() => true);
    const doc = mockDocument();

    // 1. Inert surface
    const inertRoot = mockElement({ matchesClosest: ["[inert]"] });
    registerViewScope({
      scope: "view:code",
      getRoot: () => inertRoot,
      handlers: { "code.toggle_explorer": fn },
    });
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "b", metaKey: true }), { doc, os: "macos", mac: true })).toBe(false);
    expect(fn).not.toHaveBeenCalled();

    // 2. Hidden surface
    resetViewScopesForTests();
    const hiddenRoot = mockElement({ matchesClosest: [".hidden"] });
    registerViewScope({
      scope: "view:code",
      getRoot: () => hiddenRoot,
      handlers: { "code.toggle_explorer": fn },
    });
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "b", metaKey: true }), { doc, os: "macos", mac: true })).toBe(false);
    expect(fn).not.toHaveBeenCalled();

    // 3. Modal open
    resetViewScopesForTests();
    const visibleRoot = mockElement();
    const modalDoc = mockDocument({ modalOpen: true });
    registerViewScope({
      scope: "view:code",
      getRoot: () => visibleRoot,
      handlers: { "code.toggle_explorer": fn },
    });
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "b", metaKey: true }), { doc: modalDoc, os: "macos", mac: true })).toBe(false);
    expect(fn).not.toHaveBeenCalled();

    // 4. Editable target blocks non-allowInInput actions, allows allowInInput actions
    resetViewScopesForTests();
    const openEditor = vi.fn(() => true);
    const findInFile = vi.fn(() => true);
    registerViewScope({
      scope: "view:code",
      getRoot: () => visibleRoot,
      handlers: {
        "code.open_in_editor": openEditor,
        "code.find": findInFile,
      },
    });
    const inputEl = mockElement({ tagName: "INPUT" });
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "o", target: inputEl }), { doc, os: "macos", mac: true })).toBe(false);
    expect(openEditor).not.toHaveBeenCalled();
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "f", metaKey: true, target: inputEl }), { doc, os: "macos", mac: true })).toBe(true);
    expect(findInFile).toHaveBeenCalledTimes(1);

    // 5. IME composition (isComposing and keyCode 229)
    findInFile.mockClear();
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "f", metaKey: true, isComposing: true }), { doc, os: "macos", mac: true })).toBe(false);
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "f", metaKey: true, keyCode: 229 }), { doc, os: "macos", mac: true })).toBe(false);
    expect(findInFile).not.toHaveBeenCalled();
  });

  it("takes a slash typed with Shift, as many layouts have it, for the filters", () => {
    const root = mockElement();
    const doc = mockDocument();
    const onFilter = vi.fn();
    registerViewScope({ scope: "view:github", getRoot: () => root, handlers: { "github.focus_filter": onFilter } });
    const slash = { key: "/", code: "Digit7", shiftKey: true };
    expect(dispatchViewShortcutEvent(mockKeyEvent(slash), { doc, os: "linux", mac: false })).toBe(true);
    expect(onFilter).toHaveBeenCalledTimes(1);
  });

  it("respects live rebinds, unbinds, and lenient defaults", () => {
    const root = mockElement();
    const doc = mockDocument();
    const onDelete = vi.fn(() => true);

    registerViewScope({
      scope: "tasks",
      getRoot: () => root,
      handlers: { "tasks.delete_selected": onDelete },
    });

    // Lenient Backspace works when un-overridden
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "Backspace" }), { doc, os: "macos", mac: true })).toBe(true);
    expect(onDelete).toHaveBeenCalledTimes(1);

    // Rebinding to 'd' stops both Delete and Backspace and activates 'd'
    keymapStore.rebindAction("tasks", "tasks.delete_selected", "d");
    onDelete.mockClear();
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "Backspace" }), { doc, os: "macos", mac: true })).toBe(false);
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "Delete" }), { doc, os: "macos", mac: true })).toBe(false);
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "d" }), { doc, os: "macos", mac: true })).toBe(true);
    expect(onDelete).toHaveBeenCalledTimes(1);

    // Unbinding stops 'd' and lenient defaults
    keymapStore.unbindAction("tasks", "tasks.delete_selected");
    onDelete.mockClear();
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "d" }), { doc, os: "macos", mac: true })).toBe(false);
    expect(dispatchViewShortcutEvent(mockKeyEvent({ key: "Backspace" }), { doc, os: "macos", mac: true })).toBe(false);
    expect(onDelete).not.toHaveBeenCalled();
  });

  it("preserves physical-key Option+Shift resolution on macOS in eventToChord and eventToConfigChord", () => {
    const ev = { key: "ˇ", code: "KeyT", altKey: true, shiftKey: true, metaKey: false, ctrlKey: false };
    expect(eventToChord(ev)).toBe("alt+shift+t");
    expect(eventToConfigChord(ev, true)).toBe("Alt+Shift+T");

    const bracketEv = { key: "”", code: "BracketLeft", altKey: true, shiftKey: true, metaKey: false, ctrlKey: false };
    expect(eventToChord(bracketEv)).toBe("alt+shift+[");
    expect(eventToConfigChord(bracketEv, true)).toBe("Alt+Shift+[");
  });

  it("migrates all 33 new view actions into legacy saved keybindings.json via keysAsLoaded", () => {
    const legacySaved: UserKeysConfig = {
      version: 2,
      preset: "default",
      global: { ...DEFAULT_KEYS.global },
      terminal: {},
      tasks: {},
      diff: { ...DEFAULT_KEYS.diff },
      views: { code: { gd: "code.goto_definition" }, history: {} },
      leader: { ...DEFAULT_KEYS.leader },
    };

    const migrated = keysAsLoaded(legacySaved, "default");
    expect(migrated.views.code["CmdOrCtrl+B"]).toBe("code.toggle_explorer");
    expect(migrated.views.code["Alt+Shift+["]).toBe("code.history_older");
    expect(migrated.tasks["/"]).toBe("tasks.focus_search");
    expect(migrated.tasks["CmdOrCtrl+Shift+C"]).toBe("tasks.copy_for_agent");
    expect(migrated.views.conflicts["CmdOrCtrl+S"]).toBe("conflicts.save");
    expect(migrated.views.github["j"]).toBe("github.next_pr");
    expect(migrated.views.mavi["CmdOrCtrl+F"]).toBe("mavi.find_in_thread");
    expect(migrated.views.mavi["j"]).toBe("mavi.rail_next_thread");
  });
});
