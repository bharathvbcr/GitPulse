/**
 * Read-only client for the Rust-owned appearance authority.
 *
 * Intentionally contains only the read command (`cmd_get_appearance_state`)
 * and zero main-window store dependencies, so `StatusApp.svelte` / `src/status.ts`
 * can hydrate and subscribe to `waylode:appearance-changed` while staying inside
 * the minimal `status-popover.json` ACL closure.
 */
import { listen } from "@tauri-apps/api/event";
import { invoke } from "../../ipc/invoke";
import { APPEARANCE_DEFAULTS, sanitizeAppearance, type AppearancePrefs } from "./apply";

export const APPEARANCE_CHANGED_EVENT = "waylode:appearance-changed";

export type AppearanceThemePreference = "system" | "dark" | "light";
export type ResolvedAppearanceTheme = "dark" | "light";

/** Mirrors `AppearanceTokens` in `src-tauri/src/desktop/appearance.rs`. */
export interface AppearanceTokens {
  readonly accent: string;
  readonly customAccent: string;
  readonly fontUi: string;
  readonly fontMono: string;
  readonly density: string;
  readonly radiusScale: number;
  readonly materialIntensityLight: number;
  readonly materialIntensityDark: number;
  readonly floatBlur: number;
  readonly fieldLevel: string;
  readonly fieldHue: number;
  readonly backdrop: string;
  readonly wallpaperIntensity: number;
  readonly wallpaperMotion: boolean;
  readonly logoStyle: string;
  readonly logoPalette: string;
  readonly customTheme: unknown;
  readonly customThemeDark: unknown;
  readonly customThemeLight: unknown;
}

/** Mirrors `AppearanceSnapshot` in `src-tauri/src/desktop/appearance.rs`. */
export interface AppearanceSnapshot {
  readonly seq: number;
  readonly themePreference: AppearanceThemePreference;
  readonly resolvedTheme: ResolvedAppearanceTheme;
  readonly tokens: AppearanceTokens;
  readonly nativeGlass: boolean;
  readonly reduceTransparency: boolean;
  readonly wallpaperRevision: number;
}

/** Mirrors `AppearanceStatePatch` in `src-tauri/src/desktop/appearance.rs`. */
export interface AppearanceStatePatch {
  readonly themePreference?: AppearanceThemePreference;
  readonly resolvedTheme?: ResolvedAppearanceTheme;
  readonly tokens?: AppearanceTokens;
  readonly nativeGlass?: boolean;
  readonly reduceTransparency?: boolean;
  readonly bumpWallpaperRevision?: boolean;
}

export function isAppearanceSnapshot(value: unknown): value is AppearanceSnapshot {
  if (typeof value !== "object" || value === null) return false;
  const raw = value as Record<string, unknown>;
  return (
    typeof raw.seq === "number" &&
    Number.isFinite(raw.seq) &&
    (raw.themePreference === "system" || raw.themePreference === "dark" || raw.themePreference === "light") &&
    (raw.resolvedTheme === "dark" || raw.resolvedTheme === "light") &&
    typeof raw.tokens === "object" &&
    raw.tokens !== null &&
    typeof raw.nativeGlass === "boolean" &&
    typeof raw.reduceTransparency === "boolean" &&
    typeof raw.wallpaperRevision === "number" &&
    Number.isFinite(raw.wallpaperRevision)
  );
}

/** Resolves a theme preference to `"dark"` or `"light"`, using the OS media query for `"system"`. */
export function resolveAppearanceTheme(
  preference: AppearanceThemePreference,
  fallbackResolved: ResolvedAppearanceTheme = "dark",
): ResolvedAppearanceTheme {
  if (preference === "dark" || preference === "light") return preference;
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  return fallbackResolved;
}

/** Fetches the current authoritative appearance snapshot from Rust. */
export async function getAppearanceState(): Promise<AppearanceSnapshot | null> {
  const raw = await invoke<unknown>("cmd_get_appearance_state");
  return isAppearanceSnapshot(raw) ? raw : null;
}

/** Subscribes to Rust `waylode:appearance-changed` broadcasts. */
export function listenAppearanceChanged(
  handler: (snapshot: AppearanceSnapshot) => void,
): Promise<() => void> {
  return listen<unknown>(APPEARANCE_CHANGED_EVENT, ({ payload }) => {
    if (isAppearanceSnapshot(payload)) {
      handler(payload);
    }
  });
}

/**
 * Converts a Rust `AppearanceSnapshot` into sanitized `AppearancePrefs` for
 * `planAppearance` / `writeAppearance` in lightweight windows.
 */
export function appearancePrefsFromSnapshot(snapshot: AppearanceSnapshot): AppearancePrefs {
  const t = snapshot.tokens;
  return sanitizeAppearance({
    ...APPEARANCE_DEFAULTS,
    accent: t.accent,
    customAccent: t.customAccent,
    customTheme: t.customTheme ?? null,
    customThemeByAppearance: {
      dark: t.customThemeDark ?? null,
      light: t.customThemeLight ?? null,
    },
    fontUi: t.fontUi,
    fontMono: t.fontMono,
    density: t.density,
    radiusScale: t.radiusScale,
    materialIntensity: {
      light: t.materialIntensityLight,
      dark: t.materialIntensityDark,
    },
    floatBlur: t.floatBlur,
    fieldLevel: t.fieldLevel,
    fieldHue: t.fieldHue,
    reduceTransparency: snapshot.reduceTransparency,
    backdrop: t.backdrop,
    wallpaperIntensity: t.wallpaperIntensity,
    wallpaperMotion: t.wallpaperMotion,
    savedThemes: [],
    logoStyle: t.logoStyle,
    logoPalette: t.logoPalette,
  });
}
