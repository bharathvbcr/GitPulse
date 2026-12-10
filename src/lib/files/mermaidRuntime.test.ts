import { describe, expect, it, vi } from "vitest";
import {
  detectMermaidDiagramType,
  hydrateMermaidBlocks,
  isSafeSvgAttribute,
  MERMAID_PURIFY_CONFIG,
  sanitizeMermaidSvg,
} from "./mermaidRuntime";
import { handleMarkdownClick, type MarkdownClickContext } from "./markdownLinks";

interface FakeNode {
  tagName: string;
  className: string;
  textContent: string;
  innerHTML: string;
  hidden: boolean;
  disabled: boolean;
  isConnected: boolean;
  style: Record<string, string>;
  attrs: Record<string, string>;
  children: FakeNode[];
  parentNode: FakeNode | null;
  parentElement: FakeNode | null;
  classList: {
    add: (c: string) => void;
    remove: (c: string) => void;
    toggle: (c: string, force?: boolean) => void;
    contains: (c: string) => boolean;
  };
  getAttribute: (name: string) => string | null;
  setAttribute: (name: string, value: string) => void;
  removeAttribute: (name: string) => void;
  append: (...nodes: FakeNode[]) => void;
  appendChild: (node: FakeNode) => FakeNode;
  insertBefore: (node: FakeNode, ref: FakeNode | null) => FakeNode;
  remove: () => void;
  querySelector: (selector: string) => FakeNode | null;
  querySelectorAll: (selector: string) => FakeNode[];
  closest: (selector: string) => FakeNode | null;
}

function matchesSelector(node: FakeNode, selector: string): boolean {
  const parts = selector.trim().split(/\s*>\s*/);
  if (parts.length === 2) {
    return matchesSimple(node, parts[1]) && node.parentElement !== null && matchesSimple(node.parentElement, parts[0]);
  }
  return matchesSimple(node, selector.trim());
}

function matchesSimple(node: FakeNode, sel: string): boolean {
  if (sel.startsWith("[") && sel.endsWith("]")) {
    const inner = sel.slice(1, -1);
    const eq = inner.indexOf("=");
    if (eq < 0) return inner in node.attrs;
    const key = inner.slice(0, eq);
    const val = inner.slice(eq + 1).replace(/^"|"$/g, "");
    return node.attrs[key] === val;
  }
  if (sel.startsWith(".")) {
    return node.className.split(/\s+/).includes(sel.slice(1));
  }
  const dot = sel.indexOf(".");
  if (dot > 0) {
    return (
      node.tagName.toLowerCase() === sel.slice(0, dot).toLowerCase() &&
      node.className.split(/\s+/).includes(sel.slice(dot + 1))
    );
  }
  return node.tagName.toLowerCase() === sel.toLowerCase();
}

function createFakeNode(tagName: string): FakeNode {
  const node: FakeNode = {
    tagName: tagName.toUpperCase(),
    className: "",
    textContent: "",
    innerHTML: "",
    hidden: false,
    disabled: false,
    isConnected: true,
    style: {},
    attrs: {},
    children: [],
    parentNode: null,
    parentElement: null,
    classList: {
      add(c: string) {
        const set = new Set(node.className.split(/\s+/).filter(Boolean));
        set.add(c);
        node.className = [...set].join(" ");
      },
      remove(c: string) {
        const set = new Set(node.className.split(/\s+/).filter(Boolean));
        set.delete(c);
        node.className = [...set].join(" ");
      },
      toggle(c: string, force?: boolean) {
        if (force === true) node.classList.add(c);
        else if (force === false) node.classList.remove(c);
        else if (node.classList.contains(c)) node.classList.remove(c);
        else node.classList.add(c);
      },
      contains(c: string) {
        return node.className.split(/\s+/).includes(c);
      },
    },
    getAttribute(name: string) {
      return name in node.attrs ? node.attrs[name] : null;
    },
    setAttribute(name: string, value: string) {
      node.attrs[name] = value;
    },
    removeAttribute(name: string) {
      delete node.attrs[name];
    },
    append(...nodes: FakeNode[]) {
      for (const child of nodes) node.appendChild(child);
    },
    appendChild(child: FakeNode) {
      child.parentNode = node;
      child.parentElement = node;
      node.children.push(child);
      return child;
    },
    insertBefore(child: FakeNode, ref: FakeNode | null) {
      child.parentNode = node;
      child.parentElement = node;
      const idx = ref ? node.children.indexOf(ref) : -1;
      if (idx >= 0) node.children.splice(idx, 0, child);
      else node.children.push(child);
      return child;
    },
    remove() {
      if (!node.parentNode) return;
      const idx = node.parentNode.children.indexOf(node);
      if (idx >= 0) node.parentNode.children.splice(idx, 1);
      node.parentNode = null;
      node.parentElement = null;
    },
    querySelector(selector: string) {
      return node.querySelectorAll(selector)[0] ?? null;
    },
    querySelectorAll(selector: string) {
      const out: FakeNode[] = [];
      const walk = (curr: FakeNode) => {
        for (const child of curr.children) {
          if (matchesSelector(child, selector)) out.push(child);
          walk(child);
        }
      };
      walk(node);
      return out;
    },
    closest(selector: string) {
      let curr: FakeNode | null = node;
      while (curr) {
        if (matchesSelector(curr, selector)) return curr;
        curr = curr.parentElement;
      }
      return null;
    },
  };
  return node;
}

