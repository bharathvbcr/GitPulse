// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: MaviRemoteSettings } = await import("./MaviRemoteSettings.svelte");

const source = readFileSync(new URL("./MaviRemoteSettings.svelte", import.meta.url), "utf8");

describe("MaviRemoteSettings", () => {
  it("compiles without warnings and reads only an explicit true as on", () => {
    const { warnings } = compile(source, { generate: "client", filename: "MaviRemoteSettings.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
    expect(source).toContain("view?.config?.mavi_remote_agents === true");
    expect(source).toContain("view?.config?.mavi_remote_files === true");
  });

  it("is off until the settings are read, and says what each one does", () => {
    const { body } = render(MaviRemoteSettings, { props: { active: false } });
    const text = body.replace(/\s+/g, " ");
    expect(text.match(/aria-checked="false"/g)).toHaveLength(2);
    expect(text).not.toContain('aria-checked="true"');
    expect(text).toContain("If the connection drops, the thread ends.");
    expect(text).toContain("hiding is never complete");
    // Not every mode asks, and a custom agent is not held to the mode.
    expect(text).not.toContain("only in modes where you're asked");
    expect(text).toContain("Codex only reads and asks nothing");
    expect(text).toContain("in Edit files before each edit");
    expect(text).toContain("A custom agent decides itself what it asks you, whatever the mode.");
  });
});
