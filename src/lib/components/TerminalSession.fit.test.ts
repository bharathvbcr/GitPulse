import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { buildTermTheme, isTranslucentHexColor, sameTheme, shouldRefit } from "./TerminalSession.svelte";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "TerminalSession.svelte"),
  "utf8",
);

/** The colour forms xterm 6.0.0's `css.toColor` reads without its canvas probe (Color.ts: `#rgb[a]`, `#rrggbb[aa]`, comma `rgb[a]()`). */
const parsedWithoutProbe = (value: string) =>
  /^#(?:[0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(value)
  || /^rgba?\(\s*\d{1,3}\s*,\s*\d{1,3}\s*,\s*\d{1,3}\s*(?:,\s*(?:0|1|\d?\.\d+)\s*)?\)$/.test(value);

describe("TerminalSession fit: a terminal nobody can see is never resized", () => {
  const live = { cols: 80, rows: 24 };

  it("refuses any proposal while the terminal has no box", () => {
    // Measured in Chrome and WebKit: inside `display: none` the fit addon
    // reads the declared `100%` as 100 pixels and proposes 11 x 6.
    expect(shouldRefit(live, { cols: 11, rows: 6 }, false)).toBe(false);
    expect(shouldRefit(null, { cols: 11, rows: 6 }, false)).toBe(false);
    expect(shouldRefit(live, { cols: 120, rows: 40 }, false)).toBe(false);
  });

  it("still refits a terminal that has a box, as before", () => {
    expect(shouldRefit(live, { cols: 120, rows: 40 }, true)).toBe(true);
    expect(shouldRefit(live, { cols: 120, rows: 40 })).toBe(true);
    expect(shouldRefit(live, { cols: 80, rows: 24 }, true)).toBe(false);
  });

  it("asks whether the box exists before it measures, in the one function that fits", () => {
    const body = source.slice(source.indexOf("function refitIfResized"), source.indexOf("function launcherConfig"));
    expect(body).toContain("hasRenderedBox(container)");
    expect(body.indexOf("hasRenderedBox(container)")).toBeLessThan(body.indexOf("proposeGrid(term)"));
    expect(body).toMatch(/shouldRefit\([^)]*,\s*rendered\)/);
  });

  it("tells the lifecycle the grid a start opens at before it fits the emulator to it", () => {
    const body = source.slice(source.indexOf("spawn: async () => {"), source.indexOf("const cfg = launcherConfig(launcher)"));
    expect(body).toContain("lifecycle?.startedAt(rows, cols)");
    expect(body.indexOf("lifecycle?.startedAt(rows, cols)")).toBeLessThan(body.indexOf("startingAtGrid = true"));
    expect(source).toContain("if (!startingAtGrid) lifecycle?.resize(rows, cols, fitCause)");
  });

  it("tells the lifecycle a start's grid only when the pane has a box to be fitted at", () => {
    // A hidden start measures 24x80 while the emulator keeps the grid it was last fitted to; recording the
    // fallback would drop the queued size that IS the emulator's grid, and the reveal fit sees no change.
    const body = source.slice(source.indexOf("spawn: async () => {"), source.indexOf("const cfg = launcherConfig(launcher)"));
    expect(body).toMatch(/const boxed = hasRenderedBox\(container\);/);
    expect(body).toMatch(/if \(boxed\) lifecycle\?\.startedAt\(rows, cols\);/);
    expect(body).not.toMatch(/^\s*lifecycle\?\.startedAt\(rows, cols\);/m);
  });

  it("counts a find as the reader's scroll only when it moved the view", () => {
    const body = source.slice(source.indexOf("function runFind("), source.indexOf("function clearMatchFromFindBar"));
    expect(body).toContain("revealPin.suspend()");
    expect(body).not.toMatch(/^\s*revealPin\.gesture\(\);/m);
    expect(body).toContain("resumePin()");
  });

  it("has exactly one place that resizes the emulator", () => {
    expect(source).not.toMatch(/fitAddon/);
    expect(source.match(/\bterm\.resize\(/g)?.length).toBe(1);
  });

  it("refits on every screen that shows, not only the active tab", () => {
    // A split's second half is on screen and not active.
    expect(source).not.toMatch(/disposed && active\) refitIfResized/);
    expect(source).not.toMatch(/active\) refitIfResized/);
  });

  it("fits a terminal that is being shown after the layout that shows it, once", () => {
    const body = source.slice(source.indexOf("export function reveal("), source.indexOf("export async function openFind"));
    expect(body).toContain("fits.settle(");
    expect(body).not.toContain("refitIfResized()");
  });

  it("measures again when the display's pixel ratio changes, then clears the glyph atlas and reports the new cell size", () => {
    expect(source).toContain("watchDevicePixelRatio(");
    expect(source).toMatch(/fits\.settle\(\(\) => \{ if \(hasRenderedBox\(container\)\) term\?\.clearTextureAtlas\(\); cellSizeWatch\(\); \}, "dpr"\)/);
  });
});

