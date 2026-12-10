import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({
  invoke: [] as [string, unknown][],
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
  initialList: [] as unknown[],
}));

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args?: unknown) => {
    calls.invoke.push([command, args]);
    if (command === "cmd_rate_limit_resumes_list") return calls.initialList;
    return true;
  }),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    calls.listeners.set(name, handler);
    return () => calls.listeners.delete(name);
  }),
}));

import {
  RATE_LIMIT_RESUME_EVENT,
  formatCountdown,
  providerLabel,
  rateLimitResumeStore,
  type ScheduledResume,
} from "./rateLimitResume.svelte";

const sampleResume: ScheduledResume = {
  session_id: "term-1",
  kind: "terminal",
  provider: "claude",
  provider_session_id: "abc-123",
  resume_at_ms: 1_700_000_065_000,
  reset_at_ms: 1_700_000_060_000,
  stagger_offset_ms: 5_000,
  attempt: 1,
  max_attempts: 3,
  active_permits: 2,
  reason: "usage limit reached",
};

beforeEach(() => {
  calls.invoke.length = 0;
  calls.initialList = [sampleResume];
  rateLimitResumeStore._setForTest([]);
});

describe("rateLimitResume helpers", () => {
  it("formats countdowns in mm:ss and h:mm:ss", () => {
    expect(formatCountdown(10_000, 10_000)).toBe("00:00");
    expect(formatCountdown(5_000, 10_000)).toBe("00:00");
    expect(formatCountdown(75_000, 10_000)).toBe("01:05");
    expect(formatCountdown(3_665_000, 0)).toBe("1:01:05");
  });

  it("formats provider labels cleanly", () => {
    expect(providerLabel("claude")).toBe("Claude");
    expect(providerLabel("codex")).toBe("Codex");
    expect(providerLabel("gemini")).toBe("Gemini");
    expect(providerLabel("custom")).toBe("Custom");
  });

  it("loads resumes, reacts to backend updates, and invokes cancel / resumeNow", async () => {
    await rateLimitResumeStore.init();
    expect(rateLimitResumeStore.forSession("term-1")).toEqual(sampleResume);
    expect(rateLimitResumeStore.hasAny()).toBe(true);

    const listener = calls.listeners.get(RATE_LIMIT_RESUME_EVENT);
    expect(listener).toBeDefined();
    listener?.({ payload: [{ ...sampleResume, session_id: "term-2", attempt: 2 }] });
    expect(rateLimitResumeStore.forSession("term-1")).toBeNull();
    expect(rateLimitResumeStore.forSession("term-2")?.attempt).toBe(2);

    await rateLimitResumeStore.cancel("term-2");
    expect(calls.invoke).toContainEqual(["cmd_rate_limit_resume_cancel", { sessionId: "term-2" }]);
    expect(rateLimitResumeStore.forSession("term-2")).toBeNull();

    rateLimitResumeStore._setForTest([sampleResume]);
    await rateLimitResumeStore.resumeNow("term-1");
    expect(calls.invoke).toContainEqual(["cmd_rate_limit_resume_now", { sessionId: "term-1" }]);
    expect(rateLimitResumeStore.forSession("term-1")).toBeNull();
  });
});
