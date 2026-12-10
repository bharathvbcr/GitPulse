/**
 * Lazy-loaded CodeMirror 6 host runtime for `CodeViewer.svelte`.
 *
 * Dynamically imported by `CodeViewer.svelte` on client mount so that startup
 * bundles, SSR tests, and non-code tabs never parse CodeMirror chunks.
 */

import { Compartment, EditorSelection, EditorState, StateEffect, StateField, type Extension } from "@codemirror/state";
import {
  Decoration,
  EditorView,
  drawSelection,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
  type DecorationSet,
} from "@codemirror/view";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { bracketMatching, indentOnInput } from "@codemirror/language";
import { highlightSelectionMatches } from "@codemirror/search";
import type { BlameLine } from "../files/types";
import type { FileSymbolIntelligence } from "../codeintel/inlineNavigation";
import type { SupportedLanguage, SyntaxToken } from "../files/syntaxHighlight";
import type { LineMatchRange } from "../text/lineSearch";
import { createWaylodeTheme } from "./theme";
import { createSyntaxHighlightExtension, setSyntaxConfigEffect } from "./syntaxExtension";
import {
  applyRevertHunkToText,
  buildGitDiffModel,
  computeLiveDraftHunks,
  createGitDiffGutterExtension,
  expandAllHunksEffect,
  setGitDiffModelEffect,
  type GitDiffCallbacks,
  type GitDiffHunk,
  type GitDiffModel,
} from "./gitDiffGutter";
export { applyRevertHunkToText, buildGitDiffModel, computeLiveDraftHunks };
export type { GitDiffHunk, GitDiffModel };
import {
  blameLinesField,
  createBlameGutterExtension,
  setBlameLinesEffect,
} from "./blameGutter";
import { createSymbolIntelExtension, setSymbolIntelEffect } from "./symbolIntelExtension";

export interface SelectionSnapshot {
  line: number;
  lineEnd: number | null;
  column: number;
  selectedText: string;
}

export interface CodeMirrorHostOptions {
  parent: HTMLElement;
  initialDoc: string;
  editable: boolean;
  wordWrap: boolean;
  showBlame: boolean;
  getFilePath: () => string;
  getReadOnly: () => boolean;
  onDocChange: (nextText: string) => void;
  onSelectionChange: (sel: SelectionSnapshot) => void;
  onLineNumberClick: (lineNum: number, shiftKey: boolean) => void;
  onJumpToSymbol: (symbolName: string) => void;
  diffCallbacks: GitDiffCallbacks;
}

const setHighlightedRangeEffect = StateEffect.define<{ lo: number; hi: number } | null>();

const highlightedRangeField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(decos, tr) {
    let range: { lo: number; hi: number } | null | undefined;
    for (const effect of tr.effects) {
      if (effect.is(setHighlightedRangeEffect)) {
        range = effect.value;
      }
    }
    if (range === undefined) {
      return tr.docChanged ? decos.map(tr.changes) : decos;
    }
    if (!range) return Decoration.none;
    const marks = [];
    const doc = tr.state.doc;
    const lo = Math.max(1, Math.min(range.lo, doc.lines));
    const hi = Math.max(lo, Math.min(range.hi, doc.lines));
    for (let ln = lo; ln <= hi; ln += 1) {
      marks.push(Decoration.line({ class: "cm-gp-selected-line" }).range(doc.line(ln).from));
    }
    return Decoration.set(marks);
  },
  provide: (f) => EditorView.decorations.from(f),
});

/**
 * Filter out CodeMirror default keybindings that conflict with Waylode's
 * `keymapStore`, FindField (`Mod-f`), Go-to-Line (`Mod-g`), Save (`Mod-s`),
 * and Send-to-Agent (`Mod-l`).
 */
const RESERVED_MOD_KEYS = new Set(["Mod-f", "Mod-g", "Mod-l", "Mod-s", "Mod-Shift-l", "Mod-Alt-l"]);
const filteredDefaultKeymap = defaultKeymap.filter((b) => !b.key || !RESERVED_MOD_KEYS.has(b.key));

export interface CodeMirrorHostHandle {
  view: EditorView;
  setEditable(editable: boolean): void;
  setWordWrap(wrap: boolean): void;
  setBlameVisible(visible: boolean): void;
  setBlameLines(lines: readonly BlameLine[], nowMs?: number): void;
  setDiffModel(model: GitDiffModel): void;
  setAllHunksExpanded(expanded: boolean): void;
  setSyntax(config: {
    language: SupportedLanguage;
    treeSitterLines: SyntaxToken[][] | null;
    treeSitterText: string | null;
    showWhitespace: boolean;
    matchesByLine: ReadonlyMap<number, readonly LineMatchRange[]>;
  }): void;
  setSymbolIntel(intel: FileSymbolIntelligence | null): void;
  setSelectedLines(lo: number | null, hi: number | null): void;
  replaceDocument(nextText: string, clearHistory: boolean): void;
  goToLine(lineNum: number, column: number, length?: number, shouldFocus?: boolean): void;
  focus(): void;
  getSelectedText(): string;
  destroy(): void;
}

