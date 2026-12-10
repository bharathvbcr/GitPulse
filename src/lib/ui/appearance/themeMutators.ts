/**
 * Registration seam for appearance preset and saved-theme mutators.
 *
 * `interfaceStore.ts` stays free of static imports to `presets.ts` and
 * `savedThemes.ts` so built-in preset definitions do not land in the startup
 * bundle. When a lazy settings surface (or test) loads those modules, they
 * register their pure mutators here so `interfaceStore` actions stay
 * synchronous; if an action is invoked before the module is loaded,
 * `interfaceStore` dynamically imports it on demand.
 */
import type { AppearancePrefs } from "./apply";
import type { Appearance } from "../color/derive";
import type { GitPulseTheme } from "./themeSchema";
import type { ThemePreset } from "./presets";
import type { SaveOutcome } from "./savedThemes";

export interface PresetMutators {
  clearThemePatch: (
    current: Pick<
      AppearancePrefs,
      "customTheme" | "customThemeByAppearance" | "backdrop" | "materialIntensity" | "radiusScale" | "fontUi" | "fontMono"
    >,
    appearanceToClear?: Appearance,
  ) => Partial<AppearancePrefs>;
  presetPatch: (
    preset: ThemePreset,
    current: Pick<AppearancePrefs, "materialIntensity" | "customThemeByAppearance">,
  ) => Partial<AppearancePrefs>;
  themeSelectionPatch: (
    theme: GitPulseTheme,
    current?: Pick<AppearancePrefs, "customThemeByAppearance">,
  ) => Partial<AppearancePrefs>;
}

export interface SavedThemeMutators {
  withSavedTheme: (
    list: readonly GitPulseTheme[],
    theme: GitPulseTheme,
  ) => { readonly list: readonly GitPulseTheme[]; readonly outcome: SaveOutcome };
  withoutSavedTheme: (
    list: readonly GitPulseTheme[],
    theme: Pick<GitPulseTheme, "name" | "appearance">,
  ) => readonly GitPulseTheme[];
}

let registeredPresets: PresetMutators | null = null;
let registeredSavedThemes: SavedThemeMutators | null = null;

export function registerPresetMutators(mutators: PresetMutators): void {
  registeredPresets = mutators;
}

export function getPresetMutators(): PresetMutators | null {
  return registeredPresets;
}

export function registerSavedThemeMutators(mutators: SavedThemeMutators): void {
  registeredSavedThemes = mutators;
}

export function getSavedThemeMutators(): SavedThemeMutators | null {
  return registeredSavedThemes;
}
