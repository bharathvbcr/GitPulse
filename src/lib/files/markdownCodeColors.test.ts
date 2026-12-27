// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import type { TreeSitterSpan } from "../diff/highlight";
import { MAX_COLOURED_BLOCKS, MAX_COLOURED_BLOCK_BYTES, colourCodeBlocks } from "./markdownCodeColors";

// The few DOM operations the module uses. Text only ever enters as a text node:
// there is no HTML parser here for a hostile string to reach.
class FakeNode {
  parent: FakeElement | null = null;
  replaceWith(...nodes: (FakeText | FakeElement)[]) {
    const siblings: FakeNode[] = this.parent!.childNodes;
    for (const node of nodes) if (node.parent) node.parent.childNodes = node.parent.childNodes.filter((other) => other !== node);
    siblings.splice(siblings.indexOf(this), 1, ...nodes);
    for (const node of nodes) node.parent = this.parent;
    this.parent = null;
  }
}
class FakeText extends FakeNode {
  readonly nodeType = 3;
  constructor(public data: string) {
    super();
  }
  get textContent() {
    return this.data;
  }
}
class FakeElement extends FakeNode {
  readonly nodeType = 1;
  className = "";
  childNodes: (FakeText | FakeElement)[] = [];
  readonly ownerDocument = {
    createTextNode: (data: string) => new FakeText(data),
    createElement: (tag: string) => new FakeElement(tag),
  };
  constructor(readonly tag: string) {
    super();
  }
  append(...nodes: (FakeText | FakeElement)[]) {
    for (const node of nodes) {
      node.parent = this;
      this.childNodes.push(node);
    }
  }
  get textContent(): string {
    return this.childNodes.map((node) => node.textContent).join("");
  }
  normalize() {
    const merged: (FakeText | FakeElement)[] = [];
    for (const node of this.childNodes) {
      const last = merged[merged.length - 1];
      if (node instanceof FakeText && last instanceof FakeText) last.data += node.data;
      else merged.push(node);
    }
    this.childNodes = merged;
  }
}

/** A `.gp-md-code` frame as `prepareRenderedMarkdown` leaves it. */
function frame(language: string, text: string) {
  const code = new FakeElement("code");
  code.append(new FakeText(text));
  return {
    code,
    getAttribute: () => language,
    querySelector: () => code,
  };
}

function page(...frames: ReturnType<typeof frame>[]): ParentNode {
  return { querySelectorAll: () => frames } as unknown as ParentNode;
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));
const span = (start: number, end: number, kind = "keyword"): TreeSitterSpan => ({ start, end, kind });
const shape = (code: FakeElement) =>
  code.childNodes.map((node) => (node instanceof FakeText ? node.data : [node.className.split(" ")[0], node.textContent]));

