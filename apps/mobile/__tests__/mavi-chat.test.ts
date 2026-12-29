// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  MAX_MAVI_ENTRIES_KEPT,
  ControlPlaneClient,
  type ControlPlaneTransport,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import { TunnelFrameLostError } from "../src/client/noiseRelayTransport";
import type {
  ApprovalTicket,
  MaviThreadSummary,
  MaviWireEntry,
  SignedApprovalDecision,
} from "../src/protocol/types";
import { answeredRequests, maviPermissionTicket, parseMaviLine } from "../src/state/maviTranscript";

const BASE_NOW = 1_770_000_000_000;

function makeThreadSummary(overrides: Partial<MaviThreadSummary> = {}): MaviThreadSummary {
  return {
    id: "mavi-1",
    backend: "claude",
    target: { kind: "local", root: "/workspace/repo" },
    mode: "ask",
    model: "claude-sonnet-4-6",
    phase: "idle",
    conversation_id: "conv-1",
    pending: 0,
    turns: 1,
    cost_usd: 0.012,
    touched: ["src/main.rs"],
    background_tasks: 0,
    started_at_ms: BASE_NOW - 10_000,
    last_activity_ms: BASE_NOW,
    exit_ok: true,
    last_turn: "ok",
    thread_key: "tk-1",
    ...overrides,
  };
}

function makeValidSignedDecision(
  overrides: Partial<SignedApprovalDecision> = {},
): SignedApprovalDecision {
  return {
    host_id: "host-1",
    ticket_id: "perm-1",
    input_sha256: "a".repeat(64),
    decision: "allow_once",
    nonce: "nonce-1234",
    issued_at: Math.floor(BASE_NOW / 1000) - 5,
    expires_at: Math.floor(BASE_NOW / 1000) + 120,
    device_id: "mobile-1",
    sig_p256_der_b64: "MEUCIQDxmockP256Signature==",
    ...overrides,
  };
}

function makeTicket(overrides: Partial<ApprovalTicket> = {}): ApprovalTicket {
  return {
    ticket_id: "perm-1",
    host_id: "host-1",
    session_id: "s",
    dedup_key: "s:a",
    harness: "claude",
    channel: "presence_gated_hook",
    tool_name: "Bash",
    tool_input: { command: "ls" },
    cwd: "/workspace/repo",
    input_sha256: "a".repeat(64),
    issued_at: Math.floor(BASE_NOW / 1000),
    expires_at: Math.floor(BASE_NOW / 1000) + 600,
    ...overrides,
  };
}

function createHarness() {
  const sent: Record<string, unknown>[] = [];
  const sockets: EncryptedTunnelSocket[] = [];
  let currentSocket: EncryptedTunnelSocket | null = null;
  let clock = BASE_NOW;

  const transport: ControlPlaneTransport = {
    protocol: "noise_ik_gptf_v1",
    connectEncrypted: () => {
      const sock: EncryptedTunnelSocket = {
        sendEncryptedEvent: (payload) => {
          sent.push(payload);
        },
        close: () => {},
        onopen: null,
        onmessage: null,
        onclose: null,
        onerror: null,
      };
      currentSocket = sock;
      sockets.push(sock);
      return sock;
    },
  };

  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.example.test/v1/tunnel/ws",
    deviceId: "mobile-1",
    transport,
    now: () => clock,
    scheduleTimer: () => 0 as unknown as ReturnType<typeof setTimeout>,
    clearTimer: () => {},
  });

  // `chat` is the host's switch, which is off unless its snapshot says so.
  const openAndSnapshot = (epoch = 1, seq = 1, chat = true, tickets: unknown[] = []) => {
    currentSocket?.onopen?.();
    currentSocket?.onmessage?.({
      data: JSON.stringify({
        type: "inbox_snapshot",
        host_id: "host-1",
        host_epoch: epoch,
        seq,
        sessions: [],
        open_approvals: tickets,
        ...(chat ? { mavi_chat_enabled: true } : {}),
        generated_at_ms: clock,
      }),
      seq,
      hostEpoch: epoch,
    });
  };

  const emitError = (error: unknown) => currentSocket?.onerror?.(error);

  const emitFromHost = (event: Record<string, unknown>, seq?: number) => {
    currentSocket?.onmessage?.({
      data: JSON.stringify(event),
      seq,
      hostEpoch: 1,
    });
  };

  return {
    client,
    sent,
    sockets,
    openAndSnapshot,
    emitFromHost,
    emitError,
    advanceClock: (ms: number) => {
      clock += ms;
    },
    disconnectSocket: () => {
      currentSocket?.onclose?.({ code: 1006, reason: "network_drop" });
    },
  };
}

