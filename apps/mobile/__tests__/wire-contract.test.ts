// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  deriveCapabilityBadges,
  type ControlPlaneEvent,
  type OuterFrame,
} from "../src/protocol/types";

const CONTRACT_PATH = path.resolve(
  __dirname,
  "../../../src-tauri/crates/waylode-protocol/tests/fixtures/wire_contract_v1.json",
);
const contractFixture = JSON.parse(fs.readFileSync(CONTRACT_PATH, "utf8")) as {
  handshake_frames: Record<string, OuterFrame>;
  events: Record<string, ControlPlaneEvent>;
};

describe("Cross-language wire contract (apps/mobile <-> waylode-protocol)", () => {
  it("handles every canonical ControlPlaneEvent serialized by waylode-protocol with zero errors and monotonic cursors", () => {
    const sent: Array<Record<string, unknown>> = [];
    const ptyChunks: Array<{ sessionKey: string; dataB64: string }> = [];
    let socket: EncryptedTunnelSocket | null = null;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      now: () => 1_700_000_000_000,
      transport: {
        protocol: "noise_ik_gptf_v1",
        async fetchJson<T>() {
          return { ok: true } as T;
        },
        connectEncrypted() {
          socket = {
            sendEncryptedEvent: (payload) => sent.push(payload),
            close: () => {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          return socket;
        },
      },
    });

    client.subscribePtyOutput((sessionKey, dataB64) => {
      ptyChunks.push({ sessionKey, dataB64 });
    });

    client.connect();
    socket!.onopen?.();
    sent.length = 0;

    const { events } = contractFixture;

    // 1. inbox_snapshot (open_approvals, no probe_gaps)
    client.applyEvent(events.inbox_snapshot!);
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(42);
    expect(client.getState().probeGaps).toEqual([]);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toEqual(["tkt-101"]);

    const agySession = client.getState().sessions.find((s) => s.harness === "agy");
    expect(agySession).toBeDefined();
    // wire.rs omits empty lists; the UI reads them unconditionally
    expect(events.inbox_snapshot).not.toHaveProperty("sessions.0.active_subagents");
    expect(agySession!.active_subagents).toEqual([]);
    expect(agySession!.pending_approval_ids).toEqual([]);
    const agyBadges = deriveCapabilityBadges(agySession!);
    expect(agyBadges[0]?.label).toBe("Ungated / Native Only");
    expect(agyBadges[0]?.detail).toContain("Antigravity tool calls are NOT gated remotely");

    // 2. session_delta, approval_created, steering_expired preserve cursor
    client.applyEvent(events.session_delta!);
    const claudeSession = client
      .getState()
      .sessions.find((s) => s.session_key === "claude:repo:1");
    expect(claudeSession?.active_subagents).toEqual([]);
    expect(claudeSession?.pending_approval_ids).toEqual(["tkt-101"]);
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(42);

    client.applyEvent(events.approval_created!);
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(42);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).toContain("tkt-102");

    // 3. approval_resolved (nested resolved)
    client.applyEvent(events.approval_resolved!);
    expect(client.getState().openTickets.map((t) => t.ticket_id)).not.toContain("tkt-102");
    expect(client.getState().banners[0]?.kind).toBe("not_applied");
    expect(client.getState().banners[0]?.ticket_id).toBe("tkt-102");

    // 4. steering_expired
    client.applyEvent(events.steering_expired!);
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(42);
    expect(client.getState().banners[0]?.kind).toBe("steering_expired");

    // 5. pty_output (data_b64)
    client.applyEvent(events.pty_output!);
    expect(ptyChunks).toEqual([{ sessionKey: "agy:repo:1", dataB64: "aGVsbG8gcHR5Cg==" }]);

    // 6. revocation_list_update (list) for another device keeps connection alive
    client.applyEvent(events.revocation_list_update!);
    expect(client.getState().connectionState).toBe("connected");

    // 7. Verified OuterFrame advances cursor monotonically
    client.advanceCursor(7, 45);
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(45);
    client.advanceCursor(7, 40); // regression ignored
    expect(client.getState().lastSeq).toBe(45);

    // 8. cursor_gap emits canonical snapshot_resync_req with request_id
    client.applyEvent(events.cursor_gap!);
    expect(sent).toContainEqual({
      type: "snapshot_resync_req",
      request_id: expect.any(String),
    });
  });

  it("emits outbound snapshot_resync_req, steering_confirm_req, and pty_input matching wire_contract_v1.json schema", async () => {
    const sent: Array<Record<string, unknown>> = [];
    let socket: EncryptedTunnelSocket | null = null;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      now: () => 1_700_000_000_000,
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted() {
          socket = {
            sendEncryptedEvent: (payload) => sent.push(payload),
            close: () => {},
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
    socket!.onopen?.();

    const expectedResyncKeys = Object.keys(contractFixture.events.snapshot_resync_req!).sort();
    expect(Object.keys(sent[0]!).sort()).toEqual(expectedResyncKeys);

    const canonicalConfirm = contractFixture.events.steering_confirm_req as Extract<
      ControlPlaneEvent,
      { type: "steering_confirm_req" }
    >;
    await client.confirmSteering(canonicalConfirm.req);
    expect(sent).toContainEqual(canonicalConfirm);

    const canonicalPtyInput = contractFixture.events.pty_input as Extract<
      ControlPlaneEvent,
      { type: "pty_input" }
    >;
    client.setPtyGrant({
      session_key: canonicalPtyInput.session_key,
      host_id: "host-mac-1",
      device_id: "ios-dev-1",
      scope: "pty.input",
      granted_at_ms: 1_699_999_990_000,
      expires_at_ms: 1_700_000_060_000,
      audit_id: canonicalPtyInput.consent_grant_id,
    });
    client.sendPtyInput(
      canonicalPtyInput.session_key,
      canonicalPtyInput.data_b64,
      1_699_999_995_000,
    );
    expect(sent).toContainEqual(canonicalPtyInput);
  });
});
