// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { applyEdit, type EditorState, type TextEdit } from "./textEdit";
import { editorLanguage } from "./languageSettings";
import { defaultIndent, detectIndent, enterEdit, indentLabel, indentLines, outdentLines, tabEdit } from "./indent";
import {
  deleteLines,
  duplicateLines,
  joinLines,
  moveLines,
  selectLines,
  toggleBlockComment,
  toggleLineComment,
  trimTrailingWhitespace,
} from "./lineCommands";
import { backspacePair, matchBracket, typeCharacter } from "./brackets";

/** `|` is the caret; two of them are a selection. */
function at(marked: string): EditorState {
  const selectionStart = marked.indexOf("|");
  const second = marked.indexOf("|", selectionStart + 1);
  return { text: marked.replaceAll("|", ""), selectionStart, selectionEnd: second === -1 ? selectionStart : second - 1 };
}

function show(state: EditorState, edit: TextEdit | null): string | null {
  if (!edit) return null;
  const { text, selectionStart: a, selectionEnd: b } = applyEdit(state, edit);
  return a === b ? `${text.slice(0, a)}|${text.slice(a)}` : `${text.slice(0, a)}|${text.slice(a, b)}|${text.slice(b)}`;
}

const run = (marked: string, command: (state: EditorState) => TextEdit | null) => show(at(marked), command(at(marked)));

const ts = editorLanguage("a.ts", "typescript");
const css = editorLanguage("a.css", "css");
const html = editorLanguage("a.html", "html");
const python = editorLanguage("a.py", "python");
const rust = editorLanguage("a.rs", "rust");
const plain = editorLanguage("notes", "plaintext");
const two = { unit: "  ", size: 2, detected: true };
const tabs = { unit: "\t", size: 4, detected: true };

describe("indentation", () => {
  it("reads the step between lines, not their depth", () => {
    // More lines sit at four and six spaces than at two.
    const nested = "a {\n  b {\n    c {\n      d\n      e\n      f\n    }\n    g\n  }\n}".split("\n");
    expect(indentLabel(detectIndent(nested, defaultIndent("x")))).toBe("Spaces: 2");
    expect(indentLabel(detectIndent(["def f():", "    pass", "    if x:", "        y"], two))).toBe("Spaces: 4");
    expect(indentLabel(detectIndent(["x", "\ty", "\t\tz"], two))).toBe("Tabs");
  });

  it("falls back to the language's habit in a file with no indentation", () => {
    expect(detectIndent(["a", "b"], defaultIndent("python"))).toEqual({ unit: "    ", size: 4, detected: false });
    expect(defaultIndent("go").unit).toBe("\t");
  });

  it("Tab types to the next stop, and indents a selection of lines", () => {
    expect(run("a|b", (s) => tabEdit(s, two))).toBe("a |b");
    expect(run("|ab", (s) => tabEdit(s, two))).toBe("  |ab");
    expect(run("a|b|c", (s) => tabEdit(s, tabs))).toBe("a\t|c");
    expect(run("|a\n\nb|", (s) => tabEdit(s, two))).toBe("|  a\n\n  b|");
    expect(run("x\n|abc|", (s) => tabEdit(s, two))).toBe("x\n|  abc|");
  });

  it("does not touch the line a selection only ends at the start of", () => {
    expect(run("|a\n|b", (s) => indentLines(s, two))).toBe("|  a\n|b");
  });

  it("Shift+Tab removes up to one level, whichever character it is", () => {
    expect(run("|    a\n\tb\n c\nd|", (s) => outdentLines(s, two))).toBe("|  a\nb\nc\nd|");
    expect(run("a|", (s) => outdentLines(s, two))).toBeNull();
    expect(run(" | a", (s) => outdentLines(s, two))).toBe("|a");
  });

  it("Enter keeps the indentation and opens a block", () => {
    expect(run("  a|", (s) => enterEdit(s, two, ts))).toBe("  a\n  |");
    expect(run("  f() {|}", (s) => enterEdit(s, two, ts))).toBe("  f() {\n    |\n  }");
    expect(run("f() { |", (s) => enterEdit(s, two, ts))).toBe("f() { \n  |");
    expect(run("if x:|", (s) => enterEdit(s, two, python))).toBe("if x:\n  |");
    expect(run("a:|", (s) => enterEdit(s, two, ts))).toBe("a:\n|");
    // Between the indentation: only what is before the caret is repeated.
    expect(run(" | a", (s) => enterEdit(s, two, ts))).toBe(" \n | a");
  });
});

