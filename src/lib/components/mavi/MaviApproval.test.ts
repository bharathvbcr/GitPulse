import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviApproval from "./MaviApproval.svelte";
import type { ToolItem } from "../../mavi/types";

const source = readFileSync(new URL("./MaviApproval.svelte", import.meta.url), "utf8");

function makeTool(name: string, input: Record<string, unknown>, hiddenBytes?: number): ToolItem {
  return {
    kind: "tool",
    id: "tool-1",
    turn: 1,
    name,
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: {
      requestId: "req-1",
      state: "open",
      reason: null,
      ...(hiddenBytes !== undefined ? { hiddenBytes } : {}),
    },
    background: false,
    startedAt: null,
  };
}

describe("MaviApproval inline scoped capability grants", () => {
  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "MaviApproval.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("renders Allow for… trigger for local Bash and Edit requests", () => {
    const bashHtml = render(MaviApproval, {
      props: {
        tool: makeTool("Bash", { command: "cargo test --workspace" }),
        root: "/repo",
        remote: false,
        onAnswer: async () => {},
      },
    }).body;
    expect(bashHtml).toContain('data-testid="mavi-allow-for-trigger"');
    expect(bashHtml).toContain("Allow for…");

    const editHtml = render(MaviApproval, {
      props: {
        tool: makeTool("Edit", {
          file_path: "/repo/src/app.ts",
          old_string: "a",
          new_string: "b",
        }),
        root: "/repo",
        remote: false,
        onAnswer: async () => {},
      },
    }).body;
    expect(editHtml).toContain('data-testid="mavi-allow-for-trigger"');
  });

  it("hides Allow for… trigger on remote SSH threads, missing root, or hidden-bytes payloads", () => {
    const bash = makeTool("Bash", { command: "cargo test" });

    const sshHtml = render(MaviApproval, {
      props: { tool: bash, root: "/repo", remote: true, onAnswer: async () => {} },
    }).body;
    expect(sshHtml).not.toContain('data-testid="mavi-allow-for-trigger"');

    const noRootHtml = render(MaviApproval, {
      props: { tool: bash, root: null, remote: false, onAnswer: async () => {} },
    }).body;
    expect(noRootHtml).not.toContain('data-testid="mavi-allow-for-trigger"');

    const hiddenHtml = render(MaviApproval, {
      props: { tool: makeTool("Bash", { command: "cargo test" }, 999999), root: "/repo", remote: false, onAnswer: async () => {} },
    }).body;
    expect(hiddenHtml).not.toContain('data-testid="mavi-allow-for-trigger"');
  });

  it("persists via createCapabilityGrant before calling onAnswer('allow') and aborts on grant failure", () => {
    expect(source).toContain("await createCapabilityGrant({");
    const grantBlock = source.slice(source.indexOf("async function allowWithGrant"), source.indexOf("function onKeymapAction"));
    // Grant creation runs in its own try/catch and returns early on failure before onAnswer("allow")
    const grantIdx = grantBlock.indexOf("await createCapabilityGrant(");
    const returnIdx = grantBlock.indexOf("return;", grantIdx);
    const answerIdx = grantBlock.indexOf('await onAnswer("allow")');
    expect(grantIdx).toBeGreaterThan(-1);
    expect(returnIdx).toBeGreaterThan(grantIdx);
    expect(answerIdx).toBeGreaterThan(returnIdx);
  });
});
