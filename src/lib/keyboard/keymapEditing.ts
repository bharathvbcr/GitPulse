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
  reservedDefaultOwners,
  resolveKeymap,
  takenByOthers,
  type KeybindingActionId,
} from "./keymap";
import {
  UNBIND_VALUE,
  canonicalAction,
  detectKeybindingConflicts,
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
  readonly actions: readonly string[];
}

function toComparableChordKey(rawChord: string, os: HostOS): string | null {
  const parsed = parseChord(rawChord, os);
  if (parsed) return canonicalChordKey(parsed);
  const norm = normalizeChord(rawChord, os === "macos");
  if (!norm) return null;
  const reparsed = parseChord(norm, os);
  return reparsed ? canonicalChordKey(reparsed) : norm;
}

/**
 * Inspects both `resolveKeymap(appOverrides, os)` and `keymapStore.keys`
 * together so intra-store and cross-store chord conflicts are flagged in
 * Settings → Keybindings.
 */
export function detectCombinedKeybindingConflicts(
  appOverrides: Readonly<Record<string, string>>,
  keys: UserKeysConfig,
  os: HostOS,
  modBindings: Readonly<Record<string, string>> = {},
): CombinedKeybindingConflict[] {
  const conflicts: CombinedKeybindingConflict[] = [];
  const mac = os === "macos";

  // 1. Intra-store conflicts within keymapStore (global, diff, terminal, tasks, leader, views)
  for (const c of detectKeybindingConflicts(keys, mac)) {
    conflicts.push({ scope: c.scope, chord: c.chord, actions: c.actions });
  }

  // 2. Intra-store conflicts within app-level KEYBINDING_SPECS
  const appByChord = new Map<string, { display: string; actions: string[] }>();
  for (const binding of resolveKeymap(appOverrides, os, modBindings)) {
    const key = toComparableChordKey(binding.chord, os);
    if (!key) continue;
    const entry = appByChord.get(key) ?? { display: binding.chord, actions: [] };
    if (!entry.actions.includes(binding.id)) entry.actions.push(binding.id);
    appByChord.set(key, entry);
  }
  for (const [, entry] of appByChord) {
    if (entry.actions.length > 1) {
      conflicts.push({ scope: "app", chord: entry.display, actions: entry.actions });
    }
  }

  // 3. Cross-store conflicts between app-level bindings and non-leader keymapStore scopes
  const scopedMaps: Array<[string, Record<string, string> | undefined]> = [
    ["global", keys.global],
    ["diff", keys.diff],
    ["terminal", keys.terminal],
    ["tasks", keys.tasks],
    ...Object.entries(keys.views ?? {}).map(([view, map]): [string, Record<string, string>] => [
      `view:${view}`,
      map,
    ]),
  ];

  for (const [scope, map] of scopedMaps) {
    if (!map) continue;
    const scopeByChord = new Map<string, Set<string>>();
    for (const [rawChord, rawAction] of Object.entries(map)) {
      const action = canonicalAction(rawAction);
      if (action === UNBIND_VALUE) continue;
      const comparable = toComparableChordKey(rawChord, os);
      if (!comparable || !appByChord.has(comparable)) continue;
      const set = scopeByChord.get(comparable) ?? new Set<string>();
      set.add(action);
      scopeByChord.set(comparable, set);
    }
    for (const [comparable, scopedActions] of scopeByChord) {
      const appEntry = appByChord.get(comparable);
      if (!appEntry) continue;
      const actions = [...new Set([...appEntry.actions, ...scopedActions])];
      if (actions.length > 1) {
        conflicts.push({
          scope: `app ↔ ${scope}`,
          chord: appEntry.display,
          actions,
        });
      }
    }
  }

  return conflicts;
}
