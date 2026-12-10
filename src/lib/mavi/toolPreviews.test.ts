import { describe, expect, it } from "vitest";
import { MAVI_SSH_MODES } from "./client";
import { buildToolPreview, modeHintForApproval, safeFormatJson } from "./toolPreviews";
import type { ToolItem } from "./types";

function makeTool(
  name: string,
  input: Record<string, unknown>,
  suggestedModes?: NonNullable<ToolItem["approval"]>["suggestedModes"],
): ToolItem {
  return {
    kind: "tool",
    id: "t-1",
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
      ...(suggestedModes ? { suggestedModes } : {}),
    },
    background: false,
    startedAt: null,
  };
}

describe("buildToolPreview", () => {
  it("formats WebFetch with copyable URL, prompt, and extra fields", () => {
    const preview = buildToolPreview(
      makeTool("WebFetch", {
        url: "https://example.com/docs",
        prompt: "Summarize the API section",
        method: "GET",
      }),
      "/repo",
    );
    expect(preview.family).toBe("Web fetch");
    expect(preview.fields).toEqual([
      { label: "URL", value: "https://example.com/docs", mono: true, copyValue: "https://example.com/docs", copyLabel: "URL" },
      { label: "Prompt", value: "Summarize the API section", multiline: true },
      { label: "Method", value: "GET", mono: false, multiline: false },
    ]);
    expect(preview.rawJson).toContain('"url": "https://example.com/docs"');
  });

  it("formats WebSearch with copyable query and domain filters", () => {
    const preview = buildToolPreview(
      makeTool("WebSearch", {
        query: "svelte 5 runes migration",
        allowed_domains: ["svelte.dev", "github.com"],
        blocked_domains: ["spam.invalid"],
      }),
    );
    expect(preview.family).toBe("Web search");
    expect(preview.fields).toEqual([
      { label: "Query", value: "svelte 5 runes migration", copyValue: "svelte 5 runes migration", copyLabel: "query" },
      { label: "Allowed domains", value: "svelte.dev, github.com", mono: true },
      { label: "Blocked domains", value: "spam.invalid", mono: true },
    ]);
  });

  it("formats Read with shortened path, full copyable path, line range, and pages", () => {
    const preview = buildToolPreview(
      makeTool("Read", {
        file_path: "/repo/src/lib/mavi/reduce.ts",
        offset: 10,
        limit: 25,
        pages: "1-3",
      }),
      "/repo",
    );
    expect(preview.family).toBe("Read file");
    expect(preview.fields).toEqual([
      {
        label: "File",
        value: "src/lib/mavi/reduce.ts",
        mono: true,
        copyValue: "/repo/src/lib/mavi/reduce.ts",
        copyLabel: "path",
      },
      { label: "Range", value: "Lines 10–34 (25)" },
      { label: "Pages", value: "1-3", mono: true },
    ]);

    const offsetOnly = buildToolPreview(makeTool("Read", { path: "/repo/a.ts", offset: 42 }), "/repo");
    expect(offsetOnly.fields[1]).toEqual({ label: "Range", value: "From line 42" });

    const limitOnly = buildToolPreview(makeTool("Read", { file_path: "/repo/a.ts", limit: 100 }), "/repo");
    expect(limitOnly.fields[1]).toEqual({ label: "Range", value: "Up to 100 lines" });
  });

  it("formats NotebookRead with notebook path and cell id", () => {
    const preview = buildToolPreview(
      makeTool("NotebookRead", {
        notebook_path: "/repo/analysis/metrics.ipynb",
        cell_id: "cell-4",
      }),
      "/repo",
    );
    expect(preview.family).toBe("Read notebook");
    expect(preview.fields).toEqual([
      {
        label: "Notebook",
        value: "analysis/metrics.ipynb",
        mono: true,
        copyValue: "/repo/analysis/metrics.ipynb",
        copyLabel: "path",
      },
      { label: "Cell", value: "cell-4", mono: true },
    ]);
  });

  it("formats Grep with copyable pattern and path, filter, mode, and options", () => {
    const preview = buildToolPreview(
      makeTool("Grep", {
        pattern: "onControlRequest",
        path: "/repo/src/lib/mavi",
        glob: "*.ts",
        type: "ts",
        output_mode: "content",
        "-i": true,
        multiline: true,
        head_limit: 50,
      }),
      "/repo",
    );
    expect(preview.family).toBe("Search text");
    expect(preview.fields).toEqual([
      { label: "Pattern", value: "onControlRequest", mono: true, copyValue: "onControlRequest", copyLabel: "pattern" },
      { label: "Path", value: "src/lib/mavi", mono: true, copyValue: "/repo/src/lib/mavi", copyLabel: "path" },
      { label: "Filter", value: "*.ts · type:ts", mono: true },
      { label: "Mode", value: "content", mono: true },
      { label: "Flags", value: "case-insensitive, multiline, limit 50" },
    ]);
  });

  it("formats Glob with copyable pattern and path", () => {
    const preview = buildToolPreview(
      makeTool("Glob", {
        pattern: "src/**/*.svelte",
        path: "/repo/src",
      }),
      "/repo",
    );
    expect(preview.family).toBe("Find files");
    expect(preview.fields).toEqual([
      { label: "Pattern", value: "src/**/*.svelte", mono: true, copyValue: "src/**/*.svelte", copyLabel: "pattern" },
      { label: "Path", value: "src", mono: true, copyValue: "/repo/src", copyLabel: "path" },
    ]);
  });

  it("formats Task and Agent with description, agent type, model, execution, and prompt", () => {
    const taskPreview = buildToolPreview(
      makeTool("Task", {
        description: "Audit approval card tests",
        subagent_type: "Explore",
        model: "haiku",
        run_in_background: true,
        isolation: "worktree",
        prompt: "Find all tests touching MaviApproval",
      }),
    );
    expect(taskPreview.family).toBe("Subagent");
    expect(taskPreview.fields).toEqual([
      { label: "Description", value: "Audit approval card tests" },
      { label: "Agent", value: "Explore", mono: true },
      { label: "Model", value: "haiku", mono: true },
      { label: "Execution", value: "Background · Isolation: worktree" },
      {
        label: "Prompt",
        value: "Find all tests touching MaviApproval",
        multiline: true,
        copyValue: "Find all tests touching MaviApproval",
        copyLabel: "prompt",
      },
    ]);

    const agentNoPrompt = buildToolPreview(
      makeTool("Agent", { description: "Run quick check" }),
    );
    expect(agentNoPrompt.family).toBe("Subagent");
    expect(agentNoPrompt.fields).toEqual([
      { label: "Description", value: "Run quick check", copyValue: "Run quick check", copyLabel: "description" },
    ]);
  });

  it("formats mcp__* tools with server, tool name, and parameter fields", () => {
    const preview = buildToolPreview(
      makeTool("mcp__github__create_issue", {
        repo: "bharathvbcr/GitPulse",
        title: "Add structured previews",
        labels: ["ui", "mavi"],
        draft: false,
        metadata: { priority: 1 },
        emptyObj: {},
        emptyArr: [],
        url: "https://github.com/bharathvbcr/GitPulse",
      }),
      "/repo",
    );
    expect(preview.family).toBe("MCP tool");
    expect(preview.fields[0]).toEqual({ label: "Server", value: "github", mono: true });
    expect(preview.fields[1]).toEqual({ label: "Tool", value: "create_issue", mono: true });
    expect(preview.fields.find((f) => f.label === "Repo")).toEqual({
      label: "Repo",
      value: "bharathvbcr/GitPulse",
      mono: true,
      multiline: false,
    });
    expect(preview.fields.find((f) => f.label === "Labels")).toEqual({
      label: "Labels",
      value: "ui, mavi",
      mono: true,
      multiline: false,
    });
    expect(preview.fields.find((f) => f.label === "Url")).toEqual({
      label: "Url",
      value: "https://github.com/bharathvbcr/GitPulse",
      mono: true,
      multiline: false,
      copyValue: "https://github.com/bharathvbcr/GitPulse",
      copyLabel: "URL",
    });
    expect(preview.fields.find((f) => f.label === "EmptyObj")).toBeUndefined();
    expect(preview.fields.find((f) => f.label === "EmptyArr")).toBeUndefined();

    const singlePartMcp = buildToolPreview(makeTool("mcp__custom", { query: "test" }));
    expect(singlePartMcp.fields[0]).toEqual({ label: "Server", value: "custom", mono: true });
    expect(singlePartMcp.fields[1]).toEqual({
      label: "Query",
      value: "test",
      mono: false,
      multiline: false,
      copyValue: "test",
      copyLabel: "query",
    });
  });

  it("handles fallback unknown tools and malformed/circular/BigInt inputs safely", () => {
    const unknown = buildToolPreview(
      makeTool("CustomTool", {
        file_path: "/repo/README.md",
        nested: [{ id: 1 }],
        count: 3,
      }),
      "/repo",
    );
    expect(unknown.family).toBe("CustomTool");
    expect(unknown.fields[0]).toEqual({
      label: "File path",
      value: "README.md",
      mono: true,
      multiline: false,
      copyValue: "/repo/README.md",
      copyLabel: "path",
    });
    expect(unknown.fields[1]).toEqual({
      label: "Nested",
      value: '[{"id":1}]',
      mono: true,
      multiline: false,
    });

    // Malformed non-object input
    const nullInput = buildToolPreview({ name: "WebFetch", input: null as unknown as Record<string, unknown> });
    expect(nullInput.fields).toEqual([]);
    expect(nullInput.rawJson).toBe("{}");

    // Known tool with wrong field types falls back to generic fields
    const malformedWebFetch = buildToolPreview(makeTool("WebFetch", { url: 123, note: "fallback" }));
    expect(malformedWebFetch.fields.some((f) => f.label === "Url" && f.value === "123")).toBe(true);
    expect(malformedWebFetch.fields.some((f) => f.label === "Note" && f.value === "fallback")).toBe(true);

    // Circular object does not throw
    const circular: Record<string, unknown> = { a: 1 };
    circular.self = circular;
    const circPreview = buildToolPreview(makeTool("mcp__broken__op", circular));
    expect(circPreview.rawJson).toBe("[Unserializable input]");
    expect(circPreview.fields.some((f) => f.label === "Self" && f.value === "[Object]")).toBe(true);

    // BigInt serializes cleanly and long JSON is bounded
    expect(safeFormatJson({ big: 42n })).toContain('"big": "42"');
    expect(safeFormatJson(() => {})).toBe("{}");
    const huge = safeFormatJson({ text: "x".repeat(20_000) });
    expect(huge.endsWith("\n…")).toBe(true);

    // Circular array, symbol values, long clipped fields, and >8 generic fields
    const circularArr: unknown[] = [];
    circularArr.push(circularArr);
    const many: Record<string, unknown> = {
      arr: circularArr,
      sym: Symbol("s"),
      longText: "a".repeat(700),
      emptyStr: "   ",
      nullVal: null,
      k1: "1",
      k2: "2",
      k3: "3",
      k4: "4",
      k5: "5",
      k6: "6",
    };
    const manyPreview = buildToolPreview(makeTool("", many));
    expect(manyPreview.family).toBe("Tool");
    expect(manyPreview.fields.length).toBeLessThanOrEqual(8);
    expect(manyPreview.fields.some((f) => f.label === "Arr" && f.value === "[1 items]")).toBe(true);
    expect(manyPreview.fields.some((f) => f.label === "LongText" && f.value.endsWith("…"))).toBe(true);

    // Empty inputs for each known family fall back cleanly without crashing
    for (const toolName of ["WebSearch", "Read", "NotebookRead", "Grep", "Glob", "Task"]) {
      const empty = buildToolPreview(makeTool(toolName, { extra: "kept" }));
      expect(empty.fields).toEqual([{ label: "Extra", value: "kept", mono: false, multiline: false }]);
    }

    // Grep case_insensitive boolean flag
    const grepCi = buildToolPreview(makeTool("Grep", { pattern: "foo", case_insensitive: true }));
    expect(grepCi.fields.find((f) => f.label === "Flags")?.value).toBe("case-insensitive");
  });
});

