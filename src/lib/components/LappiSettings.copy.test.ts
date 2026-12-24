// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the Lappi settings say about the data they move.
 *
 * "Ask Lappi" sends the staged diff, whole, to the local Lappi process
 * (`src-tauri/src/lappi/request.rs`: `context_b64` is the diff). Source read,
 * like the other copy contracts here: the wording is the contract.
 */
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "LappiSettings.svelte"), "utf8");

/** The `description` attribute of the toggle whose `label` is `label`. */
function descriptionOf(label: string): string {
  const at = source.indexOf(`label="${label}"`);
  expect(at, `no toggle labelled "${label}"`).toBeGreaterThan(0);
  const match = /description="([^"]*)"/.exec(source.slice(at));
  expect(match, `"${label}" has no description`).not.toBeNull();
  return match![1];
}

describe("the Ask Lappi switch", () => {
  const description = descriptionOf("Ask Lappi on ambiguous commit types");

  it("says the staged diff is sent to the local Lappi process", () => {
    expect(description).toContain("staged diff is sent to the local Lappi process");
  });

  it("says where it goes, and that AI commit-message generation is separate", () => {
    expect(description).toContain("local socket");
    expect(description).toContain("separate from AI commit-message generation");
    expect(description).toContain("has its own consent");
  });

  it("does not claim the diff goes nowhere else", () => {
    expect(description).not.toMatch(/nowhere else/i);
    expect(description).not.toMatch(/not to an AI provider/i);
  });

  it("keeps what it already said: off by default, and the answer only pre-selects", () => {
    expect(description).toContain("Off by default");
    expect(description).toContain("pre-select the type");
  });
});

describe("the PR triage advisor switch", () => {
  it("says it is off by default, redacted, local-socket only, and advisory", () => {
    const description = descriptionOf("Ask Lappi on PR triage");
    expect(description).toContain("Off by default");
    expect(description).toContain("redacted local PR triage summary");
    expect(description).toContain("local socket");
    expect(description).toContain("Advisory only");
  });
});

describe("the record switch", () => {
  it("still says it keeps no patch or message and uploads nothing", () => {
    const description = descriptionOf("Record Lappi caller data (local only)");
    expect(description).toContain("never the patch or the message");
    expect(description).toContain("Nothing is uploaded");
  });
});

describe("a caller-record store that stopped", () => {
  it("says why for every reason the store gives, and names the folder", () => {
    for (const [reason, says] of [
      ["store_over_cap", "256 MiB limit. Every file in it counts"],
      ["store_too_many_files", "more than 4096 entries"],
      ["day_file_over_cap", "32 MiB limit"],
      ["day_file_not_a_plain_file", "a link, a pipe"],
      ["day_file_not_ours", "another user"],
    ]) {
      const line = source.split("\n").find((text) => text.trim().startsWith(`${reason}:`));
      expect(line, reason).toContain(says);
    }
    const at = source.indexOf('data-testid="lappi-store-stopped"');
    expect(at).toBeGreaterThan(0);
    expect(source.slice(at, source.indexOf("</p>", at))).toContain("{view.store.dir}");
  });
});
