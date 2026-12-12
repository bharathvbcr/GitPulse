import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { render } from "svelte/server";
import { get, writable } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { dropElements, stripMarkupComments, stripMarkupTags } from "../dom/markupText";
import { hasLabelInName, startsWithVisibleLabel } from "../ui/accessibleName";
import { hostLoadStatusFixture } from "../../../harness/hostLoadFixture";
import {
  publishHostLoadPulseForTests,
  pulseOf,
  resetHostLoadForTests,
} from "../stores/hostLoadStore";
import { harnessStore, type HarnessStatus } from "../stores/harnessStore";
import type { VisualCommitRow } from "../canvas/GraphRenderer";
import HostLoadSegment from "./HostLoadSegment.svelte";
import HarnessBadge from "./HarnessBadge.svelte";
import CommitRow from "./CommitRow.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const srcRoot = join(here, "..", "..");
const source = (path: string) => readFileSync(join(here, path), "utf8");

function decodeHtmlEntities(text: string): string {
  return text
    .replaceAll("&quot;", '"')
    .replaceAll("&#39;", "'")
    .replaceAll("&lt;", "<")
    .replaceAll("&gt;", ">")
    .replaceAll("&amp;", "&");
}

function readAttribute(openTag: string, name: string): string | null {
  const needle = `${name}="`;
  const idx = openTag.indexOf(needle);
  if (idx === -1) return null;
  const start = idx + needle.length;
  const end = openTag.indexOf('"', start);
  if (end === -1) return null;
  return decodeHtmlEntities(openTag.slice(start, end));
}

/**
 * Strips elements whose `class` attribute contains the standalone `sr-only`
 * utility (never visually rendered), while keeping responsive variants like
 * `max-[1099px]:sr-only` that are visible at desktop widths.
 */
function stripSrOnlySpans(html: string): string {
  let out = html;
  let from = 0;
  for (;;) {
    const start = out.indexOf("<span", from);
    if (start === -1) return out;
    const gt = out.indexOf(">", start + 5);
    if (gt === -1) return out;
    const openTag = out.slice(start, gt + 1);
    const cls = readAttribute(openTag, "class") ?? "";
    const tokens = cls.split(/\s+/);
    if (!tokens.includes("sr-only")) {
      from = gt + 1;
      continue;
    }
    const close = out.indexOf("</span>", gt + 1);
    if (close === -1) return out.slice(0, start);
    out = out.slice(0, start) + out.slice(close + "</span>".length);
    from = start;
  }
}

interface RenderedButton {
  openTag: string;
  ariaLabel: string | null;
  ariaDescribedBy: string | null;
  visibleText: string;
}

/** Extracts every `<button>...</button>` from SSR HTML using scan-based helpers. */
function extractRenderedButtons(html: string): RenderedButton[] {
  const clean = stripMarkupComments(html);
  const out: RenderedButton[] = [];
  let i = 0;
  while (i < clean.length) {
    const start = clean.indexOf("<button", i);
    if (start === -1) break;
    const afterName = clean[start + "<button".length];
    if (afterName !== undefined && /[A-Za-z0-9-]/.test(afterName)) {
      i = start + "<button".length;
      continue;
    }
    const gt = clean.indexOf(">", start + "<button".length);
    if (gt === -1) break;
    const close = clean.indexOf("</button>", gt + 1);
    if (close === -1) break;
    const openTag = clean.slice(start, gt + 1);
    const inner = clean.slice(gt + 1, close);
    const withoutSvg = dropElements(inner, "svg");
    const withoutSrOnly = stripSrOnlySpans(withoutSvg);
    const visibleText = decodeHtmlEntities(stripMarkupTags(withoutSrOnly, " "))
      .replace(/\s+/g, " ")
      .trim();
    out.push({
      openTag,
      ariaLabel: readAttribute(openTag, "aria-label"),
      ariaDescribedBy: readAttribute(openTag, "aria-describedby"),
      visibleText,
    });
    i = close + "</button>".length;
  }
  return out;
}

