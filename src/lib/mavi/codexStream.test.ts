// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { applyLine, emptyThread } from "./reduce";
import type { ThreadState } from "./types";

/**
 * The lines the Codex and ACP drivers emit (`src-tauri/src/mavi/codex.rs`,
 * `StreamTracker`) follow Claude Code's stream lifecycle, so the unmodified
 * reducer renders their tokens live and keeps the final prose.
 */
function feed(state: ThreadState, lines: unknown[], from = 0): void {
  lines.forEach((entry, i) => applyLine(state, JSON.stringify(entry), from + i + 1, 1000 + from + i));
}

const live = [
  { type: "system", subtype: "init", session_id: "thr_codex_123", backend: "codex", model: null },
  { type: "stream_event", event: { type: "message_start", message: { id: "codex-msg-1" } } },
  { type: "stream_event", event: { type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "" } } },
  { type: "stream_event", event: { type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: "Checking src/lib.rs" } } },
  { type: "stream_event", event: { type: "content_block_stop", index: 0 } },
  { type: "stream_event", event: { type: "content_block_start", index: 1, content_block: { type: "text", text: "" } } },
  { type: "stream_event", event: { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "Updated " } } },
  { type: "stream_event", event: { type: "content_block_delta", index: 1, delta: { type: "text_delta", text: "src/lib.rs." } } },
];

const final = [
  { type: "stream_event", event: { type: "content_block_stop", index: 1 } },
  {
    type: "assistant",
    message: {
      id: "codex-msg-1",
      role: "assistant",
      content: [
        { type: "thinking", thinking: "Checking src/lib.rs" },
        { type: "text", text: "Updated src/lib.rs." },
      ],
    },
  },
  { type: "result", subtype: "success", is_error: false, backend: "codex" },
];

describe("normalized Codex and ACP streams through reduce.ts", () => {
  it("shows tokens while they stream and finishes the same items in place", () => {
    const state = emptyThread();
    feed(state, live);

    expect(state.conversationId).toBe("thr_codex_123");
    const streaming = state.items.filter((i) => i.kind === "assistant");
    expect(streaming).toHaveLength(1);
    expect(streaming[0]).toMatchObject({ text: "Updated src/lib.rs.", streaming: true, final: false });
    expect(state.items.filter((i) => i.kind === "thinking")[0]).toMatchObject({
      text: "Checking src/lib.rs",
      streaming: false,
    });

    feed(state, final, live.length);

    const assistant = state.items.filter((i) => i.kind === "assistant");
    expect(assistant).toHaveLength(1);
    expect(assistant[0]).toMatchObject({ text: "Updated src/lib.rs.", streaming: false, final: true });
    const thinking = state.items.filter((i) => i.kind === "thinking");
    expect(thinking).toHaveLength(1);
    expect(thinking[0]).toMatchObject({ text: "Checking src/lib.rs", streaming: false, final: true });
  });

  it("keeps the prose on a replay, which sees only the final message", () => {
    const state = emptyThread();
    feed(state, [live[0], ...final.slice(1)]);

    const assistant = state.items.filter((i) => i.kind === "assistant");
    expect(assistant).toHaveLength(1);
    expect(assistant[0]).toMatchObject({ text: "Updated src/lib.rs.", final: true });
  });

  it("still shows a delta that names no block, for a driver that does not index them", () => {
    const state = emptyThread();
    feed(state, [
      live[0],
      { type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text: "bare" } } },
    ]);

    const assistant = state.items.filter((i) => i.kind === "assistant");
    expect(assistant).toHaveLength(1);
    expect(assistant[0]).toMatchObject({ text: "bare", streaming: true });
  });
});
