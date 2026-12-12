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

  it("loads a withheld remote audio or video card on click, and refuses unsafe URLs or kinds", () => {
    const WITHHELD_MEDIA = ".gp-md-withheld-media";
    const makeCard = (attrs: Record<string, string>) => {
      let replacedWith: { tagName: string; className: string; attrs: Record<string, string> } | null = null;
      const card = {
        ...element(attrs, [WITHHELD_MEDIA]),
        ownerDocument: {
          createElement(tag: string) {
            const createdAttrs: Record<string, string> = {};
            return {
              tagName: tag.toUpperCase(),
              className: "",
              attrs: createdAttrs,
              setAttribute(name: string, value: string) {
                createdAttrs[name] = value;
              },
            };
          },
        },
        replaceWith(node: { tagName: string; className: string; attrs: Record<string, string> }) {
          replacedWith = node;
        },
      };
      return { card, getReplacement: () => replacedWith };
    };

    const audio = makeCard({
      "data-withheld-media-src": "https://cdn.example/clip.mp3?t=1",
      "data-media-kind": "audio",
    });
    const audioClick = event(audio.card);
    handleMarkdownClick(audioClick, context());
    expect(audioClick.preventDefault).toHaveBeenCalled();
    expect(audio.getReplacement()).toMatchObject({
      tagName: "AUDIO",
      className: "media-embed",
      attrs: {
        controls: "",
        referrerpolicy: "no-referrer",
        src: "https://cdn.example/clip.mp3?t=1",
      },
    });
    expect("playsinline" in (audio.getReplacement()?.attrs ?? {})).toBe(false);

    // Global offline mode withholds remote media exactly as it does pictures.
    interfaceStore.setOfflineMode(true);
    const offline = makeCard({
      "data-withheld-media-src": "https://cdn.example/offline.mp3",
      "data-media-kind": "audio",
    });
    const offlineCtx = context();
    handleMarkdownClick(event(offline.card), offlineCtx);
    expect(offline.getReplacement()).toBeNull();
    expect(offlineCtx.report).toHaveBeenCalledWith(expect.stringContaining("offline mode"));
    interfaceStore.setOfflineMode(false);

    const video = makeCard({
      "data-withheld-media-src": "//cdn.example/my clip.mp4",
      "data-media-kind": "video",
    });
    handleMarkdownClick(event(video.card), context());
    expect(video.getReplacement()).toMatchObject({
      tagName: "VIDEO",
      className: "media-embed",
      attrs: {
        controls: "",
        playsinline: "",
        referrerpolicy: "no-referrer",
        src: "https://cdn.example/my%20clip.mp4",
      },
    });

    for (const bad of [
      "javascript:alert(1)",
      "data:video/mp4,x",
      "file:///etc/passwd",
      "http://plain.example/clip.mp4",
      "./local.mp4",
      "",
      "https://",
      "https://exa mple.com/clip.mp4",
    ]) {
      const held = makeCard({ "data-withheld-media-src": bad, "data-media-kind": "video" });
      handleMarkdownClick(event(held.card), context());
      expect(held.getReplacement(), bad).toBeNull();
    }

    for (const badKind of ["script", "iframe", "img", ""]) {
      const held = makeCard({
        "data-withheld-media-src": "https://cdn.example/clip.mp4",
        "data-media-kind": badKind,
      });
      handleMarkdownClick(event(held.card), context());
      expect(held.getReplacement(), badKind).toBeNull();
    }
  });

  it("loads a withheld media card from the keyboard with Enter or Space, and ignores other keys", () => {
    const WITHHELD_MEDIA = ".gp-md-withheld-media";
    const makeCard = (kind: "audio" | "video") => {
      let replacedWith: { tagName: string; className: string; attrs: Record<string, string> } | null = null;
      const card = {
        ...element(
          { "data-withheld-media-src": `https://cdn.example/demo.${kind === "video" ? "mp4" : "mp3"}`, "data-media-kind": kind },
          [WITHHELD_MEDIA],
        ),
        ownerDocument: {
          createElement(tag: string) {
            const createdAttrs: Record<string, string> = {};
            return {
              tagName: tag.toUpperCase(),
              className: "",
              attrs: createdAttrs,
              setAttribute(name: string, value: string) {
                createdAttrs[name] = value;
              },
            };
          },
        },
        replaceWith(node: { tagName: string; className: string; attrs: Record<string, string> }) {
          replacedWith = node;
        },
      };
      return { card, getReplacement: () => replacedWith };
    };

    for (const [key, kind] of [
      ["Enter", "audio"],
      [" ", "video"],
    ] as const) {
      const { card, getReplacement } = makeCard(kind);
      const press = { key, target: card, preventDefault: vi.fn() };
      handleMarkdownKeydown(press as unknown as KeyboardEvent);
      expect(press.preventDefault, key).toHaveBeenCalled();
      expect(getReplacement()?.tagName, key).toBe(kind.toUpperCase());
      expect(getReplacement()?.attrs.referrerpolicy, key).toBe("no-referrer");
    }

    const { card, getReplacement } = makeCard("video");
    const press = { key: "a", target: card, preventDefault: vi.fn() };
    handleMarkdownKeydown(press as unknown as KeyboardEvent);
    expect(press.preventDefault).not.toHaveBeenCalled();
    expect(getReplacement()).toBeNull();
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
      // Not inside a Mermaid figure, which is the one frame the pass skips.
      closest: () => null,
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
              // The string form serialises the prepared fragment through a
              // second template; this fake reads the result from `created`.
              append: () => {},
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

/** Minimal inert DOM tree for exercising `prepareRenderedMarkdown` in Node. */
function createFakeDocument(): Document {
  class FakeElement {
    readonly tagName: string;
    readonly attrs = new Map<string, string>();
    readonly children: FakeElement[] = [];
    parentNode: FakeElement | null = null;
    textContent = "";
    readonly ownerDocument: Document;

    constructor(tag: string, ownerDocument: Document) {
      this.tagName = tag.toUpperCase();
      this.ownerDocument = ownerDocument;
    }

    get id(): string {
      return this.attrs.get("id") ?? "";
    }
    set id(value: string) {
      this.attrs.set("id", value);
    }

    get className(): string {
      return this.attrs.get("class") ?? "";
    }
    set className(value: string) {
      this.attrs.set("class", value);
    }

    get parentElement(): FakeElement | null {
      return this.parentNode;
    }

    get classList() {
      return {
        contains: (name: string) => this.className.split(/\s+/).includes(name),
        add: (name: string) => {
          const parts = new Set(this.className.split(/\s+/).filter(Boolean));
          parts.add(name);
          this.className = [...parts].join(" ");
        },
      };
    }

    getAttribute(name: string): string | null {
      return this.attrs.get(name) ?? null;
    }
    setAttribute(name: string, value: string): void {
      this.attrs.set(name, value);
    }
    removeAttribute(name: string): void {
      this.attrs.delete(name);
    }
    hasAttribute(name: string): boolean {
      return this.attrs.has(name);
    }

    append(...nodes: FakeElement[]): void {
      for (const node of nodes) {
        if (node.tagName === "#FRAGMENT") {
          // Appending a fragment moves its children, as the DOM does.
          this.append(...node.children.slice());
          continue;
        }
        node.remove();
        node.parentNode = this;
        this.children.push(node);
      }
    }

    insertBefore(node: FakeElement, ref: FakeElement | null): void {
      node.remove();
      node.parentNode = this;
      const idx = ref ? this.children.indexOf(ref) : -1;
      if (idx < 0) this.children.push(node);
      else this.children.splice(idx, 0, node);
    }

    remove(): void {
      if (!this.parentNode) return;
      const idx = this.parentNode.children.indexOf(this);
      if (idx >= 0) this.parentNode.children.splice(idx, 1);
      this.parentNode = null;
    }

    replaceWith(node: FakeElement): void {
      if (!this.parentNode) return;
      const parent = this.parentNode;
      const idx = parent.children.indexOf(this);
      if (idx < 0) return;
      node.remove();
      node.parentNode = parent;
      parent.children[idx] = node;
      this.parentNode = null;
    }

    private matchesSimple(sel: string): boolean {
      const s = sel.trim();
      if (s === "[id]") return this.attrs.has("id");
      if (s === ".footnote-definition[id]") return this.classList.contains("footnote-definition") && this.attrs.has("id");
      if (s === 'a[href^="#"]') return this.tagName === "A" && (this.getAttribute("href") ?? "").startsWith("#");
      if (s === "a[href]") return this.tagName === "A" && this.attrs.has("href");
      if (s === "source[src]") return this.tagName === "SOURCE" && this.attrs.has("src");
      return this.tagName === s.toUpperCase();
    }

    querySelectorAll(selector: string): FakeElement[] {
      const parts = selector.split(",");
      const found: FakeElement[] = [];
      const walk = (node: FakeElement) => {
        for (const child of node.children) {
          if (parts.some((p) => child.matchesSimple(p))) found.push(child);
          walk(child);
        }
      };
      walk(this);
      return found;
    }

    querySelector(selector: string): FakeElement | null {
      return this.querySelectorAll(selector)[0] ?? null;
    }

    serialize(): string {
      const tag = this.tagName.toLowerCase();
      const attrStr = [...this.attrs.entries()]
        .map(([k, v]) => ` ${k}="${v.replace(/&/g, "&amp;").replace(/"/g, "&quot;")}"`)
        .join("");
      const inner = this.children.length > 0 ? this.children.map((c) => c.serialize()).join("") : this.textContent;
      if (tag === "img" || tag === "source" || tag === "track") return `<${tag}${attrStr}>`;
      return `<${tag}${attrStr}>${inner}</${tag}>`;
    }
  }

  function parseHtml(html: string, owner: Document): FakeElement {
    const root = new FakeElement("#fragment", owner);
    const stack: FakeElement[] = [root];
    const voidTags = new Set(["img", "source", "track", "br", "hr"]);
    const tokenRe = /<\/([a-zA-Z0-9-]+)>|<([a-zA-Z0-9-]+)([^>]*)>|([^<]+)/g;
    let match: RegExpExecArray | null;
    while ((match = tokenRe.exec(html)) !== null) {
      if (match[1]) {
        const closing = match[1].toUpperCase();
        while (stack.length > 1 && stack[stack.length - 1].tagName !== closing) stack.pop();
        if (stack.length > 1) stack.pop();
      } else if (match[2]) {
        const tag = match[2].toLowerCase();
        const el = new FakeElement(tag, owner);
        const attrRe = /([a-zA-Z0-9_-]+)(?:="([^"]*)")?/g;
        let attr: RegExpExecArray | null;
        while ((attr = attrRe.exec(match[3] ?? "")) !== null) {
          el.setAttribute(attr[1], (attr[2] ?? "").replace(/&quot;/g, '"').replace(/&amp;/g, "&"));
        }
        stack[stack.length - 1].append(el);
        if (!voidTags.has(tag)) stack.push(el);
      } else if (match[4]) {
        stack[stack.length - 1].textContent += match[4];
      }
    }
    return root;
  }

  const doc = {
    createElement(tag: string) {
      if (tag.toLowerCase() === "template") {
        let content = new FakeElement("#fragment", doc as unknown as Document);
        return {
          get content() {
            return content;
          },
          set innerHTML(html: string) {
            content = parseHtml(html, doc as unknown as Document);
          },
          get innerHTML(): string {
            return content.children.map((c) => c.serialize()).join("");
          },
        };
      }
      return new FakeElement(tag, doc as unknown as Document);
    },
  };
  return doc as unknown as Document;
}

describe("prepareRenderedMarkdown media sanitization", () => {
  it("replaces withheld remote audio and video with click-to-load buttons and strips source/track children", () => {
    const doc = createFakeDocument();
    const html = [
      '<p><audio class="media-embed" controls src="#" data-withheld-src="https://audio.example.com/my clip.mp3"><source src="https://evil.example/a.mp3"><track src="cap.vtt"></audio></p>',
      '<p><video class="media-embed" controls src="#" data-withheld-src="//video.example.com/demo.mp4"><source src="./local.mp4"><track src="sub.vtt"></video></p>',
    ].join("");
    const out = prepareRenderedMarkdown(html, note, doc);

    expect(out).not.toContain("<audio");
    expect(out).not.toContain("<video");
    expect(out).not.toContain("<source");
    expect(out).not.toContain("<track");
    expect(out).toContain('class="gp-md-withheld-media"');
    expect(out).toContain('type="button"');
    expect(out).toContain('data-withheld-media-src="https://audio.example.com/my%20clip.mp3"');
    expect(out).toContain('data-media-kind="audio"');
    expect(out).toContain("audio.example.com");
    expect(out).toContain("Load remote audio");
    expect(out).toContain('data-withheld-media-src="https://video.example.com/demo.mp4"');
    expect(out).toContain('data-media-kind="video"');
    expect(out).toContain("video.example.com");
    expect(out).toContain("Load remote video");

    // Idempotent: preparing already-prepared HTML changes nothing.
    expect(prepareRenderedMarkdown(out, note, doc)).toBe(out);
  });

  it("replaces plain HTTP, file:, disallowed-scheme, unplaced, and sourceless media with non-requesting pills", () => {
    const doc = createFakeDocument();
    // One audio/video loop survives the #1094/#1167 merge (#1167's): a local
    // path inside the repository and a direct https source now become
    // click-to-load cards (covered below), so only the refused shapes remain.
    const cases: Array<[string, MarkdownNote | null, RegExp, RegExp]> = [
      ['<video controls src="demo.mp4"></video>', null, /Local video unavailable/, /not a file in the repository/],
      ['<video controls src="http://plain.example/demo.mp4"></video>', note, /Unavailable video/, /plain http/],
      ['<audio controls src="#" data-withheld-src="http://plain.example/a.mp3"></audio>', note, /Remote audio not loaded/, /plain http/],
      ['<video controls src="file:///etc/passwd"></video>', note, /Unavailable video/, /file:\/\/\/etc\/passwd/],
      ['<audio controls src="data:audio/mp3;base64,AA=="></audio>', note, /Unavailable audio/, /unsupported media source scheme/],
      ['<video controls src="javascript:alert(1)"></video>', note, /Unavailable video/, /unsupported media source scheme/],
      ['<audio controls src="#"></audio>', note, /Unavailable audio/, /no allowed source/],
      ['<video controls><source src="./nested.mp4"></video>', note, /Unavailable video/, /no allowed source/],
    ];

    for (const [input, ctxNote, textRe, titleRe] of cases) {
      const out = prepareRenderedMarkdown(input, ctxNote, doc);
      expect(out, input).not.toContain("<audio");
      expect(out, input).not.toContain("<video");
      expect(out, input).not.toContain("<source");
      expect(out, input).toContain('class="gp-md-missing-media"');
      expect(out, input).toMatch(textRe);
      expect(out, input).toMatch(titleRe);
    }
  });
});

interface MockDomElement {
  tagName: string;
  attrs: Record<string, string>;
  className: string;
  textContent: string;
  children: MockDomElement[];
  parentNode: MockDomElement | null;
  ownerDocument: MockDocument;
  isConnected: boolean;
  getAttribute: (name: string) => string | null;
  setAttribute: (name: string, value: string) => void;
  removeAttribute: (name: string) => void;
  hasAttribute: (name: string) => boolean;
  append: (...nodes: MockDomElement[]) => void;
  replaceWith: (replacement: MockDomElement) => void;
  closest: (selector: string) => MockDomElement | null;
  toHtml: () => string;
}

interface MockDocument {
  createElement: (tag: string) => MockDomElement & { innerHTML?: string; content?: unknown };
}

function createMockDocument(): MockDocument {
  const escapeAttr = (value: string) =>
    value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  const escapeText = (value: string) => value.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  const unescapeAttr = (value: string) =>
    value.replace(/&quot;/g, '"').replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");

  const doc: MockDocument = {
    createElement(tag: string) {
      const lower = tag.toLowerCase();
      const el: MockDomElement & { innerHTML?: string; content?: unknown } = {
        tagName: lower.toUpperCase(),
        attrs: {},
        get className() {
          return this.attrs.class ?? "";
        },
        set className(v: string) {
          this.attrs.class = v;
        },
        textContent: "",
        children: [],
        parentNode: null,
        ownerDocument: doc,
        isConnected: true,
        getAttribute(name: string) {
          return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
        },
        setAttribute(name: string, value: string) {
          this.attrs[name] = value;
        },
        removeAttribute(name: string) {
          delete this.attrs[name];
        },
        hasAttribute(name: string) {
          return Object.prototype.hasOwnProperty.call(this.attrs, name);
        },
        append(...nodes: MockDomElement[]) {
          for (const node of nodes) {
            node.parentNode = this;
            this.children.push(node);
          }
        },
        replaceWith(replacement: MockDomElement) {
          if (!this.parentNode) return;
          const idx = this.parentNode.children.indexOf(this);
          if (idx >= 0) {
            replacement.parentNode = this.parentNode;
            this.parentNode.children.splice(idx, 1, replacement);
            this.parentNode = null;
          }
        },
        closest(selector: string) {
          const classes = (this.attrs.class ?? "").split(/\s+/).filter(Boolean);
          if (selector.startsWith(".") && classes.includes(selector.slice(1))) return this;
          return null;
        },
        toHtml() {
          const attrStr = Object.entries(this.attrs)
            .map(([k, v]) => ` ${k}="${escapeAttr(v)}"`)
            .join("");
          const inner = this.children.length > 0 ? this.children.map((c) => c.toHtml()).join("") : escapeText(this.textContent);
          return `<${lower}${attrStr}>${inner}</${lower}>`;
        },
      };

      if (lower === "template") {
        const root = doc.createElement("div");
        const content = {
          ownerDocument: doc,
          root,
          querySelectorAll(selector: string) {
            if (selector === "audio, video") {
              return root.children.filter((c) => c.tagName === "AUDIO" || c.tagName === "VIDEO");
            }
            return [];
          },
          // Appending a fragment moves its children, as the DOM does: the
          // string form serialises a prepared fragment through a second
          // template.
          append(...fragments: { root: MockDomElement }[]) {
            for (const fragment of fragments) {
              const moved = [...fragment.root.children];
              fragment.root.children = [];
              root.append(...moved);
            }
          },
        };
        Object.defineProperty(el, "content", { value: content });
        Object.defineProperty(el, "innerHTML", {
          get() {
            return root.children.map((c) => c.toHtml()).join("");
          },
          set(markup: string) {
            root.children = [];
            const tagRe = /<(audio|video)\b([^>]*)><\/\1>/gi;
            let match: RegExpExecArray | null;
            while ((match = tagRe.exec(markup)) !== null) {
              const node = doc.createElement(match[1]);
              const attrRe = /([a-zA-Z0-9_-]+)(?:="([^"]*)")?/g;
              let attrMatch: RegExpExecArray | null;
              while ((attrMatch = attrRe.exec(match[2])) !== null) {
                node.setAttribute(attrMatch[1], attrMatch[2] !== undefined ? unescapeAttr(attrMatch[2]) : "");
              }
              root.append(node);
            }
          },
        });
      }
      return el;
    },
  };
  return doc;
}

