/**
 * What the Lappi settings say about the data they move.
 *
 * "Ask Lappi" sends the staged diff, whole, to the local Lappi process
 * (`src-tauri/src/lappi/request.rs`: `context_b64` is the diff). A switch that
 * says only "ask a running agent" leaves that out, and the diff is the one
 * thing a person deciding whether to turn it on needs to know travels. Source
 * read, like the other copy contracts here: the wording is the contract.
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

  it("says AI commit-message generation is separate and has its own consent", () => {
    expect(description).toContain("separate from AI commit-message generation");
    expect(description).toContain("has its own consent");
    expect(description).not.toContain("local socket");
  });

  // The first version of this file pinned "GitPulse sends it nowhere else".
  // That sentence is false of GitPulse: `generate_commit_message` sends the
  // same diff to the confirmed model server under the AI consent gate. The
  // switch's own claim is the only one it may make, so the overclaim is a
  // regression, not wording.
  it("does not claim the diff goes nowhere else", () => {
    expect(description).not.toMatch(/nowhere else/i);
    expect(description).not.toMatch(/not to an AI provider/i);
  });

  it("keeps what it already said: off by default, and the answer only pre-selects", () => {
    expect(description).toContain("Off by default");
    expect(description).toContain("pre-select the type");
  });
});

describe("the record switch", () => {
  it("still says it keeps no patch or message and uploads nothing", () => {
    const description = descriptionOf("Record Lappi caller data (local only)");
    expect(description).toContain("never the patch or the message");
    expect(description).toContain("Nothing is uploaded");
    expect(description).not.toContain("held-out folder");
  });
});

describe("Lappi subtitle and technical details disclosure", () => {
  it("explains Lappi's role in plain language and moves low-level details into a collapsed disclosure", () => {
    expect(source).toContain("Lappi — Local commit-type helper");
    const detailsStart = source.indexOf('data-testid="lappi-technical-details"');
    expect(detailsStart).toBeGreaterThan(-1);
    const detailsTag = source.slice(source.lastIndexOf("<details", detailsStart), source.indexOf(">", detailsStart) + 1);
    expect(detailsTag).not.toContain(" open");
    const detailsBlock = source.slice(detailsStart, source.indexOf("</details>", detailsStart));
    expect(detailsBlock).toContain("Technical details");
    expect(detailsBlock).toContain("local socket");
    expect(detailsBlock).toContain("held-out folder");
    expect(detailsBlock).toContain("LAPPI_COLLECT=0");
    expect(source.slice(0, detailsStart)).not.toContain("LAPPI_COLLECT=0");
  });
});
