/**
 * Lightweight theme-application patch helpers for `interfaceStore`.
 *
 * Kept separate from `./presets` (which embeds `THEME_PRESETS` and pulls
 * `themeFile.ts` / `vscodeTheme.ts`) so `interfaceStore` stays lean at startup.
 */
import { DEFAULT_ACCENT } from "../accents";
import type { Appearance } from "../color/derive";
import type { AppearancePrefs } from "./apply";
import type { BackdropId } from "./backdropIds";
import type { GitPulseTheme } from "./themeSchema";

export interface ThemePresetShape {
  readonly id: string;
  readonly label: string;
  readonly description: string;
  readonly backdrop: BackdropId;
  readonly material: number;
  readonly theme: GitPulseTheme;
}

/**
 * The preference patch that puts `theme` in force from the gallery: the theme,
 * with the accent reset so the theme's own accent draws.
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
  preset: ThemePresetShape,
  current: Pick<AppearancePrefs, "materialIntensity" | "customThemeByAppearance">,
): Partial<AppearancePrefs> {
  const appearance: Appearance = preset.theme.appearance;
  return {
    ...themeSelectionPatch(preset.theme, current),
    backdrop: preset.backdrop,
    materialIntensity: { ...current.materialIntensity, [appearance]: preset.material },
  };
}

type ClearThemePatchFn = (
  current: Pick<
    AppearancePrefs,
    "customTheme" | "customThemeByAppearance" | "backdrop" | "materialIntensity" | "radiusScale" | "fontUi" | "fontMono"
  >,
  appearanceToClear?: Appearance,
) => Partial<AppearancePrefs>;

let registeredClearThemePatch: ClearThemePatchFn | null = null;

/** Called by `./presets` when loaded so `clearTheme` can run synchronously once Settings is open. */
export function registerClearThemePatch(fn: ClearThemePatchFn): void {
  registeredClearThemePatch = fn;
}

export function peekClearThemePatch(): ClearThemePatchFn | null {
  return registeredClearThemePatch;
}

export const MAX_SAVED_THEMES = 24;

export function savedThemeKey(theme: Pick<GitPulseTheme, "name" | "appearance">): string {
  return `${theme.appearance}\u0000${theme.name.toLowerCase()}`;
}

export type SaveOutcome = "added" | "replaced" | "full";

export function withSavedTheme(
  list: readonly GitPulseTheme[],
  theme: GitPulseTheme,
): { readonly list: readonly GitPulseTheme[]; readonly outcome: SaveOutcome } {
  const key = savedThemeKey(theme);
  const at = list.findIndex((entry) => savedThemeKey(entry) === key);
  if (at >= 0) {
    const next = [...list];
    next[at] = theme;
    return { list: next, outcome: "replaced" };
  }
  if (list.length >= MAX_SAVED_THEMES) return { list, outcome: "full" };
  return { list: [theme, ...list], outcome: "added" };
}

export function withoutSavedTheme(
  list: readonly GitPulseTheme[],
  theme: Pick<GitPulseTheme, "name" | "appearance">,
): readonly GitPulseTheme[] {
  const key = savedThemeKey(theme);
  return list.filter((entry) => savedThemeKey(entry) !== key);
}
