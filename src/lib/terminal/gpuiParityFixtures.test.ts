// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import type { Terminal as XTerm } from "@xterm/xterm";
import type { Unicode11Addon as Unicode11AddonType } from "@xterm/addon-unicode11";
import type { UnicodeGraphemesAddon as UnicodeGraphemesAddonType } from "@xterm/addon-unicode-graphemes";
import type { SearchAddon as SearchAddonType } from "@xterm/addon-search";
import { createSelectToCopyController, normalizeSelectedText } from "./copyActions";
import { installUnicodeGraphemesAndMode2027 } from "./graphemeMode";
import { isScrolledBack } from "./scrollFeel";
import {
  SEARCH_HIGHLIGHT_LIMIT,
  SEARCH_QUERY_LIMIT,
  TERMINAL_AGENT_SCROLLBACK_DEFAULT,
  TERMINAL_SCROLLBACK_DEFAULT,
  terminalScrollbackFor,
} from "./viewControls";

const require = createRequire(import.meta.url);
const { Terminal } = require("@xterm/xterm") as {
  Terminal: new (options: {
    cols: number;
    rows: number;
    scrollback?: number;
    allowProposedApi: boolean;
  }) => XTerm;
};
const { Unicode11Addon } = require("@xterm/addon-unicode11") as {
  Unicode11Addon: new () => Unicode11AddonType;
};
const { UnicodeGraphemesAddon } = require("@xterm/addon-unicode-graphemes") as {
  UnicodeGraphemesAddon: new () => UnicodeGraphemesAddonType;
};
const { SearchAddon } = require("@xterm/addon-search") as {
  SearchAddon: new (options?: { highlightLimit?: number }) => SearchAddonType;
};

interface ScrollbackPolicyCase {
  name: string;
  is_agent: boolean;
  configured: number | null;
  expected: number;
}

interface BottomPinCase {
  cols: number;
  rows: number;
  scrollback: number;
  initial_lines: number;
  scroll_up_rows: number;
  streaming_lines: number;
}

interface SelectionNormCase {
  name: string;
  raw: string;
  expected: string;
}

interface DragCoalescedCase {
  drag_steps: string[];
  expected_after_drag: string[];
  immediate_select: string;
  expected_after_immediate: string[];
  whitespace_only: string;
  expected_after_whitespace: string[];
}

interface SearchCase {
  name: string;
  cols: number;
  rows: number;
  scrollback: number;
  stream?: string;
  repeat_line?: string;
  repeat_line_count?: number;
  query?: string;
  query_repeat_char?: string;
  query_repeat_count?: number;
  expected_effective_query_len?: number;
  case_sensitive: boolean;
  expected_count: number;
  expected_truncated: boolean;
}

interface Unicode11Case {
  name: string;
  stream: string;
  expected_cursor_x?: number;
  expected_widths?: number[];
  expected_last_width?: number;
  check_cursor_equals_widths_len?: boolean;
}

interface GraphemeMode2027Case {
  name: string;
  stream: string;
  expected_cursor_x?: number;
  expected_widths?: number[];
  expected_replies?: string[];
}

interface FixtureCorpus {
  schema_version: number;
  scrollback_policy: ScrollbackPolicyCase[];
  scrollback_bottom_pin: BottomPinCase;
  selection_normalization: SelectionNormCase[];
  drag_coalesced_copy: DragCoalescedCase;
  search: SearchCase[];
  unicode11: Unicode11Case[];
  graphemes_mode_2027: GraphemeMode2027Case[];
}

const HERE = path.dirname(fileURLToPath(import.meta.url));
const FIXTURE_PATH = path.resolve(
  HERE,
  "../../../crates/waylode-gpui-term/fixtures/stage1-parity-fixtures.json",
);
const CORPUS = JSON.parse(readFileSync(FIXTURE_PATH, "utf8")) as FixtureCorpus;

async function writeTerm(term: XTerm, text: string): Promise<void> {
  await new Promise<void>((resolve) => term.write(text, resolve));
}

