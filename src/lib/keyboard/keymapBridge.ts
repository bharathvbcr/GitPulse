import type { HostOS } from "../platform";
import { hostPlatformNow } from "../stores/platformStore";
import {
  KEYBINDING_SPECS,
  canonicalChordKey,
  formatParsedChord,
  parseChord,
  type KeybindingActionId,
  type ParsedChord,
} from "./keymap";

/**
 * Bidirectional alias map between `keymapStore` global action IDs and
 * `interfaceStore.keymapOverrides` (`KEYBINDING_SPECS`) action IDs for the
 * nine core global actions that exist in both stores.
 *
 * `App.svelte` delegates dispatch of these nine actions to `resolveKeymap`
 * (`interfaceStore.keymapOverrides`) so feature gates, `allowInInput`, and
 * native menu sync stay owned by one table. This bridge keeps both stores
 * synchronized when either editor modifies an overlapping action.
 */
export const KEYMAP_TO_INTERFACE_ID: Readonly<Record<string, KeybindingActionId>> = {
  "palette.open": "palette.open",
  "shortcuts.open": "shortcuts.open",
  "settings.open": "settings.open",
  "zoom.in": "zoom.in",
  "zoom.out": "zoom.out",
  "zoom.reset": "zoom.reset",
  "terminal.dock": "dock.toggle",
  "agents.open": "surface.agents",
  "fleet.open": "surface.fleet",
};

export const INTERFACE_TO_KEYMAP_ID: Readonly<Partial<Record<KeybindingActionId, string>>> = {
  "palette.open": "palette.open",
  "shortcuts.open": "shortcuts.open",
  "settings.open": "settings.open",
  "zoom.in": "zoom.in",
  "zoom.out": "zoom.out",
  "zoom.reset": "zoom.reset",
  "dock.toggle": "terminal.dock",
  "surface.agents": "agents.open",
  "surface.fleet": "fleet.open",
};

export const OVERLAPPING_KEYMAP_ACTIONS: readonly {
  readonly keymapId: string;
  readonly interfaceId: KeybindingActionId;
}[] = Object.entries(KEYMAP_TO_INTERFACE_ID).map(([keymapId, interfaceId]) => ({
  keymapId,
  interfaceId,
}));

export function toInterfaceActionId(keymapId: string): KeybindingActionId | null {
  return KEYMAP_TO_INTERFACE_ID[keymapId] ?? null;
}

export function toKeymapActionId(interfaceId: string): string | null {
  return INTERFACE_TO_KEYMAP_ID[interfaceId as KeybindingActionId] ?? null;
}

export function isOverlappingKeymapAction(actionId: string): boolean {
  return actionId in KEYMAP_TO_INTERFACE_ID || actionId in INTERFACE_TO_KEYMAP_ID;
}

const SPECIAL_CONFIG_KEYS: Readonly<Record<string, string>> = {
  esc: "Escape",
  escape: "Escape",
  enter: "Enter",
  backspace: "Backspace",
  tab: "Tab",
  space: "Space",
  delete: "Delete",
  home: "Home",
  end: "End",
  pageup: "PageUp",
  pagedown: "PageDown",
  arrowup: "ArrowUp",
  arrowdown: "ArrowDown",
  arrowleft: "ArrowLeft",
  arrowright: "ArrowRight",
};

const SPECIAL_DISPLAY_KEYS: Readonly<Record<string, string>> = {
  esc: "Esc",
  escape: "Esc",
  enter: "Enter",
  backspace: "⌫",
  tab: "Tab",
  space: "Space",
  delete: "Del",
  home: "Home",
  end: "End",
  pageup: "PgUp",
  pagedown: "PgDn",
  arrowup: "↑",
  arrowdown: "↓",
  arrowleft: "←",
  arrowright: "→",
};

function currentHostOs(): HostOS {
  return hostPlatformNow().os;
}

/**
 * Translates a `keymapStore` portable chord (e.g. `"CmdOrCtrl+Shift+A"`) into
 * the host-formatted chord used by `keymap.ts` / `interfaceStore.keymapOverrides`
 * (e.g. `"⇧⌘A"` on macOS or `"Ctrl+Shift+A"` on Windows/Linux).
 */
export function keymapChordToInterfaceChord(
  chord: string,
  os: HostOS = currentHostOs(),
): string | null {
  const parsed = parseChord(chord, os);
  if (!parsed) return null;
  return formatParsedChord(parsed, os);
}

/**
 * Translates a `keymap.ts` chord (e.g. `"⌘J"`, `"⌃\`"`, `"Ctrl+Shift+A"`) into
 * a portable `keymapStore` config chord (e.g. `"CmdOrCtrl+J"`, `"Ctrl+\`"`,
 * `"CmdOrCtrl+Shift+A"`).
 */
