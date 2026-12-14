import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import {
  createSymbolHover,
  SYMBOL_HOVER_DELAY_MS,
  type SymbolHoverDeps,
} from "./symbolHover";
import type {
  CodeintelFileSymbols,
  CodeintelNeighbors,
  CodeintelResponse,
  CodeintelSymbolHit,
} from "./types";

function fakeTimers() {
  let nextId = 1;
  const scheduled = new Map<number, { fn: () => void; ms: number }>();
  return {
    scheduled,
    setTimer(fn: () => void, ms: number): number {
      const id = nextId++;
      scheduled.set(id, { fn, ms });
      return id;
    },
    clearTimer(handle: unknown): void {
      scheduled.delete(handle as number);
    },
    flushAll(): void {
      for (const [id, entry] of [...scheduled.entries()]) {
        scheduled.delete(id);
        entry.fn();
      }
    },
  };
}

function makeHit(overrides: Partial<CodeintelSymbolHit> = {}): CodeintelSymbolHit {
  return {
    symbol_name: "computeScore",
    file_path: "src/score.ts",
    kind: "function",
    span_start_line: 10,
    span_end_line: 14,
    source_span: "export function computeScore(a: number) {\n  return a * 2;\n}",
    score: 100,
    ...overrides,
  };
}

function makeSearchResponse(
  items: CodeintelSymbolHit[],
  available = true,
  reason: string | null = null,
): CodeintelResponse<CodeintelSymbolHit> {
  return {
    source_freshness: { fresh: true },
    available,
    reason,
    items,
    total: items.length,
    shown: items.length,
    truncated: false,
  };
}

function makeFileSymbols(overrides: Partial<CodeintelFileSymbols> = {}): CodeintelFileSymbols {
  return {
    available: true,
    file_path: "src/score.ts",
    requested_head_sha: "abc1234",
    generation_head_sha: "abc1234",
    head_matches: true,
    items: [
      {
        symbol_name: "computeScore",
        qualified_name: "score::computeScore",
        kind: "function",
        span_start_line: 10,
        span_end_line: 14,
      },
    ],
    total: 1,
    shown: 1,
    truncated: false,
    ...overrides,
  };
}

function makeNeighbors(target = "score::computeScore"): CodeintelNeighbors[] {
  return [
    {
      target,
      callers: {
        source_freshness: { fresh: true },
        available: true,
        total: 3,
        shown: 1,
        truncated: false,
        items: [
          {
            source_file: "src/main.ts",
            target_file: "src/score.ts",
            source_symbol: "run",
            target_symbol: "computeScore",
            confidence: 0.95,
          },
        ],
      },
      callees: {
        source_freshness: { fresh: true },
        available: true,
        total: 1,
        shown: 0,
        truncated: false,
        items: [],
      },
    },
  ];
}

const ANCHOR = { x: 100, y: 200, width: 80, height: 18 };

