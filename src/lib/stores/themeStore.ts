import { derived, get } from "svelte/store";
import { createInterfaceStore, interfaceStore, type InterfaceStore } from "./interfaceStore";
import type { Theme, ThemePreference } from "./themeRuntime";

export type { Theme, ThemePreference } from "./themeRuntime";

/**
 * Thin facade over `interfaceStore.themePreference` and
 * `interfaceStore.resolvedTheme`.
 *
 * `interfaceStore` owns persistence (migrating legacy
 * `gitpulse_theme_preference` once on first read), synchronous first-paint
 * `document.documentElement` class application, `matchMedia` OS tracking, and
 * View Transitions crossfades. This facade preserves the existing `themeStore`
 * public API for Svelte components and callers.
 */
export function createThemeStore(backing: InterfaceStore = createInterfaceStore()) {
  const preferenceState = derived(backing, (prefs): ThemePreference => prefs.themePreference);

  return {
    subscribe: backing.resolvedTheme.subscribe,
    preferenceState: { subscribe: preferenceState.subscribe },
    toggle: () => {
      const current = get(backing.resolvedTheme);
      backing.setThemePreference(current === "dark" ? "light" : "dark");
    },
    setTheme: (theme: Theme) => backing.setThemePreference(theme),
    setPreference: (next: ThemePreference) => backing.setThemePreference(next),
    preference: () => get(backing).themePreference,
  };
}

export const themeStore = createThemeStore(interfaceStore);
