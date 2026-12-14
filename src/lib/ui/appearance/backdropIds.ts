/**
 * Lightweight backdrop identifier types, validation, and CSS value helper.
 *
 * Kept separate from `./backdrops` (32 KB of static SVG art generators) so
 * startup preferences sanitization and default-appearance rendering do not
 * pull built-in wallpaper art into the initial bundle.
 */

export const BUILTIN_BACKDROP_IDS = [
  "neural",
  "reactor",
  "hex",
  "circuit",
  "horizon",
  "scanlines",
  "blueprint",
  "nebula",
  "orbit",
  "skyline",
  "warp",
] as const;
export type BuiltinBackdropId = (typeof BUILTIN_BACKDROP_IDS)[number];

/** `none`, one of the built-ins, or the reader's own image (kept in IndexedDB). */
export type BackdropId = "none" | BuiltinBackdropId | "custom";

export function isBuiltinBackdrop(value: unknown): value is BuiltinBackdropId {
  return (BUILTIN_BACKDROP_IDS as readonly string[]).includes(value as string);
}

export function isBackdropId(value: unknown): value is BackdropId {
  return value === "none" || value === "custom" || isBuiltinBackdrop(value);
}