export function mountCodeMirrorHost(options: CodeMirrorHostOptions): CodeMirrorHostHandle {
  const editableCompartment = new Compartment();
  const wrapCompartment = new Compartment();
  const blameCompartment = new Compartment();
  const historyCompartment = new Compartment();
  const keymapCompartment = new Compartment();

  let suppressingDocNotify = false;

  const editableExtensions = (editable: boolean): Extension[] => [
    EditorView.editable.of(editable),
    EditorState.readOnly.of(!editable),
  ];

  const keymapExtensions = (editable: boolean): Extension =>
    editable
      ? keymap.of([...historyKeymap, ...filteredDefaultKeymap, indentWithTab])
      : keymap.of([]);

  const state = EditorState.create({
    doc: options.initialDoc,
    extensions: [
      createWaylodeTheme(),
      blameLinesField,
      blameCompartment.of(options.showBlame ? createBlameGutterExtension() : []),
      lineNumbers({
        domEventHandlers: {
          mousedown(view, line, event) {
            const mouseEvent = event as MouseEvent;
            const lineNum = view.state.doc.lineAt(line.from).number;
            options.onLineNumberClick(lineNum, mouseEvent.shiftKey);
            return false;
          },
        },
      }),
      createGitDiffGutterExtension({
        getFilePath: options.getFilePath,
        getReadOnly: options.getReadOnly,
        callbacks: options.diffCallbacks,
      }),
      highlightActiveLineGutter(),
      highlightActiveLine(),
      drawSelection(),
      highlightSelectionMatches(),
      bracketMatching(),
      indentOnInput(),
      historyCompartment.of(history()),
      editableCompartment.of(editableExtensions(options.editable)),
      keymapCompartment.of(keymapExtensions(options.editable)),
      wrapCompartment.of(options.wordWrap ? EditorView.lineWrapping : []),
      highlightedRangeField,
      createSyntaxHighlightExtension(),
      createSymbolIntelExtension(options.onJumpToSymbol),
      EditorView.updateListener.of((update) => {
        if (update.docChanged && !suppressingDocNotify) {
          options.onDocChange(update.state.doc.toString());
        }
        if (update.selectionSet) {
          const main = update.state.selection.main;
          const fromLine = update.state.doc.lineAt(main.from);
          const toLine = update.state.doc.lineAt(main.to);
          const headLine = update.state.doc.lineAt(main.head);
          const column = main.head - headLine.from + 1;
          const selectedText = main.empty
            ? ""
            : update.state.sliceDoc(main.from, main.to);
          options.onSelectionChange({
            line: fromLine.number,
            lineEnd: toLine.number !== fromLine.number ? toLine.number : null,
            column,
            selectedText,
          });
        }
      }),
    ],
  });

  const view = new EditorView({
    state,
    parent: options.parent,
  });

  return {
    view,
    setEditable(editable: boolean) {
      view.dispatch({
        effects: [
          editableCompartment.reconfigure(editableExtensions(editable)),
          keymapCompartment.reconfigure(keymapExtensions(editable)),
        ],
      });
    },
    setWordWrap(wrap: boolean) {
      view.dispatch({
        effects: wrapCompartment.reconfigure(wrap ? EditorView.lineWrapping : []),
      });
    },
    setBlameVisible(visible: boolean) {
      view.dispatch({
        effects: blameCompartment.reconfigure(visible ? createBlameGutterExtension() : []),
      });
    },
    setBlameLines(lines: readonly BlameLine[], nowMs?: number) {
      view.dispatch({
        effects: setBlameLinesEffect.of({ lines, nowMs }),
      });
    },
    setDiffModel(model: GitDiffModel) {
      view.dispatch({
        effects: setGitDiffModelEffect.of(model),
      });
    },
    setAllHunksExpanded(expanded: boolean) {
      view.dispatch({
        effects: expandAllHunksEffect.of(expanded),
      });
    },
    setSyntax(config) {
      view.dispatch({
        effects: setSyntaxConfigEffect.of(config),
      });
    },
    setSymbolIntel(intel) {
      view.dispatch({
        effects: setSymbolIntelEffect.of(intel),
      });
    },
    setSelectedLines(lo, hi) {
      view.dispatch({
        effects: setHighlightedRangeEffect.of(
          lo === null ? null : { lo, hi: hi ?? lo },
        ),
      });
    },
    replaceDocument(nextText: string, clearHistory: boolean) {
      const current = view.state.doc.toString();
      if (current === nextText && !clearHistory) return;
      suppressingDocNotify = true;
      try {
        const effects: StateEffect<unknown>[] = [];
        if (clearHistory) {
          effects.push(historyCompartment.reconfigure(history()));
        }
        view.dispatch({
          changes: current === nextText ? undefined : { from: 0, to: view.state.doc.length, insert: nextText },
          effects,
        });
      } finally {
        suppressingDocNotify = false;
      }
    },
    goToLine(lineNum: number, column: number, length = 0, shouldFocus = false) {
      const doc = view.state.doc;
      const clampedLine = Math.max(1, Math.min(lineNum, doc.lines));
      const line = doc.line(clampedLine);
      const offset = Math.min(line.to, line.from + Math.max(0, column - 1));
      const endOffset = Math.min(line.to, offset + Math.max(0, length));
      view.dispatch({
        selection: EditorSelection.range(offset, endOffset),
        effects: EditorView.scrollIntoView(offset, { y: "center" }),
      });
      if (shouldFocus) view.focus();
    },
    focus() {
      view.focus();
    },
    getSelectedText(): string {
      const main = view.state.selection.main;
      return main.empty ? "" : view.state.sliceDoc(main.from, main.to);
    },
    destroy() {
      view.destroy();
    },
  };
}
