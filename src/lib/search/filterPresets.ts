/**
 * Glob parsing and saved filter presets for `ContentSearch.svelte`.
 */

import { browserStorage, type StorageLike } from "../repos/persist";

export interface SearchFilterPreset {
  id: string;
  name: string;
  include: string;
  exclude: string;
  builtIn?: boolean;
}

export const SEARCH_FILTER_PRESETS_KEY = "waylode_search_filter_presets_v1";
export const MAX_CUSTOM_PRESETS = 20;

export const BUILTIN_SEARCH_PRESETS: readonly SearchFilterPreset[] = [
  {
    id: "builtin-no-tests",
    name: "Exclude tests",
    include: "",
    exclude: "**/tests/**, **/*.test.*, **/*.spec.*",
    builtIn: true,
  },
  {
    id: "builtin-rust",
    name: "Rust only",
    include: "**/*.rs",
    exclude: "**/target/**",
    builtIn: true,
  },
  {
    id: "builtin-ts-svelte",
    name: "TS & Svelte",
    include: "**/*.ts, **/*.svelte",
    exclude: "**/*.test.ts",
    builtIn: true,
  },
];

/**
 * Splits a comma- or newline-separated glob input into clean repo-relative
 * glob strings suitable for `ContentSearchOptions.include_globs` / `exclude_globs`.
 */
export function parseGlobList(raw: string): string[] {
  return raw
    .split(/[,\n]/)
    .map((entry) => entry.trim())
    .filter(Boolean);
}

/** Formats a folder path from `FileTreePanel` as a recursive include glob. */
export function folderToIncludeGlob(folderPath: string): string {
  const clean = folderPath.replace(/\\/g, "/").replace(/^\/+|\/+$/g, "");
  return clean ? `${clean}/**` : "";
}

export function loadCustomSearchPresets(
  storage: StorageLike | null = browserStorage(),
): SearchFilterPreset[] {
  if (!storage) return [];
  try {
    const raw = storage.getItem(SEARCH_FILTER_PRESETS_KEY);
    if (!raw || raw.length > 32_768) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const out: SearchFilterPreset[] = [];
    const seen = new Set<string>();
    for (const item of parsed) {
      if (!item || typeof item !== "object") continue;
      const rec = item as { id?: unknown; name?: unknown; include?: unknown; exclude?: unknown };
      const id = typeof rec.id === "string" ? rec.id.trim() : "";
      const name = typeof rec.name === "string" ? rec.name.trim() : "";
      const include = typeof rec.include === "string" ? rec.include.trim() : "";
      const exclude = typeof rec.exclude === "string" ? rec.exclude.trim() : "";
      if (!id || !name || seen.has(id) || (!include && !exclude)) continue;
      seen.add(id);
      out.push({ id, name: name.slice(0, 48), include, exclude });
      if (out.length >= MAX_CUSTOM_PRESETS) break;
    }
    return out;
  } catch {
    return [];
  }
}

export function saveCustomSearchPresets(
  presets: readonly SearchFilterPreset[],
  storage: StorageLike | null = browserStorage(),
): boolean {
  if (!storage) return false;
  const clean = presets
    .filter((p) => !p.builtIn && p.id && p.name.trim() && (p.include.trim() || p.exclude.trim()))
    .slice(0, MAX_CUSTOM_PRESETS)
    .map((p) => ({
      id: p.id,
      name: p.name.trim().slice(0, 48),
      include: p.include.trim(),
      exclude: p.exclude.trim(),
    }));
  try {
    storage.setItem(SEARCH_FILTER_PRESETS_KEY, JSON.stringify(clean));
    return true;
  } catch {
    return false;
  }
}
