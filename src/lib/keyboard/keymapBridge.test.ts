import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import { eventMatchesBinding, resolveKeymap, type KeybindingActionId } from "./keymap";
import {
  OVERLAPPING_KEYMAP_ACTIONS,
  chordToDisplayTokens,
  interfaceChordToKeymapChord,
  keymapChordToInterfaceChord,
  toInterfaceActionId,
  toKeymapActionId,
} from "./keymapBridge";
import { findCombinedKeybindingConflicts, validateKeybinding } from "./keymapEditing";
import { interfaceStore } from "../stores/interfaceStore";
import { keymapStore, UNBIND_VALUE } from "../stores/keymapStore";
import { resetHostPlatformForTests } from "../stores/platformStore";
import ShortcutsModal from "../components/ShortcutsModal.svelte";
import KeybindingsSettings from "../components/KeybindingsSettings.svelte";
import type { HostOS } from "../platform";

function setHostOs(os: HostOS) {
  resetHostPlatformForTests({
    os,
    dock_hiding: os === "macos",
    browser_sessions: os === "macos",
    native_material: os === "macos",
    liquid_glass: os === "macos",
    high_refresh: os === "macos",
  });
}

afterEach(() => {
  resetHostPlatformForTests();
  keymapStore.resetToDefaults();
  interfaceStore.reset();
});

describe("keymapBridge alias map and chord translation", () => {
  it("maps all 9 overlapping actions bidirectionally", () => {
    expect(OVERLAPPING_KEYMAP_ACTIONS).toHaveLength(9);
    for (const { keymapId, interfaceId } of OVERLAPPING_KEYMAP_ACTIONS) {
      expect(toInterfaceActionId(keymapId)).toBe(interfaceId);
      expect(toKeymapActionId(interfaceId)).toBe(keymapId);
    }
    expect(toInterfaceActionId("terminal.dock")).toBe("dock.toggle");
    expect(toInterfaceActionId("agents.open")).toBe("surface.agents");
    expect(toInterfaceActionId("fleet.open")).toBe("surface.fleet");
    expect(toInterfaceActionId("agent.next")).toBeNull();
    expect(toKeymapActionId("view.code")).toBeNull();
  });

  it("translates chords between keymapStore and keymap.ts across macOS and Linux", () => {
    expect(keymapChordToInterfaceChord("CmdOrCtrl+J", "macos")).toBe("⌘J");
    expect(keymapChordToInterfaceChord("CmdOrCtrl+J", "linux")).toBe("Ctrl+J");
    expect(keymapChordToInterfaceChord("CmdOrCtrl+=", "macos")).toBe("⌘+");
    expect(keymapChordToInterfaceChord("CmdOrCtrl+=", "linux")).toBe("Ctrl++");

    expect(interfaceChordToKeymapChord("⌘J", "macos")).toBe("CmdOrCtrl+J");
    expect(interfaceChordToKeymapChord("⌃`", "macos")).toBe("Ctrl+`");
    expect(interfaceChordToKeymapChord("Ctrl+Shift+J", "linux")).toBe("CmdOrCtrl+Shift+J");
    expect(interfaceChordToKeymapChord("Ctrl++", "linux")).toBe("CmdOrCtrl++");

    expect(chordToDisplayTokens("⌘⇧J", "macos")).toEqual(["⇧", "⌘", "J"]);
    expect(chordToDisplayTokens("Ctrl+Shift+J", "linux")).toEqual(["Ctrl", "Shift", "J"]);
  });
});

