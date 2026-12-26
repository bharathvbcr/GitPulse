// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The phone's real client and relay transport against a simulated desktop and a
 * relay that drops, repeats, reorders, corrupts, stalls and hangs up, on a
 * virtual clock. The crypto is a stand-in that keeps the rules of the Rust
 * `TunnelSession`: bound to one epoch, frames numbered from 1, each number
 * accepted once, nothing past 100,000.
 */
import { describe, expect, it } from "vitest";
import {
  ControlPlaneClient,
  KEEPALIVE_INTERVAL_MS,
  LINK_DEAD_AFTER_MS,
  NotConnectedError,
} from "../src/client/ControlPlaneClient";
import {
  base64ToUtf8,
  createNoiseRelayTransport,
  REKEY_AFTER_FRAMES,
  utf8ToBase64,
  type RawCarrierSocketLike,
} from "../src/client/noiseRelayTransport";
import type { ApprovalTicket, OuterFrame, SignedApprovalDecision } from "../src/protocol/types";

/** Fault schedules to try. Raise it for a soak: `WAYLODE_STRESS_SEEDS=500 bun run test`. */
const SEEDS = Number(process.env.WAYLODE_STRESS_SEEDS ?? 8);

const HOST = "mac-1";
const PHONE = "phone-1";
const T0 = 1_700_000_000_000;

function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Lets every promise already settled run its handlers. */
const settle = () => new Promise<void>((resolve) => setImmediate(resolve));

class Clock {
  now = T0;
  private queue: Array<{ at: number; id: number; fn: () => void }> = [];
  private ids = 0;
  after(ms: number, fn: () => void): number {
    this.ids += 1;
    this.queue.push({ at: this.now + ms, id: this.ids, fn });
    return this.ids;
  }
  cancel(id: number): void {
    this.queue = this.queue.filter((t) => t.id !== id);
  }
  async run(ms: number): Promise<void> {
    const end = this.now + ms;
    await settle();
    for (;;) {
      let next: (typeof this.queue)[number] | undefined;
      for (const t of this.queue) {
        if (!next || t.at < next.at || (t.at === next.at && t.id < next.id)) next = t;
      }
      if (!next || next.at > end) break;
      const due = next;
      this.queue = this.queue.filter((t) => t !== due);
      this.now = Math.max(this.now, due.at);
      due.fn();
      await settle();
    }
    this.now = end;
  }
}

/** One direction of a tunnel session, as `TunnelSession` counts it. */
class Sealer {
  sent = 0;
  private readonly seen = new Set<number>();
  constructor(private readonly id: string) {}
  seal(text: string): string {
    this.sent += 1;
    if (this.sent > 100_000) throw new Error("RekeyRequired");
    const head = Buffer.alloc(8);
    head.writeBigUInt64BE(BigInt(this.sent));
    return Buffer.concat([head, Buffer.from(`${this.id}\n${text}`)]).toString("base64");
  }
  open(ct: string): string {
    const raw = Buffer.from(ct, "base64");
    const n = Number(raw.readBigUInt64BE(0));
    if (this.seen.has(n)) throw new Error("ReplayDetected");
    if (n > 100_000) throw new Error("RekeyRequired");
    const body = raw.subarray(8).toString("utf8");
    if (!body.startsWith(`${this.id}\n`)) throw new Error("Aead");
    this.seen.add(n);
    return body.slice(this.id.length + 1);
  }
}

interface Faults {
  drop: number;
  repeat: number;
  corrupt: number;
  hangUp: number;
  jitterMs: number;
  answers: boolean;
}
const CLEAN: Faults = { drop: 0, repeat: 0, corrupt: 0, hangUp: 0, jitterMs: 0, answers: true };

