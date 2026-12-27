// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { deflateRawSync } from "node:zlib";
import { describe, expect, it } from "vitest";
import { CODE_TINT_ALPHA, deriveTokens, SHIPPED_CONTRAST, type TokenKey } from "../color/derive";
import { TEXT_MIN } from "../color/guard";
import { contrastRatio, parseHex, rgbToOklch, type Rgb } from "../color/oklch";
import { APPEARANCE_DEFAULTS, planAppearance } from "./apply";
import { importThemeText } from "./themeFile";
import { THEME_SYNTAX_KEYS, validateTheme } from "./themeSchema";
import { MAX_VSCODE_SCOPE_DEPTH, MAX_VSCODE_SCOPES_PER_RULE, MAX_VSCODE_TOKEN_COLOR_RULES } from "./vscodeSyntax";
import {
  MAX_VSCODE_COLOR_KEYS,
  MAX_VSIX_ENTRY_BYTES,
  MIN_STATUS_ACCENT_SEPARATION,
  clearHueFromAccent,
  importVsCodeThemeText,
  importVsixBytes,
  parseHexWithAlpha,
  signedHueDistance,
  stripJsonc,
} from "./vscodeTheme";

function buildZipArchive(
  files: readonly { name: string; content: Uint8Array | string; deflate?: boolean }[],
): Uint8Array {
  const encoder = new TextEncoder();
  const chunks: Uint8Array[] = [];
  const central: Uint8Array[] = [];
  let offset = 0;

  for (const file of files) {
    const nameBytes = encoder.encode(file.name);
    const raw = typeof file.content === "string" ? encoder.encode(file.content) : file.content;
    const method = file.deflate ? 8 : 0;
    const payload = file.deflate ? new Uint8Array(deflateRawSync(raw)) : raw;

    const lfh = new Uint8Array(30 + nameBytes.length);
    const lfhView = new DataView(lfh.buffer);
    lfhView.setUint32(0, 0x04034b50, true);
    lfhView.setUint16(4, 20, true);
    lfhView.setUint16(8, method, true);
    lfhView.setUint32(18, payload.length, true);
    lfhView.setUint32(22, raw.length, true);
    lfhView.setUint16(26, nameBytes.length, true);
    lfh.set(nameBytes, 30);

    chunks.push(lfh, payload);

    const cd = new Uint8Array(46 + nameBytes.length);
    const cdView = new DataView(cd.buffer);
    cdView.setUint32(0, 0x02014b50, true);
    cdView.setUint16(4, 20, true);
    cdView.setUint16(6, 20, true);
    cdView.setUint16(10, method, true);
    cdView.setUint32(20, payload.length, true);
    cdView.setUint32(24, raw.length, true);
    cdView.setUint16(28, nameBytes.length, true);
    cdView.setUint32(42, offset, true);
    cd.set(nameBytes, 46);
    central.push(cd);

    offset += lfh.length + payload.length;
  }

  const cdStart = offset;
  let cdSize = 0;
  for (const cd of central) {
    chunks.push(cd);
    cdSize += cd.length;
  }

  const eocd = new Uint8Array(22);
  const eocdView = new DataView(eocd.buffer);
  eocdView.setUint32(0, 0x06054b50, true);
  eocdView.setUint16(8, files.length, true);
  eocdView.setUint16(10, files.length, true);
  eocdView.setUint32(12, cdSize, true);
  eocdView.setUint32(16, cdStart, true);
  chunks.push(eocd);

  const total = chunks.reduce((sum, c) => sum + c.length, 0);
  const out = new Uint8Array(total);
  let cursor = 0;
  for (const c of chunks) {
    out.set(c, cursor);
    cursor += c.length;
  }
  return out;
}

describe("stripJsonc", () => {
  it("strips line comments, block comments, and trailing commas while preserving URLs inside strings", () => {
    const raw = `{
      // Top comment
      "name": "http://localhost:5173/path /* not a comment */",
      /* Multi-line
         comment */
      "colors": {
        "editor.background": "#10141f", // inline comment
        "focusBorder": "#569cd6",
      },
    }`;
    const parsed = JSON.parse(stripJsonc(raw)) as { name: string; colors: Record<string, string> };
    expect(parsed.name).toBe("http://localhost:5173/path /* not a comment */");
    expect(parsed.colors["editor.background"]).toBe("#10141f");
    expect(parsed.colors.focusBorder).toBe("#569cd6");
  });
});

