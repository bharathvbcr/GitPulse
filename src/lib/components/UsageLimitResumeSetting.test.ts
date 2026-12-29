// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: UsageLimitResumeSetting } = await import("./UsageLimitResumeSetting.svelte");

const source = readFileSync(new URL("./UsageLimitResumeSetting.svelte", import.meta.url), "utf8");

describe("UsageLimitResumeSetting", () => {
  it("compiles without warnings and reads only an explicit true as on", () => {
    const { warnings } = compile(source, { generate: "client", filename: "UsageLimitResumeSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view?.config?.continue_after_usage_limit === true");
  });

  it("is off until the settings are read, and says what an unattended turn does and where it stops", () => {
    const { body } = render(UsageLimitResumeSetting, { props: { active: false } });
    const text = body.replace(/\s+/g, " ");
    expect(text).toContain('aria-checked="false"');
    expect(text).toContain("disabled");
    expect(text).toContain("act with nobody watching");
    expect(text).toContain("daily and per-session caps shown under Spend circuit breakers");
  });
});
