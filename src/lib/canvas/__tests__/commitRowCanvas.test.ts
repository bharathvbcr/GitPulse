// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  computeCommitRowLayout,
  createTextMeasureCache,
  hitTestCommitRow,
  paintCommitRowOverlay,
  paintCommitRowStatic,
  paintCommitSkeletonRow,
  parseConventionalCommit,
  truncateText,
} from "../commitRowCanvas";
import { DEFAULT_THEME, type VisualCommitRow } from "../GraphRenderer";
import { resolveGraphRowAt } from "../../graph/rowLookup";
import type { RefItem } from "../../graph/graphDecorations";

function makeRow(overrides: Partial<VisualCommitRow> = {}): VisualCommitRow {
  return {
    id: "abcdef1234567890abcdef1234567890abcdef12",
    parent_ids: ["0000000000000000000000000000000000000000"],
    summary: "feat(graph): render commit rows on unified canvas",
    author_name: "Ada Lovelace",
    author_email: "ada@example.com",
    timestamp: Math.floor(Date.now() / 1000) - 3600,
    lane: 0,
    color_index: 0,
    active_lanes: [0],
    active_lane_colors: [0],
    connections: [],
    is_merge: false,
    is_root: false,
    ...overrides,
  };
}

function makeMockCtx() {
  const ops: Array<{ op: string; text?: string; x?: number; y?: number; w?: number; h?: number }> = [];
  const measureText = vi.fn((text: string) => ({ width: text.length * 7 }));
  const ctx: Record<string, unknown> = {
    save: vi.fn(),
    restore: vi.fn(),
    beginPath: vi.fn(),
    closePath: vi.fn(),
    moveTo: vi.fn(),
    lineTo: vi.fn(),
    arcTo: vi.fn(),
    arc: vi.fn(),
    clip: vi.fn(),
    fill: vi.fn(() => ops.push({ op: "fill" })),
    stroke: vi.fn(() => ops.push({ op: "stroke" })),
    fillRect: vi.fn((x: number, y: number, w: number, h: number) =>
      ops.push({ op: "fillRect", x, y, w, h }),
    ),
    fillText: vi.fn((text: string, x: number, y: number) =>
      ops.push({ op: "fillText", text, x, y }),
    ),
    drawImage: vi.fn(),
    measureText,
    font: "",
    fillStyle: "",
    strokeStyle: "",
    lineWidth: 1,
    lineCap: "round",
    lineJoin: "round",
    textAlign: "left",
    textBaseline: "middle",
    globalAlpha: 1,
  };
  return {
    ctx: ctx as unknown as CanvasRenderingContext2D,
    ops,
    measureText,
  };
}

describe("TextMeasureCache", () => {
  it("caches repeated measurements and enforces its upper bound", () => {
    const { ctx, measureText } = makeMockCtx();
    const cache = createTextMeasureCache(64);
    expect(cache.measure(ctx, "12px sans-serif", "HEAD")).toBe(28);
    expect(cache.measure(ctx, "12px sans-serif", "HEAD")).toBe(28);
    expect(measureText).toHaveBeenCalledTimes(1);

    for (let i = 0; i < 100; i++) {
      cache.measure(ctx, "12px sans-serif", `ref-${i}`);
    }
    expect(cache.size()).toBeLessThanOrEqual(64);
    cache.clear();
    expect(cache.size()).toBe(0);
  });
});

describe("parseConventionalCommit & truncateText", () => {
  it("detects conventional commit prefixes and maps role tones", () => {
    expect(parseConventionalCommit("feat(ui): add canvas rows")).toEqual({
      type: "feat",
      tone: "ok",
    });
    expect(parseConventionalCommit("fix!: urgent crash")).toEqual({
      type: "fix",
      tone: "danger",
    });
    expect(parseConventionalCommit("Plain summary without prefix")).toBeNull();
  });

  it("truncates long strings with ellipsis within maxWidth", () => {
    const measure = (_font: string, text: string) => text.length * 8;
    expect(truncateText("short", "12px sans", 100, measure)).toBe("short");
    const cut = truncateText("a very long commit summary message", "12px sans", 80, measure);
    expect(cut.endsWith("…")).toBe(true);
    expect(measure("12px sans", cut)).toBeLessThanOrEqual(80);
  });
});