describe("bidirectional synchronization between keymapStore and interfaceStore", () => {
  it("syncs rebinds for all 9 overlapping actions from keymapStore to interfaceStore and resolves live events", () => {
    setHostOs("macos");
    const customChords: Record<string, { config: string; event: { key: string; code: string; metaKey: boolean; ctrlKey: boolean; altKey: boolean; shiftKey: boolean } }> = {
      "palette.open": { config: "CmdOrCtrl+J", event: { key: "j", code: "KeyJ", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false } },
      "shortcuts.open": { config: "CmdOrCtrl+L", event: { key: "l", code: "KeyL", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false } },
      "settings.open": { config: "CmdOrCtrl+;", event: { key: ";", code: "Semicolon", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false } },
      "zoom.in": { config: "CmdOrCtrl+Alt+=", event: { key: "=", code: "Equal", metaKey: true, ctrlKey: false, altKey: true, shiftKey: false } },
      "zoom.out": { config: "CmdOrCtrl+Alt+-", event: { key: "-", code: "Minus", metaKey: true, ctrlKey: false, altKey: true, shiftKey: false } },
      "zoom.reset": { config: "CmdOrCtrl+Alt+0", event: { key: "0", code: "Digit0", metaKey: true, ctrlKey: false, altKey: true, shiftKey: false } },
      "terminal.dock": { config: "Ctrl+J", event: { key: "j", code: "KeyJ", metaKey: false, ctrlKey: true, altKey: false, shiftKey: false } },
      "agents.open": { config: "CmdOrCtrl+Shift+G", event: { key: "G", code: "KeyG", metaKey: true, ctrlKey: false, altKey: false, shiftKey: true } },
      "fleet.open": { config: "CmdOrCtrl+Shift+M", event: { key: "M", code: "KeyM", metaKey: true, ctrlKey: false, altKey: false, shiftKey: true } },
    };

    for (const { keymapId, interfaceId } of OVERLAPPING_KEYMAP_ACTIONS) {
      const spec = customChords[keymapId];
      keymapStore.rebindAction("global", keymapId, spec.config);

      const overrides = get(interfaceStore).keymapOverrides;
      expect(overrides[interfaceId], interfaceId).toBeTruthy();

      const resolved = resolveKeymap(overrides, "macos").find((b) => b.id === interfaceId);
      expect(resolved?.overridden, interfaceId).toBe(true);
      expect(eventMatchesBinding(spec.event, resolved!, "macos"), interfaceId).toBe(true);
    }
  });

  it("syncs rebinds for overlapping actions from interfaceStore back to keymapStore", () => {
    setHostOs("macos");
    interfaceStore.setKeymapOverride("surface.agents", "⌘⇧G");
    interfaceStore.setKeymapOverride("dock.toggle", "⌃D");
    interfaceStore.setKeymapOverride("zoom.in", "⌥⌘+");

    const globalKeys = keymapStore.getState().keys.global;
    expect(globalKeys["CmdOrCtrl+Shift+G"]).toBe("agents.open");
    expect(globalKeys["Ctrl+D"]).toBe("terminal.dock");
    expect(globalKeys["CmdOrCtrl+Alt++"]).toBe("zoom.in");
  });

  it("guards against recursive updates when rebinding or resetting in either store", () => {
    setHostOs("macos");
    let keymapNotifications = 0;
    let interfaceNotifications = 0;
    const unsubKeymap = keymapStore.subscribe(() => {
      keymapNotifications += 1;
    });
    const unsubInterface = interfaceStore.subscribe(() => {
      interfaceNotifications += 1;
    });

    // Reset counters after initial subscribe invocations.
    keymapNotifications = 0;
    interfaceNotifications = 0;

    keymapStore.rebindAction("global", "agents.open", "CmdOrCtrl+Shift+G");
    expect(keymapNotifications).toBe(1);
    expect(interfaceNotifications).toBe(1);

    keymapNotifications = 0;
    interfaceNotifications = 0;

    interfaceStore.setKeymapOverride("surface.fleet", "⌘⇧M");
    expect(interfaceNotifications).toBe(1);
    expect(keymapNotifications).toBe(1);

    keymapNotifications = 0;
    interfaceNotifications = 0;

    interfaceStore.resetKeymapOverrides();
    expect(interfaceNotifications).toBe(1);
    expect(keymapNotifications).toBe(1);

    unsubKeymap();
    unsubInterface();
  });

  it("propagates resetToDefaults, applyPreset, unbindAction, and resetKeymapOverrides cleanly", () => {
    setHostOs("macos");
    interfaceStore.setKeymapOverride("view.code", "⌃⇧7");
    keymapStore.rebindAction("global", "agents.open", "CmdOrCtrl+Shift+G");
    keymapStore.rebindAction("global", "focus.toggle", "Alt+Shift+Q");
    expect(get(interfaceStore).keymapOverrides["surface.agents"]).toBe("⇧⌘G");

    // resetToDefaults clears overlapping overrides while preserving non-overlapping interfaceStore overrides
    keymapStore.resetToDefaults();
    expect(get(interfaceStore).keymapOverrides["surface.agents"]).toBeUndefined();
    expect(get(interfaceStore).keymapOverrides["view.code"]).toBe("⌃⇧7");

    // applyPreset syncs overlapping actions back to defaults
    keymapStore.rebindAction("global", "fleet.open", "CmdOrCtrl+Shift+M");
    expect(get(interfaceStore).keymapOverrides["surface.fleet"]).toBe("⇧⌘M");
    keymapStore.applyPreset("vim-triage");
    expect(get(interfaceStore).keymapOverrides["surface.fleet"]).toBeUndefined();

    // unbindAction clears override AND marks both custom and built-in default chords as UNBIND_VALUE
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+J");
    expect(get(interfaceStore).keymapOverrides["palette.open"]).toBe("⌘J");
    keymapStore.unbindAction("global", "palette.open");
    expect(get(interfaceStore).keymapOverrides["palette.open"]).toBeUndefined();
    expect(keymapStore.getState().keys.global["CmdOrCtrl+J"]).toBe(UNBIND_VALUE);
    expect(keymapStore.getState().keys.global["CmdOrCtrl+K"]).toBe(UNBIND_VALUE);
    expect(
      keymapStore.resolve(
        { key: "k", code: "KeyK", metaKey: true, ctrlKey: false, altKey: false, shiftKey: false },
        "global",
        true,
      ),
    ).toEqual({ kind: "unbound" });

    // resetKeymapOverrides restores overlapping defaults in keymapStore without wiping non-overlapping bindings
    keymapStore.rebindAction("global", "focus.toggle", "Alt+Shift+Q");
    interfaceStore.setKeymapOverride("surface.agents", "⌘⇧G");
    interfaceStore.resetKeymapOverrides();
    expect(keymapStore.getState().keys.global["CmdOrCtrl+Shift+A"]).toBe("agents.open");
    expect(keymapStore.getState().keys.global["Alt+Shift+Q"]).toBe("focus.toggle");
  });
});

