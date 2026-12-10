/**
 * Bundled client-side Mermaid renderer and DOMPurify SVG sanitizer for Waylode.
 *
 * Security boundaries:
 *  - Mermaid runs locally from the bundled package (no CDN requests, CSP stays `script-src 'self'`).
 *  - Configured with `securityLevel: "strict"` and `startOnLoad: false`.
 *  - Every generated SVG passes through {@link sanitizeMermaidSvg} (DOMPurify + strict
 *    attribute/URL verification) before touching the DOM.
 *  - Input size is bounded by {@link MERMAID_MAX_SOURCE_BYTES} (matching Rust `MAX_RENDER_BYTES`)
 *    and per-diagram execution is bounded by {@link MERMAID_RENDER_TIMEOUT_MS}.
 */

import DOMPurify from "dompurify";
import { MAX_RENDER_BYTES } from "./markdevRender";

export const MERMAID_MAX_SOURCE_BYTES = MAX_RENDER_BYTES;
export const MERMAID_RENDER_TIMEOUT_MS = 5_000;

export type MermaidTheme = "dark" | "light";

export type MermaidRenderResult =
  | { ok: true; svg: string }
  | { ok: false; error: string };

export interface MermaidPurifier {
  sanitize: (dirty: string, cfg?: Record<string, unknown>) => string;
  addHook?: (
    hook: string,
    cb: (node: Element, data: { attrName: string; attrValue: string; keepAttr: boolean }) => void,
  ) => void;
  removeHooks?: (hook: string) => void;
}

export interface MermaidEngine {
  initialize: (config: Record<string, unknown>) => void;
  render: (id: string, text: string) => Promise<{ svg: string }>;
}

export interface MermaidRenderOptions {
  theme?: MermaidTheme;
  timeoutMs?: number;
  engine?: MermaidEngine;
  purifier?: MermaidPurifier;
}

const FORBIDDEN_SVG_TAGS = [
  "script",
  "iframe",
  "object",
  "embed",
  "applet",
  "form",
  "input",
  "button",
  "a",
  "img",
  "video",
  "audio",
  "animate",
  "animatetransform",
  "animatemotion",
  "set",
  "handler",
  "listener",
  "meta",
  "link",
  "base",
];

const FORBIDDEN_SVG_ATTRS = [
  "onload",
  "onerror",
  "onclick",
  "onmouseover",
  "onmouseenter",
  "onmouseleave",
  "onfocus",
  "onblur",
  "onchange",
  "oninput",
  "onsubmit",
  "formaction",
];

/** Strict DOMPurify configuration for Mermaid SVG output. */
export const DOMPURIFY_SVG_CONFIG: Record<string, unknown> = {
  USE_PROFILES: { svg: true, svgFilters: true },
  ADD_TAGS: ["foreignObject"],
  ADD_ATTR: ["dominant-baseline", "text-anchor", "marker-end", "marker-start", "marker-mid"],
  FORBID_TAGS: FORBIDDEN_SVG_TAGS,
  FORBID_ATTR: FORBIDDEN_SVG_ATTRS,
  ALLOW_UNKNOWN_PROTOCOLS: false,
  RETURN_TRUSTED_TYPE: false,
};

const FRAGMENT_REF = /^#[A-Za-z0-9_.:-]+$/;

