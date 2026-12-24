// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { DEFAULT_CODE_GRAPH_THEME } from "../../../codeintel/codeMap";
import { codeGraphThemeFromTokens } from "../themeFromCss";

describe("codeGraphThemeFromTokens", () => {
  it("wraps bare triplets in rgb() with the alpha each role needs", () => {
    const tokens: Record<string, string> = {
      "--c-text": "233 237 248", "--c-text-muted": "148 161 190", "--c-surface": "20 26 41",
      "--c-accent": "128 158 255", "--c-danger": "153 27 27", "--c-warn": "217 119 6", "--c-ok": "16 185 129",
    };
    const theme = codeGraphThemeFromTokens((name) => tokens[name] ?? "");
    expect(theme.label).toBe("rgb(233 237 248 / 0.9)");
    expect(theme.selection).toBe("rgb(233 237 248)");
    expect(theme.plate).toBe("rgb(20 26 41)");
    expect(theme.dead).toBe("rgb(153 27 27)");
    expect(theme.unwired).toBe("rgb(217 119 6)");
    expect(theme.entry).toBe("rgb(16 185 129)");
    expect(theme.linkMuted).toBe("rgb(148 161 190 / 0.45)");
  });

  it("keeps the neutral default for a token that is unset or not a triplet", () => {
    // The `--c-status-*` names are not tokens the stylesheet defines, so a
    // value under them must not reach the theme.
    const invalid: Record<string, string> = {
      "--c-text": "#fff",
      "--c-danger": "red",
      "--c-warn": "217 119",
      "--c-ok": "rgb(16, 185, 129)",
      "--c-status-red": "153 27 27",
      "--c-status-amber": "217 119 6",
      "--c-status-emerald": "16 185 129",
    };
    const theme = codeGraphThemeFromTokens((name) => invalid[name] ?? "");
    expect(theme).toEqual(DEFAULT_CODE_GRAPH_THEME);
  });

  it("never emits a hex-alpha-appendable string the renderer could corrupt", () => {
    const theme = codeGraphThemeFromTokens(() => "1 2 3");
    for (const value of [theme.link, theme.label, theme.field, theme.dead]) expect(value.startsWith("rgb(")).toBe(true);
  });
});
