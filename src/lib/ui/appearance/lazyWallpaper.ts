// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Preference-gated lazy loaders for custom wallpapers (`wallpaperStore.ts`)
 * and moving wallpapers (`wallpaperMotion.ts`).
 *
 * Default dark and light startups (`backdrop: "none"`, `wallpaperMotion: false`)
 * never pull IndexedDB wallpaper storage or the motion/backdrop-generator graph
 * into the eager startup bundle. Monotonic request tokens prevent stale
 * dynamic-import resolutions from overwriting newer preferences during rapid
 * switches.
 */
import { writable, type Readable } from "svelte/store";
import type { AppearancePrefs } from "./apply";
import type { WallpaperState } from "./wallpaperStore";
import type { MotionSources } from "./wallpaperMotion";

export type WallpaperStoreModule = {
  readonly customWallpaper: Readable<WallpaperState>;
};

export type WallpaperMotionModule = {
  readonly installWallpaperMotion: (sources: MotionSources) => () => void;
};

export interface LazyCustomWallpaper extends Readable<WallpaperState> {
  destroy(): void;
}

/**
 * Wraps `customWallpaper` behind a `backdrop === "custom"` preference gate so
 * `wallpaperStore.ts` (and its IndexedDB / canvas encoding code) is only
 * dynamically imported when the user actually selects a custom wallpaper.
 */
export function createLazyCustomWallpaper(
  prefs: Readable<Pick<AppearancePrefs, "backdrop">>,
  loadStore: () => Promise<WallpaperStoreModule> = () => import("./wallpaperStore"),
): LazyCustomWallpaper {
  const state = writable<WallpaperState>({ status: "loading" });
  let disposed = false;
  let wantsCustom = false;
  let requestSeq = 0;
  let cachedModule: WallpaperStoreModule | null = null;
  let pendingLoad: Promise<WallpaperStoreModule> | null = null;
  let stopCustomSub: (() => void) | null = null;

  const detachCustom = () => {
    stopCustomSub?.();
    stopCustomSub = null;
  };

  const attachCustom = (mod: WallpaperStoreModule) => {
    if (disposed || !wantsCustom || stopCustomSub !== null) return;
    stopCustomSub = mod.customWallpaper.subscribe((next) => {
      if (!disposed && wantsCustom) state.set(next);
    });
  };

  const stopPrefs = prefs.subscribe((current) => {
    const nextWants = current.backdrop === "custom";
    wantsCustom = nextWants;
    if (!nextWants) {
      requestSeq += 1;
      detachCustom();
      return;
    }
    if (cachedModule !== null) {
      attachCustom(cachedModule);
      return;
    }
    const seq = ++requestSeq;
    state.set({ status: "loading" });
    if (pendingLoad === null) {
      pendingLoad = loadStore().then(
        (mod) => {
          cachedModule = mod;
          pendingLoad = null;
          return mod;
        },
        (error) => {
          pendingLoad = null;
          throw error;
        },
      );
    }
    void pendingLoad.then(
      (mod) => {
        if (disposed || seq !== requestSeq || !wantsCustom) return;
        attachCustom(mod);
      },
      () => {
        if (disposed || seq !== requestSeq || !wantsCustom) return;
        state.set({ status: "unavailable", reason: "Couldn't load wallpaper storage." });
      },
    );
  });

  return {
    subscribe: state.subscribe,
    destroy: () => {
      disposed = true;
      requestSeq += 1;
      detachCustom();
      stopPrefs();
    },
  };
}

/**
 * Gates `installWallpaperMotion` behind `wallpaperMotion === true && backdrop !== "none"`
 * so `wallpaperMotion.ts` (and its static import of `backdrops.ts`) is only
 * dynamically imported when wallpaper motion is actually enabled for a visible
 * backdrop.
 */
export function installLazyWallpaperMotion(
  sources: MotionSources,
  options?: {
    readonly loadMotion?: () => Promise<WallpaperMotionModule>;
    readonly hasDocument?: () => boolean;
  },
): () => void {
  const hasDocument =
    options?.hasDocument ?? (() => (sources.doc !== undefined ? sources.doc !== null : typeof document !== "undefined"));
  if (!hasDocument()) return () => {};

  const loadMotion = options?.loadMotion ?? (() => import("./wallpaperMotion"));
  let disposed = false;
  let wantsMotion = false;
  let requestSeq = 0;
  let cachedModule: WallpaperMotionModule | null = null;
  let pendingLoad: Promise<WallpaperMotionModule> | null = null;
  let stopMotion: (() => void) | null = null;

  const teardownMotion = () => {
    stopMotion?.();
    stopMotion = null;
  };

  const mountMotion = (mod: WallpaperMotionModule) => {
    if (disposed || !wantsMotion || stopMotion !== null) return;
    stopMotion = mod.installWallpaperMotion(sources);
  };

  const stopPrefs = sources.prefs.subscribe((current) => {
    const nextWants = current.wallpaperMotion && current.backdrop !== "none";
    wantsMotion = nextWants;
    if (!nextWants) {
      requestSeq += 1;
      teardownMotion();
      return;
    }
    if (cachedModule !== null) {
      mountMotion(cachedModule);
      return;
    }
    const seq = ++requestSeq;
    if (pendingLoad === null) {
      pendingLoad = loadMotion().then(
        (mod) => {
          cachedModule = mod;
          pendingLoad = null;
          return mod;
        },
        (error) => {
          pendingLoad = null;
          throw error;
        },
      );
    }
    void pendingLoad.then(
      (mod) => {
        if (disposed || seq !== requestSeq || !wantsMotion) return;
        mountMotion(mod);
      },
      () => {
        // Motion is optional; stay still if the chunk fails to load.
      },
    );
  });

  return () => {
    disposed = true;
    requestSeq += 1;
    teardownMotion();
    stopPrefs();
  };
}
