import { writable } from "svelte/store";
import { prefersReducedMotion } from "../motion/easing";
import { isTauri } from "../platform";
import {
  getAppearanceState,
  listenAppearanceChanged,
  type AppearanceSnapshot,
  type AppearanceStatePatch,
} from "../ui/appearance/appearanceState";
import { setAppearanceState } from "../ui/appearance/appearanceSync";

export type Theme = "dark" | "light";
export type ThemePreference = "system" | Theme;

export const THEME_STORAGE_KEY = "gitpulse_theme_preference";
const STORAGE_KEY = THEME_STORAGE_KEY;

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

export interface ThemeStoreDeps {
  readonly tauri?: boolean;
  readonly getState?: () => Promise<AppearanceSnapshot | null>;
  readonly setState?: (patch: AppearanceStatePatch) => Promise<AppearanceSnapshot | null>;
  readonly subscribe?: (handler: (snapshot: AppearanceSnapshot) => void) => Promise<() => void>;
}

export function createThemeStore(deps: ThemeStoreDeps = {}) {
  let preference = readPreference();
  const preferenceState = writable<ThemePreference>(preference);
  const initial = preference === "system" ? systemTheme() : preference;
  // First paint applies directly — there is nothing to crossfade from.
  applyResolved(initial);
  const { subscribe, set } = writable<Theme>(initial);

  const inTauri = deps.tauri ?? isTauri();
  const getStateFn = deps.getState ?? getAppearanceState;
  const setStateFn = deps.setState ?? setAppearanceState;
  const subscribeFn = deps.subscribe ?? listenAppearanceChanged;
  let lastSeq = 0;

  /** Re-renders the runtime theme without touching stored preference state. */
  function resolveTo(resolved: Theme) {
    applyWithTransition(resolved);
    set(resolved);
  }

  function pushToBackend(nextPreference: ThemePreference, resolved: Theme) {
    if (!inTauri) return;
    void setStateFn({ themePreference: nextPreference, resolvedTheme: resolved })
      .then((snapshot) => {
        if (snapshot && snapshot.seq > lastSeq) {
          lastSeq = snapshot.seq;
        }
      })
      .catch(() => {});
  }

  function applyRemote(nextPreference: ThemePreference, fallbackResolved?: Theme) {
    const resolved = nextPreference === "system" ? systemTheme() : nextPreference;
    const target = nextPreference === "system" ? resolved : (fallbackResolved ?? resolved);
    if (nextPreference !== preference) {
      preference = nextPreference;
      preferenceState.set(preference);
      persist(preference);
    }
    resolveTo(target);
  }

  function apply(nextPreference: ThemePreference) {
    preference = nextPreference;
    preferenceState.set(preference);
    // Only an explicit user selection is durable; OS flips re-resolve at
    // runtime through the listener below instead of rewriting "system" on
    // every event.
    persist(preference);
    const resolved = preference === "system" ? systemTheme() : preference;
    resolveTo(resolved);
    pushToBackend(preference, resolved);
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
        pushToBackend(preference, resolved);
      }
    };
    if (typeof media.addEventListener === "function") {
      media.addEventListener("change", onChange);
    } else if (typeof media.addListener === "function") {
      media.addListener(onChange);
    }
  }

  if (inTauri) {
    const acceptSnapshot = (snapshot: AppearanceSnapshot) => {
      if (snapshot.seq <= lastSeq) return;
      lastSeq = snapshot.seq;
      applyRemote(snapshot.themePreference, snapshot.resolvedTheme);
    };
    void subscribeFn(acceptSnapshot).catch(() => {});
    void getStateFn()
      .then((snapshot) => {
        if (snapshot && snapshot.seq > 0) {
          acceptSnapshot(snapshot);
        } else {
          // Rust has not been initialized yet (first window boot); seed it
          // with this window's persisted preference.
          pushToBackend(preference, preference === "system" ? systemTheme() : preference);
        }
      })
      .catch(() => {});
  } else if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key !== STORAGE_KEY) return;
      const refreshed = readPreference();
      if (refreshed !== preference) {
        preference = refreshed;
        preferenceState.set(preference);
      }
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