describe("TerminalSession theme", () => {
  const read = (name: string, fallback: string) =>
    ({
      "--bg-terminal": "rgb(20 26 41)",
      "--text-primary": "rgb(233 237 248)",
      "--accent-color": "rgb(128 158 255)",
      "--bg-surface": "rgb(20 26 41)",
    })[name] ?? fallback;

  it("gives xterm a selection colour its parser reads", () => {
    // `rgb(128 158 255 / 0.32)` is neither hex nor the comma form; xterm sends
    // it to a canvas probe that throws on alpha, and the default (translucent
    // white) is used instead.
    const theme = buildTermTheme(read);
    expect(parsedWithoutProbe(theme.selectionBackground)).toBe(true);
    expect(theme.selectionBackground).toBe("#809eff52");
  });

  it("gives xterm a surface colour its parser reads, translucent or not", () => {
    expect(parsedWithoutProbe(buildTermTheme(read).background)).toBe(true);
    expect(parsedWithoutProbe(buildTermTheme((n, f) => (n === "--bg-terminal" ? "rgba(20, 26, 41, 0.5)" : f)).background)).toBe(true);
    expect(buildTermTheme((n, f) => (n === "--bg-terminal" ? "transparent" : f)).background).toBe("#00000000");
  });

  it("falls back to the default palette when a token is missing", () => {
    const theme = buildTermTheme((_name, fallback) => fallback);
    expect(theme.background).toBe("#141a29");
    expect(theme.foreground).toBe("#e9edf8");
    expect(theme.cursor).toBe("#809eff");
    expect(theme.brightRed).not.toBe(theme.red);
    expect(theme.brightGreen).not.toBe(theme.green);
    expect(theme.brightYellow).not.toBe(theme.yellow);
    expect(theme.brightBlue).not.toBe(theme.blue);
    expect(theme.brightMagenta).not.toBe(theme.magenta);
    expect(theme.brightCyan).not.toBe(theme.cyan);
    expect(theme.brightWhite).not.toBe(theme.white);
  });

  it("wires live xterm display preference options without restarting sessions", () => {
    expect(source).toContain("lineHeight: clampTerminalLineHeight(get(interfaceStore).terminalLineHeight)");
    expect(source).toContain("minimumContrastRatio: clampTerminalMinimumContrastRatio(get(interfaceStore).terminalMinimumContrastRatio)");
    expect(source).toContain("cursorStyle: get(interfaceStore).terminalCursorStyle");
    expect(source).toContain("cursorBlink: get(interfaceStore).terminalCursorBlink");
    expect(source).toContain("term.options.lineHeight = height");
    expect(source).toContain("term.options.minimumContrastRatio = ratio");
    expect(source).toContain("term.options.cursorStyle = style");
    expect(source).toContain("term.options.cursorBlink = blink");
    expect(source).toContain("void $interfaceStore.terminalAnsiPreset");
  });

  it("treats a theme with the same colours as unchanged", () => {
    const a = buildTermTheme(read);
    expect(sameTheme(a, buildTermTheme(read))).toBe(true);
    expect(sameTheme(a, { ...a })).toBe(true);
  });

  it("treats any changed, added or removed colour as a change", () => {
    const a = buildTermTheme(read);
    expect(sameTheme(a, { ...a, cursor: "#000000" })).toBe(false);
    expect(sameTheme(a, { ...a, extra: "#000000" })).toBe(false);
    const { cursor: _cursor, ...fewer } = a;
    expect(sameTheme(a, fewer)).toBe(false);
    expect(sameTheme(null, a)).toBe(false);
  });

  it("applies a theme only when it differs from the one on the terminal", () => {
    // Accent, tab-size and UI-scale changes touch `style` on the root, which
    // the observer sees; each application refreshes the glyph atlas.
    const body = source.slice(source.indexOf("function applyTheme"), source.indexOf("function applyTheme") + 400);
    expect(body).toContain("sameTheme(");
    expect(source).not.toMatch(/term\.options\.theme = termTheme\(\)/);
  });

  it("refits the terminal and clears the glyph atlas when the font family changes", () => {
    const body = source.slice(source.indexOf("function applyTheme"), source.indexOf("function linkBuffer"));
    expect(body).toContain("if (fontChanged)");
    expect(body).toContain('refitAfterMetricsChange("font")');
    expect(body).toContain("gpu?.clearAtlas()");
    // Font refit must not be gated on `sameTheme` returning true/false alone:
    // both font-only changes and preset switches (font + palette) must refit.
    expect(body.indexOf('refitAfterMetricsChange("font")')).toBeGreaterThan(body.indexOf("term.options.theme = next"));
  });

  it("keeps allowTransparency synchronized with background translucency on live theme updates", () => {
    expect(isTranslucentHexColor("#141a29")).toBe(false);
    expect(isTranslucentHexColor("#141a29ff")).toBe(false);
    expect(isTranslucentHexColor("#fff")).toBe(false);
    expect(isTranslucentHexColor("#ffff")).toBe(false);
    expect(isTranslucentHexColor("#00000000")).toBe(true);
    expect(isTranslucentHexColor("#141a2980")).toBe(true);
    expect(isTranslucentHexColor("#fff8")).toBe(true);
    expect(isTranslucentHexColor(undefined)).toBe(false);

    const body = source.slice(source.indexOf("function applyTheme"), source.indexOf("function linkBuffer"));
    expect(body).toContain("isTranslucentHexColor(next.background)");
    expect(body).toMatch(/term\.options\.allowTransparency !== allowTransparency/);
    expect(body).toMatch(/term\.options\.allowTransparency = allowTransparency/);
    expect(body.indexOf("term.options.allowTransparency = allowTransparency")).toBeLessThan(body.indexOf("term.options.theme = next"));
  });
});

