import { derived, writable, type Readable } from "svelte/store";
import { prefersReducedMotion } from "../motion/easing";
import { isDiurnalPhase, type DiurnalPhase } from "../ui/appearance/themeSchema";

export type { DiurnalPhase };
export type Theme = "dark" | "light";
export type ThemePreference = "system" | Theme;

export type DiurnalScheduleMode = "manual-hours" | "solar";

export interface DiurnalHours {
  readonly dawn: number;
  readonly day: number;
  readonly dusk: number;
  readonly night: number;
}

export interface CityLatitudePreset {
  readonly id: string;
  readonly label: string;
  readonly latitude: number;
}

/**
 * Opt-in manual city latitude presets for local sunrise/sunset calculation.
 * Waylode never reads GPS coordinates or performs IP geolocation.
 */
export const CITY_LATITUDE_PRESETS: readonly CityLatitudePreset[] = [
  { id: "seattle", label: "Seattle", latitude: 47.61 },
  { id: "san-francisco", label: "San Francisco", latitude: 37.77 },
  { id: "new-york", label: "New York", latitude: 40.71 },
  { id: "london", label: "London", latitude: 51.51 },
  { id: "oslo", label: "Oslo", latitude: 59.91 },
  { id: "tokyo", label: "Tokyo", latitude: 35.68 },
  { id: "sydney", label: "Sydney", latitude: -33.87 },
];

export interface DiurnalScheduleConfig {
  readonly mode: DiurnalScheduleMode;
  readonly hours: DiurnalHours;
  readonly cityId: string | null;
  readonly latitude: number | null;
}

export const DEFAULT_DIURNAL_HOURS: DiurnalHours = {
  dawn: 6,
  day: 8,
  dusk: 18,
  night: 20,
};

export const DEFAULT_DIURNAL_SCHEDULE: DiurnalScheduleConfig = {
  mode: "solar",
  hours: DEFAULT_DIURNAL_HOURS,
  cityId: "seattle",
  latitude: 47.61,
};

const STORAGE_KEY = "gitpulse_theme_preference";
const DIURNAL_STORAGE_KEY = "waylode_diurnal_schedule";
const MAX_TIMEOUT_MS = 12 * 60 * 60 * 1000;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function dayOfYear(date: Date): number {
  const start = new Date(date.getFullYear(), 0, 0);
  const diff = date.getTime() - start.getTime();
  return Math.max(1, Math.min(366, Math.floor(diff / 86_400_000)));
}

/**
 * Computes approximate local sunrise/sunset phase boundaries (in fractional
 * local hours 0..24) from `date` and a user-supplied `latitude` (-66..66).
 * Pure math: never touches geolocation or network APIs.
 */
export function computeSolarPhaseHours(date: Date, latitude: number): DiurnalHours {
  const latDeg = clamp(Number.isFinite(latitude) ? latitude : 47.61, -66, 66);
  const latRad = (latDeg * Math.PI) / 180;
  const n = dayOfYear(date);
  const declRad = ((23.44 * Math.PI) / 180) * Math.sin(((2 * Math.PI) / 365) * (284 + n));
  const cosHourAngle = clamp(-Math.tan(latRad) * Math.tan(declRad), -0.96, 0.96);
  const halfDayHours = (Math.acos(cosHourAngle) * 12) / Math.PI;
  const sunrise = 12 - halfDayHours;
  const sunset = 12 + halfDayHours;
  const dawn = Number(clamp(sunrise - 0.75, 2, 10).toFixed(2));
  const day = Number(clamp(sunrise + 0.5, dawn + 0.5, 11.5).toFixed(2));
  const dusk = Number(clamp(sunset - 0.5, 13, 22).toFixed(2));
  const night = Number(clamp(sunset + 0.75, dusk + 0.5, 23.5).toFixed(2));
  return { dawn, day, dusk, night };
}

/** Sanitizes manual diurnal schedule hours so boundaries stay strictly increasing in 0..24. */
export function sanitizeDiurnalHours(raw: Partial<DiurnalHours> | undefined): DiurnalHours {
  const dawn = clamp(typeof raw?.dawn === "number" && Number.isFinite(raw.dawn) ? raw.dawn : DEFAULT_DIURNAL_HOURS.dawn, 1, 10);
  const day = clamp(typeof raw?.day === "number" && Number.isFinite(raw.day) ? raw.day : DEFAULT_DIURNAL_HOURS.day, dawn + 0.5, 12);
  const dusk = clamp(typeof raw?.dusk === "number" && Number.isFinite(raw.dusk) ? raw.dusk : DEFAULT_DIURNAL_HOURS.dusk, day + 1, 22);
  const night = clamp(typeof raw?.night === "number" && Number.isFinite(raw.night) ? raw.night : DEFAULT_DIURNAL_HOURS.night, dusk + 0.5, 23.75);
  return { dawn, day, dusk, night };
}

