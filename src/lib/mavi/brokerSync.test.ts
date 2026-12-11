import { describe, expect, it } from "vitest";
import { emptyThread, applyLine } from "./reduce";
import { collectChanges, hasAnyChange, parseUnifiedDiff } from "./changes";

describe("Mavi broker plan & diff normalization", () => {
  it("normalizes Claude TodoWrite, TaskCreate, and TaskUpdate into thread.plan", () => {
    const state = emptyThread();

    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: {
          content: [
            {
              type: "tool_use",
              id: "tu-todo",
              name: "TodoWrite",
              input: {
                todos: [
                  { id: "1", content: "Inspect broker", status: "completed" },
                  { id: "2", content: "Wire drawer", activeForm: "Wiring drawer", status: "in_progress" },
                ],
              },
            },
          ],
        },
      }),
      1,
    );

    expect(state.plan).toHaveLength(2);
    expect(state.plan?.[0]).toMatchObject({ id: "1", content: "Inspect broker", status: "completed" });
    expect(state.plan?.[1]).toMatchObject({ id: "2", content: "Wire drawer", activeForm: "Wiring drawer", status: "in_progress" });

    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: {
          content: [
            {
              type: "tool_use",
              id: "tu-create",
              name: "TaskCreate",
              input: { taskId: "3", subject: "Run tests", status: "pending" },
            },
          ],
        },
      }),
      2,
    );
    expect(state.plan).toHaveLength(3);
    expect(state.plan?.[2]).toMatchObject({ id: "3", content: "Run tests", status: "pending" });

    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: {
          content: [
            {
              type: "tool_use",
              id: "tu-update",
              name: "TaskUpdate",
              input: { taskId: "3", status: "completed" },
            },
          ],
        },
      }),
      3,
    );
    expect(state.plan?.[2]?.status).toBe("completed");
  });

  it("normalizes ACP mavi_acp_plan and Codex mavi_codex_plan into thread.plan", () => {
    const state = emptyThread();

    applyLine(
      state,
      JSON.stringify({
        type: "mavi_acp_plan",
        entries: [
          { content: "Read design", status: "completed" },
          { content: "Implement drawer", status: "in_progress" },
        ],
      }),
      1,
    );
    expect(state.plan).toHaveLength(2);
    expect(state.plan?.[1]).toMatchObject({ content: "Implement drawer", status: "in_progress" });

    applyLine(
      state,
      JSON.stringify({
        type: "mavi_codex_plan",
        entries: [
          { step: "Patch codex.rs", status: "completed" },
          { step: "Verify build", status: "pending" },
        ],
      }),
      2,
    );
    expect(state.plan).toHaveLength(2);
    expect(state.plan?.[0]).toMatchObject({ content: "Patch codex.rs", status: "completed" });
    expect(state.plan?.[1]).toMatchObject({ content: "Verify build", status: "pending" });
  });

  it("parses mavi_codex_diff into unified MaviHunk streams and surfaces them in collectChanges", () => {
    const diffText = [
      "diff --git a/src/lib/agents/plane.ts b/src/lib/agents/plane.ts",
      "--- a/src/lib/agents/plane.ts",
      "+++ b/src/lib/agents/plane.ts",
      "@@ -10,2 +10,3 @@",
      " export interface AgentRow {",
      "-  key: string;",
      "+  key: string;",
      "+  brokerLive?: boolean;",
      " }",
    ].join("\n");

    const parsed = parseUnifiedDiff(diffText, []);
    expect(parsed.size).toBe(1);
    const entry = parsed.get("src/lib/agents/plane.ts");
    expect(entry).toBeDefined();
    expect(entry!.hunks).toHaveLength(1);
    expect(entry!.hunks[0]!.lines).toContain("+  brokerLive?: boolean;");

    const state = emptyThread();
    applyLine(
      state,
      JSON.stringify({
        type: "mavi_codex_diff",
        diff: diffText,
        files: ["src/lib/agents/plane.ts"],
      }),
      1,
    );

    expect(state.codexDiffs).toHaveLength(1);
    expect(hasAnyChange(state)).toBe(true);
    const changes = collectChanges(state, "/repo", { kind: "thread" });
    expect(changes).toHaveLength(1);
    expect(changes[0]!.path).toBe("src/lib/agents/plane.ts");
    expect(changes[0]!.edits[0]!.hunks).toHaveLength(1);
    expect(changes[0]!.added).toBe(2);
    expect(changes[0]!.removed).toBe(1);
  });
});
