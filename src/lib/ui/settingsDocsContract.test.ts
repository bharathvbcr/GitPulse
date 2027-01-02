// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { SETTINGS_CATALOG } from "./settingsCatalog";
import { SETTINGS_GROUPS } from "./settingsGroups";
import { SETTINGS_SECTIONS, type SettingsSectionId } from "./settingsSections";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const DOC_ENTRIES = ["README.md", "docs", "wiki"] as const;
const IGNORED_DIRS = new Set([".git", "node_modules", "target", "dist", "build"]);

/**
 * Rendered card headings and sub-controls documented directly as
 * `Settings → <Section> → <Heading>` that live inside a group card rather than
 * being a top-level `SETTINGS_GROUPS` or `SETTINGS_CATALOG` label themselves.
 * Every entry here is verified against the rendering Svelte component.
 */
const VERIFIED_RENDERED_HEADINGS: Readonly<Partial<Record<SettingsSectionId, readonly string[]>>> = {
  agents: [
    "Connect your agent", // src/lib/components/AgentConnectPanel.svelte
    "Command deny rules", // src/lib/components/AgentDefaultsSettings.svelte
    "Hold agents that agents start to the same permissions", // src/lib/components/AgentStartSettings.svelte
    "Limit how many agents agents can start", // src/lib/components/AgentStartSettings.svelte
    "Stop agents at these caps", // src/lib/components/SpendBreakerSettings.svelte
    "Host load inputs", // src/lib/components/SettingsModal.svelte
    "Reconnect MCP servers from Manvi", // src/lib/components/MaviClaudeSettings.svelte
    "List your own commands and skills in Manvi", // src/lib/components/MaviClaudeSettings.svelte
    "Also capture Manvi threads", // src/lib/components/TurnCheckpointsSetting.svelte
    "Let the manvi program run chat threads", // short form of SETTINGS_CATALOG "mavi-manvi-threads"
    "Run Codex and custom agents on SSH hosts", // src/lib/components/MaviRemoteSettings.svelte
    "Read files from SSH hosts in chats", // src/lib/components/MaviRemoteSettings.svelte
    "Commit signing", // src/lib/components/SigningSettings.svelte
  ],
  terminal: [
    "Splits after a restart", // src/lib/components/settings/TerminalSettingsSection.svelte
    "Terminal scrollback", // src/lib/components/settings/TerminalSettingsSection.svelte
    "Smooth mouse-wheel scrolling in terminals", // src/lib/components/settings/TerminalSettingsSection.svelte
    "GPU terminal rendering", // src/lib/components/settings/TerminalSettingsSection.svelte
    "Rust terminal engine", // src/lib/components/settings/TerminalSettingsSection.svelte
    "Screen reader mode", // src/lib/components/settings/TerminalSettingsSection.svelte
    "Option as Meta in terminals", // src/lib/stores/interfaceStore.ts
  ],
};

/** Fenced code languages whose contents represent prose/prompts, not code. */
const PROMPT_FENCE_LANGS = new Set(["", "text", "txt", "md", "markdown", "prompt"]);

export interface SettingsDocViolation {
  readonly file: string;
  readonly line: number;
  readonly raw: string;
  readonly invalidLabel: string;
  readonly reason: string;
}

export interface SettingsDocScanResult {
  readonly checkedCount: number;
  readonly violations: readonly SettingsDocViolation[];
}

const SECTION_BY_LABEL = new Map<string, SettingsSectionId>(
  SETTINGS_SECTIONS.map((section) => [section.label, section.id]),
);

const SECTION_LABELS_LONGEST_FIRST = [...SECTION_BY_LABEL.keys()].sort(
  (a, b) => b.length - a.length,
);

const SECOND_SEGMENTS_BY_SECTION = new Map<SettingsSectionId, readonly string[]>();

for (const section of SETTINGS_SECTIONS) {
  const labels = new Set<string>();
  for (const group of SETTINGS_GROUPS) {
    if (group.section === section.id) {
      labels.add(group.label);
    }
  }
  for (const entry of SETTINGS_CATALOG) {
    if (entry.section === section.id) {
      labels.add(entry.label);
    }
  }
  for (const heading of VERIFIED_RENDERED_HEADINGS[section.id] ?? []) {
    labels.add(heading);
  }
  SECOND_SEGMENTS_BY_SECTION.set(
    section.id,
    [...labels].sort((a, b) => b.length - a.length),
  );
}

