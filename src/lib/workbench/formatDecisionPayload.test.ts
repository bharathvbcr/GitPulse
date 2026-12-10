import { describe, expect, it } from "vitest";
import { formatDecisionPayload } from "./formatDecisionPayload";

describe("formatDecisionPayload", () => {
  it("formats a direct command payload and preserves raw string", () => {
    const raw = '{"command":"cargo test --workspace","description":"Run Rust tests"}';
    const result = formatDecisionPayload(raw, "permission");
    expect(result).toEqual({
      kind: "command",
      title: "Run a command?",
      description: "Run Rust tests",
      command: "cargo test --workspace",
      toolName: null,
      prettyJson: JSON.stringify(JSON.parse(raw), null, 2),
      copyText: "cargo test --workspace",
      raw,
    });
  });

  it("extracts nested command arrays (argv) from params", () => {
    const raw = JSON.stringify({
      method: "item/commandExecution/requestApproval",
      params: { argv: ["git", "status", "--short"] },
    });
    const result = formatDecisionPayload(raw, "permission");
    expect(result.kind).toBe("command");
    expect(result.command).toBe("git status --short");
    expect(result.copyText).toBe("git status --short");
    expect(result.toolName).toBe("item/commandExecution/requestApproval");
    expect(result.raw).toBe(raw);
  });

  it("formats a named tool payload with pretty-printed JSON", () => {
    const raw = '{"tool_name":"Write","params":{"file_path":"src/main.ts"}}';
    const result = formatDecisionPayload(raw, "permission");
    expect(result.kind).toBe("tool");
    expect(result.title).toBe("Use Write?");
    expect(result.toolName).toBe("Write");
    expect(result.command).toBeNull();
    expect(result.prettyJson).toContain('"file_path": "src/main.ts"');
    expect(result.copyText).toBe(result.prettyJson);
    expect(result.raw).toBe(raw);
  });

  it("formats structured user input question payloads", () => {
    const raw = JSON.stringify({
      method: "item/tool/requestUserInput",
      params: {
        questions: [
          { id: "scope", question: "Which test suite?" },
          { id: "target", question: "Which branch?" },
        ],
      },
    });
    const result = formatDecisionPayload(raw, "question");
    expect(result.kind).toBe("question");
    expect(result.title).toBe("Question");
    expect(result.description).toBe("Which test suite? · Which branch?");
    expect(result.copyText).toBe("Which test suite? · Which branch?");
    expect(result.raw).toBe(raw);
  });

  it("falls back gracefully on generic JSON objects and invalid JSON", () => {
    const generic = '{"foo":"bar"}';
    const genericRes = formatDecisionPayload(generic, "permission");
    expect(genericRes.kind).toBe("json");
    expect(genericRes.title).toBe("Permission request");
    expect(genericRes.prettyJson).toBe('{\n  "foo": "bar"\n}');
    expect(genericRes.raw).toBe(generic);

    const invalid = "not-json";
    const invalidRes = formatDecisionPayload(invalid, "permission");
    expect(invalidRes.kind).toBe("json");
    expect(invalidRes.prettyJson).toBe("not-json");
    expect(invalidRes.raw).toBe("not-json");
  });
});
