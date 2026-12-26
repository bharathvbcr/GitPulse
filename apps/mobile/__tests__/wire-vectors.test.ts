// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The phone against the exact JSON the desktop's Rust types produce.
 * `kat_tests.rs` round-trips the same file, so neither side can rename a field
 * and stay green on its own mocks.
 */
import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
  type PtyOutputChunk,
} from "../src/client/ControlPlaneClient";

interface Vector {
  readonly name: string;
  readonly direction: "host_to_phone" | "phone_to_host" | "both";
  readonly event: Record<string, unknown> & { type: string };
}

const { events } = JSON.parse(
  fs.readFileSync(
    path.resolve(
      __dirname,
      "../../../src-tauri/crates/waylode-protocol/tests/vectors/control_plane_events_v1.json",
    ),
    "utf8",
  ),
) as { events: Vector[] };

function open(deviceId = "phone-under-test") {
  const sent: Array<Record<string, unknown>> = [];
  let socket!: EncryptedTunnelSocket;
  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.example/v1/tunnel/ws",
    deviceId,
    now: () => 1_700_000_000_000,
    scheduleTimer: () => 0 as unknown as ReturnType<typeof setTimeout>,
    clearTimer: () => {},
    transport: {
      protocol: "noise_ik_gptf_v1",
      connectEncrypted() {
        socket = {
          sendEncryptedEvent: (payload) => void sent.push(payload),
          close() {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        };
        return socket;
      },
    },
  });
  client.connect();
  socket.onopen?.();
  return { client, sent, receive: (e: unknown, seq = 1) => socket.onmessage?.({ data: JSON.stringify(e), seq }) };
}

const named = (type: string) => events.filter((v) => v.event.type === type);

describe("wire vectors written by the Rust protocol crate", () => {
  it.each(events.filter((v) => v.direction !== "phone_to_host").map((v) => [v.name, v] as const))(
    "%s is read without corrupting state",
    (_name, vector) => {
      const { client, receive } = open();
      receive(vector.event);
      const state = client.getState();
      expect(state.banners.filter((b) => b.kind === "protocol_error")).toEqual([]);
      expect(Number.isSafeInteger(state.hostEpoch)).toBe(true);
      expect(Number.isSafeInteger(state.lastSeq)).toBe(true);
      for (const session of state.sessions) {
        expect(Array.isArray(session.active_subagents)).toBe(true);
        expect(Array.isArray(session.pending_approval_ids)).toBe(true);
      }
      for (const banner of state.banners) expect(banner.message).toBeTruthy();
    },
  );

  it("fills the inbox from a snapshot", () => {
    const { client, receive } = open();
    const snapshot = named("inbox_snapshot").find(
      (v) => (v.event.open_approvals as unknown[]).length > 0,
    )!.event;
    receive(snapshot);
    const state = client.getState();
    expect(state.hostId).toBe(snapshot.host_id);
    expect(state.hostEpoch).toBe(snapshot.host_epoch);
    expect(state.openTickets).toHaveLength((snapshot.open_approvals as unknown[]).length);
    expect(state.sessions).toHaveLength((snapshot.sessions as unknown[]).length);
    expect(state.resyncing).toBe(false);
  });

  it("clears the ticket an approval_resolved names", () => {
    const { client, receive } = open();
    const created = named("approval_created")[0]!.event as { type: string; ticket: { ticket_id: string } };
    receive(created);
    expect(client.getState().openTickets).toHaveLength(1);
    const resolved = structuredClone(named("approval_resolved")[0]!.event) as {
      type: string;
      resolved: { ticket_id: string };
    };
    resolved.resolved.ticket_id = created.ticket.ticket_id;
    receive(resolved, 2);
    expect(client.getState().openTickets).toHaveLength(0);
  });

  it("hands terminal output on as the host's bytes", () => {
    const { client, receive } = open();
    const chunks: PtyOutputChunk[] = [];
    client.subscribePtyOutput((c) => chunks.push(c));
    const event = named("pty_output")[0]!.event;
    receive(event);
    expect(chunks).toEqual([
      { sessionKey: event.session_key, dataB64: event.data_b64, gap: false },
    ]);
  });

  it("sends only shapes the host's types accept", () => {
    const grant = (named("pty_consent_granted")[0]!.event as { grant?: { device_id: string } }).grant!;
    const { client, sent, receive } = open(grant.device_id);
    const keysOf = (type: string) => Object.keys(named(type)[0]!.event).sort();

    const decision = (named("approval_decide")[0]!.event as { decision?: unknown }).decision as never;
    try {
      client.submitApprovalDecision(decision);
    } catch {
      // An old vector may have expired against this clock; the shape test below then fails.
    }
    const preview = (named("steering_preview_req")[0]!.event as { req?: unknown }).req as never;
    void client.previewSteering(preview).catch(() => {});
    const confirm = (named("steering_confirm_req")[0]!.event as { req?: unknown }).req as never;
    void client.confirmSteering(confirm).catch(() => {});
    receive({ type: "ping", ts_ms: 7 });
    expect(sent.map((m) => m.type).sort()).toEqual([
      "approval_decide",
      "pong",
      "snapshot_resync_req",
      "steering_confirm_req",
      "steering_preview_req",
    ]);
    for (const message of sent) {
      expect(Object.keys(message).sort()).toEqual(keysOf(message.type as string));
    }
  });
});
