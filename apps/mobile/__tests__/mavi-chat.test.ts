// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type ControlPlaneTransport,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import type { MaviThreadSummary, MaviWireEntry, SignedApprovalDecision } from "../src/protocol/types";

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

  const openAndSnapshot = (epoch = 1, seq = 1) => {
    currentSocket?.onopen?.();
    currentSocket?.onmessage?.({
      data: JSON.stringify({
        type: "inbox_snapshot",
        host_id: "host-1",
        host_epoch: epoch,
        seq,
        sessions: [],
        open_approvals: [],
        generated_at_ms: clock,
      }),
      seq,
      hostEpoch: epoch,
    });
  };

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
    advanceClock: (ms: number) => {
      clock += ms;
    },
    disconnectSocket: () => {
      currentSocket?.onclose?.({ code: 1006, reason: "network_drop" });
    },
  };
}

describe("ControlPlaneClient Mavi chat bridge", () => {
  it("lists and starts Mavi threads over ControlPlaneEvent", async () => {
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

  it("enforces Opus P0-4 hardware P-256 validation on answerMaviPermission", async () => {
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
});