describe("colourCodeBlocks", () => {
  it("wraps tokens in the shared colour classes and leaves the text identical", async () => {
    const block = frame("rust", "let x = 1;\n");
    colourCodeBlocks(page(block), async () => [span(0, 3), span(8, 9, "number")]);
    await settle();
    expect(shape(block.code)).toEqual([
      ["text-syntax-keyword", "let"],
      " x = ",
      ["text-syntax-number", "1"],
      ";\n",
    ]);
    expect(block.code.textContent).toBe("let x = 1;\n");
  });

  it("keeps hostile code as text, whatever spans come back", async () => {
    const text = "<img src=x onerror=alert(1)>";
    const block = frame("html", text);
    // Overlapping, backwards, out of range and not a number.
    colourCodeBlocks(page(block), async () => [span(0, 4), span(2, 9), span(9, 5), span(20, 999), span(NaN, 3)]);
    await settle();
    expect(block.code.textContent).toBe(text);
    for (const node of block.code.childNodes) {
      if (node instanceof FakeElement) expect(node.tag).toBe("span");
    }
  });

  it("puts the plain text back, and drops an answer that comes after", async () => {
    const first = frame("rust", "let a");
    const second = frame("rust", "let b");
    let answer!: (spans: TreeSitterSpan[]) => void;
    const highlight = vi
      .fn()
      .mockResolvedValueOnce([span(0, 3)])
      .mockReturnValueOnce(new Promise<TreeSitterSpan[]>((resolve) => (answer = resolve)));
    const undo = colourCodeBlocks(page(first, second), highlight);
    await settle();
    expect(shape(first.code)).toEqual([["text-syntax-keyword", "let"], " a"]);
    undo();
    expect(shape(first.code)).toEqual(["let a"]);
    answer([span(0, 3)]);
    await settle();
    expect(shape(second.code)).toEqual(["let b"]);
  });

  it("keeps a find hit where it is, before and after", async () => {
    const block = frame("rust", "");
    const mark = new FakeElement("mark");
    mark.append(new FakeText("t x"));
    block.code.childNodes = [];
    block.code.append(new FakeText("le"), mark, new FakeText(";"));
    const undo = colourCodeBlocks(page(block), async () => [span(0, 3)]);
    await settle();
    expect(block.code.childNodes).toContain(mark);
    expect(shape(mark)).toEqual([["text-syntax-keyword", "t"], " x"]);
    undo();
    expect(block.code.childNodes).toContain(mark);
    expect(block.code.textContent).toBe("let x;");
  });

  it("asks about one block at a time, and a failure costs only its own block", async () => {
    let running = 0;
    let most = 0;
    const blocks = [frame("rust", "aa"), frame("nope", "bb"), frame("json", "cc")];
    colourCodeBlocks(page(...blocks), async (language) => {
      running += 1;
      most = Math.max(most, running);
      await settle();
      running -= 1;
      if (language === "nope") throw new Error("unknown language");
      return [span(0, 1)];
    });
    await vi.waitFor(() => expect(blocks[2].code.childNodes).toHaveLength(2));
    expect(most).toBe(1);
    expect(shape(blocks[1].code)).toEqual(["bb"]);
  });

  it("skips math, plain text and oversized blocks, and stops at the document's limit", async () => {
    const highlight = vi.fn(async () => [] as TreeSitterSpan[]);
    const skipped = [
      frame("math", "x^2"),
      frame("text", "a"),
      frame("PlainText", "a"),
      frame("rust", ""),
      frame("rust", "x".repeat(MAX_COLOURED_BLOCK_BYTES + 1)),
    ];
    colourCodeBlocks(page(...skipped), highlight);
    await settle();
    expect(highlight).not.toHaveBeenCalled();
    colourCodeBlocks(page(...Array.from({ length: MAX_COLOURED_BLOCKS + 5 }, () => frame("rust", "a"))), highlight);
    await settle();
    expect(highlight).toHaveBeenCalledTimes(MAX_COLOURED_BLOCKS);
  });
});

describe("the colours are opt-in", () => {
  const here = dirname(fileURLToPath(import.meta.url));
  const content = readFileSync(join(here, "../components/MarkdownContent.svelte"), "utf8");
  const css = readFileSync(join(here, "../styles/markdown.css"), "utf8");

  it("loads the highlighter only when the setting is on, so off asks the backend nothing", () => {
    expect(content).not.toMatch(/^\s*import\s[^;]*markdownCodeColors/m);
    const effect = content.slice(content.indexOf("if (!container || !colored) return;"));
    expect(effect.indexOf('import("../files/markdownCodeColors")')).toBeGreaterThan(0);
    expect(content).toContain("$interfaceStore.markdownCodeColors");
  });

  it("shows the language label only under the setting's attribute", () => {
    const labels = css.match(/^[^\n]*\[data-language\][^\n]*$/gm) ?? [];
    expect(labels.length).toBeGreaterThan(0);
    for (const rule of labels) expect(rule).toContain(".gp-markdown[data-code-colors]");
  });
});