async function flushMicrotasks(): Promise<void> {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

describe("createSymbolHover", () => {
  it("debounces hover reads by at least 250 ms and cancels on hide() during fast sweeps", async () => {
    const timers = fakeTimers();
    const searchSymbols = vi.fn().mockResolvedValue(makeSearchResponse([makeHit()]));
    const symbolsForFile = vi.fn().mockResolvedValue(makeFileSymbols());
    const getNeighbors = vi.fn().mockResolvedValue(makeNeighbors());

    const hover = createSymbolHover({
      searchSymbols,
      symbolsForFile,
      getNeighbors,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    hover.show({
      repoPath: "/repo",
      symbolName: "computeScore",
      currentFilePath: "src/app.ts",
      targetRef: "abc1234",
      anchor: ANCHOR,
    });

    expect(timers.scheduled.size).toBe(1);
    const [entry] = [...timers.scheduled.values()];
    expect(entry.ms).toBeGreaterThanOrEqual(SYMBOL_HOVER_DELAY_MS);
    expect(searchSymbols).not.toHaveBeenCalled();

    // Pointer sweeps away before dwell delay elapses.
    hover.hide();
    expect(timers.scheduled.size).toBe(0);
    timers.flushAll();
    await flushMicrotasks();
    expect(searchSymbols).not.toHaveBeenCalled();
    expect(get(hover)).toBeNull();
  });

  it("caches ready symbol results in LRU order and evicts on reset()", async () => {
    const timers = fakeTimers();
    const searchSymbols = vi.fn().mockResolvedValue(makeSearchResponse([makeHit()]));
    const symbolsForFile = vi.fn().mockResolvedValue(makeFileSymbols());
    const getNeighbors = vi.fn().mockResolvedValue(makeNeighbors());

    const hover = createSymbolHover({
      searchSymbols,
      symbolsForFile,
      getNeighbors,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    const req = {
      repoPath: "/repo",
      symbolName: "computeScore",
      currentFilePath: "src/app.ts",
      targetRef: "abc1234",
      anchor: ANCHOR,
    };

    hover.show(req);
    timers.flushAll();
    await flushMicrotasks();

    expect(searchSymbols).toHaveBeenCalledTimes(1);
    expect(symbolsForFile).toHaveBeenCalledWith("/repo", "src/score.ts", "abc1234");
    const state = get(hover);
    expect(state?.result.status).toBe("ready");
    if (state?.result.status === "ready") {
      expect(state.result.data.callerCount).toBe(3);
      expect(state.result.data.calleeCount).toBe(1);
      expect(state.result.data.headMatches).toBe(true);
    }

    // Re-hovering the same symbol answers immediately from cache without new IPC calls.
    hover.hide();
    hover.show(req);
    expect(timers.scheduled.size).toBe(0);
    expect(searchSymbols).toHaveBeenCalledTimes(1);
    expect(get(hover)?.result.status).toBe("ready");

    // Resetting (e.g. repo switch or index revision bump) evicts cache.
    hover.reset();
    expect(get(hover)).toBeNull();
    hover.show(req);
    expect(timers.scheduled.size).toBe(1);
    timers.flushAll();
    await flushMicrotasks();
    expect(searchSymbols).toHaveBeenCalledTimes(2);
  });

  it("never caches failed or unavailable DevMap reads", async () => {
    const timers = fakeTimers();
    const searchSymbols = vi
      .fn()
      .mockRejectedValueOnce(new Error("devmap db locked"))
      .mockResolvedValueOnce(makeSearchResponse([], false, "index missing"))
      .mockResolvedValueOnce(makeSearchResponse([makeHit()]));
    const symbolsForFile = vi.fn().mockResolvedValue(makeFileSymbols());
    const getNeighbors = vi.fn().mockResolvedValue(makeNeighbors());

    const hover = createSymbolHover({
      searchSymbols,
      symbolsForFile,
      getNeighbors,
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    });

    const req = {
      repoPath: "/repo",
      symbolName: "computeScore",
      currentFilePath: "src/app.ts",
      targetRef: "HEAD",
      anchor: ANCHOR,
    };

    hover.show(req);
    timers.flushAll();
    await flushMicrotasks();
    expect(get(hover)?.result.status).toBe("error");

    hover.hide();
    hover.show(req);
    timers.flushAll();
    await flushMicrotasks();
    expect(get(hover)?.result.status).toBe("unavailable");

    hover.hide();
    hover.show(req);
    timers.flushAll();
    await flushMicrotasks();
    expect(get(hover)?.result.status).toBe("ready");
    expect(searchSymbols).toHaveBeenCalledTimes(3);
  });

  it("falls back to bounded cmd_get_file_content snippet and reports head_matches === false", async () => {
    const timers = fakeTimers();
    const hitWithoutSpan = makeHit({ source_span: "", span_start_line: 2, span_end_line: 3 });
    const deps: SymbolHoverDeps = {
      searchSymbols: vi.fn().mockResolvedValue(makeSearchResponse([hitWithoutSpan])),
      symbolsForFile: vi.fn().mockResolvedValue(
        makeFileSymbols({
          head_matches: false,
          requested_head_sha: "prhead999",
          generation_head_sha: "oldhead111",
        }),
      ),
      getNeighbors: vi.fn().mockResolvedValue(makeNeighbors()),
      readFileContent: vi.fn().mockResolvedValue("line1\nexport function computeScore() {\n  return 1;\n}\n"),
      setTimer: timers.setTimer,
      clearTimer: timers.clearTimer,
    };

    const hover = createSymbolHover(deps);
    const result = await hover.peek({
      repoPath: "/repo",
      symbolName: "computeScore",
      currentFilePath: "src/app.ts",
      targetRef: "prhead999",
      anchor: ANCHOR,
    });

    expect(deps.readFileContent).toHaveBeenCalledWith("/repo", "src/score.ts", "prhead999");
    expect(result.status).toBe("ready");
    if (result.status === "ready") {
      expect(result.data.snippet).toContain("export function computeScore()");
      expect(result.data.headMatches).toBe(false);
      expect(result.data.indexedHeadSha).toBe("oldhead111");
      expect(result.data.requestedRef).toBe("prhead999");
    }

    // Pinned peek survives hide() and is dismissed by close().
    hover.hide();
    expect(get(hover)?.pinned).toBe(true);
    hover.close();
    expect(get(hover)).toBeNull();
  });
});