describe("modeHintForApproval", () => {
  it("offers Switch to Edit files for edit tools in ask or default mode on local and remote threads", () => {
    for (const toolName of ["Edit", "MultiEdit", "Write", "NotebookEdit"]) {
      for (const mode of ["ask", "default"]) {
        for (const remote of [false, true]) {
          const hint = modeHintForApproval(makeTool(toolName, {}, ["edit"]), mode, remote);
          expect(hint).toEqual({ id: "edit", label: "Edit files" });
          if (remote) {
            expect(MAVI_SSH_MODES).toContain(hint!.id);
          }
        }
      }
    }
  });

  it("offers Edit files for edit tools in ask mode even when permission_suggestions was absent", () => {
    expect(modeHintForApproval(makeTool("Edit", {}), "ask", false)).toEqual({
      id: "edit",
      label: "Edit files",
    });
    expect(modeHintForApproval(makeTool("Write", {}), "ask", true)).toEqual({
      id: "edit",
      label: "Edit files",
    });
  });

  it("never offers a mode hint for non-edit tools", () => {
    for (const toolName of ["Bash", "WebFetch", "WebSearch", "Read", "NotebookRead", "Grep", "Glob", "Task", "Agent", "mcp__github__create_issue"]) {
      expect(modeHintForApproval(makeTool(toolName, {}, ["edit"]), "ask", false)).toBeNull();
      expect(modeHintForApproval(makeTool(toolName, {}, ["bypass"]), "ask", false)).toBeNull();
      expect(modeHintForApproval(makeTool(toolName, {}), "ask", true)).toBeNull();
    }
  });

  it("never offers a mode hint outside ask/default mode", () => {
    for (const mode of ["inspect", "edit", "auto_review", "preapproved", "bypass", "bypassPermissions", null, undefined]) {
      expect(modeHintForApproval(makeTool("Edit", {}, ["edit"]), mode, false)).toBeNull();
      expect(modeHintForApproval(makeTool("Edit", {}, ["edit"]), mode, true)).toBeNull();
    }
  });

  it("never offers unattended modes (auto_review, preapproved, bypass) on local or remote threads", () => {
    for (const unattended of [["auto_review"], ["preapproved"], ["bypass"]] as const) {
      expect(modeHintForApproval(makeTool("Edit", {}, unattended), "ask", false)).toBeNull();
      expect(modeHintForApproval(makeTool("Edit", {}, unattended), "ask", true)).toBeNull();
    }
    // If edit is suggested alongside an unattended mode, only edit is returned.
    expect(modeHintForApproval(makeTool("Edit", {}, ["bypass", "edit"]), "ask", true)).toEqual({
      id: "edit",
      label: "Edit files",
    });
  });
});
