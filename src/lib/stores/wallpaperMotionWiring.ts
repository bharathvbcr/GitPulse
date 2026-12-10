import { installWallpaperMotion } from "../ui/appearance/wallpaperMotion";
import { customWallpaper } from "../ui/appearance/wallpaperStore";
import { hostLoadPulse, startHostLoad } from "./hostLoadStore";
import { hostPlatform } from "./platformStore";
import { interfaceStore } from "./interfaceStore";

let installed = false;

/**
 * Installs the moving-wallpaper controller and its `hostLoadStore` subscription
 * once, on demand — only when the reader has enabled `wallpaperMotion` with a
 * backdrop, or opened Wallpaper Settings.
 */
export function ensureWallpaperMotionInstalled(): void {
  if (installed) return;
  installed = true;
  installWallpaperMotion({
    prefs: interfaceStore,
    platform: hostPlatform,
    custom: customWallpaper,
    pulse: hostLoadPulse,
    startPulse: startHostLoad,
  });
}