class World {
  readonly clock = new Clock();
  faults: Faults = { ...CLEAN };
  epoch = 1;
  outerSeq = 0;
  chunkSeq = 0;
  readonly open = new Map<string, ApprovalTicket>();
  readonly applied = new Map<string, string[]>();
  readonly input: string[] = [];
  readonly revocationMarks: number[] = [];
  revocationVersion = 3;
  links = 0;
  live: { socket: RawCarrierSocketLike; sealer: Sealer; opener: Sealer; epoch: number } | null = null;
  private tickets = 0;
  private sessions = 0;
  private readonly phoneSealers = new Map<string, { out: Sealer; in: Sealer }>();
  readonly client: ControlPlaneClient;

  constructor(readonly random: () => number) {
    const world = this;
    const transport = createNoiseRelayTransport({
      relayBaseUrl: "wss://relay.example",
      getDeviceId: () => PHONE,
      getPairedHost: () => ({ hostId: HOST, remoteCertJson: "{}" }),
      getHostEpoch: () => world.client.getState().hostEpoch,
      now: () => world.clock.now,
      fetchImpl: async () => ({
        ok: true,
        status: 200,
        json: async () => ({
          version: world.revocationVersion,
          issued_at: 1,
          expires_at: 2,
          revoked_device_ids: [],
          identity_sig_b64: "sig",
        }),
      }),
      createRawSocket: () => world.dial(),
      crypto: {
        async signRelayRequest() {
          return { "X-GitPulse-Device": PHONE, "X-GitPulse-Timestamp": "1", "X-GitPulse-Signature": "s" };
        },
        async tunnelInitiatorNew(params) {
          world.revocationMarks.push(params.min_revocation_version);
          world.sessions += 1;
          const id = `s${world.sessions}@${params.stream_id}`;
          world.phoneSealers.set(id, { out: new Sealer(`up:${id}`), in: new Sealer(`down:${id}`) });
          return { session_id: id, handshake_init_b64: utf8ToBase64(id) };
        },
        async tunnelHandshakeComplete(sessionId) {
          return { session_id: sessionId, handshake_hash_b64: "h" };
        },
        async tunnelEncrypt(sessionId, plaintextB64) {
          return world.phoneSealers.get(sessionId)!.out.seal(base64ToUtf8(plaintextB64));
        },
        async tunnelDecrypt(sessionId, ct) {
          return utf8ToBase64(world.phoneSealers.get(sessionId)!.in.open(ct));
        },
        async tunnelClose(sessionId) {
          world.phoneSealers.delete(sessionId);
        },
      },
    });
    this.client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.example",
      deviceId: PHONE,
      transport,
      now: () => this.clock.now,
      random,
      scheduleTimer: (fn, ms) => this.clock.after(ms, fn) as unknown as ReturnType<typeof setTimeout>,
      clearTimer: (id) => this.clock.cancel(id as unknown as number),
    });
  }

  get tunnelSessionsHeld(): number {
    return this.phoneSealers.size;
  }

  private dial(): RawCarrierSocketLike {
    this.links += 1;
    const socket: RawCarrierSocketLike = {
      send: (data) => this.clock.after(5, () => this.fromPhone(socket, data)),
      close: () => {
        if (this.live?.socket === socket) this.live = null;
      },
      onopen: null,
      onmessage: null,
      onclose: null,
      onerror: null,
    };
    this.clock.after(5, () => socket.onopen?.());
    return socket;
  }

  private fromPhone(socket: RawCarrierSocketLike, data: string): void {
    if (!this.faults.answers) return;
    const message = JSON.parse(data) as OuterFrame;
    if (message.class === "control" && message.seq === 0) {
      if (message.stream_id !== `${HOST}:${this.epoch}`) {
        // The host cannot read it. The relay knows the epoch it is on.
        this.relay(socket, {
          type: "cursor_gap",
          current_epoch: this.epoch,
          oldest_available_seq: 1,
          latest_seq: this.outerSeq,
        });
        return;
      }
      const id = base64ToUtf8(message.ciphertext_b64);
      this.live = {
        socket,
        sealer: new Sealer(`down:${id}`),
        opener: new Sealer(`up:${id}`),
        epoch: this.epoch,
      };
      this.relay(socket, {
        v: 1,
        frame_id: `${message.stream_id}:hs2`,
        stream_id: message.stream_id,
        seq: 0,
        from_device: HOST,
        to_devices: [PHONE],
        ttl_sec: 30,
        class: "control",
        ciphertext_b64: "m2",
      } satisfies OuterFrame);
      return;
    }
    if (this.live?.socket !== socket) return;
    if (this.random() < this.faults.drop) return;
    let event: Record<string, unknown>;
    try {
      event = JSON.parse(this.live.opener.open(message.ciphertext_b64)) as Record<string, unknown>;
    } catch {
      return;
    }
    this.handle(event);
  }

  private relay(socket: RawCarrierSocketLike, message: unknown): void {
    this.clock.after(5, () => socket.onmessage?.({ data: JSON.stringify(message) }));
  }

  private handle(event: Record<string, unknown>): void {
    switch (event.type) {
      case "snapshot_resync_req":
        this.push(this.snapshot());
        break;
      case "ping":
        this.push({ type: "pong", ts_ms: event.ts_ms });
        break;
      case "pty_input":
        this.input.push(base64ToUtf8(event.data_b64 as string));
        break;
      case "approval_decide": {
        const decision = event.decision as SignedApprovalDecision;
        const { ticket_id } = decision;
        if (!this.open.delete(ticket_id)) break;
        this.applied.set(ticket_id, [...(this.applied.get(ticket_id) ?? []), decision.decision]);
        this.push({
          type: "approval_resolved",
          resolved: { ticket_id, host_id: HOST, outcome: "applied", resolved_at: 1 },
        });
        break;
      }
    }
  }

  snapshot() {
    return {
      type: "inbox_snapshot",
      host_id: HOST,
      host_epoch: this.epoch,
      seq: this.outerSeq + 1,
      sessions: [],
      open_approvals: [...this.open.values()],
      generated_at_ms: this.clock.now,
    };
  }

  /** Host to phone, through whatever the relay is doing today. */
  push(event: Record<string, unknown>): void {
    this.outerSeq += 1;
    const live = this.live;
    if (!live) return;
    const pty = event.type === "pty_output";
    const outer = {
      v: 1,
      frame_id: `${HOST}:${this.epoch}:${this.outerSeq}`,
      stream_id: `${HOST}:${live.epoch}`,
      seq: this.outerSeq,
      from_device: HOST,
      to_devices: [PHONE],
      ttl_sec: 60,
      class: pty ? "pty" : "control",
      ciphertext_b64: live.sealer.seal(JSON.stringify(event)),
    };
    if (this.random() < this.faults.drop) return;
    if (this.random() < this.faults.corrupt) {
      outer.ciphertext_b64 = `${outer.ciphertext_b64.slice(0, 12)}${"A".repeat(64)}`;
    }
    const data = JSON.stringify(outer);
    const copies = this.random() < this.faults.repeat ? 2 : 1;
    for (let i = 0; i < copies; i += 1) {
      this.clock.after(5 + this.random() * this.faults.jitterMs, () => live.socket.onmessage?.({ data }));
    }
    if (this.random() < this.faults.hangUp) this.hangUp();
  }

  hangUp(code = 1006): void {
    const live = this.live;
    if (!live) return;
    this.live = null;
    live.socket.onclose?.({ code });
  }

  /** The desktop restarts: new epoch, new numbering, and no tunnel. */
  restart(tellPhone: boolean): void {
    this.epoch += 1;
    this.outerSeq = 0;
    if (tellPhone) this.hangUp();
    else this.live = null;
  }

  ask(): ApprovalTicket {
    this.tickets += 1;
    const ticket: ApprovalTicket = {
      ticket_id: `t${this.tickets}`,
      host_id: HOST,
      session_id: "s",
      dedup_key: `s:${this.tickets}`,
      harness: "claude",
      channel: "presence_gated_hook",
      tool_name: "Bash",
      tool_input: { command: "true" },
      cwd: "/r",
      input_sha256: "a".repeat(64),
      issued_at: Math.floor(this.clock.now / 1000),
      expires_at: Math.floor(this.clock.now / 1000) + 86_400,
    };
    this.open.set(ticket.ticket_id, ticket);
    this.push({ type: "approval_created", ticket });
    return ticket;
  }

  sign(ticket: ApprovalTicket, decision: SignedApprovalDecision["decision"]): SignedApprovalDecision {
    return {
      host_id: ticket.host_id,
      ticket_id: ticket.ticket_id,
      input_sha256: ticket.input_sha256,
      decision,
      nonce: `n-${ticket.ticket_id}`,
      issued_at: ticket.issued_at,
      expires_at: ticket.expires_at,
      device_id: PHONE,
      sig_p256_der_b64: "sig",
    };
  }

  phoneTickets(): string[] {
    return this.client.getState().openTickets.map((t) => t.ticket_id).sort();
  }
}

