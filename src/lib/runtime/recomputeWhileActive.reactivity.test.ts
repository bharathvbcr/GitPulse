// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compileModule } from "svelte/compiler";
import { afterAll, describe, expect, it } from "vitest";

/**
 * Runs Svelte's real client reactivity runtime, which vitest cannot (it
 * resolves the server build, where `$derived` is plain and `$effect` is a
 * no-op; see the verification-techniques memory). The fixture is compiled with
 * `compileModule(..., { generate: "client" })`, written inside the repo tree so
 * `svelte` resolves, and run under `node --conditions=browser`. The helper it
 * imports is the real `recomputeWhileActive.ts`, loaded by Node's own type
 * stripping.
 *
 * What this reaches: the derived chain Fleet is built from, driven by real
 * store publishes. What it cannot: `FleetView.svelte` itself, or any component.
 * Mounting needs a DOM and the component imports the Tauri bridge, so the
 * component's wiring is guarded by the structure scan at the bottom.
 */
const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const scratch = join(ROOT, "tmp");
mkdirSync(scratch, { recursive: true });
const work = mkdtempSync(join(scratch, "reactivity-"));
afterAll(() => rmSync(work, { recursive: true, force: true }));

function run(name: string, source: string): Record<string, unknown> {
  const compiled = compileModule(source, { generate: "client", filename: `${name}.svelte.js` });
  const file = join(work, `${name}.mjs`);
  writeFileSync(file, compiled.js.code);
  const out = execFileSync(process.execPath, ["--conditions=browser", file], { cwd: ROOT, encoding: "utf8", timeout: 60_000 });
  return JSON.parse(out.trim().split("\n").at(-1) ?? "{}");
}

const HELPER = "../../src/lib/runtime/recomputeWhileActive.ts";
const SURFACE_HELPER = "../../src/lib/runtime/surfaceActivity.ts";

/** A source store whose every publish is a new object, like repoStore. */
const STORES = `
import { writable, fromStore } from "svelte/store";
import { flushSync } from "svelte";
const repo = writable({ tabs: 1 });
const fleet = writable({ snapshot: 1 });
const publishRepo = () => repo.update((s) => ({ tabs: s.tabs + 1 }));
const publishFleet = () => fleet.update((s) => ({ snapshot: s.snapshot + 1 }));
const repoNow = fromStore(repo);
const fleetNow = fromStore(fleet);
`;

