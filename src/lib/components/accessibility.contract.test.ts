import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { parse } from "svelte/compiler";
import { describe, expect, it } from "vitest";
import { wallClockBudget } from "../testing/wallClock";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

describe("modal accessible-name contract", () => {
  it.each([
    ["CloneModal.svelte", "clone-modal-title"],
    ["RebaseModal.svelte", "rebase-modal-title"],
    ["CommandPalette.svelte", "command-palette-title"],
    ["SettingsModal.svelte", "settings-modal-title"],
    ["QuickEnhanceSheet.svelte", "quick-enhance-title"],
    ["BranchCleanupModal.svelte", "deadbranch-title"],
  ])("gives %s a title referenced by its dialog", (file, titleId) => {
    const text = source(file);
    expect(text).toContain(`aria-labelledby="${titleId}"`);
    expect(text).toContain(`id="${titleId}"`);
  });
});

describe("segmented-control semantics", () => {
  it("announces diff layout as a pressed-button group", () => {
    const text = source("DiffViewer.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Diff layout"');
    expect(text).toContain('aria-pressed={viewMode === "unified"}');
    expect(text).toContain('aria-pressed={viewMode === "split"}');
  });

  it("announces health filters as a pressed-button group", () => {
    const text = source("HealthPanel.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Vulnerability scope"');
    expect(text).toContain('aria-pressed={filter === "all"}');
    expect(text).toContain('aria-pressed={filter === "direct"}');
  });

  it("announces Markdown modes as a pressed-button group", () => {
    // Manvi's pane switcher was the other group here; its cards now live on
    // Overview, Remote and Settings, so it has no modes left to announce.
    const markdev = source("files/MarkDevViewer.svelte");
    expect(markdev).toContain('class="gp-segmented" role="group" aria-label="Markdown view"');
    expect(markdev).toContain('aria-pressed={viewMode === "rendered"}');
    expect(markdev).toContain('aria-pressed={viewMode === "split"}');
    expect(markdev).toContain('aria-pressed={viewMode === "raw"}');
  });

  it("announces dock sections as a pressed-button group", () => {
    // The Dock's section switcher (Shell / Agents / Console, then the Explorer
    // toggle) replaced the two-mode switcher. Still a pressed-button group,
    // never a tablist: the session strip below it is already the tablist.
    const text = source("DockHeader.svelte");
    expect(text).toContain('role="group" aria-label="Dock section"');
    expect(text).toContain('<div class="gp-segmented shrink-0">');
    expect(text).toContain("aria-pressed={pressed(entry.id)}");
    expect(text).toContain('return id === "files" ? explorerOpen : section === id;');
    expect(text).not.toContain('role="tablist"');
    expect(source("TerminalPanel.svelte")).not.toContain('role="tablist" aria-label="Dock section"');
  });

  it("announces image comparison modes as a pressed-button group", () => {
    const text = source("ImageDiffViewer.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Image comparison mode"');
    expect(text).toContain('aria-pressed={mode === "2up"}');
    expect(text).toContain('aria-pressed={mode === "swipe"}');
    expect(text).toContain('aria-pressed={mode === "onion"}');
    expect(text).toContain('aria-label="Swipe comparison divider"');
    expect(text).toContain('aria-label="After-image opacity"');
    expect(text).toContain('alt={`Before version of ${filePath}`}');
    expect(text).toContain('alt={`After version of ${filePath}`}');
  });
});

interface AstAttribute {
  type: string;
  name?: string;
  value?: unknown;
}

interface AstNode {
  type: string;
  name?: string;
  start?: number;
  end?: number;
  raw?: string;
  attributes?: AstAttribute[];
  [key: string]: unknown;
}

function listSvelteFiles(dir: string): string[] {
  const results: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const fullPath = join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...listSvelteFiles(fullPath));
    } else if (entry.name.endsWith(".svelte")) {
      results.push(fullPath);
    }
  }
  return results.sort();
}

function getAttr(node: AstNode, name: string): AstAttribute | undefined {
  return node.attributes?.find((attr) => attr.type === "Attribute" && attr.name === name);
}

function attrText(attr: AstAttribute | undefined, text: string): string | null {
  if (!attr) return null;
  if (attr.value === true) return "";
  if (Array.isArray(attr.value)) {
    return attr.value
      .map((part: AstNode) =>
        part.type === "Text"
          ? (part.raw ?? "")
          : text.slice(part.start ?? 0, part.end ?? 0),
      )
      .join("");
  }
  if (attr.value && typeof attr.value === "object") {
    const expr = attr.value as AstNode;
    return text.slice(expr.start ?? 0, expr.end ?? 0);
  }
  return null;
}

function normalizeExpr(raw: string | null): string | null {
  if (raw == null) return null;
  let value = raw.trim();
  if (value.startsWith("{") && value.endsWith("}")) {
    value = value.slice(1, -1).trim();
  }
  return value || null;
}

