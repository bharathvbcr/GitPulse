import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviComposer from "./MaviComposer.svelte";
import MaviTimeline from "./MaviTimeline.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { MaviQueuedItemSummary, ThreadState } from "../../mavi/types";

describe("MaviTimeline turn branching and live steer indicators", () => {
  const baseThread: ThreadState = {
    ...emptyThread(),
    items: [
      { kind: "user", id: "u-1", turn: 1, text: "Design the auth middleware", at: 1000 },
      { kind: "assistant", id: "a-1", turn: 1, messageId: "m-1", text: "Here is the initial plan.", streaming: false, final: true },
      {
        kind: "turn_end",
        id: "e-1",
        turn: 1,
        ok: true,
        subtype: "success",
        interrupted: false,
        costUsd: 0.012,
        durationMs: 1200,
        summary: null,
        history: false,
      },
      { kind: "user", id: "u-2", turn: 2, text: "Use HTTP-only JWT cookies instead", at: 2000, steered: true },
    ],
    turn: 2,
    conversationId: "0d235a3d-03cf-44a9-ad04-effb59321456",
    model: "claude-sonnet-4-6",
    permissionMode: "edit",
    lastSeq: 4,
  };

  it("renders Fork from here on completed turns and Steered live badge on live-steered turns", () => {
    const { body } = render(MaviTimeline, {
      props: {
        thread: baseThread,
        root: "/repo",
        working: false,
        canFork: true,
        onForkTurn: () => {},
        onOpenFile: () => {},
        onShowTurn: () => {},
        onAnswer: async () => {},
      },
    });
    expect(body).toContain("Fork from here");
    expect(body).toContain("Steered live");
  });

  it("hides Fork from here when canFork is false", () => {
    const { body } = render(MaviTimeline, {
      props: {
        thread: baseThread,
        root: "/repo",
        working: false,
        canFork: false,
        onOpenFile: () => {},
        onShowTurn: () => {},
        onAnswer: async () => {},
      },
    });
    expect(body).not.toContain("Fork from here");
  });
});

describe("MaviComposer live steer button and backend queue controls", () => {
  const queuedItems: MaviQueuedItemSummary[] = [
    { id: "q-1", text: "Add rate limiting", attachment_count: 0, attachment_names: [], queued_at_ms: 10 },
    { id: "q-2", text: "Write integration tests", attachment_count: 1, attachment_names: ["spec.md"], queued_at_ms: 20 },
  ];

  it("renders Steer live when supportsLiveSteer is true and shows queue mode toggle", () => {
    const { body } = render(MaviComposer, {
      props: {
        draft: "Switch to Redis",
        working: true,
        queue: [],
        pendingApprovals: 0,
        supportsLiveSteer: true,
        queuedItems,
        queueMode: "one_by_one",
        onSteer: async () => {},
        onQueueEdit: async () => {},
        onQueueReorder: async () => {},
        onQueueRemove: async () => {},
        onQueuePromote: async () => {},
        onQueueModeChange: async () => {},
        onSend: async () => {},
        onStop: async () => {},
        onUnqueue: () => {},
        onReviewApproval: () => {},
      },
    });
    expect(body).toContain("Steer live");
    expect(body).toContain("Queued (2)");
    expect(body).toContain("Send one by one");
    expect(body).toContain("Merge into one turn");
    expect(body).toContain("Add rate limiting");
    expect(body).toContain("Write integration tests");
  });

  it("renders Interrupt &amp; send when supportsLiveSteer is false", () => {
    const { body } = render(MaviComposer, {
      props: {
        draft: "Pivot now",
        working: true,
        queue: [],
        pendingApprovals: 0,
        supportsLiveSteer: false,
        queuedItems: [],
        queueMode: "one_by_one",
        onSteer: async () => {},
        onSend: async () => {},
        onStop: async () => {},
        onUnqueue: () => {},
        onReviewApproval: () => {},
      },
    });
    expect(body).toContain("Interrupt &amp; send");
  });
});
