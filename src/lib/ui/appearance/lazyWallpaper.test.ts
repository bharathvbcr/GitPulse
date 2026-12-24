// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { APPEARANCE_DEFAULTS, type AppearancePrefs } from "./apply";
import {
  createLazyCustomWallpaper,
  installLazyWallpaperMotion,
  type WallpaperMotionModule,
  type WallpaperStoreModule,
} from "./lazyWallpaper";
import type { WallpaperState } from "./wallpaperStore";

type MotionTestPrefs = AppearancePrefs & { readonly reduceMotion: boolean };

function prefs(changes: Partial<MotionTestPrefs> = {}): MotionTestPrefs {
  return { ...APPEARANCE_DEFAULTS, reduceMotion: false, ...changes };
}

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

describe("createLazyCustomWallpaper", () => {
  it("never loads wallpaperStore for default or built-in backdrops", () => {
    const store = writable(prefs({ backdrop: "none" }));
    const loadStore = vi.fn<() => Promise<WallpaperStoreModule>>();
    const lazy = createLazyCustomWallpaper(store, loadStore);

    expect(loadStore).not.toHaveBeenCalled();
    store.set(prefs({ backdrop: "neural" }));
    expect(loadStore).not.toHaveBeenCalled();

    lazy.destroy();
  });

  it("loads wallpaperStore on demand when backdrop is custom and forwards ready state", async () => {
    const store = writable(prefs({ backdrop: "none" }));
    const backing = writable<WallpaperState>({
      status: "ready",
      url: "blob:http://localhost/custom-1",
      name: "photo.jpg",
      width: 1920,
      height: 1080,
      videoUrl: null,
    });
    const loadStore = vi.fn(async (): Promise<WallpaperStoreModule> => ({ customWallpaper: backing }));
    const lazy = createLazyCustomWallpaper(store, loadStore);

    store.set(prefs({ backdrop: "custom" }));
    expect(loadStore).toHaveBeenCalledTimes(1);
    expect(get(lazy)).toEqual({ status: "loading" });

    await flushMicrotasks();
    expect(get(lazy)).toMatchObject({ status: "ready", url: "blob:http://localhost/custom-1" });

    lazy.destroy();
  });

  it("ignores stale dynamic-import resolutions when switching away from custom rapidly", async () => {
    const store = writable(prefs({ backdrop: "custom" }));
    const subscribeSpy = vi.fn();
    const backing = {
      subscribe: (run: (value: WallpaperState) => void) => {
        subscribeSpy();
        run({
          status: "ready",
          url: "blob:http://localhost/stale",
          name: "stale.jpg",
          width: 100,
          height: 100,
          videoUrl: null,
        });
        return () => {};
      },
    };

    let resolveLoad!: (mod: WallpaperStoreModule) => void;
    const loadStore = vi.fn(
      () =>
        new Promise<WallpaperStoreModule>((resolve) => {
          resolveLoad = resolve;
        }),
    );

    const lazy = createLazyCustomWallpaper(store, loadStore);
    expect(loadStore).toHaveBeenCalledTimes(1);

    // User switches away before the chunk resolves.
    store.set(prefs({ backdrop: "none" }));
    resolveLoad({ customWallpaper: backing });
    await flushMicrotasks();

    expect(subscribeSpy).not.toHaveBeenCalled();
    expect(get(lazy)).toEqual({ status: "loading" });

    // Switching back to custom uses the cached module immediately.
    store.set(prefs({ backdrop: "custom" }));
    expect(loadStore).toHaveBeenCalledTimes(1);
    expect(subscribeSpy).toHaveBeenCalledTimes(1);
    expect(get(lazy)).toMatchObject({ status: "ready", url: "blob:http://localhost/stale" });

    lazy.destroy();
  });

  it("reports unavailable if the dynamic import fails and allows retry on re-selection", async () => {
    const store = writable(prefs({ backdrop: "custom" }));
    const backing = writable<WallpaperState>({ status: "none" });
    const loadStore = vi
      .fn<() => Promise<WallpaperStoreModule>>()
      .mockRejectedValueOnce(new Error("chunk failed"))
      .mockResolvedValueOnce({ customWallpaper: backing });

    const lazy = createLazyCustomWallpaper(store, loadStore);
    await flushMicrotasks();
    expect(get(lazy)).toMatchObject({ status: "unavailable" });

    store.set(prefs({ backdrop: "none" }));
    store.set(prefs({ backdrop: "custom" }));
    await flushMicrotasks();
    expect(loadStore).toHaveBeenCalledTimes(2);
    expect(get(lazy)).toEqual({ status: "none" });

    lazy.destroy();
  });
});