describe("prepareRenderedMarkdown — audio and video sanitization", () => {
  it("replaces withheld remote audio and video with accessible click-to-load cards", () => {
    const doc = createMockDocument() as unknown as Document;
    const html = [
      '<audio class="media-embed" controls src="#" data-withheld-src="https://cdn.example.com/song.mp3"></audio>',
      '<video class="media-embed" controls src="#" data-withheld-src="https://media.example.org/demo.mp4" width="640" height="360"></video>',
      '<video class="media-embed" controls src="https://raw.example.net/clip.webm"></video>',
    ].join("");
    const out = prepareRenderedMarkdown(html, note, doc);
    expect(out).not.toContain("<audio");
    expect(out).not.toContain("<video");
    expect(out).toContain('class="gp-md-withheld-media"');
    expect(out).toContain('data-withheld-media-src="https://cdn.example.com/song.mp3"');
    expect(out).toContain("cdn.example.com");
    expect(out).toContain("Load remote audio");
    expect(out).toContain('data-withheld-media-src="https://media.example.org/demo.mp4"');
    expect(out).toContain('data-media-width="640"');
    expect(out).toContain('data-media-height="360"');
    expect(out).toContain("Load remote video");
    expect(out).toContain('data-withheld-media-src="https://raw.example.net/clip.webm"');
  });

  it("replaces local repository audio and video with click-to-load cards when note is present", () => {
    const doc = createMockDocument() as unknown as Document;
    const html = [
      '<audio class="media-embed" controls src="#" data-local-media-src="voice.mp3"></audio>',
      '<video class="media-embed" controls src="#" data-local-media-src="../assets/demo.mp4" width="480"></video>',
    ].join("");
    const out = prepareRenderedMarkdown(html, note, doc);
    expect(out).not.toContain("<audio");
    expect(out).not.toContain("<video");
    expect(out).toContain('class="gp-md-local-media"');
    expect(out).toContain('data-local-media-path="docs/guide/voice.mp3"');
    expect(out).toContain("Play local audio");
    expect(out).toContain('data-local-media-path="docs/assets/demo.mp4"');
    expect(out).toContain("Play local video");
    expect(out).toContain("demo.mp4");
  });

  it("replaces disallowed, escaping, unsupported, and unplaced media with missing-media notices", () => {
    const doc = createMockDocument() as unknown as Document;
    const cases = [
      { html: '<video controls src="#" data-withheld-src="http://plain.example/a.mp4"></video>', currentNote: note, expectText: "plain http" },
      { html: '<video controls src="#" data-local-media-src="../../../secret.mp4"></video>', currentNote: note, expectText: "outside this repository" },
      { html: '<video controls src="#" data-local-media-src="file:///etc/passwd.mp4"></video>', currentNote: note, expectText: "unsupported media source scheme" },
      { html: '<video controls src="#"></video>', currentNote: note, expectText: "no allowed source" },
      { html: '<audio controls src="#" data-local-media-src="notes.txt"></audio>', currentNote: note, expectText: "not a supported audio or video format" },
      { html: '<video controls src="#" data-local-media-src="demo.mp4"></video>', currentNote: null, expectText: "not a file in the repository" },
    ];
    for (const c of cases) {
      const out = prepareRenderedMarkdown(c.html, c.currentNote, doc);
      expect(out, c.html).not.toContain("<audio");
      expect(out, c.html).not.toContain("<video");
      expect(out, c.html).toContain('class="gp-md-missing-media"');
      expect(out, c.html).toContain(c.expectText);
    }
  });
});

