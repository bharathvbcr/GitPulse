import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { FETCH_REMOTE_IMAGE_COMMAND, resetRemoteImagesForTests } from "../net/remoteImage";
import { interfaceStore } from "../stores/interfaceStore";
import {
  findFragmentTarget,
  handleMarkdownClick,
  handleMarkdownKeydown,
  MARKDOWN_ID_PREFIX,
  prepareRenderedMarkdownFragment,
  prepareRenderedMarkdown,
  resolveMarkdownLink,
  type MarkdownClickContext,
  type MarkdownNote,
} from "./markdownLinks";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

const mockedInvoke = vi.mocked(invoke);
let blobCounter = 0;

beforeEach(() => {
  resetRemoteImagesForTests();
  interfaceStore.reset();
  mockedInvoke.mockReset();
  blobCounter = 0;
  vi.spyOn(URL, "createObjectURL").mockImplementation(() => `blob:test-md-${++blobCounter}`);
  vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
  mockedInvoke.mockImplementation(async (cmd: string) => {
    if (cmd === FETCH_REMOTE_IMAGE_COMMAND) {
      return { contentType: "image/png", dataBase64: "iVBORw0KGgo=" };
    }
    throw new Error(`unexpected command ${cmd}`);
  });
});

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
  it("loads a withheld remote picture only when it is clicked, routed through Rust into a blob: URL", async () => {
    const attrs = { src: "#", "data-withheld-src": "https://tracker.example/p.png?u=1" };
    const picture = element(attrs, ["img[data-withheld-src]"]);
    const click = event(picture);
    handleMarkdownClick(click, context());
    expect(click.preventDefault).toHaveBeenCalled();
    await vi.waitFor(() => expect(attrs.src).toMatch(/^blob:/));
    expect(mockedInvoke).toHaveBeenCalledWith(FETCH_REMOTE_IMAGE_COMMAND, {
      url: "https://tracker.example/p.png?u=1",
      kind: "markdown",
    });
    expect("data-withheld-src" in attrs).toBe(false);
    expect((attrs as Record<string, string>).referrerpolicy).toBe("no-referrer");

    // Scheme-relative would resolve against the app's own scheme: read as https.
    const relative = { src: "#", "data-withheld-src": "//cdn.example/p.png" };
    handleMarkdownClick(event(element(relative, ["img[data-withheld-src]"])), context());
    await vi.waitFor(() => expect(relative.src).toMatch(/^blob:/));
    expect(mockedInvoke).toHaveBeenCalledWith(FETCH_REMOTE_IMAGE_COMMAND, {
      url: "https://cdn.example/p.png",
      kind: "markdown",
    });

    for (const bad of ["javascript:alert(1)", "data:text/html,x", "file:///etc/passwd", "", "http://plain.example/p.png", "https://", "///x"]) {
      const held = { src: "#", "data-withheld-src": bad };
      handleMarkdownClick(event(element(held, ["img[data-withheld-src]"])), context());
      expect(held.src, bad).toBe("#");
    }

    // An https prefix is not an address: only text that parses as an https
    // URL reaches the fetch command, and it arrives as the parsed URL.
    for (const unparsable of ["https://exa mple.com/p.png", "https://[::1/p.png"]) {
      const held = { src: "#", "data-withheld-src": unparsable };
      handleMarkdownClick(event(element(held, ["img[data-withheld-src]"])), context());
      expect(held.src, unparsable).toBe("#");
    }
    const spaced = { src: "#", "data-withheld-src": "https://cdn.example/a picture.png" };
    handleMarkdownClick(event(element(spaced, ["img[data-withheld-src]"])), context());
    await vi.waitFor(() => expect(spaced.src).toMatch(/^blob:/));
    expect(mockedInvoke).toHaveBeenCalledWith(FETCH_REMOTE_IMAGE_COMMAND, {
      url: "https://cdn.example/a%20picture.png",
      kind: "markdown",
    });
  });

  it("refuses withheld remote pictures when offlineMode is enabled and reports why", () => {
    interfaceStore.setOfflineMode(true);
    const attrs = { src: "#", "data-withheld-src": "https://cdn.example/offline.png" };
    const ctx = context();
    handleMarkdownClick(event(element(attrs, ["img[data-withheld-src]"])), ctx);
    expect(attrs.src).toBe("#");
    expect(attrs["data-withheld-src"]).toBe("https://cdn.example/offline.png");
    expect(mockedInvoke).not.toHaveBeenCalled();
    expect(ctx.report).toHaveBeenCalledWith(expect.stringContaining("offline mode"));
  });

  it("loads a withheld picture from the keyboard with Enter or Space, and ignores other keys", async () => {
    for (const key of ["Enter", " "]) {
      const attrs = { src: "#", "data-withheld-src": `https://cdn.example/p-${key.trim() || "space"}.png`, role: "button", tabindex: "0" };
      const press = { key, target: element(attrs, ["img[data-withheld-src]"]), preventDefault: vi.fn() };
      handleMarkdownKeydown(press as unknown as KeyboardEvent);
      expect(press.preventDefault, key).toHaveBeenCalled();
      await vi.waitFor(() => expect(attrs.src, key).toMatch(/^blob:/));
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

  it("avoids wrapping pre blocks inside rendered mermaid-diagram figures as plain code frames", () => {
    const source = readFileSync(join(dirname(fileURLToPath(import.meta.url)), "markdownLinks.ts"), "utf8");
    expect(source).toContain('block.closest("figure.mermaid-diagram")');
  });
});

describe("prepareRenderedMarkdown code frames", () => {
  it("populates data-language even when <code> contains highlighted <span> children", () => {
    const attrs = new Map<string, string>();
    const created: { tag: string; className: string; attrs: Map<string, string>; children: unknown[] }[] = [];
    const codeEl = {
      className: "language-typescript",
      innerHTML: '<span class="hl-keyword">const</span> x = <span class="hl-number">1</span>;',
    };
    const preEl = {
      parentElement: null,
      parentNode: {
        insertBefore: vi.fn(),
      },
      querySelector: (selector: string) => (selector === "code" ? codeEl : null),
    };
    const fakeDoc = {
      createElement: (tag: string) => {
        if (tag === "template") {
          return {
            _html: "",
            set innerHTML(value: string) {
              this._html = value;
            },
            get innerHTML() {
              const frame = created.find((el) => el.tag === "div");
              const lang = frame?.attrs.get("data-language");
              return lang ? `<div class="${frame?.className}" data-language="${lang}"><pre><code class="${codeEl.className}">${codeEl.innerHTML}</code></pre></div>` : this._html;
            },
            content: {
              ownerDocument: null as unknown,
              querySelectorAll: (selector: string) => (selector === "pre" ? [preEl] : []),
            },
          };
        }
        const el = {
          tag,
          className: "",
          textContent: "",
          attrs: tag === "div" ? attrs : new Map<string, string>(),
          children: [] as unknown[],
          setAttribute(name: string, value: string) {
            this.attrs.set(name, value);
          },
          append(...nodes: unknown[]) {
            this.children.push(...nodes);
          },
        };
        created.push(el);
        return el;
      },
    };
    const template = fakeDoc.createElement("template") as { content: { ownerDocument: unknown } };
    const docWithOwner = {
      createElement: (tag: string) => {
        const el = fakeDoc.createElement(tag);
        if (tag === "template") {
          (el as typeof template).content.ownerDocument = fakeDoc;
        }
        return el;
      },
    } as unknown as Document;

    const prepared = prepareRenderedMarkdown(
      '<pre><code class="language-typescript"><span class="hl-keyword">const</span> x = <span class="hl-number">1</span>;</code></pre>',
      note,
      docWithOwner,
    );
    expect(attrs.get("data-language")).toBe("typescript");
    expect(prepared).toContain('data-language="typescript"');
    expect(prepared).toContain('<span class="hl-keyword">const</span>');
  });
});

describe("prepareRenderedMarkdownFragment", () => {
  it("returns an empty DocumentFragment for empty html without creating a template", () => {
    const emptyFragment = { nodeType: 11 } as unknown as DocumentFragment;
    const createElement = vi.fn();
    const doc = {
      createDocumentFragment: vi.fn(() => emptyFragment),
      createElement,
    } as unknown as Document;

    const result = prepareRenderedMarkdownFragment("", note, doc);
    expect(result).toBe(emptyFragment);
    expect(createElement).not.toHaveBeenCalled();
  });

  it("returns template.content directly without reading template.innerHTML", () => {
    const innerHTMLGetter = vi.fn(() => {
      throw new Error("prepareRenderedMarkdownFragment must not serialize template.innerHTML");
    });
    const heading = { id: "intro" };
    const anchorAttrs: Record<string, string> = { href: "https://example.com" };
    const anchor = {
      hasAttribute: (name: string) => name in anchorAttrs,
      getAttribute: (name: string) => anchorAttrs[name] ?? null,
      setAttribute: (name: string, value: string) => {
        anchorAttrs[name] = value;
      },
    };
    const content = {
      ownerDocument: {} as Document,
      querySelectorAll(selector: string) {
        if (selector === "[id]") return [heading];
        if (selector === "a[href]") return [anchor];
        return [];
      },
    } as unknown as DocumentFragment;

    const template = { content };
    Object.defineProperty(template, "innerHTML", {
      get: innerHTMLGetter,
      set: vi.fn(),
    });
    const doc = {
      createElement: vi.fn(() => template),
    } as unknown as Document;

    const fragment = prepareRenderedMarkdownFragment('<h1 id="intro">Hi</h1><a href="https://example.com">link</a>', note, doc);
    expect(fragment).toBe(content);
    expect(innerHTMLGetter).not.toHaveBeenCalled();
    expect(heading.id).toBe(`${MARKDOWN_ID_PREFIX}intro`);
    expect(anchorAttrs.title).toBe("Open https://example.com in your browser");
  });
});