function createFakeDocument(): Document {
  const body = createFakeNode("body");
  return {
    body,
    createElement: (tag: string) => createFakeNode(tag),
    getElementById: () => null,
    querySelectorAll: () => [],
  } as unknown as Document;
}

function buildPreparedFigure(source: string): {
  root: FakeNode;
  figure: FakeNode;
  pre: FakeNode;
  code: FakeNode;
  zoom: FakeNode;
  zoomLabel: FakeNode;
  zoomIn: FakeNode;
  diagramBtn: FakeNode;
  sourceBtn: FakeNode;
  copyBtn: FakeNode;
} {
  const root = createFakeNode("div");
  const figure = createFakeNode("figure");
  figure.className = "mermaid-block";

  const bar = createFakeNode("div");
  bar.className = "gp-md-mermaid-bar";
  const zoom = createFakeNode("div");
  zoom.className = "gp-md-mermaid-zoom";
  zoom.hidden = true;
  const zoomOut = createFakeNode("button");
  zoomOut.setAttribute("data-mermaid-zoom", "out");
  const zoomLabel = createFakeNode("span");
  zoomLabel.className = "gp-md-mermaid-zoom-label";
  zoomLabel.textContent = "100%";
  const zoomIn = createFakeNode("button");
  zoomIn.setAttribute("data-mermaid-zoom", "in");
  zoom.append(zoomOut, zoomLabel, zoomIn);

  const toggle = createFakeNode("div");
  toggle.className = "gp-md-mermaid-toggle";
  const diagramBtn = createFakeNode("button");
  diagramBtn.setAttribute("data-mermaid-view-btn", "diagram");
  const sourceBtn = createFakeNode("button");
  sourceBtn.setAttribute("data-mermaid-view-btn", "source");
  toggle.append(diagramBtn, sourceBtn);

  const copyBtn = createFakeNode("button");
  copyBtn.className = "gp-md-copy gp-md-mermaid-copy";
  copyBtn.textContent = "Copy";

  bar.append(zoom, toggle, copyBtn);

  const pre = createFakeNode("pre");
  const code = createFakeNode("code");
  code.className = "language-mermaid";
  code.textContent = source;
  pre.appendChild(code);

  figure.append(bar, pre);
  root.appendChild(figure);
  return { root, figure, pre, code, zoom, zoomLabel, zoomIn, diagramBtn, sourceBtn, copyBtn };
}

describe("detectMermaidDiagramType", () => {
  it("extracts diagram keyword across all six supported Mermaid types", () => {
    expect(detectMermaidDiagramType("flowchart LR\n  A --> B")).toBe("flowchart");
    expect(detectMermaidDiagramType("sequenceDiagram\n  A->>B: hi")).toBe("sequenceDiagram");
    expect(detectMermaidDiagramType("classDiagram\n  class Foo")).toBe("classDiagram");
    expect(detectMermaidDiagramType("stateDiagram-v2\n  [*] --> Idle")).toBe("stateDiagram-v2");
    expect(detectMermaidDiagramType("erDiagram\n  A ||--o{ B : has")).toBe("erDiagram");
    expect(detectMermaidDiagramType("%% comment\ngantt\n  title Demo")).toBe("gantt");
    expect(detectMermaidDiagramType("   \n%% only comments\n")).toBe("diagram");
  });
});

