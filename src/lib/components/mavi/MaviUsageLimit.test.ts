// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";

const { default: MaviUsageLimit } = await import("./MaviUsageLimit.svelte");

const none = async () => {};
const show = (props: { resetsAt: number; resume?: { at_ms: number; attempt: number; max: number } }) =>
  render(MaviUsageLimit, { props: { ...props, onLater: none, onNow: none, onCancel: none } }).body.split(/<!--[^>]*-->/).join("").replace(/\s+/g, " ");

describe("MaviUsageLimit", () => {
  const soon = Date.now() + 3_600_000;

  it("compiles without warnings", () => {
    const source = readFileSync(new URL("./MaviUsageLimit.svelte", import.meta.url), "utf8");
    const { warnings } = compile(source, { generate: "client", filename: "MaviUsageLimit.svelte" });
    expect(warnings).toEqual([]);
  });

  it("only offers to continue until the person asks", () => {
    const body = show({ resetsAt: soon });
    expect(body).toContain("The usage limit resets at");
    expect(body).toContain("Continue then");
    expect(body).not.toContain("Continue now");
  });

  it("says when it goes on and which try that is, with a way out", () => {
    const body = show({ resetsAt: soon, resume: { at_ms: soon + 60_000, attempt: 2, max: 3 } });
    expect(body).toContain("Continues at");
    expect(body).toContain("(try 2 of 3)");
    expect(body).toContain("Continue now");
    expect(body).toContain("Cancel");
    expect(body).not.toContain("Continue then");
  });

  it("is gone once the limit has reset", () => {
    expect(show({ resetsAt: Date.now() - 1000 })).not.toContain("usage limit");
  });
});
