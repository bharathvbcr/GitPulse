// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { FIXED_SHORTCUT_CATALOG, UNIFIED_ACTION_CATALOG } from "./keymap";

const ROOT = resolve(import.meta.dirname, "../../..");

function readRepoFile(relPath: string): string {
  return readFileSync(resolve(ROOT, relPath), "utf8");
}

function parseMenuActionConstants(actionsSource: string): Map<string, string> {
  const map = new Map<string, string>();
  for (const m of actionsSource.matchAll(/pub const (\w+):\s*&str\s*=\s*"([^"]+)";/g)) {
    map.set(m[1], m[2]);
  }
  return map;
}

describe("shortcut catalog cross-layer guard", () => {
  const menuSource = readRepoFile("src-tauri/src/desktop/menu.rs");
  const actionsSource = readRepoFile("src-tauri/src/desktop/actions.rs");
  const menuProd = menuSource.slice(0, menuSource.indexOf("#[cfg(test)]"));
  const actionConsts = parseMenuActionConstants(actionsSource);

  it("accounts for every native menu item with an accelerator in UNIFIED_ACTION_CATALOG or FIXED_SHORTCUT_CATALOG", () => {
    const catalogNativeIds = new Set(
      UNIFIED_ACTION_CATALOG.map((spec) => spec.nativeMenuId).filter(
        (id): id is string => Boolean(id),
      ),
    );
    const fixedNativeIds = new Set(
      FIXED_SHORTCUT_CATALOG.map((entry) => entry.nativeMenuId).filter(
        (id): id is string => Boolean(id),
      ),
    );

    // Extract every `item(..., actions::CONST, ..., Some(...) | macos_only_accel(...) | default_accelerator(...))`
    const acceleratedIds = new Set<string>();
    for (const m of menuProd.matchAll(
      /actions::([A-Z0-9_]+)\s*,\s*(?:"[^"]*"|[a-zA-Z0-9_]+)\s*,\s*(Some\(|macos_only_accel\(|default_accelerator\()/g,
    )) {
      const id = actionConsts.get(m[1]);
      if (id) acceleratedIds.add(id);
    }
    for (const m of menuProd.matchAll(
      /\(\s*actions::([A-Z0-9_]+)\s*,\s*"[^"]*"\s*,\s*"[^"]+"\s*\)/g,
    )) {
      const id = actionConsts.get(m[1]);
      if (id) acceleratedIds.add(id);
    }

    expect(acceleratedIds.size).toBeGreaterThanOrEqual(25);
    const uncatalogued: string[] = [];
    for (const id of acceleratedIds) {
      if (!catalogNativeIds.has(id) && !fixedNativeIds.has(id)) {
        uncatalogued.push(id);
      }
    }
    expect(
      uncatalogued,
      `Native menu items with accelerators must be in UNIFIED_ACTION_CATALOG (nativeMenuId) or FIXED_SHORTCUT_CATALOG: ${uncatalogued.join(", ")}`,
    ).toEqual([]);
  });

  it("handles every catalogued nativeMenuId in menu.rs default/reset tables", () => {
    const catalogNativeIds = UNIFIED_ACTION_CATALOG.map((spec) => spec.nativeMenuId).filter(
      (id): id is string => Boolean(id),
    );

    const managedInRust = new Set<string>();
    const constToId = (constName: string) => actionConsts.get(constName);

    // Collect every actions::CONST referenced inside the accelerator management tables
    // (REPO_TAB_BINDINGS, VIEW_TAB_BINDINGS_MACOS, CATALOG_STATIC_DEFAULTS,
    // CATALOG_MACOS_ONLY_DEFAULTS, CATALOG_NO_DEFAULT_ITEMS) plus TAB_WORK.
    const tableRegion = menuProd.slice(
      menuProd.indexOf("const REPO_TAB_BINDINGS"),
      menuProd.indexOf("fn normalize_accelerator_chord"),
    );
    for (const m of tableRegion.matchAll(/actions::([A-Z0-9_]+)/g)) {
      const id = constToId(m[1]);
      if (id) managedInRust.add(id);
    }
    const workId = constToId("TAB_WORK");
    if (workId) managedInRust.add(workId);

    const missingInRust = catalogNativeIds.filter((id) => !managedInRust.has(id));
    expect(
      missingInRust,
      `Every UNIFIED_ACTION_CATALOG nativeMenuId must be managed in menu.rs so overrides and resets apply live: ${missingInRust.join(", ")}`,
    ).toEqual([]);
  });

  it("keeps DiffViewer window keydown handler routed through keymapStore without hardcoded chords", () => {
    const diffSource = readRepoFile("src/lib/components/DiffViewer.svelte");
    const handler = diffSource.slice(
      diffSource.indexOf("function onWindowKeydown"),
      diffSource.indexOf("function toggleHistory"),
    );
    expect(handler).toContain('keymapStore.resolve(event, "diff"');
    expect(handler).toContain("runDiffKeyAction");
    // Must not reintroduce hardcoded diff shortcuts like e.key === "f", "F3", "h", "t", or "o".
    expect(handler).not.toMatch(/event\.key\s*===\s*"(F3|f|o|h|t)"/i);
    expect(handler).not.toMatch(/key\s*===\s*"(f|o|h|t)"/);
  });

  it("keeps RepoTabBar tab-switching and tab-reordering routed through keymapStore", () => {
    const tabBarSource = readRepoFile("src/lib/components/RepoTabBar.svelte");
    const handleKey = tabBarSource.slice(
      tabBarSource.indexOf("function handleKey("),
      tabBarSource.indexOf("onMount("),
    );
    expect(handleKey).toContain("resolveRepoTabJumpDigit(e)");
    expect(handleKey).toContain("resolveRepoTabCycleDirection(e)");
    expect(handleKey).not.toMatch(/Digit\(\[1-9\]\)/);

    const tablistHandler = tabBarSource.slice(
      tabBarSource.indexOf("function onTablistKeydown("),
      tabBarSource.indexOf("function onGroupHeaderKeydown("),
    );
    expect(tablistHandler).toContain('keymapStore.resolve(e, "global"');
    expect(tablistHandler).toContain("repo.move_tab_left");
    expect(tablistHandler).toContain("repo.move_tab_right");
  });

  it("keeps FIXED_SHORTCUT_CATALOG minimal and non-overlapping with UNIFIED_ACTION_CATALOG nativeMenuIds", () => {
    const catalogNativeIds = new Set(
      UNIFIED_ACTION_CATALOG.map((spec) => spec.nativeMenuId).filter(Boolean),
    );
    expect(FIXED_SHORTCUT_CATALOG.length).toBeGreaterThan(0);
    for (const entry of FIXED_SHORTCUT_CATALOG) {
      expect(entry.reason.length).toBeGreaterThan(0);
      expect(
        catalogNativeIds.has(entry.id),
        `${entry.id} cannot be both fixed and a rebindable nativeMenuId`,
      ).toBe(false);
    }
  });
});