describe("SVG sanitization policy", () => {
  it("forbids script, foreignObject, active on* handlers, javascript: URLs, and external <use> links", () => {
    expect(MERMAID_PURIFY_CONFIG.USE_PROFILES).toEqual({ svg: true, svgFilters: true });
    expect(MERMAID_PURIFY_CONFIG.FORBID_TAGS).toContain("script");
    expect(MERMAID_PURIFY_CONFIG.FORBID_TAGS).toContain("foreignObject");
    expect(MERMAID_PURIFY_CONFIG.ALLOW_UNKNOWN_PROTOCOLS).toBe(false);

    expect(isSafeSvgAttribute("svg", "onload", "alert(1)")).toBe(false);
    expect(isSafeSvgAttribute("rect", "ONCLICK", "alert(1)")).toBe(false);
    expect(isSafeSvgAttribute("a", "href", "javascript:alert(1)")).toBe(false);
    expect(isSafeSvgAttribute("a", "xlink:href", "  JaVaScRiPt:alert(1)")).toBe(false);
    expect(isSafeSvgAttribute("a", "href", "data:text/html,<script>alert(1)</script>")).toBe(false);
    expect(isSafeSvgAttribute("use", "href", "https://evil.example/sprite.svg#x")).toBe(false);
    expect(isSafeSvgAttribute("use", "xlink:href", "https://evil.example/sprite.svg#x")).toBe(false);

    expect(isSafeSvgAttribute("use", "href", "#internal-marker")).toBe(true);
    expect(isSafeSvgAttribute("a", "href", "https://example.com")).toBe(true);
    expect(isSafeSvgAttribute("rect", "width", "120")).toBe(true);
  });

  it("delegates to DOMPurify with strict SVG options", () => {
    const sanitize = vi.fn((dirty: string) => dirty.replace(/<script>[\s\S]*?<\/script>/gi, ""));
    const clean = sanitizeMermaidSvg("<svg><script>bad()</script><text>OK</text></svg>", {
      sanitize: sanitize as never,
    });
    expect(sanitize).toHaveBeenCalledWith(
      "<svg><script>bad()</script><text>OK</text></svg>",
      expect.objectContaining({
        USE_PROFILES: { svg: true, svgFilters: true },
        ALLOW_UNKNOWN_PROTOCOLS: false,
      }),
    );
    expect(clean).toBe("<svg><text>OK</text></svg>");
    expect(sanitizeMermaidSvg("", { sanitize: sanitize as never })).toBe("");
  });
});