describe("installLazyWallpaperMotion", () => {
  function makeSources(initial: MotionTestPrefs) {
    const store = writable(initial);
    return {
      store,
      sources: {
        prefs: store,
        platform: writable({ native_material: true }),
        custom: writable<WallpaperState>({ status: "none" }),
        pulse: writable(null),
        startPulse: vi.fn(),
      },
    };
  }

  it("never loads wallpaperMotion when motion is off or backdrop is none", () => {
    const { store, sources } = makeSources(prefs({ backdrop: "none", wallpaperMotion: false }));
    const loadMotion = vi.fn<() => Promise<WallpaperMotionModule>>();
    const stop = installLazyWallpaperMotion(sources, { loadMotion, hasDocument: () => true });

    expect(loadMotion).not.toHaveBeenCalled();
    store.set(prefs({ backdrop: "neural", wallpaperMotion: false }));
    expect(loadMotion).not.toHaveBeenCalled();
    store.set(prefs({ backdrop: "none", wallpaperMotion: true }));
    expect(loadMotion).not.toHaveBeenCalled();

    stop();
  });

  it("loads and installs wallpaperMotion only when motion is on with a non-none backdrop, and tears down when turned off", async () => {
    const { store, sources } = makeSources(prefs({ backdrop: "neural", wallpaperMotion: true }));
    const teardown = vi.fn();
    const install = vi.fn(() => teardown);
    const loadMotion = vi.fn(async (): Promise<WallpaperMotionModule> => ({ installWallpaperMotion: install }));

    const stop = installLazyWallpaperMotion(sources, { loadMotion, hasDocument: () => true });
    expect(loadMotion).toHaveBeenCalledTimes(1);
    await flushMicrotasks();
    expect(install).toHaveBeenCalledTimes(1);

    store.set(prefs({ backdrop: "neural", wallpaperMotion: false }));
    expect(teardown).toHaveBeenCalledTimes(1);

    // Turning back on reuses cached module without a second dynamic import.
    store.set(prefs({ backdrop: "reactor", wallpaperMotion: true }));
    expect(loadMotion).toHaveBeenCalledTimes(1);
    expect(install).toHaveBeenCalledTimes(2);

    stop();
    expect(teardown).toHaveBeenCalledTimes(2);
  });

  it("ignores stale dynamic-import resolutions during rapid on -> off and on -> off -> on toggles", async () => {
    const { store, sources } = makeSources(prefs({ backdrop: "neural", wallpaperMotion: true }));
    const teardown = vi.fn();
    const install = vi.fn(() => teardown);
    let resolveLoad!: (mod: WallpaperMotionModule) => void;
    const loadMotion = vi.fn(
      () =>
        new Promise<WallpaperMotionModule>((resolve) => {
          resolveLoad = resolve;
        }),
    );

    const stop = installLazyWallpaperMotion(sources, { loadMotion, hasDocument: () => true });
    expect(loadMotion).toHaveBeenCalledTimes(1);

    // Rapidly turn motion off before the import resolves.
    store.set(prefs({ backdrop: "neural", wallpaperMotion: false }));
    resolveLoad({ installWallpaperMotion: install });
    await flushMicrotasks();
    expect(install).not.toHaveBeenCalled();

    // Now test rapid on -> off -> on with a fresh instance.
    stop();
    const second = makeSources(prefs({ backdrop: "neural", wallpaperMotion: true }));
    const install2 = vi.fn(() => () => {});
    let resolveLoad2!: (mod: WallpaperMotionModule) => void;
    const loadMotion2 = vi.fn(
      () =>
        new Promise<WallpaperMotionModule>((resolve) => {
          resolveLoad2 = resolve;
        }),
    );
    const stop2 = installLazyWallpaperMotion(second.sources, { loadMotion: loadMotion2, hasDocument: () => true });
    second.store.set(prefs({ backdrop: "neural", wallpaperMotion: false }));
    second.store.set(prefs({ backdrop: "reactor", wallpaperMotion: true }));
    resolveLoad2({ installWallpaperMotion: install2 });
    await flushMicrotasks();
    expect(loadMotion2).toHaveBeenCalledTimes(1);
    expect(install2).toHaveBeenCalledTimes(1);
    stop2();
  });
});

describe("the lazy gates with their default loaders", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("imports the real wallpaper store for a custom backdrop", async () => {
    const lazy = createLazyCustomWallpaper(writable(prefs({ backdrop: "custom" })));
    // With no IndexedDB in this process the real store says so itself.
    await vi.waitFor(() => expect(get(lazy)).toEqual({ status: "unavailable", reason: "This window has no IndexedDB." }));
    lazy.destroy();
  });

  it("does nothing for motion where there is no document", () => {
    const subscribe = vi.fn();
    const stop = installLazyWallpaperMotion({ prefs: { subscribe } } as never);
    stop();
    expect(subscribe).not.toHaveBeenCalled();
  });

  it("imports the real motion module when motion is wanted", async () => {
    const motion = await import("./wallpaperMotion");
    const stopMotion = vi.fn();
    const install = vi.spyOn(motion, "installWallpaperMotion").mockReturnValue(stopMotion);
    const sources = { prefs: writable(prefs({ backdrop: "neural", wallpaperMotion: true })), doc: {} } as never;
    const stop = installLazyWallpaperMotion(sources);
    await vi.waitFor(() => expect(install).toHaveBeenCalledExactlyOnceWith(sources));
    stop();
    expect(stopMotion).toHaveBeenCalledTimes(1);
    install.mockRestore();
  });

  it("stays still when the motion chunk fails, and tries again on the next change", async () => {
    const store = writable(prefs({ backdrop: "neural", wallpaperMotion: true }));
    const loadMotion = vi.fn(async (): Promise<WallpaperMotionModule> => {
      throw new Error("chunk 404");
    });
    const stop = installLazyWallpaperMotion({ prefs: store, doc: {} } as never, { loadMotion });
    await flushMicrotasks();
    store.set(prefs({ backdrop: "grid" as never, wallpaperMotion: true }));
    await flushMicrotasks();
    expect(loadMotion).toHaveBeenCalledTimes(2);
    stop();
  });
});
