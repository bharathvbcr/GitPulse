// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { IDisposable, ITerminalAddon, Terminal as XTerm } from "@xterm/xterm";

/** DEC Private Mode 2027: Unicode grapheme clustering (Mitchell Hashimoto / Ghostty). */
export const MODE_GRAPHEME_CLUSTERING = 2027;
export const UNICODE_GRAPHEMES_VERSION = "15-graphemes";
export const UNICODE_FALLBACK_VERSION = "11";

export interface GraphemeModeController extends IDisposable {
  isMode2027Enabled(): boolean;
}

/**
 * Installs Unicode 15+ grapheme clustering (`@xterm/addon-unicode-graphemes`,
 * `"15-graphemes"`) alongside the Unicode 11 fallback (`@xterm/addon-unicode11`)
 * and wires DEC Private Mode 2027 (`CSI ? 2027 h` / `CSI ? 2027 l` / `CSI ? 2027 $ p`).
 *
 * `enabled` is where the mode starts: on, matching `waylode-vt` and Ghostty, unless the
 * terminal has to count as an engine without clusters does. Unsetting Mode 2027 (`CSI ? 2027 l`) switches cleanly to single-scalar `"11"`.
 */
export function installUnicodeGraphemesAndMode2027(
  term: XTerm,
  Unicode11AddonCtor: new () => ITerminalAddon,
  UnicodeGraphemesAddonCtor: new () => ITerminalAddon,
  enabled = true,
): GraphemeModeController {
  term.loadAddon(new Unicode11AddonCtor());
  term.loadAddon(new UnicodeGraphemesAddonCtor());
  term.unicode.activeVersion = enabled ? UNICODE_GRAPHEMES_VERSION : UNICODE_FALLBACK_VERSION;

  let mode2027 = enabled;

  const setHandler = term.parser.registerCsiHandler({ prefix: "?", final: "h" }, (params) => {
    const has2027 = params.some((p) => p === MODE_GRAPHEME_CLUSTERING);
    if (!has2027) return false;
    mode2027 = true;
    term.unicode.activeVersion = UNICODE_GRAPHEMES_VERSION;
    return params.length === 1;
  });

  const resetHandler = term.parser.registerCsiHandler({ prefix: "?", final: "l" }, (params) => {
    const has2027 = params.some((p) => p === MODE_GRAPHEME_CLUSTERING);
    if (!has2027) return false;
    mode2027 = false;
    term.unicode.activeVersion = UNICODE_FALLBACK_VERSION;
    return params.length === 1;
  });

  const decrqmHandler = term.parser.registerCsiHandler(
    { prefix: "?", intermediates: "$", final: "p" },
    (params) => {
      if (params.length === 1 && params[0] === MODE_GRAPHEME_CLUSTERING) {
        const state = mode2027 ? 1 : 2;
        term.input(`\x1b[?${MODE_GRAPHEME_CLUSTERING};${state}$y`, false);
        return true;
      }
      return false;
    },
  );

  return {
    isMode2027Enabled: () => mode2027,
    dispose() {
      setHandler.dispose();
      resetHandler.dispose();
      decrqmHandler.dispose();
    },
  };
}
