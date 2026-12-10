/**
 * CodeMirror 6 syntax highlighting, search match, and whitespace extension.
 *
 * Bridges Waylode's existing syntax pipeline (`highlightDocument` tree-sitter /
 * syntect tokens from `src/lib/diff/highlight.ts` + live `tokenizeLineWithCarry`
 * from `src/lib/files/syntaxHighlight.ts`) into CodeMirror decorations over the
 * visible viewport. Reading and editing share the exact same highlighting path
 * so syntax colors never drop when entering edit mode.
 */

import { RangeSetBuilder, StateEffect, StateField, type Extension } from "@codemirror/state";
import { Decoration, EditorView, ViewPlugin, WidgetType, type DecorationSet, type ViewUpdate } from "@codemirror/view";
import {
  createCarryIndex,
  tokenClass,
  tokenizeLineWithCarry,
  type SupportedLanguage,
  type SyntaxToken,
} from "../files/syntaxHighlight";
import type { LineMatchRange } from "../text/lineSearch";

export interface SyntaxConfig {
  language: SupportedLanguage;
  treeSitterLines: SyntaxToken[][] | null;
  /** Document text that `treeSitterLines` corresponds to; ignored if doc diverged. */
  treeSitterText: string | null;
  showWhitespace: boolean;
  matchesByLine: ReadonlyMap<number, readonly LineMatchRange[]>;
}

const DEFAULT_SYNTAX_CONFIG: SyntaxConfig = {
  language: "plaintext",
  treeSitterLines: null,
  treeSitterText: null,
  showWhitespace: false,
  matchesByLine: new Map(),
};

export const setSyntaxConfigEffect = StateEffect.define<Partial<SyntaxConfig>>();

export const syntaxConfigField = StateField.define<SyntaxConfig>({
  create: () => DEFAULT_SYNTAX_CONFIG,
  update(value, tr) {
    let next = value;
    if (tr.docChanged && next.treeSitterLines !== null) {
      // Document was edited live: drop stale backend spans so the carry-aware
      // regex tokenizer immediately takes over without offset drift.
      next = { ...next, treeSitterLines: null, treeSitterText: null };
    }
    for (const effect of tr.effects) {
      if (effect.is(setSyntaxConfigEffect)) {
        next = { ...next, ...effect.value };
      }
    }
    return next;
  },
});

const markCache = new Map<string, Decoration>();
function cachedMark(cls: string): Decoration {
  let mark = markCache.get(cls);
  if (!mark) {
    mark = Decoration.mark({ class: cls });
    markCache.set(cls, mark);
  }
  return mark;
}

class WhitespaceWidget extends WidgetType {
  constructor(readonly glyph: string) {
    super();
  }
  eq(other: WhitespaceWidget): boolean {
    return other.glyph === this.glyph;
  }
  toDOM(): HTMLElement {
    const span = document.createElement("span");
    span.className = "cm-gp-ws";
    span.textContent = this.glyph;
    return span;
  }
  ignoreEvent(): boolean {
    return false;
  }
}

const SPACE_DECO = Decoration.replace({ widget: new WhitespaceWidget("·") });
const TAB_DECO = Decoration.replace({ widget: new WhitespaceWidget("→   ") });
const MATCH_DECO = Decoration.mark({ class: "cm-gp-search-match" });
const ACTIVE_MATCH_DECO = Decoration.mark({ class: "cm-gp-search-match-active" });

