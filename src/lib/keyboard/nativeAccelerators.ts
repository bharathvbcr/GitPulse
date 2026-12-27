// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { HostOS } from "../platform";
import { canonicalChordKey, chordToTauriAccelerator, findActionSpec, parseChord, resolveKeymap } from "./keymap";

/** What a native menu item is told when it must hold no key. Mirrors `UNBOUND_ACCEL` in menu.rs. */
export const NATIVE_UNBOUND = "unbind";

const chordKey = (chord: string, os: HostOS): string | null => {
  const parsed = parseChord(chord, os);
  return parsed ? canonicalChordKey(parsed) : null;
};

/**
 * The accelerators that differ from the native menu's own defaults, by menu item.
 *
 * `globalKeys` is the whole table, chord to action. An action whose default chord
 * the table gives to something else (or to nothing) no longer holds it, so another
 * action may take that chord, and the item that had it is told to let go. Without
 * the second half the menu puts its default back and both answer one key.
 */
export function nativeAccelerators(
  globalKeys: Readonly<Record<string, string>>,
  os: HostOS,
  limit = Number.POSITIVE_INFINITY,
): Record<string, string> {
  const holders = new Map<string, string>();
  const overrides: Record<string, string> = {};
  for (const [chord, actionId] of Object.entries(globalKeys)) {
    const key = chordKey(chord, os);
    if (key === null) continue;
    const spec = actionId === NATIVE_UNBOUND ? null : findActionSpec(actionId);
    holders.set(key, spec?.id ?? NATIVE_UNBOUND);
    if (!spec) continue;
    if (key !== chordKey(os === "macos" ? spec.defaultMac : spec.defaultOther, os)) {
      overrides[spec.legacyId ?? spec.id] = chord;
    }
  }

  const freed = new Set<string>();
  for (const binding of resolveKeymap({}, os)) {
    const key = chordKey(binding.chord, os);
    const holder = key === null ? undefined : holders.get(key);
    const id = findActionSpec(binding.id)?.id ?? binding.id;
    if (binding.scope === "global" && holder !== undefined && holder !== id) {
      freed.add(binding.id);
      freed.add(id);
    }
  }

  const accelerators: Record<string, string> = {};
  // Only overrides the keymap accepts reach the native menu: a refused chord
  // (a bare key, a reserved chord, a conflict) never becomes an accelerator.
  for (const binding of resolveKeymap(overrides, os, {}, freed)) {
    if (!binding.nativeMenuId) continue;
    if (Object.keys(accelerators).length >= limit) break;
    const accelerator = binding.overridden ? chordToTauriAccelerator(binding.chord, os) : null;
    if (accelerator) accelerators[binding.nativeMenuId] = accelerator;
    else if (freed.has(binding.id)) accelerators[binding.nativeMenuId] = NATIVE_UNBOUND;
  }
  return accelerators;
}
