/**
 * Bounded, specificity-ranked VS Code syntax color extractor.
 *
 * Extracts `THEME_SYNTAX_KEYS` from untrusted VS Code `tokenColors` (TextMate
 * rules) and `semanticTokenColors` (LSP semantic overrides), fitting every
 * extracted color to `TEXT_MIN` readability against the theme base.
 */
import type { Appearance } from "../color/derive";
import { formatHex, type Rgb } from "../color/oklch";
import { THEME_SYNTAX_KEYS, type ThemeSyntaxKey } from "./themeSchema";

export const MAX_VSCODE_TOKEN_COLOR_RULES = 2000;
export const MAX_VSCODE_SCOPES_PER_RULE = 64;
export const MAX_VSCODE_SCOPE_DEPTH = 16;
export const MAX_VSCODE_SEMANTIC_TOKEN_KEYS = 1000;
const MAX_VSCODE_SELECTOR_LENGTH = 256;

/**
 * Canonical TextMate probe scopes for each Waylode syntax key.
 * A rule's target scope matches a probe when it is a dot-bounded prefix of
 * that probe, preventing sub-scopes like `keyword.operator` from hijacking
 * `keyword` or `string.regexp` from hijacking `string`.
 */
const TEXTMATE_PROBES: Readonly<Record<ThemeSyntaxKey, readonly string[]>> = {
  keyword: ["keyword.control.flow", "keyword.control", "storage.type", "storage.modifier"],
  type: ["entity.name.type", "support.type", "entity.name.class", "support.class"],
  string: ["string.quoted.double", "string.template"],
  number: ["constant.numeric.decimal", "constant.numeric"],
  function: ["entity.name.function", "support.function"],
  operator: ["keyword.operator.assignment", "keyword.operator"],
  attribute: ["entity.other.attribute-name"],
  property: [
    "variable.other.property",
    "variable.other.object.property",
    "support.type.property-name",
    "meta.object-literal.key",
  ],
  regex: ["string.regexp", "constant.regexp"],
  variable: ["variable.other.readwrite", "variable.parameter"],
  punctuation: [
    "punctuation.separator",
    "punctuation.definition",
    "punctuation.terminator",
    "punctuation.section",
  ],
};

/** Maps lowercased VS Code semantic token types to a Waylode syntax key + base priority. */
const SEMANTIC_TOKEN_MAP: Readonly<
  Record<string, { readonly key: ThemeSyntaxKey; readonly priority: number }>
> = {
  keyword: { key: "keyword", priority: 2 },
  type: { key: "type", priority: 4 },
  class: { key: "type", priority: 3 },
  interface: { key: "type", priority: 2 },
  struct: { key: "type", priority: 2 },
  enum: { key: "type", priority: 1 },
  typeparameter: { key: "type", priority: 1 },
  string: { key: "string", priority: 2 },
  number: { key: "number", priority: 2 },
  function: { key: "function", priority: 2 },
  method: { key: "function", priority: 1 },
  operator: { key: "operator", priority: 2 },
  decorator: { key: "attribute", priority: 2 },
  property: { key: "property", priority: 2 },
  enummember: { key: "property", priority: 1 },
  regexp: { key: "regex", priority: 2 },
  variable: { key: "variable", priority: 2 },
  parameter: { key: "variable", priority: 1 },
  punctuation: { key: "punctuation", priority: 2 },
};

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function collectRuleScopes(rawScope: unknown): string[] {
  const out: string[] = [];
  const pushSplit = (entry: string): void => {
    for (const piece of entry.split(",")) {
      if (out.length >= MAX_VSCODE_SCOPES_PER_RULE) return;
      const trimmed = piece.trim();
      if (trimmed.length > 0 && trimmed.length <= MAX_VSCODE_SELECTOR_LENGTH) {
        out.push(trimmed);
      }
    }
  };
  if (typeof rawScope === "string") {
    pushSplit(rawScope);
  } else if (Array.isArray(rawScope)) {
    for (const item of rawScope) {
      if (out.length >= MAX_VSCODE_SCOPES_PER_RULE) break;
      if (typeof item === "string") pushSplit(item);
    }
  }
  return out;
}

/**
 * Scores a single TextMate scope selector against a probe scope.
 * Returns -1 when the selector does not match or exceeds depth bounds.
 */
function scoreTextMateSelector(
  selector: string,
  probe: string,
  probePriority: number,
): number {
  const parts = selector.toLowerCase().split(/\s+/).filter(Boolean);
  if (parts.length === 0 || parts.length > MAX_VSCODE_SCOPE_DEPTH) return -1;
  const target = parts[parts.length - 1];
  const segments = target.split(".");
  if (
    segments.length === 0 ||
    segments.length > MAX_VSCODE_SCOPE_DEPTH ||
    segments.some((seg) => seg.length === 0)
  ) {
    return -1;
  }
  if (probe !== target && !probe.startsWith(`${target}.`)) return -1;
  const universalBonus = parts.length === 1 ? 20 : 0;
  return segments.length * 100 + universalBonus + probePriority;
}