describe("TerminalSession fit: one show is one resize", () => {
  const revealBody = () => source.slice(source.indexOf("export function reveal("), source.indexOf("export async function openFind"));

  it("decides the renderer before it measures, so a show after the GPU hold sends one resize", () => {
    const body = revealBody();
    expect(body).toContain("gpu.sync(");
    expect(body.indexOf("gpu.sync(")).toBeLessThan(body.indexOf('fitNow(cause)'));
  });

  it("does not fit inside the swap reveal causes; reveal fits once, after it", () => {
    expect(source).toContain("if (!revealingGpu && fitActionForRendererChange(state, previous, transient, onscreen) === \"refit\") fitNow(\"swap\")");
    expect(revealBody()).toContain("revealingGpu = true");
  });

  it("holds the grid through a transient renderer instead of re-fitting it", () => {
    expect(source).toContain("onChange: (state, previous, transient) =>");
  });

  it("guards WebGL2 attachment and initial fit on non-zero container dimensions", () => {
    expect(source).toContain("let hasVisibleSize = $state(false);");
    expect(source).toContain("canAttach: () => hasRenderedBox(container),");
    expect(source).toContain("const want = opened && (onscreen || warming) && hasVisibleSize && enabled;");
    expect(source).toContain("if (hasVisibleSize) refitIfResized(\"spawn\");");
  });
});
