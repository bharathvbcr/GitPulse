import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import KeybindingsSettings from "./KeybindingsSettings.svelte";
import ShortcutsModal from "./ShortcutsModal.svelte";
import { DEFAULT_KEYS, keymapStore } from "../stores/keymapStore";
import { buildCommands } from "../palette/catalog";
import { buildMenuState } from "../desktop/menuState";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { hostPlatform } from "../stores/platformStore";

afterEach(() => {
  keymapStore.resetToDefaults({ force: true });
  interfaceStore.reset();
});

describe("KeybindingsSettings & unified shortcut sync", () => {
  it("hides empty scope tabs and surfaces ConfigFileError diagnostics with explicit reset", () => {
    // Baseline: populated scopes appear as tabs (Global, Diff, Code, Tasks, Conflicts, GitHub, Manvi, Leader; Terminal has 0 catalog entries)
    const clean = render(KeybindingsSettings, { props: { mode: "editor" } });
    expect(clean.body).toContain(">Global<");
    expect(clean.body).toContain(">Diff<");
    expect(clean.body).toContain(">Code<");
    expect(clean.body).toContain(">Tasks<");
    expect(clean.body).toContain(">Conflicts<");
    expect(clean.body).toContain(">GitHub<");
    expect(clean.body).toContain(">Manvi<");
    expect(clean.body).toContain(">Leader<");
    expect(clean.body).not.toContain(">Terminal<");
    expect(clean.body).not.toContain('data-testid="keybindings-file-errors"');

    // Simulate malformed keybindings.json snapshot
    keymapStore.applySnapshot({
      config_dir: "~/.config/waylode",
      file_exists: true,
      ui: {},
      keys: DEFAULT_KEYS,
      errors: [
        {
          file: "~/.config/waylode/keybindings.json",
          message: "expected `,` or `}` at line 4",
          sidecar_path: "",
        },
      ],
      migrated: false,
      revision: 2,
    });
    const errored = render(KeybindingsSettings, { props: { mode: "editor" } });
    expect(errored.body).toContain('data-testid="keybindings-file-errors"');
    expect(errored.body).toContain("expected `,` or `}` at line 4");
    expect(errored.body).toContain('data-testid="keybindings-reset-file"');
  });

  it("syncs ShortcutsModal, command palette catalog, and native menu accelerators from keymapStore", () => {
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+Shift+X");
    keymapStore.rebindAction("global", "git.fetch", "Alt+Shift+F");
    keymapStore.rebindAction("global", "view.code", "Ctrl+Shift+8");

    // ShortcutsModal reflects custom rebind
    const modal = render(ShortcutsModal, { props: { isOpen: true } });
    expect(modal.body).toContain("Command palette");
    // The editor row prints the chord as this host does: ⇧⌘X on macOS, Ctrl+Shift+X elsewhere.
    expect(modal.body).toContain(keymapStore.formattedChordForAction("palette.open", get(hostPlatform).os));
    expect(keymapStore.formattedChordForAction("palette.open", "macos")).toBe("⇧⌘X");
    expect(keymapStore.formattedChordForAction("palette.open", "linux")).toBe("Ctrl+Shift+X");
    expect(modal.body).toContain("Stage file");
    expect(modal.body).toContain("Create branch");

    // Command palette catalog reflects custom rebind
    const commands = buildCommands(get(repoStore), () => {});
    const fetchCmd = commands.find((c) => c.id === "fetch");
    expect(fetchCmd?.shortcut).toBeDefined();
    expect(fetchCmd?.shortcut).toContain("F");

    // Native menu state reflects custom rebind for view.code (nativeMenuId: "tab-code")
    const menu = buildMenuState(
      get(repoStore),
      get(interfaceStore),
      "system",
      {},
      false,
      undefined,
      undefined,
      0,
      0,
      undefined,
      [],
      "windows",
      keymapStore.getState().keys.global,
    );
    expect(menu.accelerators?.["tab-code"]).toBe("Ctrl+Shift+8");
  });

  it("offers Reset only in the scope whose chord it resets", () => {
    // Bound in the global table as well, this diff action is listed on the Global tab.
    keymapStore.rebindAction("diff", "diff.stage_line", "x");
    keymapStore.rebindAction("global", "diff.stage_line", "CmdOrCtrl+Alt+S");
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+J");
    const { body } = render(KeybindingsSettings, { props: { mode: "editor" } });
    expect(body).toContain('data-testid="keybindings-rebind-diff.stage_line"');
    expect(body).not.toContain('data-testid="keybindings-reset-diff.stage_line"');
    expect(body).toContain('data-testid="keybindings-reset-palette.open"');
  });

  it("wires Reset keymap and Keymap preset to Undo toasts and guards Reset file to defaults with askConfirm", () => {
    const source = readFileSync(new URL("./KeybindingsSettings.svelte", import.meta.url), "utf8");
    expect(source).toContain("resetKeymapWithUndo()");
    expect(source).toContain("applyKeymapPresetWithUndo(");
    expect(source).toContain("confirmResetKeybindingsFile()");
    expect(source).not.toContain("keymapStore.resetToDefaults(");
    expect(source).not.toContain("keymapStore.applyPreset(");
  });
});
