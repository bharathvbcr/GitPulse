import { beforeEach, describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { render } from "svelte/server";
import TerminalSettingsSection from "./TerminalSettingsSection.svelte";
import { interfaceStore } from "../../stores/interfaceStore";
import { ANSI_COLOR_KEYS } from "../../ui/appearance/themeSchema";
import { isSectionModified, matchSettings, SECTION_RESET_FIELDS } from "../../ui/settingsCatalog";

describe("TerminalSettingsSection Display & Palette", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("renders a live non-interactive preview strip with all 16 ANSI swatches and active cursor style", () => {
    interfaceStore.setTerminalCursorStyle("bar");
    interfaceStore.setTerminalCursorBlink(false);
    interfaceStore.setTerminalLineHeight(1.4);
    interfaceStore.setTerminalMinimumContrastRatio(4.5);
    interfaceStore.setTerminalFontFamily("JetBrains Mono");

    const { body } = render(TerminalSettingsSection, { props: { part: "display" } });

    expect(body).toContain("Display &amp; Palette");
    expect(body).toContain("data-terminal-preview");
    expect(body).toContain("git status -sb");
    expect(body).toContain('data-cursor-style="bar"');
    expect(body).toContain('data-cursor-blink="off"');
    expect(body).toContain("1.40×");
    expect(body).toContain("4.5:1");
    expect(body).toContain("JetBrains Mono");

    for (const key of ANSI_COLOR_KEYS) {
      expect(body, `missing swatch ${key}`).toContain(`data-ansi-swatch="${key}"`);
    }
  });

  it("clamps and validates terminal display preferences on write and registers them in settingsCatalog", () => {
    interfaceStore.setTerminalLineHeight(0.2);
    expect(get(interfaceStore).terminalLineHeight).toBe(1);
    interfaceStore.setTerminalLineHeight(5);
    expect(get(interfaceStore).terminalLineHeight).toBe(2);

    interfaceStore.setTerminalMinimumContrastRatio(-2);
    expect(get(interfaceStore).terminalMinimumContrastRatio).toBe(1);
    interfaceStore.setTerminalMinimumContrastRatio(40);
    expect(get(interfaceStore).terminalMinimumContrastRatio).toBe(21);

    interfaceStore.setTerminalFontFamily("Fira Code");
    expect(get(interfaceStore).terminalFontFamily).toBe("Fira Code");
    interfaceStore.setTerminalFontFamily("bad; background: url(http://evil)");
    expect(get(interfaceStore).terminalFontFamily).toBe("Fira Code");

    interfaceStore.setTerminalAnsiPreset("high-contrast");
    expect(get(interfaceStore).terminalAnsiPreset).toBe("high-contrast");

    expect(isSectionModified("terminal", get(interfaceStore))).toBe(true);
    expect(matchSettings("cursor blink").settings).toContain("terminal-display");
    expect(matchSettings("minimum contrast").settings).toContain("terminal-display");
    expect(matchSettings("ansi palette").settings).toContain("terminal-display");

    for (const key of [
      "terminalFontFamily",
      "terminalLineHeight",
      "terminalMinimumContrastRatio",
      "terminalCursorStyle",
      "terminalCursorBlink",
      "terminalAnsiPreset",
    ] as const) {
      expect(SECTION_RESET_FIELDS.terminal).toContain(key);
    }
  });
});