function assertRenderedButtonsLabelInName(html: string, label: string): RenderedButton[] {
  const buttons = extractRenderedButtons(html);
  expect(buttons.length, `${label} should render at least one button`).toBeGreaterThan(0);
  for (const btn of buttons) {
    if (!btn.ariaLabel || !btn.visibleText) continue;
    expect(
      hasLabelInName(btn.visibleText, btn.ariaLabel),
      `${label}: aria-label "${btn.ariaLabel}" omits visible text "${btn.visibleText}"`,
    ).toBe(true);
    expect(
      startsWithVisibleLabel(btn.visibleText, btn.ariaLabel),
      `${label}: aria-label "${btn.ariaLabel}" must start with visible text "${btn.visibleText}"`,
    ).toBe(true);
  }
  return buttons;
}

function findSvelteOpenTagEnd(sourceText: string, from: number): number {
  let i = from;
  let braceDepth = 0;
  let quote: '"' | "'" | null = null;
  while (i < sourceText.length) {
    const ch = sourceText[i];
    if (quote !== null) {
      if (ch === "\\" && i + 1 < sourceText.length) {
        i += 2;
        continue;
      }
      if (ch === quote) quote = null;
      i += 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === "{") {
      braceDepth += 1;
    } else if (ch === "}") {
      if (braceDepth > 0) braceDepth -= 1;
    } else if (ch === ">" && braceDepth === 0) {
      return i;
    }
    i += 1;
  }
  return -1;
}

function collectSvelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    const stat = statSync(full);
    if (stat.isDirectory()) {
      out.push(...collectSvelteFiles(full));
    } else if (entry.endsWith(".svelte")) {
      out.push(full);
    }
  }
  return out;
}

function walkSvelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "a11y") continue;
      out.push(...walkSvelteFiles(full));
    } else if (entry.isFile() && entry.name.endsWith(".svelte")) {
      out.push(relative(here, full).replace(/\\/g, "/"));
    }
  }
  return out.sort();
}