function extractSemanticForeground(value: unknown): string | undefined {
  if (typeof value === "string") return value;
  if (isPlainRecord(value) && typeof value.foreground === "string") return value.foreground;
  return undefined;
}

/**
 * Extracts contrast-safe `THEME_SYNTAX_KEYS` colors from a parsed VS Code theme object.
 * `semanticTokenColors` entries take precedence over TextMate `tokenColors` rules.
 */
export function extractVsCodeSyntax(
  parsed: Readonly<Record<string, unknown>>,
  baseRgb: Rgb,
  appearance: Appearance,
  parseColor: (raw: unknown, backdrop: Rgb) => Rgb | null,
  fitColor: (candidate: Rgb, base: Rgb, appearance: Appearance) => Rgb,
): Partial<Record<ThemeSyntaxKey, string>> {
  const textMateBest = new Map<ThemeSyntaxKey, { score: number; rgb: Rgb }>();

  if (Array.isArray(parsed.tokenColors)) {
    const ruleLimit = Math.min(parsed.tokenColors.length, MAX_VSCODE_TOKEN_COLOR_RULES);
    for (let i = 0; i < ruleLimit; i += 1) {
      const rule = parsed.tokenColors[i];
      if (!isPlainRecord(rule) || !isPlainRecord(rule.settings)) continue;
      const rgb = parseColor(rule.settings.foreground, baseRgb);
      if (!rgb) continue;
      const scopes = collectRuleScopes(rule.scope);
      if (scopes.length === 0) continue;

      for (const key of THEME_SYNTAX_KEYS) {
        const probes = TEXTMATE_PROBES[key];
        let bestForRule = -1;
        for (const selector of scopes) {
          for (let p = 0; p < probes.length; p += 1) {
            const score = scoreTextMateSelector(selector, probes[p], probes.length - p);
            if (score > bestForRule) bestForRule = score;
          }
        }
        if (bestForRule < 0) continue;
        const current = textMateBest.get(key);
        // Later rules override earlier rules on equal specificity (supports `include` chains).
        if (!current || bestForRule >= current.score) {
          textMateBest.set(key, { score: bestForRule, rgb });
        }
      }
    }
  }

  const semanticBest = new Map<ThemeSyntaxKey, { score: number; rgb: Rgb }>();
  if (parsed.semanticHighlighting !== false && isPlainRecord(parsed.semanticTokenColors)) {
    const entries = Object.entries(parsed.semanticTokenColors);
    const keyLimit = Math.min(entries.length, MAX_VSCODE_SEMANTIC_TOKEN_KEYS);
    for (let i = 0; i < keyLimit; i += 1) {
      const [rawSelector, rawValue] = entries[i];
      if (rawSelector.length === 0 || rawSelector.length > MAX_VSCODE_SELECTOR_LENGTH) continue;
      const fg = extractSemanticForeground(rawValue);
      if (!fg) continue;
      const rgb = parseColor(fg, baseRgb);
      if (!rgb) continue;

      const colonIdx = rawSelector.indexOf(":");
      const hasLang = colonIdx >= 0;
      const tokenPart = (hasLang ? rawSelector.slice(0, colonIdx) : rawSelector).trim().toLowerCase();
      if (!tokenPart) continue;
      const parts = tokenPart.split(".");
      if (parts.length > MAX_VSCODE_SCOPE_DEPTH) continue;
      const mapping = SEMANTIC_TOKEN_MAP[parts[0]];
      if (!mapping) continue;

      const modifierCount = parts.length - 1;
      const qualifierScore =
        !hasLang && modifierCount === 0
          ? 200
          : !hasLang
            ? 100 - Math.min(modifierCount, 10) * 5
            : 50 - Math.min(modifierCount, 10) * 5;
      const score = qualifierScore + mapping.priority;
      const current = semanticBest.get(mapping.key);
      if (!current || score >= current.score) {
        semanticBest.set(mapping.key, { score, rgb });
      }
    }
  }

  const syntax: Partial<Record<ThemeSyntaxKey, string>> = {};
  for (const key of THEME_SYNTAX_KEYS) {
    const chosen = semanticBest.get(key) ?? textMateBest.get(key);
    if (!chosen) continue;
    syntax[key] = formatHex(fitColor(chosen.rgb, baseRgb, appearance));
  }
  return syntax;
}
