import { writable, type Readable } from "svelte/store";
import { prefersReducedMotion } from "../motion/easing";

export type Theme = "dark" | "light";
export type ThemePreference = "system" | "diurnal" | Theme;
export type DiurnalPhase = "dawn" | "day" | "dusk" | "night";

export interface DiurnalSchedule {
  readonly dawn: string;
  readonly day: string;
  readonly dusk: string;
  readonly night: string;
}

export const DEFAULT_DIURNAL_SCHEDULE: DiurnalSchedule = {
  dawn: "06:00",
  day: "09:00",
  dusk: "18:00",
  night: "21:00",
};

const STORAGE_KEY = "gitpulse_theme_preference";
const DIURNAL_STORAGE_KEY = "gitpulse_diurnal_schedule";
const MINUTES_PER_DAY = 24 * 60;

/** Parses a 24-hour `HH:MM` clock string into minutes since midnight, or null if invalid. */
export function parseClockMinutes(value: unknown): number | null {
  if (typeof value !== "string") return null;
  const match = /^(\d{2}):(\d{2})$/.exec(value.trim());
  if (!match) return null;
  const hours = Number(match[1]);
  const minutes = Number(match[2]);
  if (!Number.isInteger(hours) || !Number.isInteger(minutes)) return null;
  if (hours < 0 || hours > 23 || minutes < 0 || minutes > 59) return null;
  return hours * 60 + minutes;
}

/** Validates and normalizes a diurnal schedule; enforces `dawn < day < dusk < night`. */
export function normalizeDiurnalSchedule(
  raw: unknown,
  fallback: DiurnalSchedule = DEFAULT_DIURNAL_SCHEDULE,
): DiurnalSchedule {
  if (typeof raw !== "object" || raw === null) return fallback;
  const candidate = raw as Readonly<Record<string, unknown>>;
  const next: DiurnalSchedule = {
    dawn: parseClockMinutes(candidate.dawn) !== null ? String(candidate.dawn).trim() : fallback.dawn,
    day: parseClockMinutes(candidate.day) !== null ? String(candidate.day).trim() : fallback.day,
    dusk: parseClockMinutes(candidate.dusk) !== null ? String(candidate.dusk).trim() : fallback.dusk,
    night: parseClockMinutes(candidate.night) !== null ? String(candidate.night).trim() : fallback.night,
  };
  const dawn = parseClockMinutes(next.dawn)!;
  const day = parseClockMinutes(next.day)!;
  const dusk = parseClockMinutes(next.dusk)!;
  const night = parseClockMinutes(next.night)!;
  if (dawn < day && day < dusk && dusk < night) return next;
  return fallback;
}

/** Determines which diurnal phase `now` falls into under `schedule`. */
export function resolveDiurnalPhase(now: Date, schedule: DiurnalSchedule): DiurnalPhase {
  const minutes = now.getHours() * 60 + now.getMinutes();
  const dawn = parseClockMinutes(schedule.dawn) ?? 360;
  const day = parseClockMinutes(schedule.day) ?? 540;
  const dusk = parseClockMinutes(schedule.dusk) ?? 1080;
  const night = parseClockMinutes(schedule.night) ?? 1260;
  if (minutes >= dawn && minutes < day) return "dawn";
  if (minutes >= day && minutes < dusk) return "day";
  if (minutes >= dusk && minutes < night) return "dusk";
  return "night";
}

/** Maps a diurnal phase to light (dawn/day) or dark (dusk/night) appearance. */
export function diurnalPhaseToTheme(phase: DiurnalPhase): Theme {
  return phase === "dawn" || phase === "day" ? "light" : "dark";
}

/**
 * Milliseconds until the next Dawn, Day, Dusk, or Night boundary after `now`.
 * Used to schedule a single `setTimeout` with zero polling intervals.
 */