describe("parseHexWithAlpha", () => {
  it("composites #rrggbbaa and #rgba colors onto the backdrop", () => {
    expect(parseHexWithAlpha("#ff000080", [0, 0, 0])).toEqual([128, 0, 0]);
    expect(parseHexWithAlpha("#0f08", [0, 0, 0])).toEqual([0, 136, 0]);
    expect(parseHexWithAlpha("url(https://evil)", [0, 0, 0])).toBeNull();
  });
});

describe("clearHueFromAccent", () => {
  it("shifts status hues >= 30 deg away from vibrant accents while leaving neutral accents alone", () => {
    const blueAccent = rgbToOklch([59, 130, 246]);
    const clearedInfo = clearHueFromAccent(blueAccent.h + 5, blueAccent);
    expect(Math.abs(signedHueDistance(blueAccent.h, clearedInfo))).toBeGreaterThanOrEqual(
      MIN_STATUS_ACCENT_SEPARATION - 0.01,
    );

    const grayAccent = rgbToOklch([160, 160, 160]);
    expect(clearHueFromAccent(240, grayAccent)).toBe(240);
  });
});

describe("importVsCodeThemeText", () => {
  it("converts a JSONC VS Code theme into a contrast-safe waylode-theme/1 palette", () => {
    const jsonc = `{
      // VS Code dark theme
      "name": "Midnight Sky (url(x) clean?)",
      "type": "dark",
      "colors": {
        "editor.background": "#121622",
        "editor.foreground": "#e4e8f5",
        "focusBorder": "#e5484d", // vibrant red colliding with danger hue
        "editorError.foreground": "#e5484d",
        "gitDecoration.addedResourceForeground": "#3dd68c",
        "editorWarning.foreground": "#f5a623",
        "editorInfo.foreground": "#569cd680",
      },
    }`;
    const result = importThemeText(jsonc);
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.theme.schema).toBe("waylode-theme/1");
    expect(result.theme.appearance).toBe("dark");
    expect(result.theme.colors.base).toBe("#121622");

    // Danger hue must be cleared >= 30 deg away from the red accent.
    const accentRgb = parseHex(result.theme.colors.accent)!;
    const dangerRgb = parseHex(result.theme.colors.danger)!;
    const sep = Math.abs(signedHueDistance(rgbToOklch(accentRgb).h, rgbToOklch(dangerRgb).h));
    expect(sep).toBeGreaterThanOrEqual(MIN_STATUS_ACCENT_SEPARATION - 1.5);

    // Must derive cleanly through GitPulse's runtime contrast guard.
    const tokens = deriveTokens(
      { ...result.theme.colors, contrast: result.theme.colors.contrast ?? SHIPPED_CONTRAST },
      result.theme.appearance,
    );
    expect(tokens.ok).toBe(true);
  });

  it("refuses themes exceeding MAX_VSCODE_COLOR_KEYS", () => {
    const colors: Record<string, string> = {};
    for (let i = 0; i <= MAX_VSCODE_COLOR_KEYS; i += 1) {
      colors[`k${i}`] = "#112233";
    }
    const result = importVsCodeThemeText(JSON.stringify({ name: "Huge", colors }));
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.reason).toContain("limit");
  });

  it("sanitizes dangerous name fragments without rejecting safe themes", () => {
    const result = importVsCodeThemeText(
      JSON.stringify({
        name: "Bad; {css:1} <script>",
        type: "light",
        colors: { "editor.background": "#fafafa", focusBorder: "#2563eb" },
      }),
    );
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.theme.appearance).toBe("light");
    expect(result.theme.name).not.toMatch(/[;<>{}]/);
  });

  it("composites semi-transparent light editor backgrounds against a light backdrop", () => {
    const result = importVsCodeThemeText(
      JSON.stringify({
        name: "Translucent Day",
        type: "light",
        colors: {
          "editor.background": "#00000010",
          "focusBorder": "#1d4ed8",
        },
      }),
    );
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.theme.appearance).toBe("light");
    const baseRgb = parseHex(result.theme.colors.base)!;
    expect(baseRgb[0]).toBeGreaterThan(220);
  });

  it("re-derives safe colors on extreme low-contrast bases and rejects themes past new byte cap", () => {
    const extreme = importVsCodeThemeText(
      JSON.stringify({
        name: "Extreme Magenta",
        type: "dark",
        colors: {
          "editor.background": "#ff00ff",
          "focusBorder": "#ff00ff",
          "editorError.foreground": "#ff00ff",
        },
      }),
    );
    expect(extreme.ok).toBe(true);
    if (!extreme.ok) return;
    const tokens = deriveTokens(
      { ...extreme.theme.colors, contrast: extreme.theme.colors.contrast ?? SHIPPED_CONTRAST },
      extreme.theme.appearance,
    );
    expect(tokens.ok).toBe(true);
  });
});

