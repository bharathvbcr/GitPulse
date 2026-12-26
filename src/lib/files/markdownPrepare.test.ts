// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  enableTaskCheckboxes,
  findFragmentTarget,
  handleMarkdownClick,
  MARKDOWN_ID_PREFIX,
  prepareRenderedMarkdown,
  type MarkdownClickContext,
  type MarkdownNote,
} from "./markdownLinks";

/**
 * The part of the DOM `prepareRenderedMarkdown` uses, for well-formed markup:
 * enough to parse what the renderer writes, change it and write it out again.
 */
const VOID = new Set(["img", "br", "hr", "input"]);
const escapeText = (text: string) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
const escapeValue = (text: string) => escapeText(text).replace(/"/g, "&quot;");
const unescape = (text: string) =>
  text.replace(/&quot;/g, '"').replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");

class Node_ {
  parentNode: Element_ | null = null;
  constructor(readonly text = "") {}
  get parentElement(): Element_ | null {
    return this.parentNode?.tag ? this.parentNode : null;
  }
  get textContent(): string {
    return this.text;
  }
  get html(): string {
    return escapeText(this.text);
  }
  remove() {
    const siblings = this.parentNode?.children;
    siblings?.splice(siblings.indexOf(this), 1);
    this.parentNode = null;
  }
  replaceWith(other: Node_) {
    this.parentNode?.insertBefore(other, this);
    this.remove();
  }
}

class Element_ extends Node_ {
  readonly children: Node_[] = [];
  get childNodes() {
    return this.children;
  }
  readonly attributes = new Map<string, string>();
  readonly ownerDocument = { createElement: (tag: string) => new Element_(tag) };
  constructor(readonly tag: string) {
    super();
  }
  getAttribute(name: string) {
    return this.attributes.get(name) ?? null;
  }
  hasAttribute(name: string) {
    return this.attributes.has(name);
  }
  setAttribute(name: string, value: string) {
    this.attributes.set(name, value);
  }
  removeAttribute(name: string) {
    this.attributes.delete(name);
  }
  get id() {
    return this.getAttribute("id") ?? "";
  }
  set id(value: string) {
    this.setAttribute("id", value);
  }
  get className() {
    return this.getAttribute("class") ?? "";
  }
  set className(value: string) {
    this.setAttribute("class", value);
  }
  get classList() {
    const names = () => this.className.split(/\s+/).filter(Boolean);
    return {
      contains: (name: string) => names().includes(name),
      add: (name: string) => {
        if (!names().includes(name)) this.className = [...names(), name].join(" ");
      },
      remove: (name: string) => {
        this.className = names().filter((other) => other !== name).join(" ");
      },
    };
  }
  override get textContent(): string {
    return this.children.map((child) => child.textContent).join("");
  }
  override set textContent(value: string) {
    this.children.length = 0;
    this.append(new Node_(value));
  }
  get isConnected(): boolean {
    return this.tag === "" || (this.parentNode?.isConnected ?? false);
  }
  append(...nodes: Node_[]) {
    for (const node of nodes) this.insertBefore(node, null);
  }
  insertBefore(node: Node_, before: Node_ | null) {
    node.remove();
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, node);
    node.parentNode = this;
  }
  matches(selector: string): boolean {
    const [, tag, rest] = /^([a-z][a-z0-9]*|)(.*)$/.exec(selector)!;
    if (tag && tag !== this.tag) return false;
    return [...rest.matchAll(/\.([\w-]+)|\[([\w-]+)(?:\^?="([^"]*)")?\]/g)].every(([, name, attribute, start]) =>
      name
        ? this.classList.contains(name)
        : this.hasAttribute(attribute) && this.getAttribute(attribute)!.startsWith(start ?? ""),
    );
  }
  closest(selector: string): Element_ | null {
    return this.tag && this.matches(selector) ? this : (this.parentNode?.closest(selector) ?? null);
  }
  querySelectorAll(selector: string): Element_[] {
    return this.children.flatMap((child) =>
      child instanceof Element_ ? [...(child.matches(selector) ? [child] : []), ...child.querySelectorAll(selector)] : [],
    );
  }
  querySelector(selector: string): Element_ | null {
    return this.querySelectorAll(selector)[0] ?? null;
  }
  get innerHTML(): string {
    return this.children.map((child) => child.html).join("");
  }
  override get html(): string {
    const attributes = [...this.attributes].map(([name, value]) => ` ${name}="${escapeValue(value)}"`).join("");
    return `<${this.tag}${attributes}>${VOID.has(this.tag) ? "" : `${this.innerHTML}</${this.tag}>`}`;
  }
}

function parse(html: string): Element_ {
  const root = new Element_("");
  let at = root;
  for (const [, close, tag, attributes, text] of html.matchAll(/<(\/?)([a-z][a-z0-9]*)([^>]*)>|([^<]+)/g)) {
    if (text !== undefined) at.append(new Node_(unescape(text)));
    else if (close) at = at.parentNode!;
    else {
      const element = new Element_(tag);
      for (const [, name, value] of attributes.matchAll(/([\w-]+)="([^"]*)"/g)) element.setAttribute(name, unescape(value));
      at.append(element);
      if (!VOID.has(tag)) at = element;
    }
  }
  return root;
}

const fakeDocument = {
  createElement: () => {
    const template = {
      content: new Element_(""),
      get innerHTML() {
        return template.content.innerHTML;
      },
      set innerHTML(html: string) {
        template.content = parse(html);
      },
    };
    return template;
  },
} as unknown as Document;

const note: MarkdownNote = { repoPath: "/work/repo", path: "docs/README.md" };
const prepare = (html: string, at: MarkdownNote | null = note) => prepareRenderedMarkdown(html, at, fakeDocument);

function context(container: Element_, over: Partial<MarkdownClickContext> = {}): MarkdownClickContext {
  return {
    container: container as unknown as ParentNode,
    note,
    openExternal: vi.fn(async () => undefined),
    openFile: vi.fn(),
    copy: vi.fn(async () => true),
    report: vi.fn(),
    ...over,
  };
}

function click(target: Element_) {
  return { target, preventDefault: vi.fn() } as unknown as MouseEvent;
}

afterEach(() => {
  vi.useRealTimers();
});

describe("enableTaskCheckboxes", () => {
  it("lets the boxes be clicked, reports which one, and puts them back", () => {
    const page = parse(
      '<ul><li><input disabled="" type="checkbox"/> Run tests</li><li><input disabled="" type="checkbox" checked=""/> Read it</li></ul>',
    );
    const [first, second] = page.querySelectorAll("input");
    const undo = enableTaskCheckboxes(page as unknown as ParentNode);
    expect(first.hasAttribute("disabled")).toBe(false);
    expect(first.getAttribute("aria-label")).toBe("Run tests");

    const onToggleCheckbox = vi.fn();
    handleMarkdownClick(click(second), context(page, { onToggleCheckbox }));
    expect(onToggleCheckbox).toHaveBeenCalledWith({ index: 1, checked: true, label: "Read it" });

    undo();
    expect(first.hasAttribute("disabled")).toBe(true);
    handleMarkdownClick(click(second), context(page, { onToggleCheckbox }));
    expect(onToggleCheckbox).toHaveBeenCalledTimes(1);
  });
});

describe("prepareRenderedMarkdown", () => {
  it("keeps the app's own ids out of reach of a heading in the document", () => {
    const page = parse(prepare('<h1 id="fleet-filter">Fleet filter</h1><p id="gp-md-seen">x</p>'));
    expect(page.querySelectorAll("[id]").map((element) => element.id)).toEqual([
      `${MARKDOWN_ID_PREFIX}fleet-filter`,
      "gp-md-seen",
    ]);
    expect(prepare("")).toBe("");
  });

  it("sends a footnote link to the footnote, and not to a heading of the same name", () => {
    const page = parse(
      prepare(
        '<h2 id="note">Note</h2><p><a href="#note">1</a> <a href="#%E0%A4%A">broken</a></p>' +
          '<div class="footnote-definition" id="note">The footnote</div>',
      ),
    );
    const context_ = context(page);
    const links = page.querySelectorAll("a[href]");
    const definition = page.querySelector(".footnote-definition")! as Element_ & { scrollIntoView?: () => void };
    definition.scrollIntoView = vi.fn();
    handleMarkdownClick(click(links[0]), context_);
    expect(definition.scrollIntoView).toHaveBeenCalledOnce();
    expect(findFragmentTarget(page as unknown as ParentNode, "note")).toBe(page.querySelector("h2"));
    // One that cannot be decoded stays as it was written, and the rest is done.
    expect(links[1].getAttribute("href")).toBe("#%E0%A4%A");
  });

  it("changes nothing the second time", () => {
    const once = prepare(
      '<h2 id="a">A</h2><a href="#a">1</a><div class="footnote-definition" id="a">f</div>' +
        '<pre><code class="language-ts">let a = 1;</code></pre><img src="missing.png" alt="Plan">' +
        '<img src="#" data-withheld-src="https://example.com/a.png">',
    );
    expect(prepare(once)).toBe(once);
  });

  it("frames each code block with its language and a copy button", () => {
    const page = parse(prepare('<pre><code class="language-rust">a &lt; b</code></pre><pre>plain</pre>'));
    const frames = page.querySelectorAll(".gp-md-code");
    expect(frames.map((frame) => frame.getAttribute("data-language"))).toEqual(["rust", null]);
    expect(frames.map((frame) => frame.querySelector("button")?.getAttribute("aria-label"))).toEqual([
      "Copy code",
      "Copy code",
    ]);
    expect(frames.map((frame) => frame.querySelector("pre")?.textContent)).toEqual(["a < b", "plain"]);
  });

  it("replaces a picture that would resolve against the app, and says why it is missing", () => {
    const page = parse(
      prepare(
        '<img src="../icons/app.png" alt="Logo"><img src="http://example.com/a.png">' +
          '<img src="https://example.com/a.png"><img src="data:image/png;base64,AAAA">',
      ),
    );
    expect(page.querySelectorAll("img").map((image) => image.getAttribute("src"))).toEqual([
      "https://example.com/a.png",
      "data:image/png;base64,AAAA",
    ]);
    const [logo, plain] = page.querySelectorAll(".gp-md-missing-picture");
    expect([logo.textContent, plain.textContent]).toEqual(["Logo", "Picture"]);
    expect(logo.getAttribute("title")).toContain("../icons/app.png is not a readable picture inside this repository");
    expect(plain.getAttribute("title")).toContain("served over plain http");
    const loose = parse(prepare('<img src="a.png">', null)).querySelector("span")!;
    expect(loose.getAttribute("title")).toContain("this text is not a file in the repository");
  });

  it("makes a withheld remote picture a control, and never a request", () => {
    const page = parse(
      prepare('<img src="#" data-withheld-src="//example.com/a.png"><img src="#" data-withheld-src="http://example.com/b.png">'),
    );
    const images = page.querySelectorAll("img");
    expect(images).toHaveLength(1);
    expect(images[0].getAttribute("src")).toBe("#");
    expect([images[0].getAttribute("role"), images[0].getAttribute("tabindex")]).toEqual(["button", "0"]);
    expect(images[0].getAttribute("title")).toContain("https://example.com/a.png");
  });

  it("titles each link with where it goes, and keeps a title it already has", () => {
    const page = parse(
      prepare(
        '<a href="https://example.com/">web</a><a href="setup.md">file</a><a href="javascript:x">bad</a>' +
          '<a href="#part">jump</a><a href="setup.md" title="Mine">own</a>',
      ),
    );
    const [web, file, bad, jump, own] = page.querySelectorAll("a[href]").map((link) => link.getAttribute("title"));
    expect([web, file, jump, own]).toEqual([
      "Open https://example.com/ in your browser",
      "Open docs/setup.md",
      null,
      "Mine",
    ]);
    expect(bad).toContain("Waylode opens http, https and mailto links");
  });
});

describe("copying a code block", () => {
  function block(code = "cargo build\n") {
    const page = parse(prepare(`<pre><code>${code}</code></pre>`));
    return { page, button: page.querySelector(".gp-md-copy")! };
  }

  it("copies the code, says so, and offers it again after a moment", async () => {
    vi.useFakeTimers();
    const { page, button } = block();
    const at = context(page);
    const event = click(button);
    handleMarkdownClick(event, at);
    await vi.advanceTimersByTimeAsync(0);
    expect(event.preventDefault).toHaveBeenCalledOnce();
    expect(at.copy).toHaveBeenCalledWith("cargo build\n");
    expect([button.textContent, button.hasAttribute("data-copied")]).toEqual(["Copied", true]);
    await vi.advanceTimersByTimeAsync(1799);
    expect(button.textContent).toBe("Copied");
    await vi.advanceTimersByTimeAsync(1);
    expect([button.textContent, button.hasAttribute("data-copied")]).toEqual(["Copy", false]);
    expect(at.report).not.toHaveBeenCalled();
  });

  it("reports a clipboard that refuses and does not claim to have copied", async () => {
    const { page, button } = block();
    const at = context(page, { copy: vi.fn(async () => false) });
    handleMarkdownClick(click(button), at);
    await vi.waitFor(() => expect(at.report).toHaveBeenCalledWith("Couldn't copy to clipboard"));
    expect(button.textContent).toBe("Copy");
  });

  it("does not touch a button that left the page while it copied", async () => {
    const { page, button } = block();
    let finish!: (copied: boolean) => void;
    const copied = new Promise<boolean>((resolve) => (finish = resolve));
    handleMarkdownClick(click(button), context(page, { copy: () => copied }));
    page.children[0].remove();
    finish(true);
    await copied;
    await Promise.resolve();
    expect(button.textContent).toBe("Copy");
  });

  it("copies nothing for an empty block", () => {
    const { page, button } = block("");
    const at = context(page);
    handleMarkdownClick(click(button), at);
    expect(at.copy).not.toHaveBeenCalled();
  });
});
