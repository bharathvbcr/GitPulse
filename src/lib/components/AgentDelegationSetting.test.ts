// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: AgentDelegationSetting } = await import("./AgentDelegationSetting.svelte");

const source = readFileSync(new URL("./AgentDelegationSetting.svelte", import.meta.url), "utf8");

describe("AgentDelegationSetting", () => {
  it("compiles without warnings and reads only an explicit true as on", () => {
    const { warnings } = compile(source, { generate: "client", filename: "AgentDelegationSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view?.config?.mcp?.delegation === true");
  });

  it("is off and cannot be changed until the settings are read, and says there is no money limit", () => {
    const { body } = render(AgentDelegationSetting, { props: { active: false } });
    expect(body).toContain("Let agents start other agent threads");
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("disabled");
    expect(body.replace(/\s+/g, " ")).toContain("There is no money limit");
  });
});
