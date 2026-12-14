/**
 * Validator and exporter for the `gitpulse-theme/1` file format
 * (DESIGN_LANGUAGE.md section 11).
 *
 * A theme file is untrusted input. The validator reads it with an allow-list:
 * every accepted value is a hex colour, a number inside a stated range, an
 * enum member or a plain name, and the result is a freshly built object, never
 * the input. Nothing that could reach CSS as anything but a colour or a number
 * is accepted: no `url()`, `var()`, functions, declarations, z-index, durations,
 * filters or font URLs. Unknown keys are reported and ignored; a few keys that
 * name a forbidden capability are errors rather than ignored.
 */
import { SHIPPED_CONTRAST, deriveTokens } from "../color/derive";
import {
  formatHex,
  normalizeHue,
  oklchToRgb,
  parseHex,
  rgbToOklch,
  type Oklch,
} from "../color/oklch";

export const THEME_SCHEMA_ID = "waylode-theme/1";
export const LEGACY_THEME_SCHEMA_ID = "gitpulse-theme/1";

/** Longest accepted `name` or font family. */
export const MAX_NAME_LENGTH = 64;
/** Most own keys one object may carry before the file is refused outright. */
export const MAX_KEYS_PER_OBJECT = 1024;
/** Longest key path echoed back in an error or an ignored-key entry. */
const MAX_PATH_LENGTH = 80;

export const CONTRAST_RANGE = { min: 0, max: 1 } as const;
export const GAIN_RANGE = { min: 0, max: 1 } as const;
export const RADIUS_SCALE_RANGE = { min: 0.5, max: 1.25 } as const;

export type ThemeAppearance = "dark" | "light";

export const ANSI_COLOR_KEYS = [
  "black",
  "red",
  "green",
  "yellow",
  "blue",
  "magenta",
  "cyan",
  "white",
  "brightBlack",
  "brightRed",
  "brightGreen",
  "brightYellow",
  "brightBlue",
  "brightMagenta",
  "brightCyan",
  "brightWhite",
] as const;

export type AnsiColorKey = (typeof ANSI_COLOR_KEYS)[number];

export const THEME_SYNTAX_KEYS = [
  "keyword",
  "type",
  "string",
  "number",
  "function",
  "operator",
  "attribute",
  "property",
  "regex",
  "variable",
  "punctuation",
] as const;

export type ThemeSyntaxKey = (typeof THEME_SYNTAX_KEYS)[number];

export interface ThemeColors {
  readonly base: string;
  readonly accent: string;
  readonly contrast?: number;
  readonly ok?: string;
  readonly warn?: string;
  readonly danger?: string;
  readonly info?: string;
  readonly text?: string;
  readonly textMuted?: string;
}

export interface GitPulseTheme {
  readonly schema: typeof THEME_SCHEMA_ID;
  readonly name: string;
  readonly appearance: ThemeAppearance;
  readonly colors: ThemeColors;
  readonly field?: { readonly hues: readonly [string, string, string, string]; readonly gain: number };
  readonly shape?: { readonly radiusScale: number };
  readonly fonts?: { readonly ui: string; readonly mono: string };
  readonly ansi?: Readonly<Partial<Record<AnsiColorKey, string>>>;
  readonly syntax?: Readonly<Partial<Record<ThemeSyntaxKey, string>>>;
}

export interface ThemeError {
  readonly path: string;
  readonly message: string;
}

export type ThemeValidation =
  | {
      readonly ok: true;
      readonly theme: GitPulseTheme;
      /** Unknown keys that were dropped, as dotted paths. */
      readonly ignoredKeys: readonly string[];
    }
  | { readonly ok: false; readonly errors: readonly ThemeError[] };

/**
 * Keys that name something a theme must never carry. Matched after lowercasing
 * and removing `-` and `_`. Seeing one is an error, not a quiet ignore: the
 * file is asking for a capability the format refuses by rule.
 */