export function interfaceChordToKeymapChord(
  chord: string,
  os: HostOS = currentHostOs(),
): string | null {
  const parsed = parseChord(chord, os);
  if (!parsed) return null;
  return parsedChordToConfigChord(parsed, os);
}

function parsedChordToConfigChord(parsed: ParsedChord, os: HostOS): string {
  const mac = os === "macos";
  const mods: string[] = [];
  if (mac ? parsed.meta : parsed.ctrl) mods.push("CmdOrCtrl");
  if (mac && parsed.ctrl) mods.push("Ctrl");
  if (!mac && parsed.meta) mods.push("Meta");
  if (parsed.alt) mods.push("Alt");
  if (parsed.shift) mods.push("Shift");
  const keyLabel =
    SPECIAL_CONFIG_KEYS[parsed.key] ??
    (parsed.key.length === 1 ? parsed.key.toUpperCase() : parsed.key.toUpperCase());
  return mods.length > 0 ? `${mods.join("+")}+${keyLabel}` : keyLabel;
}

/**
 * Splits a `keymap.ts` chord string into individual `<kbd>` chip labels for
 * `ShortcutsModal.svelte`, using macOS glyphs only on macOS and text labels
 * elsewhere.
 */
export function chordToDisplayTokens(chord: string, os: HostOS): string[] {
  const parsed = parseChord(chord, os);
  if (!parsed) return chord ? [chord] : [];
  const mac = os === "macos";
  const tokens: string[] = [];
  if (parsed.ctrl) tokens.push(mac ? "Ctrl" : "Ctrl");
  if (parsed.alt) tokens.push(mac ? "⌥" : "Alt");
  if (parsed.shift) tokens.push(mac ? "⇧" : "Shift");
  if (parsed.meta) tokens.push(mac ? "⌘" : "Meta");
  const keyLabel =
    SPECIAL_DISPLAY_KEYS[parsed.key] ??
    (parsed.key.length === 1 ? parsed.key.toUpperCase() : parsed.key.toUpperCase());
  tokens.push(keyLabel);
  return tokens;
}

/**
 * Returns true when `chord` canonically matches the built-in default for
 * `interfaceId` on `os`, so the bridge clears the override instead of storing
 * a redundant override entry.
 */
export function isDefaultInterfaceChord(
  interfaceId: KeybindingActionId,
  chord: string,
  os: HostOS = currentHostOs(),
): boolean {
  const spec = KEYBINDING_SPECS.find((entry) => entry.id === interfaceId);
  if (!spec) return false;
  const parsedChord = parseChord(chord, os);
  const parsedDefault = parseChord(os === "macos" ? spec.defaultMac : spec.defaultOther, os);
  if (!parsedChord || !parsedDefault) return false;
  return canonicalChordKey(parsedChord) === canonicalChordKey(parsedDefault);
}

/**
 * Atomic re-entrancy guard shared by both directions of the store bridge so
 * mirrored writes never bounce back into the originating store.
 */
let bridgeSyncDepth = 0;

export function isKeymapBridgeSyncing(): boolean {
  return bridgeSyncDepth > 0;
}

export function withKeymapBridgeSync(fn: () => void): void {
  if (bridgeSyncDepth > 0) return;
  bridgeSyncDepth += 1;
  try {
    fn();
  } finally {
    bridgeSyncDepth -= 1;
  }
}

export interface KeymapStoreBridgeSink {
  rebindOverlapping: (keymapId: string, configChord: string) => void;
  restoreOverlappingDefaults: (keymapIds?: readonly string[]) => void;
}

export interface InterfaceStoreBridgeSink {
  applyOverlappingOverrides: (updates: Readonly<Record<string, string | null>>) => void;
}

let keymapSink: KeymapStoreBridgeSink | null = null;
let interfaceSink: InterfaceStoreBridgeSink | null = null;

export function registerKeymapBridgeSink(sink: KeymapStoreBridgeSink): void {
  keymapSink = sink;
}

export function registerInterfaceBridgeSink(sink: InterfaceStoreBridgeSink): void {
  interfaceSink = sink;
}

/**
 * Called by `keymapStore.rebindAction("global", ...)` to mirror an overlapping
 * action's new chord into `interfaceStore.keymapOverrides`.
 */
export function notifyKeymapRebind(
  keymapId: string,
  configChord: string,
  os: HostOS = currentHostOs(),
): void {
  const interfaceId = toInterfaceActionId(keymapId);
  if (!interfaceId || !interfaceSink) return;
  withKeymapBridgeSync(() => {
    const trimmed = configChord.trim();
    if (!trimmed) {
      interfaceSink?.applyOverlappingOverrides({ [interfaceId]: null });
      return;
    }
    const translated = keymapChordToInterfaceChord(trimmed, os);
    if (!translated || isDefaultInterfaceChord(interfaceId, translated, os)) {
      interfaceSink?.applyOverlappingOverrides({ [interfaceId]: null });
      return;
    }
    interfaceSink?.applyOverlappingOverrides({ [interfaceId]: translated });
  });
}