function hasLabelContent(node: AstNode): boolean {
  if (node.type === "Text" && (node.raw ?? "").trim().length > 0) return true;
  if (node.type === "ExpressionTag") return true;
  if (
    node.type === "RegularElement" &&
    (node.name === "input" || node.name === "select" || node.name === "textarea")
  ) {
    return false;
  }
  for (const [key, val] of Object.entries(node)) {
    if (key === "attributes") continue;
    if (Array.isArray(val) && val.some((child) => child && typeof child === "object" && "type" in child && hasLabelContent(child as AstNode))) {
      return true;
    }
    if (val && typeof val === "object" && "type" in val && hasLabelContent(val as AstNode)) {
      return true;
    }
  }
  return false;
}

const FORM_CONTROL_TAG_RE = /<(?:input|select|textarea)\b/i;
const TOP_LEVEL_SCRIPT_OR_STYLE_RE = /^<(script|style)\b[^>]*>([\s\S]*?)^<\/\1>/gim;
const FORM_SCAN_TIMEOUT_MS = wallClockBudget(30_000);

function parseTemplateFragment(text: string): { fragment: AstNode } {
  // Blank out top-level <script> and <style> bodies while preserving byte offsets
  // and newlines so svelte/compiler only parses template markup (ast.fragment).
  const stripped = text.replace(TOP_LEVEL_SCRIPT_OR_STYLE_RE, (match, _tag, body: string) => {
    const openEnd = match.indexOf(">") + 1;
    const closeStart = match.lastIndexOf("</");
    return match.slice(0, openEnd) + body.replace(/[^\n]/g, " ") + match.slice(closeStart);
  });
  try {
    return parse(stripped, { modern: true }) as unknown as { fragment: AstNode };
  } catch {
    return parse(text, { modern: true }) as unknown as { fragment: AstNode };
  }
}

describe("form-control accessible-name contract", { timeout: FORM_SCAN_TIMEOUT_MS }, () => {
  it("gives every visible <input>, <select>, and <textarea> in src/lib/components a programmatic accessible name", () => {
    const violations: string[] = [];

    for (const file of listSvelteFiles(here)) {
      const text = readFileSync(file, "utf8");
      if (!FORM_CONTROL_TAG_RE.test(text)) continue;

      const rel = relative(here, file).replaceAll("\\", "/");
      const ast = parseTemplateFragment(text);

      const labelForTargets = new Set<string>();
      const collectLabels = (node: AstNode) => {
        if (node.type === "RegularElement" && node.name === "label") {
          const target = normalizeExpr(attrText(getAttr(node, "for"), text));
          if (target) labelForTargets.add(target);
        }
        for (const val of Object.values(node)) {
          if (Array.isArray(val)) {
            for (const child of val) {
              if (child && typeof child === "object" && "type" in child) {
                collectLabels(child as AstNode);
              }
            }
          } else if (val && typeof val === "object" && "type" in val) {
            collectLabels(val as AstNode);
          }
        }
      };
      collectLabels(ast.fragment);

      const visit = (node: AstNode, wrappingLabel: AstNode | null) => {
        const nextLabel =
          node.type === "RegularElement" && node.name === "label" ? node : wrappingLabel;

        if (
          node.type === "RegularElement" &&
          (node.name === "input" || node.name === "select" || node.name === "textarea")
        ) {
          const typeValue = attrText(getAttr(node, "type"), text)?.trim();
          const ariaHidden = normalizeExpr(attrText(getAttr(node, "aria-hidden"), text));
          if (!(node.name === "input" && typeValue === "hidden") && ariaHidden !== "true") {
            const ariaLabel = attrText(getAttr(node, "aria-label"), text)?.trim();
            const ariaLabelledby = attrText(getAttr(node, "aria-labelledby"), text)?.trim();
            const idValue = normalizeExpr(attrText(getAttr(node, "id"), text));
            const hasForLabel = idValue !== null && labelForTargets.has(idValue);
            const hasWrappingLabel = wrappingLabel !== null && hasLabelContent(wrappingLabel);

            if (!ariaLabel && !ariaLabelledby && !hasForLabel && !hasWrappingLabel) {
              const line = text.slice(0, node.start ?? 0).split("\n").length;
              violations.push(`${rel}:${line} <${node.name}> is missing an accessible name`);
            }
          }
        }

        for (const val of Object.values(node)) {
          if (Array.isArray(val)) {
            for (const child of val) {
              if (child && typeof child === "object" && "type" in child) {
                visit(child as AstNode, nextLabel);
              }
            }
          } else if (val && typeof val === "object" && "type" in val) {
            visit(val as AstNode, nextLabel);
          }
        }
      };
      visit(ast.fragment, null);
    }

    expect(violations).toEqual([]);
  });

  it("pairs TerminalSettingsSection controls with semantic <label for> elements and aria-valuetext", () => {
    const text = source("settings/TerminalSettingsSection.svelte");
    expect(text).toContain("$props.id()");
    expect(text).toContain("for={`${uid}-launcher`}");
    expect(text).toContain("id={`${uid}-launcher`}");
    expect(text).toContain("for={`${uid}-font-size`}");
    expect(text).toContain("id={`${uid}-font-size`}");
    expect(text).toContain("aria-valuetext={`${$interfaceStore.terminalFontSize}px`}");
    expect(text).toContain("for={`${uid}-shell-scrollback`}");
    expect(text).toContain("id={`${uid}-shell-scrollback`}");
    expect(text).toContain("for={`${uid}-agent-scrollback`}");
    expect(text).toContain("id={`${uid}-agent-scrollback`}");
  });
});
