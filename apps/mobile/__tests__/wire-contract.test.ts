import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  deriveCapabilityBadges,
  type OuterFrame,
  type SessionSnapshot,
} from "../src/protocol/types";

const CONTRACT_PATH = path.resolve(
  __dirname,
  "../../../src-tauri/crates/waylode-protocol/tests/fixtures/wire_contract_v1.json",
);
const contractFixture = JSON.parse(fs.readFileSync(CONTRACT_PATH, "utf8")) as {
  handshake_frames: Record<string, OuterFrame>;
  events: Record<string, Record<string, unknown>>;
};

function createConnectedClient() {
  const sent: Array<Record<string, unknown>> = [];
  let socket: EncryptedTunnelSocket | null = null;
  const client = new ControlPlaneClient({
    relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
    deviceId: "ios-dev-1",
    now: () => 1_700_000_000_000,
    random: () => 0.5,
    scheduleTimer: () => 0 as unknown as ReturnType<typeof setTimeout>,
    clearTimer: () => {},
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
  return { client, sent, getSocket: () => socket! };
}

describe("Cross-language wire contract (apps/mobile <-> waylode-protocol)", () => {
  it("labels the canonical 'agy' session from wire_contract_v1.json as Ungated / Native Only", () => {
    const snapshot = contractFixture.events.inbox_snapshot as { sessions: SessionSnapshot[] };
    const agySession = snapshot.sessions.find((s) => s.harness === "agy");
    expect(agySession).toBeDefined();
    const badges = deriveCapabilityBadges(agySession!);
    expect(badges[0]?.label).toBe("Ungated / Native Only");
    expect(badges[0]?.detail).toContain("Antigravity tool calls are NOT gated remotely");
  });

  it("advances the resume cursor monotonically from verified OuterFrame headers", () => {
    const { client, getSocket } = createConnectedClient();
    const ping = JSON.stringify(contractFixture.events.ping);
    const meta = (seq: number, hostEpoch = 7) => ({
      hostEpoch,
      seq,
      streamId: `host-mac-1:${hostEpoch}`,
      fromDevice: "host-mac-1",
    });

    getSocket().onmessage?.({ data: ping, outerFrame: meta(45) });
    expect(client.getState().hostEpoch).toBe(7);
    expect(client.getState().lastSeq).toBe(45);

    // A lower seq on the same epoch never moves the cursor backwards.
    getSocket().onmessage?.({ data: ping, outerFrame: meta(40) });
    expect(client.getState().lastSeq).toBe(45);

    // Frames without verified header metadata leave the cursor untouched.
    getSocket().onmessage?.({ data: ping });
    expect(client.getState().lastSeq).toBe(45);

    // A newer host epoch resets the sequence to that frame's seq.
    getSocket().onmessage?.({ data: ping, outerFrame: meta(3, 8) });
    expect(client.getState().hostEpoch).toBe(8);
    expect(client.getState().lastSeq).toBe(3);
  });
});