const FORBIDDEN_KEYS: ReadonlySet<string> = new Set([
  "zindex",
  "duration",
  "durations",
  "transition",
  "animation",
  "easing",
  "filter",
  "backdropfilter",
  "blur",
  "url",
  "fonturl",
  "fontface",
  "css",
  "style",
  "import",
]);

/** Value shapes that can reach a stylesheet as something other than text. */
const DANGEROUS_VALUE = [
  { pattern: /url\s*\(/i, label: "url()" },
  { pattern: /var\s*\(/i, label: "var()" },
  { pattern: /[A-Za-z0-9_-]\(/, label: "a CSS function" },
  { pattern: /[;{}]/, label: "a CSS declaration" },
  { pattern: /:\/\/|@import|\/\*|\\/, label: "a URL or CSS escape" },
  { pattern: /z-?index/i, label: "z-index" },
  { pattern: /[<>]/, label: "markup" },
] as const;

// Unicode letters and digits, space, and a few name punctuation marks.
const NAME_PATTERN = /^[\p{L}\p{N} _.'&+()-]+$/u;
const FONT_FAMILY_PATTERN = /^[\p{L}\p{N} -]+$/u;

function clip(text: string): string {
  return text.length > MAX_PATH_LENGTH ? `${text.slice(0, MAX_PATH_LENGTH)}…` : text;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function normalizeKey(key: string): string {
  return key.toLowerCase().replaceAll("-", "").replaceAll("_", "");
}

class Reader {
  readonly errors: ThemeError[] = [];
  readonly ignored: string[] = [];

  error(path: string, message: string): void {
    this.errors.push({ path: clip(path), message });
  }

  /**
   * Own enumerable keys of `value`, with the allow-list applied: keys not in
   * `known` are ignored (or an error, for forbidden names). Returns null when
   * the object is not an object or has too many keys.
   */
  keysOf(value: unknown, path: string, known: readonly string[]): Record<string, unknown> | null {
    if (!isRecord(value)) {
      this.error(path || "(theme)", "must be an object");
      return null;
    }
    const keys = Object.keys(value);
    if (keys.length > MAX_KEYS_PER_OBJECT) {
      this.error(path || "(theme)", `has ${keys.length} keys; the limit is ${MAX_KEYS_PER_OBJECT}`);
      return null;
    }
    for (const key of keys) {
      if (known.includes(key)) continue;
      const where = path ? `${path}.${key}` : key;
      if (FORBIDDEN_KEYS.has(normalizeKey(key))) {
        this.error(where, "is not supported in a theme");
      } else {
        this.ignored.push(clip(where));
      }
    }
    return value;
  }

  /** The value at an own property, or undefined. Never walks the prototype. */
  own(object: Record<string, unknown>, key: string): unknown {
    return Object.hasOwn(object, key) ? object[key] : undefined;
  }

  /** Like `own`, but a missing key is an error. */
  required(object: Record<string, unknown>, key: string, path: string): unknown {
    const value = this.own(object, key);
    if (value === undefined) this.error(path, "is required");
    return value;
  }

  hex(value: unknown, path: string): string | undefined {
    const rgb = parseHex(value);
    if (!rgb) {
      this.error(path, "must be a #rgb or #rrggbb hex color");
      return undefined;
    }
    return formatHex(rgb);
  }

  number(value: unknown, path: string, range: { min: number; max: number }): number | undefined {
    if (typeof value !== "number" || !Number.isFinite(value)) {
      this.error(path, "must be a finite number");
      return undefined;
    }
    if (value < range.min || value > range.max) {
      this.error(path, `must be between ${range.min} and ${range.max}`);
      return undefined;
    }
    return value;
  }

  /** Rejects strings that could carry CSS or markup; returns the text if clean. */
  safeText(value: unknown, path: string): string | undefined {
    if (typeof value !== "string") {
      this.error(path, "must be a string");
      return undefined;
    }
    if (value.length > MAX_NAME_LENGTH) {
      this.error(path, `must be at most ${MAX_NAME_LENGTH} characters`);
      return undefined;
    }
    for (const { pattern, label } of DANGEROUS_VALUE) {
      if (pattern.test(value)) {
        this.error(path, `must not contain ${label}`);
        return undefined;
      }
    }
    return value;
  }

  name(value: unknown, path: string): string | undefined {
    const text = this.safeText(value, path);
    if (text === undefined) return undefined;
    const trimmed = text.trim();
    if (trimmed === "" || !NAME_PATTERN.test(trimmed)) {
      this.error(path, "must be a non-empty name of letters, digits, spaces and . _ ' & + ( ) -");
      return undefined;
    }
    return trimmed;
  }

  /** One local family name: quotes are stripped, nothing else is allowed. */
  fontFamily(value: unknown, path: string): string | undefined {
    const text = this.safeText(value, path);
    if (text === undefined) return undefined;
    const family = text.replaceAll('"', "").replaceAll("'", "").trim();
    if (family === "" || !FONT_FAMILY_PATTERN.test(family)) {
      this.error(path, "must be one font family name of letters, digits, spaces and hyphens");
      return undefined;
    }
    return family;
  }
}

const COLOR_KEYS = ["base", "accent", "contrast", "ok", "warn", "danger", "info", "text", "textMuted"] as const;
const HEX_COLOR_KEYS = ["ok", "warn", "danger", "info", "text", "textMuted"] as const;

function readColors(reader: Reader, input: unknown): ThemeColors | undefined {
  const object = reader.keysOf(input, "colors", COLOR_KEYS);
  if (!object) return undefined;
  const baseInput = reader.required(object, "base", "colors.base");
  const base = baseInput === undefined ? undefined : reader.hex(baseInput, "colors.base");
  const accentInput = reader.required(object, "accent", "colors.accent");
  const accent = accentInput === undefined ? undefined : reader.hex(accentInput, "colors.accent");
  const contrastInput = reader.own(object, "contrast");
  const contrast =
    contrastInput === undefined ? undefined : reader.number(contrastInput, "colors.contrast", CONTRAST_RANGE);

  const optional: { -readonly [K in (typeof HEX_COLOR_KEYS)[number]]?: string } = {};
  for (const key of HEX_COLOR_KEYS) {
    const value = reader.own(object, key);
    if (value === undefined) continue;
    const hex = reader.hex(value, `colors.${key}`);
    if (hex !== undefined) optional[key] = hex;
  }
  if (base === undefined || accent === undefined) return undefined;
  return {
    base,
    accent,
    ...(contrast === undefined ? {} : { contrast }),
    ...optional,
  };
}

function readField(reader: Reader, input: unknown): GitPulseTheme["field"] {
  const object = reader.keysOf(input, "field", ["hues", "gain"]);
  if (!object) return undefined;
  const huesInput = reader.own(object, "hues");
  let hues: [string, string, string, string] | undefined;
  if (!Array.isArray(huesInput) || huesInput.length !== 4) {
    reader.error("field.hues", "must be an array of exactly four hex colors");
  } else {
    const read = huesInput.map((item: unknown, index: number) => reader.hex(item, `field.hues[${index}]`));
    const [a, b, c, d] = read;
    if (a !== undefined && b !== undefined && c !== undefined && d !== undefined) hues = [a, b, c, d];
  }
  const gainInput = reader.required(object, "gain", "field.gain");
  const gain = gainInput === undefined ? undefined : reader.number(gainInput, "field.gain", GAIN_RANGE);
  return hues !== undefined && gain !== undefined ? { hues, gain } : undefined;
}

function readShape(reader: Reader, input: unknown): GitPulseTheme["shape"] {
  const object = reader.keysOf(input, "shape", ["radiusScale"]);
  if (!object) return undefined;
  const scaleInput = reader.required(object, "radiusScale", "shape.radiusScale");
  if (scaleInput === undefined) return undefined;
  const radiusScale = reader.number(scaleInput, "shape.radiusScale", RADIUS_SCALE_RANGE);
  return radiusScale === undefined ? undefined : { radiusScale };
}

function readFonts(reader: Reader, input: unknown): GitPulseTheme["fonts"] {
  const object = reader.keysOf(input, "fonts", ["ui", "mono"]);
  if (!object) return undefined;
  const uiInput = reader.required(object, "ui", "fonts.ui");
  const monoInput = reader.required(object, "mono", "fonts.mono");
  const ui = uiInput === undefined ? undefined : reader.fontFamily(uiInput, "fonts.ui");
  const mono = monoInput === undefined ? undefined : reader.fontFamily(monoInput, "fonts.mono");
  return ui !== undefined && mono !== undefined ? { ui, mono } : undefined;
}

function readHexMap<K extends string>(
  reader: Reader,
  input: unknown,
  path: string,
  keys: readonly K[],
): Readonly<Partial<Record<K, string>>> | undefined {
  const object = reader.keysOf(input, path, keys);
  if (!object) return undefined;
  const out: Partial<Record<K, string>> = {};
  let any = false;
  for (const key of keys) {
    const val = reader.own(object, key);
    if (val === undefined) continue;
    const hex = reader.hex(val, `${path}.${key}`);
    if (hex !== undefined) {
      out[key] = hex;
      any = true;
    }
  }
  return any ? out : undefined;
}

const TOP_LEVEL_KEYS = [
  "schema",
  "name",
  "appearance",
  "colors",
  "field",
  "shape",
  "fonts",
  "ansi",
  "syntax",
] as const;

/** Validates untrusted theme data. The returned theme is a fresh object. */
export function validateTheme(input: unknown): ThemeValidation {
  const reader = new Reader();
  const root = reader.keysOf(input, "", TOP_LEVEL_KEYS);
  if (!root) return { ok: false, errors: reader.errors };

  const schemaInput = reader.own(root, "schema");
  if (schemaInput !== THEME_SCHEMA_ID && schemaInput !== LEGACY_THEME_SCHEMA_ID) {
    reader.error("schema", `must be "${THEME_SCHEMA_ID}"`);
  }
  const nameInput = reader.required(root, "name", "name");
  const name = nameInput === undefined ? undefined : reader.name(nameInput, "name");
  const appearanceInput = reader.own(root, "appearance");
  let appearance: ThemeAppearance | undefined;
  if (appearanceInput === "dark" || appearanceInput === "light") appearance = appearanceInput;
  else reader.error("appearance", 'must be "dark" or "light"');

  const colorsInput = reader.required(root, "colors", "colors");
  const colors = colorsInput === undefined ? undefined : readColors(reader, colorsInput);

  const fieldInput = reader.own(root, "field");
  const field = fieldInput === undefined ? undefined : readField(reader, fieldInput);
  const shapeInput = reader.own(root, "shape");
  const shape = shapeInput === undefined ? undefined : readShape(reader, shapeInput);
  const fontsInput = reader.own(root, "fonts");
  const fonts = fontsInput === undefined ? undefined : readFonts(reader, fontsInput);
  const ansiInput = reader.own(root, "ansi");
  const ansi = ansiInput === undefined ? undefined : readHexMap(reader, ansiInput, "ansi", ANSI_COLOR_KEYS);
  const syntaxInput = reader.own(root, "syntax");
  const syntax = syntaxInput === undefined ? undefined : readHexMap(reader, syntaxInput, "syntax", THEME_SYNTAX_KEYS);

  if (reader.errors.length > 0 || name === undefined || appearance === undefined || colors === undefined) {
    return { ok: false, errors: reader.errors };
  }
  const theme: GitPulseTheme = {
    schema: THEME_SCHEMA_ID,
    name,
    appearance,
    colors,
    ...(field === undefined ? {} : { field }),
    ...(shape === undefined ? {} : { shape }),
    ...(fonts === undefined ? {} : { fonts }),
    ...(ansi === undefined ? {} : { ansi }),
    ...(syntax === undefined ? {} : { syntax }),
  };
  return { ok: true, theme, ignoredKeys: reader.ignored };
}

export type ThemeExport =
  | { readonly ok: true; readonly theme: GitPulseTheme; readonly json: string }
  | { readonly ok: false; readonly errors: readonly ThemeError[] };

/**
 * Builds a theme file from inputs. The candidate goes through
 * `validateTheme` before it is returned, so what is written is exactly what an
 * import would accept, and the returned theme is the validator's output.
 */
export function exportTheme(inputs: Omit<GitPulseTheme, "schema">): ThemeExport {
  const candidate: Record<string, unknown> = { ...inputs, schema: THEME_SCHEMA_ID };
  const checked = validateTheme(candidate);
  if (!checked.ok) return checked;
  return { ok: true, theme: checked.theme, json: JSON.stringify(checked.theme, null, 2) };
}

/** Tokens audited by `validateStatusHueClearance`. */
export type StatusClearanceToken = "surface" | "ok" | "warn" | "danger" | "info" | "accent";

export interface StatusHueClearanceOptions {
  /** Minimum OKLCH hue angle separation (degrees) between chromatic status/accent tokens. */
  readonly minHueSeparationDeg?: number;
  /** Minimum OKLCH perceptual lightness delta (`|ΔL|`) from the surface (`colors.base`). */
  readonly minSurfaceLightnessDelta?: number;
  /** Minimum chroma at which a token is treated as chromatic for hue-angle comparison. */
  readonly chromaticChromaFloor?: number;
}

export interface HueClearanceViolation {
  readonly kind: "surface_lightness" | "hue_collision";
  readonly pair: readonly [StatusClearanceToken, StatusClearanceToken];
  readonly measured: number;
  readonly minimum: number;
  readonly message: string;
}

export interface StatusHueClearanceResult {
  readonly ok: boolean;
  readonly violations: readonly HueClearanceViolation[];
  /** Copy of `colors` with colliding lightness/hue tokens separated and gamut-clamped. */
  readonly adjustedColors: ThemeColors;
}

export const DEFAULT_MIN_HUE_SEPARATION_DEG = 30;
export const DEFAULT_MIN_SURFACE_LIGHTNESS_DELTA = 0.22;
export const DEFAULT_CHROMATIC_CHROMA_FLOOR = 0.04;

const SEMANTIC_KEYS = ["ok", "warn", "danger", "info", "accent"] as const;
type SemanticColorKey = (typeof SEMANTIC_KEYS)[number];

/** Canonical fallback OKLCH target hues when resolving severe semantic collisions. */
const PREFERRED_SEMANTIC_HUES: Readonly<Record<SemanticColorKey, number>> = {
  ok: 150,
  warn: 75,
  danger: 20,
  info: 236,
  accent: 270,
};

/** Shortest angular distance in degrees `[0, 180]` on the OKLCH hue wheel. */
export function hueAngleDistance(h1: number, h2: number): number {
  const diff = Math.abs(normalizeHue(h1) - normalizeHue(h2));
  return diff > 180 ? 360 - diff : diff;
}

function parseColorOklch(hex: string | undefined): Oklch | null {
  if (!hex) return null;
  const rgb = parseHex(hex);
  return rgb ? rgbToOklch(rgb) : null;
}

function separateFromSurface(lch: Oklch, surfaceL: number, minDelta: number): Oklch {
  if (Math.abs(lch.l - surfaceL) >= minDelta) return lch;
  // Dark surfaces push status tokens lighter; light surfaces push them darker.
  const targetL =
    surfaceL < 0.5
      ? Math.min(0.92, Math.max(surfaceL + minDelta + 0.04, 0.62))
      : Math.max(0.18, Math.min(surfaceL - minDelta - 0.04, 0.48));
  return { l: targetL, c: Math.max(lch.c, 0.08), h: lch.h };
}

function findClearedHue(
  preferredHue: number,
  lockedHues: readonly number[],
  minSep: number,
): number {
  const isClear = (candidate: number): boolean =>
    lockedHues.every((other) => hueAngleDistance(candidate, other) >= minSep);

  const normalized = normalizeHue(preferredHue);
  if (isClear(normalized)) return normalized;

  // Search outward in 6-degree steps for the nearest non-colliding hue.
  for (let step = 6; step <= 180; step += 6) {
    const plus = normalizeHue(normalized + step);
    if (isClear(plus)) return plus;
    const minus = normalizeHue(normalized - step);
    if (isClear(minus)) return minus;
  }
  return normalized;
}

/**
 * Validates OKLCH perceptual lightness clearance against `colors.base` (surface)
 * and hue-angle separation among `ok`, `warn`, `danger`, `info`, and `accent`
 * tokens (for built-in presets and imported custom themes).
 *
 * Returns all detected violations together with an `adjustedColors` copy whose
 * colliding tokens have been shifted cleanly away from one another inside sRGB.
 */
export function validateStatusHueClearance(
  colors: ThemeColors,
  options: StatusHueClearanceOptions = {},
): StatusHueClearanceResult {
  const minHueSep = options.minHueSeparationDeg ?? DEFAULT_MIN_HUE_SEPARATION_DEG;
  const minSurfaceDelta = options.minSurfaceLightnessDelta ?? DEFAULT_MIN_SURFACE_LIGHTNESS_DELTA;
  const chromaFloor = options.chromaticChromaFloor ?? DEFAULT_CHROMATIC_CHROMA_FLOOR;

  const surface = parseColorOklch(colors.base);
  if (!surface) {
    return { ok: true, violations: [], adjustedColors: { ...colors } };
  }

  const parsed: Partial<Record<SemanticColorKey, Oklch>> = {};
  for (const key of SEMANTIC_KEYS) {
    const lch = parseColorOklch(colors[key]);
    if (lch) parsed[key] = lch;
  }

  const violations: HueClearanceViolation[] = [];

  // 1. Check perceptual lightness clearance between each semantic token and surface.
  for (const key of SEMANTIC_KEYS) {
    const token = parsed[key];
    if (!token) continue;
    const deltaL = Math.abs(token.l - surface.l);
    if (deltaL < minSurfaceDelta) {
      violations.push({
        kind: "surface_lightness",
        pair: ["surface", key],
        measured: Number(deltaL.toFixed(3)),
        minimum: minSurfaceDelta,
        message: `${key} lightness delta (${deltaL.toFixed(2)}) is too close to surface (min ${minSurfaceDelta.toFixed(2)})`,
      });
    }
  }

  // 2. Check pairwise OKLCH hue-angle separation between chromatic semantic tokens.
  for (let i = 0; i < SEMANTIC_KEYS.length; i += 1) {
    const aKey = SEMANTIC_KEYS[i];
    const a = parsed[aKey];
    if (!a || a.c < chromaFloor) continue;
    for (let j = i + 1; j < SEMANTIC_KEYS.length; j += 1) {
      const bKey = SEMANTIC_KEYS[j];
      const b = parsed[bKey];
      if (!b || b.c < chromaFloor) continue;
      const angle = hueAngleDistance(a.h, b.h);
      if (angle < minHueSep) {
        violations.push({
          kind: "hue_collision",
          pair: [aKey, bKey],
          measured: Number(angle.toFixed(1)),
          minimum: minHueSep,
          message: `${aKey} and ${bKey} hues are only ${angle.toFixed(1)}° apart in OKLCH (min ${minHueSep}°)`,
        });
      }
    }
  }

  if (violations.length === 0) {
    return { ok: true, violations: [], adjustedColors: { ...colors } };
  }

  // Build an adjusted copy: preserve status semantics first (`danger`, `warn`, `ok`, `info`),
  // shifting colliding tokens (especially `accent`) to the nearest clear OKLCH hue
  // and ensuring every token maintains surface lightness separation after sRGB rounding.
  const adjusted: { -readonly [K in keyof ThemeColors]: ThemeColors[K] } = { ...colors };
  const lockedHues: number[] = [];
  const resolutionOrder: readonly SemanticColorKey[] = ["danger", "warn", "ok", "info", "accent"];

  for (const key of resolutionOrder) {
    const original = parsed[key];
    if (!original) continue;
    let next = separateFromSurface(original, surface.l, minSurfaceDelta);
    if (next.c >= chromaFloor) {
      const collides = lockedHues.some((h) => hueAngleDistance(next.h, h) < minHueSep);
      if (collides) {
        const seed = key === "accent" ? next.h : PREFERRED_SEMANTIC_HUES[key];
        // Add a small 2-degree safety margin for 8-bit sRGB rounding drift.
        const clearedHue = findClearedHue(seed, lockedHues, minHueSep + 2);
        next = { l: next.l, c: next.c, h: clearedHue };
      }
    }
    const rgb = oklchToRgb(next);
    const rounded = rgbToOklch(rgb);
    adjusted[key] = formatHex(rgb);
    if (rounded.c >= chromaFloor) {
      lockedHues.push(rounded.h);
    }
  }

  return {
    ok: false,
    violations,
    adjustedColors: adjusted,
  };
}

function tripletToHex(triplet: string): string {
  const parts = triplet.split(" ").map(Number);
  return formatHex([parts[0] ?? 0, parts[1] ?? 0, parts[2] ?? 0]);
}

/**
 * Evaluates hue and surface-lightness clearance for a full theme after
 * deriving any omitted status tokens through `deriveTokens`. Does not mutate
 * the theme's colors.
 */
export function checkThemeHueClearance(
  theme: Pick<GitPulseTheme, "appearance" | "colors">,
  options: StatusHueClearanceOptions = {},
): StatusHueClearanceResult {
  const { colors } = theme;
  const derived = deriveTokens(
    {
      base: colors.base,
      accent: colors.accent,
      contrast: colors.contrast ?? SHIPPED_CONTRAST,
      ...(colors.ok === undefined ? {} : { ok: colors.ok }),
      ...(colors.warn === undefined ? {} : { warn: colors.warn }),
      ...(colors.danger === undefined ? {} : { danger: colors.danger }),
      ...(colors.info === undefined ? {} : { info: colors.info }),
      ...(colors.text === undefined ? {} : { text: colors.text }),
      ...(colors.textMuted === undefined ? {} : { textMuted: colors.textMuted }),
    },
    theme.appearance,
  );
  if (!derived.ok) {
    return validateStatusHueClearance(colors, options);
  }
  const effective: ThemeColors = {
    ...colors,
    base: tripletToHex(derived.tokens["--c-bg"]),
    accent: tripletToHex(derived.tokens["--c-accent"]),
    ok: tripletToHex(derived.tokens["--c-ok"]),
    warn: tripletToHex(derived.tokens["--c-warn"]),
    danger: tripletToHex(derived.tokens["--c-danger"]),
    info: tripletToHex(derived.tokens["--c-info"]),
  };
  return validateStatusHueClearance(effective, options);
}

const CLEARANCE_TOKEN_LABELS: Readonly<Record<StatusClearanceToken, string>> = {
  surface: "Surface",
  ok: "Ok",
  warn: "Warn",
  danger: "Danger",
  info: "Info",
  accent: "Accent",
};

/** Human-readable list of colliding token pairs (e.g. `Accent / Danger (5.2°)`). */
export function formatHueCollisionPairs(violations: readonly HueClearanceViolation[]): string {
  return violations
    .filter((v) => v.kind === "hue_collision")
    .map((v) => {
      const [a, b] = v.pair[1] === "accent" ? [v.pair[1], v.pair[0]] : v.pair;
      return `${CLEARANCE_TOKEN_LABELS[a]} / ${CLEARANCE_TOKEN_LABELS[b]} (${v.measured.toFixed(1)}°)`;
    })
    .join(", ");
}