describe("modal accessible-name contract", () => {
  it("gives CommandPalette.svelte a title referenced by its dialog", () => {
    const text = source("CommandPalette.svelte");
    expect(text).toContain('aria-labelledby="command-palette-title"');
    expect(text).toContain('id="command-palette-title"');
  });

  it.each([
    "CloneModal.svelte",
    "RebaseModal.svelte",
    "SettingsModal.svelte",
    "QuickEnhanceSheet.svelte",
    "BranchCleanupModal.svelte",
  ])("%s delegates accessible naming to Dialog.svelte", (file) => {
    const text = source(file);
    expect(text).toContain('import Dialog from "./Dialog.svelte"');
    expect(text).toContain("<Dialog");
    expect(text).toMatch(/title=|\{#snippet title\(\)\}/);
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

function sampleCommitRow(): VisualCommitRow {
  return {
    id: "a1b2c3d4e5f678901234567890abcdef12345678",
    message: "feat: enforce label-in-name parity",
    author_name: "Ada Lovelace",
    author_email: "ada@example.com",
    timestamp: 1_700_000_000,
    parents: [],
    lane: 0,
    color: "#3b82f6",
    lines: [],
    isMerge: false,
    isHead: false,
    refs: [],
  } as unknown as VisualCommitRow;
}

describe("WCAG 2.2 SC 2.5.3 label-in-name guardrail", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    resetHostLoadForTests();
  });

  it("enforces label-in-name parity for rendered HostLoadSegment buttons across modes", () => {
    const basePulse = pulseOf(hostLoadStatusFixture());
    publishHostLoadPulseForTests(basePulse);
    for (const detail of ["full", "compact"] as const) {
      const { body } = render(HostLoadSegment, { props: { detail } });
      const buttons = assertRenderedButtonsLabelInName(body, `HostLoadSegment(${detail})`);
      const trigger = buttons.find((b) => b.openTag.includes('data-testid="status-host-load"'));
      expect(trigger?.ariaDescribedBy).toBeTruthy();
      expect(body).toContain(`id="${trigger!.ariaDescribedBy}" class="sr-only"`);
    }

    publishHostLoadPulseForTests({
      ...basePulse,
      snapshot_seq: 999,
      level: "critical",
      pressure: "critical",
    });
    for (const detail of ["full", "minimal"] as const) {
      const { body } = render(HostLoadSegment, { props: { detail } });
      assertRenderedButtonsLabelInName(body, `HostLoadSegment(${detail}, critical)`);
    }
  });

  it("enforces label-in-name parity for rendered HarnessBadge chips across states and variants", () => {
    const statuses: Array<HarnessStatus | null> = [
      { available: true, version: "0.1.0", binary: "/usr/local/bin/manvi", error: null, error_code: null } as unknown as HarnessStatus,
      { available: false, version: null, binary: null, error: "not installed", error_code: "not_installed" } as unknown as HarnessStatus,
      { available: false, version: null, binary: null, error: "timeout", error_code: "timeout" } as unknown as HarnessStatus,
      null,
    ];
    for (const harness of statuses) {
      for (const variant of ["full", "compact"] as const) {
        vi.restoreAllMocks();
        const state = writable({ ...get(harnessStore), harness });
        vi.spyOn(harnessStore, "subscribe").mockImplementation(state.subscribe);
        const { body } = render(HarnessBadge, { props: { variant, open: false } });
        assertRenderedButtonsLabelInName(body, `HarnessBadge(${variant})`);
      }
    }
  });

  it("enforces label-in-name parity for rendered CommitRow copy SHA buttons", () => {
    const row = sampleCommitRow();
    for (const density of ["spacious", "compact"] as const) {
      const { body } = render(CommitRow, { props: { row, density } });
      const buttons = assertRenderedButtonsLabelInName(body, `CommitRow(${density})`);
      const shaBtn = buttons.find((b) => b.visibleText === row.id.substring(0, 7));
      expect(shaBtn?.ariaLabel).toBe(`${row.id.substring(0, 7)}, copy full SHA`);
      expect(shaBtn?.ariaDescribedBy).toBeTruthy();
      expect(body).toContain(`id="${shaBtn!.ariaDescribedBy}" class="sr-only">Full SHA ${row.id}</span>`);
    }
  });

  it("verifies all 8 target components use accessibleName and compliant descriptions", () => {
    const terminalPill = source("TerminalPill.svelte");
    expect(terminalPill).toContain('from "../ui/accessibleName"');
    expect(terminalPill).toContain('accessibleName(');
    expect(terminalPill).not.toContain("`Dock, ${terminalPill.summary}");

    const terminalPanel = source("TerminalPanel.svelte");
    expect(terminalPanel).toContain('from "../ui/accessibleName"');
    expect(terminalPanel).toContain('accessibleName(nextLauncher === "file" ? "Files" : launcherLabel(nextLauncher), "new session type")');
    expect(terminalPanel).not.toContain('aria-label="New session type"');

    const terminalSession = source("TerminalSession.svelte");
    expect(terminalSession).toContain('from "../ui/accessibleName"');
    expect(terminalSession).toContain('aria-label={accessibleName(`${fontSize}px`, "reset terminal text size")}');
    expect(terminalSession).not.toContain('aria-label="Reset terminal text size"');

    const hostLoad = source("HostLoadSegment.svelte");
    expect(hostLoad).toContain('from "../ui/accessibleName"');
    expect(hostLoad).toContain('aria-label={accessibleName(bar.visibleTokens, "host metrics")}');
    expect(hostLoad).toContain("aria-describedby={summaryId}");

    const harnessBadge = source("HarnessBadge.svelte");
    expect(harnessBadge).toContain('from "../ui/accessibleName"');
    // The name starts with the visible face; a governance warning is appended
    // to the state word, never substituted for the visible text.
    expect(harnessBadge).toMatch(/accessibleName\(\s*\["Manvi", closedFace\],\s*governance\.hasWarning \? `\$\{harnessStateWord\} — \$\{governance\.summary\}` : harnessStateWord,\s*\)/);
    expect(harnessBadge).not.toContain('aria-hidden="true" data-manvi-cloud');

    const fileTree = source("files/FileTreePanel.svelte");
    expect(fileTree).toContain('from "../../ui/accessibleName"');
    expect(fileTree).toContain("aria-label={accessibleName([scope.mark, count, scope.label])}");
    expect(fileTree).not.toContain('<span class="font-semibold" aria-hidden="true">{scope.mark}</span>');
    expect(fileTree).not.toContain('<span class="font-sans @max-[16rem]:hidden" aria-hidden="true">{scope.label}</span>');

    const commitRow = source("CommitRow.svelte");
    expect(commitRow).toContain('from "../ui/accessibleName"');
    expect(commitRow).toContain('aria-label={accessibleName(shortSha, "copy full SHA")}');
    expect(commitRow).toContain("aria-describedby={shaDescId}");

    const commitDetails = source("CommitDetails.svelte");
    expect(commitDetails).toContain('from "../ui/accessibleName"');
    expect(commitDetails).toContain('aria-label={accessibleName(shortHash(selectedCommit.id, 8), "copy full SHA")}');
    expect(commitDetails).toContain("aria-describedby={shaDescId}");
  });

  it("flags conflicting static aria-label overrides on buttons with static visible text", () => {
    const violations: string[] = [];
    for (const file of collectSvelteFiles(here)) {
      const rel = file.slice(here.length + 1);
      const text = stripMarkupComments(readFileSync(file, "utf8"));
      let i = 0;
      while (i < text.length) {
        const start = text.indexOf("<button", i);
        if (start === -1) break;
        const after = text[start + "<button".length];
        if (after !== undefined && /[A-Za-z0-9-]/.test(after)) {
          i = start + "<button".length;
          continue;
        }
        const gt = findSvelteOpenTagEnd(text, start + "<button".length);
        if (gt === -1) break;
        const close = text.indexOf("</button>", gt + 1);
        if (close === -1) break;
        const openTag = text.slice(start, gt + 1);
        const inner = text.slice(gt + 1, close);
        i = close + "</button>".length;

        const ariaLabel = readAttribute(openTag, "aria-label");
        // Skip dynamic expressions in aria-label or button body — those are
        // covered by rendered-component tests above.
        if (!ariaLabel || ariaLabel.includes("{") || inner.includes("{")) continue;
        const withoutSvg = dropElements(inner, "svg");
        const withoutSrOnly = stripSrOnlySpans(withoutSvg);
        const visibleText = decodeHtmlEntities(stripMarkupTags(withoutSrOnly, " "))
          .replace(/\s+/g, " ")
          .trim();
        if (!visibleText) continue;
        if (!hasLabelInName(visibleText, ariaLabel)) {
          violations.push(`${rel}: aria-label="${ariaLabel}" omits visible "${visibleText}"`);
        }
      }
    }
    // Pre-existing symbolic glyphs / grandfathered controls outside the 8
    // audited components. Do not add new entries — fix the aria-label instead.
    const grandfathered = [
      'TerminalPanel.svelte: aria-label="Close split view" omits visible "1×"',
      'TerminalSession.svelte: aria-label="Match case" omits visible "Aa"',
    ];
    expect(violations.sort()).toEqual(grandfathered.sort());
  });
});

function walkAllSvelteFilesAbsolute(dir: string): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...walkAllSvelteFilesAbsolute(full));
    } else if (entry.isFile() && entry.name.endsWith(".svelte")) {
      files.push(full);
    }
  }
  return files.sort();
}

