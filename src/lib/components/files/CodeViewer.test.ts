// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compile } from "svelte/compiler";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { textOf } from "../../__tests__/markupText";
import { MAX_HIGHLIGHT_CHARS } from "../../diff/highlight";
import { tokenClass } from "../../files/syntaxHighlight";
import CodeViewer from "./CodeViewer.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "CodeViewer.svelte"), "utf8");

describe("CodeViewer", () => {
  it("renders immutable previews without an Edit or Save control", () => {
    const { body } = render(CodeViewer, { props: { filePath: "stash.diff", content: "+new content\n", readOnly: true } });
    expect(body).not.toContain("<span>Edit</span>");
    expect(body).not.toContain("Save (⌘S)");
    expect(body).toContain('aria-readonly="true"');
  });
  it("holds the whole-document tree-sitter tokens in raw state: replaced wholesale, never written in place", () => {
    expect(source).toContain("let treeSitterLines = $state.raw<SyntaxToken[][] | null>(null);");
    expect(source).not.toMatch(/treeSitterLines\??\.(?:push|pop|shift|unshift|splice|sort|reverse|fill)\(/);
    expect(source).not.toMatch(/treeSitterLines\??\[[^\]]+\](?:\.\w+|\[[^\]]+\])*\s*=[^=]/);
  });
  it("integrates syntax tokenizer and language detection", () => {
    expect(source).toContain("detectLanguageFromPath");
    expect(source).toContain("tokenizeLine");
    expect(source).toContain("tokenClass");
  });

  it("supports in-file search with regex and match navigation", () => {
    expect(source).toContain("isSearchOpen");
    expect(source).toContain("searchQuery");
    expect(source).toContain("isRegex");
    expect(source).toContain("nextMatch");
    expect(source).toContain("prevMatch");
  });

  it("supports line numbers, unified inline go-to-line + find highlights, and line selection", () => {
    expect(source).toContain("selectedLine");
    expect(source).toContain("selectedColumn");
    expect(source).toContain("handleLineClick");
    expect(source).toContain("handleGoToLine");
    expect(source).toContain("sliceTokensWithMatches");
    expect(source).toContain("firstMatchFrom");
    expect(source).toContain("buildMatchTicks");
    expect(source).toContain("data-find-overview");
    expect(source).toContain("data-status-goto-line");
    expect(source).toContain("extractSelectionSeed");
    expect(source).toContain("ongotoline={handleGoToLine}");
    expect(source).not.toContain("goToLineOpen");
    expect(source).not.toContain("targetLineInput");
    expect(source).not.toContain("goToBar");
  });

  it("reads the go-to-line target through goToLineTarget without text-only .trim()", () => {
    const handler = source.slice(
      source.indexOf("function handleGoToLine(targetInput: unknown, column?: number | null)"),
      source.indexOf("function handleLineClick("),
    );
    expect(handler).toContain("goToLineTarget(targetInput, rawLines.length)");
    expect(handler).not.toContain(".trim()");
  });

  it("supports inline editing and file saving via cmd_write_file_content", () => {
    expect(source).toContain("isEditing");
    expect(source).toContain("startEdit");
    expect(source).toContain("saveChanges");
    expect(source).toContain('"cmd_write_file_content"');
    // The standalone fallback save still names a version: the one
    // the text was made from, not the one on hand by the time it is saved.
    expect(source).toContain("expectedBase: draftBase");
    expect(source).not.toContain("expectedBase: diskBase");
  });

  it("publishes every edit to the canonical parent draft owner", () => {
    expect(source).toContain("draftContent");
    expect(source).toContain("onDraftChange");
    expect(source).toContain("onEditInput");
    // The source is the text as the textarea can hold it (CRLF -> LF), so a
    // CRLF file is not dirty until something other than its endings changes.
    expect(source).toContain("onDraftChange?.(value, editBaseline)");
    expect(source).toContain('content.replace(/\\r\\n/g, "\\n")');
    expect(source).toContain("Unsaved");
  });

  it("shows the file's line endings", () => {
    const crlf = render(CodeViewer, { props: { filePath: "win.txt", content: "a\r\nb\r\n", eol: "crlf" } }).body;
    expect(crlf).toMatch(/data-testid="code-eol"[^>]*>CRLF</);
    expect(crlf).toContain("<span>Edit</span>");
    const lf = render(CodeViewer, { props: { filePath: "unix.txt", content: "a\n", eol: "lf" } }).body;
    expect(lf).toMatch(/data-testid="code-eol"[^>]*>LF</);
  });

  it("names a lossy decode and refuses to edit it", () => {
    const { body } = render(CodeViewer, {
      props: { filePath: "latin1.txt", content: "caf\u{FFFD}\n", eol: "lf", invalidUtf8Bytes: 2 },
    });
    expect(body).toContain("Not UTF-8 · 2 bytes shown as \u{FFFD}");
    expect(body).toMatch(/<button[^>]*disabled[^>]*title="2 bytes in this file are not valid UTF-8[^"]*saving would replace them permanently/);
  });

  it("refuses to edit a file with mixed line endings", () => {
    const { body } = render(CodeViewer, { props: { filePath: "mixed.txt", content: "a\r\nb\n", eol: "mixed" } });
    expect(body).toMatch(/data-testid="code-eol"[^>]*>Mixed EOL</);
    expect(body).toMatch(/<button[^>]*disabled[^>]*title="This file mixes line endings/);
  });

  it("never saves while the file cannot be edited faithfully", () => {
    const save = source.slice(source.indexOf("async function saveChanges"));
    expect(save.indexOf("if (editBlockedReason)")).toBeGreaterThan(-1);
    expect(save.indexOf("if (editBlockedReason)")).toBeLessThan(save.indexOf("cmd_write_file_content"));
    expect(source).toContain("if (readOnly || editBlockedReason) return;");
  });

  it("restores drafts by file identity during rapid prop switches", () => {
    expect(source).toContain("previousFilePath");
    expect(source).toContain("if (path !== previousFilePath)");
    expect(source).toContain("editDraft = restored ?? source;");
    expect(source).toContain("isEditing = restored !== null;");
  });

  it("keeps editing state and its draft when save rejects", () => {
    const save = source.slice(
      source.indexOf("async function saveChanges"),
      source.indexOf("async function handleCopy"),
    );
    expect(save.indexOf("await onSave(contentToSave)")).toBeGreaterThan(-1);
    expect(save.indexOf("isEditing = false")).toBeGreaterThan(
      save.indexOf("await onSave(contentToSave)"),
    );
    const failed = save.slice(save.indexOf("} catch"), save.indexOf("} finally"));
    expect(failed).not.toContain("isEditing = false");
    expect(failed).not.toContain("onDraftChange");
  });

  it("requires confirmation before Cancel discards a dirty draft", () => {
    expect(source).toContain("onRequestDiscard");
    expect(source).toContain("await askConfirm({");
    expect(source).toContain("Discard Unsaved Edits");
  });

  it("supports word wrap, whitespace toggle, zoom, and clipboard copy", () => {
    expect(source).toContain("wordWrap");
    expect(source).toContain("showWhitespace");
    expect(source).toContain("zoomPercent");
    expect(source).toContain("handleCopy");
    expect(source).toContain("if (!(await copyText(textToCopy)))");
    expect(source).toContain(`repoStore.setError("Couldn't copy file content to clipboard")`);
  });

  it("windows the read-only view and caps oversized files", () => {
    expect(source).toContain("bind:scrollTop");
    expect(source).toContain("MAX_RENDER_LINES");
    expect(source).toContain("linesTruncated");
  });

  it("does not request a whole-document highlight for a file past the render cap", () => {
    // ft-0ff882a6: the byte limit lives in highlightDocument (diff/highlight
    // tests); the render cap is this viewer's, so the skip is here.
    expect(source).toContain("if (!usesTreeSitter(lang) || isEditing || linesTruncated) return;");
  });

  it("renders non-tree-sitter syntect languages cleanly without forcing plaintext", () => {
    const { body } = render(CodeViewer, {
      props: { filePath: "main.go", content: "package main\nfunc main() {}\n", readOnly: true },
    });
    expect(body).toContain("package");
  });

  it("asks the backend for every language it knows, not only those the script tokenizer is sure of, and names them", () => {
    expect(source).toContain("detectLanguageHintFromPath(filePath)");
    expect(source).toContain("const lang = highlightLanguage;");
    const { body } = render(CodeViewer, {
      props: { filePath: "src/Main.java", content: "class Main {}\n", readOnly: true },
    });
    // Java is coloured before the backend answers, so its text spans several tags.
    expect(textOf(body)).toContain("class Main {}");
    expect(body).toContain("JAVA");
    expect(body).not.toContain("PLAINTEXT");
  });

  it("draws a line past the highlight limit as one plain span and still colours the lines after it", () => {
    // Svelte's server output puts a marker on each side of a token's text.
    const spansOf = (content: string) =>
      [...render(CodeViewer, { props: { filePath: "bundle.js", content, readOnly: true } }).body
        .matchAll(/<span class="(text-[^"]*?) *"><!--\[-1-->([^<]*)<!--\]--><\/span>/g)]
        .map(([, classes, text]) => ({ classes, text }));
    // Padded so the whole line, opener included, is exactly `length` characters.
    const lineOf = (length: number) => "const a=1;".repeat(400).slice(0, length - 3) + " /*";
    const drawn = (length: number) => spansOf(`const x = 1;\n${lineOf(length)}\nstill inside\n*/ const y = 2;`);

    const long = drawn(MAX_HIGHLIGHT_CHARS + 1);
    expect(long.filter(({ text }) => text.length > 100)).toEqual([
      { classes: tokenClass("text"), text: lineOf(MAX_HIGHLIGHT_CHARS + 1) },
    ]);
    // The short lines keep their spans, and the comment the long line opened carries on.
    expect(long.length).toBeLessThan(40);
    expect(long).toContainEqual({ classes: tokenClass("comment"), text: "still inside" });
    expect(long.filter(({ text }) => text === "const").map(({ classes }) => classes)).toEqual([
      tokenClass("keyword"),
      tokenClass("keyword"),
    ]);

    // At the limit the line is still coloured.
    expect(drawn(MAX_HIGHLIGHT_CHARS).length).toBeGreaterThan(500);
  });

  it("scrolls long lines and chrome instead of letting them overlap", () => {
    expect(source).toContain("contentWidth");
    expect(source).toContain("scaledRowHeight");
    expect(source).toContain("style:height=\"{rowPx}px\"");
    expect(source).toContain("rowHeight={rowPx}");
    expect(source).not.toContain("leading-5");
    expect(source).not.toContain("min-w-0 pr-4");
    expect(source).not.toContain("absolute top-10");
    expect(source).toContain("gp-header-scroll");
    expect(source).toContain('data-tip-place="above"');
    expect(source).toContain("<ScrollCue");
  });

  it("has no accessibility compiler warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("exposes the focused code surface as a read-only-capable multiline text editor", () => {
    expect(source).toContain('role="textbox"');
    expect(source).toContain('aria-multiline="true"');
    expect(source).toContain("aria-readonly=");
  });

  describe("reveal requests", () => {
    const effect = source.slice(source.indexOf("const target = consumeReveal(path, undefined, revealScope)") - 400);

    it("waits for rows before acting on a reveal", () => {
      // The request is recorded before the file is read. Scrolling a viewer
      // with no rows lands at zero and looks like the reveal never happened.
      expect(effect).toContain("const lineCount = rawLines.length");
      expect(effect).toContain("lineCount === 0");
      expect(effect).toContain("return;");
    });

    it("re-runs when a request arrives for the file that is already open", () => {
      // consumeReveal reads the slot untracked, so without a tracked read of
      // the store a hit for the open file would never scroll.
      expect(effect).toContain("const pending = $revealRequest");
      expect(effect).toContain("!revealIsFor(pending, path, revealScope)");
    });

    it("asks only for a reveal naming this viewer's own file, in this viewer", () => {
      // A request for another file must stay in the slot, not be eaten here.
      // Nor may one for the Code page be eaten by a terminal pane showing a
      // file of the same path: the scope says which viewer it was made for.
      expect(effect).toContain("consumeReveal(path, undefined, revealScope)");
    });

    it("clamps a line past the end of the file rather than refusing it", () => {
      expect(effect).toContain("Math.min(target.line, lineCount)");
    });

    it("does not make the reveal depend on what scrolling reads", () => {
      // `scrollToLine` reads the zoom level; tracking it would re-run this
      // effect on every zoom change, long after the request was collected.
      expect(effect).toContain("untrack(() => {");
    });
  });

  it("wires DevMap inline Go-to-Definition (Cmd-click, F12, gd), caller/callee pills, and outline rail", () => {
    expect(source).toContain("loadFileSymbolIntelligence");
    expect(source).toContain("resolveSymbolDefinition");
    expect(source).toContain('data-testid="code-outline-toggle"');
    expect(source).toContain('data-testid="code-symbol-outline"');
    expect(source).toContain('data-testid="code-symbol-pills"');
    expect(source).toContain('e.key === "F12"');
    expect(source).toContain("pendingGdPrefix");
  });
});

