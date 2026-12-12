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
import { formatHex, parseHex } from "../color/oklch";
import { isBuiltinBackdrop } from "./backdrops";

export const THEME_SCHEMA_ID = "waylode-theme/1";
export const THEME_SCHEMA_V2_ID = "waylode-theme/2";
export const LEGACY_THEME_SCHEMA_ID = "gitpulse-theme/1";
export type ThemeSchemaId = typeof THEME_SCHEMA_ID | typeof THEME_SCHEMA_V2_ID;

export const DIURNAL_PHASES = ["dawn", "day", "dusk", "night"] as const;
export type DiurnalPhase = (typeof DIURNAL_PHASES)[number];

export const THEME_CATEGORIES = [
  "featured",
  "seasonal",
  "diurnal",
  "festive",
  "brand",
  "developer",
  "scifi",
  "standard",
] as const;
export type ThemeCategory = (typeof THEME_CATEGORIES)[number];

export const ALLOWED_SPDX_LICENSES = [
  "CC0-1.0",
  "CC-BY-4.0",
  "CC-BY-SA-4.0",
  "MIT",
  "Apache-2.0",
] as const;
export type AllowedSpdxLicense = (typeof ALLOWED_SPDX_LICENSES)[number];

const PACK_BACKDROP_REF_PATTERN = /^pack:[a-z0-9][a-z0-9-]{0,62}\/(?:dawn|day|dusk|night)$/;
const SHA256_HEX_PATTERN = /^[a-f0-9]{64}$/i;
const MAX_URL_LENGTH = 256;

export function isDiurnalPhase(value: unknown): value is DiurnalPhase {
  return typeof value === "string" && (DIURNAL_PHASES as readonly string[]).includes(value);
}

export function isThemeCategory(value: unknown): value is ThemeCategory {
  return typeof value === "string" && (THEME_CATEGORIES as readonly string[]).includes(value);
}

export function isAllowedSpdxLicense(value: unknown): value is AllowedSpdxLicense {
  return typeof value === "string" && (ALLOWED_SPDX_LICENSES as readonly string[]).includes(value);
}

/** Whether `ref` names a curated on-demand raster atmosphere pack asset (`pack:<id>/<phase>`). */
export function isPackBackdropRef(value: unknown): value is string {
  return typeof value === "string" && PACK_BACKDROP_REF_PATTERN.test(value);
}

/** Whether `ref` is an allow-listed backdrop reference (never an arbitrary URL). */
export function isAllowedBackdropRef(value: unknown): value is string {
  return value === "none" || isBuiltinBackdrop(value) || isPackBackdropRef(value);
}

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

export interface ThemeField {
  readonly hues: readonly [string, string, string, string];
  readonly gain: number;
}

export interface ThemeProvenance {
  readonly author: string;
  readonly license: AllowedSpdxLicense;
  readonly sourceUrl: string;
  readonly sha256?: string;
}

export interface ThemeFestiveWindow {
  readonly startMonth: number;
  readonly startDay: number;
  readonly endMonth: number;
  readonly endDay: number;
}

export interface ThemePhaseDefinition {
  readonly appearance: ThemeAppearance;
  readonly colors: ThemeColors;
  readonly field?: ThemeField;
  readonly backdropRef?: string;
  readonly provenance?: ThemeProvenance;
}

export type ThemePhases = Readonly<Record<DiurnalPhase, ThemePhaseDefinition>>;

export interface GitPulseTheme {
  readonly schema: ThemeSchemaId;
  readonly name: string;
  readonly appearance: ThemeAppearance;
  readonly colors: ThemeColors;
  readonly field?: ThemeField;
  readonly shape?: { readonly radiusScale: number };
  readonly fonts?: { readonly ui: string; readonly mono: string };
  readonly ansi?: Readonly<Partial<Record<AnsiColorKey, string>>>;
  readonly syntax?: Readonly<Partial<Record<ThemeSyntaxKey, string>>>;
  readonly category?: ThemeCategory;
  readonly festiveWindow?: ThemeFestiveWindow;
  readonly backdropRef?: string;
  readonly provenance?: ThemeProvenance;
  readonly phases?: ThemePhases;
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

