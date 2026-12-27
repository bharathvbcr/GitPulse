// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import contractFixture from "../../../src-tauri/crates/waylode-protocol/tests/fixtures/wire_contract_v1.json";
import { ControlPlaneClient } from "../src/client/ControlPlaneClient";
import type { ControlPlaneEvent, OuterFrame } from "../src/protocol/types";

describe("Cross-language wire contract (@waylode/core <-> waylode-protocol)", () => {
  it("parses and reduces every canonical ControlPlaneEvent from wire_contract_v1.json without errors", () => {
    const resolvedEvents: string[] = [];
    const expiredEvents: string[] = [];
    const sent: string[] = [];

    const client = new ControlPlaneClient({
      transport: {
        async fetchJson<T>() {
          return {} as T;
        },
        openWebSocket() {
          return {
            send: (data) => sent.push(data),
            close: () => {},
            onOpen: (cb) => cb(),
            onMessage: () => {},
            onClose: () => {},
            onError: () => {},
          };
        },
      },
      callbacks: {
        onApprovalResolved: (r) => resolvedEvents.push(`${r.ticket_id}:${r.outcome}`),
        onSteeringExpired: (e) => expiredEvents.push(`${e.request_id}:${e.session_key}`),
      },
    });
    client.connect();

    // Verify OuterFrame handshake envelopes match GPTF v1 contract
    const msg1 = contractFixture.handshake_frames.msg1 as OuterFrame;
    const msg2 = contractFixture.handshake_frames.msg2 as OuterFrame;
    expect(msg1.v).toBe(1);
    expect(msg1.class).toBe("control");
    expect(msg1.seq).toBe(0);
    expect(msg2.v).toBe(1);
    expect(msg2.class).toBe("control");
    expect(msg2.seq).toBe(0);

    const events = contractFixture.events as unknown as Record<string, ControlPlaneEvent>;

    client.handleEvent(events.inbox_snapshot);
    expect(client.getState().cursor).toEqual({ after_epoch: 7, after_seq: 42 });
    expect(client.getState().sessions.get("agy:repo:1")?.harness).toBe("agy");
    expect(client.getState().openApprovals.has("tkt-101")).toBe(true);

    client.handleEvent(events.session_delta);
    expect(client.getState().cursor).toEqual({ after_epoch: 7, after_seq: 42 });
    expect(client.getState().sessions.has("claude:repo:1")).toBe(true);

    client.handleEvent(events.approval_created);
    expect(client.getState().cursor).toEqual({ after_epoch: 7, after_seq: 42 });
    expect(client.getState().openApprovals.has("tkt-102")).toBe(true);

    client.handleEvent(events.approval_resolved);
    expect(client.getState().openApprovals.has("tkt-102")).toBe(false);
    expect(resolvedEvents).toEqual(["tkt-102:not_applied"]);

    client.handleEvent(events.steering_confirm_resp);
    expect(client.getState().steering.get("steer-prev-1")?.status).toBe("queued");

    client.handleEvent(events.steering_expired);
    expect(client.getState().cursor).toEqual({ after_epoch: 7, after_seq: 42 });
    expect(client.getState().steering.get("steer-prev-1")?.status).toBe("expired");
    expect(expiredEvents).toEqual(["steer-prev-1:agy:repo:1"]);

    client.handleEvent(events.pty_output);
    client.handleEvent(events.revocation_list_update);
    client.handleEvent(events.ping);
    client.handleEvent(events.pong);

    client.handleEvent(events.cursor_gap);
    expect(client.getState().cursor).toEqual({ after_epoch: 8, after_seq: 120 });
    const parsedSent = sent.map((s) => JSON.parse(s) as Record<string, unknown>);
    expect(parsedSent).toContainEqual({
      type: "snapshot_resync_req",
      request_id: "resync_1",
    });
  });
});