export function msUntilNextDiurnalBoundary(now: Date, schedule: DiurnalSchedule): number {
  const boundaries = [
    parseClockMinutes(schedule.dawn) ?? 360,
    parseClockMinutes(schedule.day) ?? 540,
    parseClockMinutes(schedule.dusk) ?? 1080,
    parseClockMinutes(schedule.night) ?? 1260,
  ].sort((a, b) => a - b);

  const nowMs =
    ((now.getHours() * 60 + now.getMinutes()) * 60 + now.getSeconds()) * 1000 +
    now.getMilliseconds();

  for (const boundaryMin of boundaries) {
    const boundaryMs = boundaryMin * 60_000;
    if (boundaryMs > nowMs) return Math.max(1000, boundaryMs - nowMs);
  }
  const tomorrowDawnMs = (MINUTES_PER_DAY + boundaries[0]) * 60_000;
  return Math.max(1000, tomorrowDawnMs - nowMs);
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
    if (raw === "light" || raw === "dark" || raw === "system" || raw === "diurnal") return raw;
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

function readDiurnalSchedule(): DiurnalSchedule {
  if (typeof localStorage === "undefined") return DEFAULT_DIURNAL_SCHEDULE;
  try {
    const raw = localStorage.getItem(DIURNAL_STORAGE_KEY);
    if (!raw) return DEFAULT_DIURNAL_SCHEDULE;
    return normalizeDiurnalSchedule(JSON.parse(raw), DEFAULT_DIURNAL_SCHEDULE);
  } catch {
    /* ignore quota / malformed JSON */
  }
  return DEFAULT_DIURNAL_SCHEDULE;
}

function persistDiurnalSchedule(schedule: DiurnalSchedule) {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(DIURNAL_STORAGE_KEY, JSON.stringify(schedule));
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

export interface ThemeStoreOptions {
  /** Clock provider for deterministic testing. Defaults to `() => new Date()`. */
  readonly now?: () => Date;
}

export function createThemeStore(options: ThemeStoreOptions = {}) {
  const now = options.now ?? (() => new Date());
  let preference = readPreference();
  let schedule = readDiurnalSchedule();
  let currentPhase = resolveDiurnalPhase(now(), schedule);
  let boundaryTimer: ReturnType<typeof setTimeout> | null = null;

  const preferenceState = writable<ThemePreference>(preference);
  const diurnalScheduleState = writable<DiurnalSchedule>(schedule);
  const diurnalPhaseState = writable<DiurnalPhase>(currentPhase);

  function resolvePreference(pref: ThemePreference): Theme {
    if (pref === "system") return systemTheme();
    if (pref === "diurnal") return diurnalPhaseToTheme(resolveDiurnalPhase(now(), schedule));
    return pref;
  }

  let currentResolved: Theme = resolvePreference(preference);
  // First paint applies directly — there is nothing to crossfade from.
  applyResolved(currentResolved);
  const { subscribe, set } = writable<Theme>(currentResolved);

  /** Re-renders the runtime theme without touching stored preference state. */
  function resolveTo(resolved: Theme) {
    currentResolved = resolved;
    applyWithTransition(resolved);
    set(resolved);
  }

  function clearBoundaryTimer() {
    if (boundaryTimer !== null) {
      clearTimeout(boundaryTimer);
      boundaryTimer = null;
    }
  }

  function syncDiurnal(transition: boolean) {
    const nextPhase = resolveDiurnalPhase(now(), schedule);
    if (nextPhase !== currentPhase) {
      currentPhase = nextPhase;
      diurnalPhaseState.set(currentPhase);
    }
    const nextTheme = diurnalPhaseToTheme(nextPhase);
    if (preference === "diurnal") {
      if (transition && nextTheme !== currentResolved) {
        resolveTo(nextTheme);
      } else if (!transition) {
        currentResolved = nextTheme;
        set(nextTheme);
      }
      scheduleNextBoundary();
    }
  }

  function scheduleNextBoundary() {
    clearBoundaryTimer();
    if (preference !== "diurnal") return;
    const delayMs = msUntilNextDiurnalBoundary(now(), schedule);
    boundaryTimer = setTimeout(() => {
      boundaryTimer = null;
      syncDiurnal(true);
    }, delayMs);
  }

  function apply(nextPreference: ThemePreference) {
    preference = nextPreference;
    preferenceState.set(preference);
    // Only an explicit user selection is durable; OS flips and diurnal boundary
    // ticks re-resolve at runtime without rewriting stored preference.
    persist(preference);
    if (preference === "diurnal") {
      currentPhase = resolveDiurnalPhase(now(), schedule);
      diurnalPhaseState.set(currentPhase);
      resolveTo(diurnalPhaseToTheme(currentPhase));
      scheduleNextBoundary();
    } else {
      clearBoundaryTimer();
      resolveTo(resolvePreference(preference));
    }
  }

  function setDiurnalSchedule(partial: Partial<DiurnalSchedule>): DiurnalSchedule {
    const next = normalizeDiurnalSchedule({ ...schedule, ...partial }, schedule);
    if (
      next.dawn === schedule.dawn &&
      next.day === schedule.day &&
      next.dusk === schedule.dusk &&
      next.night === schedule.night
    ) {
      return schedule;
    }
    schedule = next;
    diurnalScheduleState.set(schedule);
    persistDiurnalSchedule(schedule);
    const nextPhase = resolveDiurnalPhase(now(), schedule);
    currentPhase = nextPhase;
    diurnalPhaseState.set(currentPhase);
    if (preference === "diurnal") {
      const nextTheme = diurnalPhaseToTheme(nextPhase);
      if (nextTheme !== currentResolved) resolveTo(nextTheme);
      scheduleNextBoundary();
    }
    return schedule;
  }

  if (preference === "diurnal") {
    scheduleNextBoundary();
  }

  // A module-singleton store lives as long as the webview, so these listeners
  // stay registered until `dispose()` is called (used by tests).
  let removeMediaListener: (() => void) | null = null;
  if (typeof window !== "undefined" && typeof window.matchMedia === "function") {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = () => {
      if (preference === "system") resolveTo(systemTheme());
    };
    if (typeof media.addEventListener === "function") {
      media.addEventListener("change", onChange);
      removeMediaListener = () => media.removeEventListener?.("change", onChange);
    } else if (typeof media.addListener === "function") {
      media.addListener(onChange);
      removeMediaListener = () => media.removeListener?.(onChange);
    }
  }

  let removeVisibilityListener: (() => void) | null = null;
  if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
    const onVisibility = () => {
      if (document.visibilityState !== "hidden" && preference === "diurnal") {
        syncDiurnal(true);
      }
    };
    document.addEventListener("visibilitychange", onVisibility);
    removeVisibilityListener = () => document.removeEventListener("visibilitychange", onVisibility);
  }

  return {
    subscribe,
    preferenceState: { subscribe: preferenceState.subscribe } as Readable<ThemePreference>,
    diurnalSchedule: { subscribe: diurnalScheduleState.subscribe } as Readable<DiurnalSchedule>,
    diurnalPhase: { subscribe: diurnalPhaseState.subscribe } as Readable<DiurnalPhase>,
    toggle: () => {
      const current = resolvePreference(preference);
      apply(current === "dark" ? "light" : "dark");
    },
    setTheme: (theme: Theme) => apply(theme),
    setPreference: (next: ThemePreference) => apply(next),
    preference: () => preference,
    getDiurnalSchedule: () => schedule,
    setDiurnalSchedule,
    dispose: () => {
      clearBoundaryTimer();
      removeMediaListener?.();
      removeVisibilityListener?.();
    },
  };
}

export const themeStore = createThemeStore();
