import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  findFragmentTarget,
  handleMarkdownClick,
  handleMarkdownKeydown,
  MARKDOWN_ID_PREFIX,
  prepareRenderedMarkdown,
  resolveMarkdownLink,
  type MarkdownClickContext,
  type MarkdownNote,
} from "./markdownLinks";

const note: MarkdownNote = { repoPath: "/work/repo", path: "docs/guide/README.md" };

describe("resolveMarkdownLink", () => {
  it("jumps within the note for a fragment, decoded", () => {
    expect(resolveMarkdownLink("#tables", note)).toEqual({ kind: "fragment", id: "tables" });
    expect(resolveMarkdownLink("#caf%C3%A9", note)).toEqual({ kind: "fragment", id: "café" });
    expect(resolveMarkdownLink("#1", null)).toEqual({ kind: "fragment", id: "1" });
  });

  it("refuses the bare # the renderer leaves where it refused a destination", () => {
    // `[x](javascript:alert(1))` renders as `href="#"`: a jump to the top
    // would read as the link having worked.
    expect(resolveMarkdownLink("#", note).kind).toBe("refused");
    expect(resolveMarkdownLink("", note).kind).toBe("refused");
    expect(resolveMarkdownLink("   ", note).kind).toBe("refused");
  });

  it("hands http, https and mailto to the OS, and nothing else", () => {
    expect(resolveMarkdownLink("https://example.com/a?b=1#c", note)).toEqual({
      kind: "external",
      url: "https://example.com/a?b=1#c",
    });
    expect(resolveMarkdownLink("http://example.com", null).kind).toBe("external");
    expect(resolveMarkdownLink("mailto:someone@example.com", null).kind).toBe("external");
    for (const href of [
      "javascript:alert(1)",
      "JaVaScRiPt:alert(1)",
      "data:text/html,<script>alert(1)</script>",
      "file:///etc/passwd",
      "vbscript:x",
      "tauri://localhost/index.html",
      "ftp://example.com",
      "//evil.example/x",
      "\\\\server\\share",
      "C:/Windows/system.ini",
    ]) {
      expect(resolveMarkdownLink(href, note).kind, href).toBe("refused");
    }
  });

  it("resolves relative paths against the note's folder, and /paths against the repository", () => {
    expect(resolveMarkdownLink("setup.md", note)).toEqual({ kind: "file", path: "docs/guide/setup.md", fragment: null });
    expect(resolveMarkdownLink("./setup.md#install", note)).toEqual({
      kind: "file",
      path: "docs/guide/setup.md",
      fragment: "install",
    });
    expect(resolveMarkdownLink("../api.md", note)).toEqual({ kind: "file", path: "docs/api.md", fragment: null });
    expect(resolveMarkdownLink("/README.md", note)).toEqual({ kind: "file", path: "README.md", fragment: null });
    expect(resolveMarkdownLink("Wiki%20Link.md", note)).toEqual({
      kind: "file",
      path: "docs/guide/Wiki Link.md",
      fragment: null,
    });
    expect(resolveMarkdownLink("a.md?plain=1#L3", note)).toEqual({ kind: "file", path: "docs/guide/a.md", fragment: "L3" });
    const atRoot = { repoPath: "/work/repo", path: "README.md" };
    expect(resolveMarkdownLink("docs/a.md", atRoot)).toEqual({ kind: "file", path: "docs/a.md", fragment: null });
  });

  it("refuses a path that climbs out of the repository, however it is spelled", () => {
    for (const href of [
      "../../../outside.md",
      "/../outside.md",
      "%2E%2E/%2E%2E/%2E%2E/outside.md",
      "..%2F..%2F..%2Foutside.md",
      "../../../../../../etc/passwd",
    ]) {
      expect(resolveMarkdownLink(href, note).kind, href).toBe("refused");
    }
  });

  it("refuses folders, malformed escapes, NULs and over-long links", () => {
    expect(resolveMarkdownLink("docs/", note).kind).toBe("refused");
    expect(resolveMarkdownLink("%E0%A4%A.md", note).kind).toBe("refused");
    expect(resolveMarkdownLink("a%00.md", note).kind).toBe("refused");
    expect(resolveMarkdownLink(`https://example.com/${"a".repeat(5000)}`, note).kind).toBe("refused");
    expect(resolveMarkdownLink(`${"a/".repeat(3000)}x.md`, note).kind).toBe("refused");
  });

  it("refuses relative links when the text is not a file", () => {
    expect(resolveMarkdownLink("setup.md", null).kind).toBe("refused");
    expect(resolveMarkdownLink("?x#install", note)).toEqual({ kind: "fragment", id: "install" });
  });

  it("says why every refusal happened", () => {
    for (const href of ["#", "javascript:x", "../../../x", "docs/", "a%00", "x.md"]) {
      const action = resolveMarkdownLink(href, href === "x.md" ? null : note);
      expect(action.kind).toBe("refused");
      if (action.kind === "refused") expect(action.reason.length, href).toBeGreaterThan(10);
    }
  });
});

