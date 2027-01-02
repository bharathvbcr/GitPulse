// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { render } from "svelte/server";
import { describe, expect, it, vi } from "vitest";
import { canSteerMidTurn, noSteerNote } from "../../mavi/providers";
import MaviComposer from "./MaviComposer.svelte";

describe("MaviComposer mid-turn steering", () => {
  const baseProps = {
    working: true,
    queue: ["First queued", "Second queued"] as readonly string[],
    pendingApprovals: 0,
    draft: "Redirect now",
    onSend: vi.fn(async () => {}),
    onSteer: vi.fn(async () => {}),
    onSteerQueued: vi.fn(async () => {}),
    onStop: vi.fn(async () => {}),
    onUnqueue: vi.fn(),
    onEditQueued: vi.fn(),
    onMoveQueued: vi.fn(),
    onReviewApproval: vi.fn(),
  };

  it("gates canSteerMidTurn strictly to Codex", () => {
    expect(canSteerMidTurn("codex")).toBe(true);
    expect(canSteerMidTurn("claude")).toBe(false);
    expect(canSteerMidTurn("acp")).toBe(false);
    expect(canSteerMidTurn("manvi")).toBe(false);
  });

  it("shows Send now controls in the composer and queue only when working and canSteer is true", () => {
    const html = render(MaviComposer, {
      props: {
        ...baseProps,
        backend: "codex",
        canSteer: true,
        steerNote: null,
      },
    }).body;

    // Composer Send now button, Queue button, and Stop button all present.
    expect(html).toContain('data-testid="mavi-composer-steer"');
    expect(html).toContain("Send now");
    expect(html).toContain("Queue");
    expect(html).toContain("Stop");

    // Per-queued-item Send now buttons alongside Edit, Move, and Remove.
    expect(html).toContain('aria-label="Send queued message #1 now"');
    expect(html).toContain('aria-label="Send queued message #2 now"');
    expect(html).toContain('aria-label="Edit queued message #1"');
    expect(html).toContain('aria-label="Move queued message #1 down"');
    expect(html).toContain('aria-label="Remove queued message #1"');
    expect(html).not.toContain('data-testid="mavi-composer-steer-note"');
  });

  it("hides Send now controls when idle even on Codex", () => {
    const html = render(MaviComposer, {
      props: {
        ...baseProps,
        working: false,
        backend: "codex",
        canSteer: true,
        steerNote: null,
      },
    }).body;

    expect(html).not.toContain('data-testid="mavi-composer-steer"');
    expect(html).not.toContain('aria-label="Send queued message #1 now"');
  });

  it("hides Send now and shows the capability note on Claude Code and ACP while working", () => {
    for (const [backend, label] of [
      ["claude", "Claude Code"],
      ["acp", "Custom ACP"],
    ] as const) {
      const note = noSteerNote(label);
      const html = render(MaviComposer, {
        props: {
          ...baseProps,
          backend,
          canSteer: false,
          steerNote: note,
        },
      }).body;

      expect(html).not.toContain('data-testid="mavi-composer-steer"');
      expect(html).not.toContain('aria-label="Send queued message #1 now"');
      expect(html).toContain('data-testid="mavi-composer-steer-note"');
      expect(html).toContain(note);
      // Queue, Edit, reorder, Remove, and Stop remain intact.
      expect(html).toContain("Queue");
      expect(html).toContain("Stop");
      expect(html).toContain('aria-label="Edit queued message #1"');
      expect(html).toContain('aria-label="Move queued message #1 down"');
      expect(html).toContain('aria-label="Remove queued message #1"');
    }
  });
});