/** Two keepalive rounds and a full backoff: long enough for any one fault to be noticed. */
const RECOVERY_MS = 2 * (LINK_DEAD_AFTER_MS + KEEPALIVE_INTERVAL_MS) + 30_000;

describe("desktop and phone over a hostile relay", () => {
  it.each(Array.from({ length: SEEDS }, (_, i) => i + 1))(
    "agree once the faults stop, with every decision used at most once (seed %i)",
    async (seed) => {
      const random = rng(seed);
      const world = new World(random);
      const { client, clock } = world;
      const decided = new Map<string, string>();
      client.connect();
      await clock.run(2_000);
      expect(client.getState().connectionState).toBe("connected");

      world.faults = { drop: 0.1, repeat: 0.1, corrupt: 0.05, hangUp: 0.03, jitterMs: 40, answers: true };
      for (let step = 0; step < 400; step += 1) {
        const roll = random();
        if (roll < 0.35) {
          world.ask();
        } else if (roll < 0.65) {
          const ticket = client.getState().openTickets.find((t) => !decided.has(t.ticket_id));
          if (ticket) {
            const kind = random() < 0.5 ? "allow_once" : "deny";
            decided.set(ticket.ticket_id, kind);
            client.submitApprovalDecision(world.sign(ticket, kind));
          }
        } else if (roll < 0.7) {
          // Answered at the desktop.
          const id = world.open.keys().next().value;
          if (id && world.open.delete(id)) {
            world.push({
              type: "approval_resolved",
              resolved: { ticket_id: id, host_id: HOST, outcome: "cancelled", resolved_at: 1 },
            });
          }
        } else if (roll < 0.72) {
          world.restart(random() < 0.5);
        } else if (roll < 0.74) {
          client.disconnect();
          client.connect();
        } else if (roll < 0.75) {
          // The desktop sleeps for up to a minute.
          world.faults.answers = false;
          clock.after(random() * 60_000, () => {
            world.faults.answers = true;
          });
        }
        await clock.run(random() * 1_500);
      }

      world.faults = { ...CLEAN };
      await clock.run(RECOVERY_MS);

      const state = client.getState();
      expect(state.connectionState).toBe("connected");
      expect(state.hostEpoch).toBe(world.epoch);
      expect(state.resyncing).toBe(false);
      expect(world.phoneTickets()).toEqual([...world.open.keys()].sort());
      // Nothing is still waiting to be delivered, and nothing was used twice or altered.
      expect(state.undeliveredDecisions).toEqual([]);
      for (const [ticketId, used] of world.applied) {
        expect(used).toEqual([decided.get(ticketId)]);
      }
      expect(world.applied.size).toBeGreaterThan(5);
      // No tunnel left behind by all those reconnects.
      expect(world.links).toBeGreaterThan(5);
      expect(world.tunnelSessionsHeld).toBe(1);
      expect(state.banners.some((b) => b.kind === "protocol_error")).toBe(false);
    },
    60_000,
  );

  it("sends a decision again when the relay dropped it on a link that stayed up", async () => {
    const world = new World(rng(1));
    world.client.connect();
    await world.clock.run(1_000);
    const ticket = world.ask();
    await world.clock.run(100);
    world.faults.drop = 1;
    expect(world.client.submitApprovalDecision(world.sign(ticket, "deny"))).toBe("sent");
    await world.clock.run(100);
    world.faults.drop = 0;
    const before = world.links;
    await world.clock.run(2 * KEEPALIVE_INTERVAL_MS + 1_000);
    expect(world.links).toBe(before);
    expect([...world.applied]).toEqual([[ticket.ticket_id, ["deny"]]]);
    expect(world.client.getState().undeliveredDecisions).toEqual([]);
  });

  it("notices one silently dropped event from the next frame's number", async () => {
    const world = new World(rng(1));
    world.client.connect();
    await world.clock.run(1_000);
    world.faults.drop = 1;
    world.ask();
    await world.clock.run(100);
    world.faults.drop = 0;
    expect(world.phoneTickets()).toEqual([]);
    // Not even another event is needed: the next ping's answer gives it away.
    await world.clock.run(KEEPALIVE_INTERVAL_MS + 1_000);
    expect(world.phoneTickets()).toEqual(["t1"]);
  });

  it("asks again when a request overtakes the snapshot that was taken before it", async () => {
    const world = new World(rng(1));
    world.client.connect();
    await world.clock.run(1_000);
    const { live, clock } = world;
    // The host answers a resync, and then a request opens; the relay swaps the two.
    world.client.requestInboxSnapshot();
    const send = live!.socket.onmessage!;
    const caught: Array<{ data: string }> = [];
    live!.socket.onmessage = (m) => void caught.push(m);
    await clock.run(10);
    world.ask();
    await clock.run(10);
    live!.socket.onmessage = send;
    expect(caught).toHaveLength(2);
    send(caught[1]!);
    send(caught[0]!);
    await clock.run(1_000);
    expect(world.phoneTickets()).toEqual(["t1"]);
  });

  it("does not ask for a snapshot because a frame arrived twice", async () => {
    const world = new World(rng(1));
    world.client.connect();
    await world.clock.run(1_000);
    world.faults.repeat = 1;
    let resyncs = 0;
    world.client.subscribe((s) => {
      if (s.resyncing) resyncs += 1;
    });
    for (let i = 0; i < 50; i += 1) world.ask();
    await world.clock.run(1_000);
    expect(world.phoneTickets()).toHaveLength(50);
    expect(resyncs).toBe(0);
  });

  it("follows a desktop that restarted without the phone's socket noticing", async () => {
    const world = new World(rng(2));
    world.client.connect();
    await world.clock.run(1_000);
    world.restart(false);
    world.ask();
    await world.clock.run(RECOVERY_MS);
    expect(world.client.getState().hostEpoch).toBe(2);
    expect(world.phoneTickets()).toEqual(["t1"]);
  });

  it("gives up on a desktop that is asleep, backs off, and comes back with it", async () => {
    const world = new World(rng(3));
    world.faults.answers = false;
    world.client.connect();
    await world.clock.run(10 * 60_000);
    expect(world.client.getState().connectionState).not.toBe("connected");
    // About one attempt per 20 s timeout and backoff of up to 15 s: no storm.
    expect(world.links).toBeGreaterThan(10);
    expect(world.links).toBeLessThan(40);
    world.faults.answers = true;
    await world.clock.run(60_000);
    expect(world.client.getState().connectionState).toBe("connected");
    expect(world.tunnelSessionsHeld).toBe(1);
  });

  it("replaces the tunnel before Rust's frame limit, in the middle of a flood of output", async () => {
    const world = new World(rng(4));
    world.client.connect();
    await world.clock.run(1_000);
    let received = 0;
    world.client.subscribePtyOutput(() => {
      received += 1;
    });
    // Start close to the limit: the count is what matters, not how it got there.
    world.live!.sealer.sent = REKEY_AFTER_FRAMES - 500;
    const before = world.links;
    for (let i = 0; i < 1_000; i += 1) {
      world.chunkSeq += 1;
      world.push({ type: "pty_output", session_key: "s", chunk_seq: world.chunkSeq, data_b64: "aGk=" });
    }
    await world.clock.run(30_000);
    expect(received).toBeGreaterThanOrEqual(499);
    expect(world.links).toBe(before + 1);
    expect(world.live!.sealer.sent).toBeLessThan(1_000);
    world.ask();
    await world.clock.run(1_000);
    expect(world.phoneTickets()).toEqual(["t1"]);
  });

  it("holds a decision made offline and sends it only if the request is still open", async () => {
    const world = new World(rng(5));
    const { client, clock } = world;
    client.connect();
    await clock.run(1_000);
    const stays = world.ask();
    const closes = world.ask();
    await clock.run(100);
    client.disconnect();
    expect(client.submitApprovalDecision(world.sign(stays, "allow_once"))).toBe("held");
    expect(client.submitApprovalDecision(world.sign(closes, "allow_once"))).toBe("held");
    world.open.delete(closes.ticket_id);
    client.connect();
    await clock.run(2_000);
    expect([...world.applied]).toEqual([[stays.ticket_id, ["allow_once"]]]);
    expect(client.getState().undeliveredDecisions).toEqual([]);
    expect(
      client.getState().banners.find((b) => b.ticket_id === closes.ticket_id && b.kind === "decision_unsent")
        ?.message,
    ).toContain("was not used");
  });

  it("never holds or replays a keystroke", async () => {
    const world = new World(rng(6));
    const { client, clock } = world;
    client.connect();
    await clock.run(1_000);
    // A desktop clock ten minutes ahead must not lock a step-up made after the grant arrived.
    world.push({
      type: "pty_consent_granted",
      grant: {
        consent_grant_id: "g1",
        session_key: "s",
        host_id: HOST,
        device_id: PHONE,
        scope: "pty.input",
        granted_at_ms: clock.now + 600_000,
        expires_at_ms: clock.now + 1_200_000,
      },
    });
    await clock.run(100);
    client.sendPtyInput("s", utf8ToBase64("a"), clock.now);
    await clock.run(100);
    expect(world.input).toEqual(["a"]);
    // A step-up from before the grant arrived does not count.
    expect(() => client.sendPtyInput("s", utf8ToBase64("b"), clock.now - 60_000)).toThrow();
    client.disconnect();
    expect(() => client.sendPtyInput("s", utf8ToBase64("c"), clock.now)).toThrow(NotConnectedError);
    client.connect();
    await clock.run(5_000);
    expect(world.input).toEqual(["a"]);
  });

  it("says a steering message is unknown, not delivered, when the link drops", async () => {
    const world = new World(rng(7));
    world.client.connect();
    await world.clock.run(1_000);
    const outcome = world.client
      .previewSteering({ request_id: "r", session_key: "s", text: "hi" })
      .then(
        () => "answered",
        (e: Error) => e.message,
      );
    world.hangUp();
    await world.clock.run(100);
    expect(await outcome).toMatch(/connection to the host was lost/);
  });

  it("asks native code to refuse a revocation list older than one it verified", async () => {
    const world = new World(rng(8));
    world.client.connect();
    await world.clock.run(1_000);
    world.revocationVersion = 1;
    world.hangUp();
    await world.clock.run(30_000);
    world.hangUp();
    await world.clock.run(30_000);
    // The first contact dials twice: once to learn the desktop's epoch.
    expect(world.revocationMarks).toEqual([0, 3, 3, 3]);
  });

  it("stops for good, and forgets the host's data, once revoked", async () => {
    const world = new World(rng(9));
    world.client.connect();
    await world.clock.run(1_000);
    world.ask();
    await world.clock.run(100);
    const before = world.links;
    world.hangUp(4003);
    await world.clock.run(10 * 60_000);
    world.client.connect();
    await world.clock.run(1_000);
    expect(world.client.getState().connectionState).toBe("revoked");
    expect(world.phoneTickets()).toEqual([]);
    expect(world.links).toBe(before);
    expect(world.tunnelSessionsHeld).toBe(0);
  });
});
