import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { isDecisionExpired, presentDecision } from "./decisionPresentation";

const baseItem = {
  kind: "permission" as const,
  cwd: "/workspace/GitPulse",
  reason: "",
};

describe("presentDecision", () => {
  it("formats direct command permission payloads", () => {
    const result = presentDecision({
      ...baseItem,
      payload: JSON.stringify({ command: "cargo test --lib", reason: "Verify unit tests" }),
    });
    expect(result.category).toBe("command");
    expect(result.headline).toBe("Run command");
    expect(result.command).toBe("cargo test --lib");
    expect(result.description).toBe("Verify unit tests");
    expect(result.malformed).toBe(false);
  });

  it("formats Codex commandExecution approval payloads including argv arrays", () => {
    const result = presentDecision({
      ...baseItem,
      payload: JSON.stringify({
        method: "item/commandExecution/requestApproval",
        params: { command: ["git", "status", "--short"], description: "Inspect dirty files" },
      }),
    });
    expect(result.category).toBe("command");
    expect(result.command).toBe("git status --short");
    expect(result.description).toBe("Inspect dirty files");
  });

  it("formats Claude/Mavi Bash and Edit control_request payloads with proposed hunks", () => {
    const bash = presentDecision({
      ...baseItem,
      payload: JSON.stringify({
        type: "control_request",
        request: {
          subtype: "can_use_tool",
          tool_name: "Bash",
          input: { command: "bun run test", description: "Run frontend tests" },
        },
      }),
    });
    expect(bash.category).toBe("command");
    expect(bash.command).toBe("bun run test");
    expect(bash.description).toBe("Run frontend tests");

    const edit = presentDecision({
      ...baseItem,
      payload: JSON.stringify({
        type: "control_request",
        request: {
          subtype: "can_use_tool",
          tool_name: "Edit",
          input: {
            file_path: "/workspace/GitPulse/src/app.ts",
            old_string: "const a = 1;",
            new_string: "const a = 2;",
          },
        },
      }),
    });
    expect(edit.category).toBe("edit");
    expect(edit.headline).toBe("Edit src/app.ts");
    expect(edit.files).toEqual(["src/app.ts"]);
    expect(edit.hunks).toHaveLength(1);
    expect(edit.hunks[0].lines).toContain("-const a = 1;");
    expect(edit.hunks[0].lines).toContain("+const a = 2;");
  });

  it("formats Codex fileChange approval payloads with relative paths", () => {
    const edit = presentDecision({
      ...baseItem,
      payload: JSON.stringify({
        method: "item/fileChange/requestApproval",
        params: {
          changes: [
            { path: "/workspace/GitPulse/src/a.ts" },
            { path: "/workspace/GitPulse/src/b.ts" },
          ],
          reason: "Apply refactor",
        },
      }),
    });
    expect(edit.category).toBe("edit");
    expect(edit.headline).toBe("Edit 2 files");
    expect(edit.files).toEqual(["src/a.ts", "src/b.ts"]);
    expect(edit.description).toBe("Apply refactor");
  });

  it("formats non-edit tool permission payloads", () => {
    const tool = presentDecision({
      ...baseItem,
      payload: JSON.stringify({
        tool_name: "WebFetch",
        input: { url: "https://example.com/docs", description: "Read API reference" },
      }),
    });
    expect(tool.category).toBe("tool");
    expect(tool.headline).toBe("Use WebFetch: https://example.com/docs");
    expect(tool.description).toBe("Read API reference");
  });

  it("formats structured Codex requestUserInput and simple question payloads", () => {
    const multi = presentDecision({
      ...baseItem,
      kind: "question",
      payload: JSON.stringify({
        method: "item/tool/requestUserInput",
        params: {
          questions: [
            { id: "scope", question: "Which scope?", options: [{ label: "Focused", description: "Fast" }] },
            { id: "format", question: "Which format?" },
          ],
        },
      }),
    });
    expect(multi.category).toBe("question");
    expect(multi.headline).toBe("2 questions from agent");
    expect(multi.questions).toEqual([
      { prompt: "Which scope?", options: ["Focused"] },
      { prompt: "Which format?", options: [] },
    ]);

    const simple = presentDecision({
      ...baseItem,
      kind: "question",
      payload: JSON.stringify({ question: "Which tests should run?" }),
    });
    expect(simple.category).toBe("question");
    expect(simple.headline).toBe("Which tests should run?");
    expect(simple.questions).toEqual([{ prompt: "Which tests should run?", options: [] }]);
  });

  it("handles malformed JSON and non-object payloads without throwing", () => {
    const broken = presentDecision({
      ...baseItem,
      payload: "{not valid json",
    });
    expect(broken.category).toBe("malformed");
    expect(broken.malformed).toBe(true);
    expect(broken.headline).toBe("Permission request");
    expect(broken.description).toContain("Couldn't parse");

    const nonObject = presentDecision({
      ...baseItem,
      kind: "question",
      payload: '["unexpected"]',
    });
    expect(nonObject.category).toBe("malformed");
    expect(nonObject.malformed).toBe(true);
    expect(nonObject.headline).toBe("Question");
  });

  it("falls back cleanly on unrecognized JSON objects", () => {
    const generic = presentDecision({
      ...baseItem,
      payload: JSON.stringify({ unknown_field: 123 }),
    });
    expect(generic.category).toBe("generic");
    expect(generic.malformed).toBe(false);
    expect(generic.headline).toBe("Permission request");
  });
});

describe("isDecisionExpired", () => {
  it("transitions from active to expired at the exact expires_at second boundary", () => {
    const item = { expires_at: 1_700_000_000 };
    expect(isDecisionExpired(item, 1_699_999_999_999)).toBe(false);
    expect(isDecisionExpired(item, 1_700_000_000_000)).toBe(true);
    expect(isDecisionExpired(item, 1_700_000_001_000)).toBe(true);
  });
});

describe("AgentDecisions component integration", () => {
  const source = readFileSync(new URL("../components/AgentDecisions.svelte", import.meta.url), "utf8");

  it("compiles cleanly without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "AgentDecisions.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("wires structured summaries, collapsible disclosures, and createAdaptiveTimer expiry", () => {
    expect(source).toContain("presentDecision(item)");
    expect(source).toContain("isDecisionExpired(item, nowMs)");
    expect(source).toContain("createAdaptiveTimer(() => { nowMs = Date.now(); }, 1_000)");
    expect(source).toContain("if (!hasPendingActionable) return;");
    expect(source).toContain("<summary>Raw request payload</summary>");
    expect(source).toContain("<summary>Request identity</summary>");
    expect(source).toContain('aria-label="Complete agent request"');
    expect(source).not.toContain("Date.now() >= item.expires_at * 1000");
  });
});