/** The slice of `Element` the delegate reads, without a DOM. */
function element(attrs: Record<string, string>, matches: string[] = []) {
  return {
    id: attrs.id ?? "",
    getAttribute: (name: string) => attrs[name] ?? null,
    setAttribute: (name: string, value: string) => void (attrs[name] = value),
    removeAttribute: (name: string) => void delete attrs[name],
    closest(selector: string) {
      return matches.includes(selector) ? this : null;
    },
    scrollIntoView: vi.fn(),
  };
}

function container(children: ReturnType<typeof element>[]) {
  return { querySelectorAll: () => children } as unknown as ParentNode;
}

function event(target: unknown) {
  return { target, preventDefault: vi.fn() } as unknown as MouseEvent & { preventDefault: ReturnType<typeof vi.fn> };
}

function context(overrides: Partial<MarkdownClickContext> = {}): MarkdownClickContext {
  return {
    container: container([]),
    note,
    openExternal: vi.fn(async () => {}),
    openFile: vi.fn(),
    copy: vi.fn(async () => true),
    report: vi.fn(),
    ...overrides,
  };
}

describe("handleMarkdownClick", () => {
  it("loads a withheld remote picture only when it is clicked, and only for network addresses", () => {
    const attrs = { src: "#", "data-withheld-src": "https://tracker.example/p.png?u=1" };
    const picture = element(attrs, ["img[data-withheld-src]"]);
    const click = event(picture);
    handleMarkdownClick(click, context());
    expect(click.preventDefault).toHaveBeenCalled();
    expect(attrs.src).toBe("https://tracker.example/p.png?u=1");
    expect("data-withheld-src" in attrs).toBe(false);
    expect((attrs as Record<string, string>).referrerpolicy).toBe("no-referrer");

    // Scheme-relative would resolve against the app's own scheme: read as https.
    const relative = { src: "#", "data-withheld-src": "//cdn.example/p.png" };
    handleMarkdownClick(event(element(relative, ["img[data-withheld-src]"])), context());
    expect(relative.src).toBe("https://cdn.example/p.png");

    for (const bad of ["javascript:alert(1)", "data:text/html,x", "file:///etc/passwd", "", "http://plain.example/p.png", "https://", "///x"]) {
      const held = { src: "#", "data-withheld-src": bad };
      handleMarkdownClick(event(element(held, ["img[data-withheld-src]"])), context());
      expect(held.src, bad).toBe("#");
    }

    // An https prefix is not an address: only text that parses as an https
    // URL reaches `src`, and it arrives as the parsed URL, not the raw text.
    for (const unparsable of ["https://exa mple.com/p.png", "https://[::1/p.png"]) {
      const held = { src: "#", "data-withheld-src": unparsable };
      handleMarkdownClick(event(element(held, ["img[data-withheld-src]"])), context());
      expect(held.src, unparsable).toBe("#");
    }
    const spaced = { src: "#", "data-withheld-src": "https://cdn.example/a picture.png" };
    handleMarkdownClick(event(element(spaced, ["img[data-withheld-src]"])), context());
    expect(spaced.src).toBe("https://cdn.example/a%20picture.png");
  });

  it("loads a withheld picture from the keyboard with Enter or Space, and ignores other keys", () => {
    for (const key of ["Enter", " "]) {
      const attrs = { src: "#", "data-withheld-src": "https://cdn.example/p.png", role: "button", tabindex: "0" };
      const press = { key, target: element(attrs, ["img[data-withheld-src]"]), preventDefault: vi.fn() };
      handleMarkdownKeydown(press as unknown as KeyboardEvent);
      expect(press.preventDefault, key).toHaveBeenCalled();
      expect(attrs.src, key).toBe("https://cdn.example/p.png");
      expect("tabindex" in attrs, key).toBe(false);
    }
    const attrs = { src: "#", "data-withheld-src": "https://cdn.example/p.png" };
    const press = { key: "a", target: element(attrs, ["img[data-withheld-src]"]), preventDefault: vi.fn() };
    handleMarkdownKeydown(press as unknown as KeyboardEvent);
    expect(press.preventDefault).not.toHaveBeenCalled();
    expect(attrs.src).toBe("#");
  });

  it("never lets the webview follow a link, whatever the link is", () => {
    for (const href of ["https://example.com", "#x", "a.md", "javascript:x", "#", "../../../x"]) {
      const click = event(element({ href }, ["a[href]"]));
      handleMarkdownClick(click, context());
      expect(click.preventDefault, href).toHaveBeenCalled();
    }
  });

  it("opens external links through the OS opener and reports a failure", async () => {
    const failing = context({ openExternal: vi.fn(async () => Promise.reject(new Error("denied"))) });
    handleMarkdownClick(event(element({ href: "https://example.com" }, ["a[href]"])), failing);
    expect(failing.openExternal).toHaveBeenCalledWith("https://example.com");
    await vi.waitFor(() => expect(failing.report).toHaveBeenCalledWith(expect.stringContaining("denied")));
  });

  it("scrolls to a fragment inside this note only, by its prefixed id", () => {
    const heading = element({ id: `${MARKDOWN_ID_PREFIX}tables` });
    const ctx = context({ container: container([element({ id: "tables" }), heading]) });
    handleMarkdownClick(event(element({ href: "#tables" }, ["a[href]"])), ctx);
    expect(heading.scrollIntoView).toHaveBeenCalled();
    expect(ctx.report).not.toHaveBeenCalled();
  });

  it("reports a fragment the note does not have", () => {
    const ctx = context();
    handleMarkdownClick(event(element({ href: "#nowhere" }, ["a[href]"])), ctx);
    expect(ctx.report).toHaveBeenCalledWith(expect.stringContaining("nowhere"));
  });

  it("opens repository files and reports refusals", () => {
    const ctx = context();
    handleMarkdownClick(event(element({ href: "../api.md#x" }, ["a[href]"])), ctx);
    expect(ctx.openFile).toHaveBeenCalledWith("docs/api.md", "x");
    handleMarkdownClick(event(element({ href: "javascript:x" }, ["a[href]"])), ctx);
    expect(ctx.report).toHaveBeenCalledWith(expect.stringContaining("Waylode opens"));
    expect(ctx.openExternal).not.toHaveBeenCalled();
  });

  it("leaves clicks that are not on a link alone", () => {
    const click = event(element({}, []));
    handleMarkdownClick(click, context());
    expect(click.preventDefault).not.toHaveBeenCalled();
    const textNode = event({});
    handleMarkdownClick(textNode, context());
    expect(textNode.preventDefault).not.toHaveBeenCalled();
  });
});

