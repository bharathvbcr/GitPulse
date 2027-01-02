// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TerminalSettingsSection from "./settings/TerminalSettingsSection.svelte";
import {
  SECTION_RESET_FIELDS,
  SETTINGS_CATALOG,
  matchSettings,
} from "../ui/settingsCatalog";
import { SETTINGS_GROUPS } from "../ui/settingsGroups";

const appearanceSource = readFileSync(
  new URL("./AppearanceSettings.svelte", import.meta.url),
  "utf8",
);
const terminalSectionSource = readFileSync(
  new URL("./settings/TerminalSettingsSection.svelte", import.meta.url),
  "utf8",
);

const TERMINAL_PREF_FIELDS = [
  "terminalDockPosition",
  "terminalFontSize",
  "terminalScrollback",
  "terminalAgentScrollback",
  "terminalLauncher",
  "terminalOptionAsMeta",
  "terminalCopyOnSelect",
  "terminalAgentComposer",
  "terminalSmoothWheel",
  "terminalGpu",
  "terminalRustEngine",
  "screenReaderMode",
  "terminalScreenReader",
  "unfocusedPaneVeil",
] as const;

const CONSOLIDATED_SETTERS = [
  "setTerminalScrollback",
  "setTerminalAgentScrollback",
  "setTerminalOptionAsMeta",
  "setTerminalCopyOnSelect",
  "setTerminalAgentComposer",
  "setTerminalSmoothWheel",
  "setTerminalGpu",
  "setTerminalRustEngine",
  "setScreenReaderMode",
] as const;

/** Extracts `interfaceStore.setTerminal*` and `setScreenReaderMode` calls from a Svelte source file. */
function boundTerminalSetters(source: string): string[] {
  return [...new Set([...source.matchAll(/interfaceStore\.(setTerminal[A-Za-z0-9_]*|setScreenReaderMode)\b/g)].map((m) => m[1]))].sort();
}

/** Extracts `terminal*` preference field reads from a Svelte source file. */
function boundTerminalFields(source: string): string[] {
  return TERMINAL_PREF_FIELDS.filter((field) => new RegExp(`\\b${field}\\b`).test(source)).sort();
}

describe("terminal settings single-owner contract", () => {
  it("binds no interfaceStore terminal field or setter in both AppearanceSettings and TerminalSettingsSection", () => {
    const appearanceSetters = boundTerminalSetters(appearanceSource);
    const terminalSetters = boundTerminalSetters(terminalSectionSource);
    const sharedSetters = appearanceSetters.filter((setter) => terminalSetters.includes(setter));

    expect(sharedSetters).toEqual([]);
    expect(appearanceSetters).toEqual([]);
    expect(boundTerminalFields(appearanceSource)).toEqual([]);
    expect(appearanceSource).not.toContain('data-group="terminal"');
    expect(appearanceSource).not.toMatch(/data-setting="terminal-/);
  });

  it("owns all consolidated terminal controls in TerminalSettingsSection with SettingToggle/SettingSegment and ariaLabel", () => {
    const terminalSetters = boundTerminalSetters(terminalSectionSource);
    for (const setter of CONSOLIDATED_SETTERS) {
      expect(terminalSetters, `TerminalSettingsSection missing ${setter}`).toContain(setter);
    }

    expect(terminalSectionSource).not.toContain("<Checkbox");
    expect(terminalSectionSource).not.toContain('type="number"');

    const typeBody = render(TerminalSettingsSection, { props: { part: "type" } }).body;
    expect(typeBody).toContain('aria-label="Shell terminal scrollback rows"');
    expect(typeBody).toContain('aria-label="Agent terminal scrollback rows"');
    expect(typeBody).toContain("5,000");
    expect(typeBody).toContain("20,000");
    expect(typeBody).toContain("twelve bytes per column per row");

    const inputBody = render(TerminalSettingsSection, { props: { part: "input" } }).body;
    for (const ariaLabel of [
      "Select to copy in terminals",
      "Prompt box under agent terminals",
      "Smooth mouse-wheel scrolling in terminals",
      "GPU terminal rendering",
      "Rust terminal engine",
      "Screen reader mode",
      "Dim unselected split panes",
    ]) {
      expect(inputBody, `missing toggle aria-label "${ariaLabel}"`).toContain(`aria-label="${ariaLabel}"`);
    }
    expect(inputBody).toMatch(/aria-label="(Option|Alt) as Meta in terminals"/);
    expect(inputBody).toContain("stripping trailing padding");
    expect(inputBody).toContain("Claude, Codex and other agent sessions");
    expect(inputBody).toContain("keeps a continuously redrawing agent off the interface");
    expect(inputBody).toContain("Reads, scrolls and draws terminals on their own thread");
    expect(inputBody).toContain("accessible row-by-row tree of the terminal grid");
  });

  it("registers no terminal-* catalog entries or Terminal group under section: appearance", () => {
    const appearanceTerminalEntries = SETTINGS_CATALOG.filter(
      (entry) => entry.section === "appearance" && entry.id.startsWith("terminal-"),
    );
    expect(appearanceTerminalEntries).toEqual([]);

    const appearanceTerminalGroups = SETTINGS_GROUPS.filter(
      (group) =>
        group.section === "appearance" &&
        (group.label === "Terminal" || group.settings.some((id) => id.startsWith("terminal-"))),
    );
    expect(appearanceTerminalGroups).toEqual([]);
  });

  it("matches terminal search queries without appearance duplicates", () => {
    const entrySection = new Map(SETTINGS_CATALOG.map((entry) => [entry.id, entry.section]));

    // Queries that belong exclusively to section: "terminal"
    for (const query of ["voiceover", "dictation", "rust engine", "german", "trackpad", "scrollback rows", "terminal webgl"]) {
      const result = matchSettings(query);
      expect(result.settings.length, `expected hits for "${query}"`).toBeGreaterThan(0);
      expect(result.sections, `unexpected sections for "${query}"`).toEqual(["terminal"]);
      for (const id of result.settings) {
        expect(entrySection.get(id), `${id} for "${query}"`).toBe("terminal");
      }
    }

    // Broad queries that also legitimately match non-appearance sections (e.g. agents)
    // must match terminal and must never return appearance duplicates.
    for (const query of ["scrollback", "terminal scrollback", "webgl", "clipboard"]) {
      const result = matchSettings(query);
      expect(result.sections, `expected terminal hit for "${query}"`).toContain("terminal");
      expect(result.sections, `unexpected appearance hit for "${query}"`).not.toContain("appearance");
    }
  });

  it("keeps terminal reset fields exclusively on section: terminal", () => {
    const appearanceReset = SECTION_RESET_FIELDS.appearance ?? [];
    const terminalReset = SECTION_RESET_FIELDS.terminal ?? [];

    expect(appearanceReset.filter((field) => field.startsWith("terminal"))).toEqual([]);
    for (const field of TERMINAL_PREF_FIELDS) {
      expect(terminalReset, `missing ${field} in SECTION_RESET_FIELDS.terminal`).toContain(field);
    }
  });
});