describe("hydrateMermaidBlocks + markdownLinks Mermaid controls", () => {
  it("hydrates sanitized SVG, toggles Diagram/Source, adjusts zoom, and copies original source", async () => {
    const doc = createFakeDocument();
    const { root, figure, pre, zoom, zoomLabel, zoomIn, diagramBtn, sourceBtn, copyBtn } =
      buildPreparedFigure("gantt\n  title Delivery\n");

    const purify = {
      sanitize: (dirty: string) => dirty.replace(/<script>[\s\S]*?<\/script>/gi, ""),
    };

    await hydrateMermaidBlocks(root as unknown as ParentNode, {
      doc,
      purify: purify as never,
      renderDiagram: async () => ({
        svg: '<svg xmlns="http://www.w3.org/2000/svg"><script>bad()</script><text>Rendered Gantt</text></svg>',
      }),
    });

    const preview = figure.querySelector(".gp-md-mermaid-preview")!;
    const canvas = figure.querySelector(".gp-md-mermaid-canvas")!;
    expect(figure.getAttribute("data-mermaid-state")).toBe("rendered");
    expect(preview.children[0].innerHTML).toContain("Rendered Gantt");
    expect(preview.children[0].innerHTML).not.toContain("<script");
    expect(pre.hidden).toBe(true);
    expect(zoom.hidden).toBe(false);

    const copied: string[] = [];
    const context: MarkdownClickContext = {
      container: root as unknown as ParentNode,
      note: null,
      openExternal: vi.fn(async () => {}),
      openFile: vi.fn(),
      copy: vi.fn(async (text: string) => {
        copied.push(text);
        return true;
      }),
      report: vi.fn(),
    };

    // Copy original source while in Diagram view.
    handleMarkdownClick({ target: copyBtn, preventDefault: vi.fn() } as unknown as MouseEvent, context);
    await Promise.resolve();
    expect(copied[0]).toContain("title Delivery");

    // Toggle Source -> Diagram.
    handleMarkdownClick({ target: sourceBtn, preventDefault: vi.fn() } as unknown as MouseEvent, context);
    expect(pre.hidden).toBe(false);
    expect(preview.hidden).toBe(true);

    handleMarkdownClick({ target: diagramBtn, preventDefault: vi.fn() } as unknown as MouseEvent, context);
    expect(pre.hidden).toBe(true);
    expect(preview.hidden).toBe(false);

    // Zoom in updates label and transform.
    handleMarkdownClick({ target: zoomIn, preventDefault: vi.fn() } as unknown as MouseEvent, context);
    expect(zoomLabel.textContent).toBe("110%");
    expect(canvas.style.transform).toBe("scale(1.1)");
  });

  it("shows an inline syntax error banner and keeps raw Mermaid source visible on parse failure", async () => {
    const doc = createFakeDocument();
    const { root, figure, pre, zoom, diagramBtn } = buildPreparedFigure("flowchart TD\n  A --> --> BAD");

    await hydrateMermaidBlocks(root as unknown as ParentNode, {
      doc,
      renderDiagram: async () => {
        throw new Error("Parse error on line 2: unexpected token");
      },
    });

    const banner = figure.querySelector(".gp-md-mermaid-error")!;
    expect(figure.getAttribute("data-mermaid-state")).toBe("error");
    expect(pre.hidden).toBe(false);
    expect(banner.children[1].textContent).toContain("Parse error on line 2");
    expect(figure.querySelector(".gp-md-mermaid-preview")).toBeNull();
    expect(diagramBtn.disabled).toBe(true);
    expect(zoom.hidden).toBe(true);
  });

  it("handles empty containers, already-hydrated blocks, abort signals, empty SVG, and stray error nodes", async () => {
    const emptyRoot = createFakeNode("div");
    await hydrateMermaidBlocks(emptyRoot as unknown as ParentNode, {
      doc: createFakeDocument(),
    });

    const stray = createFakeNode("svg");
    const body = createFakeNode("body");
    body.appendChild(stray);
    const doc = {
      body,
      createElement: (tag: string) => createFakeNode(tag),
      getElementById: () => stray,
      querySelectorAll: () => [stray],
    } as unknown as Document;

    const { root, figure } = buildPreparedFigure("flowchart LR\n  A --> B");
    const purify = { sanitize: () => "" };
    await hydrateMermaidBlocks(root as unknown as ParentNode, {
      doc,
      purify: purify as never,
      renderDiagram: async () => ({ svg: "" }),
    });
    expect(figure.getAttribute("data-mermaid-state")).toBe("error");
    expect(figure.querySelector(".gp-md-mermaid-error")?.children[1].textContent).toContain(
      "Mermaid produced empty SVG output",
    );
    expect(body.children).toHaveLength(0);

    // Second pass skips already-hydrated blocks.
    const spy = vi.fn(async () => ({ svg: "<svg></svg>" }));
    await hydrateMermaidBlocks(root as unknown as ParentNode, {
      doc,
      renderDiagram: spy,
    });
    expect(spy).not.toHaveBeenCalled();

    // Abort signal short-circuits hydration before rendering.
    const aborted = new AbortController();
    aborted.abort();
    const fresh = buildPreparedFigure("sequenceDiagram\n  A->>B: hi");
    await hydrateMermaidBlocks(fresh.root as unknown as ParentNode, {
      doc,
      signal: aborted.signal,
      renderDiagram: spy,
    });
    expect(spy).not.toHaveBeenCalled();

    // Non-Error `{ str }` parse failure formatting.
    const strErr = buildPreparedFigure("gantt\n  bad");
    await hydrateMermaidBlocks(strErr.root as unknown as ParentNode, {
      doc,
      renderDiagram: async () => {
        throw { str: "Lexical error on line 2\nmore details" };
      },
    });
    expect(strErr.figure.querySelector(".gp-md-mermaid-error")?.children[1].textContent).toBe(
      "Lexical error on line 2",
    );
  });
});
