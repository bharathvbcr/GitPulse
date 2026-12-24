// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable } from "svelte/store";
import { prefersReducedMotion } from "../motion/easing";

export type Theme = "dark" | "light";
export type ThemePreference = "system" | Theme;

const STORAGE_KEY = "gitpulse_theme_preference";

function systemTheme(): Theme {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return "dark";
  }
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

function readPreference(): ThemePreference {
  if (typeof localStorage === "undefined") return "system";
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw === "light" || raw === "dark" || raw === "system") return raw;
  } catch {
    /* ignore quota / private-mode failures */
  }
  return "system";
}

function persist(preference: ThemePreference) {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(STORAGE_KEY, preference);
  } catch {
    /* ignore quota / private-mode failures */
  }
}

function applyResolved(theme: Theme) {
  if (typeof document === "undefined") return;
  document.documentElement.classList.toggle("dark", theme === "dark");
  document.documentElement.classList.toggle("light", theme === "light");
}

type ViewTransitionDocument = Document & {
  startViewTransition?: (update: () => void) => ViewTransition;
};

/**
 * Crossfade the whole window when the webview supports the View Transitions
 * API (Safari/WebKit 18+); older runtimes just flip instantly. The canvas
 * repaint happens inside the transition callback, so nothing animates twice.
 */
function applyWithTransition(theme: Theme) {
  if (typeof document === "undefined") return;
  const doc = document as ViewTransitionDocument;
  // Asked through the shared helper rather than matchMedia directly, so the
  // in-app "reduce motion" preference silences the crossfade too. A private
  // media check here would have honoured the system and ignored the setting.
  const reduceMotion = prefersReducedMotion();
  if (typeof doc.startViewTransition !== "function" || reduceMotion) {
    applyResolved(theme);
    return;
  }
  const transition = doc.startViewTransition(() => applyResolved(theme));
  // `ready` rejects whenever the crossfade cannot begin: a flip that supersedes
  // this one inside the 220ms window skips it, and a window that is not being
  // rendered (minimised, occluded, hidden tab) never starts one at all. The
  // theme still lands through the update callback either way, so a skipped
  // crossfade is a normal outcome and not an error worth surfacing. `finished`
  // is deliberately left alone: per spec it rejects only when the update
  // callback itself throws, which would be a real defect and should stay loud.
  void transition.ready.catch(() => {});
}

export function createThemeStore() {
  let preference = readPreference();
  const preferenceState = writable<ThemePreference>(preference);
  const initial = preference === "system" ? systemTheme() : preference;
  // First paint applies directly — there is nothing to crossfade from.
  applyResolved(initial);
  const { subscribe, set } = writable<Theme>(initial);

  /** Re-renders the runtime theme without touching stored preference state. */
  function resolveTo(resolved: Theme) {
    applyWithTransition(resolved);
    set(resolved);
  }

  function apply(nextPreference: ThemePreference) {
    preference = nextPreference;
    preferenceState.set(preference);
    // Only an explicit user selection is durable; OS flips re-resolve at
    // runtime through the listener below instead of rewriting "system" on
    // every event.
    persist(preference);
    resolveTo(preference === "system" ? systemTheme() : preference);
  }

  // A module-singleton store lives as long as the webview, so this listener
  // is never torn down: there is no second consumer to leak into and no
  // lifetime that outlives the document it watches.
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => {
      if (preference === "system") resolveTo(systemTheme());
    };
    if (typeof media.addEventListener === "function") {
      media.addEventListener("change", onChange);
    } else if (typeof media.addListener === "function") {
      media.addListener(onChange);
    }
  }

  // Another window of this app (a detached pane) writes the preference to the
  // shared localStorage. The `storage` event fires only in the other windows,
  // so following it never writes back. A removed key means "system".
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key !== STORAGE_KEY) return;
      const next = event.newValue ?? "system";
      if (next !== "light" && next !== "dark" && next !== "system") return;
      if (next === preference) return;
      preference = next;
      preferenceState.set(preference);
      resolveTo(preference === "system" ? systemTheme() : preference);
    });
  }

  return {
    subscribe,
    preferenceState: { subscribe: preferenceState.subscribe },
    toggle: () => {
      const current = preference === "system" ? systemTheme() : preference;
      apply(current === "dark" ? "light" : "dark");
    },
    setTheme: (theme: Theme) => apply(theme),
    setPreference: (next: ThemePreference) => apply(next),
    preference: () => preference,
  };
}

export const themeStore = createThemeStore();
