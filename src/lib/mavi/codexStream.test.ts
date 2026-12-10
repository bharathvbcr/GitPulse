import { describe, expect, it } from "vitest";
import { collectChanges } from "./changes";
import { applyLine, emptyThread } from "./reduce";

/**
 * Verifies that the normalized stream-json events emitted by the Rust Codex and
 * ACP drivers (`src-tauri/src/mavi/codex.rs`) flow cleanly through the
 * unmodified `reduce.ts` and `changes.ts` pipelines:
 *  - live streaming text & thinking tokens via message_start / content_block_*
 *  - final `assistant` message before `result` preserving prose without losing it
 *  - unified diff edits paired as `tool_use` + `tool_result` with `structuredPatch`
 *    so `collectChanges` attributes them as `"applied"` with exact hunks and zero
 *    interrupted tools.
 */
describe("normalized Codex & ACP streams through reduce.ts and changes.ts", () => {
  it("streams tokens live, preserves final prose, and attributes unified diff edits as applied", () => {
    const state = emptyThread();
    const lines = [
      { type: "system", subtype: "init", session_id: "thr_codex_123", cwd: "/repo" },
      { type: "user", message: { role: "user", content: "Update src/lib.rs" } },
      {
        type: "stream_event",
        event: {
          type: "message_start",
          message: { id: "msg-codex-1", role: "assistant", content: [] },
        },
      },
      {
        type: "stream_event",
        event: {
          type: "content_block_start",
          index: 0,
          content_block: { type: "thinking", thinking: "" },
        },
      },
      {
        type: "stream_event",
        event: {
          type: "content_block_delta",
          index: 0,
          delta: { type: "thinking_delta", thinking: "Checking src/lib.rs" },
        },
      },
      { type: "stream_event", event: { type: "content_block_stop", index: 0 } },
      {
        type: "stream_event",
        event: {
          type: "content_block_start",
          index: 1,
          content_block: { type: "text", text: "" },
        },
      },
      {
        type: "stream_event",
        event: {
          type: "content_block_delta",
          index: 1,
          delta: { type: "text_delta", text: "Updated " },
        },
      },
      {
        type: "stream_event",
        event: {
          type: "content_block_delta",
          index: 1,
          delta: { type: "text_delta", text: "src/lib.rs." },
        },
      },
      { type: "stream_event", event: { type: "content_block_stop", index: 1 } },
      {
        type: "assistant",
        message: {
          id: "msg-codex-1",
          role: "assistant",
          content: [
            { type: "thinking", thinking: "Checking src/lib.rs" },
            { type: "text", text: "Updated src/lib.rs." },
          ],
        },
      },
      {
        type: "assistant",
        message: {
          id: "codex-edit-1",
          role: "assistant",
          content: [
            {
              type: "tool_use",
              id: "codex-edit-1",
              name: "Edit",
              input: { file_path: "/repo/src/lib.rs" },
            },
          ],
        },
      },
      {
        type: "user",
        message: {
          role: "user",
          content: [
            {
              type: "tool_result",
              tool_use_id: "codex-edit-1",
              content: "Updated src/lib.rs",
              is_error: false,
            },
          ],
        },
        tool_use_result: {
          filePath: "/repo/src/lib.rs",
          structuredPatch: [
            {
              oldStart: 1,
              oldLines: 2,
              newStart: 1,
              newLines: 2,
              lines: [" fn main() {", "-    println!(\"old\");", "+    println!(\"new\");"],
            },
          ],
        },
      },
      { type: "result", subtype: "success", is_error: false },
    ];

    lines.forEach((entry, i) => applyLine(state, JSON.stringify(entry), i + 1, 1000 + i));

    expect(state.conversationId).toBe("thr_codex_123");

    const assistantItems = state.items.filter((i) => i.kind === "assistant");
    expect(assistantItems).toHaveLength(1);
    expect(assistantItems[0]).toMatchObject({
      kind: "assistant",
      text: "Updated src/lib.rs.",
      streaming: false,
      final: true,
    });

    const thinkingItems = state.items.filter((i) => i.kind === "thinking");
    expect(thinkingItems).toHaveLength(1);
    expect(thinkingItems[0]).toMatchObject({
      kind: "thinking",
      text: "Checking src/lib.rs",
      streaming: false,
      final: true,
    });

    const toolItems = state.items.filter((i) => i.kind === "tool");
    expect(toolItems).toHaveLength(1);
    expect(toolItems[0]).toMatchObject({
      id: "codex-edit-1",
      name: "Edit",
      status: "ok",
    });
    expect(toolItems[0]!.kind === "tool" && toolItems[0]!.patch).toHaveLength(1);

    const changes = collectChanges(state, "/repo", { kind: "thread" });
    expect(changes).toHaveLength(1);
    expect(changes[0]).toMatchObject({
      path: "src/lib.rs",
      added: 1,
      removed: 1,
    });
    expect(changes[0]!.edits).toHaveLength(1);
    expect(changes[0]!.edits[0]).toMatchObject({
      state: "applied",
      toolId: "codex-edit-1",
    });
    expect(changes[0]!.edits[0]!.hunks).toHaveLength(1);
  });
});
