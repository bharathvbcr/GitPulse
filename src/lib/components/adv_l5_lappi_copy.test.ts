// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Adversarial check on lane L5's Lappi copy (ft-878db72b).
 * A failing test here is a claim that is false.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "LappiSettings.svelte"), "utf8");

function descriptionOf(label: string): string {
  const at = source.indexOf(`label="${label}"`);
  expect(at, `no toggle labelled "${label}"`).toBeGreaterThan(0);
  const match = /description="([^"]*)"/.exec(source.slice(at));
  expect(match, `"${label}" has no description`).not.toBeNull();
  return match![1];
}

describe("the Ask Lappi switch copy", () => {
  it("adv_l5_does_not_claim_GitPulse_sends_the_diff_nowhere_else", () => {
    const description = descriptionOf("Ask Lappi on ambiguous commit types");
    expect(description).not.toMatch(/GitPulse sends it nowhere else/);
  });
});
