import { writable } from "svelte/store";
import { prefersReducedMotion } from "../motion/easing";

export type Theme = "dark" | "light";
export type ThemePreference = "system" | "schedule" | Theme;

/** Local 24-hour HH:MM boundaries for automatic Day (light) / Night (dark) switching. */
export interface ThemeSchedule {
  readonly dayStart: string;
  readonly nightStart: string;
}

export const DEFAULT_THEME_SCHEDULE: ThemeSchedule = {
  dayStart: "07:00",
  nightStart: "19:00",
};

const STORAGE_KEY = "gitpulse_theme_preference";
const SCHEDULE_STORAGE_KEY = "gitpulse_theme_schedule";
const HHMM_RE = /^([01]\d|2[0-3]):([0-5]\d)$/;
const MS_PER_DAY = 24 * 60 * 60 * 1000;

/** Parses a 24-hour `HH:MM` string into minutes since midnight (`0..1439`), or `null` if invalid. */
export function parseScheduleMinutes(hhmm: string): number | null {
  const match = HHMM_RE.exec(hhmm.trim());
  if (!match) return null;
  return Number(match[1]) * 60 + Number(match[2]);
}

/** Sanitizes an untrusted schedule object into valid `HH:MM` local times. */
export function sanitizeThemeSchedule(raw: unknown): ThemeSchedule {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return { ...DEFAULT_THEME_SCHEDULE };
  }
  const record = raw as Record<string, unknown>;
  const dayStart =
    typeof record.dayStart === "string" && parseScheduleMinutes(record.dayStart) !== null
      ? record.dayStart.trim()
      : DEFAULT_THEME_SCHEDULE.dayStart;
  const nightStart =
    typeof record.nightStart === "string" && parseScheduleMinutes(record.nightStart) !== null
      ? record.nightStart.trim()
      : DEFAULT_THEME_SCHEDULE.nightStart;
  return { dayStart, nightStart };
}

/** Resolves whether `now` falls in the configured Day (`"light"`) or Night (`"dark"`) window. */
export function resolveScheduledTheme(schedule: ThemeSchedule, now: Date = new Date()): Theme {
  const dayMin = parseScheduleMinutes(schedule.dayStart) ?? 7 * 60;
  const nightMin = parseScheduleMinutes(schedule.nightStart) ?? 19 * 60;
  if (dayMin === nightMin) return "dark";
  const nowMin = now.getHours() * 60 + now.getMinutes();
  if (dayMin < nightMin) {
    return nowMin >= dayMin && nowMin < nightMin ? "light" : "dark";
  }
  return nowMin >= dayMin || nowMin < nightMin ? "light" : "dark";
}

/** Milliseconds until the next local `dayStart` or `nightStart` boundary (at least 1s). */
export function msUntilNextScheduleBoundary(schedule: ThemeSchedule, now: Date = new Date()): number {
  const dayMin = parseScheduleMinutes(schedule.dayStart) ?? 7 * 60;
  const nightMin = parseScheduleMinutes(schedule.nightStart) ?? 19 * 60;
  const nowMs =
    ((now.getHours() * 60 + now.getMinutes()) * 60 + now.getSeconds()) * 1000 +
    now.getMilliseconds();
  const candidates = [dayMin * 60_000, nightMin * 60_000].map((boundaryMs) =>
    boundaryMs > nowMs ? boundaryMs - nowMs : boundaryMs + MS_PER_DAY - nowMs,
  );
  return Math.max(1000, Math.min(...candidates));
}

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
    if (raw === "light" || raw === "dark" || raw === "system" || raw === "schedule") return raw;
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

function readSchedule(): ThemeSchedule {
  if (typeof localStorage === "undefined") return { ...DEFAULT_THEME_SCHEDULE };
  try {
    const raw = localStorage.getItem(SCHEDULE_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_THEME_SCHEDULE };
    return sanitizeThemeSchedule(JSON.parse(raw));
  } catch {
    /* ignore quota / private-mode / corrupt JSON failures */
  }
  return { ...DEFAULT_THEME_SCHEDULE };
}

function persistSchedule(schedule: ThemeSchedule) {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(SCHEDULE_STORAGE_KEY, JSON.stringify(schedule));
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
  let schedule = readSchedule();
  const preferenceState = writable<ThemePreference>(preference);
  const scheduleState = writable<ThemeSchedule>(schedule);

  function resolvePreference(pref: ThemePreference): Theme {
    if (pref === "system") return systemTheme();
    if (pref === "schedule") return resolveScheduledTheme(schedule);
    return pref;
  }

  const initial = resolvePreference(preference);
  // First paint applies directly — there is nothing to crossfade from.
  applyResolved(initial);
  const { subscribe, set } = writable<Theme>(initial);

  let scheduleTimer: ReturnType<typeof setTimeout> | null = null;

  function clearScheduleTimer() {
    if (scheduleTimer !== null) {
      clearTimeout(scheduleTimer);
      scheduleTimer = null;
    }
  }

  /** Re-renders the runtime theme without touching stored preference state. */
  function resolveTo(resolved: Theme) {
    applyWithTransition(resolved);
    set(resolved);
  }

  /** Arms a single boundary timer for the next dayStart / nightStart switch. */
  function armScheduleTimer() {
    clearScheduleTimer();
    if (preference !== "schedule") return;
    const delay = msUntilNextScheduleBoundary(schedule);
    scheduleTimer = setTimeout(() => {
      scheduleTimer = null;
      if (preference !== "schedule") return;
      resolveTo(resolveScheduledTheme(schedule));
      armScheduleTimer();
    }, delay);
  }

  if (preference === "schedule") {
    armScheduleTimer();
  }

  function apply(nextPreference: ThemePreference) {
    preference = nextPreference;
    preferenceState.set(preference);
    // Only an explicit user selection is durable; OS flips and schedule ticks
    // re-resolve at runtime without rewriting the stored preference.
    persist(preference);
    resolveTo(resolvePreference(preference));
    armScheduleTimer();
  }

  function setSchedule(next: Partial<ThemeSchedule>) {
    schedule = sanitizeThemeSchedule({ ...schedule, ...next });
    scheduleState.set(schedule);
    persistSchedule(schedule);
    if (preference === "schedule") {
      resolveTo(resolveScheduledTheme(schedule));
      armScheduleTimer();
    }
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

  return {
    subscribe,
    preferenceState: { subscribe: preferenceState.subscribe },
    scheduleState: { subscribe: scheduleState.subscribe },
    toggle: () => {
      const current = resolvePreference(preference);
      apply(current === "dark" ? "light" : "dark");
    },
    setTheme: (theme: Theme) => apply(theme),
    setPreference: (next: ThemePreference) => apply(next),
    preference: () => preference,
    schedule: () => schedule,
    setSchedule,
    dispose: clearScheduleTimer,
  };
}

export const themeStore = createThemeStore();