describe("media card click and keyboard loading", () => {
  it("mounts a remote media player with referrerpolicy=no-referrer on click and keyboard activation", () => {
    for (const trigger of ["click", "Enter", " "] as const) {
      const doc = createMockDocument();
      const parent = doc.createElement("div");
      const card = doc.createElement("button");
      card.className = "gp-md-withheld-media";
      card.setAttribute("data-media-kind", "video");
      card.setAttribute("data-withheld-media-src", "https://cdn.example.com/demo.mp4");
      card.setAttribute("data-media-width", "640");
      card.setAttribute("data-media-title", "Demo");
      parent.append(card);

      const ctx = context();
      if (trigger === "click") {
        const click = event(card);
        handleMarkdownClick(click, ctx);
        expect(click.preventDefault).toHaveBeenCalled();
      } else {
        const press = { key: trigger, target: card, preventDefault: vi.fn() };
        handleMarkdownKeydown(press as unknown as KeyboardEvent, ctx);
        expect(press.preventDefault).toHaveBeenCalled();
      }

      expect(parent.children).toHaveLength(1);
      const player = parent.children[0];
      expect(player.tagName).toBe("VIDEO");
      expect(player.className).toBe("media-embed");
      expect(player.getAttribute("controls")).toBe("");
      expect(player.getAttribute("referrerpolicy")).toBe("no-referrer");
      expect(player.getAttribute("src")).toBe("https://cdn.example.com/demo.mp4");
      expect(player.getAttribute("width")).toBe("640");
      expect(player.getAttribute("title")).toBe("Demo");
    }
  });

  it("refuses withheld remote media when offlineMode is enabled and reports why", () => {
    interfaceStore.setOfflineMode(true);
    const doc = createMockDocument();
    const parent = doc.createElement("div");
    const card = doc.createElement("button");
    card.className = "gp-md-withheld-media";
    card.setAttribute("data-media-kind", "audio");
    card.setAttribute("data-withheld-media-src", "https://cdn.example.com/song.mp3");
    parent.append(card);

    const report = vi.fn();
    handleMarkdownClick(event(card), context({ report }));

    expect(parent.children[0]).toBe(card);
    expect(report).toHaveBeenCalledWith(expect.stringContaining("offline mode"));
  });

  it("loads a local media card into a blob URL on click and keyboard, and reports errors inline", async () => {
    const doc = createMockDocument();
    const parent = doc.createElement("div");
    const card = doc.createElement("button");
    card.className = "gp-md-local-media";
    card.setAttribute("data-media-kind", "audio");
    card.setAttribute("data-local-media-path", "docs/guide/voice.mp3");
    parent.append(card);

    const loadLocalMedia = vi.fn(async () => "blob:waylode/1");
    const revokeBlobUrl = vi.fn();
    const ctx = context({ loadLocalMedia, revokeBlobUrl });

    const press = { key: "Enter", target: card, preventDefault: vi.fn() };
    handleMarkdownKeydown(press as unknown as KeyboardEvent, ctx);
    expect(press.preventDefault).toHaveBeenCalled();

    await vi.waitFor(() => expect(parent.children[0]?.tagName).toBe("AUDIO"));
    expect(loadLocalMedia).toHaveBeenCalledWith("/work/repo", "docs/guide/voice.mp3");
    expect(parent.children[0].getAttribute("src")).toBe("blob:waylode/1");
    expect(parent.children[0].getAttribute("controls")).toBe("");
    expect(revokeBlobUrl).not.toHaveBeenCalled();

    // Oversized / missing error clears loading state and reports inline.
    const errCard = doc.createElement("button");
    errCard.className = "gp-md-local-media";
    errCard.setAttribute("data-media-kind", "video");
    errCard.setAttribute("data-local-media-path", "docs/guide/huge.mp4");
    parent.append(errCard);

    const failingCtx = context({
      loadLocalMedia: vi.fn(async () => Promise.reject(new Error("exceeds the 16 MB media size limit"))),
    });
    handleMarkdownClick(event(errCard), failingCtx);
    await vi.waitFor(() =>
      expect(failingCtx.report).toHaveBeenCalledWith(expect.stringContaining("16 MB media size limit")),
    );
    expect(errCard.hasAttribute("data-loading")).toBe(false);
    expect(errCard.hasAttribute("disabled")).toBe(false);
  });

  it("revokes a newly created blob URL if the media card detached while loading", async () => {
    const doc = createMockDocument();
    const parent = doc.createElement("div");
    const card = doc.createElement("button");
    card.className = "gp-md-local-media";
    card.setAttribute("data-media-kind", "video");
    card.setAttribute("data-local-media-path", "docs/guide/demo.mp4");
    parent.append(card);

    let resolveLoad!: (url: string) => void;
    const loadLocalMedia = vi.fn(() => new Promise<string>((resolve) => (resolveLoad = resolve)));
    const revokeBlobUrl = vi.fn();
    const ctx = context({ loadLocalMedia, revokeBlobUrl });

    handleMarkdownClick(event(card), ctx);
    card.isConnected = false;
    resolveLoad("blob:waylode/detached");

    await vi.waitFor(() => expect(revokeBlobUrl).toHaveBeenCalledWith("blob:waylode/detached"));
    expect(parent.children[0]).toBe(card);
  });

  it("wires blob URL revocation on document change and unmount in MarkdownContent.svelte", () => {
    const svelteSource = readFileSync(
      join(dirname(fileURLToPath(import.meta.url)), "../components/MarkdownContent.svelte"),
      "utf8",
    );
    expect(svelteSource).toContain("activeBlobUrls");
    expect(svelteSource).toContain("URL.revokeObjectURL");
    expect(svelteSource).toContain("revokeAllBlobUrls()");
    expect(svelteSource).toContain("startedGeneration !== renderGeneration");
  });

  it("namespaces aria-labelledby and for references idempotently alongside ids", () => {
    const ids = [
      element({ id: "task-item-1" }),
      element({ id: "task-item-2" }),
      element({ id: `${MARKDOWN_ID_PREFIX}already` }),
    ];
    const labelled = [
      element({ "aria-labelledby": "task-item-1" }),
      element({ "aria-labelledby": `task-item-1 ${MARKDOWN_ID_PREFIX}already task-item-2` }),
    ];
    const fors = [
      element({ for: "task-item-1" }),
      element({ for: `${MARKDOWN_ID_PREFIX}already` }),
    ];
    const root = {
      ownerDocument: {},
      querySelectorAll(selector: string) {
        if (selector === "[id]") return ids;
        if (selector === "[aria-labelledby]") return labelled;
        if (selector === "[for]") return fors;
        return [];
      },
    };
    const fakeDoc = {
      createElement: () => ({ innerHTML: "", content: root }),
    } as unknown as Document;

    prepareRenderedMarkdownFragment("<ul><li>mock</li></ul>", note, fakeDoc);
    expect(ids.map((e) => e.id)).toEqual([
      `${MARKDOWN_ID_PREFIX}task-item-1`,
      `${MARKDOWN_ID_PREFIX}task-item-2`,
      `${MARKDOWN_ID_PREFIX}already`,
    ]);
    expect(labelled.map((e) => e.getAttribute("aria-labelledby"))).toEqual([
      `${MARKDOWN_ID_PREFIX}task-item-1`,
      `${MARKDOWN_ID_PREFIX}task-item-1 ${MARKDOWN_ID_PREFIX}already ${MARKDOWN_ID_PREFIX}task-item-2`,
    ]);
    expect(fors.map((e) => e.getAttribute("for"))).toEqual([
      `${MARKDOWN_ID_PREFIX}task-item-1`,
      `${MARKDOWN_ID_PREFIX}already`,
    ]);

    // Idempotency: a second pass does not double-prefix.
    prepareRenderedMarkdownFragment("<ul><li>mock</li></ul>", note, fakeDoc);
    expect(labelled.map((e) => e.getAttribute("aria-labelledby"))).toEqual([
      `${MARKDOWN_ID_PREFIX}task-item-1`,
      `${MARKDOWN_ID_PREFIX}task-item-1 ${MARKDOWN_ID_PREFIX}already ${MARKDOWN_ID_PREFIX}task-item-2`,
    ]);
    expect(fors.map((e) => e.getAttribute("for"))).toEqual([
      `${MARKDOWN_ID_PREFIX}task-item-1`,
      `${MARKDOWN_ID_PREFIX}already`,
    ]);
  });
});
