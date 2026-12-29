// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  computeReconnectDelayMs as coreComputeReconnectDelayMs,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  WS_CLOSE_REVOKED,
} from "@waylode/core/client";
import { decodeControlPlaneEvent } from "@waylode/core/protocol/decode";
import {
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type ApprovalTicket,
  type BannerAlert,
  type ControlPlaneEvent,
  type MaviThreadSummary,
  type MaviWireEntry,
  type PairedDeviceInfo,
  type ProbeGap,
  type PtyConsentGrant,
  type SessionSnapshot,
  type SignedApprovalDecision,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
} from "../protocol/types";
import { assertSecureRelayUrl, TunnelFrameLostError } from "./noiseRelayTransport";

export { RECONNECT_MIN_MS, RECONNECT_MAX_MS };
export const RELAY_CLOSE_REVOKED_OR_DOWNGRADED = WS_CLOSE_REVOKED;

/** From opening the socket to a finished Noise handshake. */
export const CONNECT_TIMEOUT_MS = 20_000;
/** How often a connected tunnel is checked and pinged. */
export const KEEPALIVE_INTERVAL_MS = 20_000;
/** Nothing at all from the host for this long means the link is dead, not quiet. */
export const LINK_DEAD_AFTER_MS = 50_000;
/** How long the host has to answer a steering request. */
export const STEERING_REPLY_TIMEOUT_MS = 20_000;
/** Transcript entries kept per Mavi thread; older ones stay on the desktop. */
export const MAX_MAVI_ENTRIES_KEPT = 2_000;
/** Far more than the host's own cap on a diff needs. */
export const MAX_MAVI_DIFF_CHUNKS = 64;
const MAX_MAVI_REPLAY_PAGES = 64;
/** Mavi state of a phone that has heard nothing about chats, or may not. */
const NO_MAVI = { maviThreads: [], maviTranscripts: {}, maviCursors: {} } as const;

type ReplyKind =
  | "preview"
  | "confirm"
  | "mavi_list"
  | "mavi_start"
  | "mavi_events"
  | "mavi_send"
  | "mavi_interrupt"
  | "mavi_answer"
  | "mavi_file_diff";
/** Requests that may have taken effect although no answer came back. */
const ACTING_REPLIES: ReadonlySet<string> = new Set([
  "confirm",
  "mavi_start",
  "mavi_send",
  "mavi_interrupt",
  "mavi_answer",
]);
/** Close code for a tunnel this client gives up on (the app range, 4000 to 4999). */
const CLOSE_LINK_LOST = 4000;

export type ConnectionState =
  | "disconnected"
  | "connecting"
  | "handshaking"
  | "connected"
  | "revoked";

/**
 * Thrown when a steering message or PTY input is handed over while the encrypted tunnel is not
 * open, or an approval decision once this device is revoked, so the caller never reports a frame
 * as sent when it was not. An approval decision made while merely offline is held instead.
 * `message` is written for the UI and can be shown as is.
 */
export class NotConnectedError extends Error {
  readonly connectionState: ConnectionState;

  constructor(connectionState: ConnectionState, what: string) {
    super(
      connectionState === "revoked"
        ? `Couldn't send ${what}: this device no longer has remote access. Nothing was sent.`
        : `Couldn't send ${what}: not connected to the relay. Nothing was sent; try again once connected.`,
    );
    this.name = "NotConnectedError";
    this.connectionState = connectionState;
  }
}

export interface ControlPlaneState {
  readonly connectionState: ConnectionState;
  /** The host this state came from; `null` until its first snapshot. */
  readonly hostId: string | null;
  readonly hostEpoch: number;
  readonly lastSeq: number;
  readonly resyncing: boolean;
  readonly sessions: readonly SessionSnapshot[];
  readonly openTickets: readonly ApprovalTicket[];
  readonly probeGaps: readonly ProbeGap[];
  readonly ptyGrants: Readonly<Record<string, PtyConsentGrant>>;
  /** When this phone first saw each grant, by `consent_grant_id`, on its own clock. */
  readonly ptyGrantSeenAtMs: Readonly<Record<string, number>>;
  readonly pairedDevices: readonly PairedDeviceInfo[];
  readonly banners: readonly BannerAlert[];
  /** Tickets with a signed decision the host has not settled yet. */
  readonly undeliveredDecisions: readonly string[];
  /** Whether the host's last snapshot said a phone may use Mavi chat. */
  readonly maviChatEnabled: boolean;
  /** Mavi chat threads known on the host, sorted newest-first. */
  readonly maviThreads: readonly MaviThreadSummary[];
  /** Monotonic per-thread Mavi transcript entries keyed by thread id. */
  readonly maviTranscripts: Readonly<Record<string, readonly MaviWireEntry[]>>;
  /** Last observed monotonic sequence number per Mavi thread for reconnect replay. */
  readonly maviCursors: Readonly<Record<string, number>>;
}

export interface MaviStartParams {
  readonly repo_path: string;
  readonly mode: string;
  readonly backend?: string;
  readonly model?: string;
  readonly resume?: string;
  readonly thread_key?: string;
  readonly acknowledged?: boolean;
}

export interface MaviFileDiffResult {
  readonly path: string;
  readonly patch: string;
  readonly truncated: boolean;
}

export interface PtyOutputChunk {
  readonly sessionKey: string;
  readonly dataB64: string;
  /** True when output before this chunk was lost: the stream has a hole here. */
  readonly gap: boolean;
}

export interface EncryptedTunnelSocket {
  sendEncryptedEvent(payload: Record<string, unknown>): void;
  close(code?: number, reason?: string): void;
  onopen: (() => void) | null;
  /**
   * `seq` is the outer frame's number and `hostEpoch` the epoch it counts in, when the message had
   * them. The transport has checked that epoch against the one its handshake is bound to.
   */
  onmessage: ((event: { data: string; seq?: number; hostEpoch?: number }) => void) | null;
  onclose: ((event: { code: number; reason?: string }) => void) | null;
  onerror: ((event: unknown) => void) | null;
}

export interface ControlPlaneTransport {
  readonly protocol: "noise_ik_gptf_v1";
  connectEncrypted(requestUri: string): EncryptedTunnelSocket;
  fetchJson?<TResponse>(
    method: "GET" | "POST" | "PUT" | "DELETE",
    path: string,
    body?: unknown,
    headers?: Record<string, string>,
  ): Promise<TResponse>;
  previewSteering?(req: SteeringPreviewReq): Promise<SteeringPreviewResp>;
  confirmSteering?(req: SteeringConfirmReq): Promise<SteeringConfirmResp>;
  revokeDevice?(deviceId: string): Promise<void>;
}

