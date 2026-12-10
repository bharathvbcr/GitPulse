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
import { SHIPPED_BASE_HEX, SHIPPED_CONTRAST, deriveTokens, type Appearance } from "../color/derive";
import { formatHex } from "../color/oklch";
import {
  FIELD_GAIN,
  SHIPPED_FIELD,
  SHIPPED_RADIUS_SCALE,
  resolveAccent,
  rotateHueHex,
  themeInputs,
  type AppearancePrefs,
} from "./apply";
import { DEFAULT_ACCENT } from "../accents";
import {
  exportTheme,
  validateTheme,
  type WaylodeTheme,
  type ThemeError,
} from "./themeSchema";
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
      readonly theme: WaylodeTheme;
      readonly ignoredKeys: readonly string[];
      readonly adjustedKeys?: readonly string[];
    }
  | { readonly ok: false; readonly reason: string; readonly errors: readonly ThemeError[] };

const STATUS_TOKEN_KEYS: ReadonlySet<string> = new Set(["--c-ok", "--c-warn", "--c-danger", "--c-info"]);

/** Summarises syntax, ANSI, or status colour adjustments made by `deriveTokens()` for import status copy. */
export function describeAdjustedColors(adjustedKeys?: readonly string[]): string {
  if (!adjustedKeys || adjustedKeys.length === 0) return "";
  const categories: string[] = [];
  if (adjustedKeys.some((key) => key.startsWith("--c-syntax-"))) categories.push("syntax");
  if (adjustedKeys.some((key) => key.startsWith("--gp-ansi-"))) categories.push("ANSI");
  if (adjustedKeys.some((key) => STATUS_TOKEN_KEYS.has(key))) categories.push("status");
  if (categories.length === 0) return "";
  const list =
    categories.length === 1
      ? categories[0]
      : categories.length === 2
        ? `${categories[0]} and ${categories[1]}`
        : `${categories.slice(0, -1).join(", ")}, and ${categories[categories.length - 1]}`;
  return ` Adjusted ${list} colors for contrast and readability.`;
}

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
  const derived = deriveTokens(themeInputs(checked.theme), checked.theme.appearance);
  if (!derived.ok) {
    const errors: ThemeError[] = derived.failures.map((failure) => ({
      path: failure.key,
      message:
        failure.ratio === undefined
          ? failure.message
          : `reaches ${failure.ratio.toFixed(1)}:1 of ${failure.minimum}:1`,
    }));
    const first = errors.slice(0, 3).map((error) => `${error.path} ${error.message}`);
    const more = errors.length - first.length;
    return {
      ok: false,
      reason: `${first.join("; ")}${more > 0 ? `; and ${more} more` : ""}.`,
      errors,
    };
  }
  const adjustedKeys = derived.report.filter((entry) => entry.adjusted).map((entry) => entry.key);
  return {
    ok: true,
    theme: checked.theme,
    ignoredKeys: checked.ignoredKeys,
    adjustedKeys,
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

/** The preference changes importing `theme` makes. Updates both `customTheme` and its per-appearance slot. */
export function themeToPatch(
  theme: WaylodeTheme,
  current?: Pick<AppearancePrefs, "customThemeByAppearance">,
): Partial<AppearancePrefs> {
  return {
    customTheme: theme,
    customThemeByAppearance: {
      dark: current?.customThemeByAppearance?.dark ?? null,
      light: current?.customThemeByAppearance?.light ?? null,
      [theme.appearance]: theme,
    },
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
export function themeFileName(theme: WaylodeTheme): string {
  const slug = theme.name
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, "-")
    .replace(/^-+|-+$/g, "");
  return `${slug === "" ? "waylode-theme" : slug}.waylode-theme.json`;
}

export type ThemeExportResult =
  | { readonly ok: true; readonly theme: WaylodeTheme; readonly json: string; readonly fileName: string }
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
  const pairSlot = prefs.customThemeByAppearance?.[appearance] ?? null;
  const active =
    pairSlot !== null && pairSlot.appearance === appearance
      ? pairSlot
      : prefs.customTheme !== null && prefs.customTheme.appearance === appearance
        ? prefs.customTheme
        : null;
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
    ...(Math.abs(prefs.radiusScale - SHIPPED_RADIUS_SCALE) > 1e-6
      ? { shape: { radiusScale: prefs.radiusScale } }
      : {}),
    ...(prefs.fontUi !== "" || prefs.fontMono !== ""
      ? { fonts: { ui: prefs.fontUi || SYSTEM_UI, mono: prefs.fontMono || SYSTEM_MONO } }
      : {}),
    ...(active?.ansi !== undefined ? { ansi: active.ansi } : {}),
    ...(active?.syntax !== undefined ? { syntax: active.syntax } : {}),
  });
  if (!result.ok) {
    const first = result.errors.slice(0, 3).map((error) => `${error.path} ${error.message}`);
    return { ok: false, reason: `${first.join("; ")}.`, errors: result.errors };
  }
  return { ok: true, theme: result.theme, json: result.json, fileName: themeFileName(result.theme) };
}