describe("CodeViewer while editing", () => {
  it("offers the editing commands and the Tab switch only while editing", () => {
    const reading = render(CodeViewer, { props: { filePath: "a.ts", content: "a" } }).body;
    for (const id of ["code-editor-commands", "code-tab-mode", "code-replace", "code-editor"]) {
      expect(source.includes(id) || id === "code-editor").toBe(true);
      expect(reading).not.toContain(`data-testid="${id}"`);
    }
  });

  it("keeps the caret where it is when only the number of matches changed under a draft", () => {
    const effect = source.slice(source.indexOf("const sameSearch = "), source.indexOf("firstMatchFrom(", source.indexOf("const sameSearch = ")));
    expect(effect).toMatch(/if \(sameSearch && untrack\(\(\) => isEditing\)[\s\S]*?return;/);
  });

  it("reads the indent style from the file", () => {
    const bar = (content: string) => render(CodeViewer, { props: { filePath: "src/a.ts", content } }).body;
    expect(bar("a {\n\tb\n\tc\n}")).toContain("<span>Tabs</span>");
    expect(bar("a {\n   b\n   c\n}")).toContain("<span>Spaces: 3</span>");
  });
});

describe("CodeViewer folding", () => {
  const body = (content: string) => render(CodeViewer, { props: { filePath: "a.ts", content } }).body;

  it("puts a named fold control on the lines that open a block, and on no other", () => {
    const html = body("function a() {\n  b();\n  c();\n}\nd();\n");
    expect(html.match(/data-testid="code-fold"/g)).toHaveLength(1);
    expect(html).toContain('aria-label="Fold lines 2 to 3"');
  });

  it("opens the folds hiding a line before scrolling to it", () => {
    const scroll = source.slice(source.indexOf("unfoldTo(lineIdx);"));
    expect(scroll.slice(0, 200)).toContain("rowOfLine(visibleRows, lineIdx)");
  });
});

describe("CodeViewer asking an agent for an edit", () => {
  it("hands over the selected lines through the existing callback and submits nothing", () => {
    const handler = source.slice(source.indexOf("function askAgentToEdit()"), source.indexOf("function addSelectionToTray()"));
    expect(handler).toContain("composeEditRequest({");
    expect(handler).toContain("onSendSelectionToAgent(request.text, sendCheckout || undefined);");
    expect(handler).toContain("request.omittedLines > 0");
  });
});

describe("CodeViewer language guards and margin", () => {
  const go = "package main\n\nfunc main() {\n}\n";
  const body = (props: Record<string, unknown>) => render(CodeViewer, { props: { filePath: "a.txt", content: go, ...props } }).body;

  it("checks a guarded file only while it is being edited", () => {
    expect(body({ filePath: "main.go" })).not.toContain('data-testid="language-guards"');
    expect(source).toMatch(/\{#if isEditing\}[\s\S]*<LanguageGuards[\s\S]*text=\{editDraft\}[\s\S]*\{:else\}\s*<!-- Read-Only/);
  });

  it("makes a fix through the editor's undoable route, never into a save", () => {
    const fix = source.slice(source.indexOf("function applyGuardFix"), source.indexOf("function clampColumnForLine"));
    expect(fix).toContain("if (!isSaving) editorSurface?.apply(edit);");
    expect(fix).not.toContain("editDraft =");
  });

  it("offers the margin's choices in the status bar and makes an old version read-only", () => {
    expect(body({})).toContain('data-testid="code-margin-menu"');
    expect(body({})).toContain("<span>Edit</span>");
    expect(body({ repoPath: "/r", revision: "c1", previousRevision: null })).not.toContain("<span>Edit</span>");
  });

  it("compares a read-only file of an unnamed folder with nothing", () => {
    expect(source).toContain("repoPath !== undefined ? repoPath : readOnlyProp && revision === null ? null :");
  });
});
