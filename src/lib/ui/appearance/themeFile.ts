/**
 * Theme import and export for Settings -> Appearance (design language §11).
 *
 * Import is a file pick, and the text it reads is untrusted: it is size-capped,
 * parsed as JSON, and handed to `validateTheme`, whose allow-list rejects CSS,
 * `url()`, filters, z-index, durations and font URLs. A file that fails is a
 * refusal with the offending keys named; nothing is applied from a failed
 * import, and a half-valid file is not a thing: `validateTheme` returns a theme
 * or errors, never both.
 *
 * Export builds the file from the preferences in force and runs it back through
 * the same validator, so what is written is exactly what an import accepts.
 */
import { SHIPPED_BASE_HEX, SHIPPED_CONTRAST, type Appearance } from "../color/derive";
import { formatHex } from "../color/oklch";
import {
  FIELD_GAIN,
  SHIPPED_FIELD,
  SHIPPED_RADIUS_SCALE,
  resolveAccent,
  rotateHueHex,
  type AppearancePrefs,
} from "./apply";
import { DEFAULT_ACCENT } from "../accents";
import {
  exportTheme,
  validateTheme,
  type GitPulseTheme,
  type ThemeError,
} from "./themeSchema";
import { normalizeCustomTheme } from "./themeNormalize";
import {
  MAX_VSCODE_JSON_BYTES,
  MAX_VSIX_BYTES,
  importVsCodeThemeObject,
  importVsixBytes,
  isVsCodeThemeObject,
  stripJsonc,
} from "./vscodeTheme";

/** A theme file is a few hundred bytes; 64 KiB is generous and bounds the parse. */
export const MAX_THEME_FILE_BYTES = 64 * 1024;

/** The generic family names a theme file uses for "the system font". */
const SYSTEM_UI = "system-ui";
const SYSTEM_MONO = "ui-monospace";

export type ThemeImport =
  | {
      readonly ok: true;
      readonly theme: GitPulseTheme;
      readonly ignoredKeys: readonly string[];
      readonly adjustedPaths: readonly string[];
    }
  | { readonly ok: false; readonly reason: string; readonly errors: readonly ThemeError[] };

/** Parses and validates theme file text (`gitpulse-theme/1` or VS Code JSON/JSONC). Never throws. */
export function importThemeText(text: string): ThemeImport {
  const byteLength = new TextEncoder().encode(text).length;
  if (byteLength > MAX_VSCODE_JSON_BYTES) {
    return {
      ok: false,
      reason: `The file is larger than ${MAX_VSCODE_JSON_BYTES / 1024} KB, which is more than a theme needs.`,
      errors: [],
    };
  }
  if (byteLength > MAX_THEME_FILE_BYTES && !text.includes('"colors"')) {
    return {
      ok: false,
      reason: `The file is larger than ${MAX_THEME_FILE_BYTES / 1024} KB, which is more than a theme needs.`,
      errors: [],
    };
  }
  let parsed: unknown;
  let parsedAsJson = false;
  try {
    parsed = JSON.parse(text);
    parsedAsJson = true;
  } catch {
    try {
      parsed = JSON.parse(stripJsonc(text));
    } catch {
      return {
        ok: false,
        reason:
          byteLength > MAX_THEME_FILE_BYTES
            ? `The file is larger than ${MAX_THEME_FILE_BYTES / 1024} KB, which is more than a theme needs.`
            : "The file isn't valid JSON.",
        errors: [],
      };
    }
  }
  if (isVsCodeThemeObject(parsed)) {
    return importVsCodeThemeObject(parsed);
  }
  if (byteLength > MAX_THEME_FILE_BYTES) {
    return {
      ok: false,
      reason: `The file is larger than ${MAX_THEME_FILE_BYTES / 1024} KB, which is more than a theme needs.`,
      errors: [],
    };
  }
  if (!parsedAsJson) {
    return { ok: false, reason: "The file isn't valid JSON.", errors: [] };
  }
  const checked = validateTheme(parsed);
  if (!checked.ok) {
    const first = checked.errors.slice(0, 3).map((error) => `${error.path} ${error.message}`);
    const more = checked.errors.length - first.length;
    return {
      ok: false,
      reason: `${first.join("; ")}${more > 0 ? `; and ${more} more` : ""}.`,
      errors: checked.errors,
    };
  }
  const normalized = normalizeCustomTheme(checked.theme);
  if (!normalized.ok) {
    const first = normalized.errors.slice(0, 3).map((error) => `${error.path} ${error.message}`);
    const more = normalized.errors.length - first.length;
    return {
      ok: false,
      reason: `${first.join("; ")}${more > 0 ? `; and ${more} more` : ""}.`,
      errors: normalized.errors,
    };
  }
  return {
    ok: true,
    theme: normalized.theme,
    ignoredKeys: checked.ignoredKeys,
    adjustedPaths: normalized.adjustedPaths,
  };
}

