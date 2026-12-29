// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: CursorCommandGateSetting } = await import("./CursorCommandGateSetting.svelte");

const source = readFileSync(new URL("./CursorCommandGateSetting.svelte", import.meta.url), "utf8");

describe("CursorCommandGateSetting", () => {
  it("compiles without warnings, reads only an explicit true as on, and tells the page after a save", () => {
    const { warnings } = compile(source, { generate: "client", filename: "CursorCommandGateSetting.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view?.config?.cursor_command_gate === true");
    expect(source).toMatch(/saveToolConfig\(\{ \.\.\.base, cursor_command_gate: next \}, base\);\s+onsaved\?\.\(\);/);
  });

  it("is off until the settings are read, and says what it needs", () => {
    const body = render(CursorCommandGateSetting, { props: { active: false } }).body.replace(/\s+/g, " ");
    expect(body).toContain('aria-checked="false"');
    expect(body).toContain("disabled");
    expect(body).toContain("Off by default. On, Waylode's Cursor plugin judges each shell command");
    expect(body).toContain("Needs the Waylode plugin in Cursor");
  });
});