/** Resolves effective 4-phase boundary hours for `date` under `config`. */
export function resolveDiurnalHours(date: Date, config: DiurnalScheduleConfig): DiurnalHours {
  if (config.mode === "solar" && config.latitude !== null && Number.isFinite(config.latitude)) {
    return computeSolarPhaseHours(date, config.latitude);
  }
  return sanitizeDiurnalHours(config.hours);
}

/** Resolves the active diurnal phase (`dawn`, `day`, `dusk`, `night`) for `date`. */
export function resolveDiurnalPhase(date: Date, config: DiurnalScheduleConfig): DiurnalPhase {
  const hours = resolveDiurnalHours(date, config);
  const current = date.getHours() + date.getMinutes() / 60 + date.getSeconds() / 3600;
  if (current < hours.dawn) return "night";
  if (current < hours.day) return "dawn";
  if (current < hours.dusk) return "day";
  if (current < hours.night) return "dusk";
  return "night";
}

/**
 * Computes exact milliseconds until the next diurnal phase boundary so the
 * state machine uses a single boundary timer with zero polling loops.
 */
export function msUntilNextPhaseBoundary(date: Date, config: DiurnalScheduleConfig): number {
  const hours = resolveDiurnalHours(date, config);
  const currentHours =
    date.getHours() + date.getMinutes() / 60 + date.getSeconds() / 3600 + date.getMilliseconds() / 3_600_000;
  const boundaries = [hours.dawn, hours.day, hours.dusk, hours.night];
  let nextHour = boundaries.find((b) => b > currentHours);
  let deltaHours: number;
  if (nextHour !== undefined) {
    deltaHours = nextHour - currentHours;
  } else {
    const tomorrow = new Date(date.getTime() + 86_400_000);
    const tomorrowHours = resolveDiurnalHours(tomorrow, config);
    deltaHours = 24 - currentHours + tomorrowHours.dawn;
  }
  return Math.max(1_000, Math.min(MAX_TIMEOUT_MS, Math.ceil(deltaHours * 3_600_000)));
}

/** Formats a fractional hour (e.g. `6.25`) as `06:15`. */
export function formatPhaseHour(hour: number): string {
  const clamped = clamp(Number.isFinite(hour) ? hour : 0, 0, 23.99);
  const h = Math.floor(clamped);
  const m = Math.round((clamped - h) * 60);
  const hh = String(m === 60 ? (h + 1) % 24 : h).padStart(2, "0");
  const mm = String(m === 60 ? 0 : m).padStart(2, "0");
  return `${hh}:${mm}`;
}

function readDiurnalSchedule(): DiurnalScheduleConfig {
  if (typeof localStorage === "undefined") return DEFAULT_DIURNAL_SCHEDULE;
  try {
    const raw = localStorage.getItem(DIURNAL_STORAGE_KEY);
    if (!raw) return DEFAULT_DIURNAL_SCHEDULE;
    const parsed = JSON.parse(raw) as Partial<DiurnalScheduleConfig>;
    const mode: DiurnalScheduleMode = parsed.mode === "manual-hours" ? "manual-hours" : "solar";
    const hours = sanitizeDiurnalHours(parsed.hours);
    const cityId =
      typeof parsed.cityId === "string" && CITY_LATITUDE_PRESETS.some((c) => c.id === parsed.cityId)
        ? parsed.cityId
        : null;
    const presetLat = cityId ? CITY_LATITUDE_PRESETS.find((c) => c.id === cityId)?.latitude ?? null : null;
    const latitude =
      typeof parsed.latitude === "number" && Number.isFinite(parsed.latitude)
        ? clamp(parsed.latitude, -66, 66)
        : presetLat;
    return { mode, hours, cityId, latitude };
  } catch {
    return DEFAULT_DIURNAL_SCHEDULE;
  }
}

