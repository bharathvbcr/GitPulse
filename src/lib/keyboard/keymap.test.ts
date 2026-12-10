import { describe, expect, it } from "vitest";
import {
  acceptedKeymapOverrides,
  chordToTauriAccelerator,
  eventMatchesBinding,
  eventMatchesChord,
  parseChord,
  resolveKeymap,
} from "./keymap";
import { findKeybindingConflicts, validateKeybinding } from "./keymapEditing";

describe("keymap registry and chord matching", () => {
  it("parses symbolic macOS chords and Windows/Linux chords", () => {
    expect(parseChord("⌘K", "macos")).toEqual({
      meta: true,
      ctrl: false,
      alt: false,
      shift: false,
      key: "k",
    });
    expect(parseChord("Ctrl+Shift+1", "linux")).toEqual({
      meta: false,
      ctrl: true,
      alt: false,
      shift: true,
      key: "1",
    });
  });

  it("matches KeyboardEvent via Option+Digit fallback code on macOS", () => {
    expect(
      eventMatchesChord(
        { metaKey: true, ctrlKey: false, altKey: true, shiftKey: false, key: "¡", code: "Digit1" },
        "⌥⌘1",
        "macos",
      ),
    ).toBe(true);
  });

  it("resolves user and mod overrides while detecting duplicate chord conflicts", () => {
    const resolved = resolveKeymap({ "dock.toggle": "Ctrl+J" }, "macos");
    const dock = resolved.find((r) => r.id === "dock.toggle");
    expect(dock?.chord).toBe("⌃J");
    expect(dock?.overridden).toBe(true);

    // A chord another action already uses is refused outright, so it can never
    // become a second owner of the same keystroke (it used to be only reported).
    expect(findKeybindingConflicts({ "settings.open": "⌘K" }, "macos")).toEqual([]);
    const rejected = acceptedKeymapOverrides({ "settings.open": "⌘K" }, "macos").rejected;
    expect(rejected.map((r) => r.actionId)).toEqual(["settings.open"]);
  });

  it("converts chords to Tauri accelerators", () => {
    expect(chordToTauriAccelerator("⌥⌘2", "macos")).toBe("Alt+Super+2");
    expect(chordToTauriAccelerator("Ctrl+Shift+2", "linux")).toBe("Ctrl+Shift+2");
  });
});

describe("rebinding is judged in one place", () => {
  const judge = (action: string, chord: string, current: Record<string, string> = {}) =>
    validateKeybinding(action, chord, current, "macos");

  it("refuses a bare printable key, Shift alone, and Escape in any form", () => {
    for (const chord of ["A", "k", "1", "Space", "⇧A", "Enter", "Tab", "Esc", "⌘Escape", "Ctrl+Escape", "⌥⇧Escape"]) {
      const verdict = judge("zen.toggle", chord);
      expect(verdict.ok, chord).toBe(false);
    }
    // A function key is not typing, so it may stand alone.
    expect(judge("zen.toggle", "F6").ok).toBe(true);
    expect(judge("zen.toggle", "⌥⇧Y").ok).toBe(true);
  });

  it("keeps the quit, close and text-editing chords the system's", () => {
    for (const chord of ["⌘Q", "⌘W", "Ctrl+Q", "Ctrl+W", "⌘C", "⌘V", "⌘X", "⌘A", "⌘Z", "Ctrl+V"]) {
      const verdict = judge("zen.toggle", chord);
      expect(verdict.ok, chord).toBe(false);
    }
    expect(judge("zen.toggle", "⌘⇧Q").ok).toBe(true);
  });

  it("keeps Settings, the palette and the shortcut list on their own chords", () => {
    expect(judge("zen.toggle", "⌘K").ok).toBe(false); // the palette's chord
    expect(judge("zen.toggle", "Ctrl+K").ok).toBe(false);
    expect(judge("zen.toggle", "⌘,").ok).toBe(false); // Settings
    expect(judge("zen.toggle", "Ctrl+/").ok).toBe(false); // shortcuts
    // The owner may keep, or move to, its own chord.
    expect(judge("palette.open", "⌘K").ok).toBe(true);
    expect(judge("settings.open", "⌘,").ok).toBe(true);
    // And may be rebound to something free.
    expect(judge("palette.open", "⌘J").ok).toBe(true);
  });

  it("refuses a conflict instead of storing it, whichever order it arrives in", () => {
    const first = judge("dock.toggle", "⌃J");
    expect(first.ok).toBe(true);
    const second = judge("zen.toggle", "⌃J", { "dock.toggle": "⌃J" });
    expect(second).toEqual({ ok: false, reason: "already used by dock.toggle" });
    // A default chord counts too: Fleet's default is taken until Fleet moves.
    expect(judge("zen.toggle", "⌘⇧F").ok).toBe(false);
  });

  it("an action that fires while typing needs Cmd or Ctrl", () => {
    expect(judge("palette.open", "⌥J").ok).toBe(false);
    expect(judge("palette.open", "⌃J").ok).toBe(true);
  });

  it("rejects an unknown action and an unparseable chord", () => {
    expect(judge("nope.action", "⌘J").ok).toBe(false);
    expect(judge("zen.toggle", "").ok).toBe(false);
    expect(judge("zen.toggle", "Hyper+J").ok).toBe(false);
  });

  it("the key handler's keymap ignores a stored override that would be refused", () => {
    const resolved = resolveKeymap(
      { "zen.toggle": "A", "dock.toggle": "Escape", "surface.fleet": "⌘Q", "view.work": "⌘⇧W" },
      "macos",
    );
    const byId = Object.fromEntries(resolved.map((b) => [b.id, b]));
    for (const id of ["zen.toggle", "dock.toggle", "surface.fleet"]) {
      expect(byId[id].overridden, id).toBe(false);
    }
    expect(byId["zen.toggle"].chord).toBe("⌥⇧Z");
    expect(byId["view.work"].overridden).toBe(true);
    // No resolved binding is a bare key or an unshifted Escape override.
    for (const b of resolved) {
      const parsed = parseChord(b.chord, "macos");
      expect(parsed).not.toBeNull();
      if (b.id === "terminal.exitFocus") {
        expect(parsed?.key).toBe("esc");
        expect(parsed?.shift).toBe(true);
      } else {
        expect(parsed?.key !== "esc").toBe(true);
      }
    }
  });

  it("reports every rejection with its reason", () => {
    const { accepted, rejected } = acceptedKeymapOverrides(
      { "zen.toggle": "A", "dock.toggle": "⌃J", "ghost.action": "⌘J" },
      "macos",
    );
    expect(accepted).toEqual({ "dock.toggle": "⌃J" });
    expect(rejected.map((r) => [r.actionId, r.reason])).toEqual([
      ["zen.toggle", "needs Cmd, Ctrl or Alt (a bare key would take over typing)"],
      ["ghost.action", "unknown action"],
    ]);
  });
});

