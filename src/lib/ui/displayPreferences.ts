import { get } from "svelte/store";
import { isTauri } from "../platform";
import { interfaceStore } from "../stores/interfaceStore";
import { themeStore } from "../stores/themeStore";
import { applyUiScale, nativeZoomSetter } from "./uiScale";
import { applyAccent } from "./accents";
import { applyReduceMotion } from "../motion/motionPreference";
import { applyTabWidth } from "./codeDisplay";
import { installTransparencyPreference } from "./transparencyPreference";

/**
 * Resolves the native webview zoom setter at most once per window so repeated
 * preference writes do not re-import the Tauri webview module.
 */
export function createUiScaleApplier(
  resolveZoomSetter: () => Promise<((scale: number) => Promise<void>) | null> = () =>
    nativeZoomSetter(isTauri()),
): (scale: number) => Promise<void> {
  let zoomSetterPromise: Promise<((scale: number) => Promise<void>) | null> | null = null;
  let pending: Promise<void> = Promise.resolve();

  return (scale: number) => {
    const run = async () => {
      if (!zoomSetterPromise) {
        zoomSetterPromise = resolveZoomSetter();
      }
      const zoomSetter = await zoomSetterPromise;
      await applyUiScale(scale, { setZoom: zoomSetter });
    };
    pending = pending.then(run, run);
    return pending;
  };
}

/**
 * Syncs document-level display preferences (`uiFontScale`, `accent`,
 * `reduceMotion`, `tabWidth`, and native Reduce Transparency) for secondary
 * windows such as detached popouts without duplicating the underlying appliers.
 */
export function installDisplayPreferences(): () => void {
  const applyScale = createUiScaleApplier();
  let lastScale: number | null = null;
  let currentTheme = get(themeStore);
  let currentAccent = get(interfaceStore).accent;

  const stopInterface = interfaceStore.subscribe((prefs) => {
    if (prefs.uiFontScale !== lastScale) {
      lastScale = prefs.uiFontScale;
      void applyScale(prefs.uiFontScale);
    }
    currentAccent = prefs.accent;
    applyAccent(currentAccent, currentTheme);
    applyReduceMotion(prefs.reduceMotion);
    applyTabWidth(prefs.tabWidth);
  });

  const stopTheme = themeStore.subscribe((theme) => {
    currentTheme = theme;
    applyAccent(currentAccent, currentTheme);
  });

  let disposed = false;
  let stopTransparency: (() => void) | null = null;
  void installTransparencyPreference().then((stop) => {
    if (disposed) stop();
    else stopTransparency = stop;
  });

  return () => {
    disposed = true;
    stopInterface();
    stopTheme();
    stopTransparency?.();
  };
}