describe("derived work under Svelte's reactivity runtime", () => {
  it("control: a plain derived recomputes on every publish, so the harness can see work", () => {
    const result = run("control", `${STORES}
      const counts = { facts: 0 };
      const seen = [];
      const stop = $effect.root(() => {
        const facts = $derived.by(() => { counts.facts += 1; return repoNow.current.tabs; });
        $effect(() => { seen.push(facts); });
      });
      flushSync();
      for (let i = 0; i < 5; i++) { publishRepo(); flushSync(); }
      console.log(JSON.stringify({ counts, seen }));
      stop();
    `);
    expect(result).toEqual({ counts: { facts: 6 }, seen: [1, 2, 3, 4, 5, 6] });
  });

  it("a hidden Fleet-shaped chain does no work on publishes, and is current the moment it is shown", () => {
    const result = run("fleet", `${STORES}
      import { recomputeWhileActive } from "${HELPER}";
      const view = $state({ active: false });
      const counts = { facts: 0, recents: 0, rows: 0 };
      const seen = [];
      const stop = $effect.root(() => {
        const facts = $derived.by(recomputeWhileActive(() => view.active, () => { counts.facts += 1; return repoNow.current.tabs; }));
        const recents = $derived.by(recomputeWhileActive(() => view.active, () => { counts.recents += 1; return facts * 10 + repoNow.current.tabs; }));
        const rows = $derived.by(recomputeWhileActive(() => view.active, () => { counts.rows += 1; return [facts, recents, fleetNow.current.snapshot]; }));
        $effect(() => { seen.push(rows); });
      });
      flushSync();
      const mounted = { ...counts };
      for (let i = 0; i < 5; i++) { publishRepo(); publishFleet(); flushSync(); }
      const hidden = { ...counts };
      view.active = true;
      flushSync();
      const shown = { ...counts };
      publishRepo(); flushSync();
      const live = { ...counts };
      view.active = false;
      flushSync();
      publishRepo(); publishFleet(); flushSync();
      const hiddenAgain = { ...counts };
      console.log(JSON.stringify({ mounted, hidden, shown, live, hiddenAgain, seen }));
      stop();
    `);
    // Mounted hidden: each derived computed once, so the view is not empty.
    expect(result.mounted).toEqual({ facts: 1, recents: 1, rows: 1 });
    // Ten publishes while hidden: nothing recomputed.
    expect(result.hidden).toEqual({ facts: 1, recents: 1, rows: 1 });
    // Shown: each recomputed once, from the latest data (tabs 6, snapshot 6).
    expect(result.shown).toEqual({ facts: 2, recents: 2, rows: 2 });
    // What the view showed: the mount, the moment it was shown (latest data), the live publish; nothing while hidden.
    expect(result.seen).toEqual([[1, 11, 1], [6, 66, 6], [7, 77, 6]]);
    // Live while shown: a publish recomputes the chain that reads it.
    expect((result.live as Record<string, number>).facts).toBe(3);
    // Hidden again: quiet again.
    expect(result.hiddenAgain).toEqual(result.live);
  });

  it("createSurfaceActivity gates root and downstream derived chains with zero hidden runs and immediate catch-up", () => {
    const result = run("surface-derived", `${STORES}
      import { createSurfaceActivity } from "${SURFACE_HELPER}";
      const view = $state({ active: false });
      const surface = createSurfaceActivity(() => view.active);
      const counts = { root: 0, downstream: 0 };
      const seen = [];
      const stop = $effect.root(() => {
        const root = $derived.by(surface.derive(() => {
          counts.root += 1;
          return { tabs: repoNow.current.tabs, snapshot: fleetNow.current.snapshot };
        }));
        const downstream = $derived.by(() => {
          counts.downstream += 1;
          return root.tabs * 100 + root.snapshot;
        });
        $effect(() => { seen.push(downstream); });
      });
      flushSync();
      const mounted = { ...counts };
      for (let i = 0; i < 4; i++) { publishRepo(); publishFleet(); flushSync(); }
      const hidden = { ...counts };
      view.active = true;
      flushSync();
      const shown = { ...counts };
      publishFleet(); flushSync();
      const live = { ...counts };
      view.active = false;
      flushSync();
      publishRepo(); publishFleet(); flushSync();
      const hiddenAgain = { ...counts };
      console.log(JSON.stringify({ mounted, hidden, shown, live, hiddenAgain, seen }));
      stop();
    `);
    expect(result.mounted).toEqual({ root: 1, downstream: 1 });
    expect(result.hidden).toEqual({ root: 1, downstream: 1 });
    expect(result.shown).toEqual({ root: 2, downstream: 2 });
    expect(result.live).toEqual({ root: 3, downstream: 3 });
    expect(result.hiddenAgain).toEqual({ root: 3, downstream: 3 });
    expect(result.seen).toEqual([101, 505, 506]);
  });

  it("createSurfaceActivity stops recurring timers when inactive and refreshes immediately on active true", () => {
    const result = run("surface-timer", `
      import { flushSync } from "svelte";
      import { createSurfaceActivity } from "${SURFACE_HELPER}";
      const view = $state({ active: false });
      const surface = createSurfaceActivity(() => view.active);
      let clock = 1000;
      let now = $state(clock);
      let nextId = 1;
      const timers = new Map();
      const listeners = new Map();
      const host = {
        setTimeout(handler, ms) { const id = nextId++; timers.set(id, { handler, ms }); return id; },
        clearTimeout(id) { timers.delete(id); },
        addEventListener(type, fn) {
          let set = listeners.get(type);
          if (!set) { set = new Set(); listeners.set(type, set); }
          set.add(fn);
        },
        removeEventListener(type, fn) { listeners.get(type)?.delete(fn); },
        isHidden: () => false,
      };
      const fireNext = () => {
        const first = timers.entries().next();
        if (first.done) return false;
        const [id, entry] = first.value;
        timers.delete(id);
        entry.handler();
        return true;
      };
      const stop = $effect.root(() => {
        $effect(() => surface.createAdaptiveTimer(() => { now = clock; }, 30_000, { host, immediate: true, readLag: () => 0 }));
      });
      flushSync();
      const hiddenInitial = { now, armed: timers.size };
      clock = 1060;
      view.active = true;
      flushSync();
      const afterShow = { now, armed: timers.size };
      clock = 1090;
      fireNext();
      const afterTick = { now, armed: timers.size };
      view.active = false;
      flushSync();
      const afterHide = { now, armed: timers.size, firedWhileHidden: fireNext() };
      clock = 1200;
      view.active = true;
      flushSync();
      const afterReshow = { now, armed: timers.size };
      console.log(JSON.stringify({ hiddenInitial, afterShow, afterTick, afterHide, afterReshow }));
      stop();
    `);
    expect(result.hiddenInitial).toEqual({ now: 1000, armed: 0 });
    expect(result.afterShow).toEqual({ now: 1060, armed: 1 });
    expect(result.afterTick).toEqual({ now: 1090, armed: 1 });
    expect(result.afterHide).toEqual({ now: 1090, armed: 0, firedWhileHidden: false });
    expect(result.afterReshow).toEqual({ now: 1200, armed: 1 });
  });
});

describe("what the technique cannot reach", () => {
  it("FleetView and the GitHub panels are wired as the behaviour assumes (structure, not exact text)", async () => {
    const { readFileSync } = await import("node:fs");
    const fleet = readFileSync(join(ROOT, "src/lib/components/FleetView.svelte"), "utf8");
    // Three store-fed deriveds gated on the `active` prop via the shared controller.
    expect(fleet).toMatch(/createSurfaceActivity\(\s*\(\)\s*=>\s*active\s*\)/);
    expect(fleet.match(/surface\.derive\(/g)).toHaveLength(3);
    expect(fleet).toMatch(/let\s*\{\s*active\s*=\s*true\s*\}/);
    const panel = readFileSync(join(ROOT, "src/lib/components/GitHubPanel.svelte"), "utf8");
    // The mount path is the only reader that may reuse a fresh read.
    expect(panel.match(/loadFor\(\s*repo\s*,\s*false\s*\)/g)).toHaveLength(1);
  });
});
