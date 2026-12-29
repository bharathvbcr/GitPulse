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

  it("shows the defaults and cannot be changed until the settings are read", () => {
    const { body } = render(AgentStartSettings, { props: { active: false } });
    expect(body).toContain("Hold agents that agents start to the same permissions");
    expect([...body.matchAll(/aria-checked="(\w+)"/g)].map((match) => match[1])).toEqual(["true", "false"]);
    expect(body).toContain("disabled");
    const text = body.split(/<!--[^>]*-->/).join("").replace(/\s+/g, " ");
    expect(text).toContain("Off, Waylode only tells you.");
    expect(text).toContain("Limit how many agents agents can start");
    expect(text).toContain("at most 6 a minute, 8 for one task, 2 levels deep, and 3 automatic checks for one card");
  });

  it("holds agents to their caller unless the file says false", () => {
    for (const block of [undefined, null, {}, { limits: true }, { hold_to_caller: true }]) {
      expect(read(block)).toMatchObject({ holdToCaller: true, unreadable: false });
    }
    expect(read({ hold_to_caller: false })).toMatchObject({ holdToCaller: false, unreadable: false });
    expect(agentStarts(undefined).holdToCaller).toBe(true);
  });

  it("reads the limits as off until they are turned on, and keeps the numbers in bounds", () => {
    for (const block of [undefined, {}, { limits: false }, { per_minute: 1 }]) expect(read(block).limited).toBe(false);
    expect(read({ limits: true })).toMatchObject({
      limited: true,
      holdToCaller: true,
      numbers: { per_minute: 6, per_task: 8, depth: 2, checks_per_card: 3 },
    });
    expect(read({ limits: true, per_minute: 0, per_task: 500, depth: null }).numbers).toEqual({
      per_minute: 1,
      per_task: 100,
      depth: 2,
      checks_per_card: 3,
    });
  });

  it("shows a block the backend cannot read as on, as the backend takes it, and replaces it on a change", () => {
    for (const block of [true, [], "on", { hold_to_caller: "yes" }, { hold_to_caller: null }, { limits: 1 }, { depth: -1 }, { per_task: 1.5 }]) {
      const starts = read(block);
      expect(starts).toMatchObject({ holdToCaller: true, unreadable: true });
      expect(starts.block).toEqual({ hold_to_caller: true, limits: true });
    }
    expect(read({ hold_to_caller: true, later: 1 }).block).toEqual({ hold_to_caller: true, later: 1 });
  });
});
