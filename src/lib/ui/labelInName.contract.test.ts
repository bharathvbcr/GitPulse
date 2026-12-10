import { readFileSync } from "node:fs";
import { relative, resolve, sep } from "node:path";
import { describe, expect, it } from "vitest";
import { svelteFiles } from "../stores/sourceScan";
import { containsVisibleLabel, withLabelInName } from "./accessibleName";

const ROOT = resolve(import.meta.dirname, "../../..");

function read(rel: string): string {
  return readFileSync(resolve(ROOT, rel), "utf8");
}

export interface LabelInNameViolation {
  line: number;
  ariaLabel: string;
  visibleText: string;
  reason: string;
}

/**
 * Find the closing `>` of an opening tag starting after `<button`, respecting
 * balanced `{...}` Svelte attribute expressions and quoted strings so `=>`
 * inside event handlers never terminates the tag early.
 */
function findOpenTagEnd(source: string, start: number): number {
  let i = start;
  let quote: string | null = null;
  let braceDepth = 0;
  while (i < source.length) {
    const c = source[i];
    if (quote) {
      if (c === "\\") {
        i += 2;
        continue;
      }
      if (c === quote) quote = null;
    } else if (c === '"' || c === "'" || c === "`") {
      quote = c;
    } else if (c === "{") {
      braceDepth += 1;
    } else if (c === "}") {
      braceDepth = Math.max(0, braceDepth - 1);
    } else if (c === ">" && braceDepth === 0) {
      return i;
    }
    i += 1;
  }
  return -1;
}

/**
 * Extract the static literal value of `aria-label="..."` when the attribute
 * contains no Svelte `{...}` interpolation. Returns `null` when absent or
 * dynamic.
 */
function extractStaticAriaLabel(attrs: string): string | null {
  const match = /\baria-label\s*=\s*"([^"{}]*)"/.exec(attrs)
    ?? /\baria-label\s*=\s*'([^'{}]*)'/.exec(attrs);
  return match ? match[1] : null;
}

/**
 * Extract static visible text inside a `<button>` body, stripping HTML
 * comments, `<svg>` blocks, PascalCase icon/component self-closing tags,
 * `.sr-only` spans, `aria-hidden="true"` elements, and Svelte `{...}` blocks.
 */
function extractStaticVisibleText(body: string): { text: string; hasDynamicVisibleExpr: boolean } {
  const withoutHidden = body
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/<svg\b[\s\S]*?<\/svg>/gi, "")
    .replace(/<[A-Z][A-Za-z0-9_.]*\b[^>]*\/>/g, "")
    .replace(/<span\b[^>]*\bclass="[^"]*\bsr-only\b[^"]*"[^>]*>[\s\S]*?<\/span>/g, "")
    .replace(/<[a-z]+\b[^>]*\baria-hidden="true"[^>]*>[\s\S]*?<\/[a-z]+>/gi, "");

  const withoutControlBlocks = withoutHidden
    .replace(/\{#[a-z]+[\s\S]*?\}/g, " ")
    .replace(/\{:[a-z]+[\s\S]*?\}/g, " ")
    .replace(/\{\/[a-z]+\}/g, " ");

  const hasDynamicVisibleExpr = /\{[^}]+\}/.test(withoutControlBlocks);

  const text = withoutControlBlocks
    .replace(/\{[^}]*\}/g, " ")
    .replace(/<[^>]+>/g, " ")
    .replace(/&amp;/g, "&")
    .replace(/&nbsp;/g, " ")
    .replace(/\s+/g, " ")
    .trim();

  return { text, hasDynamicVisibleExpr };
}

/** Single-glyph or symbolic-only labels (e.g. `×`, `←`, `↑ +`, `1×`, `Aa`) are exempt from SC 2.5.3 text matching. */
function isSymbolicOnly(text: string): boolean {
  if (!text) return true;
  if (/^[×✕←→↑↓‹›+\-−?/@&•…·\s]+$/.test(text)) return true;
  if (/^\d+[:×x%]?$/.test(text) || /^%$/.test(text)) return true;
  if (text === "Aa") return true;
  return false;
}

/**
 * Scan Svelte markup for `<button>` elements whose static `aria-label`
 * contradicts or omits their visible text without an explicit
 * `<!-- label-in-name-ok: ... -->` exception comment immediately above.
 */