describe("only real keys can be bound", () => {
  const judge = (action: string, chord: string) =>
    validateKeybinding(action, chord, {}, "macos");

  it("refuses names no keyboard sends, so a recovery action can never be bound to a chord that never fires", () => {
    for (const chord of ["⌘Banana", "⌘Foo", "Ctrl+Bar", "⌘Hyper", "Ctrl+Alt+Zork", "⌘F25", "⌘F0", "⌘Dead", "⌘Unidentified", "⌘ä", "⌘€"]) {
      for (const action of ["settings.open", "palette.open"]) {
        const verdict = judge(action, chord);
        expect(verdict.ok, action + " " + chord).toBe(false);
      }
    }
  });

  it("accepts the supported keys with a modifier", () => {
    for (const chord of ["⌘J", "⌘7", "⌘F1", "⌘F24", "⌘ArrowUp", "Ctrl+ArrowLeft", "⌘Enter", "⌘Tab", "⌘Space", "⌘Backspace", "⌘Delete", "⌘Home", "⌘End", "⌘PageUp", "⌘PageDown", "⌘.", "⌘[", "⌘]", "⌘;", "⌘'", "⌘\\", "⌥-", "⌥="]) {
      const verdict = judge("zen.toggle", chord);
      expect(verdict.ok, chord).toBe(true);
    }
  });

  it("the recovery doors keep a working chord when a bad override is stored", () => {
    const resolved = resolveKeymap(
      { "settings.open": "⌘Banana", "palette.open": "Esc", "shortcuts.open": "A" },
      "macos",
    );
    const byId = Object.fromEntries(resolved.map((b) => [b.id, b]));
    expect(byId["settings.open"].chord).toBe("⌘,");
    expect(byId["palette.open"].chord).toBe("⌘K");
    expect(byId["shortcuts.open"].chord).toBe("⌘/");
    for (const id of ["settings.open", "palette.open", "shortcuts.open"]) {
      expect(byId[id].overridden).toBe(false);
    }
  });

  it("every default chord is itself a bindable key", () => {
    for (const os of ["macos", "linux"] as const) {
      for (const b of resolveKeymap({}, os)) {
        const parsed = parseChord(b.chord, os);
        expect(parsed, b.id).not.toBeNull();
      }
    }
  });
});

