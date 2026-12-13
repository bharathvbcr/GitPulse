/**
 * Writer client for the Rust-owned appearance authority (`cmd_set_appearance_state`).
 *
 * Kept separate from `appearanceState.ts` so `StatusApp.svelte` never pulls
 * `cmd_set_appearance_state` into the read-only `status-popover.json` ACL
 * closure.
 */
import { invoke } from "../../ipc/invoke";
import type { AppearancePrefs } from "./apply";
import {
  isAppearanceSnapshot,
  type AppearanceSnapshot,
  type AppearanceStatePatch,
  type AppearanceTokens,
} from "./appearanceState";

/** Projects `AppearancePrefs` into the bounded wire tokens Rust stores. */
export function tokensFromAppearancePrefs(prefs: AppearancePrefs): AppearanceTokens {
  return {
    accent: prefs.accent,
    customAccent: prefs.customAccent,
    fontUi: prefs.fontUi,
    fontMono: prefs.fontMono,
    density: prefs.density,
    radiusScale: prefs.radiusScale,
    materialIntensityLight: prefs.materialIntensity.light,
    materialIntensityDark: prefs.materialIntensity.dark,
    floatBlur: prefs.floatBlur,
    fieldLevel: prefs.fieldLevel,
    fieldHue: prefs.fieldHue,
    backdrop: prefs.backdrop,
    wallpaperIntensity: prefs.wallpaperIntensity,
    wallpaperMotion: prefs.wallpaperMotion,
    logoStyle: prefs.logoStyle,
    logoPalette: prefs.logoPalette,
    customTheme: prefs.customTheme ?? null,
    customThemeDark: prefs.customThemeByAppearance?.dark ?? null,
    customThemeLight: prefs.customThemeByAppearance?.light ?? null,
  };
}

/** Sends a partial or full appearance update to Rust and returns the resulting snapshot. */
export async function setAppearanceState(
  patch: AppearanceStatePatch,
): Promise<AppearanceSnapshot | null> {
  const raw = await invoke<unknown>("cmd_set_appearance_state", { patch });
  return isAppearanceSnapshot(raw) ? raw : null;
}
