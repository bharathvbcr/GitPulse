/**
 * Offline client-side Mermaid.js + DOMPurify hydration for Waylode (`MarkdownContent`).
 *
 * Every `<figure class="mermaid-block">` emitted by `markdev-html` carries its
 * raw escaped `<pre><code class="language-mermaid">` source in the initial HTML.
 * This module initializes Mermaid in strict mode, renders each diagram offline,
 * sanitizes every SVG string through DOMPurify's SVG profile (stripping
 * `<script>`, `<foreignObject>`, `on*` handlers, `javascript:` URLs, and
 * external `<use>` references), and mounts the result beside the preserved
 * source block. Syntax errors keep the raw source visible beneath a compact
 * inline diagnostic banner.
 */

import DOMPurify from "dompurify";
import type MermaidAPI from "mermaid";

const FORBID_TAGS = ["script", "foreignObject", "iframe", "object", "embed"];
const FORBID_ATTR = [
  "onload",
  "onerror",
  "onclick",
  "onmouseover",
  "onmouseout",
  "onfocus",
  "onblur",
  "onanimationstart",
  "ontransitionend",
];

let purifyHookInstalled = false;
let initializedTheme: string | null = null;
let renderCounter = 0;

export const MERMAID_PURIFY_CONFIG = {
  USE_PROFILES: { svg: true, svgFilters: true },
  FORBID_TAGS,
  FORBID_ATTR,
  ALLOW_UNKNOWN_PROTOCOLS: false,
} as const;

/**
 * Attribute-level guard installed as a DOMPurify `uponSanitizeAttribute` hook:
 * returns `false` to drop any `on*` event handler, external `<use>` link, or
 * active `javascript:` / `vbscript:` / `data:` URL scheme.
 */
export function isSafeSvgAttribute(tagName: string, attrName: string, attrValue: string): boolean {
  const attr = attrName.toLowerCase();
  const value = attrValue.trim();
  if (attr.startsWith("on")) return false;
  if (attr === "href" || attr === "xlink:href") {
    if (tagName.toLowerCase() === "use") {
      return value.startsWith("#");
    }
    const compact = value.replace(/[\u0000-\u0020]+/g, "");
    if (/^(?:javascript|vbscript|data):/i.test(compact)) {
      return false;
    }
  }
  return true;
}

function ensurePurifyHook(): void {
  if (purifyHookInstalled || typeof DOMPurify.addHook !== "function") return;
  purifyHookInstalled = true;
  DOMPurify.addHook("uponSanitizeAttribute", (node, data) => {
    if (!isSafeSvgAttribute(node.tagName ?? "", data.attrName ?? "", data.attrValue ?? "")) {
      data.keepAttr = false;
    }
  });
}

/** Detects the Mermaid diagram keyword from the first non-comment line. */
export function detectMermaidDiagramType(source: string): string {
  for (const rawLine of source.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("%%")) continue;
    const token = line.split(/[\s({[]/)[0];
    if (token) return token;
  }
  return "diagram";
}

/**
 * Sanitizes a Mermaid SVG string through DOMPurify's strict SVG profile.
 * Blocks `<script>`, `<foreignObject>`, active `on*` attributes, `javascript:`
 * URLs, and external `<use>` links.
 */
export function sanitizeMermaidSvg(
  svg: string,
  purify: Pick<typeof DOMPurify, "sanitize"> = DOMPurify,
): string {
  if (!svg) return "";
  ensurePurifyHook();
  const clean = purify.sanitize(svg, {
    USE_PROFILES: { svg: true, svgFilters: true },
    FORBID_TAGS: [...FORBID_TAGS],
    FORBID_ATTR: [...FORBID_ATTR],
    ALLOW_UNKNOWN_PROTOCOLS: false,
  });
  return typeof clean === "string" ? clean : String(clean);
}

function resolveMermaidTheme(explicit?: "dark" | "default"): "dark" | "default" {
  if (explicit) return explicit;
  if (typeof document !== "undefined" && document.documentElement.classList.contains("light")) {
    return "default";
  }
  return "dark";
}

let mermaidModulePromise: Promise<typeof MermaidAPI> | null = null;

async function loadMermaid(theme: "dark" | "default"): Promise<typeof MermaidAPI> {
  if (!mermaidModulePromise) {
    mermaidModulePromise = import("mermaid").then((mod) => mod.default);
  }
  const mermaid = await mermaidModulePromise;
  if (initializedTheme !== theme) {
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      theme,
      htmlLabels: false,
      flowchart: { htmlLabels: false },
      class: { htmlLabels: false },
      suppressErrorRendering: true,
    });
    initializedTheme = theme;
  }
  return mermaid;
}

function cleanupMermaidErrorNodes(renderId: string, doc: Document): void {
  const stray = doc.getElementById(`d${renderId}`) ?? doc.getElementById(renderId);
  if (stray && stray.parentNode === doc.body) {
    stray.remove();
  }
  for (const node of doc.querySelectorAll('body > svg[aria-roledescription="error"]')) {
    node.remove();
  }
}

function formatParseError(error: unknown): string {
  const raw =
    error instanceof Error
      ? error.message
      : typeof error === "object" && error !== null && "str" in error && typeof (error as { str: unknown }).str === "string"
        ? (error as { str: string }).str
        : String(error || "Invalid Mermaid syntax");
  const firstLine = raw.split(/\r?\n/)[0]?.trim();
  return firstLine || "Invalid Mermaid syntax";
}

