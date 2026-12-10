import { get, writable } from "svelte/store";
import type { GitPulseTheme } from "../ui/appearance/themeSchema";
import {
  clearThemePatch,
  presetPatch,
  themeSelectionPatch,
  type ThemePreset,
} from "../ui/appearance/presets";
import {
  readSavedThemes,
  withSavedTheme,
  withoutSavedTheme,
  type SaveOutcome,
} from "../ui/appearance/savedThemes";
import { interfaceStore } from "./interfaceStore";
import { themeStore } from "./themeStore";
import {
  flushRawPrefs,
  patchRawPrefs,
  readRawPrefs,
  seedSlicePrefs,
  subscribePrefsLifecycle,
} from "./interfacePrefsStorage";

export interface AppearanceThemesPrefs {
  savedThemes: readonly GitPulseTheme[];
}

function createAppearanceThemesStore() {
  let current: AppearanceThemesPrefs = {
    savedThemes: readSavedThemes(readRawPrefs().raw.savedThemes),
  };
  seedSlicePrefs({ savedThemes: current.savedThemes });
  const { subscribe, set } = writable<AppearanceThemesPrefs>(current);

  subscribePrefsLifecycle((event) => {
    if (event.type === "storage") {
      current = { savedThemes: readSavedThemes(event.raw.savedThemes) };
      seedSlicePrefs({ savedThemes: current.savedThemes });
      set(current);
    } else if (event.type === "reset") {
      current = { savedThemes: [] };
      seedSlicePrefs({ savedThemes: current.savedThemes });
      set(current);
    } else if (event.type === "restoreUserDefaults") {
      current = { savedThemes: readSavedThemes(event.raw.savedThemes) };
      seedSlicePrefs({ savedThemes: current.savedThemes });
      set(current);
    }
  });

  function updateSavedThemes(list: readonly GitPulseTheme[]) {
    if (Object.is(current.savedThemes, list)) return;
    current = { savedThemes: list };
    set(current);
    patchRawPrefs({ savedThemes: list });
  }

  return {
    subscribe,
    flush: () => flushRawPrefs(),
    /**
     * Takes the theme out of force, with whatever it stamped that is still as it
     * left it: a preset's wallpaper and material, any theme's corner scale and fonts.
     */
    clearTheme: () => {
      interfaceStore.patchAppearance(clearThemePatch(get(interfaceStore)));
    },
    /**
     * Applies a built-in preset: its theme, wallpaper and material, and switches
     * the window to the preset's appearance, because a theme only draws in its own.
     */
    applyPreset: (preset: ThemePreset) => {
      interfaceStore.patchAppearance(presetPatch(preset, get(interfaceStore)));
      themeStore.setTheme(preset.theme.appearance);
    },
    /** Applies a theme from the reader's shelf, in its own appearance. The wallpaper is left as it is. */
    applyTheme: (theme: GitPulseTheme) => {
      interfaceStore.patchAppearance(themeSelectionPatch(theme));
      themeStore.setTheme(theme.appearance);
    },
    /** Puts `theme` on the shelf. A full shelf refuses rather than dropping someone's theme. */
    saveTheme: (theme: GitPulseTheme): SaveOutcome => {
      const next = withSavedTheme(current.savedThemes, theme);
      updateSavedThemes(next.list);
      return next.outcome;
    },
    removeSavedTheme: (theme: Pick<GitPulseTheme, "name" | "appearance">) => {
      updateSavedThemes(withoutSavedTheme(current.savedThemes, theme));
    },
    reset: () => {
      updateSavedThemes([]);
    },
  };
}

export const appearanceThemesStore = createAppearanceThemesStore();
