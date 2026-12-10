/**
 * CodeMirror 6 DevMap symbol intelligence extension.
 *
 * - Renders inline caller/callee count pill widgets (`data-testid="code-symbol-pills"`)
 *   at the end of symbol declaration lines in both read and edit states.
 * - Handles Cmd/Ctrl+click go-to-definition by resolving the clicked document
 *   position to an identifier via `extractIdentifierAt`.
 */

import { RangeSetBuilder, StateEffect, StateField, type Extension } from "@codemirror/state";
import { Decoration, EditorView, WidgetType, type DecorationSet } from "@codemirror/view";
import {
  extractIdentifierAt,
  pickIdentifierOnLine,
  type FileSymbolIntelligence,
  type SymbolIntelligenceEntry,
} from "../codeintel/inlineNavigation";

export const setSymbolIntelEffect = StateEffect.define<FileSymbolIntelligence | null>();

class SymbolPillsWidget extends WidgetType {
  constructor(readonly entry: SymbolIntelligenceEntry) {
    super();
  }

  eq(other: SymbolPillsWidget): boolean {
    return (
      other.entry.symbol.qualified_name === this.entry.symbol.qualified_name &&
      other.entry.callerCount === this.entry.callerCount &&
      other.entry.calleeCount === this.entry.calleeCount &&
      other.entry.callersWalkIncomplete === this.entry.callersWalkIncomplete &&
      other.entry.calleesWalkIncomplete === this.entry.calleesWalkIncomplete
    );
  }

  toDOM(): HTMLElement {
    const wrap = document.createElement("span");
    wrap.className = "cm-gp-symbol-pills";
    wrap.dataset.testid = "code-symbol-pills";

    const callerChip = document.createElement("span");
    callerChip.className = "gp-chip px-1.5! py-0! text-micro!";
    callerChip.dataset.tone = this.entry.callerCount > 0 ? "accent" : "neutral";
    callerChip.title =
      this.entry.sampleCallers.length > 0
        ? `Callers:\n${this.entry.sampleCallers.map((c) => `• ${c.source_symbol} (${c.source_file})`).join("\n")}`
        : "No known callers";
    callerChip.textContent = `↓${this.entry.callerCount}${this.entry.callersWalkIncomplete ? "+" : ""}`;

    const calleeChip = document.createElement("span");
    calleeChip.className = "gp-chip px-1.5! py-0! text-micro!";
    calleeChip.dataset.tone = "neutral";
    calleeChip.title =
      this.entry.sampleCallees.length > 0
        ? `Callees:\n${this.entry.sampleCallees.map((c) => `• ${c.target_symbol} (${c.target_file})`).join("\n")}`
        : "No known callees";
    calleeChip.textContent = `↑${this.entry.calleeCount}${this.entry.calleesWalkIncomplete ? "+" : ""}`;

    wrap.appendChild(callerChip);
    wrap.appendChild(calleeChip);
    return wrap;
  }

  ignoreEvent(): boolean {
    return true;
  }
}

function buildSymbolDecorations(
  intel: FileSymbolIntelligence | null,
  doc: EditorView["state"]["doc"],
): DecorationSet {
  const builder = new RangeSetBuilder<Decoration>();
  if (!intel || !intel.available || intel.byStartLine.size === 0) {
    return builder.finish();
  }
  const sortedLines = [...intel.byStartLine.keys()].sort((a, b) => a - b);
  for (const lineNum of sortedLines) {
    if (lineNum < 1 || lineNum > doc.lines) continue;
    const entry = intel.byStartLine.get(lineNum);
    if (!entry) continue;
    const line = doc.line(lineNum);
    builder.add(
      line.to,
      line.to,
      Decoration.widget({
        widget: new SymbolPillsWidget(entry),
        side: 1,
      }),
    );
  }
  return builder.finish();
}

const symbolIntelState = StateField.define<FileSymbolIntelligence | null>({
  create: () => null,
  update(value, tr) {
    for (const effect of tr.effects) {
      if (effect.is(setSymbolIntelEffect)) return effect.value;
    }
    return value;
  },
});

const symbolDecorationsField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(decos, tr) {
    let changed = false;
    for (const effect of tr.effects) {
      if (effect.is(setSymbolIntelEffect)) changed = true;
    }
    if (changed || tr.docChanged) {
      return buildSymbolDecorations(tr.state.field(symbolIntelState), tr.state.doc);
    }
    return decos;
  },
  provide: (f) => EditorView.decorations.from(f),
});

export function createSymbolIntelExtension(
  onJumpToSymbol: (symbolName: string) => void,
): Extension {
  return [
    symbolIntelState,
    symbolDecorationsField,
    EditorView.domEventHandlers({
      click(event, view) {
        if (!(event.metaKey || event.ctrlKey) || event.altKey) return false;
        const pos = view.posAtCoords({ x: event.clientX, y: event.clientY });
        if (pos === null) return false;
        const line = view.state.doc.lineAt(pos);
        const col = pos - line.from + 1;
        const direct = extractIdentifierAt(line.text, col);
        const symbolName = direct?.name ?? pickIdentifierOnLine(line.text, col);
        if (!symbolName) return false;
        event.preventDefault();
        event.stopPropagation();
        onJumpToSymbol(symbolName);
        return true;
      },
    }),
  ];
}