export interface HydrateMermaidOptions {
  signal?: AbortSignal;
  theme?: "dark" | "default";
  /** Test seam for deterministic unit testing without a full browser SVG layout engine. */
  renderDiagram?: (id: string, source: string) => Promise<{ svg: string }>;
  /** Test seam for injecting a DOMPurify instance in Node unit tests. */
  purify?: Pick<typeof DOMPurify, "sanitize">;
  /** Test seam for injecting a Document implementation in Node unit tests. */
  doc?: Document;
}

/**
 * Hydrates all `<figure class="mermaid-block">` nodes inside `container`.
 * Preserves the original `<pre><code class="language-mermaid">` node and any
 * toolbar controls prepared by `markdownLinks.ts`.
 */
export async function hydrateMermaidBlocks(
  container: ParentNode,
  options: HydrateMermaidOptions = {},
): Promise<void> {
  const figures = Array.from(container.querySelectorAll("figure.mermaid-block"));
  if (figures.length === 0) return;

  const doc =
    options.doc ??
    ((typeof Document !== "undefined" && container instanceof Document
      ? container
      : (container as Node).ownerDocument) ??
      document);
  const theme = resolveMermaidTheme(options.theme);
  const renderFn =
    options.renderDiagram ??
    (async (id: string, source: string) => {
      const mermaid = await loadMermaid(theme);
      return mermaid.render(id, source);
    });

  for (const figure of figures) {
    if (options.signal?.aborted) return;
    if (figure.getAttribute("data-mermaid-hydrated") === "true") continue;

    const pre = figure.querySelector("pre");
    const code = pre?.querySelector("code.language-mermaid");
    if (!pre || !code) continue;

    const source = code.textContent ?? "";
    const renderId = `gp-mermaid-${++renderCounter}`;
    figure.setAttribute("data-mermaid-hydrated", "true");

    // Remove any stale preview/error from a prior pass.
    figure.querySelector(".gp-md-mermaid-preview")?.remove();
    figure.querySelector(".gp-md-mermaid-error")?.remove();

    try {
      const rendered = await renderFn(renderId, source);
      cleanupMermaidErrorNodes(renderId, doc);
      if (options.signal?.aborted) return;

      const cleanSvg = sanitizeMermaidSvg(rendered?.svg ?? "", options.purify);
      if (!cleanSvg || !cleanSvg.includes("<svg")) {
        throw new Error("Mermaid produced empty SVG output");
      }

      const preview = doc.createElement("div");
      preview.className = "gp-md-mermaid-preview";
      const canvas = doc.createElement("div");
      canvas.className = "gp-md-mermaid-canvas";
      canvas.setAttribute("data-zoom", "1");
      canvas.innerHTML = cleanSvg;
      preview.appendChild(canvas);

      figure.insertBefore(preview, pre);
      pre.hidden = true;
      figure.setAttribute("data-mermaid-state", "rendered");
      figure.setAttribute("data-mermaid-view", "diagram");

      const zoomGroup = figure.querySelector<HTMLElement>(".gp-md-mermaid-zoom");
      if (zoomGroup) zoomGroup.hidden = false;

      const diagramBtn = figure.querySelector<HTMLButtonElement>('[data-mermaid-view-btn="diagram"]');
      const sourceBtn = figure.querySelector<HTMLButtonElement>('[data-mermaid-view-btn="source"]');
      if (diagramBtn) {
        diagramBtn.disabled = false;
        diagramBtn.classList.add("is-active");
        diagramBtn.setAttribute("aria-pressed", "true");
      }
      if (sourceBtn) {
        sourceBtn.classList.remove("is-active");
        sourceBtn.setAttribute("aria-pressed", "false");
      }
    } catch (error) {
      cleanupMermaidErrorNodes(renderId, doc);
      if (options.signal?.aborted) return;

      const banner = doc.createElement("div");
      banner.className = "gp-md-mermaid-error";
      banner.setAttribute("role", "alert");
      const title = doc.createElement("strong");
      title.className = "gp-md-mermaid-error-title";
      title.textContent = "Mermaid syntax error: ";
      const detail = doc.createElement("span");
      detail.className = "gp-md-mermaid-error-detail";
      detail.textContent = formatParseError(error);
      banner.append(title, detail);

      figure.insertBefore(banner, pre);
      pre.hidden = false;
      figure.setAttribute("data-mermaid-state", "error");
      figure.setAttribute("data-mermaid-view", "source");

      const zoomGroup = figure.querySelector<HTMLElement>(".gp-md-mermaid-zoom");
      if (zoomGroup) zoomGroup.hidden = true;

      const diagramBtn = figure.querySelector<HTMLButtonElement>('[data-mermaid-view-btn="diagram"]');
      const sourceBtn = figure.querySelector<HTMLButtonElement>('[data-mermaid-view-btn="source"]');
      if (diagramBtn) {
        diagramBtn.disabled = true;
        diagramBtn.classList.remove("is-active");
        diagramBtn.setAttribute("aria-pressed", "false");
      }
      if (sourceBtn) {
        sourceBtn.classList.add("is-active");
        sourceBtn.setAttribute("aria-pressed", "true");
      }
    }
  }
}