  /** Strict integer within inclusive bounds. */
  integer(value: unknown, path: string, range: { min: number; max: number }): number | undefined {
    const num = this.number(value, path, range);
    if (num === undefined) return undefined;
    if (!Number.isInteger(num)) {
      this.error(path, "must be an integer");
      return undefined;
    }
    return num;
  }

  /** Strict HTTPS metadata URL for provenance attribution (never emitted into CSS). */
  httpsUrl(value: unknown, path: string): string | undefined {
    if (typeof value !== "string") {
      this.error(path, "must be a string");
      return undefined;
    }
    const trimmed = value.trim();
    if (trimmed.length === 0 || trimmed.length > MAX_URL_LENGTH) {
      this.error(path, `must be a non-empty HTTPS URL up to ${MAX_URL_LENGTH} characters`);
      return undefined;
    }
    if (/[\s"'<>\\;{}]/.test(trimmed)) {
      this.error(path, "must not contain whitespace, quotes, markup or CSS characters");
      return undefined;
    }
    let parsed: URL;
    try {
      parsed = new URL(trimmed);
    } catch {
      this.error(path, "must be a valid HTTPS URL");
      return undefined;
    }
    if (parsed.protocol !== "https:" || parsed.hostname === "") {
      this.error(path, "must use the https:// scheme");
      return undefined;
    }
    return parsed.toString();
  }

  /** Allow-listed backdrop reference (`none`, built-in ID, or `pack:<slug>/<phase>`). */
  backdropRef(value: unknown, path: string): string | undefined {
    if (typeof value !== "string") {
      this.error(path, "must be a string");
      return undefined;
    }
    if (!isAllowedBackdropRef(value)) {
      this.error(
        path,
        'must be "none", a built-in backdrop ID, or a curated pack asset reference (pack:<id>/<phase>); arbitrary URLs are forbidden',
      );
      return undefined;
    }
    return value;
  }
}

const COLOR_KEYS = ["base", "accent", "contrast", "ok", "warn", "danger", "info", "text", "textMuted"] as const;
const HEX_COLOR_KEYS = ["ok", "warn", "danger", "info", "text", "textMuted"] as const;

function readColors(reader: Reader, input: unknown, path = "colors"): ThemeColors | undefined {
  const object = reader.keysOf(input, path, COLOR_KEYS);
  if (!object) return undefined;
  const baseInput = reader.required(object, "base", `${path}.base`);
  const base = baseInput === undefined ? undefined : reader.hex(baseInput, `${path}.base`);
  const accentInput = reader.required(object, "accent", `${path}.accent`);
  const accent = accentInput === undefined ? undefined : reader.hex(accentInput, `${path}.accent`);
  const contrastInput = reader.own(object, "contrast");
  const contrast =
    contrastInput === undefined ? undefined : reader.number(contrastInput, `${path}.contrast`, CONTRAST_RANGE);

  const optional: { -readonly [K in (typeof HEX_COLOR_KEYS)[number]]?: string } = {};
  for (const key of HEX_COLOR_KEYS) {
    const value = reader.own(object, key);
    if (value === undefined) continue;
    const hex = reader.hex(value, `${path}.${key}`);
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

function readField(reader: Reader, input: unknown, path = "field"): ThemeField | undefined {
  const object = reader.keysOf(input, path, ["hues", "gain"]);
  if (!object) return undefined;
  const huesInput = reader.own(object, "hues");
  let hues: [string, string, string, string] | undefined;
  if (!Array.isArray(huesInput) || huesInput.length !== 4) {
    reader.error(`${path}.hues`, "must be an array of exactly four hex colors");
  } else {
    const read = huesInput.map((item: unknown, index: number) => reader.hex(item, `${path}.hues[${index}]`));
    const [a, b, c, d] = read;
    if (a !== undefined && b !== undefined && c !== undefined && d !== undefined) hues = [a, b, c, d];
  }
  const gainInput = reader.required(object, "gain", `${path}.gain`);
  const gain = gainInput === undefined ? undefined : reader.number(gainInput, `${path}.gain`, GAIN_RANGE);
  return hues !== undefined && gain !== undefined ? { hues, gain } : undefined;
}

function readProvenance(reader: Reader, input: unknown, path = "provenance"): ThemeProvenance | undefined {
  const object = reader.keysOf(input, path, ["author", "license", "sourceUrl", "sha256"]);
  if (!object) return undefined;
  const authorInput = reader.required(object, "author", `${path}.author`);
  const author = authorInput === undefined ? undefined : reader.name(authorInput, `${path}.author`);
  const licenseInput = reader.required(object, "license", `${path}.license`);
  let license: AllowedSpdxLicense | undefined;
  if (licenseInput !== undefined) {
    if (isAllowedSpdxLicense(licenseInput)) license = licenseInput;
    else reader.error(`${path}.license`, `must be one of ${ALLOWED_SPDX_LICENSES.join(", ")}`);
  }
  const sourceUrlInput = reader.required(object, "sourceUrl", `${path}.sourceUrl`);
  const sourceUrl = sourceUrlInput === undefined ? undefined : reader.httpsUrl(sourceUrlInput, `${path}.sourceUrl`);
  const sha256Input = reader.own(object, "sha256");
  let sha256: string | undefined;
  if (sha256Input !== undefined) {
    if (typeof sha256Input === "string" && SHA256_HEX_PATTERN.test(sha256Input)) {
      sha256 = sha256Input.toLowerCase();
    } else {
      reader.error(`${path}.sha256`, "must be a 64-character hexadecimal SHA-256 digest");
    }
  }
  if (author === undefined || license === undefined || sourceUrl === undefined) return undefined;
  return {
    author,
    license,
    sourceUrl,
    ...(sha256 === undefined ? {} : { sha256 }),
  };
}

function readFestiveWindow(reader: Reader, input: unknown): ThemeFestiveWindow | undefined {
  const object = reader.keysOf(input, "festiveWindow", ["startMonth", "startDay", "endMonth", "endDay"]);
  if (!object) return undefined;
  const startMonth = reader.integer(
    reader.required(object, "startMonth", "festiveWindow.startMonth"),
    "festiveWindow.startMonth",
    { min: 1, max: 12 },
  );
  const startDay = reader.integer(
    reader.required(object, "startDay", "festiveWindow.startDay"),
    "festiveWindow.startDay",
    { min: 1, max: 31 },
  );
  const endMonth = reader.integer(
    reader.required(object, "endMonth", "festiveWindow.endMonth"),
    "festiveWindow.endMonth",
    { min: 1, max: 12 },
  );
  const endDay = reader.integer(
    reader.required(object, "endDay", "festiveWindow.endDay"),
    "festiveWindow.endDay",
    { min: 1, max: 31 },
  );
  if (startMonth === undefined || startDay === undefined || endMonth === undefined || endDay === undefined) {
    return undefined;
  }
  return { startMonth, startDay, endMonth, endDay };
}

function readPhase(
  reader: Reader,
  input: unknown,
  phase: DiurnalPhase,
  rootProvenance: ThemeProvenance | undefined,
): ThemePhaseDefinition | undefined {
  const path = `phases.${phase}`;
  const object = reader.keysOf(input, path, ["appearance", "colors", "field", "backdropRef", "provenance"]);
  if (!object) return undefined;
  const appearanceInput = reader.required(object, "appearance", `${path}.appearance`);
  let appearance: ThemeAppearance | undefined;
  if (appearanceInput === "dark" || appearanceInput === "light") appearance = appearanceInput;
  else if (appearanceInput !== undefined) reader.error(`${path}.appearance`, 'must be "dark" or "light"');

  const colorsInput = reader.required(object, "colors", `${path}.colors`);
  const colors = colorsInput === undefined ? undefined : readColors(reader, colorsInput, `${path}.colors`);
  const fieldInput = reader.own(object, "field");
  const field = fieldInput === undefined ? undefined : readField(reader, fieldInput, `${path}.field`);
  const backdropRefInput = reader.own(object, "backdropRef");
  const backdropRef =
    backdropRefInput === undefined ? undefined : reader.backdropRef(backdropRefInput, `${path}.backdropRef`);
  const provenanceInput = reader.own(object, "provenance");
  const provenance =
    provenanceInput === undefined ? undefined : readProvenance(reader, provenanceInput, `${path}.provenance`);

  if (backdropRef !== undefined && isPackBackdropRef(backdropRef) && provenance === undefined && rootProvenance === undefined) {
    reader.error(
      `${path}.provenance`,
      "is required (or top-level provenance must be provided) when referencing a raster pack backdrop",
    );
  }
  if (appearance === undefined || colors === undefined) return undefined;
  return {
    appearance,
    colors,
    ...(field === undefined ? {} : { field }),
    ...(backdropRef === undefined ? {} : { backdropRef }),
    ...(provenance === undefined ? {} : { provenance }),
  };
}

function readPhases(
  reader: Reader,
  input: unknown,
  rootProvenance: ThemeProvenance | undefined,
): ThemePhases | undefined {
  const object = reader.keysOf(input, "phases", DIURNAL_PHASES);
  if (!object) return undefined;
  const out: Partial<Record<DiurnalPhase, ThemePhaseDefinition>> = {};
  for (const phase of DIURNAL_PHASES) {
    const phaseInput = reader.required(object, phase, `phases.${phase}`);
    const parsed = phaseInput === undefined ? undefined : readPhase(reader, phaseInput, phase, rootProvenance);
    if (parsed !== undefined) out[phase] = parsed;
  }
  if (out.dawn && out.day && out.dusk && out.night) {
    return { dawn: out.dawn, day: out.day, dusk: out.dusk, night: out.night };
  }
  return undefined;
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

const TOP_LEVEL_KEYS_V2 = [
  ...TOP_LEVEL_KEYS,
  "category",
  "festiveWindow",
  "backdropRef",
  "provenance",
  "phases",
] as const;

/** Validates untrusted theme data (`waylode-theme/1`, legacy `gitpulse-theme/1`, or `waylode-theme/2`). The returned theme is a fresh object. */
export function validateTheme(input: unknown): ThemeValidation {
  const reader = new Reader();
  if (!isRecord(input)) {
    reader.error("(theme)", "must be an object");
    return { ok: false, errors: reader.errors };
  }
  const rawSchema = Object.hasOwn(input, "schema") ? input.schema : undefined;
  const isV2 = rawSchema === THEME_SCHEMA_V2_ID;
  const root = reader.keysOf(input, "", isV2 ? TOP_LEVEL_KEYS_V2 : TOP_LEVEL_KEYS);
  if (!root) return { ok: false, errors: reader.errors };

  const schemaInput = reader.own(root, "schema");
  if (
    schemaInput !== THEME_SCHEMA_ID &&
    schemaInput !== THEME_SCHEMA_V2_ID &&
    schemaInput !== LEGACY_THEME_SCHEMA_ID
  ) {
    reader.error("schema", `must be "${THEME_SCHEMA_ID}" or "${THEME_SCHEMA_V2_ID}"`);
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

  let category: ThemeCategory | undefined;
  let festiveWindow: ThemeFestiveWindow | undefined;
  let backdropRef: string | undefined;
  let provenance: ThemeProvenance | undefined;
  let phases: ThemePhases | undefined;

  if (isV2) {
    const categoryInput = reader.own(root, "category");
    if (categoryInput !== undefined) {
      if (isThemeCategory(categoryInput)) category = categoryInput;
      else reader.error("category", `must be one of ${THEME_CATEGORIES.join(", ")}`);
    }
    const festiveInput = reader.own(root, "festiveWindow");
    if (festiveInput !== undefined) festiveWindow = readFestiveWindow(reader, festiveInput);

    const backdropRefInput = reader.own(root, "backdropRef");
    if (backdropRefInput !== undefined) backdropRef = reader.backdropRef(backdropRefInput, "backdropRef");

    const provenanceInput = reader.own(root, "provenance");
    if (provenanceInput !== undefined) provenance = readProvenance(reader, provenanceInput, "provenance");

    if (backdropRef !== undefined && isPackBackdropRef(backdropRef) && provenance === undefined) {
      reader.error("provenance", "is required when backdropRef references a raster pack asset");
    }

    const phasesInput = reader.own(root, "phases");
    if (phasesInput !== undefined) phases = readPhases(reader, phasesInput, provenance);
  }

  if (reader.errors.length > 0 || name === undefined || appearance === undefined || colors === undefined) {
    return { ok: false, errors: reader.errors };
  }
  const theme: GitPulseTheme = {
    schema: isV2 ? THEME_SCHEMA_V2_ID : THEME_SCHEMA_ID,
    name,
    appearance,
    colors,
    ...(field === undefined ? {} : { field }),
    ...(shape === undefined ? {} : { shape }),
    ...(fonts === undefined ? {} : { fonts }),
    ...(ansi === undefined ? {} : { ansi }),
    ...(syntax === undefined ? {} : { syntax }),
    ...(category === undefined ? {} : { category }),
    ...(festiveWindow === undefined ? {} : { festiveWindow }),
    ...(backdropRef === undefined ? {} : { backdropRef }),
    ...(provenance === undefined ? {} : { provenance }),
    ...(phases === undefined ? {} : { phases }),
  };
  return { ok: true, theme, ignoredKeys: reader.ignored };
}

export interface ResolvedThemePhase {
  readonly phase: DiurnalPhase | null;
  readonly appearance: ThemeAppearance;
  readonly colors: ThemeColors;
  readonly field?: ThemeField;
  readonly backdropRef?: string;
  readonly provenance?: ThemeProvenance;
}

/**
 * Resolves the active phase palette for a theme. For `waylode-theme/2` themes
 * defining `phases`, selects the requested diurnal phase; otherwise returns the
 * theme's top-level palette and backdrop metadata.
 */
export function resolveThemePhase(theme: GitPulseTheme, phase?: DiurnalPhase): ResolvedThemePhase {
  if (phase && theme.phases && theme.phases[phase]) {
    const active = theme.phases[phase];
    return {
      phase,
      appearance: active.appearance,
      colors: active.colors,
      field: active.field ?? theme.field,
      backdropRef: active.backdropRef ?? theme.backdropRef,
      provenance: active.provenance ?? theme.provenance,
    };
  }
  return {
    phase: null,
    appearance: theme.appearance,
    colors: theme.colors,
    field: theme.field,
    backdropRef: theme.backdropRef,
    provenance: theme.provenance,
  };
}

export type ThemeExport =
  | { readonly ok: true; readonly theme: GitPulseTheme; readonly json: string }
  | { readonly ok: false; readonly errors: readonly ThemeError[] };

/**
 * Builds a theme file from inputs. The candidate goes through
 * `validateTheme` before it is returned, so what is written is exactly what an
 * import would accept, and the returned theme is the validator's output.
 */
export function exportTheme(
  inputs: Omit<GitPulseTheme, "schema"> & { readonly schema?: ThemeSchemaId },
): ThemeExport {
  const wantsV2 =
    inputs.schema === THEME_SCHEMA_V2_ID ||
    inputs.phases !== undefined ||
    inputs.category !== undefined ||
    inputs.festiveWindow !== undefined ||
    inputs.backdropRef !== undefined ||
    inputs.provenance !== undefined;
  const candidate: Record<string, unknown> = {
    ...inputs,
    schema: wantsV2 ? THEME_SCHEMA_V2_ID : THEME_SCHEMA_ID,
  };
  const checked = validateTheme(candidate);
  if (!checked.ok) return checked;
  return { ok: true, theme: checked.theme, json: JSON.stringify(checked.theme, null, 2) };
}
