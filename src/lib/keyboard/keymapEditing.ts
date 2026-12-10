import type { HostOS } from "../platform";
import {
  TERMINAL_PASSTHROUGH,
  UNBIND_VALUE,
  canonicalAction,
  detectKeybindingConflicts,
  normalizeChord,
  type UserKeysConfig,
} from "../stores/keymapStore";
import {
  KEYBINDING_SPECS,
  acceptedKeymapOverrides,
  canonicalChordKey,
  effectiveChordKeys,
  formatParsedChord,
  normalizeKeyName,
  overrideProblem,
  parseChord,
  reservedDefaultOwners,
  resolveKeymap,
  takenByOthers,
  type KeybindingActionId,
} from "./keymap";
import {
  isOverlappingKeymapAction,
  toInterfaceActionId,
  toKeymapActionId,
} from "./keymapBridge";

/*
 * What Settings → Keyboard needs to rebind a key: capturing a chord from an
 * event, judging one rebinding, and listing conflicts. Kept out of keymap.ts
 * because the startup path only resolves and matches chords; this loads with
 * the shortcuts sheet (see lazyChunks.test.ts).
 */

export function formatKeyboardEventAsChord(event: KeyboardEvent, os: HostOS): string | null {
  const ignoredKeys = new Set(["Meta", "Control", "Alt", "Shift", "CapsLock", "Dead", "Process"]);
  if (ignoredKeys.has(event.key)) return null;
  const key = normalizeKeyName(event.key === " " ? "Space" : event.key);
  if (!key) return null;
  // Ignore plain alphanumeric without modifiers except Escape / F-keys / ?
  const hasMod = event.metaKey || event.ctrlKey || event.altKey;
  if (!hasMod && !/^f\d{1,2}$/i.test(key) && key !== "?") return null;
  return formatParsedChord(
    {
      meta: event.metaKey,
      ctrl: event.ctrlKey,
      alt: event.altKey,
      shift: event.shiftKey,
      key,
    },
    os,
  );
}

/**
 * Judges one rebinding against the current overrides, for Settings. A conflict
 * is refused here, not just reported afterwards.
 */
export function validateKeybinding(
  actionId: string,
  chord: string,
  currentOverrides: Readonly<Record<string, string>>,
  os: HostOS,
): { ok: true } | { ok: false; reason: string } {
  const spec = KEYBINDING_SPECS.find((entry) => entry.id === actionId);
  if (!spec) return { ok: false, reason: "unknown action" };
  const { accepted } = acceptedKeymapOverrides(currentOverrides, os);
  const taken = takenByOthers(effectiveChordKeys(accepted, os), actionId);
  const reason = overrideProblem(spec, parseChord(chord, os), taken, reservedDefaultOwners());
  return reason ? { ok: false, reason } : { ok: true };
}

export interface KeybindingConflict {
  readonly canonicalChord: string;
  readonly actionIds: readonly KeybindingActionId[];
}

export function findKeybindingConflicts(
  overrides: Readonly<Record<string, string>>,
  os: HostOS,
  modBindings: Readonly<Record<string, string>> = {},
): KeybindingConflict[] {
  const byChord = new Map<string, KeybindingActionId[]>();
  for (const binding of resolveKeymap(overrides, os, modBindings)) {
    const parsed = parseChord(binding.chord, os);
    if (!parsed) continue;
    const key = canonicalChordKey(parsed);
    const list = byChord.get(key) ?? [];
    list.push(binding.id);
    byChord.set(key, list);
  }
  const conflicts: KeybindingConflict[] = [];
  for (const [canonicalChord, actionIds] of byChord.entries()) {
    if (actionIds.length > 1) {
      conflicts.push({ canonicalChord, actionIds });
    }
  }
  return conflicts;
}

export interface CombinedKeybindingConflict {
  readonly scope: string;
  readonly chord: string;
  readonly canonicalChord: string;
  readonly actions: readonly string[];
  readonly interfaceActionIds: readonly KeybindingActionId[];
}

/**
 * Detects chord collisions across both `keymapStore` (`keys`) and
 * `interfaceStore.keymapOverrides` (`resolveKeymap`), deduplicating the nine
 * overlapping actions by canonical ID so an action never conflicts with itself.
 */
export function findCombinedKeybindingConflicts(
  keys: UserKeysConfig,
  overrides: Readonly<Record<string, string>>,
  os: HostOS,
  modBindings: Readonly<Record<string, string>> = {},
): CombinedKeybindingConflict[] {
  const mac = os === "macos";
  const conflicts: CombinedKeybindingConflict[] = [];

  for (const c of detectKeybindingConflicts(keys, mac)) {
    if (c.scope === "global") continue;
    conflicts.push({
      scope: c.scope,
      chord: c.chord,
      canonicalChord: c.chord,
      actions: c.actions,
      interfaceActionIds: [],
    });
  }

  const unboundGlobalChords = new Set<string>();
  for (const [rawChord, rawAction] of Object.entries(keys.global ?? {})) {
    if (canonicalAction(rawAction) !== UNBIND_VALUE) continue;
    const parsed = parseChord(rawChord, os);
    if (parsed) unboundGlobalChords.add(canonicalChordKey(parsed));
  }

  const byChord = new Map<
    string,
    {
      displayChord: string;
      actions: Set<string>;
      interfaceIds: Set<KeybindingActionId>;
    }
  >();

  const record = (
    canonicalChord: string,
    displayChord: string,
    logicalAction: string,
    interfaceId: KeybindingActionId | null,
  ) => {
    let entry = byChord.get(canonicalChord);
    if (!entry) {
      entry = {
        displayChord,
        actions: new Set<string>(),
        interfaceIds: new Set<KeybindingActionId>(),
      };
      byChord.set(canonicalChord, entry);
    }
    entry.actions.add(logicalAction);
    if (interfaceId) entry.interfaceIds.add(interfaceId);
  };

  for (const binding of resolveKeymap(overrides, os, modBindings)) {
    const parsed = parseChord(binding.chord, os);
    if (!parsed) continue;
    const canonical = canonicalChordKey(parsed);
    if (!binding.overridden && isOverlappingKeymapAction(binding.id) && unboundGlobalChords.has(canonical)) {
      continue;
    }
    const logicalId = toKeymapActionId(binding.id) ?? binding.id;
    record(canonical, binding.chord, logicalId, binding.id);
  }

  for (const [rawChord, rawAction] of Object.entries(keys.global ?? {})) {
    const action = canonicalAction(rawAction);
    if (action === UNBIND_VALUE || action === TERMINAL_PASSTHROUGH) continue;
    const parsed = parseChord(rawChord, os);
    const canonical = parsed
      ? canonicalChordKey(parsed)
      : (normalizeChord(rawChord, mac) ?? rawChord.trim().toLowerCase());
    const display = parsed ? formatParsedChord(parsed, os) : rawChord;
    record(canonical, display, action, toInterfaceActionId(action));
  }

  for (const [canonicalChord, entry] of byChord.entries()) {
    if (entry.actions.size > 1) {
      conflicts.push({
        scope: "global",
        chord: entry.displayChord,
        canonicalChord,
        actions: [...entry.actions],
        interfaceActionIds: [...entry.interfaceIds],
      });
    }
  }

  return conflicts;
}
