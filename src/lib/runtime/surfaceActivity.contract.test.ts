// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Cross-surface contract for persistently mounted global views behind
 * `class:hidden` in `src/App.svelte`.
 *
 * Once visited, `TaskBoard`, `FleetView`, and `AgentsView` stay mounted behind
 * `display: none` so repository tabs and terminals are not torn down. Every
 * such surface must:
 * 1. Receive an explicit `active` prop from `App.svelte`.
 * 2. Default `active = true` and bind `createSurfaceActivity(() => active)`.
 * 3. Never start `createAdaptiveTimer` inside `onMount(...)` (which ignores
 *    surface `active` transitions and keeps ticking while hidden).
 */

const SRC = fileURLToPath(new URL("../../", import.meta.url));
const APP_PATH = join(SRC, "App.svelte");

interface PersistentLazySurface {
  loader: string;
  tag: string;
  hasActiveProp: boolean;
}

/**
 * Finds every `class:hidden` container in `App.svelte` that directly mounts a
 * persistent `<LazyView ... />` surface (at `divDepth === 1`, excluding
 * deeply nested per-repository tabs) and reports whether that `LazyView`
 * passes `active` in its `props`.
 */
function findHiddenLazyViews(appSource: string): PersistentLazySurface[] {
  const results: PersistentLazySurface[] = [];
  const lines = appSource.split("\n");
  let insideHiddenBlock = false;
  let divDepth = 0;
  let pendingLazyTag: string | null = null;

  for (const line of lines) {
    if (!insideHiddenBlock) {
      if (/<div\b[^>]*\bclass:hidden=/.test(line)) {
        insideHiddenBlock = true;
        divDepth = (line.match(/<div\b/g)?.length ?? 0) - (line.match(/<\/div>/g)?.length ?? 0);
      }
    } else {
      divDepth += (line.match(/<div\b/g)?.length ?? 0) - (line.match(/<\/div>/g)?.length ?? 0);
    }

    if (insideHiddenBlock) {
      if (pendingLazyTag !== null) {
        pendingLazyTag += "\n" + line;
        if (pendingLazyTag.includes("/>")) {
          const tag = pendingLazyTag.slice(0, pendingLazyTag.indexOf("/>") + 2);
          const loader = tag.match(/\bload=\{\s*(\w+)\s*\}/)?.[1] ?? "";
          const propsExpr = tag.match(/\bprops=\{\{([\s\S]*?)\}\}/)?.[1] ?? "";
          const hasActiveProp = /(?:^|,|\s)active\s*[:},]/.test(propsExpr);
          results.push({ loader, tag, hasActiveProp });
          pendingLazyTag = null;
        }
      } else if (divDepth === 1 && line.includes("<LazyView")) {
        const start = line.slice(line.indexOf("<LazyView"));
        if (start.includes("/>")) {
          const tag = start.slice(0, start.indexOf("/>") + 2);
          const loader = tag.match(/\bload=\{\s*(\w+)\s*\}/)?.[1] ?? "";
          const propsExpr = tag.match(/\bprops=\{\{([\s\S]*?)\}\}/)?.[1] ?? "";
          const hasActiveProp = /(?:^|,|\s)active\s*[:},]/.test(propsExpr);
          results.push({ loader, tag, hasActiveProp });
        } else {
          pendingLazyTag = start;
        }
      }

      if (divDepth <= 0) {
        insideHiddenBlock = false;
        divDepth = 0;
        pendingLazyTag = null;
      }
    }
  }

  return results;
}

/** Resolves `const <loader> = () => import("<relPath>")` from `App.svelte`. */
function resolveLoaderPath(appSource: string, loader: string): string | null {
  const match = appSource.match(new RegExp(`const\\s+${loader}\\s*=\\s*\\(\\)\\s*=>\\s*import\\(["']([^"']+)["']\\)`));
  if (!match) return null;
  return resolve(dirname(APP_PATH), match[1]);
}

/**
 * Extracts the bodies of all `onMount(...)` calls using balanced parenthesis
 * scanning so nested callbacks inside `onMount` are inspected accurately.
 */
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

function hasAdaptiveTimerInOnMount(source: string): boolean {
  return extractOnMountBodies(source).some((body) => /\bcreateAdaptiveTimer\s*\(/.test(body));
}

describe("persistent class:hidden global surfaces contract", () => {
  const appSource = readFileSync(APP_PATH, "utf8");
  const surfaces = findHiddenLazyViews(appSource);

  it("discovers all persistent class:hidden LazyView surfaces in App.svelte", () => {
    const loaders = surfaces.map((s) => s.loader);
    expect(loaders).toEqual(expect.arrayContaining(["loadTaskBoard", "loadFleetView", "loadAgentsView"]));
  });

  it("every class:hidden LazyView surface in App.svelte passes an explicit active prop", () => {
    const missing = surfaces.filter((s) => !s.hasActiveProp).map((s) => s.loader || s.tag);
    expect(missing).toEqual([]);
  });

  it("every persistent surface defaults active = true, uses createSurfaceActivity, and never starts createAdaptiveTimer in onMount", () => {
    for (const surface of surfaces) {
      const componentPath = resolveLoaderPath(appSource, surface.loader);
      expect(componentPath, `unresolved loader ${surface.loader}`).not.toBeNull();
      const source = readFileSync(componentPath!, "utf8");
      expect(source, `${surface.loader} should default active = true`).toMatch(/\bactive\s*=\s*true\b/);
      expect(source, `${surface.loader} should bind createSurfaceActivity(() => active)`).toMatch(
        /createSurfaceActivity\(\s*\(\)\s*=>\s*active\s*\)/,
      );
      expect(
        hasAdaptiveTimerInOnMount(source),
        `${surface.loader} must not start createAdaptiveTimer inside onMount`,
      ).toBe(false);
    }
  });

  it("scanner detects a class:hidden LazyView missing an active prop", () => {
    const brokenApp = `
      <div class="gp-workspace" class:hidden={$interfaceStore.globalSurface !== "agents"}>
        <LazyView load={loadAgentsView} name="Agents" />
      </div>
    `;
    const found = findHiddenLazyViews(brokenApp);
    expect(found).toHaveLength(1);
    expect(found[0].loader).toBe("loadAgentsView");
    expect(found[0].hasActiveProp).toBe(false);
  });

  it("scanner detects createAdaptiveTimer started inside onMount", () => {
    const brokenComponent = `
      onMount(() => {
        const stopClock = createAdaptiveTimer(() => { now = Date.now(); }, 30_000);
        return () => stopClock();
      });
    `;
    expect(hasAdaptiveTimerInOnMount(brokenComponent)).toBe(true);
  });
});