describe("comments", () => {
  const line = (marked: string, language = ts) => run(marked, (s) => toggleLineComment(s, language));

  it("comments at one column and takes the same marks off", () => {
    expect(line("|  a\n    b\n\n  c|")).toBe("|  // a\n  //   b\n\n  // c|");
    expect(line("|  // a\n  //   b\n\n  // c|")).toBe("|  a\n    b\n\n  c|");
  });

  it("comments all of a block that is only partly commented", () => {
    expect(line("|// a\nb|")).toBe("|// // a\n// b|");
  });

  it("comments a blank line that is all there is, and removes a mark with no space after it", () => {
    expect(line("|")).toBe("// |");
    expect(line("//a|")).toBe("a|");
  });

  it("wraps the lines where a language has only block comments", () => {
    expect(line("  color: |red;", css)).toBe("  /* |color: red;| */");
    expect(line("  /* color: |red; */", css)).toBe("  color: |red;");
    expect(line("<p>|", html)).toBe("<!-- |<p>| -->");
  });

  it("does nothing in a language with no comments", () => {
    expect(line("a|", plain)).toBeNull();
    expect(run("|a|", (s) => toggleBlockComment(s, python))).toBeNull();
  });

  it("toggles a block comment around, inside and with no selection", () => {
    const block = (marked: string) => run(marked, (s) => toggleBlockComment(s, ts));
    expect(block("a |b| c")).toBe("a /* |b| */ c");
    expect(block("a /* |b| */ c")).toBe("a |b| c");
    expect(block("a |/* b */| c")).toBe("a |b| c");
    expect(block("|")).toBe("/* | */");
    expect(block("/* | */")).toBe("|");
    expect(block("|/**/|")).toBe("|");
  });

  it("takes an extension's marks over the built-in ones, field by field", () => {
    const language = editorLanguage("a.ts", "typescript", {
      id: "mine", extensions: [], filenames: [], line_comment: "##", block_comment: null, brackets: [], auto_closing_pairs: [["<", ">"]],
    });
    expect(language).toMatchObject({ id: "mine", lineComment: "##", blockComment: ["/*", "*/"] });
    expect(language.brackets).toHaveLength(3);
    expect(language.autoClosing).toEqual([["<", ">"]]);
  });

  it("gives SCSS line comments and CSS none", () => {
    expect(editorLanguage("a.scss", "css").lineComment).toBe("//");
    expect(css.lineComment).toBeNull();
  });
});

