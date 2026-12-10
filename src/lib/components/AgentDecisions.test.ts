import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";

const source = readFileSync(new URL("./AgentDecisions.svelte", import.meta.url), "utf8");

describe("AgentDecisions", () => {
  it("compiles cleanly without unexpected warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "AgentDecisions.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("moves internal repository and revision metadata into the Request identity disclosure", () => {
    const identityDisclosure = /<details><summary>Request identity<\/summary>[\s\S]*?<\/details>/.exec(source)?.[0] ?? "";
    expect(identityDisclosure).toContain("item.repository_id");
    expect(identityDisclosure).toContain("item.source_revision");
    expect(identityDisclosure).toContain("item.policy_revision");

    const withoutIdentity = source.replace(identityDisclosure, "");
    expect(withoutIdentity).not.toContain("Repository {item.repository_id}");
    expect(withoutIdentity).not.toContain("saved task revision {item.source_revision}");
    expect(withoutIdentity).not.toContain("policy revision {item.policy_revision}");
  });

  it("wraps the readonly payload textarea in a collapsed Raw request payload disclosure", () => {
    const payloadDisclosure = /<details><summary>Raw request payload<\/summary>[\s\S]*?<\/details>/.exec(source)?.[0] ?? "";
    expect(payloadDisclosure).toContain('<textarea class="payload gp-field gp-field-multi" readonly');
    expect(payloadDisclosure).toContain("value={item.payload}");
    expect(payloadDisclosure).not.toContain("<details open");
  });

  it("drives expiry checks reactively through createAdaptiveTimer and nowMs", () => {
    expect(source).toContain('import { createAdaptiveTimer } from "../runtime/adaptiveTimer"');
    expect(source).toContain("let nowMs = $state(Date.now());");
    expect(source).toContain("createAdaptiveTimer(() => { nowMs = Date.now(); }, 1_000)");
    expect(source).toContain("nowMs >= item.expires_at * 1000");
    expect(source).not.toContain("Date.now() >= item.expires_at * 1000");
  });
});