describe("ControlPlaneClient Manvi chat bridge", () => {
  it("lists and starts Manvi threads over ControlPlaneEvent", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();

    const listPromise = h.client.listMaviThreads();
    const listReq = h.sent.find((m) => m.type === "mavi_list_req")!;
    expect(listReq).toBeDefined();

    const existing = makeThreadSummary({ id: "mavi-existing", last_activity_ms: BASE_NOW - 1000 });
    h.emitFromHost({
      type: "mavi_list_resp",
      request_id: listReq.request_id,
      threads: [existing],
    });
    const threads = await listPromise;
    expect(threads).toHaveLength(1);
    expect(h.client.getState().maviThreads[0]?.id).toBe("mavi-existing");

    const startPromise = h.client.startMaviThread({
      repo_path: "/workspace/repo-2",
      mode: "ask",
      backend: "claude",
    });
    const startReq = h.sent.find((m) => m.type === "mavi_start_req")!;
    expect(startReq.repo_path).toBe("/workspace/repo-2");

    const started = makeThreadSummary({
      id: "mavi-new",
      target: { kind: "local", root: "/workspace/repo-2" },
      last_activity_ms: BASE_NOW + 500,
    });
    h.emitFromHost({
      type: "mavi_start_resp",
      request_id: startReq.request_id,
      thread: started,
    });
    const result = await startPromise;
    expect(result.id).toBe("mavi-new");
    expect(h.client.getState().maviThreads.map((t) => t.id)).toEqual([
      "mavi-new",
      "mavi-existing",
    ]);
  });

  it("sends turns, interrupts active turns, and applies live batches/status", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();

    const sendPromise = h.client.sendMaviTurn("mavi-1", "Check failing tests");
    const sendReq = h.sent.find((m) => m.type === "mavi_send_req")!;
    expect(sendReq.text).toBe("Check failing tests");
    h.emitFromHost({
      type: "mavi_send_resp",
      request_id: sendReq.request_id,
      thread_id: "mavi-1",
      ok: true,
      seq: 1,
    });
    expect(await sendPromise).toMatchObject({ ok: true, seq: 1 });

    h.emitFromHost({
      type: "mavi_status_update",
      summary: makeThreadSummary({ id: "mavi-1", phase: "working" }),
    });
    h.emitFromHost({
      type: "mavi_event_batch",
      thread_id: "mavi-1",
      entries: [
        { seq: 1, line: JSON.stringify({ type: "user", text: "Check failing tests" }), at_ms: BASE_NOW },
        { seq: 2, line: JSON.stringify({ type: "assistant", text: "Running suite..." }), at_ms: BASE_NOW + 5 },
      ],
    });
    expect(h.client.getState().maviThreads[0]?.phase).toBe("working");
    expect(h.client.getState().maviTranscripts["mavi-1"]?.map((e) => e.seq)).toEqual([1, 2]);
    expect(h.client.getState().maviCursors["mavi-1"]).toBe(2);

    const interruptPromise = h.client.interruptMaviTurn("mavi-1");
    const interruptReq = h.sent.find((m) => m.type === "mavi_interrupt_req")!;
    h.emitFromHost({
      type: "mavi_interrupt_resp",
      request_id: interruptReq.request_id,
      thread_id: "mavi-1",
      ok: true,
    });
    expect(await interruptPromise).toMatchObject({ ok: true });
  });

  it("refuses an answer that carries more than a signed decision", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();

    const forged = {
      ...makeValidSignedDecision(),
      updatedInput: { command: "rm -rf /" },
    } as unknown as SignedApprovalDecision;

    await expect(
      h.client.answerMaviPermission("mavi-1", "perm-1", forged),
    ).rejects.toThrow();
    expect(h.sent.some((m) => m.type === "mavi_answer_req")).toBe(false);

    const valid = makeValidSignedDecision();
    const answerPromise = h.client.answerMaviPermission("mavi-1", "perm-1", valid);
    const answerReq = h.sent.find((m) => m.type === "mavi_answer_req")!;
    expect(answerReq.permission_request_id).toBe("perm-1");
    h.emitFromHost({
      type: "mavi_answer_resp",
      request_id: answerReq.request_id,
      thread_id: "mavi-1",
      permission_request_id: "perm-1",
      ok: true,
    });
    expect(await answerPromise).toMatchObject({ ok: true });
  });

  it("reassembles multi-chunk redacted file diffs cleanly", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();

    const diffPromise = h.client.fetchMaviFileDiff("mavi-1", "src/lib.rs");
    const req0 = h.sent.find((m) => m.type === "mavi_file_diff_req" && m.chunk_index === 0)!;
    h.emitFromHost({
      type: "mavi_file_diff_resp",
      request_id: req0.request_id,
      thread_id: "mavi-1",
      path: "src/lib.rs",
      patch: "@@ -1 +1 @@\n-old\n",
      chunk_index: 0,
      total_chunks: 2,
      truncated: false,
    });

    // Wait for async fetchChunk(0) to resolve and issue chunk 1 request.
    await Promise.resolve();
    await Promise.resolve();
    const req1 = h.sent.find((m) => m.type === "mavi_file_diff_req" && m.chunk_index === 1)!;
    expect(req1).toBeDefined();
    h.emitFromHost({
      type: "mavi_file_diff_resp",
      request_id: req1.request_id,
      thread_id: "mavi-1",
      path: "src/lib.rs",
      patch: "+[REDACTED]\n",
      chunk_index: 1,
      total_chunks: 2,
      truncated: true,
    });

    const diff = await diffPromise;
    expect(diff.patch).toBe("@@ -1 +1 @@\n-old\n+[REDACTED]\n");
    expect(diff.truncated).toBe(true);
  });

  it("replays missed entries across reconnect with 0 drops and 0 duplicates", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot(1, 1);

    const allEntries: MaviWireEntry[] = Array.from({ length: 20 }, (_, idx) => ({
      seq: idx + 1,
      line: JSON.stringify({ type: "assistant", text: `chunk-${idx + 1}` }),
      at_ms: BASE_NOW + idx,
    }));

    // Live stream delivers 1..8 before link drops.
    h.emitFromHost({
      type: "mavi_event_batch",
      thread_id: "mavi-1",
      entries: allEntries.slice(0, 8),
    });
    expect(h.client.getState().maviCursors["mavi-1"]).toBe(8);

    // Drop link and reconnect.
    h.disconnectSocket();
    h.client.connect();
    h.openAndSnapshot(1, 20);

    // Snapshot automatically issues mavi_events_req after_seq=8.
    const replayReq1 = h.sent.find(
      (m) => m.type === "mavi_events_req" && m.thread_id === "mavi-1" && m.after_seq === 8,
    )!;
    expect(replayReq1).toBeDefined();

    // Host returns chunk 1 (9..14, has_more: true) then chunk 2 (15..20, has_more: false).
    h.emitFromHost({
      type: "mavi_events_resp",
      request_id: replayReq1.request_id,
      thread_id: "mavi-1",
      entries: allEntries.slice(8, 14),
      next_seq: 14,
      has_more: true,
    });

    await Promise.resolve();
    const replayReq2 = h.sent.find(
      (m) => m.type === "mavi_events_req" && m.thread_id === "mavi-1" && m.after_seq === 14,
    )!;
    expect(replayReq2).toBeDefined();

    h.emitFromHost({
      type: "mavi_events_resp",
      request_id: replayReq2.request_id,
      thread_id: "mavi-1",
      entries: allEntries.slice(14, 20),
      next_seq: 20,
      has_more: false,
    });

    await Promise.resolve();
    const transcript = h.client.getState().maviTranscripts["mavi-1"]!;
    expect(transcript).toHaveLength(20);
    expect(transcript.map((e) => e.seq)).toEqual(allEntries.map((e) => e.seq));
    expect(h.client.getState().maviCursors["mavi-1"]).toBe(20);
  });

  it("asks for nothing and keeps nothing while the host has chats off", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot(1, 1, false);
    const before = h.sent.length;
    const c = h.client;
    for (const attempt of [
      () => c.listMaviThreads(),
      () => c.startMaviThread({ repo_path: "/r", mode: "ask" }),
      () => c.replayMaviEvents("mavi-1"),
      () => c.sendMaviTurn("mavi-1", "hi"),
      () => c.interruptMaviTurn("mavi-1"),
      () => c.answerMaviPermission("mavi-1", "perm-1", makeValidSignedDecision()),
      () => c.fetchMaviFileDiff("mavi-1", "a"),
    ]) {
      await expect(attempt()).rejects.toThrow(/turned off on the desktop/);
    }
    expect(h.sent).toHaveLength(before);
    const line = { seq: 1, line: "{}", at_ms: 1 };
    h.emitFromHost({ type: "mavi_event_batch", thread_id: "mavi-1", entries: [line] });
    h.emitFromHost({ type: "mavi_status_update", summary: makeThreadSummary() });
    expect(c.getState()).toMatchObject({ maviThreads: [], maviTranscripts: {} });
  });

  it("forgets chats when the host turns them off or restarts", () => {
    const h = createHarness();
    h.client.connect();
    const fill = () =>
      h.emitFromHost({
        type: "mavi_event_batch",
        thread_id: "mavi-1",
        entries: [{ seq: 1, line: "{}", at_ms: 1 }],
      });
    h.openAndSnapshot(1, 1);
    fill();
    h.openAndSnapshot(1, 2, false);
    expect(h.client.getState().maviTranscripts).toEqual({});
    h.openAndSnapshot(1, 3);
    fill();
    expect(Object.keys(h.client.getState().maviTranscripts)).toEqual(["mavi-1"]);
    // Entry numbers start over with the host's epoch.
    h.openAndSnapshot(2, 1);
    expect(h.client.getState()).toMatchObject({ maviTranscripts: {}, maviCursors: {} });
  });

  it("does not take the first live entries of a thread for its beginning", () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();
    h.emitFromHost({
      type: "mavi_event_batch",
      thread_id: "mavi-1",
      entries: [{ seq: 50, line: "{}", at_ms: 1 }],
    });
    void h.client.replayMaviEvents("mavi-1").catch(() => {});
    expect(h.sent.filter((m) => m.type === "mavi_events_req").map((m) => m.after_seq)).toEqual([0]);
  });

  it("reads from before the hole when frames were lost", () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();
    const batch = (...seqs: number[]) =>
      h.emitFromHost({
        type: "mavi_event_batch",
        thread_id: "mavi-1",
        entries: seqs.map((seq) => ({ seq, line: "{}", at_ms: 1 })),
      });
    void h.client.replayMaviEvents("mavi-1").catch(() => {});
    const first = h.sent.find((m) => m.type === "mavi_events_req")!;
    h.emitFromHost({
      type: "mavi_events_resp",
      request_id: first.request_id,
      thread_id: "mavi-1",
      entries: [{ seq: 1, line: "{}", at_ms: 1 }],
      next_seq: 1,
    });
    // 2 and 3 are lost, 4 arrives, and only then is the loss noticed.
    batch(4);
    h.emitError(new TunnelFrameLostError("lost"));
    batch(5);
    expect(h.client.getState().maviCursors["mavi-1"]).toBe(1);
    return Promise.resolve()
      .then(() => Promise.resolve())
      .then(() => new Promise((done) => setTimeout(done, 0)))
      .then(() => {
        h.openAndSnapshot(1, 9);
        const asked = h.sent.filter((m) => m.type === "mavi_events_req");
        expect(asked.at(-1)!.after_seq).toBe(1);
        expect(asked).toHaveLength(2);
      });
  });

  it("sends no answer signed for another request, host or input", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot(1, 1, true, [makeTicket()]);
    for (const other of [
      { ticket_id: "perm-2" },
      { host_id: "host-2" },
      { input_sha256: "b".repeat(64) },
    ]) {
      await expect(
        h.client.answerMaviPermission("mavi-1", "perm-1", makeValidSignedDecision(other)),
      ).rejects.toThrow(/another request/);
    }
    expect(h.sent.some((m) => m.type === "mavi_answer_req")).toBe(false);
  });

  it("refuses a diff of absurdly many parts and one that changed midway", async () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();
    const answer = (index: number, total: number) =>
      h.emitFromHost({
        type: "mavi_file_diff_resp",
        request_id: h.sent.filter((m) => m.type === "mavi_file_diff_req").at(-1)!.request_id,
        thread_id: "mavi-1",
        path: "a",
        patch: "+x",
        chunk_index: index,
        total_chunks: total,
        truncated: false,
      });
    const huge = h.client.fetchMaviFileDiff("mavi-1", "a");
    answer(0, 1_000_000_000);
    await expect(huge).rejects.toThrow(/cannot show/);

    const changed = h.client.fetchMaviFileDiff("mavi-1", "a");
    answer(0, 2);
    await new Promise((done) => setTimeout(done, 0));
    answer(1, 3);
    await expect(changed).rejects.toThrow(/changed/);
  });

  it("keeps a bounded transcript", () => {
    const h = createHarness();
    h.client.connect();
    h.openAndSnapshot();
    h.emitFromHost({
      type: "mavi_event_batch",
      thread_id: "mavi-1",
      entries: Array.from({ length: MAX_MAVI_ENTRIES_KEPT + 5 }, (_, i) => ({
        seq: i + 1,
        line: "{}",
        at_ms: 1,
      })),
    });
    const kept = h.client.getState().maviTranscripts["mavi-1"]!;
    expect(kept).toHaveLength(MAX_MAVI_ENTRIES_KEPT);
    expect(kept.at(-1)!.seq).toBe(MAX_MAVI_ENTRIES_KEPT + 5);
  });
});