function collectMarkdownFiles(rootDir: string, entries: readonly string[]): string[] {
  const results: string[] = [];

  function walk(absPath: string): void {
    if (!existsSync(absPath)) return;
    const stat = statSync(absPath);
    if (stat.isFile()) {
      if (path.extname(absPath).toLowerCase() === ".md") {
        results.push(absPath);
      }
      return;
    }
    if (!stat.isDirectory()) return;
    for (const entry of readdirSync(absPath, { withFileTypes: true })) {
      if (IGNORED_DIRS.has(entry.name)) continue;
      walk(path.join(absPath, entry.name));
    }
  }

  for (const rel of entries) {
    walk(path.join(rootDir, rel));
  }
  return results.sort();
}

/**
 * Mask code-language fenced blocks while preserving line numbers and keeping
 * prose/prompt fences (such as ````text in docs/BUILD_FROM_SOURCE.md) scannable,
 * including nested inner code fences like ```sh inside ````text.
 */
function maskCodeFences(lines: readonly string[]): string[] {
  const output = new Array<string>(lines.length);
  const stack: Array<{ char: string; len: number; isCode: boolean }> = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const trimmed = line.trimStart();
    const fenceMatch = trimmed.match(/^(`{3,}|~{3,})(.*)$/);

    if (fenceMatch) {
      const marker = fenceMatch[1];
      const info = fenceMatch[2].trim().toLowerCase();
      const top = stack[stack.length - 1];

      if (top && info === "" && marker[0] === top.char && marker.length >= top.len) {
        stack.pop();
        output[i] = "";
        continue;
      }

      if (!top || (!top.isCode && marker.length < top.len)) {
        const lang = info.split(/\s+/)[0] ?? "";
        stack.push({
          char: marker[0],
          len: marker.length,
          isCode: !PROMPT_FENCE_LANGS.has(lang),
        });
        output[i] = "";
        continue;
      }
    }

    const insideCode = stack.some((frame) => frame.isCode);
    output[i] = insideCode ? "" : line;
  }

  return output;
}

function isBoundaryAfterLabel(rest: string): boolean {
  if (rest.length === 0) return true;
  return /^(?:\s*(?:→|->|\s>\s)|[\s,.;:)|/`"'*—–-])/.test(rest);
}

function matchLongestLabel(
  text: string,
  candidatesLongestFirst: readonly string[],
  caseInsensitive: boolean,
): string | null {
  const haystack = caseInsensitive ? text.toLowerCase() : text;
  for (const label of candidatesLongestFirst) {
    const needle = caseInsensitive ? label.toLowerCase() : label;
    if (haystack.startsWith(needle) && isBoundaryAfterLabel(text.slice(label.length))) {
      return label;
    }
  }
  return null;
}

function cleanSegment(raw: string): string {
  return raw
    .replace(/\s+/g, " ")
    .trim()
    .replace(/^[`"']+/, "")
    .replace(/[`"'.]+$/, "")
    .trim();
}

function extractInvalidCandidate(text: string): string {
  const trimmed = text.trimStart();
  if (trimmed.startsWith('"') || trimmed.startsWith("'")) {
    const quote = trimmed[0];
    const endIdx = trimmed.indexOf(quote, 1);
    if (endIdx !== -1) {
      return trimmed.slice(1, endIdx).trim();
    }
  }
  const stopIdx = trimmed.search(/\s*(?:→|->|\s>\s)|[|),;:.`"]|\*\*/);
  const slice = stopIdx === -1 ? trimmed : trimmed.slice(0, stopIdx);
  return slice.replace(/\s+/g, " ").trim();
}

function joinContinuation(lines: readonly string[], startIndex: number): string {
  let joined = lines[startIndex];
  for (let offset = 1; offset <= 2 && startIndex + offset < lines.length; offset++) {
    const next = lines[startIndex + offset].trim();
    if (!next || next.startsWith("#") || next.startsWith("|")) break;
    joined += " " + next;
  }
  return joined;
}

function isNonWaylodeSettings(line: string, matchIndex: number): boolean {
  const before = line.slice(0, matchIndex);
  // macOS System Settings (e.g. "System Settings → Privacy & Security")
  if (/(?:^|[\s(*`—–-])System\s+$/i.test(before)) {
    return true;
  }
  // GitHub repository Settings (e.g. "GitHub ... Settings → Code security" or "Settings → Advanced Security")
  if (/\bGitHub\b/i.test(line)) {
    return true;
  }
  return false;
}

/**
 * Scan one Markdown document for Waylode Settings navigation paths and return
 * any unknown section or second-segment labels with 1-based line numbers.
 */
export function validateSettingsDocContent(
  relFile: string,
  content: string,
): SettingsDocScanResult {
  const rawLines = content.split(/\r?\n/);
  const lines = maskCodeFences(rawLines);
  const violations: SettingsDocViolation[] = [];
  let checkedCount = 0;

  // Match "Settings →", "Settings ->", or "Settings >" (requiring spaces around
  // ">" so HTML tags or Markdown blockquotes are never mistaken for paths).
  const settingsStartRe = /(?<![A-Za-z0-9_])Settings(?:\s*(?:→|->)|\s+>\s+)/g;

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (!line || !line.includes("Settings")) continue;

    settingsStartRe.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = settingsStartRe.exec(line)) !== null) {
      if (isNonWaylodeSettings(line, match.index)) {
        continue;
      }

      checkedCount++;
      const lineNumber = i + 1;
      const joined = joinContinuation(lines, i);
      const afterStart = joined.slice(match.index + match[0].length);
      const beforeMatch = line.slice(0, match.index);

      // Detect whether this Settings path is wrapped in **...** or `...`
      const inBold =
        /\*\*(?:In\s+)?$/i.test(beforeMatch) && afterStart.includes("**");
      const inCode = !inBold && /`$/.test(beforeMatch) && afterStart.includes("`");

      if (inBold || inCode) {
        const closing = inBold ? "**" : "`";
        const span = afterStart.slice(0, afterStart.indexOf(closing));
        const segments = span.split(/\s*(?:→|->|\s>\s)\s*/);
        const sectionRaw = cleanSegment(segments[0] ?? "");
        const sectionId = SECTION_BY_LABEL.get(sectionRaw);

        if (!sectionId) {
          violations.push({
            file: relFile,
            line: lineNumber,
            raw: `Settings → ${span.replace(/\s+/g, " ").trim()}`,
            invalidLabel: sectionRaw,
            reason: `Unknown Settings section "${sectionRaw}"`,
          });
          continue;
        }

        if (segments.length >= 2) {
          const secondRaw = cleanSegment(segments[1] ?? "");
          const validSeconds = SECOND_SEGMENTS_BY_SECTION.get(sectionId) ?? [];
          const matchedSecond = validSeconds.some(
            (label) => label.toLowerCase() === secondRaw.toLowerCase(),
          );
          if (!matchedSecond) {
            violations.push({
              file: relFile,
              line: lineNumber,
              raw: `Settings → ${span.replace(/\s+/g, " ").trim()}`,
              invalidLabel: secondRaw,
              reason: `Unknown group or control "${secondRaw}" under Settings → ${sectionRaw}`,
            });
          }
        }
        continue;
      }

      // Plain prose, table cell, parenthesized, or prompt block
      const rest = afterStart.trimStart();
      const matchedSection = matchLongestLabel(rest, SECTION_LABELS_LONGEST_FIRST, false);
      if (!matchedSection) {
        const candidate = extractInvalidCandidate(rest);
        violations.push({
          file: relFile,
          line: lineNumber,
          raw: `Settings → ${rest.slice(0, 72).replace(/\s+/g, " ").trim()}`,
          invalidLabel: candidate,
          reason: `Unknown Settings section "${candidate}"`,
        });
        continue;
      }

      const afterSection = rest.slice(matchedSection.length);
      const secondArrowMatch = afterSection.match(/^\s*(?:→|->|\s>\s)\s*/);
      if (!secondArrowMatch) {
        continue;
      }

      const sectionId = SECTION_BY_LABEL.get(matchedSection)!;
      const afterSecondArrow = afterSection.slice(secondArrowMatch[0].length);
      const validSeconds = SECOND_SEGMENTS_BY_SECTION.get(sectionId) ?? [];
      const matchedSecond = matchLongestLabel(
        afterSecondArrow.replace(/^["'`]+/, ""),
        validSeconds,
        true,
      );

      if (!matchedSecond) {
        const candidate = extractInvalidCandidate(afterSecondArrow);
        violations.push({
          file: relFile,
          line: lineNumber,
          raw: `Settings → ${matchedSection} → ${afterSecondArrow.slice(0, 60).replace(/\s+/g, " ").trim()}`,
          invalidLabel: candidate,
          reason: `Unknown group or control "${candidate}" under Settings → ${matchedSection}`,
        });
      }
    }
  }

  return { checkedCount, violations };
}

describe("Settings documentation contract", () => {
  it("validates every Waylode Settings path across README.md, docs/, and wiki/", () => {
    const files = collectMarkdownFiles(REPO_ROOT, DOC_ENTRIES);
    expect(files.length).toBeGreaterThan(0);

    let totalChecked = 0;
    const allViolations: SettingsDocViolation[] = [];

    for (const absPath of files) {
      const relFile = path.relative(REPO_ROOT, absPath);
      const content = readFileSync(absPath, "utf8");
      const result = validateSettingsDocContent(relFile, content);
      totalChecked += result.checkedCount;
      allViolations.push(...result.violations);
    }

    expect(totalChecked).toBeGreaterThan(100);
    expect(
      allViolations,
      allViolations
        .map((v) => `${v.file}:${v.line} — ${v.reason} (raw: ${v.raw})`)
        .join("\n"),
    ).toEqual([]);
  });

  it("reports offending file path, line number, and invalid label for bad sections or groups", () => {
    const doc = [
      "Valid: **Settings → Agents → Trust and plugins**.",
      "Valid arrow: Settings -> Repository hygiene -> Global build cleaner.",
      "Valid angle: Settings > Diff & code.",
      "Bad section: **Settings → Repo hygiene**.",
      "Bad group: Settings -> Agents -> Connect in `~/.local/bin`.",
      "Bad bold group: **Settings → Agents → Setup**.",
      "````text",
      "Prompt bad path: Settings -> Agents -> Nonexistent in `~/.local/bin`.",
      "```sh",
      "# Code block should be ignored: Settings -> FakeSection -> FakeGroup",
      "```",
      "````",
      "macOS: System Settings → Privacy & Security → Automation.",
      "GitHub: Open the repository on GitHub and navigate to **Settings → Code security** (or **Settings → Security → Code security and analysis**).",
    ].join("\n");

    const result = validateSettingsDocContent("docs/EXAMPLE.md", doc);
    expect(result.checkedCount).toBe(7);
    expect(
      result.violations.map(({ file, line, invalidLabel }) => ({ file, line, invalidLabel })),
    ).toEqual([
      { file: "docs/EXAMPLE.md", line: 4, invalidLabel: "Repo hygiene" },
      { file: "docs/EXAMPLE.md", line: 5, invalidLabel: "Connect in" },
      { file: "docs/EXAMPLE.md", line: 6, invalidLabel: "Setup" },
      { file: "docs/EXAMPLE.md", line: 8, invalidLabel: "Nonexistent in" },
    ]);
  });

  it("validates line-wrapped Settings paths and reports the starting line number", () => {
    const doc = [
      "1. `host_load_supervisor_terminate` (Settings →",
      '   Agents → Host load → "When a paused build is still paused").',
      "2. Broken wrapped path (**Settings →",
      "   Agents → Missing group**).",
    ].join("\n");

    const result = validateSettingsDocContent("docs/WRAPPED.md", doc);
    expect(result.checkedCount).toBe(2);
    expect(
      result.violations.map(({ file, line, invalidLabel }) => ({ file, line, invalidLabel })),
    ).toEqual([{ file: "docs/WRAPPED.md", line: 3, invalidLabel: "Missing group" }]);
  });
});
