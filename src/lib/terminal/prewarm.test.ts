import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  createPrewarmLedger,
  nextPrewarm,
  PREWARM_MAX,
  type PageWarmCount,
  PREWARM_SETTLE_MAX_MS,
  whenIdle,
} from "./prewarm";

const order = ["a", "b", "c", "d", "e"];

describe("nextPrewarm", () => {
  it("picks the deferred tab nearest the active one, the earlier of two equally near", () => {
    expect(
      nextPrewarm({
        order,
        activeId: "c",
        deferred: new Set(["a", "b", "d", "e"]),
        warmed: 0,
        busy: false,
      }),
    ).toBe("b");
    expect(
      nextPrewarm({ order, activeId: "a", deferred: new Set(["c", "e"]), warmed: 0, busy: false }),
    ).toBe("c");
  });
  it("starts from the front of the strip when nothing is active", () => {
    expect(
      nextPrewarm({ order, activeId: null, deferred: new Set(["d", "b"]), warmed: 0, busy: false }),
    ).toBe("b");
  });
  it("warms one at a time: nothing while a warmed tab is still starting", () => {
    expect(
      nextPrewarm({ order, activeId: "a", deferred: new Set(["b"]), warmed: 1, busy: true }),
    ).toBeNull();
  });
  it("is bounded: a page warms at most PREWARM_MAX tabs", () => {
    expect(
      nextPrewarm({
        order,
        activeId: "a",
        deferred: new Set(["b"]),
        warmed: PREWARM_MAX,
        busy: false,
      }),
    ).toBeNull();
    expect(
      nextPrewarm({
        order,
        activeId: "a",
        deferred: new Set(["b"]),
        warmed: PREWARM_MAX - 1,
        busy: false,
      }),
    ).toBe("b");
  });
  it("has nothing to do without deferred tabs", () => {
    expect(
      nextPrewarm({ order, activeId: "a", deferred: new Set(), warmed: 0, busy: false }),
    ).toBeNull();
  });
});

describe("whenIdle", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });
  it("waits the delay, then the idle callback, and never runs once cancelled", () => {
    let idle: (() => void) | null = null;
    vi.stubGlobal("requestIdleCallback", (fn: () => void) => {
      idle = fn;
      return 1;
    });
    vi.stubGlobal("cancelIdleCallback", () => {
      idle = null;
    });
    const run = vi.fn();
    whenIdle(run, 100);
    vi.advanceTimersByTime(99);
    expect(idle).toBeNull();
    vi.advanceTimersByTime(1);
    expect(run).not.toHaveBeenCalled();
    idle!();
    expect(run).toHaveBeenCalledTimes(1);

    const cancelled = vi.fn();
    const cancel = whenIdle(cancelled, 100);
    cancel();
    vi.advanceTimersByTime(500);
    expect(cancelled).not.toHaveBeenCalled();
  });
  it("runs after the delay where there is no idle callback", () => {
    vi.stubGlobal("requestIdleCallback", undefined);
    const run = vi.fn();
    whenIdle(run, 50);
    vi.advanceTimersByTime(50);
    expect(run).toHaveBeenCalledTimes(1);
  });
});

describe("createPrewarmLedger", () => {
  const strip = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
  const input = (deferred: string[]) => ({
    order: strip,
    activeId: "a",
    deferred: new Set(deferred),
  });

  it("takes a tab over and records it in one call, so the bound and the one-at-a-time gate hold", () => {
    const ledger = createPrewarmLedger();
    const taken: string[] = [];
    ledger.begin("b", 0, (id) => taken.push(id));
    expect(taken).toEqual(["b"]);
    expect(ledger.warmedCount()).toBe(1);
    expect(ledger.isSettling("b")).toBe(true);
    // busy: nothing else is planned while b settles
    expect(ledger.plan(input(["c", "d"]))).toBeNull();
  });

  it("plans the next tab once the last has settled, and never past PREWARM_MAX", () => {
    const ledger = createPrewarmLedger();
    const deferred = strip.slice(1);
    let now = 0;
    for (let n = 0; n < PREWARM_MAX; n++) {
      const next = ledger.plan(input(deferred));
      expect(next).not.toBeNull();
      ledger.begin(next!, now, () => deferred.splice(deferred.indexOf(next!), 1));
      expect(
        ledger.settle(
          now,
          () => "running",
          () => true,
        ),
      ).toEqual([next]);
      now += 300;
    }
    expect(ledger.plan(input(deferred))).toBeNull();
    expect(ledger.warmedCount()).toBe(PREWARM_MAX);
  });

  it("releases a tab on a settled status, when it is gone, or when it has settled too long", () => {
    const ledger = createPrewarmLedger();
    ledger.begin("b", 0, () => {});
    expect(
      ledger.settle(
        10,
        () => undefined,
        () => true,
      ),
    ).toEqual([]);
    expect(
      ledger.settle(
        10,
        () => "starting",
        () => true,
      ),
    ).toEqual([]);
    expect(
      ledger.settle(
        PREWARM_SETTLE_MAX_MS - 1,
        () => "starting",
        () => true,
      ),
    ).toEqual([]);
    expect(
      ledger.settle(
        PREWARM_SETTLE_MAX_MS,
        () => "starting",
        () => true,
      ),
    ).toEqual(["b"]);
    ledger.begin("c", 0, () => {});
    expect(
      ledger.settle(
        1,
        () => undefined,
        () => false,
      ),
    ).toEqual(["c"]);
    ledger.begin("d", 0, () => {});
    expect(
      ledger.settle(
        1,
        () => "exited",
        () => true,
      ),
    ).toEqual(["d"]);
    ledger.begin("e", 0, () => {});
    expect(
      ledger.settle(
        1,
        () => "error",
        () => true,
      ),
    ).toEqual(["e"]);
  });

  it("counts a page's warm-ups across panels, so a second panel cannot warm past the bound", () => {
    const page: PageWarmCount = { count: 0 };
    const first = createPrewarmLedger(1, page);
    const second = createPrewarmLedger(1, page);
    first.begin("b", 0, () => {});
    first.settle(
      1,
      () => "running",
      () => true,
    );
    expect(second.plan(input(["c"]))).toBeNull();
    expect(page.count).toBe(1);
  });

  it("takes the bound from the plan when it names one, so a host that shrinks stops warming", () => {
    const ledger = createPrewarmLedger(6);
    expect(ledger.plan({ ...input(["b"]), max: 0 })).toBeNull();
    expect(ledger.plan({ ...input(["b"]), max: 1 })).toBe("b");
    expect(ledger.plan(input(["b"]))).toBe("b");
  });
});
