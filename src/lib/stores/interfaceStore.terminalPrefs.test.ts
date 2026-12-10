import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  TERMINAL_CURSOR_BLINK_DEFAULT,
  TERMINAL_CURSOR_STYLE_DEFAULT,
  TERMINAL_LINE_HEIGHT_DEFAULT,
  TERMINAL_LINE_HEIGHT_MAX,
  TERMINAL_LINE_HEIGHT_MIN,
  TERMINAL_MIN_CONTRAST_DEFAULT,
  TERMINAL_MIN_CONTRAST_MAX,
  TERMINAL_MIN_CONTRAST_MIN,
  clampTerminalLineHeight,
  clampTerminalMinimumContrastRatio,
  sanitizeTerminalCursorStyle,
} from "../terminal/viewControls";

const KEY = "gitpulse_interface_prefs";

async function storeWith(stored: unknown) {
  const data = new Map<string, string>();
  if (stored !== undefined) data.set(KEY, JSON.stringify(stored));
  const storage = {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
    removeItem: (key: string) => void data.delete(key),
  };
  vi.stubGlobal("window", { localStorage: storage, addEventListener: () => undefined });
  vi.resetModules();
  const { interfaceStore } = await import("./interfaceStore");
  return { interfaceStore, data };
}

afterEach(() => vi.unstubAllGlobals());

describe("terminal display preference bounds", () => {
  it("clamps line height to [1.0, 2.0] and falls back to 1.15 on invalid inputs", () => {
    expect(clampTerminalLineHeight(0.5)).toBe(TERMINAL_LINE_HEIGHT_MIN);
    expect(clampTerminalLineHeight(3.5)).toBe(TERMINAL_LINE_HEIGHT_MAX);
    expect(clampTerminalLineHeight(1.35)).toBe(1.35);
    expect(clampTerminalLineHeight(Number.NaN)).toBe(TERMINAL_LINE_HEIGHT_DEFAULT);
    expect(clampTerminalLineHeight("1.5")).toBe(TERMINAL_LINE_HEIGHT_DEFAULT);
    expect(clampTerminalLineHeight(null)).toBe(TERMINAL_LINE_HEIGHT_DEFAULT);
  });

  it("clamps minimum contrast ratio to [1, 21] and falls back to 1 on invalid inputs", () => {
    expect(clampTerminalMinimumContrastRatio(0)).toBe(TERMINAL_MIN_CONTRAST_MIN);
    expect(clampTerminalMinimumContrastRatio(-4)).toBe(TERMINAL_MIN_CONTRAST_MIN);
    expect(clampTerminalMinimumContrastRatio(42)).toBe(TERMINAL_MIN_CONTRAST_MAX);
    expect(clampTerminalMinimumContrastRatio(4.5)).toBe(4.5);
    expect(clampTerminalMinimumContrastRatio(Number.POSITIVE_INFINITY)).toBe(TERMINAL_MIN_CONTRAST_DEFAULT);
    expect(clampTerminalMinimumContrastRatio("high")).toBe(TERMINAL_MIN_CONTRAST_DEFAULT);
  });

  it("sanitizes cursor style to block, underline, or bar", () => {
    expect(sanitizeTerminalCursorStyle("block")).toBe("block");
    expect(sanitizeTerminalCursorStyle("underline")).toBe("underline");
    expect(sanitizeTerminalCursorStyle("bar")).toBe("bar");
    expect(sanitizeTerminalCursorStyle("ibeam")).toBe(TERMINAL_CURSOR_STYLE_DEFAULT);
    expect(sanitizeTerminalCursorStyle(42)).toBe(TERMINAL_CURSOR_STYLE_DEFAULT);
  });
});

describe("interfaceStore terminal display preferences", () => {
  it("uses safe defaults on a fresh install", async () => {
    const { interfaceStore } = await storeWith(undefined);
    const prefs = get(interfaceStore);
    expect(prefs.terminalFontFamily).toBe("");
    expect(prefs.terminalLineHeight).toBe(TERMINAL_LINE_HEIGHT_DEFAULT);
    expect(prefs.terminalMinimumContrastRatio).toBe(TERMINAL_MIN_CONTRAST_DEFAULT);
    expect(prefs.terminalCursorStyle).toBe(TERMINAL_CURSOR_STYLE_DEFAULT);
    expect(prefs.terminalCursorBlink).toBe(TERMINAL_CURSOR_BLINK_DEFAULT);
  });

  it("falls back cleanly on invalid or out-of-range stored values", async () => {
    const { interfaceStore } = await storeWith({
      terminalFontFamily: "JetBrains; url(evil)",
      terminalLineHeight: "tall",
      terminalMinimumContrastRatio: 999,
      terminalCursorStyle: "beam",
      terminalCursorBlink: "no",
    });
    const prefs = get(interfaceStore);
    expect(prefs.terminalFontFamily).toBe("");
    expect(prefs.terminalLineHeight).toBe(TERMINAL_LINE_HEIGHT_DEFAULT);
    expect(prefs.terminalMinimumContrastRatio).toBe(TERMINAL_MIN_CONTRAST_MAX);
    expect(prefs.terminalCursorStyle).toBe("block");
    expect(prefs.terminalCursorBlink).toBe(true);
  });

  it("updates, clamps, and persists all five display preferences across reloads", async () => {
    const { interfaceStore, data } = await storeWith(undefined);
    vi.useFakeTimers();
    try {
      interfaceStore.setTerminalFontFamily("JetBrains Mono");
      interfaceStore.setTerminalLineHeight(1.4);
      interfaceStore.setTerminalMinimumContrastRatio(4.5);
      interfaceStore.setTerminalCursorStyle("bar");
      interfaceStore.setTerminalCursorBlink(false);
      vi.advanceTimersByTime(1000);
    } finally {
      vi.useRealTimers();
    }

    const saved = JSON.parse(data.get(KEY) ?? "{}");
    expect(saved.terminalFontFamily).toBe("JetBrains Mono");
    expect(saved.terminalLineHeight).toBe(1.4);
    expect(saved.terminalMinimumContrastRatio).toBe(4.5);
    expect(saved.terminalCursorStyle).toBe("bar");
    expect(saved.terminalCursorBlink).toBe(false);

    const reloaded = await storeWith(saved);
    const prefs = get(reloaded.interfaceStore);
    expect(prefs.terminalFontFamily).toBe("JetBrains Mono");
    expect(prefs.terminalLineHeight).toBe(1.4);
    expect(prefs.terminalMinimumContrastRatio).toBe(4.5);
    expect(prefs.terminalCursorStyle).toBe("bar");
    expect(prefs.terminalCursorBlink).toBe(false);
  });
});
