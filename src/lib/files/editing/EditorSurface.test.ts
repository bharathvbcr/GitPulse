// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import EditorSurface from "./EditorSurface.svelte";

const surface = (value: string, props: Record<string, unknown> = {}) =>
  render(EditorSurface, {
    props: {
      value,
      lines: value.split("\n"),
      filePath: "src/a.ts",
      language: "typescript",
      rowPx: 20,
      zoomPercent: 100,
      matchesByLine: new Map(),
      oninput: () => {},
      onselection: () => {},
      ...props,
    },
  }).body;
const textOf = (html: string) => html.replace(/<!--.*?-->/g, "").replace(/<[^>]*>/g, "");
const backdropOf = (body: string) => body.slice(body.indexOf('data-testid="code-editor-backdrop"'), body.indexOf("<textarea"));

describe("EditorSurface", () => {
  it("draws the text in colour and numbered behind one textarea that holds all of it", () => {
    const body = surface("const a = 1;\nb();");
    expect(body.match(/<textarea/g)).toHaveLength(1);
    expect(textOf(body.slice(body.indexOf("<textarea"), body.indexOf("</textarea>")))).toBe("const a = 1;\nb();");
    expect(backdropOf(body)).toMatch(/<span class="[^"]*syntax[^"]*">const<\/span>|<span class="[^"]*text-[^"]+">const<\/span>/);
    expect(textOf(backdropOf(body))).toContain("const a = 1;b();");
    const gutter = body.slice(body.indexOf('data-testid="code-editor-gutter"'), body.indexOf('data-testid="code-editor-backdrop"'));
    expect(textOf(gutter)).toContain("12");
  });

  it("gives the textarea and the drawn copy the same metrics, or the caret leaves the text", () => {
    const body = surface("a", { zoomPercent: 150, rowPx: 30 });
    const metrics = "font-size: 1.125rem; line-height: 30px; tab-size: 4;";
    expect(body.split(metrics)).toHaveLength(4); // gutter, copy and textarea
  });

  it("tells a keyboard user how to leave, since Tab indents", () => {
    const body = surface("a");
    const hint = /<textarea[^>]*aria-describedby="([^"]+)"/.exec(body)![1];
    expect(textOf(body.slice(body.indexOf(`id="${hint}"`))).replace(/\s+/g, " ")).toMatch(
      /Tab indents\. To leave the editor, press Escape and then Tab or Shift Tab/,
    );
  });

  it("claims no suggestion list until there is one", () => {
    const area = /<textarea[^>]*>/.exec(surface("a"))![0];
    expect(area).toContain('aria-autocomplete="list"');
    expect(area).not.toContain("aria-controls");
    expect(area).not.toContain("aria-activedescendant");
  });

  it("shows text too large to colour as plain text, whole", () => {
    const value = "x".repeat(1024 * 1024 + 1);
    const body = surface(value);
    expect(body).not.toContain('data-testid="code-editor-backdrop"');
    expect(body).not.toContain("editor-clear");
    expect(body).toContain(value);
  });

  it("stops laying out wrapped lines past its bound and leaves the text visible", () => {
    const lines = (count: number) => Array.from({ length: count }, () => "a").join("\n");
    expect(surface(lines(2_000), { wordWrap: true })).toContain("editor-clear");
    const past = surface(lines(2_001), { wordWrap: true });
    expect(past).not.toContain("editor-clear");
    expect(past).not.toContain('data-testid="code-editor-gutter"');
  });

  it("marks whitespace without changing any character's width", () => {
    const shown = textOf(backdropOf(surface("\ta  b", { showWhitespace: true })));
    expect(shown).toContain("\ta··b");
  });

  it("marks a line with a finding by shape and by name, not colour alone", () => {
    const body = surface("a\nb", { lineMarks: new Map([[2, "error"]]) });
    expect(body.match(/data-testid="code-guard-mark"/g)).toHaveLength(1);
    expect(body).toMatch(/role="img" aria-label="Line 2 has an error"/);
    expect(textOf(body.slice(body.indexOf('data-testid="code-guard-mark"') - 400, body.indexOf("<textarea")))).toContain("✕");
    const gutter = /<div[^>]*data-testid="code-editor-gutter"[^>]*>/.exec(body)![0];
    expect(gutter).not.toContain("aria-hidden");
  });
});