export function findLabelInNameViolations(
  source: string,
  options: { flagDynamicVisibleOverStatic?: boolean } = {},
): LabelInNameViolation[] {
  const violations: LabelInNameViolation[] = [];
  let idx = 0;

  while ((idx = source.indexOf("<button", idx)) !== -1) {
    const nextChar = source[idx + 7];
    if (nextChar && !/[\s>]/.test(nextChar)) {
      idx += 7;
      continue;
    }
    const openEnd = findOpenTagEnd(source, idx + 7);
    if (openEnd === -1) break;

    const attrs = source.slice(idx + 7, openEnd);
    const closeIdx = source.indexOf("</button>", openEnd + 1);
    if (closeIdx === -1) {
      idx = openEnd + 1;
      continue;
    }

    const body = source.slice(openEnd + 1, closeIdx);
    const precedingContext = source.slice(Math.max(0, idx - 220), idx);
    const hasException = /<!--\s*label-in-name-ok:[^>]*-->/.test(precedingContext);

    if (!hasException && /\baria-label\s*=/.test(attrs)) {
      const staticAria = extractStaticAriaLabel(attrs);
      const { text: staticVisible, hasDynamicVisibleExpr } = extractStaticVisibleText(body);
      const line = source.slice(0, idx).split("\n").length;

      if (staticAria !== null) {
        if (!isSymbolicOnly(staticVisible) && !containsVisibleLabel(staticAria, staticVisible)) {
          violations.push({
            line,
            ariaLabel: staticAria,
            visibleText: staticVisible,
            reason: `aria-label "${staticAria}" does not contain visible text "${staticVisible}"`,
          });
        } else if (options.flagDynamicVisibleOverStatic !== false && !staticVisible && hasDynamicVisibleExpr) {
          violations.push({
            line,
            ariaLabel: staticAria,
            visibleText: "<dynamic>",
            reason: `static aria-label "${staticAria}" overrides dynamic visible button text`,
          });
        }
      }
    }

    idx = closeIdx + 9;
  }

  return violations;
}

/**
 * Existing buttons outside the five remediated Waylode surfaces that use
 * condensed or icon-like text labels (`Prev`, `Bounds`, `Copy`, etc.) and are
 * tracked separately. Any new mismatch outside this set fails CI.
 */
const LEGACY_EXCEPTIONS = new Set<string>([
  "src/lib/components/BranchList.svelte:Merge…",
  "src/lib/components/CoverageViewer.svelte:↑ Prev",
  "src/lib/components/CoverageViewer.svelte:↓ Next",
  "src/lib/components/DiffViewer.svelte:suspects",
  "src/lib/components/SettingsModal.svelte:Copied Copy",
  "src/lib/components/TaskEditor.svelte:Copy logs",
  "src/lib/components/TerminalSession.svelte:px",
  "src/lib/components/files/HtmlPreviewViewer.svelte:Split",
  "src/lib/components/files/HtmlPreviewViewer.svelte:Copied Copy",
  "src/lib/components/files/MarkDevViewer.svelte:Copied Copy",
  "src/lib/components/files/SvgPreviewViewer.svelte:Split",
  "src/lib/components/files/SvgPreviewViewer.svelte:Copied Copy",
  "src/lib/components/files/SvgPreviewViewer.svelte:Copied URI Data URI",
  "src/lib/components/files/SvgPreviewViewer.svelte:Copied PNG PNG",
  "src/lib/components/files/SvgPreviewViewer.svelte:Open in app",
  "src/lib/components/files/SvgPreviewViewer.svelte:Bounds",
  "src/lib/components/mavi/MaviNewThread.svelte:Insert / command",
]);

describe("accessibleName helpers", () => {
  it("composes accessible names starting with the visible label", () => {
    expect(withLabelInName("GitPulse", ", choose repository")).toBe("GitPulse, choose repository");
    expect(withLabelInName("Copy prompt", "for health agent")).toBe("Copy prompt for health agent");
    expect(withLabelInName("  Turns  ", "  checkpoints ")).toBe("Turns checkpoints");
    expect(withLabelInName("History")).toBe("History");
    expect(withLabelInName("", "Refresh")).toBe("Refresh");
  });

  it("checks contiguous case-insensitive label-in-name containment", () => {
    expect(containsVisibleLabel("Copy prompt for health agent", "Copy prompt")).toBe(true);
    expect(containsVisibleLabel("Copy health agent prompt", "Copy prompt")).toBe(false);
    expect(containsVisibleLabel("Turns checkpoints", "Turns")).toBe(true);
    expect(containsVisibleLabel("Turn checkpoints", "Turns")).toBe(false);
  });
});

describe("Label-in-Name static detector", () => {
  it("flags buttons whose aria-label omits, rewords, or splits visible text", () => {
    const badMarkup = `
      <button type="button" aria-label="Turn checkpoints"><History size={13} /><span>Turns</span></button>
      <button type="button" aria-label="Copy health agent prompt">Copy prompt</button>
      <button type="button" aria-label="Choose repository"><span>{repoName}</span></button>
      <button type="button" aria-label="Archive"><Archive size={13} /><span class="tally">{archivedCount}</span></button>
    `;
    const violations = findLabelInNameViolations(badMarkup);
    expect(violations).toHaveLength(4);
    expect(violations.map((v) => v.ariaLabel)).toEqual([
      "Turn checkpoints",
      "Copy health agent prompt",
      "Choose repository",
      "Archive",
    ]);
  });

  it("allows native text with sr-only context, icon-only buttons, matching aria-labels, and approved exceptions", () => {
    const goodMarkup = `
      <button type="button"><History size={13} aria-hidden="true" /><span class="sr-only sm:not-sr-only">Turns</span><span class="sr-only"> checkpoints</span></button>
      <button type="button" aria-label="Close dialog"><X size={14} /></button>
      <button type="button" aria-label="Open in browser">Open in browser</button>
      <!-- label-in-name-ok: intentional shorthand -->
      <button type="button" aria-label="Reset zoom to 100%">1:1</button>
    `;
    expect(findLabelInNameViolations(goodMarkup)).toEqual([]);
  });
});

