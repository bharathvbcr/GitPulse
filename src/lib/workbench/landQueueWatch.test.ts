// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";

import type { LandQueueStatusSnapshot, LandQueueTrainEvent } from "./attemptWorktree";
import { watchLandQueue } from "./landQueueWatch";

/** Stands in for the event bus of the app: every listener gets every event. */
function bus() {
  const handlers = new Set<(event: LandQueueTrainEvent) => void>();
  return {
    handlers,
    listen: async (handler: (event: LandQueueTrainEvent) => void) => {
      handlers.add(handler);
      return () => void handlers.delete(handler);
    },
    emit: (event: LandQueueTrainEvent) => handlers.forEach((handler) => handler(event)),
  };
}

function train(repo: string, transition: string, at: number, from = `/${repo}`): LandQueueTrainEvent {
  return {
    repo_path: from,
    repo_key: `/${repo}/.git`,
    target_branch: "main",
    transition,
    active: transition !== "idle",
    effective_depth: 1,
    configured_depth: 1,
    governor_clamp_reason: null,
    speculative_train_hits: 0,
    train_invalidations: 0,
    bisection_steps: 0,
    tree_verify_cache_hits: 0,
    cas_attempts: 0,
    slots: [],
    timestamp_ms: at,
  };
}

function snapshot(repo: string, transition: string, at: number): LandQueueStatusSnapshot {
  return { ...train(repo, transition, at), post_land_restack_mode: "auto" };
}

/** An answer that arrives when the test says so. */
function later<T>() {
  let answer!: (value: T) => void;
  let fail!: (reason: unknown) => void;
  const promise = new Promise<T>((resolve, reject) => {
    answer = resolve;
    fail = reject;
  });
  return { promise, answer, fail };
}

const settled = () => new Promise<void>((resolve) => setImmediate(resolve));

function watch(events: ReturnType<typeof bus>, status: () => Promise<LandQueueStatusSnapshot>) {
  const seen: string[] = [];
  const show = vi.fn((next: LandQueueStatusSnapshot) => void seen.push(next.transition));
  return { seen, show, ...watchLandQueue({ listen: events.listen, status, show }) };
}

describe("following the merge train of a repository", () => {
  // Compared by path, "idle" from the main checkout never reached a tab on a linked
  // worktree, which had learned "verifying" from the question.
  it("takes the events of the same repository from another worktree, and no others", async () => {
    const events = bus();
    const tab = watch(events, async () => snapshot("app", "verifying", 10));
    await settled();
    events.emit(train("other", "landing", 20));
    events.emit(train("app", "idle", 30, "/app/wts/lane"));
    expect(tab.seen).toEqual(["verifying", "idle"]);
    expect(tab.show.mock.lastCall?.[0].post_land_restack_mode).toBe("auto");
  });

  it("does not let a late answer overwrite a newer event", async () => {
    const events = bus();
    const [first, second] = [later<LandQueueStatusSnapshot>(), later<LandQueueStatusSnapshot>()];
    const answers = [first.promise, second.promise];
    const tab = watch(events, () => answers.shift()!);
    await settled();
    // Before the first answer nobody knows whose events these are.
    events.emit(train("other", "landing", 40));
    events.emit(train("app", "idle", 30));
    expect(tab.seen).toEqual([]);
    first.answer(snapshot("app", "verifying", 10));
    await settled();
    expect(tab.seen.at(-1)).toBe("idle");

    const asked = tab.refresh();
    events.emit(train("app", "landing", 60));
    second.answer(snapshot("app", "verifying", 50));
    await asked;
    expect(tab.seen.at(-1)).toBe("landing");
    // Nor one event an earlier one.
    events.emit(train("app", "verifying", 55));
    expect(tab.seen.at(-1)).toBe("landing");
  });

  it("believes the answer when a train has stopped without saying so", async () => {
    const events = bus();
    const answers = [snapshot("app", "verifying", 10), snapshot("app", "idle", 10)];
    const tab = watch(events, async () => answers.shift()!);
    await settled();
    await tab.refresh();
    expect(tab.seen.at(-1)).toBe("idle");
  });

  it("changes the repository without showing anything of the old one", async () => {
    const events = bus();
    const slow = later<LandQueueStatusSnapshot>();
    const old = watch(events, () => slow.promise);
    await settled();
    old.stop();
    const next = watch(events, async () => snapshot("next", "idle", 5));
    await settled();
    expect(events.handlers.size).toBe(1);
    slow.answer(snapshot("app", "verifying", 10));
    events.emit(train("app", "landing", 20));
    events.emit(train("next", "landing", 20));
    await settled();
    expect(old.seen).toEqual([]);
    expect(next.seen).toEqual(["idle", "landing"]);
  });

  it("takes its listener off even when it is stopped before that is there", async () => {
    const events = bus();
    watch(events, async () => snapshot("app", "idle", 1)).stop();
    await settled();
    expect(events.handlers.size).toBe(0);
  });

  it("stays quiet when nobody can answer, and catches up when somebody can", async () => {
    const events = bus();
    const answers = [Promise.reject(new Error("no such command")), Promise.resolve(snapshot("app", "idle", 1))];
    const tab = watch(events, () => answers.shift()!);
    await settled();
    events.emit(train("app", "landing", 2));
    expect(tab.seen).toEqual([]);
    await tab.refresh();
    expect(tab.seen.at(-1)).toBe("landing");
  });
});
