import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import {
  CANONICAL_KEY_ACTIONS,
  KEY_ACTION_CATALOG,
  canonicalAction,
  isEscapeHatchEvent,
  keymapStore,
  toLegacyProfileActionId,
  type KeyEventLike,
} from "./keymapStore";
import { KEYBINDING_SPECS, findCanonicalAction } from "../keyboard/keymap";
import { validateKeymapRebind } from "../keyboard/keymapEditing";
import { buildMenuState } from "../desktop/menuState";
import { interfaceStore } from "./interfaceStore";
import { repoStore } from "./repoStore";
import { themeStore } from "./themeStore";
import { resetHostPlatformForTests } from "./platformStore";
import {
  PROFILE_SCHEMA_ID,
  applyProfileKeymapOverrides,
  exportProfileDocument,
  validateProfileImport,
} from "../settings/profiles";
import {
  exportWaylodeConfig,
  importWaylodeConfig,
  serializeWaylodeConfig,
} from "../settings/configPortability";
import ShortcutsModal from "../components/ShortcutsModal.svelte";
import KeybindingsSettings from "../components/KeybindingsSettings.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const appSource = readFileSync(join(here, "..", "..", "App.svelte"), "utf8");

function ev(overrides: Partial<KeyEventLike> = {}): KeyEventLike {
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

afterEach(() => {
  keymapStore.resetToDefaults();
  keymapStore.setLeaderKey("Ctrl+Space");
  interfaceStore.reset();
  resetHostPlatformForTests();
  try {
    globalThis.localStorage?.removeItem("waylode.keymap.legacy-migrated.v1");
  } catch {
    // ignore
  }
});

describe("unified canonical keybindings registry and store", () => {
  it("merges the catalog actions and app-level specs (including quick open, symbol jump, terminal focus and the repo/theme menu actions) into one canonical registry", () => {
    expect(KEY_ACTION_CATALOG).toBe(CANONICAL_KEY_ACTIONS);
    expect(CANONICAL_KEY_ACTIONS.length).toBe(44);
    expect(KEYBINDING_SPECS.length).toBe(20);

    for (const spec of KEYBINDING_SPECS) {
      const canonical = findCanonicalAction(spec.id);
      expect(canonical, spec.id).toBeDefined();
      expect(canonical?.allowInInput).toBe(spec.allowInInput);
      expect(canonical?.feature).toBe(spec.feature);
      expect(canonical?.nativeMenuId).toBe(spec.nativeMenuId);
    }

    // Legacy alias normalization and reverse compatibility map
    expect(canonicalAction("dock.toggle")).toBe("terminal.dock");
    expect(canonicalAction("surface.fleet")).toBe("fleet.open");
    expect(canonicalAction("surface.agents")).toBe("agents.open");
    expect(toLegacyProfileActionId("terminal.dock")).toBe("dock.toggle");
    expect(toLegacyProfileActionId("fleet.open")).toBe("surface.fleet");
    expect(toLegacyProfileActionId("agents.open")).toBe("surface.agents");
  });

  it("removes APP_KEYMAP_ACTIONS skip branch from App.svelte and resolves all 9 previously-skipped actions on rebind", () => {
    expect(appSource).not.toContain("APP_KEYMAP_ACTIONS");

    const cases: Array<{
      action: string;
      newChord: string;
      newEvent: KeyEventLike;
      oldEvent: KeyEventLike;
    }> = [
      {
        action: "palette.open",
        newChord: "CmdOrCtrl+J",
        newEvent: ev({ key: "j", code: "KeyJ", metaKey: true }),
        oldEvent: ev({ key: "k", code: "KeyK", metaKey: true }),
      },
      {
        action: "shortcuts.open",
        newChord: "CmdOrCtrl+Shift+/",
        newEvent: ev({ key: "/", code: "Slash", metaKey: true, shiftKey: true }),
        oldEvent: ev({ key: "/", code: "Slash", metaKey: true }),
      },
      {
        action: "settings.open",
        newChord: "CmdOrCtrl+;",
        newEvent: ev({ key: ";", code: "Semicolon", metaKey: true }),
        oldEvent: ev({ key: ",", code: "Comma", metaKey: true }),
      },
      {
        action: "terminal.dock",
        newChord: "Ctrl+J",
        newEvent: ev({ key: "j", code: "KeyJ", ctrlKey: true }),
        oldEvent: ev({ key: "`", code: "Backquote", ctrlKey: true }),
      },
      {
        action: "agents.open",
        newChord: "Alt+Shift+A",
        newEvent: ev({ key: "a", code: "KeyA", altKey: true, shiftKey: true }),
        oldEvent: ev({ key: "A", code: "KeyA", metaKey: true, shiftKey: true }),
      },
      {
        action: "fleet.open",
        newChord: "Alt+Shift+F",
        newEvent: ev({ key: "f", code: "KeyF", altKey: true, shiftKey: true }),
        oldEvent: ev({ key: "F", code: "KeyF", metaKey: true, shiftKey: true }),
      },
      {
        action: "zoom.in",
        newChord: "Alt+Cmd+=",
        newEvent: ev({ key: "=", code: "Equal", altKey: true, metaKey: true }),
        oldEvent: ev({ key: "=", code: "Equal", metaKey: true }),
      },
      {
        action: "zoom.out",
        newChord: "Alt+Cmd+-",
        newEvent: ev({ key: "-", code: "Minus", altKey: true, metaKey: true }),
        oldEvent: ev({ key: "-", code: "Minus", metaKey: true }),
      },
      {
        action: "zoom.reset",
        newChord: "Alt+Cmd+0",
        newEvent: ev({ key: "0", code: "Digit0", altKey: true, metaKey: true }),
        oldEvent: ev({ key: "0", code: "Digit0", metaKey: true }),
      },
    ];

    for (const c of cases) {
      keymapStore.resetToDefaults();
      keymapStore.rebindAction("global", c.action, c.newChord);
      expect(keymapStore.resolveGlobalEvent(c.newEvent, "macos"), `${c.action} new chord`).toEqual({
        kind: "action",
        action: c.action,
      });
      expect(keymapStore.resolveGlobalEvent(c.oldEvent, "macos"), `${c.action} old chord`).toBeNull();
    }
  });

  it("honors allowInInput, feature gates, and unbindable escape hatch in unified resolution", () => {
    // allowInInput: palette.open fires in inputs; zen.toggle does not
    expect(
      keymapStore.resolveGlobalEvent(ev({ key: "k", code: "KeyK", metaKey: true }), "macos", {
        isInput: true,
      }),
    ).toEqual({ kind: "action", action: "palette.open" });
    expect(
      keymapStore.resolveGlobalEvent(ev({ key: "z", code: "KeyZ", altKey: true, shiftKey: true }), "macos", {
        isInput: true,
      }),
    ).toBeNull();

    // Feature gate blocks custom chord for disabled surface/view
    keymapStore.rebindAction("global", "fleet.open", "Alt+Shift+F");
    expect(
      keymapStore.resolveGlobalEvent(ev({ key: "f", code: "KeyF", altKey: true, shiftKey: true }), "macos", {
        isFeatureDisabled: (f) => f === "surface:fleet",
      }),
    ).toBeNull();
    expect(
      keymapStore.resolveGlobalEvent(ev({ key: "f", code: "KeyF", altKey: true, shiftKey: true }), "macos", {
        isFeatureDisabled: () => false,
      }),
    ).toEqual({ kind: "action", action: "fleet.open" });

    // Escape hatch is always preserved
    const hatch = ev({ key: "Escape", code: "Escape", ctrlKey: true, altKey: true, shiftKey: true });
    expect(isEscapeHatchEvent(hatch)).toBe(true);
    expect(keymapStore.resolveGlobalEvent(hatch, "macos")).toBeNull();
  });

  it("enforces overrideProblem safety rules and cross-action conflicts across all canonical actions", () => {
    const keys = keymapStore.getState().keys;

    // Cross-action conflict between app-level action (zen.toggle) and catalog action (agent.next)
    expect(validateKeymapRebind("zen.toggle", "CmdOrCtrl+]", "global", keys, "macos")).toEqual({
      ok: false,
      reason: "already used by agent.next",
    });
    expect(validateKeymapRebind("agent.next", "Alt+Shift+Z", "global", keys, "macos")).toEqual({
      ok: false,
      reason: "already used by zen.toggle",
    });
    // Conflict with view shortcut
    expect(validateKeymapRebind("focus.toggle", "Alt+Cmd+1", "global", keys, "macos")).toEqual({
      ok: false,
      reason: "already used by view.code",
    });

    // Safety rules: Escape, bare printable key in global scope, reserved OS editing chords, escape hatch
    expect(validateKeymapRebind("focus.toggle", "Escape", "global", keys, "macos").ok).toBe(false);
    expect(validateKeymapRebind("focus.toggle", "A", "global", keys, "macos").ok).toBe(false);
    expect(validateKeymapRebind("focus.toggle", "CmdOrCtrl+Q", "global", keys, "macos").ok).toBe(false);
    expect(validateKeymapRebind("focus.toggle", "CmdOrCtrl+C", "global", keys, "macos").ok).toBe(false);
    expect(validateKeymapRebind("focus.toggle", "ctrl-alt-shift-escape", "global", keys, "macos").ok).toBe(false);
    // allowInInput action requires Cmd or Ctrl
    expect(validateKeymapRebind("terminal.dock", "Alt+J", "global", keys, "macos").ok).toBe(false);
    expect(validateKeymapRebind("terminal.dock", "Ctrl+J", "global", keys, "macos").ok).toBe(true);
  });

  it("runs one-time startup migration from legacy interfaceStore.keymapOverrides without overwriting newer overrides", () => {
    // User already explicitly rebound terminal.dock in keymapStore
    keymapStore.rebindAction("global", "terminal.dock", "Ctrl+Y");

    const result = keymapStore.migrateLegacyOverrides(
      {
        "dock.toggle": "Ctrl+J", // should NOT overwrite Ctrl+Y
        "surface.fleet": "Alt+Shift+F", // should migrate to fleet.open
        "view.code": "Ctrl+Shift+7", // should migrate to view.code
        "zen.toggle": "A", // unsafe -> skipped
      },
      "macos",
    );

    expect(result.migrated).toEqual(["fleet.open", "view.code"]);
    expect(result.skipped).toContain("terminal.dock");
    expect(result.skipped).toContain("zen.toggle");

    // Existing override preserved
    expect(keymapStore.resolveGlobalEvent(ev({ key: "y", code: "KeyY", ctrlKey: true }), "macos")).toEqual({
      kind: "action",
      action: "terminal.dock",
    });
    // Migrated overrides active
    expect(
      keymapStore.resolveGlobalEvent(ev({ key: "f", code: "KeyF", altKey: true, shiftKey: true }), "macos"),
    ).toEqual({
      kind: "action",
      action: "fleet.open",
    });

    // One-time guard: second call without force is a no-op
    const second = keymapStore.migrateLegacyOverrides({ "surface.agents": "Alt+Shift+A" }, "macos");
    expect(second.migrated).toEqual([]);
  });

  it("renders live custom chords in ShortcutsModal and reflects changes in KeybindingsSettings", () => {
    resetHostPlatformForTests({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: true,
      high_refresh: true,
      keep_awake: true,
      macos_bundle_trust: true,
      pty_host_daemon: true,
      agent_op_hooks: true,
    });

    keymapStore.rebindAction("global", "settings.open", "CmdOrCtrl+;");
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+J");
    keymapStore.rebindAction("global", "fleet.open", "Alt+Shift+F");
    keymapStore.rebindAction("global", "agents.open", "Alt+Shift+A");
    keymapStore.rebindAction("global", "terminal.dock", "Ctrl+J");
    keymapStore.rebindAction("global", "zen.toggle", "Alt+Shift+Y");
    keymapStore.rebindAction("global", "search.find", "CmdOrCtrl+G");
    keymapStore.rebindAction("global", "zoom.in", "Alt+Cmd+=");
    keymapStore.rebindAction("global", "zoom.out", "Alt+Cmd+-");
    keymapStore.rebindAction("global", "zoom.reset", "Alt+Cmd+0");

    const modalBody = render(ShortcutsModal, { props: { isOpen: true } }).body;
    expect(modalBody).toContain("⌘J");
    expect(modalBody).toContain("⌘;");
    expect(modalBody).toContain("⌃J");
    expect(modalBody).toContain("⌥⇧Y");
    expect(modalBody).toContain("⌘G");
    expect(modalBody).toContain("⌥⌘+");
    expect(modalBody).toContain("⌥⌘-");
    expect(modalBody).toContain("⌥⌘0");

    const settingsBody = render(KeybindingsSettings, { props: { mode: "editor" } }).body;
    expect(settingsBody).toContain('data-testid="keybindings-rebind-palette.open"');
    expect(settingsBody).toContain('data-testid="keybindings-rebind-view.code"');
    expect(settingsBody).toContain('data-testid="keybindings-rebind-zen.toggle"');
  });

  it("emits updated Tauri accelerators from buildMenuState when view shortcuts change in keymapStore", () => {
    const before = buildMenuState(
      get(repoStore),
      get(interfaceStore),
      get(themeStore.preferenceState),
      {},
      false,
      undefined,
      undefined,
      0,
      0,
      undefined,
      [],
      "macos",
    );
    expect(before.accelerators).toBeUndefined();

    keymapStore.rebindAction("global", "view.code", "Ctrl+Shift+7");
    keymapStore.rebindAction("global", "view.work", "F9");

    const after = buildMenuState(
      get(repoStore),
      get(interfaceStore),
      get(themeStore.preferenceState),
      {},
      false,
      undefined,
      undefined,
      0,
      0,
      undefined,
      [],
      "macos",
    );
    expect(after.accelerators).toEqual({
      "tab-work": "F9",
      "tab-code": "Ctrl+Shift+7",
    });
  });

  it("imports legacy waylode-profile/1 aliases into keymapStore and exports reverse-compatible profile overrides", () => {
    const imported = validateProfileImport(
      {
        schema: PROFILE_SCHEMA_ID,
        name: "Legacy Profile",
        settings: {
          keymapOverrides: {
            "dock.toggle": "Ctrl+J",
            "surface.fleet": "Alt+Shift+F",
            "surface.agents": "Alt+Shift+A",
          },
        },
      },
      "macos",
    );
    expect(imported.ok).toBe(true);
    const applied = applyProfileKeymapOverrides(imported.patch.keymapOverrides, "macos");
    expect(applied.applied).toEqual(["terminal.dock", "fleet.open", "agents.open"]);
    expect(applied.rejected).toEqual([]);

    expect(keymapStore.resolveGlobalEvent(ev({ key: "j", code: "KeyJ", ctrlKey: true }), "macos")).toEqual({
      kind: "action",
      action: "terminal.dock",
    });

    const exported = exportProfileDocument(get(interfaceStore), "Exported", [], undefined, "macos");
    expect(exported.settings.keymapOverrides).toEqual({
      "dock.toggle": "Ctrl+J",
      "surface.fleet": "Alt+Shift+F",
      "surface.agents": "Alt+Shift+A",
    });
  });

  it("round-trips waylode-config.json for all scopes and rejects unsafe chords on import", () => {
    keymapStore.rebindAction("global", "view.code", "Ctrl+Shift+7");
    keymapStore.rebindAction("global", "terminal.dock", "Ctrl+J");
    keymapStore.rebindAction("diff", "diff.stage_line", "x");
    keymapStore.rebindAction("leader", "fleet.open", "g");

    const json = serializeWaylodeConfig(exportWaylodeConfig());
    keymapStore.resetToDefaults();

    const summary = importWaylodeConfig(json, "macos");
    expect(summary.appliedKeybindings).toBe(true);
    expect(summary.rejectedKeybindings).toBeUndefined();
    expect(keymapStore.resolveGlobalEvent(ev({ key: "7", code: "Digit7", ctrlKey: true, shiftKey: true }), "macos")).toEqual({
      kind: "action",
      action: "view.code",
    });
    expect(keymapStore.resolve(ev({ key: "x" }), "diff", true)).toEqual({
      kind: "action",
      action: "diff.stage_line",
    });
    keymapStore.enterLeader();
    expect(keymapStore.resolveLeaderStroke(ev({ key: "g" }))).toBe("fleet.open");

    // Unsafe chords & legacy aliases in imported config
    const hostile = importWaylodeConfig(
      {
        version: 1,
        keybindings: {
          preset: "default",
          leaderKey: "Ctrl+Space",
          keys: {
            version: 2,
            global: {
              "Ctrl+J": "dock.toggle",
              A: "zen.toggle",
              Escape: "palette.open",
              "CmdOrCtrl+Q": "fleet.open",
              "ctrl-alt-shift-escape": "settings.open",
            },
            diff: {},
            terminal: {},
            tasks: {},
            views: {},
            leader: {},
          },
        },
      },
      "macos",
    );
    expect(hostile.appliedKeybindings).toBe(true);
    expect(hostile.rejectedKeybindings?.length).toBe(4);
    expect(keymapStore.resolveGlobalEvent(ev({ key: "j", code: "KeyJ", ctrlKey: true }), "macos")).toEqual({
      kind: "action",
      action: "terminal.dock",
    });
  });
});
