import { writable } from "svelte/store";
import { prefersReducedMotion } from "../motion/easing";
import { isTauri } from "../platform";
import {
  pushAppearanceUpdate,
  subscribeAppearance,
  type AppearanceSnapshot,
} from "../desktop/appearanceSync";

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

  function applyLocal(nextPreference: ThemePreference, broadcastToRust: boolean) {
    preference = nextPreference;
    preferenceState.set(preference);
    // Only an explicit user selection is durable; OS flips re-resolve at
    // runtime through the listener below instead of rewriting "system" on
    // every event.
    persist(preference);
    const resolved = preference === "system" ? systemTheme() : preference;
    resolveTo(resolved);
    if (broadcastToRust && isTauri()) {
      void pushAppearanceUpdate({
        themePreference: preference,
        resolvedTheme: resolved,
      });
    }
  }

  function applySnapshot(snapshot: AppearanceSnapshot) {
    const nextPref: ThemePreference =
      snapshot.themePreference === "light" ||
      snapshot.themePreference === "dark" ||
      snapshot.themePreference === "system"
        ? snapshot.themePreference
        : "system";
    preference = nextPref;
    preferenceState.set(preference);
    persist(preference);
    const resolved: Theme =
      nextPref === "system"
        ? systemTheme()
        : snapshot.resolvedTheme === "light" || snapshot.resolvedTheme === "dark"
          ? snapshot.resolvedTheme
          : nextPref;
    resolveTo(resolved);
  }

  // A module-singleton store lives as long as the webview, so this listener
  // is never torn down: there is no second consumer to leak into and no
  // lifetime that outlives the document it watches.
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => {
      if (preference === "system") {
        const resolved = systemTheme();
        resolveTo(resolved);
        if (isTauri()) {
          void pushAppearanceUpdate({
            themePreference: "system",
            resolvedTheme: resolved,
          });
        }
      }
    };
    if (typeof media.addEventListener === "function") {
      media.addEventListener("change", onChange);
    } else if (typeof media.addListener === "function") {
      media.addListener(onChange);
    }
  }

  // Browser-only fallback: keep secondary tabs/harnesses in sync when Tauri IPC is absent.
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key !== STORAGE_KEY) return;
      const next = readPreference();
      if (next !== preference) {
        applyLocal(next, false);
      }
    });
  }

  let stopNativeSync: (() => void) | null = null;
  function connectNativeSync(): () => void {
    if (!isTauri()) return () => {};
    if (!stopNativeSync) {
      stopNativeSync = subscribeAppearance(applySnapshot);
    }
    return () => {
      stopNativeSync?.();
      stopNativeSync = null;
    };
  }

  // Auto-connect in Tauri windows so main and auxiliary windows stay synchronized.
  if (isTauri()) {
    connectNativeSync();
  }

  return {
    subscribe,
    preferenceState: { subscribe: preferenceState.subscribe },
    toggle: () => {
      const current = preference === "system" ? systemTheme() : preference;
      applyLocal(current === "dark" ? "light" : "dark", true);
    },
    setTheme: (theme: Theme) => applyLocal(theme, true),
    setPreference: (next: ThemePreference) => applyLocal(next, true),
    preference: () => preference,
    applySnapshot,
    connectNativeSync,
  };
}

export const themeStore = createThemeStore();
