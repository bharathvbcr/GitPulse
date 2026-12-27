// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { agentStarts, type ToolConfigView } from "../tools/externalTools";

const { default: AgentStartSettings } = await import("./AgentStartSettings.svelte");

const source = readFileSync(new URL("./AgentStartSettings.svelte", import.meta.url), "utf8");
const read = (block: unknown) => agentStarts({ agent_starts: block } as unknown as ToolConfigView["config"]);

describe("AgentStartSettings", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "AgentStartSettings.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("is off and cannot be changed until the settings are read", () => {
    const { body } = render(AgentStartSettings, { props: { active: false } });
    expect(body).toContain("Hold agents that agents start to the same permissions");
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("disabled");
    expect(body.replace(/\s+/g, " ")).toContain("Off, Waylode only tells you.");
  });

  it("reads only an explicit true as on", () => {
    for (const block of [undefined, null, {}, { hold_to_caller: false }]) {
      expect(read(block)).toMatchObject({ holdToCaller: false, unreadable: false });
    }
    expect(read({ hold_to_caller: true })).toMatchObject({ holdToCaller: true, unreadable: false });
    expect(agentStarts(undefined).holdToCaller).toBe(false);
  });

  it("shows a block the backend cannot read as on, as the backend takes it, and replaces it on a change", () => {
    for (const block of [true, [], "on", { hold_to_caller: "yes" }, { hold_to_caller: null }]) {
      const starts = read(block);
      expect(starts).toMatchObject({ holdToCaller: true, unreadable: true });
      expect(starts.block).toEqual({ hold_to_caller: true });
    }
    expect(read({ hold_to_caller: true, later: 1 }).block).toEqual({ hold_to_caller: true, later: 1 });
  });
});