describe("findFragmentTarget", () => {
  it("matches ids exactly, including ones no CSS selector accepts unescaped", () => {
    const footnote = element({ id: `${MARKDOWN_ID_PREFIX}1` });
    const odd = element({ id: `${MARKDOWN_ID_PREFIX}a"b]c` });
    const root = container([footnote, odd]);
    expect(findFragmentTarget(root, "1")).toBe(footnote);
    expect(findFragmentTarget(root, 'a"b]c')).toBe(odd);
    expect(findFragmentTarget(root, "a")).toBeNull();
  });
});

describe("footnote ids", () => {
  // The DOM pass runs in a browser, not under this node runner: harness/markdown.html
  // checks the real page (a heading "Note" beside `[^note]` shares no id and the
  // footnote link lands on its definition). Here: the pass exists and runs
  // before the document-wide id prefix, which would otherwise hide the clash.
  it("namespaces footnote definitions ahead of the id prefix", () => {
    const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "markdownLinks.ts"), "utf8");
    expect(source.indexOf("namespaceFootnotes(root);")).toBeGreaterThan(-1);
    expect(source.indexOf("namespaceFootnotes(root);")).toBeLessThan(
      source.indexOf("element.id = `${MARKDOWN_ID_PREFIX}${element.id}`"),
    );
  });
});

/**
 * Minimal inert-DOM harness for exercising `prepareRenderedMarkdown` under
 * Vitest's Node environment without pulling in a full DOM dependency.
 */
class MiniElement {
  readonly kind = "element" as const;
  tag: string;
  attrs: Record<string, string>;
  children: Array<MiniElement | MiniText> = [];
  parent: MiniElement | null = null;
  ownerDocument: Document;

  constructor(tag: string, attrs: Record<string, string>, ownerDocument: Document) {
    this.tag = tag.toLowerCase();
    this.attrs = { ...attrs };
    this.ownerDocument = ownerDocument;
  }

  get id(): string {
    return this.attrs.id ?? "";
  }
  set id(value: string) {
    this.attrs.id = value;
  }

  getAttribute(name: string): string | null {
    return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
  }

