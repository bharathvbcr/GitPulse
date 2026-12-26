// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import PulsePunchCard from "./PulsePunchCard.svelte";

const source = readFileSync(new URL("./PulsePunchCard.svelte", import.meta.url), "utf8");

describe("PulsePunchCard component", () => {
  it("delegates bucketing to the tested metric", () => {
    expect(source).toContain("computePunchCard");
    expect(source).not.toContain("86400");
  });

  it("exposes the matrix to assistive tech as a grid", () => {
    expect(source).toContain('role="gridcell"');
  });

  it("names every slot under row and column headers and costs one Tab stop", () => {
    const { body } = render(PulsePunchCard, { props: { commits: [] } });
    expect(body).toContain('role="grid" aria-label="Commit punch card"');
    expect(body.match(/role="row"/g)).toHaveLength(8);
    expect(body.match(/role="columnheader"/g)).toHaveLength(25);
    expect(body.match(/role="rowheader"/g)).toHaveLength(7);
    const cells = body.match(/<div\b[^>]*role="gridcell"[^>]*>/g) ?? [];
    expect(cells).toHaveLength(7 * 24);
    expect(cells[0]).toContain('aria-label="Sun at 12am: 0 commits"');
    expect(cells[167]).toContain('aria-label="Sat at 11pm: 0 commits"');
    expect(cells.filter((cell) => cell.includes('tabindex="0"'))).toHaveLength(1);
  });

  it("compiles without accessibility warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "PulsePunchCard.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders an empty hour slot instead of collapsing it", () => {
    expect(source).toContain("{#if count > 0}");
    expect(source).toContain("{:else}");
  });

  it("states that the after-hours reading never leaves the machine", () => {
    expect(source).toContain("never leaves your machine");
  });
});
