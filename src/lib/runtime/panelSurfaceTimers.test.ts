// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compileModule } from "svelte/compiler";
import { afterAll, describe, expect, it } from "vitest";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const COMPONENTS = join(ROOT, "src", "lib", "components");
const SURFACE_HELPER = "../../src/lib/runtime/surfaceActivity.ts";

const MIGRATED_PANELS = [
  { file: "WavePanel.svelte", expectImmediate: true },
  { file: "TaskAgentPanel.svelte", expectImmediate: true },
  { file: "TaskManviAssist.svelte", expectImmediate: true },
  { file: "GitHubPanel.svelte", expectImmediate: true },
  { file: "FirebasePanel.svelte", expectImmediate: true },
  { file: "GlobalCleaner.svelte", expectImmediate: true },
  { file: "DockAgentsSection.svelte", expectImmediate: true },
] as const;

const scratch = join(ROOT, "tmp");
mkdirSync(scratch, { recursive: true });
const work = mkdtempSync(join(scratch, "panel-timers-"));
afterAll(() => rmSync(work, { recursive: true, force: true }));

function runClientModule(name: string, source: string): Record<string, unknown> {
  const compiled = compileModule(source, { generate: "client", filename: `${name}.svelte.js` });
  const file = join(work, `${name}.mjs`);
  writeFileSync(file, compiled.js.code);
  const out = execFileSync(process.execPath, ["--conditions=browser", file], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 60_000,
  });
  return JSON.parse(out.trim().split("\n").at(-1) ?? "{}");
}

function extractOnMountBodies(source: string): string[] {
  const bodies: string[] = [];
  const regex = /\bonMount\s*\(/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(source)) !== null) {
    let index = match.index + match[0].length;
    let depth = 1;
    const start = index;
    while (index < source.length && depth > 0) {
      const ch = source[index];
      if (ch === "(") depth += 1;
      else if (ch === ")") depth -= 1;
      index += 1;
    }
    bodies.push(source.slice(start, Math.max(start, index - 1)));
  }
  return bodies;
}

describe("migrated UI panel timers via createSurfaceActivity", () => {
  for (const panel of MIGRATED_PANELS) {
    it(`${panel.file} routes all recurring timers through createSurfaceActivity and surface.createAdaptiveTimer`, () => {
      const source = readFileSync(join(COMPONENTS, panel.file), "utf8");
      expect(source).toContain("createSurfaceActivity");
      expect(source).toMatch(/surface\.createAdaptiveTimer\(/);
      // No un-gated direct createAdaptiveTimer calls or raw setInterval loops.
      expect(source).not.toMatch(/(?<!surface\.)\bcreateAdaptiveTimer\s*\(/);
      expect(source).not.toMatch(/\bsetInterval\s*\(/);
      // No timer started inside onMount (which bypasses reactive active transitions).
      for (const body of extractOnMountBodies(source)) {
        expect(body).not.toMatch(/\bcreateAdaptiveTimer\s*\(/);
      }
      if (panel.expectImmediate) {
        expect(source).toMatch(/immediate:\s*true/);
      }
    });
  }

  it("stops timers when a panel becomes inactive and catches up immediately when shown again", () => {
    const result = runClientModule(
      "panel-surface-timers",
      `
      import { flushSync } from "svelte";
      import { createSurfaceActivity } from "${SURFACE_HELPER}";

      const scheduled = new Map();
      let nextId = 1;
      let cleared = 0;
      const host = {
        isHidden: () => false,
        addEventListener: () => {},
        removeEventListener: () => {},
        setTimeout(fn, ms) {
          const id = nextId++;
          scheduled.set(id, { fn, ms });
          return id;
        },
        clearTimeout(id) {
          if (scheduled.delete(id)) cleared += 1;
        },
      };

      const view = $state({ active: false });
      const surface = createSurfaceActivity(() => view.active);
      let ticks = 0;
      const stop = $effect.root(() => {
        $effect(() =>
          surface.createAdaptiveTimer(
            () => { ticks += 1; },
            1000,
            { host, immediate: true },
          ),
        );
      });

      flushSync();
      const hiddenStart = { ticks, pending: scheduled.size };

      // Show panel: immediate catch-up fires once and schedules the recurring timer.
      view.active = true;
      flushSync();
      const shownImmediate = { ticks, pending: scheduled.size };

      // Fire one scheduled timer tick while active.
      for (const [id, entry] of [...scheduled]) {
        scheduled.delete(id);
        entry.fn();
      }
      const afterActiveTick = { ticks, pending: scheduled.size };

      // Hide panel: scheduled timer is cleared and zero timers remain pending.
      view.active = false;
      flushSync();
      const afterHide = { ticks, pending: scheduled.size, cleared };

      // Show panel again: immediate catch-up fires right away without waiting for cadence.
      view.active = true;
      flushSync();
      const afterReshow = { ticks, pending: scheduled.size };

      stop();
      console.log(JSON.stringify({ hiddenStart, shownImmediate, afterActiveTick, afterHide, afterReshow }));
      `,
    );

    expect(result.hiddenStart).toEqual({ ticks: 0, pending: 0 });
    expect(result.shownImmediate).toEqual({ ticks: 1, pending: 1 });
    expect(result.afterActiveTick).toEqual({ ticks: 2, pending: 1 });
    expect(result.afterHide).toEqual({ ticks: 2, pending: 0, cleared: 1 });
    expect(result.afterReshow).toEqual({ ticks: 3, pending: 1 });
  });
});
