import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import MaviTimeline from "./MaviTimeline.svelte";
import { emptyThread } from "../../mavi/reduce";
import {
  createScrollPinState,
  markProgrammaticScroll,
  onScroll,
  onScrollEnd,
  shouldAutoScrollOnResize,
  startJump,
} from "../../mavi/scrollPin";
import type { ThreadState, TimelineItem } from "../../mavi/types";

const timelineSource = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");
const toolGroupSource = readFileSync(new URL("./MaviToolGroup.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");

function makeLongThread(count: number): ThreadState {
  const items: TimelineItem[] = [];
  for (let i = 0; i < count; i++) {
    items.push({
      kind: "user",
      id: `u-${i}`,
      turn: i + 1,
      text: `Message number ${i}`,
      at: 1700000000000 + i * 1000,
    });
  }
  return { ...emptyThread(), items, turn: count };
}

describe("MaviTimeline variable-height virtualization", () => {
  it("mounts only the windowed overscan slice for long threads instead of all rows", () => {
    const html = render(MaviTimeline, {
      props: {
        thread: makeLongThread(200),
        root: "/repo",
        working: true,
        // The docked progress strip owns the working status by default; the
        // footer chip this test places is the undocked one.
        dockedStatus: false,
        onAnswer: vi.fn(async () => {}),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    }).body;

    // Overscan = 8 renders rows 0..7 when viewportHeight is 0 in SSR, not row 199.
    expect(html).toContain("Message number 0");
    expect(html).toContain("Message number 7");
    expect(html).not.toContain("Message number 50");
    expect(html).not.toContain("Message number 199");
    // Footer working chip stays mounted outside the virtualized row loop.
    expect(html).toContain("Working…");
  });

  it("filters hidden thinking rows when showThinking is false", () => {
    const thread: ThreadState = {
      ...emptyThread(),
      items: [
        { kind: "thinking", id: "th-1", turn: 1, messageId: "msg-1", text: "Secret thought", streaming: false, final: true },
        { kind: "user", id: "u-1", turn: 1, text: "Visible user prompt", at: 1 },
      ],
    };
    const html = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        showThinking: false,
        onAnswer: vi.fn(async () => {}),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    }).body;

    expect(html).toContain("Visible user prompt");
    expect(html).not.toContain("Secret thought");
  });

  it("lifts tool-group expansion state into MaviTimeline and wires scrollToApproval from MaviPane", () => {
    expect(timelineSource).toContain("<VirtualList");
    expect(timelineSource).toContain("estimateRowHeight");
    expect(timelineSource).toContain("expanded={expandedToolGroups[row.key] ?? expandTools}");
    expect(timelineSource).toContain("openCalls={openToolCalls[row.key] ?? {}}");
    expect(timelineSource).toContain("export async function scrollToApproval(requestId: string)");
    expect(toolGroupSource).toContain("expanded?: boolean");
    expect(toolGroupSource).toContain("openCalls?: Readonly<Record<string, boolean>>");
    expect(paneSource).toContain("bind:this={timelineRef}");
    expect(paneSource).toContain("timelineRef.scrollToApproval(requestId)");
  });

  it("keeps sticky-bottom pinning when streaming rows grow and re-snaps after jump when tail height expands", () => {
    // 1. Pinned at bottom while streaming rows grow: shouldAutoScrollOnResize stays true and programmatic snap preserves pin.
    let pin = createScrollPinState({
      autoScroll: true,
      initialMetrics: { scrollTop: 600, scrollHeight: 1000, clientHeight: 400 },
    });
    expect(shouldAutoScrollOnResize(pin, true, true, true)).toBe(true);
    // Streaming row grows by 220px -> scrollHeight becomes 1220, targetTop becomes 820.
    pin = markProgrammaticScroll(pin, 820, 100, { scrollTop: 820, scrollHeight: 1220, clientHeight: 400 });
    pin = onScroll(pin, { scrollTop: 820, scrollHeight: 1220, clientHeight: 400 }, 110, true);
    expect(pin.pinned).toBe(true);
    expect(pin.distanceFromBottom).toBe(0);

    // 2. Smooth jump to bottom of a long virtualized list where newly mounted tail rows expand scrollHeight:
    // Smooth scroll stops at old maxScroll (2000), but measured tail grew scrollHeight to 2700 (targetTop = 2300).
    let unpinned = onScroll(pin, { scrollTop: 200, scrollHeight: 2400, clientHeight: 400 }, 200, true);
    expect(unpinned.pinned).toBe(false);
    let jumping = startJump(unpinned, 300);
    // First scrollEnd sees distanceFromBottom = 300 (> REPIN_THRESHOLD_PX), so a single re-snap lands at 2300 and pins.
    const snappedMetrics = { scrollTop: 2300, scrollHeight: 2700, clientHeight: 400 };
    const afterResnap = onScrollEnd(startJump(jumping, 400), snappedMetrics, true);
    const suppressed = markProgrammaticScroll(afterResnap, 2300, 400, snappedMetrics);
    const settled = onScroll(suppressed, snappedMetrics, 410, true);
    expect(settled.pinned).toBe(true);
    expect(settled.jumping).toBe(false);
    expect(settled.distanceFromBottom).toBe(0);
  });
});
