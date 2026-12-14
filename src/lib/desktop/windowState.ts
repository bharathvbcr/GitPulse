/**
 * Remembering the window's size, position and maximized state.
 *
 * GitPulse persists nearly everything else about a session — open repository
 * tabs, the active view and its section, terminal dock height, Fleet state,
 * theme, recent repositories — and then opened at a fixed 1280×850 in the
 * middle of the primary display every single launch. On a multi-monitor desk
 * that means repositioning the window as the first act of every session.
 *
 * Deliberately hand-rolled rather than taking `tauri-plugin-window-state`: a
 * new dependency is a decision for the project to make, and the whole of what
 * that plugin does for this app is the hundred lines below.
 *
 * The restore is CLAMPED to a monitor that currently exists. A saved rectangle
 * is a statement about the display layout at the time it was saved, and
 * restoring it verbatim after a monitor is unplugged puts the window somewhere
 * the user cannot reach — the classic failure of naive window-state restore.
 */

import { invoke } from "../ipc/invoke";

const STORAGE_KEY = "gitpulse_window_state";

/** Physical pixels, as Tauri reports and accepts them. */
export interface WindowRect {
  x: number;
  y: number;
  width: number;
  height: number;
  maximized: boolean;
}

/** A monitor's usable area, in the same physical-pixel space as `WindowRect`. */
export interface MonitorArea {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** Smallest window we will ever restore; mirrors tauri.conf.json's minimums. */
export const MIN_WINDOW_WIDTH = 900;
export const MIN_WINDOW_HEIGHT = 600;

/** How much of the window must land on a monitor for the rect to be usable. */
const MIN_VISIBLE_PX = 80;

function isFiniteNumber(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

/**
 * Parses a stored rect, rejecting anything that is not a complete, finite one.
 *
 * A partially-valid rect is not better than none: restoring a window with a
 * NaN width is how an app opens invisible.
 */
export function parseWindowState(raw: string | null): WindowRect | null {
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return null;
    const candidate = parsed as Record<string, unknown>;
    if (
      !isFiniteNumber(candidate.x) ||
      !isFiniteNumber(candidate.y) ||
      !isFiniteNumber(candidate.width) ||
      !isFiniteNumber(candidate.height)
    ) {
      return null;
    }
    if (candidate.width <= 0 || candidate.height <= 0) return null;
    return {
      x: Math.round(candidate.x),
      y: Math.round(candidate.y),
      width: Math.round(candidate.width),
      height: Math.round(candidate.height),
      maximized: candidate.maximized === true,
    };
  } catch {
    return null;
  }
}

/** Whether `rect` overlaps `area` by enough to be grabbable. */
function overlaps(rect: WindowRect, area: MonitorArea): boolean {
  const overlapX =
    Math.min(rect.x + rect.width, area.x + area.width) - Math.max(rect.x, area.x);
  const overlapY =
    Math.min(rect.y + rect.height, area.y + area.height) - Math.max(rect.y, area.y);
  return overlapX >= MIN_VISIBLE_PX && overlapY >= MIN_VISIBLE_PX;
}

/**
 * A rect that is safe to apply given the monitors that exist right now.
 *
 * Returns null when there is nothing sensible to restore, which the caller
 * reads as "use the configured defaults" rather than as an error.
 */
export function clampToMonitors(
  rect: WindowRect | null,
  monitors: readonly MonitorArea[],
): WindowRect | null {
  if (!rect) return null;
  if (monitors.length === 0) return null;

  const width = Math.max(MIN_WINDOW_WIDTH, rect.width);
  const height = Math.max(MIN_WINDOW_HEIGHT, rect.height);
  const sized: WindowRect = { ...rect, width, height };

  if (monitors.some((monitor) => overlaps(sized, monitor))) return sized;

  // The saved monitor is gone. Centre on the first one that exists rather than
  // opening off-screen; the size is still the user's, only the position is not.
  const home = monitors[0];
  const fitWidth = Math.min(width, home.width);
  const fitHeight = Math.min(height, home.height);
  return {
    x: Math.round(home.x + (home.width - fitWidth) / 2),
    y: Math.round(home.y + (home.height - fitHeight) / 2),
    width: fitWidth,
    height: fitHeight,
    maximized: rect.maximized,
  };
}

/**
 * Whether a rect is worth writing.
 *
 * A maximized or minimized window reports its screen-filling or zero geometry,
 * and saving that as the restore size is how "un-maximize" stops meaning
 * anything. Only a normal window's rect is recorded; the maximized FLAG is
 * carried separately.
 */
export function shouldPersist(rect: WindowRect): boolean {
  if (rect.maximized) return false;
  return rect.width >= MIN_WINDOW_WIDTH && rect.height >= MIN_WINDOW_HEIGHT;
}

export interface WindowStateStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export function readWindowState(storage: WindowStateStorage | null): WindowRect | null {
  if (!storage) return null;
  try {
    return parseWindowState(storage.getItem(STORAGE_KEY));
  } catch {
    return null;
  }
}

/**
 * Writes `rect`, merging the maximized flag onto the last normal geometry.
 *
 * Maximizing must not erase the size to restore to, so a maximized rect only
 * updates the flag.
 */
export function writeWindowState(
  storage: WindowStateStorage | null,
  rect: WindowRect,
): void {
  if (!storage) return;
  try {
    const next = shouldPersist(rect)
      ? rect
      : { ...(readWindowState(storage) ?? rect), maximized: rect.maximized };
    if (
      !isFiniteNumber(next.x) ||
      !isFiniteNumber(next.y) ||
      !isFiniteNumber(next.width) ||
      !isFiniteNumber(next.height) ||
      next.width < MIN_WINDOW_WIDTH ||
      next.height < MIN_WINDOW_HEIGHT
    ) {
      return;
    }
    storage.setItem(STORAGE_KEY, JSON.stringify(next));
  } catch {
    /* a full or unavailable store must never break window handling */
  }
}

// --- Full screen ------------------------------------------------------------

/**
 * Mirrors the native full-screen state onto `<html data-fullscreen>`.
 *
 * In full screen macOS hides the traffic lights, so the header's 76px inset
 * is dead space; `html[data-fullscreen]` collapses it to a gutter (see the
 * header block in app.css). Only the attribute's presence carries meaning.
 */
export function stampFullscreen(
  fullscreen: boolean,
  root: Pick<HTMLElement, "toggleAttribute"> | null =
    typeof document === "undefined" ? null : document.documentElement,
): void {
  root?.toggleAttribute("data-fullscreen", fullscreen);
}

// --- Tauri wiring -----------------------------------------------------------

/**
 * One-time migration of legacy `localStorage` (`gitpulse_window_state`) bounds
 * into Rust's native geometry store, followed by native full-screen attribute
 * tracking (`html[data-fullscreen]`).
 *
 * Window bounds restoration and move/resize persistence now live exclusively in
 * Rust (`desktop::windows`), so the frontend never calls `setSize`,
 * `setPosition`, `maximize`, or writes window bounds to `localStorage`.
 */
export async function installWindowStatePersistence(
  isTauriHost: boolean,
  storage: WindowStateStorage | null =
    typeof localStorage === "undefined" ? null : localStorage,
): Promise<() => void> {
  if (!isTauriHost) return () => {};

  if (storage) {
    try {
      const raw = storage.getItem(STORAGE_KEY);
      if (raw !== null) {
        const legacy = parseWindowState(raw);
        if (legacy) {
          await invoke<boolean>("cmd_migrate_window_geometry", { bounds: legacy });
        }
        storage.removeItem?.(STORAGE_KEY);
      }
    } catch {
      /* migration is best-effort; Rust falls back cleanly to default bounds */
    }
  }

  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const win = getCurrentWindow();

    // Tauri has no full-screen event, but tao emits a resize on entering and
    // leaving it, so the resize subscription asks `isFullscreen()`.
    // A failed read leaves the last stamp as it was: unknown is not "off".
    const readFullscreen = async () => {
      try {
        stampFullscreen(await win.isFullscreen());
      } catch {
        /* the window can go away mid-read during shutdown */
      }
    };
    const unlistenResize = await win.onResized(() => {
      void readFullscreen();
    });
    void readFullscreen();

    return () => {
      unlistenResize();
    };
  } catch {
    return () => {};
  }
}