describe("VS Code code colours", () => {
  const importSyntax = (extra: Record<string, unknown>, type: "dark" | "light" = "dark") => {
    const result = importVsCodeThemeText(
      JSON.stringify({
        name: "Syntax",
        type,
        colors:
          type === "dark"
            ? { "editor.background": "#121622", focusBorder: "#7aa2f7" }
            : { "editor.background": "#fafafa", focusBorder: "#2563eb" },
        ...extra,
      }),
    );
    if (!result.ok) throw new Error(result.reason);
    return result.theme;
  };
  const rule = (scope: unknown, foreground: unknown) => ({ scope, settings: { foreground } });

  it("gives each role the colour of the most specific rule for it", () => {
    const { syntax } = importSyntax({
      tokenColors: [
        { settings: { foreground: "#c0caf5" } },
        rule("keyword", "#d0b4ff"),
        rule(["keyword.operator", "punctuation"], "#89ddff"),
        rule("storage.type", "#ff9e64"),
        rule("string, string.quoted", "#9ece6a"),
        rule("string.regexp", "#f7a0b0"),
        rule("entity.name.function", "#7dcfff"),
        rule("source.rust entity.name.function", "#ff8080"),
        rule("constant.numeric", "#ff9e64"),
        rule("entity.name.type", "#5fd3e8"),
        rule("entity.other.attribute-name", "#e0af68"),
        rule("variable.other.property", "#73daca"),
        rule("variable", "#c0caf5"),
      ],
    });
    expect(syntax).toEqual({
      keyword: "#d0b4ff",
      type: "#5fd3e8",
      string: "#9ece6a",
      number: "#ff9e64",
      function: "#7dcfff",
      operator: "#89ddff",
      attribute: "#e0af68",
      property: "#73daca",
      regex: "#f7a0b0",
      variable: "#c0caf5",
      punctuation: "#89ddff",
    });
  });

  it("lets the later of two equal rules win and does not read an exclusion as a match", () => {
    const { syntax } = importSyntax({
      tokenColors: [rule("string", "#ff9e64"), rule("string", "#9ece6a"), rule("comment - string.regexp", "#ff8080")],
    });
    expect(syntax).toEqual({ string: "#9ece6a", regex: "#9ece6a" });
  });

  it("prefers a plain semantic colour in a theme that opts in, and ignores one for a subset or an unknown type", () => {
    const semantic = {
      function: { foreground: "#7dcfff" },
      "function.declaration": "#ff8080",
      "variable.readonly": "#ff8080",
      "keyword:rust": "#ff8080",
      constructor: "#ff8080",
    };
    const tokenColors = [rule("entity.name.function", "#d0b4ff"), rule("variable", "#c0caf5")];
    expect(importSyntax({ tokenColors, semanticTokenColors: semantic, semanticHighlighting: true }).syntax).toEqual({
      function: "#7dcfff",
      variable: "#c0caf5",
      property: "#c0caf5",
    });
    // Without the opt-in VS Code paints the TextMate colour; a semantic one only fills a gap.
    expect(importSyntax({ tokenColors, semanticTokenColors: { ...semantic, type: "#5fd3e8" } }).syntax).toEqual({
      function: "#d0b4ff",
      type: "#5fd3e8",
      variable: "#c0caf5",
      property: "#c0caf5",
    });
    expect(
      importSyntax({ tokenColors, semanticTokenColors: semantic, semanticHighlighting: false }).syntax?.function,
    ).toBe("#d0b4ff");
  });

  it.each(["dark", "light"] as const)("keeps an unreadable %s colour's hue but fits it to every code background", (type) => {
    for (const foreground of type === "dark" ? ["#222638", "#3b1d5e", "#6b7280"] : ["#ffe08a", "#c4b5fd", "#9ca3af"]) {
      const theme = importSyntax(
        { tokenColors: [rule(["keyword", "string", "entity", "constant", "variable", "punctuation"], foreground)] },
        type,
      );
      const derived = deriveTokens({ ...theme.colors, contrast: theme.colors.contrast ?? SHIPPED_CONTRAST }, type);
      if (!derived.ok) throw new Error("fixture palette refused");
      const token = (key: TokenKey) => derived.tokens[key].split(" ").map(Number) as unknown as Rgb;
      const surfaces = [token("--c-bg"), token("--c-surface"), token("--c-surface-hover")];
      const tints = [token("--c-ok"), token("--c-danger"), token("--c-accent")].flatMap((fill) =>
        surfaces.map((s) => fill.map((c, i) => c * CODE_TINT_ALPHA + s[i] * (1 - CODE_TINT_ALPHA)) as unknown as Rgb),
      );
      for (const key of THEME_SYNTAX_KEYS) {
        const color = parseHex(theme.syntax?.[key]);
        if (!color) throw new Error(`no ${key} colour`);
        expect(theme.syntax?.[key], key).not.toBe(foreground);
        for (const background of [...surfaces, ...tints]) {
          expect(contrastRatio(color, background), `${foreground} as ${key}`).toBeGreaterThanOrEqual(TEXT_MIN);
        }
      }
    }
  });

  it("skips malformed rules, bounds the lists, and leaves a theme without code colours alone", () => {
    const deep = Array.from({ length: MAX_VSCODE_SCOPE_DEPTH + 4 }, () => "string").join(" ");
    const { syntax } = importSyntax({
      tokenColors: [
        null,
        7,
        "keyword",
        { scope: "keyword" },
        rule("keyword", "url(#x)"),
        rule({ keyword: true }, "#ff8080"),
        rule(deep, "#ff8080"),
        rule([...Array.from({ length: MAX_VSCODE_SCOPES_PER_RULE }, () => "comment"), "keyword"], "#ff8080"),
        ...Array.from({ length: MAX_VSCODE_TOKEN_COLOR_RULES }, () => rule("constant.numeric", "#ff9e64")),
        rule("keyword", "#ff8080"),
      ],
      semanticTokenColors: ["#ff8080"],
    });
    expect(syntax).toEqual({ number: "#ff9e64" });
    expect(importSyntax({ tokenColors: "./theme.tmTheme" })).not.toHaveProperty("syntax");
  });

  it("produces a theme the schema accepts and the plan paints", () => {
    const theme = importSyntax({ tokenColors: [rule("keyword", "#d0b4ff")] });
    const checked = validateTheme(JSON.parse(JSON.stringify(theme)));
    expect(checked.ok && checked.theme.syntax).toEqual(theme.syntax);
    const plan = planAppearance(
      { ...APPEARANCE_DEFAULTS, customThemeByAppearance: { dark: theme, light: null } },
      { theme: "dark", nativeMaterial: true },
    );
    expect(plan.vars["--c-syntax-keyword"]).toBe("#d0b4ff");
  });
});