function persistDiurnalSchedule(config: DiurnalScheduleConfig): void {
  if (typeof localStorage === "undefined") return;
  try {
    localStorage.setItem(DIURNAL_STORAGE_KEY, JSON.stringify(config));
  } catch {
    /* ignore quota / private-mode failures */
  }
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

export function createThemeStore(now: () => Date = () => new Date()) {
  let preference = readPreference();
  const preferenceState = writable<ThemePreference>(preference);
  const initial = preference === "system" ? systemTheme() : preference;
  // First paint applies directly — there is nothing to crossfade from.
  applyResolved(initial);
  const { subscribe, set } = writable<Theme>(initial);

  // 4-phase diurnal state machine driven by boundary timers (zero polling loops).
  let schedule = readDiurnalSchedule();
  const diurnalScheduleState = writable<DiurnalScheduleConfig>(schedule);
  const diurnalPhaseState = writable<DiurnalPhase>(resolveDiurnalPhase(now(), schedule));
  const previewPhaseState = writable<DiurnalPhase | null>(null);
  const effectiveDiurnalPhase: Readable<DiurnalPhase> = derived(
    [diurnalPhaseState, previewPhaseState],
    ([$live, $preview]) => $preview ?? $live,
  );

  let boundaryTimer: ReturnType<typeof setTimeout> | null = null;

  function armBoundaryTimer() {
    if (boundaryTimer !== null) {
      clearTimeout(boundaryTimer);
      boundaryTimer = null;
    }
    if (typeof setTimeout !== "function") return;
    const delay = msUntilNextPhaseBoundary(now(), schedule);
    boundaryTimer = setTimeout(() => {
      boundaryTimer = null;
      diurnalPhaseState.set(resolveDiurnalPhase(now(), schedule));
      armBoundaryTimer();
    }, delay);
    // Avoid keeping Node test processes alive on an unref-able timer.
    if (typeof boundaryTimer === "object" && boundaryTimer !== null && "unref" in boundaryTimer) {
      (boundaryTimer as { unref: () => void }).unref();
    }
  }

  function updateSchedule(next: DiurnalScheduleConfig) {
    schedule = {
      mode: next.mode,
      hours: sanitizeDiurnalHours(next.hours),
      cityId: next.cityId,
      latitude: next.latitude === null ? null : clamp(next.latitude, -66, 66),
    };
    diurnalScheduleState.set(schedule);
    persistDiurnalSchedule(schedule);
    diurnalPhaseState.set(resolveDiurnalPhase(now(), schedule));
    armBoundaryTimer();
  }

  armBoundaryTimer();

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

  return {
    subscribe,
    preferenceState: { subscribe: preferenceState.subscribe },
    diurnalPhase: { subscribe: diurnalPhaseState.subscribe },
    previewPhase: { subscribe: previewPhaseState.subscribe },
    effectiveDiurnalPhase,
    diurnalSchedule: { subscribe: diurnalScheduleState.subscribe },
    toggle: () => {
      const current = preference === "system" ? systemTheme() : preference;
      apply(current === "dark" ? "light" : "dark");
    },
    setTheme: (theme: Theme) => apply(theme),
    setPreference: (next: ThemePreference) => apply(next),
    preference: () => preference,
    setDiurnalSchedule: (patch: Partial<DiurnalScheduleConfig>) =>
      updateSchedule({ ...schedule, ...patch }),
    setCityPreset: (cityId: string) => {
      const preset = CITY_LATITUDE_PRESETS.find((c) => c.id === cityId);
      if (!preset) return;
      updateSchedule({
        ...schedule,
        mode: "solar",
        cityId: preset.id,
        latitude: preset.latitude,
      });
    },
    setCustomLatitude: (latitude: number) => {
      if (!Number.isFinite(latitude)) return;
      updateSchedule({
        ...schedule,
        mode: "solar",
        cityId: null,
        latitude: clamp(latitude, -66, 66),
      });
    },
    setManualHours: (hours: Partial<DiurnalHours>) => {
      updateSchedule({
        ...schedule,
        mode: "manual-hours",
        hours: sanitizeDiurnalHours({ ...schedule.hours, ...hours }),
      });
    },
    setPreviewPhase: (phase: DiurnalPhase | null) => {
      previewPhaseState.set(phase !== null && isDiurnalPhase(phase) ? phase : null);
    },
    recomputeDiurnalPhase: () => {
      diurnalPhaseState.set(resolveDiurnalPhase(now(), schedule));
      armBoundaryTimer();
    },
    disposeDiurnalTimer: () => {
      if (boundaryTimer !== null) {
        clearTimeout(boundaryTimer);
        boundaryTimer = null;
      }
    },
  };
}

export const themeStore = createThemeStore();