  setAttribute(name: string, value: string): void {
    this.attrs[name] = value;
  }

  hasAttribute(name: string): boolean {
    return Object.prototype.hasOwnProperty.call(this.attrs, name);
  }

  appendChild(child: MiniElement | MiniText): void {
    child.parent = this;
    this.children.push(child);
  }

  remove(): void {
    if (!this.parent) return;
    this.parent.children = this.parent.children.filter((c) => c !== this);
    this.parent = null;
  }

  matches(selector: string): boolean {
    return selector.split(",").some((part) => {
      const s = part.trim();
      if (s === 'input[type="checkbox"]') return this.tag === "input" && this.attrs.type === "checkbox";
      if (s === "[id]") return this.hasAttribute("id");
      if (s === ".footnote-definition[id]") {
        return this.hasAttribute("id") && (this.attrs.class ?? "").split(/\s+/).includes("footnote-definition");
      }
      if (s === 'a[href^="#"]') return this.tag === "a" && (this.attrs.href ?? "").startsWith("#");
      if (s === "a[href]") return this.tag === "a" && this.hasAttribute("href");
      return this.tag === s;
    });
  }

  closest(selector: string): MiniElement | null {
    let cur: MiniElement | null = this;
    while (cur) {
      if (cur.matches(selector)) return cur;
      cur = cur.parent;
    }
    return null;
  }

  querySelectorAll(selector: string): MiniElement[] {
    const out: MiniElement[] = [];
    const walk = (node: MiniElement) => {
      for (const child of node.children) {
        if (child instanceof MiniElement) {
          if (child.matches(selector)) out.push(child);
          walk(child);
        }
      }
    };
    walk(this);
    return out;
  }

  cloneNode(deep = false): MiniElement {
    const copy = new MiniElement(this.tag, this.attrs, this.ownerDocument);
    if (deep) {
      for (const child of this.children) {
        if (child instanceof MiniElement) copy.appendChild(child.cloneNode(true));
        else copy.appendChild(new MiniText(child.text));
      }
    }
    return copy;
  }

  get textContent(): string {
    return this.children.map((c) => (c instanceof MiniElement ? c.textContent : c.text)).join("");
  }

  serialize(): string {
    const attrStr = Object.entries(this.attrs)
      .map(([k, v]) => ` ${k}="${v.replace(/&/g, "&amp;").replace(/"/g, "&quot;")}"`)
      .join("");
    if (this.tag === "input") return `<input${attrStr}>`;
    const inner = this.children.map((c) => (c instanceof MiniElement ? c.serialize() : c.text)).join("");
    return `<${this.tag}${attrStr}>${inner}</${this.tag}>`;
  }
}

class MiniText {
  readonly kind = "text" as const;
  text: string;
  parent: MiniElement | null = null;
  constructor(text: string) {
    this.text = text;
  }
}

function parseMiniHtml(html: string, doc: Document): MiniElement {
  const root = new MiniElement("#fragment", {}, doc);
  const stack: MiniElement[] = [root];
  const tokenRe = /<(\/?)([a-zA-Z0-9-]+)([^>]*?)(\/?)>|([^<]+)/g;
  let match: RegExpExecArray | null;
  while ((match = tokenRe.exec(html)) !== null) {
    const [, closing, rawTag, rawAttrs, selfClosing, text] = match;
    const parent = stack[stack.length - 1];
    if (text !== undefined) {
      parent.appendChild(new MiniText(text));
      continue;
    }
    const tag = rawTag.toLowerCase();
    if (closing) {
      while (stack.length > 1 && stack[stack.length - 1].tag !== tag) stack.pop();
      if (stack.length > 1) stack.pop();
      continue;
    }
    const attrs: Record<string, string> = {};
    const attrRe = /([a-zA-Z0-9:-]+)(?:\s*=\s*"([^"]*)")?/g;
    let attrMatch: RegExpExecArray | null;
    while ((attrMatch = attrRe.exec(rawAttrs)) !== null) {
      const val = (attrMatch[2] ?? "").replace(/&quot;/g, '"').replace(/&amp;/g, "&");
      attrs[attrMatch[1]] = val;
    }
    const el = new MiniElement(tag, attrs, doc);
    parent.appendChild(el);
    if (!selfClosing && tag !== "input") stack.push(el);
  }
  return root;
}

