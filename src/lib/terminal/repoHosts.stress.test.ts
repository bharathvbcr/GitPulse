import { describe, expect, it } from "vitest";
import { nextHostedTerminals } from "./repoHosts";
import { DEFAULT_TERMINAL_SESSIONS } from "./sessionLimit";
import { MAX_OPEN_TABS } from "../repos/tabModel";
import { mulberry32 } from "../__tests__/prng";

/**
 * The hosting rule under churn.
 *
 * `nextHostedTerminals` decides which repository tabs own a mounted terminal
 * panel, and a mounted panel spawns a PTY. So this is not a rendering
 * question: every element this set gains that the user did not ask for is a
 * process started in a repository they were only reading, and a slot taken
 * from the process-global `MAX_PTY_SESSIONS` budget.
 *
 * Tested as invariants over randomized sequences rather than as a handful of
 * transitions. The regression it replaces — every visited repository latching
 * a panel — was invisible to the unit tests because each individual
 * transition looked correct in isolation; only "walk around the workspace for
 * a while and see what accumulated" shows it.
 */

/** A workspace the model walks: open repository tabs and each one's dock. */
interface World {
  openTabs: string[];
  activeTabId: string | null;
  /** Repository tabs on which the USER has opened the terminal. */
  docks: Set<string>;
}

function step(world: World, hosted: ReadonlySet<string>): Set<string> {
  return nextHostedTerminals(
    hosted,
    world.openTabs,
    world.activeTabId,
    world.activeTabId !== null && world.docks.has(world.activeTabId),
  );
}

/**
 * The world the randomized walks below draw tabs from. It used to be
 * `MAX_OPEN_TABS`, back when that was 24. Now that the workspace holds up to
 * 1000 repositories, forty seeds of four hundred steps over that many would
 * only make every walk slower, not different, so the walks keep a world of
 * their own: still well past the old cap. The single-pass checks further
 * down still run at the full bound.
 */
const CHURN_WORLD = 64;

