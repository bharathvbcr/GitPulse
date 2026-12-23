// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Lightweight backdrop identifiers and URL safety checks kept on the eager
 * startup path so `apply.ts` and `interfaceStore.ts` can validate preferences
 * without pulling the procedural SVG and motion texture generators from
 * `backdrops.ts`.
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

/**
 * The only URL shapes the applier writes into `--gp-backdrop`: our own SVG data
 * URLs and the object URLs `wallpaperStore.ts` mints. Anything else is refused,
 * so a value can never close the `url("…")` it is written into.
 */
const SAFE_URL = /^(?:data:image\/svg\+xml,|blob:)[^"\\\s]*$/;

export function isSafeBackdropUrl(url: string): boolean {
  return SAFE_URL.test(url) && url.length < 2_000_000;
}

/** `url("…")` for `--gp-backdrop`, or null when the URL is not one this module trusts. */
export function backdropCssValue(url: string): string | null {
  return isSafeBackdropUrl(url) ? `url("${url}")` : null;
}

type BuiltinBackdropUrlResolver = (id: BuiltinBackdropId) => string;

let builtinBackdropUrlResolver: BuiltinBackdropUrlResolver | null = null;

/**
 * Registers the procedural SVG URL generator once `backdrops.ts` has loaded.
 * Keeping this hook in `backdropIds.ts` lets `apply.ts` resolve built-in URLs
 * synchronously after load without statically importing `backdrops.ts`.
 */
export function registerBuiltinBackdropUrlResolver(resolver: BuiltinBackdropUrlResolver): void {
  builtinBackdropUrlResolver = resolver;
}

/** Returns the built-in backdrop URL if `backdrops.ts` is loaded, or null while deferred. */
export function getBuiltinBackdropUrl(id: BuiltinBackdropId): string | null {
  return builtinBackdropUrlResolver ? builtinBackdropUrlResolver(id) : null;
}

/** Whether the procedural built-in backdrop generator module has been registered. */
export function hasBuiltinBackdropUrlResolver(): boolean {
  return builtinBackdropUrlResolver !== null;
}

/** Test-only hook to exercise the cold-start unloaded state deterministically. */
export function resetBuiltinBackdropUrlResolverForTests(): void {
  builtinBackdropUrlResolver = null;
}
