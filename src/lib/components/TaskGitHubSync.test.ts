import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const source = readFileSync(new URL("./TaskGitHubSync.svelte", import.meta.url), "utf8");

describe("TaskGitHubSync source contracts", () => {
  it("compiles with no warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "TaskGitHubSync.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("marks itself ephemeral so sync controls never dirty the enclosing task form", () => {
    expect(source).toContain("data-ephemeral");
  });

  it("enforces explicit opt-in, preview digest, and user confirmation before enqueueing outbound writes", () => {
    expect(source).toContain("previewOutboxWrite");
    expect(source).toContain("enqueueOutboxWrite");
    expect(source).toContain("confirm_payload_digest: preview.payload_digest");
    expect(source).toContain("confirmed: true");
    expect(source).toContain("outbound_opt_in: true");
    expect(source).not.toContain("window.confirm");
  });

  it("surfaces locked-field notices and outbox conflict/uncertain recovery controls", () => {
    expect(source).toContain("formatLockedSkipped");
    expect(source).toContain("acceptGitHubProposal");
    expect(source).toContain("dismissGitHubProposal");
    expect(source).toContain("deliverOutboxEntry");
    expect(source).toContain("cancelOutboxEntry");
  });
});