export interface ControlPlaneClientOptions {
  readonly relayWsBaseUrl: string;
  readonly deviceId: string;
  readonly transport: ControlPlaneTransport;
  readonly now?: () => number;
  readonly random?: () => number;
  readonly scheduleTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  readonly clearTimer?: (id: ReturnType<typeof setTimeout>) => void;
}

/**
 * Bounded exponential jittered reconnect delay (`250ms..15s`, Opus Relay spec),
 * delegated to `@waylode/core/client`.
 */
export function computeReconnectDelayMs(
  attempt: number,
  randomFn: () => number = Math.random,
): number {
  return coreComputeReconnectDelayMs(attempt, randomFn());
}

/**
 * Opus P0-7 guard: PTY input is RCE and MUST remain strictly read-only unless:
 * 1. An unexpired Desktop-granted `PtyConsentGrant` matches `(sessionKey, deviceId)` with scope `pty.input`.
 * 2. Local hardware biometric step-up succeeded AFTER the grant was issued and before expiry.
 *
 * "After" is judged on one clock: the step-up is timed by the phone and
 * `granted_at_ms` by the desktop, so pass `grantSeenAtMs`, the phone's own time
 * for the grant, wherever it is known. The desktop still enforces the expiry.
 */
export function isPtyInputUnlocked(params: {
  grant: PtyConsentGrant | undefined;
  sessionKey: string;
  deviceId: string;
  biometricAttestedAtMs: number | null;
  grantSeenAtMs?: number;
  nowMs?: number;
}): boolean {
  const now = params.nowMs ?? Date.now();
  const { grant, sessionKey, deviceId, biometricAttestedAtMs } = params;
  if (!grant) return false;
  if (grant.scope !== "pty.input") return false;
  if (grant.session_key !== sessionKey) return false;
  if (grant.device_id !== deviceId) return false;
  if (now >= grant.expires_at_ms) return false;
  if (biometricAttestedAtMs === null) return false;
  if (biometricAttestedAtMs < (params.grantSeenAtMs ?? grant.granted_at_ms)) return false;
  return true;
}

interface PendingReply {
  readonly promise: Promise<unknown>;
  readonly resolve: (value: unknown) => void;
  readonly reject: (reason: Error) => void;
  readonly timer: ReturnType<typeof setTimeout>;
}

interface HeldDecision {
  readonly decision: SignedApprovalDecision;
  /** The tunnel it was last sent on, or 0. */
  sentOn: number;
  sentAtMs: number;
}

const INITIAL_STATE: ControlPlaneState = {
  connectionState: "disconnected",
  hostId: null,
  hostEpoch: 0,
  lastSeq: 0,
  resyncing: false,
  sessions: [],
  openTickets: [],
  probeGaps: [],
  ptyGrants: {},
  ptyGrantSeenAtMs: {},
  pairedDevices: [],
  banners: [],
  undeliveredDecisions: [],
  maviChatEnabled: false,
  ...NO_MAVI,
};

/**
 * Mobile control-plane state machine. Event shapes are `wire.rs`'s, through
 * `@waylode/core`.
 *
 * - One tunnel at a time. A tunnel this client let go of can no longer change
 *   its state, however late its events arrive.
 * - The host is the source of truth. Every connect asks for a full
 *   `inbox_snapshot`, and a snapshot replaces what the phone remembered.
 * - Nothing a person decided is dropped in silence. A signed decision is held
 *   until the host settles its ticket, and sent again, after a reconnect or
 *   when no answer came, only while a fresh snapshot still lists that ticket. Terminal input is never
 *   held: a keystroke typed at one screen must not land on a later one.
 * - "Delivered" is only said when the host said it.
 * - Zero reconnects after relay close `4003` or this device's revocation.
 */
export class ControlPlaneClient {
  private state: ControlPlaneState = INITIAL_STATE;

  private tunnel: EncryptedTunnelSocket | null = null;
  /** Counts tunnels; 0 is "none yet". */
  private tunnelId = 0;
  /** The epoch the current tunnel's handshake is bound to. */
  private tunnelEpoch = 0;
  private listeners = new Set<(state: ControlPlaneState) => void>();
  private ptyOutputListeners = new Set<(chunk: PtyOutputChunk) => void>();
  private ptyChunkSeq = new Map<string, number>();
  private pendingReplies = new Map<string, PendingReply>();
  private heldDecisions = new Map<string, HeldDecision>();
  private reconnectAttempt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private linkTimer: ReturnType<typeof setTimeout> | null = null;
  private lastInboundMs = 0;
  /** Events were lost while waiting for a snapshot, so another must follow it. */
  private resyncAgain = false;
  private closedByUser = false;
  private bannerCounter = 0;
  private requestCounter = 0;
  /** The epoch the Mavi state belongs to: a restarted host reuses numbers. */
  private maviEpoch = 0;
  /** Per Mavi thread, the last entry a replay answer reached without a hole. */
  private maviConfirmed = new Map<string, number>();
  private maviReplays = new Map<string, Promise<MaviWireEntry[]>>();
  /** Frames were lost: live entries move no cursor until a replay has run. */
  private maviHole = false;

  private readonly now: () => number;
  private readonly random: () => number;
  private readonly scheduleTimer: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  private readonly clearTimer: (id: ReturnType<typeof setTimeout>) => void;

  constructor(private readonly options: ControlPlaneClientOptions) {
    assertSecureRelayUrl(options.relayWsBaseUrl);
    if (
      !options.transport ||
      options.transport.protocol !== "noise_ik_gptf_v1" ||
      typeof options.transport.connectEncrypted !== "function"
    ) {
      throw new Error(
        "SECURITY VIOLATION: ControlPlaneClient requires a fail-closed Noise IK E2EE transport (noise_ik_gptf_v1). Plaintext WebSocket transports are forbidden.",
      );
    }
    this.now = options.now ?? (() => Date.now());
    this.random = options.random ?? (() => Math.random());
    this.scheduleTimer = options.scheduleTimer ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer = options.clearTimer ?? ((id) => clearTimeout(id));
  }

  getState(): ControlPlaneState {
    return this.state;
  }