describe("Stage 1 cross-engine parity fixtures (@xterm/xterm <-> waylode-gpui-term)", () => {
  it("matches scrollback policy defaults and 100..50,000 bounds", () => {
    for (const c of CORPUS.scrollback_policy) {
      const actual = terminalScrollbackFor(
        { launcher: c.is_agent ? "claude" : "shell" },
        {
          terminalScrollback: c.configured ?? TERMINAL_SCROLLBACK_DEFAULT,
          terminalAgentScrollback: c.configured ?? TERMINAL_AGENT_SCROLLBACK_DEFAULT,
        },
      );
      expect(actual, c.name).toBe(c.expected);
    }
  });

  it("matches scrollback bottom-pin guard during streaming", async () => {
    const bp = CORPUS.scrollback_bottom_pin;
    const term = new Terminal({
      cols: bp.cols,
      rows: bp.rows,
      scrollback: bp.scrollback,
      allowProposedApi: true,
    });
    for (let i = 0; i < bp.initial_lines; i += 1) {
      await writeTerm(term, `row-${String(i).padStart(3, "0")}\r\n`);
    }
    expect(isScrolledBack(term.buffer.active)).toBe(false);

    term.scrollLines(-bp.scroll_up_rows);
    expect(isScrolledBack(term.buffer.active)).toBe(true);
    const anchoredTop = term.buffer.active
      .getLine(term.buffer.active.viewportY)
      ?.translateToString(true);

    for (let i = bp.initial_lines; i < bp.initial_lines + bp.streaming_lines; i += 1) {
      await writeTerm(term, `row-${String(i).padStart(3, "0")}\r\n`);
    }
    expect(isScrolledBack(term.buffer.active)).toBe(true);
    expect(
      term.buffer.active.getLine(term.buffer.active.viewportY)?.translateToString(true),
    ).toBe(anchoredTop);

    term.scrollToBottom();
    expect(isScrolledBack(term.buffer.active)).toBe(false);
    term.dispose();
  });

  it("matches selection text normalization and drag-coalesced copy", async () => {
    for (const c of CORPUS.selection_normalization) {
      expect(normalizeSelectedText(c.raw), c.name).toBe(c.expected);
    }

    const dc = CORPUS.drag_coalesced_copy;
    let currentSelection = "";
    const copied: string[] = [];
    const ctrl = createSelectToCopyController({
      enabled: () => true,
      hasSelection: () => currentSelection.length > 0,
      getSelection: () => currentSelection,
      copy: async (text) => {
        copied.push(text);
        return true;
      },
    });

    ctrl.onPointerDown(0);
    for (const step of dc.drag_steps) {
      currentSelection = step;
      ctrl.onSelectionChange();
    }
    expect(copied).toEqual([]);
    ctrl.onPointerUp();
    await Promise.resolve();
    expect(copied).toEqual(dc.expected_after_drag);

    currentSelection = dc.immediate_select;
    ctrl.onSelectionChange();
    await Promise.resolve();
    expect(copied).toEqual(dc.expected_after_immediate);

    currentSelection = dc.whitespace_only;
    ctrl.onSelectionChange();
    await Promise.resolve();
    expect(copied).toEqual(dc.expected_after_whitespace);
  });

  it("matches in-pane search (256-char query cap, 1,000-match cap, case toggle, soft-wrap)", async () => {
    for (const c of CORPUS.search) {
      const term = new Terminal({
        cols: c.cols,
        rows: c.rows,
        scrollback: c.scrollback,
        allowProposedApi: true,
      });
      // In headless Node (without `term.open(domElement)`), `term.select` touches
      // xterm's DOM selection service; stubbing selection keeps the real xterm
      // buffer and SearchAddon matcher active without a browser DOM.
      (term as unknown as { select: () => void }).select = () => {};
      (term as unknown as { clearSelection: () => void }).clearSelection = () => {};
      const search = new SearchAddon({ highlightLimit: SEARCH_HIGHLIGHT_LIMIT });
      term.loadAddon(search);

      let lastResult: { resultIndex: number; resultCount: number } = {
        resultIndex: -1,
        resultCount: 0,
      };
      search.onDidChangeResults((res) => {
        lastResult = res;
      });

      if (c.stream) {
        await writeTerm(term, c.stream);
      }
      if (c.repeat_line && c.repeat_line_count) {
        await writeTerm(term, c.repeat_line.repeat(c.repeat_line_count));
      }

      const rawQuery =
        c.query ?? (c.query_repeat_char ?? "x").repeat(c.query_repeat_count ?? 0);
      const effectiveQuery = rawQuery.slice(0, SEARCH_QUERY_LIMIT);
      if (c.expected_effective_query_len !== undefined) {
        expect(effectiveQuery.length, c.name).toBe(c.expected_effective_query_len);
      }

      const found = search.findNext(effectiveQuery, {
        caseSensitive: c.case_sensitive,
        decorations: {
          matchBackground: "#3b82f6",
          activeMatchBackground: "#f59e0b",
          matchOverviewRuler: "#3b82f6",
          activeMatchColorOverviewRuler: "#f59e0b",
        },
      });

      if (c.expected_count === 0) {
        expect(found, c.name).toBe(false);
        expect(lastResult.resultCount, c.name).toBe(0);
      } else if (c.expected_truncated) {
        // @xterm/addon-search reports resultCount === Infinity when matches exceed highlightLimit.
        expect(found, c.name).toBe(true);
        const capped = Number.isFinite(lastResult.resultCount)
          ? Math.min(lastResult.resultCount, SEARCH_HIGHLIGHT_LIMIT)
          : SEARCH_HIGHLIGHT_LIMIT;
        expect(capped, c.name).toBe(c.expected_count);
      } else {
        expect(found, c.name).toBe(true);
        expect(lastResult.resultCount, c.name).toBe(c.expected_count);
      }
      term.dispose();
    }
  });

  it("matches Unicode 11 wide and combining cell widths", async () => {
    for (const c of CORPUS.unicode11) {
      const term = new Terminal({ cols: 40, rows: 4, allowProposedApi: true });
      term.loadAddon(new Unicode11Addon());
      term.unicode.activeVersion = "11";
      await writeTerm(term, c.stream);

      const line = term.buffer.active.getLine(0);
      const widths: number[] = [];
      for (let x = 0; x < term.buffer.active.cursorX; x += 1) {
        widths.push(line?.getCell(x)?.getWidth() ?? -1);
      }
      const cursorX = term.buffer.active.cursorX;

      if (c.expected_cursor_x !== undefined) {
        expect(cursorX, c.name).toBe(c.expected_cursor_x);
      }
      if (c.expected_widths !== undefined) {
        expect(widths, c.name).toEqual(c.expected_widths);
      }
      if (c.expected_last_width !== undefined) {
        expect(widths.at(-1), c.name).toBe(c.expected_last_width);
      }
      if (c.check_cursor_equals_widths_len) {
        expect(cursorX, c.name).toBe(widths.length);
      }
      term.dispose();
    }
  });

  it("matches Unicode 15+ grapheme clustering and Mode 2027 negotiation", async () => {
    for (const c of CORPUS.graphemes_mode_2027) {
      const term = new Terminal({ cols: 40, rows: 4, allowProposedApi: true });
      const graphemeMode = installUnicodeGraphemesAndMode2027(
        term,
        Unicode11Addon,
        UnicodeGraphemesAddon,
      );
      const replies: string[] = [];
      term.onData((data) => replies.push(data));
      await writeTerm(term, c.stream);

      const line = term.buffer.active.getLine(0);
      const widths: number[] = [];
      for (let x = 0; x < term.buffer.active.cursorX; x += 1) {
        widths.push(line?.getCell(x)?.getWidth() ?? -1);
      }
      const cursorX = term.buffer.active.cursorX;

      if (c.expected_cursor_x !== undefined) {
        expect(cursorX, c.name).toBe(c.expected_cursor_x);
      }
      if (c.expected_widths !== undefined) {
        expect(widths, c.name).toEqual(c.expected_widths);
      }
      if (c.expected_replies !== undefined) {
        expect(replies, c.name).toEqual(c.expected_replies);
      }
      graphemeMode.dispose();
      term.dispose();
    }
  });
});
