// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { render } from "svelte/server";
import { describe, expect, it, vi } from "vitest";
import { applyLine, emptyThread } from "../../mavi/reduce";
import { findMatchingRows } from "../../mavi/find";
import { toRows } from "../../mavi/rows";
import type { ThreadState } from "../../mavi/types";
import MaviTimeline from "./MaviTimeline.svelte";

function buildLargeThread(targetItems: number): ThreadState {
  const thread = emptyThread();
  let turn = 0;
  let seq = 1;
  while (thread.items.length < targetItems) {
    turn += 1;
    applyLine(thread, JSON.stringify({ type: "mavi_user", text: `Turn ${turn} prompt`, turn }), seq++, seq);
    if (thread.items.length >= targetItems) break;
    const text = turn === 5 ? "NEEDLE_EARLY_TURN_MATCH unique token" : `Assistant reply for turn ${turn}`;
    applyLine(
      thread,
      JSON.stringify({ type: "assistant", message: { id: `asst-${turn}`, content: [{ type: "text", text }] } }),
      seq++,
      seq,
    );
    if (thread.items.length >= targetItems) break;
    applyLine(thread, JSON.stringify({ type: "result", subtype: "success", duration_ms: 50, total_cost_usd: 0.01 * turn }), seq++, seq);
  }
  return thread;
}

describe("MaviTimeline virtualization", () => {
  it("renders fewer than 80 .mavi-row-shell DOM nodes for a 3,800-item thread", () => {
    const thread = buildLargeThread(3800);
    expect(thread.items.length).toBe(3800);

    const { body } = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        autoScroll: true,
        onAnswer: vi.fn(),
        onShowTurn: vi.fn(),
        onOpenFile: vi.fn(),
      },
    });

    const rowShellMatches = body.match(/class="[^"]*mavi-row-shell[^"]*"/g) ?? [];
    expect(rowShellMatches.length).toBeGreaterThan(0);
    expect(rowShellMatches.length).toBeLessThan(80);
    // Virtual spacers must exist to preserve scrollHeight for scrollPin.ts.
    expect(body).toContain("mavi-virtual-spacer");
  });

  it("searches all 3,800 logical rows via findMatchingRows even when early rows are unmounted", () => {
    const thread = buildLargeThread(3800);
    const rows = toRows(thread.items, "/repo");
    const found = findMatchingRows(rows, "NEEDLE_EARLY_TURN_MATCH", "/repo");
    expect(found.rowKeys).toHaveLength(1);
    expect(found.totalMatches).toBe(1);
  });
});