describe("remediated Waylode surfaces follow native button text + sr-only conventions", () => {
  it("CommandPalette option buttons rely on native text and hide decorative icons", () => {
    const src = read("src/lib/components/CommandPalette.svelte");
    const start = src.indexOf('data-testid="palette-option"');
    expect(start).toBeGreaterThan(-1);
    const openStart = src.lastIndexOf("<button", start);
    const closeEnd = src.indexOf("</button>", start);
    const snippet = src.slice(openStart, closeEnd + 9);
    expect(snippet).not.toContain("aria-label=");
    expect(snippet).not.toContain("aria-describedby=");
    expect(snippet).toContain('class="palette-icon" aria-hidden="true"');
    expect(snippet).toContain('ArrowRight size={13} aria-hidden="true"');
  });

  it("StatusPopover repo switcher, working-tree metrics, and stashes use native text + sr-only", () => {
    const src = read("src/lib/desktop/StatusPopover.svelte");
    for (const testId of ["status-repo-switcher", "status-metric-", "status-stashes"]) {
      const start = src.indexOf(testId);
      expect(start, testId).toBeGreaterThan(-1);
      const openStart = src.lastIndexOf("<button", start);
      const closeEnd = src.indexOf("</button>", start);
      const snippet = src.slice(openStart, closeEnd + 9);
      expect(snippet, testId).not.toContain("aria-label=");
      expect(snippet, testId).toContain('class="sr-only"');
    }
    expect(src).toContain('<span class="sr-only">, choose repository</span>');
    expect(src).toContain('<strong aria-hidden="true">—</strong>{" "}<span class="sr-only">Unknown</span>');
  });

  it("TaskBoard Inbox and Archive toggles place sr-only labels before numeric badges", () => {
    const src = read("src/lib/components/TaskBoard.svelte");
    for (const [testId, label] of [
      ["task-inbox-btn", "Inbox"],
      ["task-archive-btn", "Archive"],
    ] as const) {
      const start = src.indexOf(`data-testid="${testId}"`);
      expect(start, testId).toBeGreaterThan(-1);
      const openStart = src.lastIndexOf("<button", start);
      const closeEnd = src.indexOf("</button>", start);
      const snippet = src.slice(openStart, closeEnd + 9);
      expect(snippet, testId).not.toContain("aria-label=");
      expect(snippet, testId).toContain(`<span class="sr-only">${label}</span>`);
    }
  });

  it("DiffViewer History and Turns buttons keep accessible names at narrow viewports", () => {
    const src = read("src/lib/components/DiffViewer.svelte");
    for (const testId of ["diff-history-toggle", "diff-turns-toggle"]) {
      const start = src.indexOf(`data-testid="${testId}"`);
      expect(start, testId).toBeGreaterThan(-1);
      const openStart = src.lastIndexOf("<button", start);
      const closeEnd = src.indexOf("</button>", start);
      const snippet = src.slice(openStart, closeEnd + 9);
      expect(snippet, testId).not.toContain("aria-label=");
      expect(snippet, testId).not.toContain("hidden sm:inline");
      expect(snippet, testId).toContain("sr-only sm:not-sr-only");
    }
    expect(src).toContain('<span class="sr-only sm:not-sr-only">Turns</span>{" "}<span class="sr-only">checkpoints</span>');
  });

  it("HealthPanel copy prompt button appends sr-only context instead of overriding aria-label", () => {
    const src = read("src/lib/components/HealthPanel.svelte");
    const start = src.indexOf('data-testid="health-copy-prompt"');
    expect(start).toBeGreaterThan(-1);
    const openStart = src.lastIndexOf("<button", start);
    const closeEnd = src.indexOf("</button>", start);
    const snippet = src.slice(openStart, closeEnd + 9);
    expect(snippet).not.toContain("aria-label=");
    expect(snippet).toContain('{" "}<span class="sr-only">for health agent</span>');
  });

  it("has no unapproved static aria-label contradictions across Svelte buttons", () => {
    const unexpected: string[] = [];
    for (const fullPath of svelteFiles(resolve(ROOT, "src"))) {
      const rel = relative(ROOT, fullPath).split(sep).join("/");
      const src = readFileSync(fullPath, "utf8");
      const violations = findLabelInNameViolations(src, { flagDynamicVisibleOverStatic: false });
      for (const v of violations) {
        const key = `${rel}:${v.visibleText}`;
        if (!LEGACY_EXCEPTIONS.has(key)) {
          unexpected.push(`${rel}:${v.line}: ${v.reason}`);
        }
      }
    }
    expect(unexpected).toEqual([]);
  });
});
