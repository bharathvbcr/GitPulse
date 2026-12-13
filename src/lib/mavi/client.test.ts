import { beforeEach, describe, expect, it, vi } from "vitest";

const calls = vi.hoisted(() => ({ invoke: [] as [string, unknown][], listeners: new Map<string, (event: { payload: unknown }) => void>() }));

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (command: string, args?: unknown) => {
    calls.invoke.push([command, args]);
    return null;
  }),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, handler: (event: { payload: unknown }) => void) => {
    calls.listeners.set(name, handler);
    return () => calls.listeners.delete(name);
  }),
}));

import { MAVI_EVENT, MAVI_MODES, MAVI_STATUS_EVENT, maviClient, onMaviEvents, onMaviStatus } from "./client";

beforeEach(() => {
  calls.invoke.length = 0;
  calls.listeners.clear();
});

describe("maviClient", () => {
  it("sends every command under its cmd_mavi_ name with the host's argument names", async () => {
    const request = { repoPath: "/r", mode: "ask" as const };
    const attachment = { path: "/r/a.png", name: "a.png", kind: "image" as const, mimeType: "image/png", sizeBytes: 42 };
    await maviClient.start(request);
    await maviClient.send("s", "hi");
    await maviClient.send("s", "look", [attachment]);
    await maviClient.pickFiles();
    await maviClient.pickFiles("/r");
    await maviClient.inspectAttachments(["/r/a.png", "/r/dir"]);
    await maviClient.answer("s", "r1", "allow");
    await maviClient.answer("s", "r2", "deny", "no");
    await maviClient.setMode("s", "edit");
    await maviClient.setMode("s", "bypass", true);
    await maviClient.interrupt("s");
    await maviClient.stop("s");
    await maviClient.list();
    await maviClient.events("s", 4);
    await maviClient.fileDiff("s", "a.ts");
    await maviClient.sshHosts();
    await maviClient.sshProbe("gpu", "~/x");
    await maviClient.conversationCheck("/r", "c");
    expect(calls.invoke).toEqual([
      ["cmd_mavi_start", { request }],
      ["cmd_mavi_send", { id: "s", text: "hi" }],
      ["cmd_mavi_send", { id: "s", text: "look", attachments: [attachment] }],
      ["cmd_mavi_pick_files", { defaultDir: null }],
      ["cmd_mavi_pick_files", { defaultDir: "/r" }],
      ["cmd_mavi_inspect_attachments", { paths: ["/r/a.png", "/r/dir"] }],
      // The host reads an absent message as null, never as undefined.
      ["cmd_mavi_answer", { id: "s", requestId: "r1", decision: "allow", message: null }],
      ["cmd_mavi_answer", { id: "s", requestId: "r2", decision: "deny", message: "no" }],
      ["cmd_mavi_set_mode", { id: "s", mode: "edit", acknowledged: false }],
      ["cmd_mavi_set_mode", { id: "s", mode: "bypass", acknowledged: true }],
      ["cmd_mavi_interrupt", { id: "s" }],
      ["cmd_mavi_stop", { id: "s" }],
      ["cmd_mavi_list", undefined],
      ["cmd_mavi_events", { id: "s", after: 4 }],
      ["cmd_mavi_file_diff", { id: "s", path: "a.ts" }],
      ["cmd_mavi_ssh_hosts", undefined],
      ["cmd_mavi_ssh_probe", { host: "gpu", dir: "~/x" }],
      ["cmd_mavi_conversation_check", { repoPath: "/r", conversationId: "c" }],
    ]);
  });

  it("sends steer, queue, and fork start commands with host argument names", async () => {
    const attachment = { path: "/r/a.png", name: "a.png", kind: "image" as const, mimeType: "image/png", sizeBytes: 42 };
    const forkReq = {
      repoPath: "/r-wt",
      mode: "edit" as const,
      forkFromConversationId: "0d235a3d-03cf-44a9-ad04-effb59321456",
      forkAtTurn: 2,
      pauseParentForSameWorktree: false,
    };
    await maviClient.start(forkReq);
    await maviClient.steer("s", "pivot to cookies");
    await maviClient.steer("s", "check screenshot", [attachment]);
    await maviClient.queueAdd("s", "queued 1");
    await maviClient.queueEdit("s", "q1", "queued 1 edited");
    await maviClient.queueReorder("s", "q1", 0);
    await maviClient.queueRemove("s", "q1");
    await maviClient.queuePromote("s", "q2");
    await maviClient.queueSetMode("s", "merge");
    expect(calls.invoke).toEqual([
      ["cmd_mavi_start", { request: forkReq }],
      ["cmd_mavi_steer", { id: "s", text: "pivot to cookies" }],
      ["cmd_mavi_steer", { id: "s", text: "check screenshot", attachments: [attachment] }],
      ["cmd_mavi_queue_add", { id: "s", text: "queued 1" }],
      ["cmd_mavi_queue_edit", { id: "s", itemId: "q1", text: "queued 1 edited" }],
      ["cmd_mavi_queue_reorder", { id: "s", itemId: "q1", toIndex: 0 }],
      ["cmd_mavi_queue_remove", { id: "s", itemId: "q1" }],
      ["cmd_mavi_queue_promote", { id: "s", itemId: "q2" }],
      ["cmd_mavi_queue_set_mode", { id: "s", mode: "merge" }],
    ]);
  });

  it("orders the modes from least authority to most, Bypass last", () => {
    expect(MAVI_MODES.map((m) => m.id)).toEqual(["inspect", "ask", "edit", "auto_review", "preapproved", "bypass"]);
  });

  it("unpacks the host's event payloads for the store", async () => {
    const batches: [string, unknown][] = [];
    const statuses: unknown[] = [];
    const offEvents = await onMaviEvents((id, entries) => batches.push([id, entries]));
    await onMaviStatus((summary) => statuses.push(summary));
    calls.listeners.get(MAVI_EVENT)!({ payload: { id: "s", entries: [{ seq: 1, line: "{}" }] } });
    calls.listeners.get(MAVI_STATUS_EVENT)!({ payload: { id: "s", phase: "idle" } });
    expect(batches).toEqual([["s", [{ seq: 1, line: "{}" }]]]);
    expect(statuses).toEqual([{ id: "s", phase: "idle" }]);
    offEvents();
    expect(calls.listeners.has(MAVI_EVENT)).toBe(false);
  });
});
