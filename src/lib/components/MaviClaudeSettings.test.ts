// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: MaviClaudeSettings } = await import("./MaviClaudeSettings.svelte");

const source = readFileSync(new URL("./MaviClaudeSettings.svelte", import.meta.url), "utf8");

describe("MaviClaudeSettings", () => {
  it("compiles without warnings and reads only an explicit true as on", () => {
    const { warnings } = compile(source, { generate: "client", filename: "MaviClaudeSettings.svelte" });
    expect(warnings).toEqual([]);
    expect(source).toContain("view?.config?.mavi_mcp_actions === true");
    expect(source).toContain("view?.config?.mavi_user_commands === true");
  });

  it("shows both off until the settings are read", () => {
    const { body } = render(MaviClaudeSettings, { props: { active: false } });
    expect(body.match(/aria-checked="false"/g)).toHaveLength(2);
    expect(body).not.toContain('aria-checked="true"');
  });
});