  subscribe(listener: (state: ControlPlaneState) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  subscribePtyOutput(listener: (chunk: PtyOutputChunk) => void): () => void {
    this.ptyOutputListeners.add(listener);
    return () => {
      this.ptyOutputListeners.delete(listener);
    };
  }

  /** Opens the tunnel. Does nothing while one is open or opening. */
  connect(): void {
    if (this.state.connectionState === "revoked" || this.tunnel) {
      return;
    }
    const parsed = assertSecureRelayUrl(this.options.relayWsBaseUrl);
    this.closedByUser = false;
    this.clearReconnectTimer();

    const basePath = parsed.pathname && parsed.pathname !== "/" ? parsed.pathname : "/v1/tunnel/ws";
    const existingQuery = parsed.search ? parsed.search.slice(1) : "";
    const queryPrefix = existingQuery ? `${existingQuery}&` : "";
    const requestUri = `${basePath}?${queryPrefix}role=client&after_epoch=${this.state.hostEpoch}&after_seq=${this.state.lastSeq}`;

    this.tunnelEpoch = this.state.hostEpoch;
    this.setState({ connectionState: "connecting" });
    const socket = this.options.transport.connectEncrypted(requestUri);
    this.tunnel = socket;
    this.tunnelId += 1;
    this.ptyChunkSeq.clear();
    this.resyncAgain = false;
    this.armLinkTimer(CONNECT_TIMEOUT_MS, () => {
      this.loseLink("The host did not finish connecting in time.");
    });

    socket.onopen = () => {
      if (this.tunnel !== socket) return;
      this.lastInboundMs = this.now();
      // Until the snapshot arrives, what is listed is from before.
      this.setState({ connectionState: "connected", resyncing: true });
      this.armKeepalive();
      // Opus R6: Host is source of truth; request full inbox_snapshot on connect/reconnect.
      this.requestInboxSnapshot();
    };

    socket.onmessage = (event) => {
      if (this.tunnel !== socket) return;
      // Only an encrypted frame has a number, and only the host can send one:
      // the relay's own messages do not show that the host is there.
      if (event.seq !== undefined) this.lastInboundMs = this.now();
      if (event.hostEpoch !== undefined) this.adoptEpoch(event.hostEpoch);
      this.handleRawMessage(event.data, event.seq);
    };

    socket.onclose = (event) => {
      if (this.tunnel !== socket) return;
      if (event.code === RELAY_CLOSE_REVOKED_OR_DOWNGRADED) {
        this.handleRevocationOrDowngrade(
          event.reason || "Device revoked or remote_control entitlement downgraded (close 4003).",
        );
        return;
      }
      this.tunnel = null;
      this.afterLinkEnded(true);
    };

    socket.onerror = (error) => {
      if (this.tunnel !== socket) return;
      // A frame that did not decrypt is a hole in the event stream. Anything
      // else either closes the socket (onclose handles it) or was refused.
      if (!(error instanceof TunnelFrameLostError)) return;
      // What was lost may have been chat entries, and later ones may already
      // have moved a cursor past them. The next replay starts before the hole.
      this.maviHole = true;
      this.setState({ maviCursors: Object.fromEntries(this.maviConfirmed) });
      if (this.state.resyncing) {
        // The snapshot on its way may be older than what was lost, or may
        // itself be what is late, so it cannot be the last word.
        this.resyncAgain = true;
      } else {
        this.requestInboxSnapshot();
      }
    };
  }

  disconnect(): void {
    this.closedByUser = true;
    const socket = this.tunnel;
    this.tunnel = null;
    this.afterLinkEnded(false);
    socket?.close(1000, "client_disconnect");
  }

  /** Asks for a fresh snapshot. Returns false when there is no open tunnel to ask on. */
  requestInboxSnapshot(): boolean {
    if (!this.isOpen()) return false;
    this.setState({ resyncing: true });
    this.requestCounter += 1;
    this.sendControlFrame({
      type: "snapshot_resync_req",
      request_id: `resync-${this.tunnelId}-${this.requestCounter}`,
    });
    return true;
  }

  /**
   * Takes a hardware-signed P-256 decision for delivery and says whether it was
   * sent now or is held for the next connection. Enforces Opus P0-4 first.
   */
  submitApprovalDecision(signedDecision: SignedApprovalDecision): "sent" | "held" {
    assertValidSignedApprovalDecision(signedDecision);
    if (this.state.connectionState === "revoked") {
      throw new NotConnectedError("revoked", "the approval decision");
    }
    if (signedDecision.expires_at * 1000 <= this.now()) {
      throw new Error("The signed decision has already expired, so it was not sent.");
    }
    const held: HeldDecision = { decision: signedDecision, sentOn: 0, sentAtMs: 0 };
    this.heldDecisions.set(signedDecision.ticket_id, held);
    this.publishHeldDecisions();
    if (this.isOpen()) {
      this.sendHeldDecision(held);
      return "sent";
    }
    this.pushBanner({
      severity: "warning",
      kind: "decision_queued",
      title: "Decision Not Sent Yet",
      message:
        "The phone is offline. Your signed decision is held and will be sent on reconnect if the request is still open.",
      ticket_id: signedDecision.ticket_id,
    });
    return "held";
  }

  /** Step 1: the host says how the message would be delivered. The phone never guesses. */
  async previewSteering(req: SteeringPreviewReq): Promise<SteeringPreviewResp> {
    if (this.options.transport.previewSteering) {
      return this.options.transport.previewSteering(req);
    }
    return this.request<SteeringPreviewResp>("preview", req.request_id, {
      type: "steering_preview_req",
      req,
    });
  }

  async confirmSteering(req: SteeringConfirmReq): Promise<SteeringConfirmResp> {
    if (!req.request_id || req.request_id.trim().length === 0) {
      throw new Error("Steering confirmation requires an idempotent request_id.");
    }
    // Opus #23 P1: Fail closed unless steering confirm carries a hardware P-256 signature
    // binding exact text_sha256, session_key, request_id, and expect_route.
    assertValidSignedSteeringConfirm(req.signed);
    if (
      req.signed.request_id !== req.request_id ||
      req.signed.session_key !== req.session_key ||
      req.signed.expect_route !== req.expect_route
    ) {
      throw new Error(
        "SECURITY VIOLATION (Opus #23 P1): SteeringConfirmReq fields do not match SignedSteeringConfirm envelope.",
      );
    }
    if (this.options.transport.confirmSteering) {
      return this.options.transport.confirmSteering(req);
    }
    return this.request<SteeringConfirmResp>("confirm", req.request_id, {
      type: "steering_confirm_req",
      req,
    });
  }

  /**
   * Sends PTY input ONLY when Opus P0-7 Desktop time-boxed consent + local biometric step-up
   * are both valid. Fails closed otherwise, and throws `NotConnectedError` when the tunnel is
   * not open.
   */
  sendPtyInput(
    sessionKey: string,
    dataB64: string,
    biometricAttestedAtMs: number | null,
  ): void {
    const grant = this.state.ptyGrants[sessionKey];
    const unlocked = isPtyInputUnlocked({
      grant,
      sessionKey,
      deviceId: this.options.deviceId,
      biometricAttestedAtMs,
      grantSeenAtMs: grant && this.state.ptyGrantSeenAtMs[grant.consent_grant_id],
      nowMs: this.now(),
    });
    if (!unlocked || !grant) {
      this.pushBanner({
        severity: "warning",
        kind: "pty_locked",
        title: "PTY Input Blocked (Read-Only)",
        message:
          "pty_input requires an active Desktop-granted time-boxed consent and biometric step-up.",
        session_key: sessionKey,
      });
      throw new Error(
        "SECURITY VIOLATION (Opus P0-7): pty_input refused because Desktop consent or biometric step-up is missing/expired.",
      );
    }
    if (!this.isOpen()) {
      throw new NotConnectedError(this.state.connectionState, "the terminal input");
    }
    this.sendControlFrame({
      type: "pty_input",
      session_key: sessionKey,
      consent_grant_id: grant.consent_grant_id,
      data_b64: dataB64,
    });
  }

  /**
   * Revokes a paired device, through the transport's own method or a signed REST
   * `DELETE /v1/devices/{id}`. The wire has no event for it. A device is only shown as revoked
   * once the relay accepted the request; a refusal is thrown to the caller.
   */
  async revokeDevice(deviceId: string): Promise<void> {
    const { transport } = this.options;
    if (transport.revokeDevice) {
      await transport.revokeDevice(deviceId);
    } else if (transport.fetchJson) {
      await transport.fetchJson("DELETE", `/v1/devices/${encodeURIComponent(deviceId)}`);
    } else {
      throw new Error("This version cannot revoke a device yet. Nothing changed: the device is still trusted.");
    }
    this.setState({
      pairedDevices: this.state.pairedDevices.map((d) =>
        d.device_id === deviceId ? { ...d, revoked: true } : d,
      ),
    });
  }

  /** Tells the person that a decision they made was never sent. */
  reportUnsentDecision(ticketId: string, error: unknown): void {
    const why = error instanceof Error ? error.message : String(error);
    const stillOpen = this.state.openTickets.some((t) => t.ticket_id === ticketId);
    this.pushBanner({
      severity: "error",
      kind: "decision_unsent",
      title: "Decision Not Sent",
      message: stillOpen ? `${why} The request is still open on the desktop.` : why,
      ticket_id: ticketId,
    });
  }

  dismissBanner(bannerId: string): void {
    this.setState({
      banners: this.state.banners.filter((b) => b.id !== bannerId),
    });
  }

  /** Lists all Mavi threads known to the host (`cmd_mavi_list`). */
  async listMaviThreads(): Promise<MaviThreadSummary[]> {
    const requestId = this.nextRequestId("mavi-list");
    const resp = await this.requestMavi<{
      threads: MaviThreadSummary[];
      error?: string;
    }>("mavi_list", requestId, {
      type: "mavi_list_req",
      request_id: requestId,
    });
    if (resp.error) {
      throw new Error(resp.error);
    }
    return resp.threads;
  }

  /** Starts a Mavi thread in a trusted local repository (`cmd_mavi_start`). */
  async startMaviThread(params: MaviStartParams): Promise<MaviThreadSummary> {
    const requestId = this.nextRequestId("mavi-start");
    const resp = await this.requestMavi<{
      thread?: MaviThreadSummary;
      error?: string;
    }>("mavi_start", requestId, {
      type: "mavi_start_req",
      request_id: requestId,
      repo_path: params.repo_path,
      mode: params.mode,
      ...(params.backend !== undefined ? { backend: params.backend } : {}),
      ...(params.model !== undefined ? { model: params.model } : {}),
      ...(params.resume !== undefined ? { resume: params.resume } : {}),
      ...(params.thread_key !== undefined ? { thread_key: params.thread_key } : {}),
      ...(params.acknowledged !== undefined ? { acknowledged: params.acknowledged } : {}),
    });
    if (resp.error || !resp.thread) {
      throw new Error(resp.error ?? "Host did not return a started Manvi thread.");
    }
    return resp.thread;
  }

  /**
   * Reads the kept transcript entries after `afterSeq` (`cmd_mavi_events`),
   * page by page. One replay runs per thread; a second caller gets the same one.
   */
  replayMaviEvents(threadId: string, afterSeq?: number): Promise<MaviWireEntry[]> {
    const running = this.maviReplays.get(threadId);
    if (running) return running;
    const replay = this.readMaviPages(threadId, afterSeq).finally(() => {
      if (this.maviReplays.get(threadId) === replay) this.maviReplays.delete(threadId);
    });
    this.maviReplays.set(threadId, replay);
    return replay;
  }

  private async readMaviPages(threadId: string, afterSeq?: number): Promise<MaviWireEntry[]> {
    let cursor = afterSeq ?? this.state.maviCursors[threadId] ?? 0;
    const collected: MaviWireEntry[] = [];
    for (let page = 0; page < MAX_MAVI_REPLAY_PAGES; page += 1) {
      const requestId = this.nextRequestId("mavi-events");
      const resp = await this.requestMavi<{
        entries: MaviWireEntry[];
        next_seq: number;
        has_more: boolean;
        error?: string;
      }>("mavi_events", requestId, {
        type: "mavi_events_req",
        request_id: requestId,
        thread_id: threadId,
        after_seq: cursor,
      });
      if (resp.error) {
        throw new Error(resp.error);
      }
      collected.push(...resp.entries);
      if (!resp.has_more) return collected;
      if (resp.next_seq <= cursor) {
        throw new Error("The desktop did not send the rest of this chat. Sync again.");
      }
      cursor = resp.next_seq;
    }
    throw new Error("This chat is too long to read at once. Sync again for the rest.");
  }

  /** Sends a user prompt turn to a running Mavi thread (`cmd_mavi_send`). */
  async sendMaviTurn(
    threadId: string,
    text: string,
  ): Promise<{ ok: boolean; seq?: number; error?: string }> {
    const requestId = this.nextRequestId("mavi-send");
    const resp = await this.requestMavi<{
      ok: boolean;
      seq?: number;
      error?: string;
    }>("mavi_send", requestId, {
      type: "mavi_send_req",
      request_id: requestId,
      thread_id: threadId,
      text,
    });
    if (!resp.ok) {
      throw new Error(resp.error ?? "Failed to send Manvi turn.");
    }
    return resp;
  }

  /** Interrupts the currently running turn of a Mavi thread (`cmd_mavi_interrupt`). */
  async interruptMaviTurn(threadId: string): Promise<{ ok: boolean; error?: string }> {
    const requestId = this.nextRequestId("mavi-interrupt");
    const resp = await this.requestMavi<{ ok: boolean; error?: string }>(
      "mavi_interrupt",
      requestId,
      {
        type: "mavi_interrupt_req",
        request_id: requestId,
        thread_id: threadId,
      },
    );
    if (!resp.ok) {
      throw new Error(resp.error ?? "Failed to interrupt Manvi turn.");
    }
    return resp;
  }

  /**
   * Answers an inline Mavi permission request (`cmd_mavi_answer`) with a
   * hardware P-256 signed `SignedApprovalDecision`, which cannot carry
   * `updatedInput` or `updatedPermissions`. The host verifies it again.
   */
  async answerMaviPermission(
    threadId: string,
    permissionRequestId: string,
    signedDecision: SignedApprovalDecision,
    message?: string,
  ): Promise<{ ok: boolean; error?: string }> {
    assertValidSignedApprovalDecision(signedDecision);
    if (signedDecision.expires_at * 1000 <= this.now()) {
      throw new Error("The signed Manvi permission decision has already expired.");
    }
    const ticket = this.state.openTickets.find((t) => t.ticket_id === permissionRequestId);
    if (
      signedDecision.ticket_id !== permissionRequestId ||
      signedDecision.host_id !== this.state.hostId ||
      (ticket && ticket.input_sha256 !== signedDecision.input_sha256)
    ) {
      throw new Error("The signed decision is for another request, so it was not sent.");
    }
    const requestId = this.nextRequestId("mavi-answer");
    const resp = await this.requestMavi<{ ok: boolean; error?: string }>(
      "mavi_answer",
      requestId,
      {
        type: "mavi_answer_req",
        request_id: requestId,
        thread_id: threadId,
        permission_request_id: permissionRequestId,
        decision: signedDecision,
        ...(message !== undefined ? { message } : {}),
      },
    );
    if (!resp.ok) {
      throw new Error(resp.error ?? "Host rejected Manvi permission answer.");
    }
    return resp;
  }

  /**
   * Fetches a redacted file diff against `HEAD` for a Mavi thread (`cmd_mavi_file_diff`),
   * transparently reassembling multi-chunk `< 64 KiB` responses.
   */
  async fetchMaviFileDiff(threadId: string, path: string): Promise<MaviFileDiffResult> {
    const fetchChunk = async (chunkIndex: number) => {
      const requestId = this.nextRequestId("mavi-diff");
      const resp = await this.requestMavi<{
        path: string;
        patch: string;
        chunk_index: number;
        total_chunks: number;
        truncated: boolean;
        error?: string;
      }>("mavi_file_diff", requestId, {
        type: "mavi_file_diff_req",
        request_id: requestId,
        thread_id: threadId,
        path,
        chunk_index: chunkIndex,
      });
      if (resp.error) {
        throw new Error(resp.error);
      }
      return resp;
    };

    const first = await fetchChunk(0);
    const total = first.total_chunks;
    if (!Number.isSafeInteger(total) || total < 1 || total > MAX_MAVI_DIFF_CHUNKS) {
      throw new Error("The desktop sent a diff this phone cannot show. Open it on the desktop.");
    }
    const parts: string[] = [first.patch];
    let truncated = first.truncated;
    for (let idx = 1; idx < total; idx += 1) {
      const chunk = await fetchChunk(idx);
      // Each part is read afresh, so an edit in between can change the diff.
      if (chunk.chunk_index !== idx || chunk.total_chunks !== total) {
        throw new Error("The file changed while its diff was being read. Open it again.");
      }
      parts.push(chunk.patch);
      truncated = truncated || chunk.truncated;
    }
    return {
      path: first.path,
      patch: parts.join(""),
      truncated,
    };
  }

  /** Applies one decoded event. Exposed for tests; the tunnel decodes first. */
  applyEvent(event: ControlPlaneEvent): void {
    // Chats are not kept while the host has them off, whatever arrives.
    if (event.type.startsWith("mavi_") && !this.state.maviChatEnabled) return;
    switch (event.type) {
      case "inbox_snapshot": {
        const ptyGrants = (event.pty_grants ?? []).filter(
          (g) => g.device_id === this.options.deviceId,
        );
        const sameEpoch = event.host_epoch === this.state.hostEpoch;
        this.reconnectAttempt = 0;
        this.setState({
          hostId: event.host_id,
          hostEpoch: event.host_epoch,
          // Sequence numbers restart with an epoch: one from the last epoch
          // would ask the relay to skip the new epoch's first events.
          lastSeq: sameEpoch ? Math.max(this.state.lastSeq, event.seq) : event.seq,
          resyncing: false,
          sessions: event.sessions,
          openTickets: event.open_approvals,
          probeGaps: event.probe_gaps ?? [],
          ptyGrants: Object.fromEntries(ptyGrants.map((g) => [g.session_key, g])),
          ptyGrantSeenAtMs: Object.fromEntries(
            ptyGrants.map((g) => [
              g.consent_grant_id,
              this.state.ptyGrantSeenAtMs[g.consent_grant_id] ?? this.now(),
            ]),
          ),
          pairedDevices: event.paired_devices ?? [],
        });
        this.applyMaviSnapshot(event.mavi_chat_enabled === true, event.host_epoch);
        this.settleHeldDecisions();
        if (this.resyncAgain) {
          this.resyncAgain = false;
          this.requestInboxSnapshot();
        }
        this.resumeMaviReplays();
        break;
      }

      case "session_delta": {
        const { session } = event;
        const known = this.state.sessions.some((s) => s.session_key === session.session_key);
        this.setState({
          sessions: known
            ? this.state.sessions.map((s) =>
                s.session_key === session.session_key ? session : s,
              )
            : [...this.state.sessions, session],
        });
        break;
      }

      case "approval_created": {
        this.setState({
          openTickets: [
            event.ticket,
            ...this.state.openTickets.filter((t) => t.ticket_id !== event.ticket.ticket_id),
          ],
        });
        break;
      }

      case "approval_resolved": {
        const { ticket_id, outcome, reason } = event.resolved;
        const decidedHere = this.heldDecisions.delete(ticket_id);
        if (decidedHere) this.publishHeldDecisions();
        this.setState({
          openTickets: this.state.openTickets.filter((t) => t.ticket_id !== ticket_id),
        });
        // "expired" and "cancelled" matter only to someone who had answered.
        if (
          outcome === "not_applied" ||
          outcome === "rejected" ||
          outcome === "revoked" ||
          (decidedHere && outcome !== "applied")
        ) {
          this.pushBanner({
            severity: "warning",
            kind: "not_applied",
            title: "Decision Not Applied",
            message:
              reason ??
              (outcome === "not_applied"
                ? `Ticket ${ticket_id} was already cancelled or handled locally on desktop (user returned or pressed Esc/Ctrl-C).`
                : `The host did not apply the decision for ticket ${ticket_id} (${outcome}).`),
            ticket_id,
          });
        }
        break;
      }

      case "steering_preview_resp": {
        this.settleReply("preview", event.resp.request_id, event.resp);
        break;
      }

      case "steering_confirm_resp": {
        this.settleReply("confirm", event.resp.request_id, event.resp);
        break;
      }

      case "steering_expired": {
        this.pushBanner({
          severity: "warning",
          kind: "steering_expired",
          title: "Queued Steering Expired",
          message: "The queued message expired before the agent's next turn. It was not delivered.",
          session_key: event.session_key,
        });
        break;
      }

      case "pty_consent_granted": {
        if (event.grant.device_id !== this.options.deviceId) break;
        this.setState({
          ptyGrants: { ...this.state.ptyGrants, [event.grant.session_key]: event.grant },
          ptyGrantSeenAtMs: {
            ...this.state.ptyGrantSeenAtMs,
            [event.grant.consent_grant_id]:
              this.state.ptyGrantSeenAtMs[event.grant.consent_grant_id] ?? this.now(),
          },
        });
        break;
      }

      case "pty_consent_revoked": {
        // A late revocation of an older grant must not end a newer one.
        const current = this.state.ptyGrants[event.session_key];
        if (current?.consent_grant_id !== event.consent_grant_id) break;
        const nextGrants = { ...this.state.ptyGrants };
        delete nextGrants[event.session_key];
        this.setState({ ptyGrants: nextGrants });
        this.pushBanner({
          severity: "info",
          kind: "pty_locked",
          title: "PTY Returned to Read-Only",
          message: event.reason,
          session_key: event.session_key,
        });
        break;
      }

      case "pty_output": {
        const last = this.ptyChunkSeq.get(event.session_key);
        if (last !== undefined && event.chunk_seq <= last) break;
        this.ptyChunkSeq.set(event.session_key, event.chunk_seq);
        const chunk: PtyOutputChunk = {
          sessionKey: event.session_key,
          dataB64: event.data_b64,
          gap: last !== undefined && event.chunk_seq > last + 1,
        };
        for (const listener of this.ptyOutputListeners) {
          listener(chunk);
        }
        break;
      }

      case "cursor_gap": {
        // Opus R6: the relay no longer has the frames after our cursor.
        this.pushBanner({
          severity: "info",
          kind: "cursor_gap",
          title: "Resyncing Control Plane",
          message: `Cursor gap detected (oldest available seq ${event.oldest_available_seq}, latest ${event.latest_seq}); requesting full inbox_snapshot from host.`,
        });
        const newEpoch = event.current_epoch !== this.tunnelEpoch;
        this.setState({ hostEpoch: event.current_epoch, lastSeq: event.latest_seq });
        if (newEpoch && this.tunnel) {
          // The handshake is bound to the old epoch, so this tunnel can never
          // reach the host. Only a new one can.
          this.loseLink("The host restarted.");
        } else if (!this.state.resyncing) {
          this.requestInboxSnapshot();
        }
        break;
      }

      case "revocation_list_update": {
        const revokedSet = new Set(event.list.revoked_device_ids);
        if (revokedSet.has(this.options.deviceId)) {
          this.handleRevocationOrDowngrade(
            `This device was revoked (SignedRevocationList v${event.list.version}).`,
          );
        } else {
          this.setState({
            pairedDevices: this.state.pairedDevices.map((d) =>
              revokedSet.has(d.device_id) ? { ...d, revoked: true } : d,
            ),
          });
        }
        break;
      }

      case "ping": {
        this.sendControlFrame({ type: "pong", ts_ms: event.ts_ms });
        break;
      }

      case "mavi_list_resp": {
        if (!event.error) {
          this.setState({
            maviThreads: [...event.threads].sort(
              (a, b) => b.last_activity_ms - a.last_activity_ms,
            ),
          });
        }
        this.settleReply("mavi_list", event.request_id, event);
        break;
      }

      case "mavi_start_resp": {
        if (event.thread) {
          this.upsertMaviThread(event.thread);
        }
        this.settleReply("mavi_start", event.request_id, event);
        break;
      }

      case "mavi_events_resp": {
        if (event.summary) {
          this.upsertMaviThread(event.summary);
        }
        if (event.entries.length > 0 || event.next_seq > 0) {
          this.mergeMaviEntries(event.thread_id, event.entries, event.next_seq);
          this.maviConfirmed.set(
            event.thread_id,
            Math.max(this.maviConfirmed.get(event.thread_id) ?? 0, event.next_seq),
          );
        }
        this.settleReply("mavi_events", event.request_id, event);
        break;
      }

      case "mavi_event_batch": {
        this.mergeMaviEntries(event.thread_id, event.entries);
        break;
      }

      case "mavi_status_update": {
        this.upsertMaviThread(event.summary);
        break;
      }

      case "mavi_send_resp": {
        this.settleReply("mavi_send", event.request_id, event);
        break;
      }

      case "mavi_interrupt_resp": {
        this.settleReply("mavi_interrupt", event.request_id, event);
        break;
      }

      case "mavi_answer_resp": {
        this.settleReply("mavi_answer", event.request_id, event);
        break;
      }

      case "mavi_file_diff_resp": {
        this.settleReply("mavi_file_diff", event.request_id, event);
        break;
      }

      // Sent by a phone, never to one.
      case "approval_decide":
      case "steering_preview_req":
      case "steering_confirm_req":
      case "snapshot_resync_req":
      case "pty_input":
      case "mavi_list_req":
      case "mavi_start_req":
      case "mavi_events_req":
      case "mavi_send_req":
      case "mavi_interrupt_req":
      case "mavi_answer_req":
      case "mavi_file_diff_req":
      case "pong":
        break;
    }
  }

  private handleRawMessage(raw: string, seq: number | undefined): void {
    const tunnel = this.tunnelId;
    try {
      const event = decodeControlPlaneEvent(JSON.parse(raw));
      if (event) this.applyEvent(event);
    } catch (error) {
      this.pushBanner({
        severity: "error",
        kind: "protocol_error",
        title: "Unreadable Message From Host",
        message: `The phone could not read a message from the host, so what it shows may be out of date. The phone and the desktop may be on different versions. (${error instanceof Error ? error.message : String(error)})`,
      });
    }
    // The frame is dealt with, readable or not: asking for it again would only
    // bring it back. It counts only on the tunnel and epoch it arrived on.
    // The number comes from the relay, so it only ever picks what is replayed;
    // the snapshot asked for on every connect is what state rests on.
    if (
      seq !== undefined &&
      Number.isSafeInteger(seq) &&
      tunnel === this.tunnelId &&
      this.tunnelEpoch === this.state.hostEpoch &&
      seq > this.state.lastSeq
    ) {
      this.setState({ lastSeq: seq });
    }
  }

  /**
   * A frame that decrypted proves which epoch this tunnel is bound to. Only ever moves forward,
   * and the sequence starts over with it.
   */
  private adoptEpoch(epoch: number): void {
    if (epoch <= this.tunnelEpoch || epoch <= this.state.hostEpoch) return;
    this.tunnelEpoch = epoch;
    this.setState({ hostEpoch: epoch, lastSeq: 0 });
  }

  private isOpen(): boolean {
    return this.tunnel !== null && this.state.connectionState === "connected";
  }

  private nextRequestId(prefix: string): string {
    this.requestCounter += 1;
    return `${prefix}-${this.tunnelId}-${this.requestCounter}`;
  }

  private upsertMaviThread(summary: MaviThreadSummary): void {
    const others = this.state.maviThreads.filter((t) => t.id !== summary.id);
    const next = [summary, ...others].sort((a, b) => b.last_activity_ms - a.last_activity_ms);
    this.setState({ maviThreads: next });
  }

  private applyMaviSnapshot(enabled: boolean, epoch: number): void {
    if (!enabled || epoch !== this.maviEpoch) {
      this.maviConfirmed.clear();
      this.maviReplays.clear();
      this.setState({ ...NO_MAVI });
    }
    this.maviEpoch = epoch;
    this.maviHole = false;
    this.setState({ maviChatEnabled: enabled });
  }

  /** After a snapshot: reads what the threads already open here have missed. */
  private resumeMaviReplays(): void {
    if (!this.state.maviChatEnabled) return;
    const tunnel = this.tunnelId;
    for (const threadId of Object.keys(this.state.maviTranscripts)) {
      this.replayMaviEvents(threadId).catch((error: unknown) => {
        // Entries that came in meanwhile lie after what is still missing.
        this.setState({ maviCursors: Object.fromEntries(this.maviConfirmed) });
        // A lost link starts over with the next snapshot.
        if (!this.isOpen() || tunnel !== this.tunnelId) return;
        this.pushBanner({
          severity: "warning",
          kind: "mavi_incomplete",
          title: "Chat May Be Incomplete",
          message: `The phone could not read what a chat missed: ${error instanceof Error ? error.message : String(error)}`,
        });
      });
    }
  }

  /**
   * Adds entries to a transcript. `replayedTo` is where a replay answer ends.
   * Live entries move the cursor only on from where it is: the first ones of a
   * thread not read yet would otherwise hide everything before them.
   */
  private mergeMaviEntries(
    threadId: string,
    incoming: readonly MaviWireEntry[],
    replayedTo?: number,
  ): void {
    const bySeq = new Map<number, MaviWireEntry>();
    for (const item of this.state.maviTranscripts[threadId] ?? []) bySeq.set(item.seq, item);
    for (const item of incoming) bySeq.set(item.seq, item);
    const merged = [...bySeq.values()].sort((a, b) => a.seq - b.seq);

    const known = this.state.maviCursors[threadId];
    let cursor = known;
    if (replayedTo !== undefined) {
      cursor = Math.max(known ?? 0, replayedTo);
    } else if (!this.maviHole && (known !== undefined || incoming.some((e) => e.seq === 1))) {
      cursor = incoming.reduce((max, e) => Math.max(max, e.seq), known ?? 0);
    }
    this.setState({
      maviTranscripts: {
        ...this.state.maviTranscripts,
        [threadId]: merged.slice(-MAX_MAVI_ENTRIES_KEPT),
      },
      ...(cursor !== undefined
        ? { maviCursors: { ...this.state.maviCursors, [threadId]: cursor } }
        : {}),
    });
  }

  private requestMavi<T>(
    kind: ReplyKind,
    requestId: string,
    payload: Record<string, unknown>,
  ): Promise<T> {
    if (this.isOpen() && !this.state.maviChatEnabled) {
      return Promise.reject(
        new Error("Manvi chat from the phone is turned off on the desktop. Nothing was sent."),
      );
    }
    return this.request<T>(kind, requestId, payload);
  }

  /** Sends a request and settles with the host's own answer, or says it is unknown. */
  private request<T>(
    kind: ReplyKind,
    requestId: string,
    payload: Record<string, unknown>,
  ): Promise<T> {
    const key = `${kind}:${requestId}`;
    const inFlight = this.pendingReplies.get(key);
    if (inFlight) return inFlight.promise as Promise<T>;
    if (!this.isOpen()) {
      const label = kind.startsWith("mavi_") ? "the Manvi request" : "the steering message";
      return Promise.reject(new NotConnectedError(this.state.connectionState, label));
    }
    let resolve!: (value: unknown) => void;
    let reject!: (reason: Error) => void;
    const promise = new Promise<unknown>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    const timer = this.scheduleTimer(() => {
      this.failReply(key, "The host did not answer in time.");
    }, STEERING_REPLY_TIMEOUT_MS);
    this.pendingReplies.set(key, { promise, resolve, reject, timer });
    try {
      this.sendControlFrame(payload);
    } catch (error) {
      this.pendingReplies.delete(key);
      this.clearTimer(timer);
      reject(error instanceof Error ? error : new Error(String(error)));
    }
    return promise as Promise<T>;
  }

  private settleReply(
    kind: ReplyKind,
    requestId: string,
    value: unknown,
  ): void {
    const key = `${kind}:${requestId}`;
    const pending = this.pendingReplies.get(key);
    if (!pending) return;
    this.pendingReplies.delete(key);
    this.clearTimer(pending.timer);
    pending.resolve(value);
  }

  private failReply(key: string, why: string): void {
    const pending = this.pendingReplies.get(key);
    if (!pending) return;
    this.pendingReplies.delete(key);
    this.clearTimer(pending.timer);
    pending.reject(
      new Error(
        ACTING_REPLIES.has(key.slice(0, key.indexOf(":")))
          ? `${why} The message may or may not have been delivered; check the session before sending it again.`
          : why,
      ),
    );
  }

  private sendHeldDecision(held: HeldDecision): void {
    held.sentOn = this.tunnelId;
    held.sentAtMs = this.now();
    this.sendControlFrame({ type: "approval_decide", decision: held.decision });
  }

  /** After a snapshot: resend what is still open, and report what no longer is. */
  private settleHeldDecisions(): void {
    const open = new Set(this.state.openTickets.map((t) => t.ticket_id));
    for (const [ticketId, held] of [...this.heldDecisions]) {
      const expired = held.decision.expires_at * 1000 <= this.now();
      if (!open.has(ticketId) || expired) {
        this.heldDecisions.delete(ticketId);
        this.pushBanner({
          severity: "warning",
          kind: "decision_unsent",
          title: expired ? "Decision Expired Unsent" : "Decision Outcome Unknown",
          message: expired
            ? "The signed decision expired before the host confirmed it. Decide again if the request is still open."
            : held.sentOn
              ? "The request closed while the phone was offline. The host may or may not have used your decision; check the session."
              : "The request closed before your decision could be sent. It was not used.",
          ticket_id: ticketId,
        });
      } else if (this.isOpen() && (held.sentOn !== this.tunnelId || this.isUnanswered(held))) {
        this.sendHeldDecision(held);
      }
    }
    this.publishHeldDecisions();
  }

  /** The host settles a decision at once, so this long without word means it never arrived. */
  private isUnanswered(held: HeldDecision): boolean {
    return this.now() - held.sentAtMs >= KEEPALIVE_INTERVAL_MS;
  }

  private publishHeldDecisions(): void {
    this.setState({ undeliveredDecisions: [...this.heldDecisions.keys()] });
  }

  /** Gives up on the current tunnel and schedules another. */
  private loseLink(reason: string): void {
    const socket = this.tunnel;
    this.tunnel = null;
    this.afterLinkEnded(true);
    socket?.close(CLOSE_LINK_LOST, reason);
  }

  /** Everything that must be true once there is no tunnel. `tunnel` is already null. */
  private afterLinkEnded(retry: boolean): void {
    this.clearReconnectTimer();
    this.clearLinkTimer();
    for (const key of [...this.pendingReplies.keys()]) {
      this.failReply(key, "The connection to the host was lost.");
    }
    if (this.state.connectionState === "revoked") return;
    this.setState({ connectionState: "disconnected", resyncing: false });
    if (retry && !this.closedByUser) {
      this.scheduleReconnect();
    }
  }

  private armKeepalive(): void {
    this.armLinkTimer(KEEPALIVE_INTERVAL_MS, () => {
      if (!this.isOpen()) return;
      if (this.now() - this.lastInboundMs >= LINK_DEAD_AFTER_MS) {
        this.loseLink("The host stopped answering.");
        return;
      }
      this.armKeepalive();
      this.sendControlFrame({ type: "ping", ts_ms: this.now() });
      // The answer to a resync can be lost like any other frame, and so can a
      // decision: the next snapshot shows whether its request is still open.
      if (
        this.state.resyncing ||
        [...this.heldDecisions.values()].some((held) => this.isUnanswered(held))
      ) {
        this.requestInboxSnapshot();
      }
    });
  }

  private armLinkTimer(ms: number, fn: () => void): void {
    this.clearLinkTimer();
    this.linkTimer = this.scheduleTimer(() => {
      this.linkTimer = null;
      fn();
    }, ms);
  }

  private clearLinkTimer(): void {
    if (this.linkTimer !== null) {
      this.clearTimer(this.linkTimer);
      this.linkTimer = null;
    }
  }

  private handleRevocationOrDowngrade(reason: string): void {
    this.closedByUser = true;
    const socket = this.tunnel;
    this.tunnel = null;
    this.heldDecisions.clear();
    // Revoked is final, so what the host sent goes with it.
    this.setState({
      connectionState: "revoked",
      resyncing: false,
      sessions: [],
      openTickets: [],
      probeGaps: [],
      ptyGrants: {},
      ptyGrantSeenAtMs: {},
      undeliveredDecisions: [],
      maviChatEnabled: false,
      ...NO_MAVI,
    });
    this.afterLinkEnded(false);
    socket?.close(1000, "revoked");
    this.pushBanner({
      severity: "error",
      kind: "revoked",
      title: "Remote Control Disconnected",
      message: reason,
    });
  }

  private sendControlFrame(payload: Record<string, unknown>): void {
    if (!this.tunnel) {
      return;
    }
    this.tunnel.sendEncryptedEvent(payload);
  }

  private scheduleReconnect(): void {
    this.clearReconnectTimer();
    const delay = computeReconnectDelayMs(this.reconnectAttempt, this.random);
    this.reconnectAttempt += 1;
    this.reconnectTimer = this.scheduleTimer(() => {
      this.reconnectTimer = null;
      this.connect();
    }, delay);
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      this.clearTimer(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private pushBanner(input: Omit<BannerAlert, "id" | "created_at_ms">): void {
    this.bannerCounter += 1;
    // The same news again replaces the old banner, so a flapping link cannot
    // push a decision's outcome out of the list.
    const others = this.state.banners.filter(
      (b) =>
        b.kind !== input.kind ||
        b.ticket_id !== input.ticket_id ||
        b.session_key !== input.session_key,
    );
    const banner: BannerAlert = {
      ...input,
      id: `banner-${this.bannerCounter}`,
      created_at_ms: this.now(),
    };
    this.setState({
      banners: [banner, ...others].slice(0, 10),
    });
  }

  private setState(partial: Partial<ControlPlaneState>): void {
    this.state = { ...this.state, ...partial };
    for (const listener of this.listeners) {
      listener(this.state);
    }
  }
}