/** Rejects active/malicious SVG constructs before and after DOMPurify runs. */
function containsDisallowedSvgConstructs(markup: string): boolean {
  if (!markup || markup.includes("\0")) return true;
  if (/<!(?:doctype|entity)\b/i.test(markup)) return true;
  if (/<\s*(?:script|iframe|object|embed|applet|a|img|video|audio|animate|set)\b/i.test(markup)) {
    return true;
  }
  // Inline event handlers (`onload=`, `onclick=`, etc.)
  if (/\son[a-z]+\s*=/i.test(markup)) return true;
  // Active URL schemes or CSS expressions
  if (/(?:javascript|vbscript)\s*:|data\s*:\s*text\/html|expression\s*\(|@import\b|-moz-binding/i.test(markup)) {
    return true;
  }
  // Any `href` / `xlink:href` must be an internal `#fragment` reference.
  for (const match of markup.matchAll(/\b(?:xlink:)?href\s*=\s*(?:"([^"]*)"|'([^']*)')/gi)) {
    const target = (match[1] ?? match[2] ?? "").trim();
    if (!FRAGMENT_REF.test(target)) return true;
  }
  // Any `url(...)` must reference an internal `#fragment` only.
  for (const match of markup.matchAll(/url\(\s*(['"]?)([^)'"]*)\1\s*\)/gi)) {
    const target = (match[2] ?? "").trim();
    if (!FRAGMENT_REF.test(target)) return true;
  }
  return false;
}

/**
 * Sanitizes a Mermaid-generated SVG string with DOMPurify and strict allowlist checks.
 *
 * Returns `null` if the payload is empty, not a root `<svg>`, or contains active
 * content (`<script>`, `on*` handlers, `javascript:` URLs, external `<use>` or `url()`
 * references, or active `<foreignObject>` elements).
 */
export function sanitizeMermaidSvg(rawSvg: string, purifier?: MermaidPurifier): string | null {
  const trimmed = rawSvg.trim();
  if (!trimmed || containsDisallowedSvgConstructs(trimmed)) {
    return null;
  }
  if (!/^<svg\b/i.test(trimmed) || !/<\/svg>\s*$/i.test(trimmed)) {
    return null;
  }

  const activePurifier: MermaidPurifier | null =
    purifier ?? (typeof DOMPurify?.sanitize === "function" ? (DOMPurify as unknown as MermaidPurifier) : null);

  let cleaned = trimmed;
  if (activePurifier) {
    if (typeof activePurifier.addHook === "function") {
      activePurifier.addHook("uponSanitizeAttribute", (_node, data) => {
        const name = data.attrName.toLowerCase();
        const value = data.attrValue.trim();
        if (name.startsWith("on")) {
          data.keepAttr = false;
          return;
        }
        if ((name === "href" || name === "xlink:href") && !FRAGMENT_REF.test(value)) {
          data.keepAttr = false;
          return;
        }
        if (/url\(/i.test(value)) {
          for (const m of value.matchAll(/url\(\s*(['"]?)([^)'"]*)\1\s*\)/gi)) {
            if (!FRAGMENT_REF.test((m[2] ?? "").trim())) {
              data.keepAttr = false;
              return;
            }
          }
        }
      });
    }
    try {
      cleaned = String(activePurifier.sanitize(trimmed, DOMPURIFY_SVG_CONFIG)).trim();
    } finally {
      if (typeof activePurifier.removeHooks === "function") {
        activePurifier.removeHooks("uponSanitizeAttribute");
      }
    }
  }

  if (!cleaned || containsDisallowedSvgConstructs(cleaned)) {
    return null;
  }
  if (!/^<svg\b/i.test(cleaned) || !/<\/svg>\s*$/i.test(cleaned)) {
    return null;
  }
  return cleaned;
}

let cachedEnginePromise: Promise<MermaidEngine> | null = null;
let initializedTheme: MermaidTheme | null = null;

async function loadMermaidEngine(): Promise<MermaidEngine> {
  if (!cachedEnginePromise) {
    cachedEnginePromise = import("mermaid").then((mod) => mod.default as unknown as MermaidEngine);
  }
  return cachedEnginePromise;
}

function utf8ByteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

function formatMermaidError(error: unknown): string {
  const raw = error instanceof Error ? error.message : String(error ?? "");
  const firstLine = raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .find((line) => line.length > 0);
  if (!firstLine) return "Mermaid syntax error: unable to render diagram.";
  return firstLine.toLowerCase().includes("mermaid")
    ? firstLine
    : `Mermaid syntax error: ${firstLine}`;
}

function cleanupMermaidTempNode(id: string): void {
  if (typeof document === "undefined") return;
  document.getElementById(`d${id}`)?.remove();
}

/**
 * Renders Mermaid source into a sanitized SVG string with strict security,
 * input size ceiling, and bounded execution time.
 */
export async function renderMermaidDiagram(
  source: string,
  id: string,
  options: MermaidRenderOptions = {},
): Promise<MermaidRenderResult> {
  const trimmed = source.trim();
  if (!trimmed) {
    return { ok: false, error: "Mermaid syntax error: diagram block is empty." };
  }
  if (utf8ByteLength(source) > MERMAID_MAX_SOURCE_BYTES) {
    return {
      ok: false,
      error: `Mermaid diagram exceeds the ${Math.round(MERMAID_MAX_SOURCE_BYTES / 1024)} KiB render limit.`,
    };
  }

  const theme: MermaidTheme = options.theme ?? "dark";
  const timeoutMs = options.timeoutMs ?? MERMAID_RENDER_TIMEOUT_MS;

  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const engine = options.engine ?? (await loadMermaidEngine());
    if (options.engine || initializedTheme !== theme) {
      engine.initialize({
        startOnLoad: false,
        securityLevel: "strict",
        theme: theme === "light" ? "default" : "dark",
        flowchart: { htmlLabels: false },
        suppressErrorRendering: true,
      });
      if (!options.engine) initializedTheme = theme;
    }

    const renderPromise = engine.render(id, trimmed);
    const timeoutPromise = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        reject(new Error(`diagram render timed out after ${timeoutMs} ms`));
      }, timeoutMs);
    });

    const { svg } = await Promise.race([renderPromise, timeoutPromise]);
    const sanitized = sanitizeMermaidSvg(svg, options.purifier);
    if (!sanitized) {
      return {
        ok: false,
        error: "Mermaid diagram output was rejected by the SVG sanitizer.",
      };
    }
    return { ok: true, svg: sanitized };
  } catch (error) {
    cleanupMermaidTempNode(id);
    return { ok: false, error: formatMermaidError(error) };
  } finally {
    if (timer !== undefined) clearTimeout(timer);
  }
}
