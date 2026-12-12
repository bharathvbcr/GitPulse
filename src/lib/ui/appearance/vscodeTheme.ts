/**
 * VS Code color theme (`.json` / JSONC) and `.vsix` extension archive importer.
 *
 * Converts untrusted VS Code theme files into validated `gitpulse-theme/1`
 * palettes through `validateTheme` and `deriveTokens`, enforcing >= 30 deg
 * OKLCH hue separation between vibrant accents and semantic status colors so
 * imported accents never masquerade as success, warning, danger, or info.
 */
import { deriveTokens, SHIPPED_BASE_HEX, SHIPPED_CONTRAST, STATUS_HUES, type Appearance } from "../color/derive";
import { ensureContrast, TEXT_MIN } from "../color/guard";
import {
  clampToGamut,
  formatHex,
  normalizeHue,
  oklchToRgb,
  relativeLuminance,
  rgbToOklch,
  type Oklch,
  type Rgb,
} from "../color/oklch";
import { MAX_NAME_LENGTH, THEME_SYNTAX_KEYS, validateTheme, type ThemeSyntaxKey } from "./themeSchema";
import type { ThemeImport } from "./themeFile";

export const MAX_VSCODE_JSON_BYTES = 512 * 1024;
export const MAX_VSIX_BYTES = 2 * 1024 * 1024;
export const MAX_VSIX_ENTRIES = 256;
export const MAX_VSIX_ENTRY_BYTES = 512 * 1024;
export const MAX_VSCODE_COLOR_KEYS = 3000;
export const MAX_VSCODE_TOKEN_COLOR_RULES = 2000;
export const MAX_VSCODE_SEMANTIC_TOKEN_KEYS = 500;
export const MAX_INCLUDE_DEPTH = 4;
export const MIN_STATUS_ACCENT_SEPARATION = 30;

const ZIP_EOCD_SIG = 0x06054b50;
const ZIP_CD_SIG = 0x02014b50;
const ZIP_LFH_SIG = 0x04034b50;
const ZIP_METHOD_STORED = 0;
const ZIP_METHOD_DEFLATE = 8;

const DEFAULT_DARK_BASE: Rgb = [30, 30, 30];
const DEFAULT_LIGHT_BASE: Rgb = [255, 255, 255];
const DEFAULT_ACCENT: Readonly<Record<Appearance, string>> = {
  dark: "#4f8cff",
  light: "#2563eb",
};
const ACHROMATIC_ACCENT_CHROMA = 0.04;

export interface VsCodeThemeHints {
  readonly fallbackName?: string;
  readonly appearanceHint?: Appearance;
}

/**
 * Strips `//` line comments, `/* ... * /` block comments, and trailing commas
 * outside string literals without touching URLs or escaped quotes in strings.
 */
export function stripJsonc(text: string): string {
  const withoutComments = stripJsoncComments(text);
  return stripTrailingCommas(withoutComments);
}