function createMiniDocument(): Document {
  const doc = {
    createElement(tag: string) {
      if (tag === "template") {
        let content = new MiniElement("#fragment", {}, doc as unknown as Document);
        return {
          get content() {
            return content;
          },
          get innerHTML() {
            return content.children.map((c) => (c instanceof MiniElement ? c.serialize() : c.text)).join("");
          },
          set innerHTML(html: string) {
            content = parseMiniHtml(html, doc as unknown as Document);
          },
        };
      }
      return new MiniElement(tag, {}, doc as unknown as Document);
    },
  };
  return doc as unknown as Document;
}

describe("prepareRenderedMarkdown task checkbox labeling", () => {
  it("labels standard GFM task checkboxes from their list item text while keeping direct-child DOM", () => {
    const doc = createMiniDocument();
    const html =
      '<ul><li><input disabled="" type="checkbox" checked=""/> Ship release notes</li>' +
      '<li><input disabled="" type="checkbox"/> Run   axe-core\n  audit</li></ul>';
    const out = prepareRenderedMarkdown(html, note, doc);
    expect(out).toContain('<li><input disabled="" type="checkbox" checked="" aria-label="Ship release notes"> Ship release notes</li>');
    expect(out).toContain('<li><input disabled="" type="checkbox" aria-label="Run axe-core audit"> Run   axe-core\n  audit</li>');
  });

  it("labels Obsidian custom data-task checkboxes from their task text", () => {
    const doc = createMiniDocument();
    const html =
      '<ul><li><input disabled="" type="checkbox" checked="" data-task="/"/>\nIn progress task</li>' +
      '<li><input disabled="" type="checkbox" checked="" data-task="?"/>\nNeeds review</li></ul>';
    const out = prepareRenderedMarkdown(html, note, doc);
    expect(out).toContain('data-task="/" aria-label="In progress task"');
    expect(out).toContain('data-task="?" aria-label="Needs review"');
  });

  it("excludes nested ul and ol sublist text when labeling parent task items", () => {
    const doc = createMiniDocument();
    const html =
      '<ul><li><input disabled="" type="checkbox"/> Parent task' +
      '<ul><li><input disabled="" type="checkbox" checked=""/> Nested unordered child</li></ul>' +
      '<ol><li>Nested ordered step</li></ol></li></ul>';
    const out = prepareRenderedMarkdown(html, note, doc);
    expect(out).toContain('<input disabled="" type="checkbox" aria-label="Parent task"> Parent task');
    expect(out).toContain('<input disabled="" type="checkbox" checked="" aria-label="Nested unordered child"> Nested unordered child');
  });

  it("falls back to status-aware labels for empty task items and standalone checkboxes", () => {
    const doc = createMiniDocument();
    const html =
      '<ul><li><input disabled="" type="checkbox"/></li>' +
      '<li><input disabled="" type="checkbox" checked="" data-task="/"/>   </li></ul>' +
      '<p><input disabled="" type="checkbox"/> Loose paragraph task</p>' +
      '<div><input disabled="" type="checkbox"/></div>';
    const out = prepareRenderedMarkdown(html, note, doc);
    expect(out).toContain('<li><input disabled="" type="checkbox" aria-label="Task item"></li>');
    expect(out).toContain('<li><input disabled="" type="checkbox" checked="" data-task="/" aria-label="Task item (/)">   </li>');
    expect(out).toContain('<p><input disabled="" type="checkbox" aria-label="Loose paragraph task"> Loose paragraph task</p>');
    expect(out).toContain('<div><input disabled="" type="checkbox" aria-label="Task item"></div>');
  });

  it("preserves existing aria-label, aria-labelledby, and ancestor label associations", () => {
    const doc = createMiniDocument();
    const html =
      '<ul><li><input type="checkbox" aria-label="Explicit label"/> Ignored text</li>' +
      '<li><input type="checkbox" aria-labelledby="t1"/> Ignored text</li>' +
      '<li><label><input type="checkbox"/> Wrapped task</label></li></ul>';
    const out = prepareRenderedMarkdown(html, note, doc);
    expect(out).toContain('<input type="checkbox" aria-label="Explicit label">');
    expect(out).toContain('<input type="checkbox" aria-labelledby="t1">');
    expect(out).toContain('<label><input type="checkbox"> Wrapped task</label>');
  });

  it("is strictly idempotent across repeated invocations", () => {
    const doc = createMiniDocument();
    const html =
      '<ul><li><input disabled="" type="checkbox" checked=""/> Ship release notes' +
      '<ul><li><input disabled="" type="checkbox" data-task="!"/> Urgent subtask</li></ul></li>' +
      '<li><input disabled="" type="checkbox" data-task="-"/></li></ul>';
    const first = prepareRenderedMarkdown(html, note, doc);
    const second = prepareRenderedMarkdown(first, note, doc);
    expect(second).toBe(first);
  });
});