interface AriaControlsOccurrence {
  file: string;
  line: number;
  value: string;
}

function extractAriaControls(file: string, content: string): AriaControlsOccurrence[] {
  // Strip HTML comments while preserving newlines so line numbers remain accurate.
  const stripped = content.replace(/<!--[\s\S]*?-->/g, (m) => m.replace(/[^\n]/g, " "));
  const results: AriaControlsOccurrence[] = [];
  const token = "aria-controls=";
  let index = 0;

  while ((index = stripped.indexOf(token, index)) !== -1) {
    const start = index + token.length;
    const line = stripped.slice(0, index).split("\n").length;
    const opener = stripped[start];
    let end = start;

    if (opener === '"' || opener === "'") {
      end = stripped.indexOf(opener, start + 1);
      end = end === -1 ? stripped.length : end + 1;
    } else if (opener === "{") {
      let depth = 0;
      for (let i = start; i < stripped.length; i++) {
        const ch = stripped[i];
        if (ch === "{") depth++;
        else if (ch === "}") {
          depth--;
          if (depth === 0) {
            end = i + 1;
            break;
          }
        }
      }
      if (end === start) end = stripped.length;
    }

    results.push({ file, line, value: stripped.slice(start, end) });
    index = end;
  }

  return results;
}

/**
 * Unconditional `aria-controls` bindings whose controlled target is permanently
 * mounted in the DOM (e.g. toggled via `hidden` rather than `{#if}`), or is a
 * tab/combobox/prop-forwarding helper whose target panel is always present.
 *
 * Every other `aria-controls` binding in `src/lib/components/` must include a
 * conditional `undefined` branch (`open ? id : undefined`) so Svelte removes
 * the attribute while the controlled element is unmounted (WCAG 2.2 SC 4.1.2).
 */