function stripJsoncComments(text: string): string {
  let out = "";
  let i = 0;
  let inString = false;
  let escaped = false;
  while (i < text.length) {
    const ch = text[i];
    if (inString) {
      out += ch;
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
      i += 1;
      continue;
    }
    if (ch === '"') {
      inString = true;
      out += ch;
      i += 1;
      continue;
    }
    if (ch === "/" && text[i + 1] === "/") {
      i += 2;
      while (i < text.length && text[i] !== "\n" && text[i] !== "\r") i += 1;
      continue;
    }
    if (ch === "/" && text[i + 1] === "*") {
      i += 2;
      while (i < text.length && !(text[i] === "*" && text[i + 1] === "/")) i += 1;
      if (i < text.length) i += 2;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

function stripTrailingCommas(text: string): string {
  let out = "";
  let i = 0;
  let inString = false;
  let escaped = false;
  while (i < text.length) {
    const ch = text[i];
    if (inString) {
      out += ch;
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
      i += 1;
      continue;
    }
    if (ch === '"') {
      inString = true;
      out += ch;
      i += 1;
      continue;
    }
    if (ch === ",") {
      let lookahead = i + 1;
      while (lookahead < text.length && /\s/.test(text[lookahead])) lookahead += 1;
      if (text[lookahead] === "}" || text[lookahead] === "]") {
        i += 1;
        continue;
      }
    }
    out += ch;
    i += 1;
  }
  return out;
}

const HEX_3_OR_4 = /^#[0-9a-fA-F]{3,4}$/;
const HEX_6_OR_8 = /^#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?$/;

/** Parses `#rgb`, `#rgba`, `#rrggbb`, or `#rrggbbaa`, compositing alpha over `backdrop`. */
export function parseHexWithAlpha(raw: unknown, backdrop: Rgb): Rgb | null {
  if (typeof raw !== "string") return null;
  const trimmed = raw.trim();
  let r: number;
  let g: number;
  let b: number;
  let a = 255;
  if (HEX_3_OR_4.test(trimmed)) {
    r = Number.parseInt(trimmed[1] + trimmed[1], 16);
    g = Number.parseInt(trimmed[2] + trimmed[2], 16);
    b = Number.parseInt(trimmed[3] + trimmed[3], 16);
    if (trimmed.length === 5) {
      a = Number.parseInt(trimmed[4] + trimmed[4], 16);
    }
  } else if (HEX_6_OR_8.test(trimmed)) {
    r = Number.parseInt(trimmed.slice(1, 3), 16);
    g = Number.parseInt(trimmed.slice(3, 5), 16);
    b = Number.parseInt(trimmed.slice(5, 7), 16);
    if (trimmed.length === 9) {
      a = Number.parseInt(trimmed.slice(7, 9), 16);
    }
  } else {
    return null;
  }
  if (a >= 255) return [r, g, b];
  const alpha = a / 255;
  return [
    Math.round(r * alpha + backdrop[0] * (1 - alpha)),
    Math.round(g * alpha + backdrop[1] * (1 - alpha)),
    Math.round(b * alpha + backdrop[2] * (1 - alpha)),
  ];
}

/**
 * Shortest angular distance in degrees between two hues in `[-180, 180)`.
 */
export function signedHueDistance(fromHue: number, toHue: number): number {
  const delta = normalizeHue(toHue - fromHue);
  return delta >= 180 ? delta - 360 : delta;
}

/**
 * Rotates `statusHue` in OKLCH so it sits at least `minSeparation` degrees
 * away from vibrant accents (`accent.c >= 0.04`).
 */
export function clearHueFromAccent(
  statusHue: number,
  accent: Oklch,
  minSeparation = MIN_STATUS_ACCENT_SEPARATION,
): number {
  const normalized = normalizeHue(statusHue);
  if (!Number.isFinite(accent.c) || accent.c < ACHROMATIC_ACCENT_CHROMA) return normalized;
  const delta = signedHueDistance(accent.h, normalized);
  if (Math.abs(delta) >= minSeparation) return normalized;
  return delta >= 0
    ? normalizeHue(accent.h + minSeparation)
    : normalizeHue(accent.h - minSeparation);
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function pickColor(
  colors: Record<string, unknown>,
  keys: readonly string[],
  backdrop: Rgb,
): Rgb | undefined {
  for (const key of keys) {
    if (!Object.hasOwn(colors, key)) continue;
    const parsed = parseHexWithAlpha(colors[key], backdrop);
    if (parsed) return parsed;
  }
  return undefined;
}

function sanitizeThemeName(raw: unknown, fallback = "Imported VS Code Theme"): string {
  const source = typeof raw === "string" ? raw : fallback;
  const cleaned = source
    .replace(/\b(?:url|var)\s*\(/gi, "(")
    .replace(/z-?index/gi, "")
    .replace(/([A-Za-z0-9_-])\(/g, "$1 (")
    .replace(/[^\p{L}\p{N} _.'&+()-]+/gu, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, MAX_NAME_LENGTH)
    .trim();
  return cleaned || fallback.slice(0, MAX_NAME_LENGTH);
}

function inferAppearance(rawType: unknown, base: Rgb | undefined, hint?: Appearance): Appearance {
  if (rawType === "light" || rawType === "hcLight") return "light";
  if (rawType === "dark" || rawType === "hcDark") return "dark";
  if (hint) return hint;
  if (base) return relativeLuminance(base) >= 0.25 ? "light" : "dark";
  return "dark";
}

function fitReadableColor(candidate: Rgb, base: Rgb, appearance: Appearance): Rgb {
  const direct = ensureContrast(candidate, base, TEXT_MIN);
  if (direct.ok) return direct.color;
  const lch = rgbToOklch(candidate);
  const targetL = appearance === "dark" ? 0.78 : 0.45;
  const shifted = oklchToRgb(clampToGamut({ l: targetL, c: lch.c, h: lch.h }));
  const retried = ensureContrast(shifted, base, TEXT_MIN);
  if (retried.ok) return retried.color;
  const fallback = appearance === "dark" ? [233, 237, 248] : [34, 40, 62];
  return [fallback[0], fallback[1], fallback[2]];
}

function clearAndFitStatusColor(
  candidate: Rgb | undefined,
  defaultHue: number,
  accent: Oklch,
  base: Rgb,
  appearance: Appearance,
): string {
  const sourceLch: Oklch = candidate
    ? rgbToOklch(candidate)
    : {
        l: appearance === "dark" ? 0.78 : 0.48,
        c: appearance === "dark" ? 0.15 : 0.14,
        h: defaultHue,
      };
  const safeHue = clearHueFromAccent(
    sourceLch.c >= ACHROMATIC_ACCENT_CHROMA ? sourceLch.h : defaultHue,
    accent,
  );
  const clearedRgb = oklchToRgb(
    clampToGamut({
      l: sourceLch.l,
      c: Math.max(sourceLch.c, 0.11),
      h: safeHue,
    }),
  );
  let fitted = fitReadableColor(clearedRgb, base, appearance);
  if (accent.c >= ACHROMATIC_ACCENT_CHROMA) {
    const fittedDelta = signedHueDistance(accent.h, rgbToOklch(fitted).h);
    if (Math.abs(fittedDelta) < MIN_STATUS_ACCENT_SEPARATION) {
      const nudge = signedHueDistance(accent.h, safeHue) >= 0 ? 4 : -4;
      const nudgedRgb = oklchToRgb(
        clampToGamut({
          l: sourceLch.l,
          c: Math.max(sourceLch.c, 0.11),
          h: normalizeHue(safeHue + nudge),
        }),
      );
      fitted = fitReadableColor(nudgedRgb, base, appearance);
    }
  }
  return formatHex(fitted);
}

const MAX_SCOPES_PER_TOKEN_RULE = 64;

/**
 * Ordered TextMate scope prefixes mapped to `THEME_SYNTAX_KEYS`.
 * More specific compound prefixes (e.g. `keyword.operator`, `string.regexp`,
 * `variable.other.property`, `support.type.property-name`) appear before their
 * broader parents so scopes resolve to the most specific token key.
 */
const TEXTMATE_SCOPE_RULES: readonly {
  readonly prefix: string;
  readonly key: ThemeSyntaxKey;
  readonly rank: number;
}[] = [
  { prefix: "keyword.operator", key: "operator", rank: 0 },
  { prefix: "string.regexp", key: "regex", rank: 0 },
  { prefix: "variable.other.property", key: "property", rank: 0 },
  { prefix: "variable.other.object.property", key: "property", rank: 1 },
  { prefix: "support.type.property-name", key: "property", rank: 2 },
  { prefix: "meta.property-name", key: "property", rank: 3 },
  { prefix: "entity.other.attribute-name", key: "attribute", rank: 0 },
  { prefix: "meta.attribute", key: "attribute", rank: 1 },
  { prefix: "meta.decorator", key: "attribute", rank: 2 },
  { prefix: "keyword.control", key: "keyword", rank: 0 },
  { prefix: "keyword", key: "keyword", rank: 1 },
  { prefix: "storage.type", key: "keyword", rank: 2 },
  { prefix: "storage.modifier", key: "keyword", rank: 3 },
  { prefix: "storage", key: "keyword", rank: 4 },
  { prefix: "entity.name.type", key: "type", rank: 0 },
  { prefix: "entity.name.class", key: "type", rank: 1 },
  { prefix: "entity.name.struct", key: "type", rank: 2 },
  { prefix: "entity.name.interface", key: "type", rank: 3 },
  { prefix: "entity.name.enum", key: "type", rank: 4 },
  { prefix: "support.type", key: "type", rank: 5 },
  { prefix: "support.class", key: "type", rank: 6 },
  { prefix: "string.quoted", key: "string", rank: 0 },
  { prefix: "string.template", key: "string", rank: 1 },
  { prefix: "string", key: "string", rank: 2 },
  { prefix: "constant.numeric", key: "number", rank: 0 },
  { prefix: "entity.name.function", key: "function", rank: 0 },
  { prefix: "support.function", key: "function", rank: 1 },
  { prefix: "meta.function-call", key: "function", rank: 2 },
  { prefix: "variable.other", key: "variable", rank: 0 },
  { prefix: "variable.parameter", key: "variable", rank: 1 },
  { prefix: "variable", key: "variable", rank: 2 },
  { prefix: "punctuation.definition", key: "punctuation", rank: 0 },
  { prefix: "punctuation.separator", key: "punctuation", rank: 1 },
  { prefix: "punctuation.terminator", key: "punctuation", rank: 2 },
  { prefix: "punctuation", key: "punctuation", rank: 3 },
  { prefix: "meta.brace", key: "punctuation", rank: 4 },
];

const SEMANTIC_TOKEN_MAP: Readonly<Record<string, { readonly key: ThemeSyntaxKey; readonly rank: number }>> = {
  keyword: { key: "keyword", rank: 0 },
  type: { key: "type", rank: 0 },
  class: { key: "type", rank: 1 },
  interface: { key: "type", rank: 2 },
  struct: { key: "type", rank: 3 },
  enum: { key: "type", rank: 4 },
  typeParameter: { key: "type", rank: 5 },
  string: { key: "string", rank: 0 },
  number: { key: "number", rank: 0 },
  function: { key: "function", rank: 0 },
  method: { key: "function", rank: 1 },
  operator: { key: "operator", rank: 0 },
  decorator: { key: "attribute", rank: 0 },
  attribute: { key: "attribute", rank: 1 },
  property: { key: "property", rank: 0 },
  enumMember: { key: "property", rank: 1 },
  regexp: { key: "regex", rank: 0 },
  variable: { key: "variable", rank: 0 },
  parameter: { key: "variable", rank: 1 },
  punctuation: { key: "punctuation", rank: 0 },
};

function scopeMatchesPrefix(scope: string, prefix: string): boolean {
  return scope === prefix || scope.startsWith(`${prefix}.`);
}

function splitRuleScopes(rawScope: unknown): string[] {
  const rawList: string[] = [];
  if (typeof rawScope === "string") {
    rawList.push(...rawScope.split(","));
  } else if (Array.isArray(rawScope)) {
    for (const item of rawScope) {
      if (rawList.length >= MAX_SCOPES_PER_TOKEN_RULE) break;
      if (typeof item === "string") {
        rawList.push(...item.split(","));
      }
    }
  }
  const scopes: string[] = [];
  for (const item of rawList) {
    if (scopes.length >= MAX_SCOPES_PER_TOKEN_RULE) break;
    const trimmed = item.trim().toLowerCase();
    if (!trimmed) continue;
    // In descendant selectors like "source.ts keyword.control", match the target scope.
    const leaf = trimmed.split(/\s+/).pop();
    if (leaf) scopes.push(leaf);
  }
  return scopes;
}

/**
 * Extracts bounded syntax token colors from VS Code `tokenColors` and
 * `semanticTokenColors`, compositing alpha over `baseRgb` and fitting every
 * color to `TEXT_MIN` contrast against `baseRgb`.
 */
function extractSyntaxTokens(
  parsed: Record<string, unknown>,
  baseRgb: Rgb,
  appearance: Appearance,
): Partial<Record<ThemeSyntaxKey, string>> {
  const bestTextMate = new Map<ThemeSyntaxKey, { rank: number; rgb: Rgb }>();
  if (Array.isArray(parsed.tokenColors)) {
    const ruleLimit = Math.min(parsed.tokenColors.length, MAX_VSCODE_TOKEN_COLOR_RULES);
    for (let i = 0; i < ruleLimit; i += 1) {
      const rule = parsed.tokenColors[i];
      if (!isPlainRecord(rule) || !isPlainRecord(rule.settings)) continue;
      const rgb = parseHexWithAlpha(rule.settings.foreground, baseRgb);
      if (!rgb) continue;
      const scopes = splitRuleScopes(rule.scope);
      for (const scope of scopes) {
        const matched = TEXTMATE_SCOPE_RULES.find((entry) => scopeMatchesPrefix(scope, entry.prefix));
        if (!matched) continue;
        const existing = bestTextMate.get(matched.key);
        if (!existing || matched.rank <= existing.rank) {
          bestTextMate.set(matched.key, { rank: matched.rank, rgb });
        }
      }
    }
  }

  const bestSemantic = new Map<ThemeSyntaxKey, { rank: number; rgb: Rgb }>();
  if (isPlainRecord(parsed.semanticTokenColors)) {
    const keys = Object.keys(parsed.semanticTokenColors);
    const keyLimit = Math.min(keys.length, MAX_VSCODE_SEMANTIC_TOKEN_KEYS);
    for (let i = 0; i < keyLimit; i += 1) {
      const selector = keys[i];
      const value = parsed.semanticTokenColors[selector];
      const rawColor =
        typeof value === "string"
          ? value
          : isPlainRecord(value)
            ? value.foreground
            : undefined;
      const rgb = parseHexWithAlpha(rawColor, baseRgb);
      if (!rgb) continue;
      const colonIdx = selector.indexOf(":");
      const hasLang = colonIdx >= 0;
      const withoutLang = hasLang ? selector.slice(0, colonIdx) : selector;
      const dotIdx = withoutLang.indexOf(".");
      const hasModifier = dotIdx >= 0;
      const tokenType = hasModifier ? withoutLang.slice(0, dotIdx) : withoutLang;
      if (!Object.hasOwn(SEMANTIC_TOKEN_MAP, tokenType)) continue;
      const mapping = SEMANTIC_TOKEN_MAP[tokenType];
      const rank = mapping.rank + (hasModifier ? 10 : 0) + (hasLang ? 100 : 0);
      const existing = bestSemantic.get(mapping.key);
      if (!existing || rank <= existing.rank) {
        bestSemantic.set(mapping.key, { rank, rgb });
      }
    }
  }

  const syntax: Partial<Record<ThemeSyntaxKey, string>> = {};
  for (const key of THEME_SYNTAX_KEYS) {
    const picked = bestSemantic.get(key) ?? bestTextMate.get(key);
    if (!picked) continue;
    syntax[key] = formatHex(fitReadableColor(picked.rgb, baseRgb, appearance));
  }
  return syntax;
}

function extractThemeNameFromFileName(fileName?: string): string | undefined {
  if (!fileName) return undefined;
  const leaf = fileName.split(/[\\/]/).pop() ?? "";
  return leaf.replace(/\.(?:vsix|jsonc|json)$/i, "").replace(/[-_]+/g, " ").trim() || undefined;
}

/** Returns true when parsed JSON looks like a VS Code color theme (not `gitpulse-theme/1`). */
export function isVsCodeThemeObject(parsed: unknown): parsed is Record<string, unknown> {
  return (
    isPlainRecord(parsed) &&
    !Object.hasOwn(parsed, "schema") &&
    isPlainRecord(parsed.colors)
  );
}

/**
 * Parses and converts a VS Code `.json` / JSONC theme string into a validated
 * `gitpulse-theme/1` palette with OKLCH accent-status hue clearance (`>= 30 deg`).
 */
export function importVsCodeThemeText(text: string, hints: VsCodeThemeHints = {}): ThemeImport {
  if (new TextEncoder().encode(text).length > MAX_VSCODE_JSON_BYTES) {
    return {
      ok: false,
      reason: `The VS Code theme is larger than ${MAX_VSCODE_JSON_BYTES / 1024} KB.`,
      errors: [],
    };
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(stripJsonc(text));
  } catch {
    return { ok: false, reason: "The VS Code theme isn't valid JSON/JSONC.", errors: [] };
  }
  if (!isPlainRecord(parsed) || !isPlainRecord(parsed.colors)) {
    return { ok: false, reason: "The theme file has no VS Code `colors` object.", errors: [] };
  }
  return importVsCodeThemeObject(parsed, hints);
}

/**
 * Converts an already-parsed VS Code theme object into a validated
 * `gitpulse-theme/1` palette with OKLCH accent-status hue clearance (`>= 30 deg`).
 */
export function importVsCodeThemeObject(
  parsed: Record<string, unknown>,
  hints: VsCodeThemeHints = {},
): ThemeImport {
  if (!isPlainRecord(parsed.colors)) {
    return { ok: false, reason: "The theme file has no VS Code `colors` object.", errors: [] };
  }
  const colorEntries = Object.keys(parsed.colors);
  if (colorEntries.length > MAX_VSCODE_COLOR_KEYS) {
    return {
      ok: false,
      reason: `The VS Code theme defines ${colorEntries.length} color keys; the limit is ${MAX_VSCODE_COLOR_KEYS}.`,
      errors: [],
    };
  }

  const initialIsLight =
    parsed.type === "light" ||
    parsed.type === "hcLight" ||
    (parsed.type !== "dark" && parsed.type !== "hcDark" && hints.appearanceHint === "light");
  const initialBackdrop = initialIsLight ? DEFAULT_LIGHT_BASE : DEFAULT_DARK_BASE;
  const baseRaw = pickColor(
    parsed.colors,
    ["editor.background", "sideBar.background", "panel.background", "workbench.background"],
    initialBackdrop,
  );
  const appearance = inferAppearance(parsed.type, baseRaw, hints.appearanceHint);
  const fallbackBaseHex = SHIPPED_BASE_HEX[appearance];
  const baseRgb =
    baseRaw ??
    parseHexWithAlpha(fallbackBaseHex, appearance === "light" ? DEFAULT_LIGHT_BASE : DEFAULT_DARK_BASE) ??
    initialBackdrop;
  const baseHex = formatHex(baseRgb);

  const accentRaw =
    pickColor(
      parsed.colors,
      [
        "focusBorder",
        "button.background",
        "textLink.foreground",
        "activityBarBadge.background",
        "statusBar.background",
      ],
      baseRgb,
    ) ?? (parseHexWithAlpha(DEFAULT_ACCENT[appearance], baseRgb) as Rgb);
  const accentFit = fitReadableColor(accentRaw, baseRgb, appearance);
  const accentOklch = rgbToOklch(accentFit);

  const textRaw = pickColor(parsed.colors, ["editor.foreground", "foreground"], baseRgb);
  const mutedRaw = pickColor(
    parsed.colors,
    ["descriptionForeground", "editorLineNumber.foreground", "sideBarTitle.foreground"],
    baseRgb,
  );

  const okRaw = pickColor(
    parsed.colors,
    ["gitDecoration.addedResourceForeground", "terminal.ansiGreen", "testing.iconPassed"],
    baseRgb,
  );
  const warnRaw = pickColor(
    parsed.colors,
    ["editorWarning.foreground", "list.warningForeground", "terminal.ansiYellow"],
    baseRgb,
  );
  const dangerRaw = pickColor(
    parsed.colors,
    ["editorError.foreground", "errorForeground", "list.errorForeground", "terminal.ansiRed"],
    baseRgb,
  );
  const infoRaw = pickColor(
    parsed.colors,
    ["editorInfo.foreground", "textLink.foreground", "terminal.ansiBlue"],
    baseRgb,
  );

  const ansiEntries: Partial<Record<string, string>> = {};
  for (const ansiKey of [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite",
  ] as const) {
    const cap = ansiKey[0].toUpperCase() + ansiKey.slice(1);
    const rgb = pickColor(parsed.colors, [`terminal.ansi${cap}`], baseRgb);
    if (rgb) ansiEntries[ansiKey] = formatHex(fitReadableColor(rgb, baseRgb, appearance));
  }

  const syntaxEntries = extractSyntaxTokens(parsed, baseRgb, appearance);

  const candidate = {
    schema: "waylode-theme/1",
    name: sanitizeThemeName(parsed.name, hints.fallbackName ?? "Imported VS Code Theme"),
    appearance,
    colors: {
      base: baseHex,
      accent: formatHex(accentFit),
      contrast: SHIPPED_CONTRAST,
      ok: clearAndFitStatusColor(okRaw, STATUS_HUES.ok, accentOklch, baseRgb, appearance),
      warn: clearAndFitStatusColor(warnRaw, STATUS_HUES.warn, accentOklch, baseRgb, appearance),
      danger: clearAndFitStatusColor(dangerRaw, STATUS_HUES.danger, accentOklch, baseRgb, appearance),
      info: clearAndFitStatusColor(infoRaw, STATUS_HUES.info, accentOklch, baseRgb, appearance),
      ...(textRaw ? { text: formatHex(fitReadableColor(textRaw, baseRgb, appearance)) } : {}),
      ...(mutedRaw ? { textMuted: formatHex(fitReadableColor(mutedRaw, baseRgb, appearance)) } : {}),
    },
    ...(Object.keys(ansiEntries).length > 0 ? { ansi: ansiEntries } : {}),
    ...(Object.keys(syntaxEntries).length > 0 ? { syntax: syntaxEntries } : {}),
  };

  const validated = validateTheme(candidate);
  if (!validated.ok) {
    const first = validated.errors.slice(0, 3).map((e) => `${e.path} ${e.message}`);
    return { ok: false, reason: `${first.join("; ")}.`, errors: validated.errors };
  }

  const derived = deriveTokens(
    { ...validated.theme.colors, contrast: validated.theme.colors.contrast ?? SHIPPED_CONTRAST },
    validated.theme.appearance,
  );
  if (!derived.ok) {
    // Recompute accent, status, and syntax colors against canonical contrast-safe base if the imported base failed deriveTokens.
    const safeBaseHex = SHIPPED_BASE_HEX[appearance];
    const safeBaseRgb = parseHexWithAlpha(safeBaseHex, initialBackdrop) ?? initialBackdrop;
    const safeAccentFit = fitReadableColor(accentRaw, safeBaseRgb, appearance);
    const safeAccentOklch = rgbToOklch(safeAccentFit);
    const safeSyntaxEntries = extractSyntaxTokens(parsed, safeBaseRgb, appearance);
    const safeCandidate = {
      ...validated.theme,
      colors: {
        base: safeBaseHex,
        accent: formatHex(safeAccentFit),
        contrast: SHIPPED_CONTRAST,
        ok: clearAndFitStatusColor(okRaw, STATUS_HUES.ok, safeAccentOklch, safeBaseRgb, appearance),
        warn: clearAndFitStatusColor(warnRaw, STATUS_HUES.warn, safeAccentOklch, safeBaseRgb, appearance),
        danger: clearAndFitStatusColor(dangerRaw, STATUS_HUES.danger, safeAccentOklch, safeBaseRgb, appearance),
        info: clearAndFitStatusColor(infoRaw, STATUS_HUES.info, safeAccentOklch, safeBaseRgb, appearance),
      },
      ...(Object.keys(safeSyntaxEntries).length > 0 ? { syntax: safeSyntaxEntries } : {}),
    };
    const rechecked = validateTheme(safeCandidate);
    if (!rechecked.ok) {
      return { ok: false, reason: "The VS Code theme colors couldn't pass contrast checks.", errors: rechecked.errors };
    }
    const rederived = deriveTokens(
      { ...rechecked.theme.colors, contrast: rechecked.theme.colors.contrast ?? SHIPPED_CONTRAST },
      rechecked.theme.appearance,
    );
    if (!rederived.ok) {
      return { ok: false, reason: "The VS Code theme colors couldn't pass contrast checks.", errors: [] };
    }
    return { ok: true, theme: rechecked.theme, ignoredKeys: [] };
  }

  return { ok: true, theme: validated.theme, ignoredKeys: [] };
}

interface ZipEntry {
  readonly name: string;
  readonly method: number;
  readonly compressedSize: number;
  readonly uncompressedSize: number;
  readonly localHeaderOffset: number;
}

function isSafeArchivePath(name: string): boolean {
  if (!name || name.startsWith("/") || name.includes("\\") || name.includes("\0")) return false;
  return !name.split("/").some((segment) => segment === "..");
}

function findEocdOffset(bytes: Uint8Array): number {
  if (bytes.length < 22) return -1;
  const minOffset = Math.max(0, bytes.length - 22 - 65_535);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  for (let offset = bytes.length - 22; offset >= minOffset; offset -= 1) {
    if (view.getUint32(offset, true) !== ZIP_EOCD_SIG) continue;
    const commentLen = view.getUint16(offset + 20, true);
    if (offset + 22 + commentLen === bytes.length) return offset;
  }
  return -1;
}

function readZipCentralDirectory(bytes: Uint8Array): ZipEntry[] {
  const eocdOffset = findEocdOffset(bytes);
  if (eocdOffset < 0) {
    throw new Error("The .vsix file is not a valid ZIP archive.");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const entryCount = view.getUint16(eocdOffset + 10, true);
  if (entryCount === 0xffff) {
    throw new Error("ZIP64 .vsix archives are not supported.");
  }
  if (entryCount > MAX_VSIX_ENTRIES) {
    throw new Error(`The .vsix archive has ${entryCount} entries; the limit is ${MAX_VSIX_ENTRIES}.`);
  }
  const cdOffset = view.getUint32(eocdOffset + 16, true);
  const cdSize = view.getUint32(eocdOffset + 12, true);
  if (cdOffset + cdSize > eocdOffset) {
    throw new Error("The .vsix archive directory is truncated.");
  }

  const decoder = new TextDecoder("utf-8", { fatal: true });
  const entries: ZipEntry[] = [];
  let cursor = cdOffset;
  for (let idx = 0; idx < entryCount; idx += 1) {
    if (cursor + 46 > eocdOffset || view.getUint32(cursor, true) !== ZIP_CD_SIG) {
      throw new Error("The .vsix archive directory is malformed.");
    }
    const flags = view.getUint16(cursor + 8, true);
    if ((flags & 0x1) !== 0) {
      throw new Error("Encrypted .vsix archives aren't supported.");
    }
    const method = view.getUint16(cursor + 10, true);
    const compressedSize = view.getUint32(cursor + 20, true);
    const uncompressedSize = view.getUint32(cursor + 24, true);
    const nameLen = view.getUint16(cursor + 28, true);
    const extraLen = view.getUint16(cursor + 30, true);
    const commentLen = view.getUint16(cursor + 32, true);
    const localHeaderOffset = view.getUint32(cursor + 42, true);
    if (
      compressedSize === 0xffffffff ||
      uncompressedSize === 0xffffffff ||
      localHeaderOffset === 0xffffffff
    ) {
      throw new Error("ZIP64 .vsix archives are not supported.");
    }
    if (compressedSize > MAX_VSIX_BYTES) {
      throw new Error("A compressed .vsix entry exceeds the archive size limit.");
    }
    const nameEnd = cursor + 46 + nameLen;
    if (nameEnd > eocdOffset) {
      throw new Error("The .vsix entry name extends past EOF.");
    }
    const name = decoder.decode(bytes.subarray(cursor + 46, nameEnd));
    if (!isSafeArchivePath(name)) {
      throw new Error(`Refusing unsafe archive path "${name}".`);
    }
    entries.push({ name, method, compressedSize, uncompressedSize, localHeaderOffset });
    cursor = nameEnd + extraLen + commentLen;
  }
  return entries;
}

async function inflateBounded(compressed: Uint8Array, maxBytes: number): Promise<Uint8Array> {
  const Decompress = globalThis.DecompressionStream;
  if (typeof Decompress !== "function") {
    throw new Error("Deflate decompression is unavailable in this runtime.");
  }
  const stream = new Blob([Uint8Array.from(compressed)])
    .stream()
    .pipeThrough(new Decompress("deflate-raw"));
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > maxBytes) {
        throw new Error(`Archive entry exceeds ${maxBytes / 1024} KB uncompressed limit.`);
      }
      chunks.push(value);
    }
  } finally {
    await reader.cancel().catch(() => {});
  }
  const out = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    out.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return out;
}

async function readZipEntryBytes(bytes: Uint8Array, entry: ZipEntry): Promise<Uint8Array> {
  if (entry.uncompressedSize > MAX_VSIX_ENTRY_BYTES) {
    throw new Error(`Archive entry "${entry.name}" exceeds ${MAX_VSIX_ENTRY_BYTES / 1024} KB limit.`);
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const lfh = entry.localHeaderOffset;
  if (lfh + 30 > bytes.length || view.getUint32(lfh, true) !== ZIP_LFH_SIG) {
    throw new Error(`Archive entry "${entry.name}" has an invalid local header.`);
  }
  const nameLen = view.getUint16(lfh + 26, true);
  const extraLen = view.getUint16(lfh + 28, true);
  const dataStart = lfh + 30 + nameLen + extraLen;
  const dataEnd = dataStart + entry.compressedSize;
  if (dataEnd > bytes.length) {
    throw new Error(`Archive entry "${entry.name}" is truncated.`);
  }
  const payload = bytes.subarray(dataStart, dataEnd);
  if (entry.method === ZIP_METHOD_STORED) {
    if (payload.byteLength > MAX_VSIX_ENTRY_BYTES) {
      throw new Error(`Archive entry "${entry.name}" exceeds ${MAX_VSIX_ENTRY_BYTES / 1024} KB limit.`);
    }
    return payload;
  }
  if (entry.method === ZIP_METHOD_DEFLATE) {
    return inflateBounded(payload, MAX_VSIX_ENTRY_BYTES);
  }
  throw new Error(`Unsupported ZIP compression method (${entry.method}) in .vsix archive.`);
}

function resolveArchiveRelativePath(manifestPath: string, relPath: string): string {
  const baseParts = manifestPath.split("/").slice(0, -1);
  for (const part of relPath.replaceAll("\\", "/").split("/")) {
    if (!part || part === ".") continue;
    if (part === "..") {
      throw new Error("Refusing path traversal in .vsix theme path.");
    }
    baseParts.push(part);
  }
  return baseParts.join("/");
}

function uiThemeToAppearance(uiTheme: unknown): Appearance | undefined {
  if (uiTheme === "vs" || uiTheme === "hc-light") return "light";
  if (uiTheme === "vs-dark" || uiTheme === "hc-black") return "dark";
  return undefined;
}

function lookupZipEntry(
  byName: ReadonlyMap<string, ZipEntry>,
  byLowerName: ReadonlyMap<string, ZipEntry>,
  targetPath: string,
): ZipEntry | undefined {
  return byName.get(targetPath) ?? byLowerName.get(targetPath.toLowerCase());
}

async function loadVsixThemeWithIncludes(
  bytes: Uint8Array,
  byName: ReadonlyMap<string, ZipEntry>,
  byLowerName: ReadonlyMap<string, ZipEntry>,
  entryPath: string,
  visited: Set<string>,
  depth = 0,
): Promise<Record<string, unknown>> {
  const visitKey = entryPath.toLowerCase();
  if (visited.has(visitKey)) {
    throw new Error("Circular .vsix theme include detected.");
  }
  if (depth > MAX_INCLUDE_DEPTH) {
    throw new Error("Nested .vsix theme includes exceed the depth limit.");
  }
  visited.add(visitKey);
  const entry = lookupZipEntry(byName, byLowerName, entryPath);
  if (!entry) {
    throw new Error(`Missing included .vsix theme "${entryPath}".`);
  }
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const rawText = decoder.decode(await readZipEntryBytes(bytes, entry));
  const parsed = JSON.parse(stripJsonc(rawText)) as unknown;
  if (!isPlainRecord(parsed)) {
    throw new Error("The VS Code theme file is not a JSON object.");
  }
  if (typeof parsed.include !== "string" || !parsed.include.trim()) {
    return parsed;
  }
  const basePath = resolveArchiveRelativePath(entry.name, parsed.include);
  const baseObj = await loadVsixThemeWithIncludes(bytes, byName, byLowerName, basePath, visited, depth + 1);
  const mergedColors = {
    ...(isPlainRecord(baseObj.colors) ? baseObj.colors : {}),
    ...(isPlainRecord(parsed.colors) ? parsed.colors : {}),
  };
  if (Object.keys(mergedColors).length > MAX_VSCODE_COLOR_KEYS) {
    throw new Error(`Merged VS Code theme exceeds ${MAX_VSCODE_COLOR_KEYS} color keys.`);
  }
  const baseTokenColors = Array.isArray(baseObj.tokenColors) ? baseObj.tokenColors : [];
  const childTokenColors = Array.isArray(parsed.tokenColors) ? parsed.tokenColors : [];
  const childTokenSlice = childTokenColors.slice(0, MAX_VSCODE_TOKEN_COLOR_RULES);
  const baseTokenSlice = baseTokenColors.slice(0, MAX_VSCODE_TOKEN_COLOR_RULES - childTokenSlice.length);
  const mergedTokenColors =
    baseTokenSlice.length > 0 || childTokenSlice.length > 0
      ? [...baseTokenSlice, ...childTokenSlice]
      : undefined;
  const baseSemantic = isPlainRecord(baseObj.semanticTokenColors) ? baseObj.semanticTokenColors : null;
  const childSemantic = isPlainRecord(parsed.semanticTokenColors) ? parsed.semanticTokenColors : null;
  const mergedSemantic =
    baseSemantic || childSemantic
      ? { ...(baseSemantic ?? {}), ...(childSemantic ?? {}) }
      : undefined;
  return {
    ...baseObj,
    ...parsed,
    name: parsed.name ?? baseObj.name,
    type: parsed.type ?? baseObj.type,
    colors: mergedColors,
    ...(mergedTokenColors ? { tokenColors: mergedTokenColors } : {}),
    ...(mergedSemantic ? { semanticTokenColors: mergedSemantic } : {}),
  };
}

/**
 * Extracts and converts a matching theme from a VS Code `.vsix` extension archive,
 * preferring `preferredAppearance` when the extension contributes multiple themes.
 */
export async function importVsixBytes(
  bytes: Uint8Array,
  fileName?: string,
  preferredAppearance?: Appearance,
): Promise<ThemeImport> {
  if (bytes.byteLength > MAX_VSIX_BYTES) {
    return {
      ok: false,
      reason: `The .vsix file is larger than ${MAX_VSIX_BYTES / (1024 * 1024)} MB.`,
      errors: [],
    };
  }
  try {
    const entries = readZipCentralDirectory(bytes);
    const byName = new Map(entries.map((entry) => [entry.name, entry]));
    const byLowerName = new Map(entries.map((entry) => [entry.name.toLowerCase(), entry]));
    const manifestEntry =
      lookupZipEntry(byName, byLowerName, "extension/package.json") ??
      entries.find((entry) => /^[^/]+\/package\.json$/i.test(entry.name));
    if (!manifestEntry) {
      return { ok: false, reason: "The .vsix archive has no extension/package.json manifest.", errors: [] };
    }
    const decoder = new TextDecoder("utf-8", { fatal: true });
    const manifest = JSON.parse(decoder.decode(await readZipEntryBytes(bytes, manifestEntry))) as unknown;
    const contributes = isPlainRecord(manifest) && isPlainRecord(manifest.contributes) ? manifest.contributes : null;
    const themes = contributes && Array.isArray(contributes.themes) ? contributes.themes : null;
    if (!themes || themes.length === 0) {
      return { ok: false, reason: "The .vsix extension declares no contributes.themes entries.", errors: [] };
    }

    const manifestDisplayName =
      isPlainRecord(manifest) && typeof manifest.displayName === "string"
        ? manifest.displayName
        : extractThemeNameFromFileName(fileName);

    const orderedThemes = preferredAppearance
      ? [
          ...themes.filter((item) => isPlainRecord(item) && uiThemeToAppearance(item.uiTheme) === preferredAppearance),
          ...themes.filter((item) => !isPlainRecord(item) || uiThemeToAppearance(item.uiTheme) !== preferredAppearance),
        ]
      : themes;

    let lastFailure: ThemeImport | null = null;
    for (const item of orderedThemes) {
      if (!isPlainRecord(item) || typeof item.path !== "string") continue;
      const targetPath = resolveArchiveRelativePath(manifestEntry.name, item.path);
      if (!lookupZipEntry(byName, byLowerName, targetPath)) continue;
      const themeObj = await loadVsixThemeWithIncludes(
        bytes,
        byName,
        byLowerName,
        targetPath,
        new Set<string>(),
      );
      const label = typeof item.label === "string" ? item.label : manifestDisplayName;
      const result = importVsCodeThemeObject(themeObj, {
        fallbackName: label,
        appearanceHint: uiThemeToAppearance(item.uiTheme),
      });
      if (result.ok) return result;
      lastFailure = result;
    }

    return (
      lastFailure ?? {
        ok: false,
        reason: "No usable VS Code theme JSON was found inside the .vsix archive.",
        errors: [],
      }
    );
  } catch (error) {
    return {
      ok: false,
      reason: error instanceof Error ? error.message : "Couldn't read the .vsix archive.",
      errors: [],
    };
  }
}
