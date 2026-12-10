import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviTimeline from "./MaviTimeline.svelte";
import { applyLine, emptyThread, MAX_ITEMS } from "../../mavi/reduce";

function count(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

describe("MaviTimeline virtualization", () => {
  it("mounts only viewport rows plus overscan for a 4000-item thread", () => {
    const thread = emptyThread();
    for (let i = 1; i <= MAX_ITEMS / 2; i++) {
      applyLine(thread, JSON.stringify({ type: "mavi_user", text: `Prompt ${i}`, turn: i }));
      applyLine(
        thread,
        JSON.stringify({
          type: "assistant",
          message: { id: `m${i}`, content: [{ type: "text", text: `Answer ${i}` }] },
        }),
      );
    }
    expect(thread.items.length).toBe(MAX_ITEMS);

    const html = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
      },
    }).body;

    const mountedRows = count(html, "mavi-virtual-item");
    expect(mountedRows).toBeGreaterThan(0);
    expect(mountedRows).toBeLessThan(60);
    // Top spacer is present because autoScroll starts pinned at the bottom of the 4000-item thread.
    expect(html).toContain("mavi-virtual-spacer");
    expect(html).toContain(`Answer ${MAX_ITEMS / 2}`);
    expect(html).not.toContain("Prompt 1<");
  });
});