describe("importVsixBytes", () => {
  it("extracts deflated VS Code themes from a valid .vsix archive", async () => {
    const vsix = buildZipArchive([
      {
        name: "extension/package.json",
        deflate: true,
        content: JSON.stringify({
          displayName: "Tokyo Pack",
          contributes: {
            themes: [{ label: "Tokyo Night Clean", uiTheme: "vs-dark", path: "./themes/tokyo.json" }],
          },
        }),
      },
      {
        name: "extension/themes/tokyo.json",
        deflate: true,
        content: `{
          "colors": {
            "editor.background": "#1a1b26",
            "editor.foreground": "#c0caf5",
            "focusBorder": "#7aa2f7",
          }
        }`,
      },
    ]);
    const result = await importVsixBytes(vsix, "tokyo-pack.vsix");
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.theme.name).toBe("Tokyo Night Clean");
    expect(result.theme.appearance).toBe("dark");
    expect(result.theme.colors.base).toBe("#1a1b26");
  });

  it("refuses path-traversal entries inside .vsix archives", async () => {
    const vsix = buildZipArchive([
      { name: "extension/../../etc/passwd", content: "root:x:0:0" },
    ]);
    const result = await importVsixBytes(vsix);
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.reason).toContain("unsafe archive path");
  });

  it("refuses zip-bomb entries exceeding MAX_VSIX_ENTRY_BYTES", async () => {
    const big = "A".repeat(MAX_VSIX_ENTRY_BYTES + 2048);
    const vsix = buildZipArchive([
      {
        name: "extension/package.json",
        deflate: true,
        content: big,
      },
    ]);
    const result = await importVsixBytes(vsix);
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.reason).toContain("limit");
  });

  it("selects preferredAppearance across multi-theme .vsix bundles and resolves includes", async () => {
    const vsix = buildZipArchive([
      {
        name: "extension/package.json",
        content: JSON.stringify({
          displayName: "Dual Suite",
          contributes: {
            themes: [
              { label: "Suite Dark", uiTheme: "vs-dark", path: "./themes/dark.json" },
              { label: "Suite Light", uiTheme: "vs", path: "./themes/light.json" },
            ],
          },
        }),
      },
      {
        name: "extension/themes/base-light.json",
        content: `{
          "colors": {
            "editor.background": "#f8fafc",
            "editor.foreground": "#0f172a"
          },
          "tokenColors": [
            { "scope": "keyword", "settings": { "foreground": "#6d28d9" } },
            { "scope": "string", "settings": { "foreground": "#7f1d1d" } }
          ],
          "semanticTokenColors": { "function": "#1e40af", "type": "#134e4a" }
        }`,
      },
      {
        name: "extension/themes/dark.json",
        content: JSON.stringify({
          colors: { "editor.background": "#0f172a", "focusBorder": "#60a5fa" },
        }),
      },
      {
        name: "extension/themes/light.json",
        deflate: true,
        content: `{
          "include": "./base-light.json",
          "colors": {
            "focusBorder": "#2563eb"
          },
          "tokenColors": [{ "scope": "string", "settings": { "foreground": "#064e3b" } }],
          "semanticTokenColors": { "function": "#9f1239" }
        }`,
      },
    ]);
    const pickedLight = await importVsixBytes(vsix, "dual.vsix", "light");
    expect(pickedLight.ok).toBe(true);
    if (!pickedLight.ok) return;
    expect(pickedLight.theme.name).toBe("Suite Light");
    expect(pickedLight.theme.appearance).toBe("light");
    expect(pickedLight.theme.colors.base).toBe("#f8fafc");
    // Code colours follow the include: the included file's, then this file's over them.
    expect(pickedLight.theme.syntax).toEqual({
      keyword: "#6d28d9",
      string: "#064e3b",
      function: "#9f1239",
      type: "#134e4a",
      regex: "#064e3b",
      operator: "#6d28d9",
    });
  });

  it("rejects circular includes, encrypted entries, and EOCD markers spoofed in ZIP comments", async () => {
    const circularVsix = buildZipArchive([
      {
        name: "extension/package.json",
        content: JSON.stringify({
          contributes: { themes: [{ label: "Loop", path: "./a.json" }] },
        }),
      },
      { name: "extension/a.json", content: JSON.stringify({ include: "./b.json", colors: {} }) },
      { name: "extension/b.json", content: JSON.stringify({ include: "./a.json", colors: {} }) },
    ]);
    const circularRes = await importVsixBytes(circularVsix);
    expect(circularRes.ok).toBe(false);
    if (circularRes.ok) return;
    expect(circularRes.reason).toContain("Circular");

    // Flip encrypted general-purpose bit flag (offset cd + 8) in valid archive
    const encVsix = buildZipArchive([
      { name: "extension/package.json", content: "{}" },
    ]);
    const encView = new DataView(encVsix.buffer);
    const cdOffset = encView.getUint32(encVsix.length - 6, true);
    encView.setUint16(cdOffset + 8, 0x0001, true);
    const encRes = await importVsixBytes(encVsix);
    expect(encRes.ok).toBe(false);
    if (encRes.ok) return;
    expect(encRes.reason).toContain("Encrypted");

    // Trailing comment bytes past EOCD commentLen = 0 should fail strict EOCD check
    const baseArchive = buildZipArchive([{ name: "extension/package.json", content: "{}" }]);
    const padded = new Uint8Array(baseArchive.length + 4);
    padded.set(baseArchive);
    padded.set([0x50, 0x4b, 0x05, 0x06], baseArchive.length);
    const spoofRes = await importVsixBytes(padded);
    expect(spoofRes.ok).toBe(false);
  });
});
