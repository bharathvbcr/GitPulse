import { describe, expect, it } from "vitest";
import { toRows } from "./rows";
import type { ToolItem } from "./types";

function makeTool(overrides: Partial<ToolItem> & { id: string; name: string }): ToolItem {
  return {
    kind: "tool",
    turn: 1,
    input: {},
    partialInput: "",
    status: "ok",
    result: "",
    liveOutput: "",
    liveOutputBytes: 0,
    outputTruncated: false,
    outputTotalBytes: null,
    patch: null,
    parentId: null,
    approval: null,
    background: false,
    startedAt: null,
    ...overrides,
  };
}

describe("toRows subagent child tool grouping", () => {
  it("indexes non-approval child tools by parentId onto their parent Task/Agent group row", () => {
    const parent = makeTool({
      id: "task-1",
      name: "Task",
      input: { description: "Audit session reducer" },
      status: "running",
    });
    const childRead = makeTool({
      id: "child-1",
      name: "Read",
      input: { file_path: "/repo/src/lib/mavi/reduce.ts" },
      parentId: "task-1",
      status: "ok",
      result: "file contents",
    });
    const childGrep = makeTool({
      id: "child-2",
      name: "Grep",
      input: { pattern: "autocompact_state" },
      parentId: "task-1",
      status: "running",
    });

    const rows = toRows([parent, childRead, childGrep], "/repo");
    expect(rows).toHaveLength(1);
    const group = rows[0]!;
    expect(group.kind).toBe("tools");
    if (group.kind === "tools") {
      expect(group.tools.map((t) => t.id)).toEqual(["task-1"]);
      expect(group.childTools["task-1"]?.map((t) => t.id)).toEqual(["child-1", "child-2"]);
    }
  });

  it("still surfaces open child approvals as top-level approval rows while keeping child history on parent", () => {
    const parent = makeTool({
      id: "agent-1",
      name: "Agent",
      input: { description: "Run migrations" },
      status: "running",
    });
    const childDone = makeTool({
      id: "child-read",
      name: "Read",
      input: { file_path: "/repo/schema.sql" },
      parentId: "agent-1",
      status: "ok",
    });
    const childApproval = makeTool({
      id: "child-bash",
      name: "Bash",
      input: { command: "rm -rf /tmp/test" },
      parentId: "agent-1",
      status: "running",
      approval: { requestId: "req-9", state: "open", reason: "Run shell command" },
    });

    const rows = toRows([parent, childDone, childApproval], "/repo");
    expect(rows.map((r) => r.kind)).toEqual(["tools", "approval"]);
    const approvalRow = rows[1]!;
    if (approvalRow.kind === "approval") {
      expect(approvalRow.tool.id).toBe("child-bash");
    }
    const groupRow = rows[0]!;
    if (groupRow.kind === "tools") {
      expect(groupRow.childTools["agent-1"]?.map((t) => t.id)).toEqual(["child-read", "child-bash"]);
    }
  });
});
