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

  it("opens remote media link cards externally and refuses disallowed media schemes", () => {
    const ctx = context();
    const card = element(
      {
        class: "embed-link media-embed-link",
        href: "https://cdn.example.com/demos/walkthrough.mp4",
      },
      ["a[href]"],
    );
    const click = event(card);
    handleMarkdownClick(click, ctx);
    expect(click.preventDefault).toHaveBeenCalled();
    expect(ctx.openExternal).toHaveBeenCalledWith("https://cdn.example.com/demos/walkthrough.mp4");
    expect(ctx.report).not.toHaveBeenCalled();

    for (const disallowed of ["javascript:alert(1)//clip.mp4", "file:///tmp/secret.mp4", "//cdn.example.com/clip.mp4"]) {
      const badCtx = context();
      const badCard = element({ class: "embed-link media-embed-link", href: disallowed }, ["a[href]"]);
      handleMarkdownClick(event(badCard), badCtx);
      expect(badCtx.openExternal, disallowed).not.toHaveBeenCalled();
      expect(badCtx.report, disallowed).toHaveBeenCalledWith(expect.stringContaining("Waylode opens"));
    }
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

describe("prepareRenderedMarkdown media stripping", () => {
  interface FakeNode {
    tagName: string;
    className: string;
    attrs: Record<string, string>;
    textContent: string;
    children: FakeNode[];
    getAttribute(name: string): string | null;
    setAttribute(name: string, value: string): void;
    hasAttribute(name: string): boolean;
    querySelector(selector: string): FakeNode | null;
    replaceWith(replacement: FakeNode): void;
  }

  function createFakeMediaDoc(nodes: FakeNode[]): { doc: Document; getNodes: () => FakeNode[] } {
    let current = [...nodes];
    const makeNode = (tagName: string): FakeNode => {
      const node: FakeNode = {
        tagName: tagName.toUpperCase(),
        className: "",
        attrs: {},
        textContent: "",
        children: [],
        getAttribute(name: string) {
          return name === "class" ? this.className || null : (this.attrs[name] ?? null);
        },
        setAttribute(name: string, value: string) {
          if (name === "class") this.className = value;
          else this.attrs[name] = value;
        },
        hasAttribute(name: string) {
          return name === "class" ? Boolean(this.className) : name in this.attrs;
        },
        querySelector(selector: string) {
          return this.children.find((child) => child.tagName.toLowerCase() === selector.toLowerCase()) ?? null;
        },
        replaceWith(replacement: FakeNode) {
          const idx = current.indexOf(this);
          if (idx >= 0) current[idx] = replacement;
        },
      };
      return node;
    };

    const serialize = (node: FakeNode): string => {
      const tag = node.tagName.toLowerCase();
      const attrPairs: string[] = [];
      if (node.className) attrPairs.push(`class="${node.className}"`);
      for (const [k, v] of Object.entries(node.attrs)) attrPairs.push(`${k}="${v}"`);
      const attrs = attrPairs.length > 0 ? ` ${attrPairs.join(" ")}` : "";
      return `<${tag}${attrs}>${node.textContent}</${tag}>`;
    };

    const doc = {
      createElement(tag: string) {
        if (tag === "template") {
          return {
            _html: "",
            set innerHTML(val: string) {
              this._html = val;
            },
            get innerHTML() {
              return current.map(serialize).join("");
            },
            content: {
              ownerDocument: doc,
              querySelectorAll(selector: string) {
                if (selector === "audio, video") {
                  return current.filter((n) => n.tagName === "AUDIO" || n.tagName === "VIDEO");
                }
                if (selector === "a[href]") {
                  return current.filter((n) => n.tagName === "A" && n.hasAttribute("href"));
                }
                return [];
              },
            },
          };
        }
        return makeNode(tag);
      },
    } as unknown as Document;

    return { doc, getNodes: () => current };
  }

  function makeMediaElement(
    tagName: "audio" | "video" | "a",
    attrs: Record<string, string>,
    children: FakeNode[] = [],
  ): FakeNode {
    const node: FakeNode = {
      tagName: tagName.toUpperCase(),
      className: attrs.class ?? "",
      attrs: Object.fromEntries(Object.entries(attrs).filter(([k]) => k !== "class")),
      textContent: "",
      children,
      getAttribute(name: string) {
        return name === "class" ? this.className || null : (this.attrs[name] ?? null);
      },
      setAttribute(name: string, value: string) {
        if (name === "class") this.className = value;
        else this.attrs[name] = value;
      },
      hasAttribute(name: string) {
        return name === "class" ? Boolean(this.className) : name in this.attrs;
      },
      querySelector(selector: string) {
        return this.children.find((child) => child.tagName.toLowerCase() === selector.toLowerCase()) ?? null;
      },
      replaceWith() {},
    };
    return node;
  }

  it("replaces stray audio and video elements with static gp-md-missing-media placeholders", () => {
    const audio = makeMediaElement("audio", { src: "assets/podcast.mp3" });
    const video = makeMediaElement("video", { src: "#", "data-withheld-src": "https://cdn.example.com/demo.mp4?v=1" });
    const sourceChild = makeMediaElement("audio", { src: "nested/clip.webm" });
    sourceChild.tagName = "SOURCE";
    const sourcedVideo = makeMediaElement("video", {}, [sourceChild]);
    const externalCard = makeMediaElement("a", {
      class: "embed-link media-embed-link",
      href: "https://cdn.example.com/walkthrough.mp4",
    });

    const { doc, getNodes } = createFakeMediaDoc([audio, video, sourcedVideo, externalCard]);
    // Wire replaceWith to mutate the fake document's node list.
    for (const node of [audio, video, sourcedVideo]) {
      node.replaceWith = (replacement: FakeNode) => {
        const list = getNodes();
        const idx = list.indexOf(node);
        if (idx >= 0) list[idx] = replacement;
      };
    }

    const out = prepareRenderedMarkdown("<audio></audio><video></video>", note, doc);
    expect(out.toLowerCase()).not.toContain("<audio");
    expect(out.toLowerCase()).not.toContain("<video");

    const nodes = getNodes();
    expect(nodes[0].tagName).toBe("SPAN");
    expect(nodes[0].className).toBe("gp-md-missing-media");
    expect(nodes[0].textContent).toBe("podcast.mp3");
    expect(nodes[0].getAttribute("data-media-kind")).toBe("audio");
    expect(nodes[0].getAttribute("title")).toContain("Inline media playback is disabled");

    expect(nodes[1].tagName).toBe("SPAN");
    expect(nodes[1].className).toBe("gp-md-missing-media");
    expect(nodes[1].textContent).toBe("demo.mp4");
    expect(nodes[1].getAttribute("data-media-kind")).toBe("video");

    expect(nodes[2].tagName).toBe("SPAN");
    expect(nodes[2].className).toBe("gp-md-missing-media");
    expect(nodes[2].textContent).toBe("clip.webm");

    // External media link card stays intact and gets an external-open tooltip.
    expect(nodes[3].tagName).toBe("A");
    expect(nodes[3].getAttribute("title")).toBe("Open https://cdn.example.com/walkthrough.mp4 in your browser");
  });
});
