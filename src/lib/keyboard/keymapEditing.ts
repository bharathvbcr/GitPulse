import type { HostOS } from "../platform";
import {
  KEYBINDING_SPECS,
  acceptedKeymapOverrides,
  canonicalChordKey,
  effectiveChordKeys,
  formatParsedChord,
  normalizeKeyName,
  overrideProblem,
  parseChord,
  presetBindingsForHost,
  reservedDefaultOwners,
  resolveKeymap,
  takenByOthers,
  type BuiltinKeymapPresetId,
  type KeybindingActionId,
} from "./keymap";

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
 * Judges one rebinding against the current overrides and active preset, for
 * Settings. A conflict is refused here, not just reported afterwards.
 */
export function validateKeybinding(
  actionId: string,
  chord: string,
  currentOverrides: Readonly<Record<string, string>>,
  os: HostOS,
  presetId: BuiltinKeymapPresetId = "default",
): { ok: true } | { ok: false; reason: string } {
  const spec = KEYBINDING_SPECS.find((entry) => entry.id === actionId);
  if (!spec) return { ok: false, reason: "unknown action" };
  const presetBindings = presetBindingsForHost(presetId, os);
  const { accepted: presetAccepted } =
    presetId === "default"
      ? { accepted: {} as Record<string, string> }
      : acceptedKeymapOverrides(presetBindings, os, "default");
  const { accepted } = acceptedKeymapOverrides(currentOverrides, os, presetId);
  const taken = takenByOthers(effectiveChordKeys({ ...presetAccepted, ...accepted }, os), actionId);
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
  presetId: BuiltinKeymapPresetId = "default",
): KeybindingConflict[] {
  const byChord = new Map<string, KeybindingActionId[]>();
  for (const binding of resolveKeymap(overrides, os, modBindings, presetId)) {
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