/**
 * Called by `keymapStore.unbindAction("global", ...)` to clear any custom
 * override in `interfaceStore.keymapOverrides` for an overlapping action.
 */
export function notifyKeymapUnbind(keymapId: string): void {
  const interfaceId = toInterfaceActionId(keymapId);
  if (!interfaceId || !interfaceSink) return;
  withKeymapBridgeSync(() => {
    interfaceSink?.applyOverlappingOverrides({ [interfaceId]: null });
  });
}

/**
 * Called by `keymapStore` when the entire `global` map is replaced (preset
 * change, config import, snapshot apply) to synchronize all 9 overlapping
 * actions into `interfaceStore.keymapOverrides` in a single patch.
 */
export function notifyKeymapKeysReplaced(
  globalMap: Readonly<Record<string, string>>,
  canonicalActionFn: (raw: string) => string,
  os: HostOS = currentHostOs(),
): void {
  if (!interfaceSink) return;
  withKeymapBridgeSync(() => {
    const chordByKeymapId = new Map<string, string>();
    for (const [chord, rawAction] of Object.entries(globalMap)) {
      const act = canonicalActionFn(rawAction);
      if (act in KEYMAP_TO_INTERFACE_ID && !chordByKeymapId.has(act)) {
        chordByKeymapId.set(act, chord);
      }
    }
    const updates: Record<string, string | null> = {};
    for (const { keymapId, interfaceId } of OVERLAPPING_KEYMAP_ACTIONS) {
      const configChord = chordByKeymapId.get(keymapId);
      if (!configChord) {
        updates[interfaceId] = null;
        continue;
      }
      const translated = keymapChordToInterfaceChord(configChord, os);
      if (!translated || isDefaultInterfaceChord(interfaceId, translated, os)) {
        updates[interfaceId] = null;
      } else {
        updates[interfaceId] = translated;
      }
    }
    interfaceSink?.applyOverlappingOverrides(updates);
  });
}

/**
 * Called by `keymapStore.resetToDefaults()` to clear overrides for all 9
 * overlapping actions in `interfaceStore.keymapOverrides`.
 */
export function notifyKeymapReset(): void {
  if (!interfaceSink) return;
  withKeymapBridgeSync(() => {
    const updates: Record<string, null> = {};
    for (const { interfaceId } of OVERLAPPING_KEYMAP_ACTIONS) {
      updates[interfaceId] = null;
    }
    interfaceSink?.applyOverlappingOverrides(updates);
  });
}

/**
 * Called by `interfaceStore.setKeymapOverride(actionId, chord)` to mirror an
 * overlapping action change back into `keymapStore.keys.global`.
 */
export function notifyInterfaceOverrideChanged(
  interfaceId: string,
  chord: string | null,
  os: HostOS = currentHostOs(),
): void {
  const keymapId = toKeymapActionId(interfaceId);
  if (!keymapId || !keymapSink) return;
  withKeymapBridgeSync(() => {
    if (chord === null || chord.trim() === "") {
      keymapSink?.restoreOverlappingDefaults([keymapId]);
      return;
    }
    const portable = interfaceChordToKeymapChord(chord, os);
    if (portable) {
      keymapSink?.rebindOverlapping(keymapId, portable);
    }
  });
}

/**
 * Called by `interfaceStore.resetKeymapOverrides()` (and full resets) to
 * restore all 9 overlapping actions to their defaults in `keymapStore.keys.global`.
 */
export function notifyInterfaceOverridesReset(): void {
  if (!keymapSink) return;
  withKeymapBridgeSync(() => {
    keymapSink?.restoreOverlappingDefaults();
  });
}

/**
 * Called by `interfaceStore.applySettingsPatch` when `keymapOverrides` is
 * replaced as a whole (e.g. profile import) to keep `keymapStore.keys.global`
 * synchronized for all 9 overlapping actions.
 */
export function notifyInterfaceOverridesReplaced(
  overrides: Readonly<Record<string, string>>,
  os: HostOS = currentHostOs(),
): void {
  if (!keymapSink) return;
  withKeymapBridgeSync(() => {
    const toReset: string[] = [];
    const toRebind: Array<[string, string]> = [];
    for (const { keymapId, interfaceId } of OVERLAPPING_KEYMAP_ACTIONS) {
      const chord = overrides[interfaceId];
      if (!chord || chord.trim() === "") {
        toReset.push(keymapId);
      } else {
        const portable = interfaceChordToKeymapChord(chord, os);
        if (portable) toRebind.push([keymapId, portable]);
      }
    }
    if (toReset.length > 0) {
      keymapSink?.restoreOverlappingDefaults(toReset);
    }
    for (const [keymapId, portable] of toRebind) {
      keymapSink?.rebindOverlapping(keymapId, portable);
    }
  });
}