/** Imports a user-picked `.waylode-theme.json`, legacy `.gitpulse-theme.json`, VS Code `.json`/`.jsonc`, or `.vsix` file. */
export async function importThemeFile(
  file: File,
  options?: { preferredAppearance?: Appearance },
): Promise<ThemeImport> {
  if (/\.vsix$/i.test(file.name)) {
    if (file.size > MAX_VSIX_BYTES) {
      return {
        ok: false,
        reason: `The .vsix file is larger than ${MAX_VSIX_BYTES / (1024 * 1024)} MB.`,
        errors: [],
      };
    }
    const bytes = new Uint8Array(await file.arrayBuffer());
    return importVsixBytes(bytes, file.name, options?.preferredAppearance);
  }
  if (file.size > MAX_VSCODE_JSON_BYTES) {
    return {
      ok: false,
      reason: `The file is larger than ${MAX_VSCODE_JSON_BYTES / 1024} KB, which is more than a theme needs.`,
      errors: [],
    };
  }
  return importThemeText(await file.text());
}

/** The preference changes importing `theme` makes. The palette stays in `customTheme`. */
export function themeToPatch(theme: GitPulseTheme): Partial<AppearancePrefs> {
  return {
    customTheme: theme,
    // The theme brings its own accent; a leftover custom accent would hide it.
    customAccent: "",
    ...(theme.shape === undefined ? {} : { radiusScale: theme.shape.radiusScale }),
    ...(theme.fonts === undefined
      ? {}
      : {
          fontUi: theme.fonts.ui === SYSTEM_UI ? "" : theme.fonts.ui,
          fontMono: theme.fonts.mono === SYSTEM_MONO ? "" : theme.fonts.mono,
        }),
  };
}

/** Suggested file name for an exported theme: the name, lower-cased, hyphenated. */
export function themeFileName(theme: GitPulseTheme): string {
  const slug = theme.name
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, "-")
    .replace(/^-+|-+$/g, "");
  return `${slug === "" ? "waylode-theme" : slug}.waylode-theme.json`;
}

export type ThemeExportResult =
  | { readonly ok: true; readonly theme: GitPulseTheme; readonly json: string; readonly fileName: string }
  | { readonly ok: false; readonly reason: string; readonly errors: readonly ThemeError[] };

/**
 * The theme file for the window as it is now, in `appearance` mode. Colours are
 * the resolved ones (after the guard), so a theme round-trips.
 */
export function exportCurrentTheme(
  prefs: AppearancePrefs,
  appearance: Appearance,
  name: string,
): ThemeExportResult {
  const active =
    prefs.customThemeByAppearance?.[appearance] ??
    (prefs.customTheme !== null && prefs.customTheme.appearance === appearance ? prefs.customTheme : null);
  const base = active?.colors.base ?? SHIPPED_BASE_HEX[appearance];
  const contrast = active?.colors.contrast ?? SHIPPED_CONTRAST;
  const accentChosen = prefs.customAccent !== "" || prefs.accent !== DEFAULT_ACCENT;
  const accent =
    active !== null && !accentChosen
      ? active.colors.accent
      : resolveAccent(prefs, appearance, base, contrast).resolved;
  const colors = { ...(active?.colors ?? {}), base, accent, contrast };
  const shipped = SHIPPED_FIELD[appearance];
  const sourceHues = active?.field?.hues ?? shipped.hues.map((hue) => formatHex(hue));
  const hues = sourceHues.map((hex) => rotateHueHex(hex, active?.field ? 0 : prefs.fieldHue));
  const field = {
    hues: [hues[0], hues[1], hues[2], hues[3]] as const,
    gain: active?.field ? active.field.gain : FIELD_GAIN[prefs.fieldLevel],
  };
  const result = exportTheme({
    name,
    appearance,
    colors,
    field,
    ...(active?.ansi === undefined ? {} : { ansi: active.ansi }),
    ...(active?.syntax === undefined ? {} : { syntax: active.syntax }),
    ...(Math.abs(prefs.radiusScale - SHIPPED_RADIUS_SCALE) > 1e-6
      ? { shape: { radiusScale: prefs.radiusScale } }
      : {}),
    ...(prefs.fontUi !== "" || prefs.fontMono !== ""
      ? { fonts: { ui: prefs.fontUi || SYSTEM_UI, mono: prefs.fontMono || SYSTEM_MONO } }
      : {}),
  });
  if (!result.ok) {
    const first = result.errors.slice(0, 3).map((error) => `${error.path} ${error.message}`);
    return { ok: false, reason: `${first.join("; ")}.`, errors: result.errors };
  }
  return { ok: true, theme: result.theme, json: result.json, fileName: themeFileName(result.theme) };
}