describe("built-in defaults keep the leniency the app always had", () => {
  const ev = (key: string, mods: Partial<Record<"metaKey" | "ctrlKey" | "altKey" | "shiftKey", boolean>>) => ({
    key,
    code: "",
    metaKey: false,
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    ...mods,
  });
  const binding = (id: string, overrides: Record<string, string> = {}, os: "macos" | "linux" = "macos") => {
    const found = resolveKeymap(overrides, os).find((b) => b.id === id);
    if (!found) throw new Error(id);
    return found;
  };
  const hits = (id: string, e: ReturnType<typeof ev>, overrides: Record<string, string> = {}) =>
    eventMatchesBinding(e, binding(id, overrides), "macos");

  it("zooms with Ctrl as well as Cmd on macOS, and ignores extra Alt or Shift", () => {
    expect(hits("zoom.in", ev("=", { ctrlKey: true }))).toBe(true);
    expect(hits("zoom.in", ev("=", { metaKey: true, altKey: true }))).toBe(true);
    expect(hits("zoom.in", ev("+", { metaKey: true, shiftKey: true }))).toBe(true);
    expect(hits("zoom.out", ev("-", { ctrlKey: true }))).toBe(true);
    expect(hits("zoom.out", ev("-", { metaKey: true, altKey: true, shiftKey: true }))).toBe(true);
    expect(hits("zoom.reset", ev("0", { ctrlKey: true }))).toBe(true);
    expect(hits("zoom.reset", ev("0", { metaKey: true, altKey: true }))).toBe(true);
  });

  it("opens the palette and the shortcut list with Ctrl on macOS", () => {
    expect(hits("palette.open", ev("k", { ctrlKey: true }))).toBe(true);
    expect(hits("palette.open", ev("K", { metaKey: true, shiftKey: true }))).toBe(true);
    expect(hits("shortcuts.open", ev("/", { ctrlKey: true }))).toBe(true);
  });

  it("registers terminal.toggleTabFocus (Ctrl+M) and terminal.exitFocus (Shift+Escape) and allows rebinding Ctrl+M", () => {
    expect(hits("terminal.toggleTabFocus", ev("m", { ctrlKey: true }))).toBe(true);
    expect(hits("terminal.exitFocus", ev("Escape", { shiftKey: true }))).toBe(true);
    expect(hits("terminal.exitFocus", ev("Escape", {}))).toBe(false);

    const rebound = resolveKeymap({ "terminal.toggleTabFocus": "Ctrl+Shift+M" }, "linux");
    const toggle = rebound.find((b) => b.id === "terminal.toggleTabFocus");
    expect(toggle?.overridden).toBe(true);
    expect(toggle?.chord).toBe("Ctrl+Shift+M");
    expect(eventMatchesBinding(ev("M", { ctrlKey: true, shiftKey: true }), toggle!, "linux")).toBe(true);
    expect(eventMatchesBinding(ev("m", { ctrlKey: true }), toggle!, "linux")).toBe(false);
  });

  it("registers palette.quick_open (Cmd+P / Ctrl+P) and palette.symbols (Cmd+Shift+S / Ctrl+Shift+S, clear of the Clone menu chord)", () => {
    const mac = resolveKeymap({}, "macos");
    const linux = resolveKeymap({}, "linux");
    expect(mac.find((b) => b.id === "palette.quick_open")?.chord).toBe("⌘P");
    expect(linux.find((b) => b.id === "palette.quick_open")?.chord).toBe("Ctrl+P");
    expect(mac.find((b) => b.id === "palette.symbols")?.chord).toBe("⌘⇧S");
    expect(linux.find((b) => b.id === "palette.symbols")?.chord).toBe("Ctrl+Shift+S");

    expect(hits("palette.quick_open", ev("p", { metaKey: true }))).toBe(true);
    expect(
      eventMatchesBinding(ev("p", { ctrlKey: true }), binding("palette.quick_open", {}, "linux"), "linux"),
    ).toBe(true);
    expect(hits("palette.symbols", ev("S", { metaKey: true, shiftKey: true }))).toBe(true);
    // ⌘⇧O stays the native Clone Repository accelerator.
    expect(hits("palette.symbols", ev("O", { metaKey: true, shiftKey: true }))).toBe(false);
    expect(
      eventMatchesBinding(
        ev("s", { ctrlKey: true, shiftKey: true }),
        binding("palette.symbols", {}, "linux"),
        "linux",
      ),
    ).toBe(true);
  });

  it("toggles the dock with Ctrl and any Shift, but not with Alt or Cmd", () => {
    expect(hits("dock.toggle", ev("`", { ctrlKey: true, shiftKey: true }))).toBe(true);
    expect(hits("dock.toggle", ev("`", { ctrlKey: true, altKey: true }))).toBe(false);
    expect(hits("dock.toggle", ev("`", { ctrlKey: true, metaKey: true }))).toBe(false);
  });

  it("does not loosen anything that was not lenient before", () => {
    expect(hits("search.find", ev("f", { ctrlKey: true }))).toBe(false);
    expect(hits("zoom.in", ev("=", {}))).toBe(false);
    expect(hits("palette.open", ev("j", { ctrlKey: true }))).toBe(false);
  });

  it("matches an explicit override exactly", () => {
    const overrides = { "zoom.in": "⌥⌘=", "palette.open": "⌘J", "dock.toggle": "⌃D" };
    const kept = resolveKeymap(overrides, "macos");
    for (const id of ["zoom.in", "palette.open", "dock.toggle"]) {
      expect(kept.find((b) => b.id === id)?.overridden, id + " override is accepted").toBe(true);
    }
    expect(hits("zoom.in", ev("=", { ctrlKey: true }), overrides)).toBe(false);
    expect(hits("zoom.in", ev("=", { metaKey: true, altKey: true }), overrides)).toBe(true);
    expect(hits("palette.open", ev("k", { metaKey: true }), overrides)).toBe(false);
    expect(hits("palette.open", ev("j", { metaKey: true }), overrides)).toBe(true);
    expect(hits("dock.toggle", ev("`", { ctrlKey: true }), overrides)).toBe(false);
  });
});