const PERMANENTLY_MOUNTED_ARIA_CONTROLS = new Set<string>([
  // Permanently mounted `hidden` containers:
  "health/HealthSection.svelte::{bodyId}",
  'health/TerminalIncidentsSection.svelte::"host-body-terminal-incidents"',
  'TaskAgentPanel.svelte::"task-agent-launch"',
  'TaskEditor.svelte::"task-assist-body-{id}"',
  'TaskEditor.svelte::"task-logs-body-{id}"',
  // Always-mounted tab panels & open-only modal combobox listbox:
  "CommandPalette.svelte::{listboxId}",
  "FileViewer.svelte::{EDITOR_PANE_ID}",
  'SettingsModal.svelte::"settings-panel-{entry.id}"',
  "TaskBoard.svelte::{TASK_EDITOR_PANE_ID}",
  "TerminalPanel.svelte::{`terminal-pane-${tab.id}`}",
  // Tablist helpers forwarding `aria-controls` from tab prop builders:
  'SidebarViewSwitch.svelte::{props["aria-controls"]}',
  'TaskEditor.svelte::{props["aria-controls"]}',
  'ViewSectionTabs.svelte::{props["aria-controls"]}',
]);

describe("aria-controls target-existence contract", () => {
  it("guards every conditionally mounted aria-controls binding with an undefined branch", () => {
    const violations: string[] = [];
    const seenAllowlisted = new Set<string>();

    for (const fullPath of walkAllSvelteFilesAbsolute(here)) {
      const relPath = relative(here, fullPath).replaceAll("\\", "/");
      const text = readFileSync(fullPath, "utf8");
      for (const hit of extractAriaControls(relPath, text)) {
        const key = `${hit.file}::${hit.value}`;
        if (PERMANENTLY_MOUNTED_ARIA_CONTROLS.has(key)) {
          seenAllowlisted.add(key);
          continue;
        }
        const hasUndefinedBranch = hit.value.startsWith("{") && /:\s*undefined\b/.test(hit.value);
        if (!hasUndefinedBranch) {
          violations.push(`${hit.file}:${hit.line} aria-controls=${hit.value}`);
        }
      }
    }

    expect(violations).toEqual([]);
    expect([...PERMANENTLY_MOUNTED_ARIA_CONTROLS].filter((k) => !seenAllowlisted.has(k))).toEqual([]);
  });
});

