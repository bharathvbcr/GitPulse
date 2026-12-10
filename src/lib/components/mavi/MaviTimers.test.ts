import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviTimeline from "./MaviTimeline.svelte";
import MaviToolGroup from "./MaviToolGroup.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadState, ToolItem } from "../../mavi/types";

const timelineSource = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");
const toolGroupSource = readFileSync(new URL("./MaviToolGroup.svelte", import.meta.url), "utf8");

function makeTool(overrides: Partial<ToolItem> = {}): ToolItem {
  return {
    kind: "tool",
    id: "t1",
    turn: 1,
    name: "Bash",
    input: { command: "npm test" },
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: null,
    background: false,
    startedAt: null,
    ...overrides,
  };
}

function makeThread(userAt: number | null, activity: string | null = "Compacting context…"): ThreadState {
  const thread = emptyThread();
  thread.turn = 1;
  thread.activity = activity;
  thread.items.push({
    kind: "user",
    id: "u1:1",
    turn: 1,
    text: "Run the checks",
    at: userAt,
  });
  return thread;
}

afterEach(() => {
  vi.useRealTimers();
});

describe("MaviTimeline working chip elapsed timer", () => {
  it("compiles cleanly without warnings and wires a 1-second adaptive timer", () => {
    const { warnings } = compile(timelineSource, { generate: "client", filename: "MaviTimeline.svelte" });
    expect(warnings).toEqual([]);
    expect(timelineSource).toContain("createAdaptiveTimer(");
    expect(timelineSource).toContain("1000");
    expect(timelineSource).toContain("elapsed(");
  });

  it("renders elapsed time when the active turn has a start timestamp and advances each second", () => {
    vi.useFakeTimers();
    const base = 1_765_382_400_000;
    vi.setSystemTime(base + 42_000);

    const props = {
      thread: makeThread(base, "Compacting context…"),
      root: "/repo",
      working: true,
      onAnswer: vi.fn(),
      onShowTurn: vi.fn(),
      onOpenFile: vi.fn(),
    };

    const html1 = render(MaviTimeline, { props }).body;
    expect(html1).toContain("Compacting context…");
    expect(html1).toContain("tabular-nums");
    expect(html1).toContain(">42s<");

    vi.setSystemTime(base + 43_000);
    const html2 = render(MaviTimeline, { props }).body;
    expect(html2).toContain(">43s<");
  });

  it("cleanly omits elapsed time when the active turn timestamp is null", () => {
    vi.useFakeTimers();
    vi.setSystemTime(1_765_382_442_000);

    const html = render(MaviTimeline, {
      props: {
        thread: makeThread(null, "Requesting…"),
        root: "/repo",
        working: true,
        onAnswer: vi.fn(),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    }).body;

    expect(html).toContain("Requesting…");
    expect(html).not.toContain("tabular-nums");
  });
});

describe("MaviToolGroup foreground tool elapsed timer", () => {
  it("compiles cleanly without warnings and wires a 1-second adaptive timer", () => {
    const { warnings } = compile(toolGroupSource, { generate: "client", filename: "MaviToolGroup.svelte" });
    expect(warnings).toEqual([]);
    expect(toolGroupSource).toContain("createAdaptiveTimer(");
    expect(toolGroupSource).toContain("1000");
    expect(toolGroupSource).toContain("elapsed(");
  });

  it("renders elapsed duration for a running foreground tool when collapsed and expanded", () => {
    vi.useFakeTimers();
    const base = 1_765_382_400_000;
    vi.setSystemTime(base + 65_000);

    const running = makeTool({ startedAt: base });
    const common = {
      tools: [running],
      summary: "Running 1 command",
      failed: 0,
      running,
      editedFiles: [],
      root: "/repo",
      onOpenFile: vi.fn(),
    };

    const collapsed1 = render(MaviToolGroup, { props: { ...common, defaultExpanded: false } }).body;
    expect(collapsed1).toContain("tabular-nums");
    expect(collapsed1).toContain(">1m 05s<");

    vi.setSystemTime(base + 66_000);
    const collapsed2 = render(MaviToolGroup, { props: { ...common, defaultExpanded: false } }).body;
    expect(collapsed2).toContain(">1m 06s<");

    const expanded = render(MaviToolGroup, { props: { ...common, defaultExpanded: true } }).body;
    expect(expanded).toContain("Running");
    expect(expanded).toContain("tabular-nums");
    expect(expanded).toContain(">1m 06s<");
  });

  it("cleanly omits elapsed duration when startedAt is null or tool is in the background", () => {
    vi.useFakeTimers();
    const base = 1_765_382_400_000;
    vi.setSystemTime(base + 30_000);

    const untimed = makeTool({ startedAt: null });
    const untimedCollapsed = render(MaviToolGroup, {
      props: {
        tools: [untimed],
        summary: "Running 1 command",
        failed: 0,
        running: untimed,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: false,
        onOpenFile: vi.fn(),
      },
    }).body;
    expect(untimedCollapsed).not.toContain("tabular-nums");

    const untimedExpanded = render(MaviToolGroup, {
      props: {
        tools: [untimed],
        summary: "Running 1 command",
        failed: 0,
        running: untimed,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: true,
        onOpenFile: vi.fn(),
      },
    }).body;
    expect(untimedExpanded).toContain("Running");
    expect(untimedExpanded).not.toContain("tabular-nums");

    const bg = makeTool({ startedAt: base, background: true });
    const bgExpanded = render(MaviToolGroup, {
      props: {
        tools: [bg],
        summary: "Running 1 command",
        failed: 0,
        running: bg,
        editedFiles: [],
        root: "/repo",
        defaultExpanded: true,
        onOpenFile: vi.fn(),
      },
    }).body;
    expect(bgExpanded).toContain("In the background");
    expect(bgExpanded).not.toContain("tabular-nums");
  });
});
