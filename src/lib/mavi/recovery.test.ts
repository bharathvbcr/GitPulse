import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  HOST_RECOVERY_ID,
  MAVI_RECOVERY_BACKOFF_MS,
  MAVI_RECOVERY_MAX_AUTO_ATTEMPTS,
  MaviRecoveryController,
  diffRecoveryId,
  queueRecoveryId,
  replayRecoveryId,
  sendRecoveryId,
} from "./recovery.svelte";

describe("MaviRecoveryController", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-01-01T00:00:00.000Z"));
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("schedules bounded exponential backoff (2s, 4s, 8s) and caps auto-retries at 3 for host and replay", async () => {
    const controller = new MaviRecoveryController();
    const retry = vi.fn(async () => {
      throw new Error("Host unavailable");
    });

    controller.report({
      id: HOST_RECOVERY_ID,
      scope: "host",
      label: "Mavi host",
      message: "Host unavailable",
      retry,
    });

    const initial = controller.get(HOST_RECOVERY_ID)!;
    expect(initial.attempts).toBe(0);
    expect(initial.maxAttempts).toBe(MAVI_RECOVERY_MAX_AUTO_ATTEMPTS);
    expect(initial.nextRetryAt).toBe(Date.now() + MAVI_RECOVERY_BACKOFF_MS[0]);

    // Attempt 1 after 2s
    await vi.advanceTimersByTimeAsync(MAVI_RECOVERY_BACKOFF_MS[0]);
    expect(retry).toHaveBeenCalledTimes(1);
    expect(controller.get(HOST_RECOVERY_ID)?.attempts).toBe(1);
    expect(controller.get(HOST_RECOVERY_ID)?.nextRetryAt).toBe(Date.now() + MAVI_RECOVERY_BACKOFF_MS[1]);

    // Attempt 2 after 4s
    await vi.advanceTimersByTimeAsync(MAVI_RECOVERY_BACKOFF_MS[1]);
    expect(retry).toHaveBeenCalledTimes(2);
    expect(controller.get(HOST_RECOVERY_ID)?.attempts).toBe(2);
    expect(controller.get(HOST_RECOVERY_ID)?.nextRetryAt).toBe(Date.now() + MAVI_RECOVERY_BACKOFF_MS[2]);

    // Attempt 3 after 8s -> capped, no further timer scheduled
    await vi.advanceTimersByTimeAsync(MAVI_RECOVERY_BACKOFF_MS[2]);
    expect(retry).toHaveBeenCalledTimes(3);
    expect(controller.get(HOST_RECOVERY_ID)?.attempts).toBe(3);
    expect(controller.get(HOST_RECOVERY_ID)?.nextRetryAt).toBeNull();

    // Advancing further triggers no more background attempts
    await vi.advanceTimersByTimeAsync(60_000);
    expect(retry).toHaveBeenCalledTimes(3);
  });

  it("recovers automatically when a scheduled replay retry succeeds", async () => {
    const controller = new MaviRecoveryController();
    let calls = 0;
    const id = replayRecoveryId("t1");
    const retry = vi.fn(async () => {
      calls += 1;
      if (calls === 1) throw new Error("Temporary timeout");
    });

    controller.report({
      id,
      scope: "replay",
      label: "Fix parser",
      message: "Temporary timeout",
      threadKey: "t1",
      retry,
    });

    // First auto-retry fails at 2s
    await vi.advanceTimersByTimeAsync(MAVI_RECOVERY_BACKOFF_MS[0]);
    expect(controller.has(id)).toBe(true);
    expect(controller.get(id)?.attempts).toBe(1);

    // Second auto-retry succeeds at +4s and clears the issue
    await vi.advanceTimersByTimeAsync(MAVI_RECOVERY_BACKOFF_MS[1]);
    expect(retry).toHaveBeenCalledTimes(2);
    expect(controller.has(id)).toBe(false);
    expect(controller.count).toBe(0);
  });

  it("never auto-retries mutating send, queue, or on-demand diff issues", async () => {
    const controller = new MaviRecoveryController();
    const sendRetry = vi.fn(async () => {});
    const queueRetry = vi.fn(async () => {});
    const diffRetry = vi.fn(async () => {});

    controller.report({
      id: sendRecoveryId("t1"),
      scope: "send",
      label: "Thread 1",
      message: "Send failed",
      threadKey: "t1",
      retry: sendRetry,
    });
    controller.report({
      id: queueRecoveryId("t1"),
      scope: "queue",
      label: "Thread 1",
      message: "Queue flush failed",
      threadKey: "t1",
      retry: queueRetry,
    });
    controller.report({
      id: diffRecoveryId("s1", "src/a.ts"),
      scope: "diff",
      label: "src/a.ts",
      message: "Diff failed",
      threadKey: "t1",
      sessionId: "s1",
      retry: diffRetry,
    });

    expect(controller.nextRetryAt).toBeNull();
    expect(controller.get(sendRecoveryId("t1"))?.maxAttempts).toBe(0);
    expect(controller.get(queueRecoveryId("t1"))?.maxAttempts).toBe(0);
    expect(controller.get(diffRecoveryId("s1", "src/a.ts"))?.maxAttempts).toBe(0);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(sendRetry).not.toHaveBeenCalled();
    expect(queueRetry).not.toHaveBeenCalled();
    expect(diffRetry).not.toHaveBeenCalled();
  });

  it("cancels pending timers on dismiss, dismissAll, clearThread, and disposeTimers", async () => {
    const controller = new MaviRecoveryController();
    const hostRetry = vi.fn(async () => {});
    const replayRetry1 = vi.fn(async () => {});
    const replayRetry2 = vi.fn(async () => {});

    controller.report({
      id: HOST_RECOVERY_ID,
      scope: "host",
      label: "Mavi host",
      message: "Down",
      retry: hostRetry,
    });
    controller.report({
      id: replayRecoveryId("t1"),
      scope: "replay",
      label: "Thread 1",
      message: "Timeout",
      threadKey: "t1",
      sessionId: "s1",
      retry: replayRetry1,
    });
    controller.report({
      id: diffRecoveryId("s1", "src/x.ts"),
      scope: "diff",
      label: "src/x.ts",
      message: "Diff failed",
      threadKey: "t1",
      sessionId: "s1",
    });
    controller.report({
      id: replayRecoveryId("t2"),
      scope: "replay",
      label: "Thread 2",
      message: "Timeout",
      threadKey: "t2",
      sessionId: "s2",
      retry: replayRetry2,
    });

    // clearThread removes both replay and diff issues for t1/s1 and cancels replayRetry1
    controller.clearThread("t1", "s1");
    expect(controller.has(replayRecoveryId("t1"))).toBe(false);
    expect(controller.has(diffRecoveryId("s1", "src/x.ts"))).toBe(false);

    // dismiss removes host and cancels hostRetry
    controller.dismiss(HOST_RECOVERY_ID);
    expect(controller.has(HOST_RECOVERY_ID)).toBe(false);

    // disposeTimers cancels remaining timer (t2) without removing the issue
    controller.disposeTimers();
    expect(controller.has(replayRecoveryId("t2"))).toBe(true);
    expect(controller.get(replayRecoveryId("t2"))?.nextRetryAt).toBeNull();

    await vi.advanceTimersByTimeAsync(60_000);
    expect(hostRetry).not.toHaveBeenCalled();
    expect(replayRetry1).not.toHaveBeenCalled();
    expect(replayRetry2).not.toHaveBeenCalled();

    controller.dismissAll();
    expect(controller.count).toBe(0);
  });

  it("runs manual retry and retryAll immediately and cancels pending backoff timers", async () => {
    const controller = new MaviRecoveryController();
    const order: string[] = [];
    const hostRetry = vi.fn(async () => {
      order.push("host");
    });
    const replayRetry = vi.fn(async () => {
      order.push("replay");
    });

    controller.report({
      id: replayRecoveryId("t1"),
      scope: "replay",
      label: "Thread 1",
      message: "Timeout",
      threadKey: "t1",
      retry: replayRetry,
    });
    controller.report({
      id: HOST_RECOVERY_ID,
      scope: "host",
      label: "Mavi host",
      message: "Host down",
      retry: hostRetry,
    });

    await controller.retryAll();
    expect(order).toEqual(["host", "replay"]);
    expect(controller.count).toBe(0);

    // No lingering timers fire after manual recovery
    await vi.advanceTimersByTimeAsync(60_000);
    expect(hostRetry).toHaveBeenCalledTimes(1);
    expect(replayRetry).toHaveBeenCalledTimes(1);
  });
});
