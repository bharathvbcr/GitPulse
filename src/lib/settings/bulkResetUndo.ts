// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { interfaceStore, type InterfacePrefs } from "../stores/interfaceStore";
import { keymapStore, type KeymapPresetId } from "../stores/keymapStore";
import { askConfirm } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";

const PRESET_LABELS: Record<KeymapPresetId, string> = {
  default: "Default",
  "vim-triage": "Vim Triage",
  "git-keyboard": "Git Keyboard",
};

/**
 * Resets a Settings section immediately and posts an Undo toast carrying the
 * captured prior values so an accidental click can be reversed in one click.
 * `alsoUndo` puts back what the reset changed outside the preferences.
 */
export function resetSectionWithUndo(
  sectionLabel: string,
  fields: ReadonlyArray<keyof InterfacePrefs>,
  alsoUndo?: () => void,
): string {
  const snapshot = interfaceStore.resetSection(fields);
  return toastStore.add({
    kind: "info",
    message: `Reset ${sectionLabel} settings to defaults.`,
    action: {
      label: "Undo",
      onClick: () => {
        interfaceStore.applySettingsPatch(snapshot);
        alsoUndo?.();
      },
    },
  });
}

/**
 * Resets Appearance preferences immediately (keeping saved themes) and posts
 * an Undo toast carrying the prior appearance snapshot.
 */
export function resetAppearanceWithUndo(): string {
  const snapshot = interfaceStore.resetAppearance();
  return toastStore.add({
    kind: "info",
    message: "Reset appearance settings to defaults.",
    action: {
      label: "Undo",
      onClick: () => {
        interfaceStore.applySettingsPatch(snapshot);
      },
    },
  });
}

/**
 * Resets in-memory keybindings to defaults and posts an Undo toast carrying
 * the prior preset, leader key, and custom chords.
 */
export function resetKeymapWithUndo(): string {
  const snapshot = keymapStore.resetToDefaults();
  return toastStore.add({
    kind: "info",
    message: "Reset keymap to defaults.",
    action: {
      label: "Undo",
      onClick: () => {
        keymapStore.applyKeys(snapshot.keys);
      },
    },
  });
}

/**
 * Switches the active keymap preset and posts an Undo toast that restores the
 * previous preset, leader key, and custom bindings.
 */
export function applyKeymapPresetWithUndo(
  preset: KeymapPresetId,
  presetLabel?: string,
): string {
  const snapshot = keymapStore.applyPreset(preset);
  const label = presetLabel ?? PRESET_LABELS[preset];
  return toastStore.add({
    kind: "info",
    message: `Applied ${label} keymap preset.`,
    action: {
      label: "Undo",
      onClick: () => {
        keymapStore.applyKeys(snapshot.keys);
      },
    },
  });
}

/**
 * Confirms before forcing a default keymap write over a malformed
 * `keybindings.json` file on disk. Unparsed file contents cannot be rebuilt
 * from the in-memory store, so this uses a destructive confirmation instead of
 * an Undo toast.
 */
export async function confirmResetKeybindingsFile(): Promise<boolean> {
  const confirmed = await askConfirm({
    title: "Reset keybindings file to defaults?",
    message:
      "This overwrites your keybindings.json file on disk with the default bindings. Unparsed edits in the broken file cannot be recovered.",
    confirmLabel: "Reset file",
    destructive: true,
  });
  if (!confirmed) return false;
  keymapStore.resetToDefaults({ force: true });
  return true;
}
