// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../../ipc/invoke", () => ({ invoke, ipcErrorKind: () => null }));

import ModsSettingsSection from "./ModsSettingsSection.svelte";
import { modStore } from "../../mods/modStore";

const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
const mods = read("./ModsSettingsSection.svelte");
const profiles = read("./ProfilesSettingsSection.svelte");

/** The body of one function of a component, up to the next one at the same depth. */
function body(source: string, name: string): string {
  const start = source.search(new RegExp(`^  (?:async )?function ${name}\\(`, "m"));
  expect(start, `${name} exists`).toBeGreaterThan(-1);
  return source.slice(start, source.indexOf("\n  }\n", start));
}

const GUARD =
  /if \(busy\) return;\s*busy = true;[\s\S]*?try \{\s*await action\(\);\s*\} catch \(e\) \{\s*errorMsg = [\s\S]*?\} finally \{\s*busy = false;/;

describe("Mods settings", () => {
  beforeEach(() => invoke.mockReset());

  it("says it is loading until the mods have been read, then that there are none", async () => {
    const before = render(ModsSettingsSection).body;
    expect(before).toContain("Loading mods…");
    expect(before).not.toContain("No mods installed yet");
    invoke.mockResolvedValue({ safeMode: false, safeModeReason: null, modsDir: "/mods", mods: [] });
    await modStore.refresh();
    const after = render(ModsSettingsSection).body;
    expect(after).not.toContain("Loading mods…");
    expect(after).toContain("No mods installed yet");
  });

  it("asks before it uninstalls, and only an explicit yes deletes the files", () => {
    const uninstall = body(mods, "uninstall");
    expect(uninstall).toMatch(
      /const confirmed = await askConfirm\(\{[\s\S]*?destructive: true,[\s\S]*?if \(!confirmed\) return;\s*await modStore\.uninstall\(mod\.manifest\.id\);/,
    );
    expect(mods.match(/modStore\.uninstall\(/g)).toHaveLength(1);
  });

  it("runs every change through one guard that refuses a second click and shows the failure", () => {
    expect(body(mods, "guarded")).toMatch(GUARD);
    for (const name of ["install", "enableShown", "disable", "uninstall", "toggleSafeMode"]) {
      expect(body(mods, name), name).toContain("guarded(async () => {");
    }
  });
});

describe("Profiles settings", () => {
  it("applies and imports one at a time, and its controls are off meanwhile", () => {
    expect(body(profiles, "guarded")).toMatch(GUARD);
    for (const name of ["applyPreset", "importProfile", "handleImportTools"]) {
      expect(body(profiles, name), name).toContain("guarded(async () => {");
    }
    expect(profiles).toMatch(/disabled=\{busy\}\s*onclick=\{\(\) => void applyPreset\(/);
    expect(profiles.match(/disabled=\{busy \|\| !importJson\.trim\(\)\}/g)).toHaveLength(2);
  });
});
