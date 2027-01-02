// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readable } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import type { MaviPhase, MaviSummary } from "../../mavi/types";
import { emptyThread } from "../../mavi/reduce";
import { maviStore } from "../../mavi/store.svelte";
import MaviView from "./MaviView.svelte";

vi.mock("../../stores/repoStore", async (original) => ({
  ...(await original<typeof import("../../stores/repoStore")>()),
  currentRepoPath: readable("/repo"),
}));

/** The pane of an SSH thread in `phase`, without Svelte's markers. */
function paneIn(phase: MaviPhase): string {
  const target = { kind: "ssh" as const, host: "box", dir: "/srv/app" };
  maviStore.records = [
    { key: "a", sessionId: "s1", title: "A", target, mode: "ask", model: null, conversationId: "c1", createdAt: 1, lastActivityAt: 1, seenAt: 1, movedToTerminalAt: null },
  ];
  maviStore.summaries = { s1: { id: "s1", phase, target, turns: 1, touched: [] } as unknown as MaviSummary };
  maviStore.timelines = { a: emptyThread() };
  maviStore.panes = [{ id: "p1", key: "a" }];
  return render(MaviView).body.replace(/<!--[^>]*-->/g, "");
}

afterEach(() => {
  maviStore.records = [];
  maviStore.summaries = {};
  maviStore.timelines = {};
  maviStore.panes = [{ id: "p1", key: null }];
});

describe("a thread whose host went away", () => {
  const header = 'aria-label="End agent"';
  const card = /Reconnect<\/button>\s*<button[^>]*>[\s\S]*?End agent<\/button>/;

  it("can be ended from its header and beside Reconnect, so that it can be resumed", () => {
    const body = paneIn("disconnected");
    expect(body).toContain("Connection to the host was lost.");
    expect(body).toContain(header);
    expect(body).toMatch(card);
  });

  it("offers no end once it has ended", () => {
    const body = paneIn("ended");
    expect(body).not.toContain(header);
    expect(body).not.toMatch(card);
  });
});