describe("line commands", () => {
  it("moves lines with their selection, and stops at the ends", () => {
    expect(run("a\nb|b\nc", (s) => moveLines(s, -1))).toBe("b|b\na\nc");
    expect(run("a\n|b\nc|\nd", (s) => moveLines(s, 1))).toBe("a\nd\n|b\nc|");
    expect(run("a|\nb", (s) => moveLines(s, -1))).toBeNull();
    expect(run("a\nb|", (s) => moveLines(s, 1))).toBeNull();
    expect(run("|a\n|b", (s) => moveLines(s, 1))).toBe("b\n|a|");
  });

  it("duplicates below or above", () => {
    expect(run("a|b\nc", (s) => duplicateLines(s, 1))).toBe("ab\na|b\nc");
    expect(run("a|b\nc", (s) => duplicateLines(s, -1))).toBe("a|b\nab\nc");
  });

  it("deletes lines, including the last and the only one", () => {
    expect(run("aaa\nb|b\nc", deleteLines)).toBe("aaa\nc|");
    expect(run("aaa\nb|b", deleteLines)).toBe("a|aa");
    expect(run("a|", deleteLines)).toBe("|");
    expect(run("|", deleteLines)).toBeNull();
  });

  it("selects a line, then one more each time", () => {
    expect(run("a\nb|b\nc\nd", selectLines)).toBe("a\n|bb\n|c\nd");
    expect(run("a\n|bb\n|c\nd", selectLines)).toBe("a\n|bb\nc\n|d");
    expect(run("a\nb|", selectLines)).toBe("a\n|b|");
  });

  it("joins on a single space", () => {
    expect(run("a|\n   b\nc", joinLines)).toBe("a| b\nc");
    expect(run("|a  \n  b\n\n c|", joinLines)).toBe("a b| c");
    expect(run("a|\n\nb", joinLines)).toBe("a|\nb");
    expect(run("a|", joinLines)).toBeNull();
  });

  it("trims every line end and keeps the caret's column", () => {
    expect(run("a  \nb\t\n  \nc|", trimTrailingWhitespace)).toBe("a\nb\n\nc|");
    expect(run("a|b", trimTrailingWhitespace)).toBeNull();
  });
});

describe("pairs", () => {
  const type = (marked: string, char: string, language = ts) => run(marked, (s) => typeCharacter(s, char, language));

  it("closes a bracket or quote with room after it", () => {
    expect(type("f|", "(")).toBe("f(|)");
    expect(type("x = |;", '"')).toBe('x = "|";');
    expect(type("|foo", "(")).toBeNull();
    expect(type("|foo", '"')).toBeNull();
  });

  it("leaves an apostrophe, an escape and a Rust lifetime alone", () => {
    expect(type("don|", "'")).toBeNull();
    expect(type('"\\|', '"')).toBeNull();
    expect(type("&|", "'", rust)).toBeNull();
    expect(type("a |", '"', plain)).toBeNull();
  });

  it("types over the closer that is there, unless one is still owed", () => {
    expect(type("f(|)", ")")).toBe("f()|");
    expect(type('"a|"', '"')).toBe('"a"|');
    expect(type("f(g(|)", ")")).toBeNull();
  });

  it("surrounds a selection and keeps it selected", () => {
    expect(type("|ab| c", "(")).toBe("(|ab|) c");
    expect(type("|ab|", "x")).toBeNull();
  });

  it("deletes an empty pair together", () => {
    expect(run("f(|)", (s) => backspacePair(s, ts))).toBe("f|");
    expect(run("f(a|)", (s) => backspacePair(s, ts))).toBeNull();
  });

  it("finds the partner across lines, skipping what is not code", () => {
    const lines = ["f(", '  ")"', ")"];
    const isCode = (line: number) => line !== 1;
    expect(matchBracket(lines, { line: 0, column: 2 }, ts.brackets, isCode)?.partner).toEqual({ line: 2, column: 0 });
    expect(matchBracket(lines, { line: 2, column: 1 }, ts.brackets, isCode)?.partner).toEqual({ line: 0, column: 1 });
    expect(matchBracket(["(a"], { line: 0, column: 0 }, ts.brackets)).toMatchObject({ partner: null, limited: false });
    expect(matchBracket(["a"], { line: 0, column: 0 }, ts.brackets)).toBeNull();
  });

  it("says it stopped looking rather than calling a far partner missing", () => {
    const lines = ["(", ...Array.from({ length: 20 }, () => "x"), ")"];
    expect(matchBracket(lines, { line: 0, column: 0 }, ts.brackets, undefined, 10)).toMatchObject({ partner: null, limited: true });
  });
});
