// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: AgentGitWrapperSetting } = await import("./AgentGitWrapperSetting.svelte");

const source = readFileSync(new URL("./AgentGitWrapperSetting.svelte", import.meta.url), "utf8");

describe("AgentGitWrapperSetting", () => {
  it("compiles without warnings and reads only an explicit true as on", () => {
    const { warnings } = compile(source, { generate: "client", filename: "AgentGitWrapperSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view?.config?.agent_git_wrapper === true");
    expect(source).toContain("saveToolConfig({ ...base, agent_git_wrapper: next }, base)");
  });

  it("is off until the settings are read, and says what it does", () => {
    const body = render(AgentGitWrapperSetting, { props: { active: false } }).body.replace(/\s+/g, " ");
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("disabled");
    expect(body).toContain("Off by default. On, agent terminals you open run git through Waylode");
  });
});
