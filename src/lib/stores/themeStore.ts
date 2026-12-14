import { writable } from "svelte/store";
import { prefersReducedMotion } from "../motion/easing";
import { isTauri } from "../platform";

export type Theme = "dark" | "light";
export type ThemePreference = "system" | Theme;

export const THEME_STORAGE_KEY = "gitpulse_theme_preference";
export const THEME_CHANGED_EVENT = "waylode:theme-changed";

function systemTheme(): Theme {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return "dark";
  }
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

function parsePreference(raw: string | null): ThemePreference | null {
  if (raw === "light" || raw === "dark" || raw === "system") return raw;
  return null;
}

function readPreference(): ThemePreference {
  if (typeof localStorage === "undefined") return "system";
  try {
    return parsePreference(localStorage.getItem(THEME_STORAGE_KEY)) ?? "system";
  } catch {
    /* ignore quota / private-mode failures */
  }
  return "system";
}

function persist(preference: ThemePreference) {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(THEME_STORAGE_KEY, preference);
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

export interface ThemeStoreDeps {
  tauri?: boolean;
  emitTheme?: (theme: Theme) => Promise<void> | void;
  listenTheme?: (handler: (theme: Theme) => void) => Promise<() => void>;
}

export function createThemeStore(deps: ThemeStoreDeps = {}) {
  let preference = readPreference();
  const preferenceState = writable<ThemePreference>(preference);
  const initial = preference === "system" ? systemTheme() : preference;
  // First paint applies directly — there is nothing to crossfade from.
  applyResolved(initial);
  let currentResolved: Theme = initial;
  const { subscribe, set } = writable<Theme>(initial);

  const inTauri = deps.tauri ?? isTauri();

  function broadcastTheme(resolved: Theme) {
    if (deps.emitTheme) {
      void Promise.resolve(deps.emitTheme(resolved)).catch(() => {});
      return;
    }
    if (!inTauri) return;
    void import("@tauri-apps/api/event")
      .then(({ emit }) => emit(THEME_CHANGED_EVENT, resolved))
      .catch(() => {});
  }

  /** Re-renders the runtime theme without touching stored preference state. */
  function resolveTo(resolved: Theme, broadcast = true) {
    currentResolved = resolved;
    applyWithTransition(resolved);
    set(resolved);
    if (broadcast) broadcastTheme(resolved);
  }

  function apply(nextPreference: ThemePreference, options: { persist?: boolean; broadcast?: boolean } = {}) {
    preference = nextPreference;
    preferenceState.set(preference);
    // Only an explicit user selection is durable; OS flips re-resolve at
    // runtime through the listener below instead of rewriting "system" on
    // every event.
    if (options.persist !== false) {
      persist(preference);
    }
    resolveTo(
      preference === "system" ? systemTheme() : preference,
      options.broadcast !== false,
    );
  }

  // A module-singleton store lives as long as the webview, so these listeners
  // are never torn down: there is no second consumer to leak into and no
  // lifetime that outlives the document they watch.
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => {
      if (preference === "system") resolveTo(systemTheme(), true);
    };
    if (typeof media.addEventListener === "function") {
      media.addEventListener("change", onChange);
    } else if (typeof media.addListener === "function") {
      media.addListener(onChange);
    }
  }

  // Cross-window localStorage sync (works across browser tabs and same-origin webviews).
  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event: StorageEvent) => {
      if (event.key !== THEME_STORAGE_KEY) return;
      const synced = parsePreference(event.newValue);
      if (!synced) return;
      apply(synced, { persist: false, broadcast: false });
    });
  }

  // Cross-window Tauri event sync (keeps main, detached popouts, and StatusApp in sync).
  const handleExternalTheme = (incoming: Theme) => {
    if (incoming !== "dark" && incoming !== "light") return;
    const stored = readPreference();
    if (stored !== preference) {
      preference = stored;
      preferenceState.set(preference);
    }
    if (incoming !== currentResolved) {
      resolveTo(incoming, false);
    }
  };

  if (deps.listenTheme) {
    void deps.listenTheme(handleExternalTheme).catch(() => {});
  } else if (inTauri) {
    void import("@tauri-apps/api/event")
      .then(({ listen }) =>
        listen<string>(THEME_CHANGED_EVENT, ({ payload }) => {
          if (payload === "dark" || payload === "light") {
            handleExternalTheme(payload);
          }
        }),
      )
      .catch(() => {});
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
