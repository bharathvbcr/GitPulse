// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { HostOS } from "../platform";
import {
  acceptedKeymapOverrides,
  canonicalChordKey,
  effectiveChordKeys,
  findActionSpec,
  formatParsedChord,
  normalizeKeyName,
  overrideProblem,
  parseChord,
  reservedDefaultOwners,
  resolveKeymap,
  takenByOthers,
  type KeyActionScope,
  type KeybindingActionId,
  type KeybindingSpec,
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
 * Judges one rebinding against the current overrides, for Settings. A conflict
 * is refused here, not just reported afterwards.
 */
export function validateKeybinding(
  actionId: string,
  chord: string,
  currentOverrides: Readonly<Record<string, string>>,
  os: HostOS,
): { ok: true } | { ok: false; reason: string } {
  const spec = findActionSpec(actionId);
  if (!spec) return { ok: false, reason: "unknown action" };
  const { accepted } = acceptedKeymapOverrides(currentOverrides, os);
  const taken = takenByOthers(effectiveChordKeys(accepted, os, spec.scope), actionId);
  const reason = overrideProblem(spec, parseChord(chord, os), taken, reservedDefaultOwners());
  return reason ? { ok: false, reason } : { ok: true };
}

/**
 * Validates a chord rebinding within a live `keymapStore` scope map (`chord -> actionId`),
 * applying the shared `overrideProblem` rules (no Escape, no reserved OS editing chords,
 * recovery-door protection, and no same-scope conflicts).
 */
export function validateScopedRebind(
  scope: KeyActionScope,
  actionId: string,
  chord: string,
  scopeMap: Readonly<Record<string, string>>,
  os: HostOS,
  canonicalize: (raw: string) => string = (v) => v.trim(),
): { ok: true } | { ok: false; reason: string } {
  const canonicalId = canonicalize(actionId);
  const found = findActionSpec(canonicalId);
  const spec: KeybindingSpec = found
    ? { ...found, scope }
    : {
        id: canonicalId as KeybindingActionId,
        label: canonicalId,
        description: "",
        category: "Workspace",
        scope,
        defaultMac: "",
        defaultOther: "",
        defaultConfig: "",
      };

  const taken = new Map<string, string>();
  for (const [rawChord, rawAct] of Object.entries(scopeMap)) {
    const act = canonicalize(rawAct);
    if (!act || act === "unbind" || act === "terminal" || act === canonicalId) continue;
    const parsedExisting = parseChord(rawChord, os);
    if (parsedExisting) {
      taken.set(canonicalChordKey(parsedExisting), act);
    }
  }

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
    const key = `${binding.scope}:${canonicalChordKey(parsed)}`;
    const list = byChord.get(key) ?? [];
    list.push(binding.id);
    byChord.set(key, list);
  }
  const conflicts: KeybindingConflict[] = [];
  for (const [scopedKey, actionIds] of byChord.entries()) {
    if (actionIds.length > 1) {
      const canonicalChord = scopedKey.slice(scopedKey.indexOf(":") + 1);
      conflicts.push({ canonicalChord, actionIds });
    }
  }
  return conflicts;
}
