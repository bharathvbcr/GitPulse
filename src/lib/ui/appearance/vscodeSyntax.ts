// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Reads the code colours of an untrusted VS Code theme: `tokenColors`
 * (TextMate rules) and `semanticTokenColors`. Every list is bounded, and
 * nothing here throws on a malformed rule; it is skipped.
 *
 * Each syntax role is answered the way VS Code would paint a representative
 * scope: the most specific rule whose selector is a dot-bounded prefix of that
 * scope wins, and a later rule wins a tie. Semantic colours come first only in a
 * theme that opts in with `semanticHighlighting: true`, as in VS Code; without
 * the field they only fill a role `tokenColors` leaves out. The caller fits the
 * colours to the palette they will be read on.
 */
import type { Rgb } from "../color/oklch";
import { THEME_SYNTAX_KEYS, type ThemeSyntaxKey } from "./themeSchema";

export const MAX_VSCODE_TOKEN_COLOR_RULES = 2000;
export const MAX_VSCODE_SCOPES_PER_RULE = 64;
export const MAX_VSCODE_SCOPE_DEPTH = 16;
export const MAX_VSCODE_SEMANTIC_TOKEN_KEYS = 1000;
const MAX_VSCODE_SELECTOR_LENGTH = 256;

/** The scopes that stand for each role, most representative first. */
const TEXTMATE_PROBES: Readonly<Record<ThemeSyntaxKey, readonly string[]>> = {
  keyword: ["keyword.control.flow", "storage.type", "storage.modifier"],
  type: ["entity.name.type.class", "entity.name.class", "support.type", "support.class"],
  string: ["string.quoted.double", "string.template"],
  number: ["constant.numeric.decimal"],
  function: ["entity.name.function", "support.function"],
  operator: ["keyword.operator.assignment"],
  attribute: ["entity.other.attribute-name"],
  property: ["variable.other.property", "variable.other.object.property", "support.type.property-name", "meta.object-literal.key"],
  regex: ["string.regexp", "constant.regexp"],
  variable: ["variable.other.readwrite", "variable.parameter"],
  punctuation: ["punctuation.separator", "punctuation.terminator", "punctuation.section", "punctuation.definition"],
};

/**
 * The semantic token types that stand for each role. Only plain selectors are
 * read: `variable.readonly` or `function:rust` colours a subset, and painting
 * every variable or function with it would be wrong.
 */
const SEMANTIC_TYPES: Readonly<Record<ThemeSyntaxKey, readonly string[]>> = {
  keyword: ["keyword"],
  type: ["type", "class"],
  string: ["string"],
  number: ["number"],
  function: ["function"],
  operator: ["operator"],
  attribute: ["decorator"],
  property: ["property"],
  regex: ["regexp"],
  variable: ["variable"],
  punctuation: ["punctuation"],
};

interface Rule {
  /** The last scope of the selector, which is the one that is coloured. */
  readonly target: string;
  readonly depth: number;
  /** Whether the selector names parent scopes, so it colours only some contexts. */
  readonly nested: boolean;
  readonly rgb: Rgb;
}

type ParseColor = (raw: unknown) => Rgb | null | undefined;

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The selectors of one rule: a comma-separated string, or a list of them. */
function ruleSelectors(scope: unknown): string[] {
  const out: string[] = [];
  const entries: readonly unknown[] = Array.isArray(scope) ? scope.slice(0, MAX_VSCODE_SCOPES_PER_RULE) : [scope];
  for (const entry of entries) {
    if (typeof entry !== "string") continue;
    for (const piece of entry.split(",", MAX_VSCODE_SCOPES_PER_RULE)) {
      if (out.length >= MAX_VSCODE_SCOPES_PER_RULE) return out;
      if (piece.length <= MAX_VSCODE_SELECTOR_LENGTH) out.push(piece);
    }
  }
  return out;
}

function readRules(tokenColors: unknown, parseColor: ParseColor): Rule[] {
  const rules: Rule[] = [];
  if (!Array.isArray(tokenColors)) return rules;
  for (const entry of tokenColors.slice(0, MAX_VSCODE_TOKEN_COLOR_RULES) as unknown[]) {
    if (!isPlainRecord(entry) || !isPlainRecord(entry.settings)) continue;
    const rgb = parseColor(entry.settings.foreground);
    if (!rgb) continue;
    for (const selector of ruleSelectors(entry.scope)) {
      // `string - string.regexp` excludes what follows the dash.
      const parts = selector.toLowerCase().split(/\s-/, 1)[0].split(/\s+/).filter(Boolean);
      const target = parts.at(-1);
      if (target === undefined || parts.length > MAX_VSCODE_SCOPE_DEPTH) continue;
      const depth = target.split(".").length;
      if (depth > MAX_VSCODE_SCOPE_DEPTH) continue;
      rules.push({ target, depth, nested: parts.length > 1, rgb });
    }
  }
  return rules;
}

function matchProbes(rules: readonly Rule[], probes: readonly string[], nested: boolean): Rgb | null {
  for (const probe of probes) {
    let best: Rule | null = null;
    for (const rule of rules) {
      if (rule.nested !== nested || (best !== null && rule.depth < best.depth)) continue;
      if (probe === rule.target || probe.startsWith(`${rule.target}.`)) best = rule;
    }
    if (best) return best.rgb;
  }
  return null;
}

function readSemantic(parsed: Readonly<Record<string, unknown>>, parseColor: ParseColor): Map<string, Rgb> {
  const out = new Map<string, Rgb>();
  if (parsed.semanticHighlighting === false || !isPlainRecord(parsed.semanticTokenColors)) return out;
  for (const [selector, value] of Object.entries(parsed.semanticTokenColors).slice(0, MAX_VSCODE_SEMANTIC_TOKEN_KEYS)) {
    if (selector.length > MAX_VSCODE_SELECTOR_LENGTH) continue;
    const rgb = parseColor(isPlainRecord(value) ? value.foreground : value);
    if (rgb) out.set(selector.trim().toLowerCase(), rgb);
  }
  return out;
}

/** The code colours the theme names, unfitted. A role it says nothing about is absent. */
export function extractVsCodeSyntax(
  parsed: Readonly<Record<string, unknown>>,
  parseColor: ParseColor,
): Partial<Record<ThemeSyntaxKey, Rgb>> {
  const rules = readRules(parsed.tokenColors, parseColor);
  const semantic = readSemantic(parsed, parseColor);
  const syntax: Partial<Record<ThemeSyntaxKey, Rgb>> = {};
  for (const key of THEME_SYNTAX_KEYS) {
    const semanticType = SEMANTIC_TYPES[key].find((type) => semantic.has(type));
    const semanticRgb = semanticType === undefined ? undefined : semantic.get(semanticType);
    const textmateRgb =
      matchProbes(rules, TEXTMATE_PROBES[key], false) ?? matchProbes(rules, TEXTMATE_PROBES[key], true);
    const rgb = parsed.semanticHighlighting === true ? (semanticRgb ?? textmateRgb) : (textmateRgb ?? semanticRgb);
    if (rgb) syntax[key] = rgb;
  }
  return syntax;
}
