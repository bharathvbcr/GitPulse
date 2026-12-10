import { describe, expect, it, vi } from "vitest";
import {
  DOMPURIFY_SVG_CONFIG,
  MERMAID_MAX_SOURCE_BYTES,
  renderMermaidDiagram,
  sanitizeMermaidSvg,
  type MermaidEngine,
  type MermaidPurifier,
} from "./mermaidRender";

const VALID_SVG =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 160 60"><defs><marker id="arrow" viewBox="0 0 10 10"><path d="M 0 0 L 10 5 L 0 10 z"/></marker></defs><rect x="4" y="4" width="152" height="52" rx="6"/><line x1="10" y1="30" x2="100" y2="30" marker-end="url(#arrow)"/><use href="#arrow"/><text x="80" y="34">Flow</text></svg>';

describe("sanitizeMermaidSvg", () => {
  it("accepts clean static SVG diagrams with internal fragment references", () => {
    const purifier: MermaidPurifier = {
      sanitize: vi.fn((dirty) => dirty),
      addHook: vi.fn(),
      removeHooks: vi.fn(),
    };
    const result = sanitizeMermaidSvg(VALID_SVG, purifier);
    expect(result).toBe(VALID_SVG);
    expect(purifier.sanitize).toHaveBeenCalledWith(VALID_SVG, DOMPURIFY_SVG_CONFIG);
    expect(purifier.addHook).toHaveBeenCalledWith("uponSanitizeAttribute", expect.any(Function));
    expect(purifier.removeHooks).toHaveBeenCalledWith("uponSanitizeAttribute");
  });

  it("rejects script, onload, javascript: links, external use targets, external url(), and active foreignObject payloads", () => {
    const malicious = [
      '<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><rect width="10" height="10"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg"><a href="javascript:alert(1)"><text>click</text></a></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg"><use href="https://evil.example/x.svg#a"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg"><use xlink:href="https://evil.example/x.svg#a"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg"><rect fill="url(https://evil.example/a.svg#g)"/></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><img src="x" onerror="alert(1)"/></foreignObject></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><iframe src="https://evil.example"></iframe></foreignObject></svg>',
      '<svg xmlns="http://www.w3.org/2000/svg"><rect style="background:data:text/html,x"/></svg>',
      '<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg>&xxe;</svg>',
      "not an svg at all",
      "",
      "<svg>\0</svg>",
    ];
    for (const payload of malicious) {
      expect(sanitizeMermaidSvg(payload), payload).toBeNull();
    }
  });

  it("invokes the attribute hook to strip disallowed attributes returned by DOMPurify", () => {
    let hookCb: ((node: Element, data: { attrName: string; attrValue: string; keepAttr: boolean }) => void) | null =
      null;
    const purifier: MermaidPurifier = {
      addHook: (_name, cb) => {
        hookCb = cb;
      },
      removeHooks: vi.fn(),
      sanitize: (dirty) => {
        const cases = [
          { attrName: "onload", attrValue: "x()", keepAttr: true, expected: false },
          { attrName: "href", attrValue: "https://evil.example/#a", keepAttr: true, expected: false },
          { attrName: "xlink:href", attrValue: "#local", keepAttr: true, expected: true },
          { attrName: "style", attrValue: "fill:url(https://evil.example/a)", keepAttr: true, expected: false },
          { attrName: "marker-end", attrValue: "url(#arrow)", keepAttr: true, expected: true },
        ];
        for (const c of cases) {
          hookCb?.({} as Element, c);
          expect(c.keepAttr, `${c.attrName}=${c.attrValue}`).toBe(c.expected);
        }
        return dirty;
      },
    };
    expect(sanitizeMermaidSvg(VALID_SVG, purifier)).toBe(VALID_SVG);
  });

  it("rejects when purifier returns empty or non-svg markup", () => {
    const emptyPurifier: MermaidPurifier = { sanitize: () => "" };
    expect(sanitizeMermaidSvg(VALID_SVG, emptyPurifier)).toBeNull();

    const divPurifier: MermaidPurifier = { sanitize: () => "<div>not svg</div>" };
    expect(sanitizeMermaidSvg(VALID_SVG, divPurifier)).toBeNull();
  });
});

describe("renderMermaidDiagram", () => {
  it("initializes Mermaid in strict mode and returns sanitized SVG for all six diagram types", async () => {
    const engine: MermaidEngine = {
      initialize: vi.fn(),
      render: vi.fn(async () => ({ svg: VALID_SVG })),
    };
    const purifier: MermaidPurifier = { sanitize: (s) => s };
    const diagrams = [
      "flowchart LR\n  A --> B",
      "sequenceDiagram\n  Alice->>Bob: Hi",
      "classDiagram\n  Animal <|-- Duck",
      "stateDiagram-v2\n  [*] --> Active",
      "erDiagram\n  USER ||--o{ ORDER : places",
      "gantt\n  title Schedule\n  section Build\n  Task :a1, 2026-01-01, 5d",
    ];
    for (const [idx, src] of diagrams.entries()) {
      const res = await renderMermaidDiagram(src, `diag-${idx}`, { theme: "light", engine, purifier });
      expect(res).toEqual({ ok: true, svg: VALID_SVG });
    }
    expect(engine.initialize).toHaveBeenCalledWith(
      expect.objectContaining({
        startOnLoad: false,
        securityLevel: "strict",
        theme: "default",
      }),
    );
  });

  it("enforces MAX_RENDER_BYTES and rejects empty input", async () => {
    const empty = await renderMermaidDiagram("   \n  ", "empty-1");
    expect(empty.ok).toBe(false);

    const huge = "flowchart LR\n" + "A --> B\n".repeat(Math.ceil(MERMAID_MAX_SOURCE_BYTES / 6));
    const overLimit = await renderMermaidDiagram(huge, "huge-1");
    expect(overLimit.ok).toBe(false);
    if (!overLimit.ok) expect(overLimit.error).toContain("128 KiB");
  });

  it("bounds render time with timeout and surfaces syntax errors cleanly", async () => {
    const slowEngine: MermaidEngine = {
      initialize: vi.fn(),
      render: () => new Promise(() => {}),
    };
    const timedOut = await renderMermaidDiagram("flowchart LR\nA-->B", "slow-1", {
      engine: slowEngine,
      timeoutMs: 15,
    });
    expect(timedOut.ok).toBe(false);
    if (!timedOut.ok) expect(timedOut.error).toContain("timed out");

    const brokenEngine: MermaidEngine = {
      initialize: vi.fn(),
      render: async () => {
        throw new Error("Parse error on line 3\nmore details");
      },
    };
    const syntaxErr = await renderMermaidDiagram("sequenceDiagram\n  bad", "err-1", {
      engine: brokenEngine,
    });
    expect(syntaxErr).toEqual({
      ok: false,
      error: "Mermaid syntax error: Parse error on line 3",
    });

    const maliciousEngine: MermaidEngine = {
      initialize: vi.fn(),
      render: async () => ({ svg: '<svg onload="alert(1)"><script>x</script></svg>' }),
    };
    const rejected = await renderMermaidDiagram("flowchart LR\nA-->B", "bad-svg", {
      engine: maliciousEngine,
    });
    expect(rejected.ok).toBe(false);
    if (!rejected.ok) expect(rejected.error).toContain("sanitizer");
  });

  it("handles default dark theme, non-Error throws, empty errors, and cleans up temp DOM nodes", async () => {
    const remove = vi.fn();
    const prevDoc = globalThis.document;
    globalThis.document = { getElementById: vi.fn(() => ({ remove })) } as unknown as Document;
    try {
      const darkEngine: MermaidEngine = {
        initialize: vi.fn(),
        render: async () => ({ svg: VALID_SVG }),
      };
      const ok = await renderMermaidDiagram("flowchart LR\nA-->B", "dark-1", {
        engine: darkEngine,
        purifier: { sanitize: (s) => s },
      });
      expect(ok).toEqual({ ok: true, svg: VALID_SVG });
      expect(darkEngine.initialize).toHaveBeenCalledWith(expect.objectContaining({ theme: "dark" }));

      const emptyErrEngine: MermaidEngine = {
        initialize: vi.fn(),
        render: async () => {
          throw "";
        },
      };
      const emptyErr = await renderMermaidDiagram("flowchart LR\nA-->B", "empty-err", {
        engine: emptyErrEngine,
      });
      expect(emptyErr).toEqual({
        ok: false,
        error: "Mermaid syntax error: unable to render diagram.",
      });
      expect(remove).toHaveBeenCalledTimes(1);

      const prefixedErrEngine: MermaidEngine = {
        initialize: vi.fn(),
        render: async () => {
          throw new Error("Mermaid parse failure");
        },
      };
      const prefixed = await renderMermaidDiagram("flowchart LR\nA-->B", "prefixed-err", {
        engine: prefixedErrEngine,
      });
      expect(prefixed).toEqual({ ok: false, error: "Mermaid parse failure" });
    } finally {
      globalThis.document = prevDoc;
    }
  });

  it("lazily imports mermaid when no explicit engine is injected", async () => {
    vi.doMock("mermaid", () => ({
      default: {
        initialize: vi.fn(),
        render: vi.fn(async () => ({ svg: VALID_SVG })),
      },
    }));
    vi.resetModules();
    const fresh = await import("./mermaidRender");
    const res = await fresh.renderMermaidDiagram("flowchart LR\nA-->B", "lazy-1", {
      purifier: { sanitize: (s) => s },
    });
    expect(res).toEqual({ ok: true, svg: VALID_SVG });
    vi.doUnmock("mermaid");
  });
});
