import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ACTIVITY_PUBLISH_MS,
  createSessionActivity,
  sessionActivity,
  sessionActivityStructural,
  type SessionActivity,
} from "./sessionActivity";

describe("subscribeSession", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("notifies only when the target session entry changes by reference and ignores unrelated sessions", () => {
    vi.useFakeTimers();
    let now = 1_000;
    const activity = createSessionActivity(() => now);
    const seenA: Array<SessionActivity | undefined> = [];
    const seenB: Array<SessionActivity | undefined> = [];

    const unsubA = activity.subscribeSession("pty-a", (entry) => seenA.push(entry));
    const unsubB = activity.subscribeSession("pty-b", (entry) => seenB.push(entry));

    // Initial synchronous notification with undefined.
    expect(seenA).toEqual([undefined]);
    expect(seenB).toEqual([undefined]);

    // Output in session A wakes only A, never B.
    activity.output("pty-a");
    expect(seenA).toHaveLength(2);
    expect(seenA[1]?.lastOutputAt).toBe(1_000);
    expect(seenB).toHaveLength(1);

    // Further 1 Hz output in session A wakes A again and still never wakes B.
    now += ACTIVITY_PUBLISH_MS;
    activity.output("pty-a");
    expect(seenA).toHaveLength(3);
    expect(seenA[2]?.lastOutputAt).toBe(1_000 + ACTIVITY_PUBLISH_MS);
    expect(seenB).toHaveLength(1);

    // Attention in session B wakes only B, never A.
    activity.announce({
      session: "pty-b",
      channel: "hook",
      event: "permission_prompt",
      detail: "Approve command",
    });
    expect(seenA).toHaveLength(3);
    expect(seenB).toHaveLength(2);
    expect(seenB[1]?.attention?.detail).toBe("Approve command");

    // Forgetting session B notifies B with undefined and never wakes A.
    activity.forget("pty-b");
    expect(seenA).toHaveLength(3);
    expect(seenB).toHaveLength(3);
    expect(seenB[2]).toBeUndefined();

    // Subsequent unrelated publishes after forget do not re-notify B with undefined.
    now += ACTIVITY_PUBLISH_MS;
    activity.output("pty-a");
    expect(seenA).toHaveLength(4);
    expect(seenB).toHaveLength(3);

    unsubA();
    unsubB();
  });
});

describe("sessionActivityStructural", () => {
  afterEach(() => {
    vi.useRealTimers();
    sessionActivity.forget("pty-struct-1");
    sessionActivity.forget("pty-struct-2");
  });

  it("skips 1 Hz lastOutputAt-only ticks and fires on structural changes", () => {
    vi.useFakeTimers();
    const notifications: Array<ReadonlyMap<string, SessionActivity>> = [];
    const unsub = sessionActivityStructural.subscribe((map) => notifications.push(map));

    // Initial subscribe delivers current snapshot.
    expect(notifications).toHaveLength(1);

    // First output for a new session is structural (entry added).
    sessionActivity.output("pty-struct-1");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    const afterFirstOutput = notifications.length;
    expect(afterFirstOutput).toBeGreaterThanOrEqual(2);

    // Subsequent lastOutputAt-only ticks do NOT notify structural subscribers.
    for (let i = 0; i < 5; i += 1) {
      vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
      sessionActivity.output("pty-struct-1");
      vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    }
    expect(notifications).toHaveLength(afterFirstOutput);

    // Structural change (attention announce) notifies immediately.
    sessionActivity.announce({
      session: "pty-struct-1",
      channel: "hook",
      event: "turn_finished",
      detail: "Done",
    });
    expect(notifications).toHaveLength(afterFirstOutput + 1);
    expect(notifications.at(-1)?.get("pty-struct-1")?.attention?.detail).toBe("Done");

    // Dismissing attention is structural and notifies.
    expect(sessionActivity.dismiss("pty-struct-1")).toBe(true);
    expect(notifications).toHaveLength(afterFirstOutput + 2);
    expect(notifications.at(-1)?.get("pty-struct-1")?.attention).toBeNull();

    // Forgetting a session is structural and notifies.
    sessionActivity.forget("pty-struct-1");
    expect(notifications).toHaveLength(afterFirstOutput + 3);
    expect(notifications.at(-1)?.has("pty-struct-1")).toBe(false);

    unsub();
  });
});
