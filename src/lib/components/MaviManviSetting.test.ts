// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: MaviManviSetting } = await import("./MaviManviSetting.svelte");

const source = readFileSync(new URL("./MaviManviSetting.svelte", import.meta.url), "utf8");

describe("MaviManviSetting", () => {
  it("compiles without warnings and reads only an explicit true as on", () => {
    const { warnings } = compile(source, { generate: "client", filename: "MaviManviSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view?.config?.mavi_manvi_threads === true");
  });

  it("is off until the settings are read, and says what it costs and that it is untested", () => {
    const { body } = render(MaviManviSetting, { props: { active: false } });
    const text = body.replace(/\s+/g, " ");
    expect(text).toContain('aria-checked="false"');
    expect(text).toContain("disabled");
    expect(text).toContain("cloud models bill your account");
    expect(text).toContain("has not been tested against a real Manvi");
  });
});
