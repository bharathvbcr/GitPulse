import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviTimeline from "./MaviTimeline.svelte";
import MaviToolGroup from "./MaviToolGroup.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadState, ToolItem } from "../../mavi/types";

function makeRunningTool(overrides: Partial<ToolItem> = {}): ToolItem {
  return {
    kind: "tool",
    id: "tool-1",
    turn: 1,
    name: "Bash",
    input: { command: "cargo test" },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: null,
    background: false,
    startedAt: 1_000_000,
    ...overrides,
  };
}

describe("MaviTimeline wait phases and live inline timer", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("renders active wait phase and live elapsed time, updating as time advances", () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_012_000);

    const thread: ThreadState = {
      ...emptyThread(),
      turn: 1,
      waitPhase: "compacting",
      waitPhaseSince: 1_000_000,
      turnStartedAt: 990_000,
      lastActivityAt: 1_010_000,
      // Newest item is a tool: wait phase chip must still render.
      items: [makeRunningTool({ status: "ok", startedAt: 995_000 })],
    };

    const { body } = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: true,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
      },
    });
    expect(body).toContain("Compacting context…");
    expect(body).toContain("12s");

    vi.advanceTimersByTime(5_000);
    const { body: bodyLater } = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: true,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
      },
    });
    expect(bodyLater).toContain("17s");
  });

  it("renders rate-limit reset countdown and omits elapsed timer when timestamps are null", () => {
    vi.useFakeTimers();
    vi.setSystemTime(2_000_000);

    const rateLimitedThread: ThreadState = {
      ...emptyThread(),
      turn: 1,
      rateLimit: {
        status: "rejected",
        resetsAt: 2_042_000,
        retryAfterMs: 42_000,
        limitType: "five_hour",
        since: null,
      },
      waitPhaseSince: null,
      turnStartedAt: null,
      lastActivityAt: null,
    };

    const { body } = render(MaviTimeline, {
      props: {
        thread: rateLimitedThread,
        root: "/repo",
        working: true,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
      },
    });
    expect(body).toContain("Rate limited · resets in 42s");
    expect(body).not.toContain("tabular-nums");
  });

  it("appends a quiet stall cue after 30s of unexplained silence when no wait phase is active", () => {
    vi.useFakeTimers();
    vi.setSystemTime(3_035_000);

    const stalledThread: ThreadState = {
      ...emptyThread(),
      turn: 1,
      turnStartedAt: 3_000_000,
      lastActivityAt: 3_000_000,
    };

    const { body } = render(MaviTimeline, {
      props: {
        thread: stalledThread,
        root: "/repo",
        working: true,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
      },
    });
    expect(body).toContain("no update for 35s");
  });

  it("uses createAdaptiveTimer gated on working in MaviTimeline source", () => {
    const source = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");
    expect(source).toContain("if (!working) return;");
    expect(source).toContain("createAdaptiveTimer(");
  });
});

describe("MaviToolGroup live foreground tool elapsed timers", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("renders tabular elapsed time in collapsed and expanded views for running foreground tools", () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_018_000);
    const tool = makeRunningTool({ startedAt: 1_000_000 });

    const collapsed = render(MaviToolGroup, {
      props: {
        tools: [tool],
        summary: "Ran 1 command",
        failed: 0,
        running: tool,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: false,
        onOpenFile: () => {},
      },
    });
    expect(collapsed.body).toContain("18s");
    expect(collapsed.body).toContain("tabular-nums");

    vi.advanceTimersByTime(7_000);
    const expanded = render(MaviToolGroup, {
      props: {
        tools: [tool],
        summary: "Ran 1 command",
        failed: 0,
        running: tool,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: true,
        onOpenFile: () => {},
      },
    });
    expect(expanded.body).toContain("Running");
    expect(expanded.body).toContain("25s");
  });

  it("omits elapsed timer when startedAt is null or tool is in background", () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_050_000);
    const untimedTool = makeRunningTool({ startedAt: null });

    const collapsed = render(MaviToolGroup, {
      props: {
        tools: [untimedTool],
        summary: "Ran 1 command",
        failed: 0,
        running: untimedTool,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: false,
        onOpenFile: () => {},
      },
    });
    expect(collapsed.body).not.toContain("tabular-nums");

    const bgTool = makeRunningTool({ background: true, startedAt: 1_000_000 });
    const expandedBg = render(MaviToolGroup, {
      props: {
        tools: [bgTool],
        summary: "Ran 1 command",
        failed: 0,
        running: bgTool,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: true,
        onOpenFile: () => {},
      },
    });
    expect(expandedBg.body).toContain("In the background");
    expect(expandedBg.body).not.toContain("50s");
  });

  it("uses createAdaptiveTimer gated on hasTimedRunning in MaviToolGroup source", () => {
    const source = readFileSync(new URL("./MaviToolGroup.svelte", import.meta.url), "utf8");
    expect(source).toContain("if (!hasTimedRunning) return;");
    expect(source).toContain("createAdaptiveTimer(");
  });
});
