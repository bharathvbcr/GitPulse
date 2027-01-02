// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

import { answerHandle } from "./answerHandle";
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
    await maviClient.answer("s", answerHandle({ requestId: "r3", ask: 4 }), "allow");
    await maviClient.answer("s", answerHandle({ requestId: "r4", ask: 5 }), "allow_session");
    await maviClient.revokeRule("s", "rule-1");
    await maviClient.clearRules("s");
    await maviClient.setMode("s", "edit");
    await maviClient.setMode("s", "bypass", true);
    await maviClient.setModel("s", "opus");
    await maviClient.setModel("s", null);
    await maviClient.setEffort("s", "high");
    await maviClient.setEffort("s", null);
    await maviClient.interrupt("s");
    await maviClient.scheduleResume("s");
    await maviClient.cancelResume("s");
    await maviClient.stop("s");
    await maviClient.reconnect("s");
    await maviClient.list();
    await maviClient.events("s", 4);
    await maviClient.history({ conversationId: "c", repoPath: "/r" });
    await maviClient.fileDiff("s", "a.ts");
    await maviClient.sshHosts();
    await maviClient.sshProbe("gpu", "~/x");
    await maviClient.sshProbe("gpu", "~/x", "r1", { backend: "acp", launcherId: "mine" });
    await maviClient.listRemoteFiles("gpu", "~/x");
    await maviClient.readRemoteFile("s", "a.ts");
    await maviClient.conversationCheck("/r", "c");
    await maviClient.listCommands("/r");
    await maviClient.mcpAction("s", "reload_plugins");
    await maviClient.mcpAction("s", "reconnect", "github");
    await maviClient.mcpContext("/r");
    await maviClient.discoverSessions({ repoPath: "/r", backend: "codex", limit: 25 });
    await maviClient.searchSessions({ query: "deadlock", repoPath: "/r", limit: 10 });
    await maviClient.deleteSessionIndex();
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
      ["cmd_mavi_answer", { id: "s", requestId: "r3", ask: 4, decision: "allow", message: null }],
      ["cmd_mavi_answer", { id: "s", requestId: "r4", ask: 5, decision: "allow_session", message: null }],
      ["cmd_mavi_revoke_rule", { id: "s", ruleId: "rule-1" }],
      ["cmd_mavi_clear_rules", { id: "s" }],
      ["cmd_mavi_set_mode", { id: "s", mode: "edit", acknowledged: false }],
      ["cmd_mavi_set_mode", { id: "s", mode: "bypass", acknowledged: true }],
      ["cmd_mavi_set_model", { id: "s", model: "opus" }],
      ["cmd_mavi_set_model", { id: "s", model: null }],
      ["cmd_mavi_set_effort", { id: "s", effort: "high" }],
      ["cmd_mavi_set_effort", { id: "s", effort: null }],
      ["cmd_mavi_interrupt", { id: "s" }],
      ["cmd_mavi_schedule_resume", { id: "s" }],
      ["cmd_mavi_cancel_resume", { id: "s" }],
      ["cmd_mavi_stop", { id: "s" }],
      ["cmd_mavi_reconnect", { id: "s" }],
      ["cmd_mavi_list", undefined],
      ["cmd_mavi_events", { id: "s", after: 4 }],
      ["cmd_mavi_history", { request: { conversationId: "c", repoPath: "/r" } }],
      ["cmd_mavi_file_diff", { id: "s", path: "a.ts" }],
      ["cmd_mavi_ssh_hosts", undefined],
      ["cmd_mavi_ssh_probe", { host: "gpu", dir: "~/x" }],
      ["cmd_mavi_ssh_probe", { host: "gpu", dir: "~/x", runnerId: "r1", backend: "acp", launcherId: "mine" }],
      ["cmd_mavi_list_remote_files", { host: "gpu", dir: "~/x", runnerId: null }],
      ["cmd_mavi_read_remote_file", { id: "s", path: "a.ts" }],
      ["cmd_mavi_conversation_check", { repoPath: "/r", conversationId: "c" }],
      ["cmd_mavi_list_commands", { repoPath: "/r" }],
      ["cmd_mavi_mcp_action", { id: "s", action: "reload_plugins", serverName: null }],
      ["cmd_mavi_mcp_action", { id: "s", action: "reconnect", serverName: "github" }],
      ["cmd_mavi_mcp_context", { repoPath: "/r" }],
      ["cmd_mavi_discover_sessions", { request: { repoPath: "/r", backend: "codex", limit: 25 } }],
      ["cmd_mavi_search_sessions", { request: { query: "deadlock", repoPath: "/r", limit: 10 } }],
      ["cmd_mavi_delete_session_index", undefined],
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