describe("shared form primitives and accessible control labels", () => {
  it("FormField enforces Named | Anonymous labeling with $props.id() and aria-describedby", () => {
    const text = source("FormField.svelte");
    expect(text).toContain("type Named = {");
    expect(text).toContain("type Anonymous = {");
    expect(text).toContain("const uid = $props.id();");
    expect(text).toContain("for={fieldId}");
    expect(text).toContain("id={descriptionId}");
    expect(text).toContain('class="sr-only"');
  });

  it("SettingRow pairs a clickable <label for> and description with $props.id()", () => {
    const text = source("SettingRow.svelte");
    expect(text).toContain("const uid = $props.id();");
    expect(text).toContain("for={rowId}");
    expect(text).toContain("id={descriptionId}");
  });

  it("TerminalSettingsSection uses SettingRow and Slider with no raw range input", () => {
    const text = source("settings/TerminalSettingsSection.svelte");
    expect(text).toContain('import SettingRow from "../SettingRow.svelte";');
    expect(text).toContain('import Slider from "../Slider.svelte";');
    expect(text).toContain('<SettingRow\n      label="Default new tab"');
    expect(text).toMatch(/<Slider\s+label="Terminal font size"/);
    expect(text).toContain("format={(n) => `${n}px`}");
    expect(text).not.toContain('type="range"');
  });

  it("multi-field forms provide persistent visible labels through FormField", () => {
    // The add-worktree form lives in its own modal.
    const worktrees = source("CreateWorktreeModal.svelte");
    expect(worktrees).toContain('<FormField label="Worktree path">');
    expect(worktrees).toContain('<FormField label="New branch"');
    expect(worktrees).toContain('<FormField label="Start point"');
    expect(worktrees).toContain('<FormField label="Sparse checkout paths">');

    const profiles = source("settings/ProfilesSettingsSection.svelte");
    expect(profiles).toContain('<FormField label="Profile name">');
    expect(profiles).toContain('<FormField label="Exported profile JSON">');
    expect(profiles).toContain('<FormField label="Import profile JSON">');

    const claude = source("ManviClaudeModel.svelte");
    expect(claude).toContain('import FormField from "./FormField.svelte";');
    expect(claude).toContain("Anthropic API key");

    const mods = source("settings/ModsSettingsSection.svelte");
    expect(mods).toContain('<FormField label="Mod source"');

    const keybindings = source("KeybindingsSettings.svelte");
    expect(keybindings).toContain('<FormField label="Config JSON to import">');
    expect(keybindings).toContain("aria-label={`Record shortcut for ${entry.label}`}");
  });

  it("compact single-field search, modal, task, and editor controls expose programmatic labels", () => {
    expect(source("BranchList.svelte")).toContain('aria-label="Filter branches"');
    expect(source("ShortcutsModal.svelte")).toContain('aria-label="Search keyboard shortcuts"');
    expect(source("TaskRelations.svelte")).toContain('aria-label="New checklist item"');
    expect(source("TaskRelations.svelte")).toContain('aria-label="Search tasks to link"');
    expect(source("PromptModal.svelte")).toContain("aria-label={options.title}");
    expect(source("files/CodeViewer.svelte")).toContain('aria-label={filePath ? `Edit ${filePath}` : "File editor"}');
  });
});

