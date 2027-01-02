// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { matchSettings } from "../ui/settingsCatalog";

const { default: LaunchGuardSetting } = await import("./LaunchGuardSetting.svelte");

const read = (path: string) => readFileSync(new URL(path, import.meta.url), "utf8");

describe("LaunchGuardSetting", () => {
  it("compiles without warnings and treats omitted launch_guard as on by default", () => {
    const source = read("./LaunchGuardSetting.svelte");
    const { warnings } = compile(source, { generate: "client", filename: "LaunchGuardSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view ? view.config.launch_guard !== false : false");
    expect(source).toContain("saveToolConfig({ ...base, launch_guard: next }, base)");
  });

  it("is off until the settings are read, and says what it refuses", () => {
    const body = render(LaunchGuardSetting, { props: { active: false } }).body.replace(/\s+/g, " ");
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("On by default.");
    expect(body).toContain("doesn't start");
    expect(body).toContain("are refused");
  });

  it("is in Settings and found by a search", () => {
    expect(read("./SettingsModal.svelte")).toContain('data-setting="launch-guard"');
    expect(matchSettings("campaign race guard").settings).toContain("launch-guard");
  });
});
