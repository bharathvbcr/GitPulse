import type { HostOS } from "../platform";
import {
  KEYBINDING_SPECS,
  acceptedKeymapOverrides,
  canonicalChordKey,
  effectiveChordKeys,
  findCanonicalAction,
  formatParsedChord,
  normalizeKeyName,
  overrideProblem,
  parseChord,
  reservedDefaultOwners,
  resolveKeymap,
  scopedOverrideProblem,
  takenByOthers,
  type KeyActionScope,
  type KeybindingActionId,
} from "./keymap";
import {
  TERMINAL_PASSTHROUGH,
  UNBIND_VALUE,
  canonicalAction,
  normalizeChord,
  type UserKeysConfig,
} from "../stores/keymapStore";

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
  const spec =
    KEYBINDING_SPECS.find((entry) => entry.id === actionId || entry.canonicalId === actionId) ??
    findCanonicalAction(actionId);
  if (!spec) return { ok: false, reason: "unknown action" };
  const { accepted } = acceptedKeymapOverrides(currentOverrides, os);
  const taken = takenByOthers(effectiveChordKeys(accepted, os), spec.id);
  const reason = overrideProblem(spec, parseChord(chord, os), taken, reservedDefaultOwners());
  return reason ? { ok: false, reason } : { ok: true };
}

/**
 * Unified rebind validator used by both `KeybindingsSettings.svelte` and
 * `ShortcutsModal.svelte`. Enforces `overrideProblem` safety rules and
 * cross-action conflict detection directly against `keymapStore`'s `UserKeysConfig`.
 */
export function validateKeymapRebind(
  actionId: string,
  chord: string,
  scope: KeyActionScope,
  currentKeys: UserKeysConfig,
  os: HostOS,
): { ok: true } | { ok: false; reason: string } {
  const canonical = canonicalAction(actionId);
  const mac = os === "macos";
  const norm = normalizeChord(chord, mac);
  if (norm === "alt+ctrl+shift+escape") {
    return { ok: false, reason: "reserved escape hatch" };
  }

  if (scope === "leader") {
    const trimmed = chord.trim();
    if (!trimmed) return { ok: false, reason: "not a key chord" };
    if (trimmed.toLowerCase() === "escape" || trimmed.toLowerCase() === "esc") {
      return { ok: false, reason: "Escape cannot be rebound" };
    }
    for (const [k, rawAct] of Object.entries(currentKeys.leader ?? {})) {
      const act = canonicalAction(rawAct);
      if (act === UNBIND_VALUE || act === canonical) continue;
      if (k.toLowerCase() === trimmed.toLowerCase()) {
        return { ok: false, reason: `already used by ${act}` };
      }
    }
    return { ok: true };
  }

  const bucket = currentKeys[scope] ?? {};
  const taken = new Map<string, string>();
  for (const [existingChord, rawAct] of Object.entries(bucket)) {
    const act = canonicalAction(rawAct);
    if (act === UNBIND_VALUE || act === TERMINAL_PASSTHROUGH || act === canonical) continue;
    const parsedExisting = parseChord(existingChord, os);
    if (parsedExisting) {
      taken.set(canonicalChordKey(parsedExisting), act);
    }
  }

  const parsed = parseChord(chord, os);
  if (scope === "global") {
    const spec = findCanonicalAction(canonical) ?? { id: canonical, allowInInput: false };
    const reason = overrideProblem(spec, parsed, taken, reservedDefaultOwners());
    return reason ? { ok: false, reason } : { ok: true };
  }

  const reason = scopedOverrideProblem(parsed, taken);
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
