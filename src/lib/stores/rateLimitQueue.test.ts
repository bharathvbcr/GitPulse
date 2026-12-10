import { describe, expect, it, vi, beforeEach } from "vitest";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: mocks.invoke,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: mocks.listen,
}));

import {
  defaultPolicyFor,
  emptyRateLimitSnapshot,
  formatCountdown,
  rateLimitQueueStore,
  type RateLimitQueueSnapshot,
} from "./rateLimitQueue.svelte";
import {
  cancelRateLimitLane,
  confirmStaleRateLimitLanes,
  groupRateLimitEntries,
  promoteRateLimitLane,
  providerDisplayName,
  reorderRateLimitLanes,
  repoDisplayLabel,
  resumeRateLimitLaneNow,
  setRateLimitQueuePaused,
  updateRateLimitPolicy,
} from "./rateLimitQueueHelpers";

function sampleSnapshot(now: number): RateLimitQueueSnapshot {
  return {
    paused: false,
    stale_count: 0,
    next_resume_at_ms: now + 165_000,
    server_now_ms: now,
    policies: [defaultPolicyFor("claude"), defaultPolicyFor("codex")],
    entries: [
      {
        session_id: "mavi-1",
        provider: "claude",
        conversation_id: "conv-1",
        resume_at_ms: now + 252_000,
        priority: 0,
        target_kind: "mavi",
        title: "Refactor rate governor",
        repo_path: "/Users/dev/waylode/main",
        enqueued_at_ms: now - 10_000,
        attempts: 0,
        stale_requires_confirm: false,
        last_error: null,
      },
      {
        session_id: "term-2",
        provider: "claude",
        conversation_id: "conv-2",
        resume_at_ms: now + 252_000,
        priority: 1,
        target_kind: "terminal",
        title: "Fix terminal hooks",
        repo_path: "/Users/dev/waylode/hooks",
        enqueued_at_ms: now - 5_000,
        attempts: 0,
        stale_requires_confirm: false,
        last_error: null,
      },
      {
        session_id: "mavi-3",
        provider: "codex",
        conversation_id: "conv-3",
        resume_at_ms: now + 165_000,
        priority: 0,
        target_kind: "mavi",
        title: "Add Codex tests",
        repo_path: "/Users/dev/waylode/main",
        enqueued_at_ms: now - 8_000,
        attempts: 0,
        stale_requires_confirm: false,
        last_error: null,
      },
    ],
  };
}

describe("rateLimitQueue helpers", () => {
  it("formats countdowns cleanly across seconds, minutes, and hours", () => {
    expect(formatCountdown(0)).toBe("00:00");
    expect(formatCountdown(-5000)).toBe("00:00");
    expect(formatCountdown(4_000)).toBe("00:04");
    expect(formatCountdown(252_000)).toBe("04:12");
    expect(formatCountdown(3_661_000)).toBe("01:01:01");
  });

  it("maps provider names and repo labels cleanly", () => {
    expect(providerDisplayName("claude")).toBe("Claude Code");
    expect(providerDisplayName("codex")).toBe("Codex");
    expect(repoDisplayLabel("/Users/dev/waylode/main")).toBe("waylode/main");
    expect(repoDisplayLabel(null)).toBe("workspace");
  });

  it("groups entries by provider with Claude Code first and computes stagger offsets", () => {
    const now = 1_700_000_000_000;
    const groups = groupRateLimitEntries(sampleSnapshot(now), now);
    expect(groups.map((g) => g.displayName)).toEqual(["Claude Code", "Codex"]);

    const claude = groups[0];
    expect(claude.lanes).toHaveLength(2);
    expect(claude.lanes[0].rank).toBe(1);
    expect(claude.lanes[0].staggerOffsetSec).toBe(0);
    expect(claude.lanes[0].remainingMs).toBe(252_000);
    expect(claude.lanes[1].rank).toBe(2);
    expect(claude.lanes[1].staggerOffsetSec).toBe(4);
    expect(claude.lanes[1].remainingMs).toBe(256_000);
  });
});

describe("rateLimitQueueStore IPC commands", () => {
  beforeEach(() => {
    mocks.invoke.mockReset();
    mocks.listen.mockReset();
    rateLimitQueueStore.dispose();
    rateLimitQueueStore.applySnapshot(emptyRateLimitSnapshot(1_000));
  });

  it("invokes all queue management Tauri commands with expected arguments", async () => {
    const snap = sampleSnapshot(100_000);
    mocks.invoke.mockResolvedValue(snap);

    await rateLimitQueueStore.refresh();
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_list");

    await promoteRateLimitLane("term-2");
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_promote", {
      sessionId: "term-2",
    });

    await reorderRateLimitLanes("claude", ["term-2", "mavi-1"]);
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_reorder", {
      provider: "claude",
      orderedSessionIds: ["term-2", "mavi-1"],
    });

    await setRateLimitQueuePaused(true);
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_set_paused", {
      paused: true,
    });

    await resumeRateLimitLaneNow("mavi-1");
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_resume_now", {
      sessionId: "mavi-1",
    });

    await cancelRateLimitLane("term-2");
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_cancel", {
      sessionId: "term-2",
    });

    await confirmStaleRateLimitLanes(true);
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_confirm_stale", {
      confirmResume: true,
    });

    await updateRateLimitPolicy({
      provider: "claude",
      auto_resume_enabled: false,
      max_attempts: 5,
      stagger_interval_ms: 8_000,
    });
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_rate_limit_queue_update_policy", {
      provider: "claude",
      autoResumeEnabled: false,
      maxAttempts: 5,
      staggerIntervalMs: 8_000,
    });
  });
});
