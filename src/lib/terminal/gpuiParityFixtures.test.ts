import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { describe, expect, it } from "vitest";
import type { Terminal as XTerm } from "@xterm/xterm";
import type { Unicode11Addon as Unicode11AddonType } from "@xterm/addon-unicode11";
import {
  SEARCH_HIGHLIGHT_LIMIT,
  SEARCH_QUERY_LIMIT,
  terminalScrollbackFor,
  terminalSearchSummary,
} from "./viewControls";
import { isWheelNotch, shouldLeaveBottom } from "./scrollFeel";
import {
  createSelectToCopyController,
  normalizeSelectedText,
} from "./copyActions";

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

const FIXTURE_DIR = path.resolve(
  process.cwd(),
  "crates/waylode-gpui-term/fixtures",
);

function loadFixture<T>(name: string): T {
  return JSON.parse(
    readFileSync(path.join(FIXTURE_DIR, name), "utf8"),
  ) as T;
}

interface ScrollbackFixture {
  policyCases: Array<{
    name: string;
    launcher: string;
    hasTaskRunId: boolean;
    shellSetting: number | null;
    agentSetting: number | null;
    expected: number;
  }>;
  wheelNotchCases: Array<{
    name: string;
    event: {
      deltaY: number;
      deltaMode: number;
      wheelDeltaY: number | null;
      atMs: number;
    };
    expectedNotch: boolean;
  }>;
  bottomPinCases: Array<{
    name: string;
    deltaY: number;
    alternateScreen: boolean;
    mouseTracking: boolean;
    historyRows: number;
    displayOffset: number;
    expectedLeave: boolean;
  }>;
  streamingAnchor: {
    rows: number;
    cols: number;
    scrollback: number;
    initialLines: number;
    scrollUpRows: number;
    streamedLines: number;
  };
}

interface SelectionFixture {
  normalizationCases: Array<{
    name: string;
    raw: string;
    expected: string;
  }>;
  dragCoalescingSteps: Array<{
    action: "pointerDown" | "selectionChange" | "pointerUp";
    button?: number;
    text?: string;
    expectedCopy?: string | null;
  }>;
}

interface SearchFixture {
  queryLimit: number;
  highlightLimit: number;
  summaryCases: Array<{ index: number; count: number; expected: string }>;
  searchScenario: {
    lines: string[];
    query: string;
    expectedInsensitiveCount: number;
    expectedSensitiveCount: number;
  };
  capScenario: {
    lineCount: number;
    lineText: string;
    query: string;
    expectedSummary: string;
  };
}

interface Unicode11Fixture {
  cols: number;
  rows: number;
  exactCases: Array<{
    name: string;
    text: string;
    expectedCursorX: number;
    expectedWidths: number[];
  }>;
  vs16Case: {
    name: string;
    text: string;
    expectedLastWidth: number;
  };
}