describe("label-in-name and badged icon-button contracts (WCAG 2.5.3)", () => {
  it("uses extendVisibleLabel for contextual action buttons across audited surfaces", () => {
    expect(source("CoverageAgentPrompt.svelte")).toContain('extendVisibleLabel(actionLabel, `in ${PROVIDER_LABELS[launcher]}`)');
    expect(source("CoverageAgentPrompt.svelte")).toContain('extendVisibleLabel("Copy prompt", "for coverage agent")');
    expect(source("HealthPanel.svelte")).toContain('extendVisibleLabel("Copy prompt", "for health agent")');
    expect(source("DiffViewer.svelte")).toContain('extendVisibleLabel("Turns",');
    expect(source("AgentsView.svelte")).toContain('extendVisibleLabel("Starting…", action.target.session)');
    expect(source("TaskEditor.svelte")).toContain('extendVisibleLabel(copyAgentLabel, "task packet")');
    expect(source("TaskEditor.svelte")).toContain('extendVisibleLabel("Copy logs",');
  });

  it("uses badgedIconLabel and hides count badge spans with aria-hidden in App and TaskBoard", () => {
    const app = readFileSync(join(here, "../../App.svelte"), "utf8");
    expect(app).toContain('badgedIconLabel("Open Diagnostics", diagnosticErrorCount, "error")');
    expect(app).toMatch(/diagnosticErrorCount > 99 \? "99\+" : diagnosticErrorCount/);
    const diagBtn = app.slice(app.indexOf('badgedIconLabel("Open Diagnostics"'), app.indexOf("</button>", app.indexOf('badgedIconLabel("Open Diagnostics"')));
    expect(diagBtn).toContain('aria-hidden="true"');

    const board = source("TaskBoard.svelte");
    expect(board).toContain('badgedIconLabel("Inbox", unreadError ? 0 : unread, "unread notification")');
    expect(board).toContain('badgedIconLabel("Archive", archivedCount, "archived task")');
    expect(board).toContain('<span class="gp-attention-badge bg-accent text-onAccent!" aria-hidden="true">{unread}</span>');
    expect(board).toContain('<span class="tally" aria-hidden="true">{archivedCount}</span>');
  });

  it("lets CommandPalette options derive their accessible name from natural text content", () => {
    const palette = source("CommandPalette.svelte");
    expect(palette).not.toContain("aria-label={cmd.label}");
    expect(palette).not.toContain('aria-describedby={`${idp}-description-${i}`}');
  });
});