function buildVisibleDecorations(view: EditorView): DecorationSet {
  const cfg = view.state.field(syntaxConfigField);
  const doc = view.state.doc;
  const builder = new RangeSetBuilder<Decoration>();

  // Collect line numbers in visibleRanges (deduplicated & sorted).
  const visibleLineNums: number[] = [];
  const seen = new Set<number>();
  for (const { from, to } of view.visibleRanges) {
    const startLine = doc.lineAt(from).number;
    const endLine = doc.lineAt(to).number;
    for (let ln = startLine; ln <= endLine; ln += 1) {
      if (!seen.has(ln)) {
        seen.add(ln);
        visibleLineNums.push(ln);
      }
    }
  }
  if (visibleLineNums.length === 0) return builder.finish();

  const useTreeSitter =
    cfg.treeSitterLines !== null &&
    cfg.treeSitterLines.length === doc.lines;

  let carryAt: ((lineIdx: number) => ReturnType<ReturnType<typeof createCarryIndex>>) | null = null;
  if (!useTreeSitter) {
    // Only materialize lines up to the last visible line for carry state.
    const maxLine = visibleLineNums[visibleLineNums.length - 1];
    const prefixLines: string[] = new Array(maxLine);
    for (let i = 1; i <= maxLine; i += 1) {
      prefixLines[i - 1] = doc.line(i).text;
    }
    carryAt = createCarryIndex(prefixLines, cfg.language);
  }

  // Collect all decorations per line, then sort by (from, to) before pushing to builder.
  type PendingDeco = { from: number; to: number; deco: Decoration };
  const pending: PendingDeco[] = [];

  for (const lineNum of visibleLineNums) {
    const line = doc.line(lineNum);
    const lineIdx = lineNum - 1;
    const text = line.text;
    if (text.length === 0) continue;

    // 1. Syntax token marks
    const tokens: readonly SyntaxToken[] = useTreeSitter
      ? (cfg.treeSitterLines![lineIdx] ?? tokenizeLineWithCarry(text, cfg.language, carryAt ? carryAt(lineIdx) : undefined).tokens)
      : tokenizeLineWithCarry(text, cfg.language, carryAt!(lineIdx)).tokens;

    let offset = 0;
    for (const token of tokens) {
      const len = token.text.length;
      if (len > 0 && token.type !== "text") {
        const cls = tokenClass(token.type);
        if (cls) {
          const from = line.from + offset;
          const to = Math.min(line.to, from + len);
          if (to > from) {
            pending.push({ from, to, deco: cachedMark(cls) });
          }
        }
      }
      offset += len;
    }

    // 2. Search match marks
    const lineMatches = cfg.matchesByLine.get(lineIdx);
    if (lineMatches && lineMatches.length > 0) {
      for (const m of lineMatches) {
        const from = line.from + Math.max(0, m.start);
        const to = Math.min(line.to, line.from + Math.max(m.start, m.end));
        if (to > from) {
          pending.push({ from, to, deco: m.active ? ACTIVE_MATCH_DECO : MATCH_DECO });
        }
      }
    }

    // 3. Optional whitespace glyphs
    if (cfg.showWhitespace) {
      for (let i = 0; i < text.length; i += 1) {
        const ch = text[i];
        if (ch === " ") {
          pending.push({ from: line.from + i, to: line.from + i + 1, deco: SPACE_DECO });
        } else if (ch === "\t") {
          pending.push({ from: line.from + i, to: line.from + i + 1, deco: TAB_DECO });
        }
      }
    }
  }

  pending.sort((a, b) => a.from - b.from || a.to - b.to);
  for (const item of pending) {
    builder.add(item.from, item.to, item.deco);
  }
  return builder.finish();
}

const syntaxViewPlugin = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;
    constructor(view: EditorView) {
      this.decorations = buildVisibleDecorations(view);
    }
    update(update: ViewUpdate) {
      const configChanged = update.transactions.some((tr) =>
        tr.effects.some((e) => e.is(setSyntaxConfigEffect)),
      );
      if (update.docChanged || update.viewportChanged || configChanged) {
        this.decorations = buildVisibleDecorations(update.view);
      }
    }
  },
  {
    decorations: (v) => v.decorations,
  },
);

export function createSyntaxHighlightExtension(): Extension {
  return [syntaxConfigField, syntaxViewPlugin];
}
