// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure theme-patch helpers shared by `interfaceStore.ts`, `presets.ts`, and
 * `themeFile.ts`. Kept separate from the preset catalog (`presets.ts`) and the
 * VSIX/JSONC importer (`themeFile.ts` / `vscodeTheme.ts`) so cold startup only
 * loads the tiny patch logic.
 */
import { DEFAULT_ACCENT } from "../accents";
import type { Appearance } from "../color/derive";
import type { BackdropId } from "./backdropIds";
import type { GitPulseTheme } from "./themeSchema";
import { APPEARANCE_DEFAULTS, type AppearancePrefs } from "./apply";

/** The generic family names a theme file uses for "the system font". */
const SYSTEM_UI = "system-ui";
const SYSTEM_MONO = "ui-monospace";

export interface ThemePreset {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  /** Validated at module load; the validator's output, never the literal. */
  readonly theme: GitPulseTheme;
  readonly backdrop: BackdropId;
  /**
   * Material intensity for the preset's appearance, 0..1. A wallpaper preset
   * uses 0 (the measured floor still applies) so the picture shows through;
   * Pure Black uses 1 so nothing does.
   */
  readonly material: number;
}

type PresetMetadata = Pick<ThemePreset, "theme" | "backdrop" | "material">;
type PresetLookup = (theme: GitPulseTheme) => PresetMetadata | undefined;

let presetLookup: PresetLookup | null = null;
const appliedPresets = new Map<Appearance, PresetMetadata>();

/** Registers the built-in preset lookup once `presets.ts` has been loaded. */
export function registerPresetLookup(lookup: PresetLookup): void {
  presetLookup = lookup;
}

/** Same theme, by value: the validator's output is key-ordered, so its JSON is canonical. */
export function sameTheme(a: GitPulseTheme | null, b: GitPulseTheme | null): boolean {
  if (a === null || b === null) return a === b;
  return JSON.stringify(a) === JSON.stringify(b);
}

/**
 * The preference changes importing `theme` makes. The palette stays in
 * `customTheme` and in the slot for its appearance, which is the one
 * `planAppearance` reads first: without it a theme picked earlier for the same
 * appearance would stay in force. Pass `current` to keep the opposite slot.
 */
export function themeToPatch(
  theme: GitPulseTheme,
  current?: Pick<AppearancePrefs, "customThemeByAppearance">,
): Partial<AppearancePrefs> {
  return {
    customTheme: theme,
    customThemeByAppearance: {
      dark: current?.customThemeByAppearance?.dark ?? null,
      light: current?.customThemeByAppearance?.light ?? null,
      [theme.appearance]: theme,
    },
    // The theme brings its own accent; a leftover custom accent would hide it.
    customAccent: "",
    ...(theme.shape === undefined ? {} : { radiusScale: theme.shape.radiusScale }),
    ...(theme.fonts === undefined
      ? {}
      : {
          fontUi: theme.fonts.ui === SYSTEM_UI ? "" : theme.fonts.ui,
          fontMono: theme.fonts.mono === SYSTEM_MONO ? "" : theme.fonts.mono,
        }),
  };
}

/**
 * The preference patch that puts `theme` in force from the gallery: the theme,
 * with the accent reset so the theme's own accent draws (a leftover preset or
 * custom accent would override it in `planAppearance`).
 */
export function themeSelectionPatch(
  theme: GitPulseTheme,
  current?: Pick<AppearancePrefs, "customThemeByAppearance">,
): Partial<AppearancePrefs> {
  return {
    customTheme: theme,
    customThemeByAppearance: {
      dark: current?.customThemeByAppearance?.dark ?? null,
      light: current?.customThemeByAppearance?.light ?? null,
      [theme.appearance]: theme,
    },
    customAccent: "",
    accent: DEFAULT_ACCENT,
    ...(theme.shape === undefined ? {} : { radiusScale: theme.shape.radiusScale }),
  };
}

/** Everything applying `preset` changes. The caller also switches the window to `preset.theme.appearance`. */
export function presetPatch(
  preset: ThemePreset,
  current: Pick<AppearancePrefs, "materialIntensity" | "customThemeByAppearance">,
): Partial<AppearancePrefs> {
  const appearance: Appearance = preset.theme.appearance;
  appliedPresets.set(appearance, {
    theme: preset.theme,
    backdrop: preset.backdrop,
    material: preset.material,
  });
  return {
    ...themeSelectionPatch(preset.theme, current),
    backdrop: preset.backdrop,
    materialIntensity: { ...current.materialIntensity, [appearance]: preset.material },
  };
}

type ClearableFields =
  | "customTheme"
  | "customThemeByAppearance"
  | "backdrop"
  | "materialIntensity"
  | "radiusScale"
  | "fontUi"
  | "fontMono";

function findMatchingPreset(theme: GitPulseTheme): PresetMetadata | undefined {
  const fromCatalog = presetLookup?.(theme);
  if (fromCatalog) return fromCatalog;
  const remembered = appliedPresets.get(theme.appearance);
  if (remembered && sameTheme(remembered.theme, theme)) return remembered;
  return undefined;
}

export function clearThemePatch(
  current: Pick<AppearancePrefs, ClearableFields>,
  appearanceToClear?: Appearance,
): Partial<AppearancePrefs> {
  const targetAppearance = appearanceToClear ?? current.customTheme?.appearance;
  const theme =
    (targetAppearance ? current.customThemeByAppearance?.[targetAppearance] : null) ??
    current.customTheme;
  if (theme === null) return {};
  const stamped = themeToPatch(theme);
  const keptUnless = <K extends "radiusScale" | "fontUi" | "fontMono">(key: K): Partial<AppearancePrefs> =>
    stamped[key] !== undefined && current[key] === stamped[key] ? { [key]: APPEARANCE_DEFAULTS[key] } : {};
  const preset = findMatchingPreset(theme);
  const appearance: Appearance | null = preset ? preset.theme.appearance : null;
  const nextByApp = {
    dark: current.customThemeByAppearance?.dark ?? null,
    light: current.customThemeByAppearance?.light ?? null,
    [theme.appearance]: null,
  };
  return {
    customTheme: current.customTheme && sameTheme(current.customTheme, theme) ? null : current.customTheme,
    customThemeByAppearance: nextByApp,
    ...keptUnless("radiusScale"),
    ...keptUnless("fontUi"),
    ...keptUnless("fontMono"),
    ...(preset && current.backdrop === preset.backdrop ? { backdrop: APPEARANCE_DEFAULTS.backdrop } : {}),
    ...(preset && appearance && current.materialIntensity[appearance] === preset.material
      ? {
          materialIntensity: {
            ...current.materialIntensity,
            [appearance]: APPEARANCE_DEFAULTS.materialIntensity[appearance],
          },
        }
      : {}),
  };
}