describe("shared composite ARIA primitives contract", () => {
  it.each([
    ["RepoTabBar.svelte", "AccessibleTabList", 'role="tablist"'],
    ["TerminalPanel.svelte", "AccessibleTabList", 'role="tablist"'],
    ["BranchList.svelte", "AccessibleTree", 'role="tree"'],
    ["files/FileTreePanel.svelte", "AccessibleTree", 'role="tree"'],
    ["pulse/PulseHeatmap.svelte", "AccessibleDataGrid", 'role="gridcell"'],
    ["pulse/PulsePunchCard.svelte", "AccessibleDataGrid", 'role="gridcell"'],
  ])("migrates %s to %s with zero local %s markup", (file, primitive, forbiddenRole) => {
    const text = source(file);
    expect(text).toContain(primitive);
    expect(text).not.toContain(forbiddenRole);
  });

  it("forbids raw role=gridcell anywhere outside src/lib/components/a11y/", () => {
    const offenders = walkSvelteFiles(here).filter((file) =>
      /(?<!\[)\brole="gridcell"/.test(source(file)),
    );
    expect(offenders).toEqual([]);
  });

  it("forbids adding new raw role=tablist or role=tree outside src/lib/components/a11y/", () => {
    // Frozen legacy allowlist for pre-existing components not yet migrated.
    // Entries may only be REMOVED as components migrate to AccessibleTabList /
    // AccessibleTree — never add new components here.
    const legacyTablistFiles = new Set([
      "AgentInbox.svelte",
      "BrowserElementPicker.svelte",
      "DiffFileRail.svelte",
      "FileViewer.svelte",
      "KeybindingsSettings.svelte",
      "RemotePanel.svelte",
      "RepoMapPanel.svelte",
      "SettingsModal.svelte",
      "SidebarViewSwitch.svelte",
      "TaskBoard.svelte",
      "TaskEditor.svelte",
      "ViewSectionTabs.svelte",
      "github/PullRequestDetail.svelte",
      // Arrived with later feature work as hand-rolled tablists (no roving
      // tabindex or arrow keys). Listed so the count cannot grow; each is
      // owed a move to a11y/AccessibleTabList.
      "InvestigationWorkbench.svelte",
      "PatchDrawer.svelte",
      "PreReviewRail.svelte",
      "WorktreeSetupModal.svelte",
      "github/ReviewInspectorRail.svelte",
      "settings/AuditExportCard.svelte",
    ]);
    const legacyTreeFiles = new Set(["RepoMapPanel.svelte"]);

    const allFiles = walkSvelteFiles(here);
    const newTablistOffenders = allFiles.filter(
      (file) => !legacyTablistFiles.has(file) && /(?<!\[)\brole="tablist"/.test(source(file)),
    );
    const newTreeOffenders = allFiles.filter(
      (file) => !legacyTreeFiles.has(file) && /(?<!\[)\brole="tree"/.test(source(file)),
    );

    expect(newTablistOffenders).toEqual([]);
    expect(newTreeOffenders).toEqual([]);
  });
});

describe("form-control accessible-name contract", () => {
  const formTagPattern = /<(input|textarea)\b[\s\S]*?>/g;

  function assertEveryFormControlIsLabeled(file: string) {
    const text = source(file);
    const controls = [...text.matchAll(formTagPattern)];
    expect(controls.length, `${file} should contain form controls`).toBeGreaterThan(0);

    for (const match of controls) {
      const tag = match[0];
      const offset = match.index ?? 0;
      const hasAriaLabel = /\baria-label(?:ledby)?\s*=/.test(tag);
      const idMatch = /\bid\s*=\s*"([^"]+)"/.exec(tag);
      const hasForLabel = idMatch ? text.includes(`for="${idMatch[1]}"`) : false;
      const preceding = text.slice(Math.max(0, offset - 400), offset);
      const lastLabelOpen = preceding.lastIndexOf("<label");
      const lastLabelClose = preceding.lastIndexOf("</label>");
      const insideLabel = lastLabelOpen !== -1 && lastLabelOpen > lastLabelClose;
      // FormField renders a <label for={id}> and hands the id to its snippet,
      // so a control spreading `{id}` inside an open <FormField> is labelled.
      const lastFieldOpen = preceding.lastIndexOf("<FormField");
      const lastFieldClose = preceding.lastIndexOf("</FormField>");
      const wiredByFormField =
        /(?:^|\s)(?:\{id\}|id=\{id\})/.test(tag) && lastFieldOpen !== -1 && lastFieldOpen > lastFieldClose;

      expect(
        hasAriaLabel || hasForLabel || insideLabel || wiredByFormField,
        `${file} has unlabeled <${match[1]}>: ${tag.slice(0, 120)}`,
      ).toBe(true);
    }
  }

  it.each([
    "files/CodeViewer.svelte",
    "AgentInbox.svelte",
    "KeybindingsSettings.svelte",
    "settings/ProfilesSettingsSection.svelte",
  ])("gives every <input> and <textarea> in %s a programmatic label", (file) => {
    assertEveryFormControlIsLabeled(file);
  });
});

describe("list semantics contract", () => {
  it('forbids role="status" or role="alert" on <ul>, <ol>, or <li> elements', () => {
    const listTagPattern = /<(ul|ol|li)\b(?:[^>"'{}]|"[^"]*"|'[^']*'|\{[^}]*\})*>/gis;
    const liveRolePattern = /\brole\s*=\s*(?:["'](?:status|alert)["']|\{\s*["'](?:status|alert)["']\s*\})/i;
    const violations: string[] = [];

    for (const file of collectSvelteFiles(srcRoot)) {
      const text = readFileSync(file, "utf8");
      for (const match of text.matchAll(listTagPattern)) {
        if (liveRolePattern.test(match[0])) {
          const line = text.slice(0, match.index ?? 0).split("\n").length;
          violations.push(`${relative(srcRoot, file)}:${line}: ${match[0].replace(/\s+/g, " ")}`);
        }
      }
    }

    expect(violations).toEqual([]);
  });
});