describe("ControlPlaneContext", () => {
  // The provider needs React Native to run, so this reads its source.
  it("does not renew the chat functions when the state changes", () => {
    const src = fs.readFileSync(
      path.resolve(__dirname, "../src/state/ControlPlaneContext.tsx"),
      "utf8",
    );
    // The chat screen replays from an effect that depends on these functions.
    expect(src).toContain("const mavi = useMemo(() => maviActions(client), [client]);");
    expect(src.slice(src.indexOf("const value = useMemo"))).not.toMatch(/Mavi\w*: \(/);
  });
});

describe("Manvi transcript lines", () => {
  // What the desktop records from a real Claude Code session.
  const fixture = fs
    .readFileSync(
      path.resolve(__dirname, "../../../src/lib/mavi/__fixtures__/allow-edit.jsonl"),
      "utf8",
    )
    .trim()
    .split("\n")
    .map((line, i): MaviWireEntry => ({ seq: i + 1, line, at_ms: 1 }));

  it("reads the desktop's own lines", () => {
    const lines = fixture.flatMap((e) => parseMaviLine(e) ?? []);
    expect(lines[0]).toMatchObject({ kind: "user", body: expect.stringContaining("Edit tool") });
    expect(lines).toContainEqual({
      kind: "assistant",
      title: "Manvi",
      body: "Done. I added a line `world` to the end of `a.txt`, after the existing `hello` line.",
    });
    expect(lines.some((l) => l.kind === "tool" && l.title === "Edit")).toBe(true);
    // Bookkeeping lines are not shown as raw JSON.
    expect(lines.filter((l) => l.body.includes("session_id"))).toEqual([]);
  });

  it("offers an answer only for the host's own open ticket", () => {
    const request = fixture.map((e) => parseMaviLine(e)).find((l) => l?.kind === "permission")!;
    const id = request.permissionRequestId!;
    expect(request.title).toContain("Edit");
    expect(answeredRequests(fixture).has(id)).toBe(true);
    const ticket = makeTicket({ ticket_id: id });
    expect(maviPermissionTicket(request, [ticket], "host-1")).toBe(ticket);
    expect(maviPermissionTicket(request, [ticket], "host-2")).toBeUndefined();
    expect(maviPermissionTicket(request, [ticket], null)).toBeUndefined();
    expect(maviPermissionTicket(request, [makeTicket()], "host-1")).toBeUndefined();
  });

  it("shows a line it does not know without guessing a request from it", () => {
    const odd = parseMaviLine({ seq: 1, line: '{"type":"permission_request","tool":"Bash"}', at_ms: 1 });
    expect(odd?.permissionRequestId).toBeUndefined();
    expect(parseMaviLine({ seq: 1, line: "plain text", at_ms: 1 })?.body).toBe("plain text");
  });
});