describe("cross-store conflict detection and live UI rendering", () => {
  it("reports collisions between keymapStore-only and interfaceStore-only actions without false positives", () => {
    setHostOs("macos");
    expect(
      findCombinedKeybindingConflicts(
        keymapStore.getState().keys,
        get(interfaceStore).keymapOverrides,
        "macos",
      ),
    ).toEqual([]);

    // Bind keymapStore-only `agent.next` to `view.code`'s default (`⌥⌘1` / `Alt+Cmd+1`)
    keymapStore.rebindAction("global", "agent.next", "CmdOrCtrl+Alt+1");
    const conflicts = findCombinedKeybindingConflicts(
      keymapStore.getState().keys,
      get(interfaceStore).keymapOverrides,
      "macos",
    );
    expect(conflicts).toHaveLength(1);
    expect(conflicts[0].scope).toBe("global");
    expect(conflicts[0].actions).toContain("view.code");
    expect(conflicts[0].actions).toContain("agent.next");
    expect(conflicts[0].interfaceActionIds).toContain("view.code");

    // Both KeybindingsSettings and ShortcutsModal render the cross-store conflict
    const settingsHtml = render(KeybindingsSettings, { props: { mode: "editor" } }).body;
    expect(settingsHtml).toContain('data-testid="keybindings-conflicts"');
    expect(settingsHtml).toContain("view.code");
    expect(settingsHtml).toContain("agent.next");

    const modalHtml = render(ShortcutsModal, { props: { isOpen: true } }).body;
    expect(modalHtml).toContain('data-testid="shortcuts-conflicts"');
    expect(modalHtml).toContain("view.code");
    expect(modalHtml).toContain("agent.next");
  });

  it("refuses unsafe chords for overlapping actions via validateKeybinding", () => {
    const overlappingId: KeybindingActionId = toInterfaceActionId("agents.open")!;
    expect(validateKeybinding(overlappingId, "Escape", {}, "macos").ok).toBe(false);
    expect(validateKeybinding(overlappingId, "CmdOrCtrl+Escape", {}, "macos").ok).toBe(false);
    expect(validateKeybinding(overlappingId, "A", {}, "macos").ok).toBe(false);
    expect(validateKeybinding(overlappingId, "CmdOrCtrl+Q", {}, "macos").ok).toBe(false);
    expect(validateKeybinding(overlappingId, "CmdOrCtrl+Shift+G", {}, "macos").ok).toBe(true);
  });

  it("updates the ShortcutsModal cheat sheet live after rebinding in either store", () => {
    setHostOs("macos");
    keymapStore.rebindAction("global", "agents.open", "CmdOrCtrl+Shift+G");
    interfaceStore.setKeymapOverride("view.code", "⌃⇧7");

    const html = render(ShortcutsModal, { props: { isOpen: true } }).body;
    // Open Agents row in cheat sheet reflects the new chord G
    expect(html).toContain("Open the Agents plane");
    expect(html).toContain(">G</kbd>");
    // Open Code row in cheat sheet reflects the custom override 7
    expect(html).toContain("Open Code");
    expect(html).toContain(">7</kbd>");
  });
});
