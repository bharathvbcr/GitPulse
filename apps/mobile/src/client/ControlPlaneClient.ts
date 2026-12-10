import {
  computeReconnectDelayMs as coreComputeReconnectDelayMs,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  WS_CLOSE_REVOKED,
} from "@waylode/core/client";
import {
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  type ApprovalTicket,
  type BannerAlert,
  type ControlPlaneEvent,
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
import { assertSecureRelayUrl } from "./noiseRelayTransport";

export { RECONNECT_MIN_MS, RECONNECT_MAX_MS };
export const RELAY_CLOSE_REVOKED_OR_DOWNGRADED = WS_CLOSE_REVOKED;
/** Default interval between encrypted application-level `ping` keepalives on an idle tunnel. */
export const DEFAULT_HEARTBEAT_INTERVAL_MS = 15_000;
/** Default deadline to receive a `pong` or any inbound frame after a keepalive probe before recycling the tunnel. */
export const DEFAULT_LIVENESS_TIMEOUT_MS = 10_000;

export type ConnectionState =
  | "disconnected"
  | "connecting"
  | "handshaking"
  | "connected"
  | "revoked";

export interface ControlPlaneState {
  readonly connectionState: ConnectionState;
  readonly hostEpoch: number;
  readonly lastSeq: number;
  readonly resyncing: boolean;
  readonly sessions: readonly SessionSnapshot[];
  readonly openTickets: readonly ApprovalTicket[];
  readonly probeGaps: readonly ProbeGap[];
  readonly ptyGrants: Readonly<Record<string, PtyConsentGrant>>;
  readonly pairedDevices: readonly PairedDeviceInfo[];
  readonly banners: readonly BannerAlert[];
}

export interface EncryptedTunnelSocket {
  sendEncryptedEvent(payload: Record<string, unknown>): void;
  close(code?: number, reason?: string): void;
  onopen: (() => void) | null;
  onmessage: ((event: { data: string }) => void) | null;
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
  readonly heartbeatIntervalMs?: number;
  readonly livenessTimeoutMs?: number;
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
 */
export function isPtyInputUnlocked(params: {
  grant: PtyConsentGrant | undefined;
  sessionKey: string;
  deviceId: string;
  biometricAttestedAtMs: number | null;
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
  if (biometricAttestedAtMs < grant.granted_at_ms) return false;
  return true;
}

/**
 * Mobile Control-Plane State Machine & WebSocket Client.
 * Aligned 100% with `src-tauri/crates/waylode-protocol/src/wire.rs` (board #18).
 *
 * Implements:
 * - Cursor tracking (`after_epoch`, `after_seq`) + bounded jittered reconnect (`250ms..15s`)
 * - Authoritative `cursor_gap` -> `snapshot_resync_req` -> `inbox_snapshot` full resync (Opus R6)
 * - Late-decision `not_applied` banners from `approval_resolved` (Opus P0-1)
 * - Honest Antigravity `steering_expired` alerts (2h TTL)
 * - Immediate eviction & zero-reconnect on relay close `4003` or `revocation_list_update`
 * - Two-step `preview` -> `confirm` steering with `expect_route` & idempotent `request_id`
 * - Strict Opus P0-4 validation on outgoing `approval_decide` messages
 */
export class ControlPlaneClient {
  private state: ControlPlaneState = {
    connectionState: "disconnected",
    hostEpoch: 0,
    lastSeq: 0,
    resyncing: false,
    sessions: [],
    openTickets: [],
    probeGaps: [],
    ptyGrants: {},
    pairedDevices: [],
    banners: [],
  };

  private tunnel: EncryptedTunnelSocket | null = null;
  private activeTunnelEpoch: number | null = null;
  private listeners = new Set<(state: ControlPlaneState) => void>();
  private ptyOutputListeners = new Set<(sessionKey: string, chunkB64: string) => void>();
  private reconnectAttempt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private heartbeatTimer: ReturnType<typeof setTimeout> | null = null;
  private livenessTimer: ReturnType<typeof setTimeout> | null = null;
  private lastInboundAtMs = 0;
  private closedByUser = false;
  private bannerCounter = 0;

  private readonly now: () => number;
  private readonly random: () => number;
  private readonly scheduleTimer: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  private readonly clearTimer: (id: ReturnType<typeof setTimeout>) => void;
  private readonly heartbeatIntervalMs: number;
  private readonly livenessTimeoutMs: number;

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
    this.heartbeatIntervalMs = Math.max(
      1,
      options.heartbeatIntervalMs ?? DEFAULT_HEARTBEAT_INTERVAL_MS,
    );
    this.livenessTimeoutMs = Math.max(
      1,
      options.livenessTimeoutMs ?? DEFAULT_LIVENESS_TIMEOUT_MS,
    );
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

  subscribePtyOutput(listener: (sessionKey: string, chunkB64: string) => void): () => void {
    this.ptyOutputListeners.add(listener);
    return () => {
      this.ptyOutputListeners.delete(listener);
    };
  }

  connect(): void {
    if (this.state.connectionState === "revoked") {
      return;
    }
    assertSecureRelayUrl(this.options.relayWsBaseUrl);
    this.closedByUser = false;
    this.clearReconnectTimer();
    this.clearHeartbeatTimers();
    this.detachAndCloseTunnel(1000, "reconnect_superseded");

    const parsed = assertSecureRelayUrl(this.options.relayWsBaseUrl);
    const basePath = parsed.pathname && parsed.pathname !== "/" ? parsed.pathname : "/v1/tunnel/ws";
    const existingQuery = parsed.search ? parsed.search.slice(1) : "";
    const queryPrefix = existingQuery ? `${existingQuery}&` : "";
    const connectEpoch = this.state.hostEpoch;
    const requestUri = `${basePath}?${queryPrefix}role=client&after_epoch=${connectEpoch}&after_seq=${this.state.lastSeq}`;

    this.setState({ connectionState: "connecting" });
    const socket = this.options.transport.connectEncrypted(requestUri);
    this.tunnel = socket;
    this.activeTunnelEpoch = connectEpoch;

    socket.onopen = () => {
      if (this.tunnel !== socket) return;
      this.reconnectAttempt = 0;
      this.lastInboundAtMs = this.now();
      this.setState({ connectionState: "connected" });
      this.scheduleNextHeartbeat(socket);
      // Opus R6: Host is source of truth; request full inbox_snapshot on connect/reconnect.
      this.requestInboxSnapshot();
    };

    socket.onmessage = (event) => {
      if (this.tunnel !== socket) return;
      this.recordInboundActivity(socket);
      this.handleRawMessage(event.data);
    };

    socket.onclose = (event) => {
      if (this.tunnel !== socket) return;
      this.tunnel = null;
      this.activeTunnelEpoch = null;
      this.clearHeartbeatTimers();
      if (event.code === RELAY_CLOSE_REVOKED_OR_DOWNGRADED) {
        this.handleRevocationOrDowngrade(
          event.reason || "Device revoked or remote_control entitlement downgraded (close 4003).",
        );
        return;
      }
      this.setState({ connectionState: "disconnected", resyncing: false });
      if (!this.closedByUser) {
        this.scheduleReconnect();
      }
    };

    socket.onerror = () => {
      if (this.tunnel !== socket) return;
      // onclose handles backoff & resync
    };
  }

  disconnect(): void {
    this.closedByUser = true;
    this.clearReconnectTimer();
    this.clearHeartbeatTimers();
    this.detachAndCloseTunnel(1000, "client_disconnect");
    if (this.state.connectionState !== "revoked") {
      this.setState({ connectionState: "disconnected", resyncing: false });
    }
  }

  /**
   * Probes tunnel liveness or recycles the socket on OS foreground resume and
   * network interface changes. Never reconnects after revocation or explicit user disconnect.
   */
  probeLiveness(options?: { forceReconnect?: boolean }): void {
    if (this.state.connectionState === "revoked" || this.closedByUser) {
      return;
    }
    if (
      options?.forceReconnect ||
      this.state.connectionState === "disconnected" ||
      !this.tunnel
    ) {
      this.reconnectAttempt = 0;
      this.connect();
      return;
    }
    if (this.state.connectionState === "connected") {
      const elapsedMs = this.now() - this.lastInboundAtMs;
      if (elapsedMs >= this.heartbeatIntervalMs + this.livenessTimeoutMs) {
        this.reconnectAttempt = 0;
        this.connect();
        return;
      }
      this.sendHeartbeatPing(this.tunnel);
    }
  }

  requestInboxSnapshot(): void {
    this.setState({ resyncing: true });
    this.sendControlFrame({
      type: "snapshot_resync_req",
      after_epoch: this.state.hostEpoch,
      after_seq: this.state.lastSeq,
    });
  }

  /**
   * Sends a hardware-signed P-256 `approval_decide` event over the tunnel.
   * Enforces Opus P0-4 before serialization (rejects `updatedInput`/`updatedPermissions`).
   */
  submitApprovalDecision(signedDecision: SignedApprovalDecision): void {
    assertValidSignedApprovalDecision(signedDecision);
    this.sendControlFrame({
      type: "approval_decide",
      decision: signedDecision,
    });
  }

  async previewSteering(req: SteeringPreviewReq): Promise<SteeringPreviewResp> {
    if (this.options.transport.previewSteering) {
      return this.options.transport.previewSteering(req);
    }
    const session = this.state.sessions.find((s) => s.session_key === req.session_key);
    if (!session) {
      throw new Error(`Session not found: ${req.session_key}`);
    }
    if (session.harness === "antigravity" && session.fully_idle) {
      return {
        request_id: req.request_id,
        session_key: req.session_key,
        expect_route: "queued_next_turn",
        delivery_mode: "queued_next_turn",
        queued_ttl_sec: session.capabilities.queued_steering_ttl_sec ?? 7200,
        warning:
          "Antigravity has no native idle wake. This message will wait in the mailbox up to 2 hours and alert if it expires.",
      };
    }
    if (session.capabilities.approval_channel === "codex_app_server") {
      return {
        request_id: req.request_id,
        session_key: req.session_key,
        expect_route: "codex_turn_start",
        delivery_mode: session.fully_idle ? "wake_resume" : "immediate",
      };
    }
    if (session.harness === "manvi") {
      return {
        request_id: req.request_id,
        session_key: req.session_key,
        expect_route: "manvi_continue",
        delivery_mode: session.fully_idle ? "wake_resume" : "immediate",
      };
    }
    if (session.fully_idle && session.harness === "claude") {
      return {
        request_id: req.request_id,
        session_key: req.session_key,
        expect_route: "async_rewake",
        delivery_mode: "wake_resume",
      };
    }
    return {
      request_id: req.request_id,
      session_key: req.session_key,
      expect_route: "peer_inbox",
      delivery_mode: "immediate",
    };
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
    this.sendControlFrame({
      type: "steering_confirm_req",
      ...req,
    });
    const isQueued = req.expect_route === "queued_next_turn";
    return {
      request_id: req.request_id,
      session_key: req.session_key,
      status: isQueued ? "queued" : "delivered",
      route_used: req.expect_route,
      expires_at: isQueued ? Math.floor(this.now() / 1000) + 7200 : undefined,
      reason: isQueued
        ? "Queued (next turn) — 2h TTL. You will be notified if it expires."
        : `Delivered via ${req.expect_route} (hardware P-256 signed).`,
    };
  }

  /**
   * Sends PTY input ONLY when Opus P0-7 Desktop time-boxed consent + local biometric step-up
   * are both valid. Fails closed otherwise.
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
    this.sendControlFrame({
      type: "pty_input",
      session_key: sessionKey,
      audit_id: grant.audit_id,
      data_b64: dataB64,
    });
  }

  async revokeDevice(deviceId: string): Promise<void> {
    if (this.options.transport.revokeDevice) {
      await this.options.transport.revokeDevice(deviceId);
    } else {
      this.sendControlFrame({
        type: "device_revoke_req",
        device_id: deviceId,
      });
    }
    this.setState({
      pairedDevices: this.state.pairedDevices.map((d) =>
        d.device_id === deviceId ? { ...d, revoked: true } : d,
      ),
    });
  }

  dismissBanner(bannerId: string): void {
    this.setState({
      banners: this.state.banners.filter((b) => b.id !== bannerId),
    });
  }

  /** Exposed for deterministic unit tests and inbound decrypted event dispatch. */
  applyEvent(event: ControlPlaneEvent): void {
    switch (event.type) {
      case "inbox_snapshot": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const cursor = this.advanceCursor(event.host_epoch, event.seq, true);
        this.setState({
          ...cursor,
          resyncing: false,
          sessions: [...event.sessions],
          openTickets: [...event.open_tickets],
          probeGaps: [...event.probe_gaps],
          ptyGrants: event.pty_grants
            ? Object.fromEntries(event.pty_grants.map((g) => [g.session_key, g]))
            : this.state.ptyGrants,
          pairedDevices: event.paired_devices
            ? [...event.paired_devices]
            : this.state.pairedDevices,
        });
        break;
      }

      case "session_delta": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const existingIdx = this.state.sessions.findIndex(
          (s) => s.session_key === event.session.session_key,
        );
        const nextSessions = [...this.state.sessions];
        if (existingIdx >= 0) {
          nextSessions[existingIdx] = event.session;
        } else {
          nextSessions.push(event.session);
        }
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          sessions: nextSessions,
        });
        break;
      }

      case "approval_created": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const filtered = this.state.openTickets.filter(
          (t) => t.ticket_id !== event.ticket.ticket_id,
        );
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          openTickets: [event.ticket, ...filtered],
        });
        break;
      }

      case "approval_resolved": {
        if (event.host_epoch !== undefined && event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const remaining = this.state.openTickets.filter((t) => t.ticket_id !== event.ticket_id);
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          openTickets: remaining,
        });
        if (event.outcome === "not_applied") {
          this.pushBanner({
            severity: "warning",
            kind: "not_applied",
            title: "Decision Not Applied",
            message:
              event.reason ??
              `Ticket ${event.ticket_id} was already cancelled or handled locally on desktop (user returned or pressed Esc/Ctrl-C).`,
            ticket_id: event.ticket_id,
          });
        }
        break;
      }

      case "steering_expired": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
        });
        this.pushBanner({
          severity: "warning",
          kind: "steering_expired",
          title: "Queued Steering Expired",
          message: event.message,
          session_key: event.session_key,
        });
        break;
      }

      case "pty_consent_granted": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          ptyGrants: {
            ...this.state.ptyGrants,
            [event.grant.session_key]: event.grant,
          },
        });
        break;
      }

      case "pty_consent_revoked": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const nextGrants = { ...this.state.ptyGrants };
        delete nextGrants[event.session_key];
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          ptyGrants: nextGrants,
        });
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
        for (const listener of this.ptyOutputListeners) {
          listener(event.session_key, event.chunk_b64);
        }
        break;
      }

      case "cursor_gap": {
        if (event.current_epoch < this.state.hostEpoch) {
          return;
        }
        const epochChanged =
          event.current_epoch > this.state.hostEpoch ||
          (this.activeTunnelEpoch !== null && event.current_epoch !== this.activeTunnelEpoch);

        if (epochChanged) {
          // Host restarted or advanced its Noise epoch: reset sequence cursor and
          // re-handshake Noise IK on `<host_id>:<current_epoch>` with zero backoff.
          this.setState({
            hostEpoch: event.current_epoch,
            lastSeq: 0,
            resyncing: true,
          });
          this.pushBanner({
            severity: "info",
            kind: "cursor_gap",
            title: "Resyncing Control Plane",
            message: `Host epoch advanced to ${event.current_epoch} (oldest available seq ${event.oldest_available_seq}, latest ${event.latest_seq}); re-handshaking Noise IK session.`,
          });
          if (this.tunnel && !this.closedByUser && this.state.connectionState !== "revoked") {
            this.reconnectAttempt = 0;
            this.connect();
          }
          break;
        }

        // Opus R6: Relay ring dropped frames within the same epoch; request authoritative inbox_snapshot.
        this.setState({
          hostEpoch: event.current_epoch,
          resyncing: true,
        });
        this.pushBanner({
          severity: "info",
          kind: "cursor_gap",
          title: "Resyncing Control Plane",
          message: `Cursor gap detected (oldest available seq ${event.oldest_available_seq}, latest ${event.latest_seq}); requesting full inbox_snapshot from host.`,
        });
        this.requestInboxSnapshot();
        break;
      }

      case "revocation_list_update": {
        const revokedSet = new Set(event.revocation_list.revoked_device_ids);
        if (revokedSet.has(this.options.deviceId)) {
          this.handleRevocationOrDowngrade(
            `This device was revoked (SignedRevocationList v${event.revocation_list.version}).`,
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
        this.sendControlFrame({
          type: "pong",
          ts_ms: event.ts_ms,
        });
        break;
      }

      case "pong": {
        if (this.tunnel) {
          this.recordInboundActivity(this.tunnel);
        }
        break;
      }

      case "approval_decide":
      case "steering_preview_resp":
      case "steering_confirm_resp":
      case "snapshot_resync_req":
        break;
    }
  }

  private handleRawMessage(raw: string): void {
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return;
    }
    if (parsed && typeof parsed === "object" && "type" in parsed) {
      this.applyEvent(parsed as ControlPlaneEvent);
    }
  }

  private handleRevocationOrDowngrade(reason: string): void {
    this.closedByUser = true;
    this.clearReconnectTimer();
    this.clearHeartbeatTimers();
    this.detachAndCloseTunnel(1000, "revoked");
    this.setState({
      connectionState: "revoked",
      resyncing: false,
      openTickets: [],
      ptyGrants: {},
    });
    this.pushBanner({
      severity: "error",
      kind: "revoked",
      title: "Remote Control Disconnected",
      message: reason,
    });
  }

  private advanceCursor(
    eventEpoch: number | undefined,
    eventSeq: number | undefined,
    authoritative = false,
  ): { hostEpoch: number; lastSeq: number } {
    if (eventEpoch !== undefined && eventEpoch > this.state.hostEpoch) {
      return {
        hostEpoch: eventEpoch,
        lastSeq: eventSeq ?? 0,
      };
    }
    if (eventEpoch !== undefined && eventEpoch < this.state.hostEpoch) {
      return {
        hostEpoch: this.state.hostEpoch,
        lastSeq: this.state.lastSeq,
      };
    }
    if (eventSeq === undefined) {
      return {
        hostEpoch: this.state.hostEpoch,
        lastSeq: this.state.lastSeq,
      };
    }
    return {
      hostEpoch: this.state.hostEpoch,
      lastSeq: authoritative ? eventSeq : Math.max(this.state.lastSeq, eventSeq),
    };
  }

  private detachAndCloseTunnel(code: number, reason: string): void {
    const existing = this.tunnel;
    this.tunnel = null;
    this.activeTunnelEpoch = null;
    existing?.close(code, reason);
  }

  private recordInboundActivity(socket: EncryptedTunnelSocket): void {
    if (this.tunnel !== socket) return;
    this.lastInboundAtMs = this.now();
    this.clearLivenessTimer();
    if (this.state.connectionState === "connected") {
      this.scheduleNextHeartbeat(socket);
    }
  }

  private scheduleNextHeartbeat(socket: EncryptedTunnelSocket): void {
    this.clearHeartbeatTimer();
    this.heartbeatTimer = this.scheduleTimer(() => {
      this.heartbeatTimer = null;
      if (this.tunnel !== socket || this.state.connectionState !== "connected") {
        return;
      }
      this.sendHeartbeatPing(socket);
    }, this.heartbeatIntervalMs);
  }

  private sendHeartbeatPing(socket: EncryptedTunnelSocket): void {
    if (this.tunnel !== socket || this.state.connectionState !== "connected") {
      return;
    }
    this.clearHeartbeatTimer();
    this.sendControlFrame({
      type: "ping",
      ts_ms: this.now(),
    });
    if (this.livenessTimer === null) {
      this.livenessTimer = this.scheduleTimer(() => {
        this.livenessTimer = null;
        if (this.tunnel !== socket) {
          return;
        }
        this.clearHeartbeatTimers();
        this.detachAndCloseTunnel(4000, "heartbeat_timeout");
        this.setState({ connectionState: "disconnected", resyncing: false });
        if (!this.closedByUser) {
          this.scheduleReconnect();
        }
      }, this.livenessTimeoutMs);
    }
  }

  private clearHeartbeatTimer(): void {
    if (this.heartbeatTimer !== null) {
      this.clearTimer(this.heartbeatTimer);
      this.heartbeatTimer = null;
    }
  }

  private clearLivenessTimer(): void {
    if (this.livenessTimer !== null) {
      this.clearTimer(this.livenessTimer);
      this.livenessTimer = null;
    }
  }

  private clearHeartbeatTimers(): void {
    this.clearHeartbeatTimer();
    this.clearLivenessTimer();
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
    const banner: BannerAlert = {
      ...input,
      id: `banner-${this.bannerCounter}`,
      created_at_ms: this.now(),
    };
    this.setState({
      banners: [banner, ...this.state.banners].slice(0, 10),
    });
  }

  private setState(partial: Partial<ControlPlaneState>): void {
    this.state = { ...this.state, ...partial };
    for (const listener of this.listeners) {
      listener(this.state);
    }
  }
}