describe("terminal hosting under churn", () => {
  // Forty seeds of four hundred steps is a few thousand set walks. On a
  // loaded Ubuntu runner that crossed Vitest's 5s default by a hair and
  // failed the CI leg the release gate treats as "not green".
  it("never hosts a repository whose dock the user never opened", { timeout: 20_000 }, () => {
    for (let seed = 1; seed <= 40; seed += 1) {
      const random = mulberry32(seed);
      const all = Array.from({ length: CHURN_WORLD }, (_, i) => `tab-${i}`);
      const world: World = { openTabs: [...all], activeTabId: all[0], docks: new Set() };
      let hosted: ReadonlySet<string> = new Set<string>();
      /** Every tab that was ever active while ITS dock was open. */
      const everInvited = new Set<string>();
      const violations: string[] = [];

      for (let i = 0; i < 400; i += 1) {
        const roll = random();
        if (roll < 0.55) {
          // Switch repository tabs — the motion that used to spawn shells.
          world.activeTabId = world.openTabs[Math.floor(random() * world.openTabs.length)] ?? null;
        } else if (roll < 0.7 && world.activeTabId) {
          world.docks.add(world.activeTabId);
        } else if (roll < 0.8 && world.activeTabId) {
          world.docks.delete(world.activeTabId);
        } else if (roll < 0.9 && world.openTabs.length > 1) {
          const victim = world.openTabs[Math.floor(random() * world.openTabs.length)];
          world.openTabs = world.openTabs.filter((id) => id !== victim);
          world.docks.delete(victim);
          if (world.activeTabId === victim) world.activeTabId = world.openTabs[0] ?? null;
        } else {
          const candidate = all[Math.floor(random() * all.length)];
          if (!world.openTabs.includes(candidate)) world.openTabs.push(candidate);
        }

        if (world.activeTabId && world.docks.has(world.activeTabId)) {
          everInvited.add(world.activeTabId);
        }
        hosted = step(world, hosted);

        // Checked with plain comparisons and asserted once per seed: building
        // an expect() and its message for every hosted tab at every step was
        // ~2M assertion objects, which is what made this test slow.
        for (const id of hosted) {
          // 1. A panel only ever exists for an OPEN repository tab: closing
          //    the tab is what disposes the panel and kills its shells.
          if (!world.openTabs.includes(id))
            violations.push(`seed ${seed} step ${i}: ${id} hosted but not open`);
          // 2. THE DECOUPLING. Nothing is hosted that the user did not open a
          //    terminal on while looking at it. Merely visiting a repository —
          //    however many times, with a shell running elsewhere — hosts
          //    nothing.
          if (!everInvited.has(id))
            violations.push(`seed ${seed} step ${i}: ${id} hosted uninvited`);
        }
      }
      expect(
        violations.slice(0, 5).join("\n"),
        `seed ${seed}: ${violations.length} violation(s)`,
      ).toBe("");
    }
  });

  it("does not grow the hosted set while the user walks past closed docks", () => {
    const all = Array.from({ length: MAX_OPEN_TABS }, (_, i) => `tab-${i}`);
    // One repository has a shell; every other dock is shut.
    const world: World = { openTabs: [...all], activeTabId: "tab-0", docks: new Set(["tab-0"]) };
    let hosted: ReadonlySet<string> = step(world, new Set<string>());
    expect(hosted).toEqual(new Set(["tab-0"]));

    for (let lap = 0; lap < 20; lap += 1) {
      for (const id of all) {
        world.activeTabId = id;
        const before = hosted;
        hosted = step(world, hosted);
        if (id !== "tab-0") {
          // Identity, not just equality: an unchanged membership must return
          // the SAME set, or the dock's `$effect` reassigns state every
          // switch and re-renders every panel for nothing.
          expect(hosted).toBe(before);
        }
      }
    }
    expect(hosted).toEqual(new Set(["tab-0"]));
  });

  it("stays within the PTY budget when the user opens a dock in every repository", () => {
    // Hosting does not enforce the session ceiling — the registry does, with
    // a visible spawn error — but the shape of the demand is worth pinning:
    // it is bounded by the repositories the user actually opened a dock on,
    // never by the number they visited.
    //
    // The two ceilings move independently, so this pins the shape rather than
    // either constant. It used to assert MAX_OPEN_TABS > DEFAULT_TERMINAL_SESSIONS,
    // true while the caps were 24 and 16; raising the session cap to 32 made
    // that premise false and the assertion failed on a rule that had not
    // changed. Guarding on `invited` is what actually keeps the run
    // non-vacuous: far more repositories are visited than were ever invited.
    const all = Array.from({ length: MAX_OPEN_TABS }, (_, i) => `tab-${i}`);
    const invited = all.slice(0, 5);
    expect(all.length).toBeGreaterThan(invited.length);
    const world: World = { openTabs: [...all], activeTabId: null, docks: new Set(invited) };
    let hosted: ReadonlySet<string> = new Set<string>();

    for (const id of all) {
      world.activeTabId = id;
      hosted = step(world, hosted);
    }
    expect(hosted).toEqual(new Set(invited));
    expect(hosted.size).toBeLessThanOrEqual(DEFAULT_TERMINAL_SESSIONS);
  });

  it("drops panels for closed tabs even in a burst that closes most of the workspace", () => {
    const all = Array.from({ length: MAX_OPEN_TABS }, (_, i) => `tab-${i}`);
    const world: World = { openTabs: [...all], activeTabId: null, docks: new Set(all) };
    let hosted: ReadonlySet<string> = new Set<string>();
    for (const id of all) {
      world.activeTabId = id;
      hosted = step(world, hosted);
    }
    expect(hosted.size).toBe(MAX_OPEN_TABS);

    world.openTabs = ["tab-3"];
    world.activeTabId = "tab-3";
    hosted = step(world, hosted);
    expect(hosted).toEqual(new Set(["tab-3"]));

    world.openTabs = [];
    world.activeTabId = null;
    hosted = step(world, hosted);
    expect(hosted.size).toBe(0);
  });

  it("re-hosts a reopened repository only when its dock is opened again", () => {
    const world: World = { openTabs: ["a", "b"], activeTabId: "a", docks: new Set(["a"]) };
    let hosted: ReadonlySet<string> = step(world, new Set<string>());
    expect(hosted).toEqual(new Set(["a"]));

    // Close "a" — the panel goes, and with it the shells.
    world.openTabs = ["b"];
    world.activeTabId = "b";
    world.docks.delete("a");
    hosted = step(world, hosted);
    expect(hosted.size).toBe(0);

    // Reopening the repository must NOT resurrect a panel by itself; the old
    // one is gone and a new one is a new process.
    world.openTabs = ["b", "a"];
    world.activeTabId = "a";
    hosted = step(world, hosted);
    expect(hosted.size).toBe(0);

    world.docks.add("a");
    hosted = step(world, hosted);
    expect(hosted).toEqual(new Set(["a"]));
  });

  it("ignores an active id that is not an open tab, however often it recurs", () => {
    const world: World = { openTabs: ["a"], activeTabId: "ghost", docks: new Set(["ghost", "a"]) };
    let hosted: ReadonlySet<string> = new Set<string>();
    for (let i = 0; i < 100; i += 1) hosted = step(world, hosted);
    expect(hosted.size).toBe(0);
  });

  /**
   * Task launches in the mix. A launch queues a request for a checkout and
   * opens it as a background tab; the request is consumed when its panel
   * mounts. Two rules must hold together under any interleaving: every open
   * tab a request waits for IS hosted (otherwise the agent never starts and
   * the reader, still on the task sheet, sees nothing happen), and nothing
   * is hosted that neither the user nor a request asked for.
   */
  it(
    "hosts every waited-for tab, and nothing nobody asked for, under churn",
    { timeout: 20_000 },
    () => {
      for (let seed = 1; seed <= 40; seed += 1) {
        const random = mulberry32(seed * 7919);
        const all = Array.from({ length: CHURN_WORLD }, (_, i) => `tab-${i}`);
        const world: World = { openTabs: all.slice(0, 4), activeTabId: all[0], docks: new Set() };
        const waiting = new Set<string>();
        let hosted: ReadonlySet<string> = new Set<string>();
        const asked = new Set<string>();
        const violations: string[] = [];

        for (let i = 0; i < 400; i += 1) {
          const roll = random();
          const pick = () => all[Math.floor(random() * all.length)];
          if (roll < 0.25) {
            // A task launch: queue, then open the checkout in the background.
            const target = pick();
            waiting.add(target);
            if (!world.openTabs.includes(target) && world.openTabs.length < CHURN_WORLD)
              world.openTabs.push(target);
          } else if (roll < 0.4) {
            // The panel consumed a request (only a hosted panel can).
            for (const id of waiting)
              if (hosted.has(id)) {
                waiting.delete(id);
                break;
              }
          } else if (roll < 0.6) {
            world.activeTabId =
              world.openTabs[Math.floor(random() * world.openTabs.length)] ?? null;
          } else if (roll < 0.7 && world.activeTabId) {
            world.docks.add(world.activeTabId);
          } else if (roll < 0.85 && world.openTabs.length > 1) {
            const victim = world.openTabs[Math.floor(random() * world.openTabs.length)];
            world.openTabs = world.openTabs.filter((id) => id !== victim);
            world.docks.delete(victim);
            if (world.activeTabId === victim) world.activeTabId = world.openTabs[0] ?? null;
          } else {
            const candidate = pick();
            if (!world.openTabs.includes(candidate) && world.openTabs.length < CHURN_WORLD)
              world.openTabs.push(candidate);
          }
          if (world.activeTabId && world.docks.has(world.activeTabId)) asked.add(world.activeTabId);
          for (const id of waiting) if (world.openTabs.includes(id)) asked.add(id);

          hosted = nextHostedTerminals(
            hosted,
            world.openTabs,
            world.activeTabId,
            world.activeTabId !== null && world.docks.has(world.activeTabId),
            waiting,
          );
          for (const id of waiting) {
            if (world.openTabs.includes(id) && !hosted.has(id))
              violations.push(`seed ${seed} step ${i}: ${id} waits but is not hosted`);
          }
          for (const id of hosted) {
            if (!world.openTabs.includes(id))
              violations.push(`seed ${seed} step ${i}: ${id} hosted after its tab closed`);
            if (!asked.has(id)) violations.push(`seed ${seed} step ${i}: ${id} hosted unasked`);
          }
        }
        expect(
          violations.slice(0, 5).join("\n"),
          `seed ${seed}: ${violations.length} violation(s)`,
        ).toBe("");
      }
    },
  );
});