describe("computeCommitRowLayout & hitTestCommitRow", () => {
  const measure = (_font: string, text: string) => text.length * 6.5;

  it("lays out SHA, badges, refs with +N overflow, summary, author, timestamp, and avatar", () => {
    const refs: RefItem[] = [
      { name: "HEAD", kind: "head" },
      { name: "main", kind: "current-branch" },
      { name: "origin/feature/very-long-branch-name-that-must-truncate", kind: "remote-branch" },
      { name: "v2.0.0", kind: "tag", comparedTo: "main", aheadOfBase: 3 },
      { name: "release/2026-q4", kind: "local-branch" },
      { name: "release/2026-q3", kind: "local-branch" },
    ];
    const row = makeRow({ is_merge: true });
    const layout = computeCommitRowLayout({
      row,
      rowX: 120,
      rowY: 36,
      rowWidth: 680,
      rowHeight: 36,
      density: "spacious",
      timestampStyle: "relative",
      refs,
      suspect: { rank: 1, title: "Suspect #1" },
      theme: DEFAULT_THEME,
      measure,
    });

    expect(layout.shaText).toBe("abcdef1");
    expect(layout.shaRect).not.toBeNull();
    expect(layout.chips.some((c) => c.kind === "conventional" && c.label === "feat")).toBe(true);
    expect(layout.chips.some((c) => c.kind === "suspect" && c.label === "suspect #1")).toBe(true);
    expect(layout.chips.some((c) => c.kind === "merge" && c.label === "merge")).toBe(true);
    expect(layout.hiddenRefsChip).not.toBeNull();
    expect(layout.hiddenRefsChip!.count).toBeGreaterThan(0);
    expect(layout.summaryText.length).toBeGreaterThan(0);
    expect(layout.avatar).not.toBeNull();

    // Hit-test SHA region
    const shaHit = hitTestCommitRow(
      layout.shaRect!.x + 4,
      layout.shaRect!.y + 4,
      row,
      1,
      layout,
      "relative",
    );
    expect(shaHit?.kind).toBe("sha");

    // Hit-test hidden-refs +N chip
    const hiddenHit = hitTestCommitRow(
      layout.hiddenRefsChip!.rect.x + 2,
      layout.hiddenRefsChip!.rect.y + 2,
      row,
      1,
      layout,
      "relative",
    );
    expect(hiddenHit?.kind).toBe("hidden-refs");
  });

  it("lays out and hit-tests supernode and collapsed-run pills", () => {
    const row = makeRow({
      supernode: {
        span_id: "span-1",
        commit_count: 14,
        head_commit_id: "aaaaaaa",
        tail_commit_id: "bbbbbbb",
        kind: "linear_run",
      },
      collapsed_run: {
        count: 5,
        start_id: "ccccccc",
        end_id: "ddddddd",
        end_timestamp: 1000,
      },
    });
    const layout = computeCommitRowLayout({
      row,
      rowX: 100,
      rowY: 0,
      rowWidth: 800,
      rowHeight: 26,
      density: "compact",
      timestampStyle: "absolute",
      refs: [],
      suspect: null,
      theme: DEFAULT_THEME,
      measure,
    });

    expect(layout.shaRect).toBeNull();
    expect(layout.supernodePillLabel).toBe("+14");
    expect(layout.collapsedRunLabel).toBe("+5 linear");

    const superHit = hitTestCommitRow(
      layout.supernodePillRect!.x + 4,
      layout.supernodePillRect!.y + 4,
      row,
      0,
      layout,
      "absolute",
    );
    expect(superHit?.kind).toBe("supernode");

    const runHit = hitTestCommitRow(
      layout.collapsedRunRect!.x + 4,
      layout.collapsedRunRect!.y + 4,
      row,
      0,
      layout,
      "absolute",
    );
    expect(runHit?.kind).toBe("collapsed-run");
  });
});

describe("canvas row painting & skeleton placeholders", () => {
  it("paints commit SHA, summary, author, timestamp, overlay, and skeleton bars", () => {
    const { ctx, ops } = makeMockCtx();
    const row = makeRow();
    const measure = (_font: string, text: string) => text.length * 6;
    const layout = computeCommitRowLayout({
      row,
      rowX: 100,
      rowY: 0,
      rowWidth: 700,
      rowHeight: 36,
      density: "spacious",
      timestampStyle: "relative",
      refs: [{ name: "main", kind: "current-branch" }],
      suspect: null,
      theme: DEFAULT_THEME,
      measure,
    });

    paintCommitRowStatic(ctx, {
      row,
      layout,
      density: "spacious",
      theme: DEFAULT_THEME,
      measure,
    });
    const texts = ops.filter((o) => o.op === "fillText").map((o) => o.text);
    expect(texts).toContain("abcdef1");
    expect(texts).toContain("main");
    expect(texts.some((t) => t?.includes("render commit rows"))).toBe(true);
    expect(texts).toContain("Ada Lovelace");

    const beforeOverlay = ops.length;
    paintCommitRowOverlay(ctx, {
      rowRect: layout.rowRect,
      shaRect: layout.shaRect,
      theme: DEFAULT_THEME,
      isSelected: true,
      isMultiSelected: false,
      isHovered: false,
      isFocused: true,
      isShaHovered: true,
      isShaCopied: true,
    });
    expect(ops.length).toBeGreaterThan(beforeOverlay);

    const beforeSkeleton = ops.length;
    paintCommitSkeletonRow(ctx, 42, 100, 36, 700, 36, "spacious", DEFAULT_THEME);
    expect(ops.length).toBeGreaterThan(beforeSkeleton);
  });
});

describe("resolveGraphRowAt", () => {
  it("reads from filteredRows first, falls back to rowWindow, and returns null when loading", () => {
    const r0 = makeRow({ id: "slice-row-100" });
    const rCached = makeRow({ id: "window-row-50" });
    const rowWindow = new Map<number, VisualCommitRow>([[50, rCached]]);

    expect(resolveGraphRowAt(100, [r0], 100, rowWindow)).toBe(r0);
    expect(resolveGraphRowAt(50, [r0], 100, rowWindow)).toBe(rCached);
    expect(resolveGraphRowAt(250, [r0], 100, rowWindow)).toBeNull();
  });
});