describe("GPUI <-> @xterm/xterm shared parity fixtures", () => {
  it("matches scrollback policy, wheel-notch classification, and streaming bottom-pin guard", async () => {
    const fixture = loadFixture<ScrollbackFixture>("scrollback.json");

    for (const c of fixture.policyCases) {
      const actual = terminalScrollbackFor(
        {
          launcher: c.launcher,
          taskRunId: c.hasTaskRunId ? "run-1" : undefined,
        },
        {
          terminalScrollback: c.shellSetting as number,
          terminalAgentScrollback: c.agentSetting as number,
        },
      );
      expect(actual, c.name).toBe(c.expected);
    }

    for (const c of fixture.wheelNotchCases) {
      expect(
        isWheelNotch({
          deltaY: c.event.deltaY,
          deltaMode: c.event.deltaMode,
          wheelDeltaY: c.event.wheelDeltaY ?? undefined,
        }),
        c.name,
      ).toBe(c.expectedNotch);
    }

    for (const c of fixture.bottomPinCases) {
      const baseY = c.historyRows;
      const viewportY = Math.max(0, baseY - c.displayOffset);
      expect(
        shouldLeaveBottom(c.deltaY, {
          buffer: {
            active: {
              viewportY,
              baseY,
              type: c.alternateScreen ? "alternate" : "normal",
            },
          },
          modes: {
            mouseTrackingMode: c.mouseTracking ? "any" : "none",
          },
        }),
        c.name,
      ).toBe(c.expectedLeave);
    }

    // Streaming anchor parity on real @xterm/xterm buffer.
    const a = fixture.streamingAnchor;
    const term = new Terminal({
      cols: a.cols,
      rows: a.rows,
      scrollback: a.scrollback,
      allowProposedApi: true,
    });
    for (let i = 0; i < a.initialLines; i++) {
      await new Promise<void>((resolve) =>
        term.write(`line-${String(i).padStart(3, "0")}\r\n`, resolve),
      );
    }
    term.scrollLines(-a.scrollUpRows);
    const viewportBefore = term.buffer.active.viewportY;
    const baseBefore = term.buffer.active.baseY;
    expect(viewportBefore).toBeLessThan(baseBefore);

    for (let i = 0; i < a.streamedLines; i++) {
      await new Promise<void>((resolve) =>
        term.write(`stream-${String(i).padStart(3, "0")}\r\n`, resolve),
      );
    }
    expect(term.buffer.active.viewportY).toBe(viewportBefore);
    expect(term.buffer.active.baseY).toBe(baseBefore + a.streamedLines);
    term.dispose();
  });

  it("matches selection trailing-whitespace normalization and drag-coalesced copy", async () => {
    const fixture = loadFixture<SelectionFixture>("selection.json");

    for (const c of fixture.normalizationCases) {
      expect(normalizeSelectedText(c.raw), c.name).toBe(c.expected);
    }

    let currentSelection = "";
    const copies: string[] = [];
    const ctrl = createSelectToCopyController({
      enabled: () => true,
      hasSelection: () => currentSelection.length > 0,
      getSelection: () => currentSelection,
      copy: async (text) => {
        copies.push(text);
        return true;
      },
    });

    for (const [idx, step] of fixture.dragCoalescingSteps.entries()) {
      const before = copies.length;
      if (step.action === "pointerDown") {
        ctrl.onPointerDown(step.button ?? 0);
      } else if (step.action === "selectionChange") {
        currentSelection = step.text ?? "";
        ctrl.onSelectionChange();
      } else if (step.action === "pointerUp") {
        currentSelection = step.text ?? currentSelection;
        ctrl.onPointerUp();
      }
      await Promise.resolve();
      const copied = copies.length > before ? copies[copies.length - 1] : null;
      expect(copied, `step ${idx} (${step.action})`).toBe(
        step.expectedCopy ?? null,
      );
    }
  });

  it("matches search query limit, highlight limit, case sensitivity, and summaries", async () => {
    const fixture = loadFixture<SearchFixture>("search.json");
    expect(SEARCH_QUERY_LIMIT).toBe(fixture.queryLimit);
    expect(SEARCH_HIGHLIGHT_LIMIT).toBe(fixture.highlightLimit);

    for (const c of fixture.summaryCases) {
      expect(terminalSearchSummary(c.index, c.count)).toBe(c.expected);
    }

    // Verify match counts directly over the real @xterm/xterm active buffer
    // (headless Node has no DOM for SearchAddon._selectResult).
    const term = new Terminal({
      cols: 60,
      rows: 10,
      scrollback: 100,
      allowProposedApi: true,
    });
    for (const line of fixture.searchScenario.lines) {
      await new Promise<void>((resolve) =>
        term.write(`${line}\r\n`, resolve),
      );
    }

    function countBufferMatches(
      t: XTerm,
      query: string,
      caseSensitive: boolean,
    ): number {
      const clamped = query.slice(0, SEARCH_QUERY_LIMIT);
      if (!clamped) return 0;
      const needle = caseSensitive ? clamped : clamped.toLowerCase();
      let count = 0;
      for (let y = 0; y < t.buffer.active.length; y++) {
        const text = t.buffer.active.getLine(y)?.translateToString(true) ?? "";
        const haystack = caseSensitive ? text : text.toLowerCase();
        let pos = 0;
        while (pos <= haystack.length) {
          const hit = haystack.indexOf(needle, pos);
          if (hit < 0) break;
          count++;
          if (count >= SEARCH_HIGHLIGHT_LIMIT) return count;
          pos = hit + needle.length;
        }
      }
      return count;
    }

    expect(
      countBufferMatches(term, fixture.searchScenario.query, false),
    ).toBe(fixture.searchScenario.expectedInsensitiveCount);
    expect(
      countBufferMatches(term, fixture.searchScenario.query, true),
    ).toBe(fixture.searchScenario.expectedSensitiveCount);
    term.dispose();

    // Verify 1000-match highlight cap over @xterm/xterm scrollback.
    const capTerm = new Terminal({
      cols: 40,
      rows: 10,
      scrollback: fixture.capScenario.lineCount + 50,
      allowProposedApi: true,
    });
    const chunk = `${fixture.capScenario.lineText}\r\n`.repeat(
      fixture.capScenario.lineCount,
    );
    await new Promise<void>((resolve) => capTerm.write(chunk, resolve));
    const cappedCount = countBufferMatches(
      capTerm,
      fixture.capScenario.query,
      false,
    );
    expect(cappedCount).toBe(SEARCH_HIGHLIGHT_LIMIT);
    expect(terminalSearchSummary(0, cappedCount)).toBe(
      fixture.capScenario.expectedSummary,
    );
    capTerm.dispose();
  });

  it("matches Unicode 11 cell widths for emoji, CJK, astral CJK, Latin, and VS16", async () => {
    const fixture = loadFixture<Unicode11Fixture>("unicode11.json");

    async function cellsAfter(text: string): Promise<{
      cursorX: number;
      widths: number[];
    }> {
      const term = new Terminal({
        cols: fixture.cols,
        rows: fixture.rows,
        allowProposedApi: true,
      });
      term.loadAddon(new Unicode11Addon());
      term.unicode.activeVersion = "11";
      await new Promise<void>((resolve) => term.write(text, resolve));
      const line = term.buffer.active.getLine(0);
      const widths: number[] = [];
      for (let x = 0; x < term.buffer.active.cursorX; x++) {
        widths.push(line?.getCell(x)?.getWidth() ?? -1);
      }
      const cursorX = term.buffer.active.cursorX;
      term.dispose();
      return { cursorX, widths };
    }

    for (const c of fixture.exactCases) {
      const snap = await cellsAfter(c.text);
      expect(snap, c.name).toEqual({
        cursorX: c.expectedCursorX,
        widths: c.expectedWidths,
      });
    }

    const vs16 = await cellsAfter(fixture.vs16Case.text);
    expect(vs16.widths.at(-1), fixture.vs16Case.name).toBe(
      fixture.vs16Case.expectedLastWidth,
    );
    expect(vs16.cursorX).toBe(vs16.widths.length);
  });
});
