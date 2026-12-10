import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviToolGroup from "./MaviToolGroup.svelte";
import type { ToolItem } from "../../mavi/types";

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

afterEach(() => {
  vi.useRealTimers();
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
