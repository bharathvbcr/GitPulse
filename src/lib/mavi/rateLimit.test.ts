import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import { STATUS_LABEL, STATUS_PRIORITY, statusTone, threadStatus } from "./threads";

describe("Mavi rate-limit auto-resume state", () => {
  it("populates structured rateLimit from mavi_rate_limit and clears on mavi_rate_limit_cleared", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_rate_limit",
        provider: "claude",
        resume_at_ms: 1_700_000_060_000,
        attempt: 1,
        max_attempts: 3,
        active_permits: 2,
        reason: "usage limit reached",
      }),
      1,
    );
    expect(state.rateLimit).toEqual({
      provider: "claude",
      resume_at_ms: 1_700_000_060_000,
      attempt: 1,
      max_attempts: 3,
      active_permits: 2,
      reason: "usage limit reached",
    });

    applyLine(state, JSON.stringify({ type: "mavi_rate_limit_cleared", reason: "cancelled" }), 2);
    expect(state.rateLimit).toBeNull();
  });

  it("clears rateLimit on user input, interrupt, exit, and successful result", () => {
    const cases = [
      JSON.stringify({ type: "mavi_user", turn: 2, text: "manual override" }),
      JSON.stringify({ type: "mavi_interrupt" }),
      JSON.stringify({ type: "mavi_exit", exit: "exited", ok: true }),
      JSON.stringify({ type: "result", subtype: "success", is_error: false }),
    ];

    for (const clearingLine of cases) {
      const state = emptyThread();
      applyLine(
        state,
        JSON.stringify({
          type: "mavi_rate_limit",
          provider: "codex",
          resume_at_ms: 1_700_000_060_000,
          attempt: 1,
          max_attempts: 3,
          active_permits: 0,
        }),
        1,
      );
      expect(state.rateLimit).not.toBeNull();
      applyLine(state, clearingLine, 2);
      expect(state.rateLimit).toBeNull();
    }
  });

  it("keeps rateLimit across a rate_limited turn result and emits a warning notice when exhausted", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_rate_limit",
        provider: "codex",
        resume_at_ms: 1_700_000_060_000,
        attempt: 2,
        max_attempts: 3,
        active_permits: 1,
      }),
      1,
    );
    applyLine(
      state,
      JSON.stringify({ type: "result", subtype: "error_during_execution", is_error: true, rate_limited: true }),
      2,
    );
    expect(state.rateLimit).not.toBeNull();

    applyLine(
      state,
      JSON.stringify({ type: "mavi_rate_limit_exhausted", provider: "codex", attempt: 4, max_attempts: 3 }),
      3,
    );
    expect(state.rateLimit).toBeNull();
    const notices = state.items.filter((item) => item.kind === "notice");
    expect(notices).toHaveLength(1);
    expect(notices[0]!.tone).toBe("warn");
    expect(notices[0]!.text).toContain("Codex usage limit reached");
  });

  it("populates provisional rateLimit from raw rate_limit_event without pushing a duplicate static notice", () => {
    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "rate_limit_event",
        rate_limit_info: { status: "rejected", retryAfter: 45, provider: "claude" },
      }),
      1,
      1_700_000_000_000,
    );
    expect(state.rateLimit?.resume_at_ms).toBe(1_700_000_045_000);
    expect(state.items.filter((item) => item.kind === "notice")).toHaveLength(0);
  });

  it("maps rate_limited phase to warn status with priority above working", () => {
    const status = threadStatus(
      { seenAt: 0 },
      { phase: "rate_limited", last_activity_ms: 100, background_tasks: 0, exit_ok: false },
      null,
      true,
    );
    expect(status).toBe("rate_limited");
    expect(STATUS_LABEL[status]).toBe("Rate limited");
    expect(statusTone(status)).toBe("warn");
    expect(STATUS_PRIORITY.indexOf("rate_limited")).toBeLessThan(STATUS_PRIORITY.indexOf("working"));
  });
});
