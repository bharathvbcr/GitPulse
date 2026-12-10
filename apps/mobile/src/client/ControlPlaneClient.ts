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
  type MobileSessionSnapshot,
  type PairedDeviceInfo,
  type ProbeGap,
  type PtyConsentGrant,
  type SignedApprovalDecision,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
} from "../protocol/types";
import { assertSecureRelayUrl } from "./noiseRelayTransport";

export { RECONNECT_MIN_MS, RECONNECT_MAX_MS };
export const RELAY_CLOSE_REVOKED_OR_DOWNGRADED = WS_CLOSE_REVOKED;
export const STEERING_RPC_TIMEOUT_MS = 15_000;

export type ConnectionState =
  | "disconnected"
  | "connecting"
  | "handshaking"
  | "connected"
  | "revoked";

export interface ControlPlaneState {
  readonly connectionState: ConnectionState;
  readonly hostId: string | null;
  readonly hostEpoch: number;
  readonly lastSeq: number;
  readonly resyncing: boolean;
  readonly sessions: readonly MobileSessionSnapshot[];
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
  readonly steeringTimeoutMs?: number;
}

interface PendingSteeringRequest<T> {
  readonly resolve: (resp: T) => void;
  readonly reject: (err: Error) => void;
  readonly timer: ReturnType<typeof setTimeout>;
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
    hostId: null,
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
  private listeners = new Set<(state: ControlPlaneState) => void>();
  private ptyOutputListeners = new Set<(sessionKey: string, chunkB64: string) => void>();
  private pendingSteeringPreviews = new Map<string, PendingSteeringRequest<SteeringPreviewResp>>();
  private pendingSteeringConfirms = new Map<string, PendingSteeringRequest<SteeringConfirmResp>>();
  private reconnectAttempt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private closedByUser = false;
  private bannerCounter = 0;
  private resyncCounter = 0;

  private readonly now: () => number;
  private readonly random: () => number;
  private readonly scheduleTimer: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  private readonly clearTimer: (id: ReturnType<typeof setTimeout>) => void;
  private readonly steeringTimeoutMs: number;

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
    this.steeringTimeoutMs = options.steeringTimeoutMs ?? STEERING_RPC_TIMEOUT_MS;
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

  setPtyConsentGrant(grant: PtyConsentGrant): void {
    this.setState({
      ptyGrants: {
        ...this.state.ptyGrants,
        [grant.session_key]: grant,
      },
    });
  }

  clearPtyConsentGrant(sessionKey: string): void {
    const nextGrants = { ...this.state.ptyGrants };
    delete nextGrants[sessionKey];
    this.setState({ ptyGrants: nextGrants });
  }

  setPairedDevices(devices: readonly PairedDeviceInfo[]): void {
    this.setState({ pairedDevices: [...devices] });
  }

  connect(): void {
    if (this.state.connectionState === "revoked") {
      return;
    }
    assertSecureRelayUrl(this.options.relayWsBaseUrl);
    this.closedByUser = false;
    this.clearReconnectTimer();

    const parsed = assertSecureRelayUrl(this.options.relayWsBaseUrl);
    const basePath = parsed.pathname && parsed.pathname !== "/" ? parsed.pathname : "/v1/tunnel/ws";
    const existingQuery = parsed.search ? parsed.search.slice(1) : "";
    const queryPrefix = existingQuery ? `${existingQuery}&` : "";
    const requestUri = `${basePath}?${queryPrefix}role=client&after_epoch=${this.state.hostEpoch}&after_seq=${this.state.lastSeq}`;

    this.setState({ connectionState: "connecting" });
    const socket = this.options.transport.connectEncrypted(requestUri);
    this.tunnel = socket;

    socket.onopen = () => {
      this.reconnectAttempt = 0;
      this.setState({ connectionState: "connected" });
      // Opus R6: Host is source of truth; request full inbox_snapshot on connect/reconnect.
      this.requestInboxSnapshot();
    };

    socket.onmessage = (event) => {
      this.handleRawMessage(event.data);
    };

    socket.onclose = (event) => {
      this.tunnel = null;
      this.rejectPendingSteering(
        event.reason || `Tunnel closed (code ${event.code}) before steering response arrived.`,
      );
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
      // onclose handles backoff & resync
    };
  }

  disconnect(): void {
    this.closedByUser = true;
    this.clearReconnectTimer();
    this.rejectPendingSteering("Tunnel disconnected before steering response arrived.");
    this.tunnel?.close(1000, "client_disconnect");
    this.tunnel = null;
    if (this.state.connectionState !== "revoked") {
      this.setState({ connectionState: "disconnected", resyncing: false });
    }
  }

  requestInboxSnapshot(): void {
    this.resyncCounter += 1;
    const requestId = `resync-${this.now()}-${this.resyncCounter}`;
    this.setState({ resyncing: true });
    this.sendControlFrame({
      type: "snapshot_resync_req",
      request_id: requestId,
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
    if (!req.request_id || req.request_id.trim().length === 0) {
      throw new Error("Steering preview requires an idempotent request_id.");
    }
    if (this.options.transport.previewSteering) {
      return this.options.transport.previewSteering(req);
    }
    if (!this.tunnel || this.state.connectionState !== "connected") {
      throw new Error("Cannot preview steering: encrypted tunnel is not connected.");
    }
    if (this.pendingSteeringPreviews.has(req.request_id)) {
      throw new Error(`Steering preview request already in flight: ${req.request_id}`);
    }

    return new Promise<SteeringPreviewResp>((resolve, reject) => {
      const timer = this.scheduleTimer(() => {
        if (this.pendingSteeringPreviews.delete(req.request_id)) {
          reject(new Error(`Steering preview timed out for request ${req.request_id}.`));
        }
      }, this.steeringTimeoutMs);

      this.pendingSteeringPreviews.set(req.request_id, { resolve, reject, timer });
      this.sendControlFrame({
        type: "steering_preview_req",
        req,
      });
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
    if (!this.tunnel || this.state.connectionState !== "connected") {
      throw new Error("Cannot confirm steering: encrypted tunnel is not connected.");
    }
    if (this.pendingSteeringConfirms.has(req.request_id)) {
      throw new Error(`Steering confirmation request already in flight: ${req.request_id}`);
    }

    return new Promise<SteeringConfirmResp>((resolve, reject) => {
      const timer = this.scheduleTimer(() => {
        if (this.pendingSteeringConfirms.delete(req.request_id)) {
          reject(new Error(`Steering confirmation timed out for request ${req.request_id}.`));
        }
      }, this.steeringTimeoutMs);

      this.pendingSteeringConfirms.set(req.request_id, { resolve, reject, timer });
      this.sendControlFrame({
        type: "steering_confirm_req",
        req,
      });
    });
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
      consent_grant_id: grant.audit_id,
      data_b64: dataB64,
    });
  }

  async revokeDevice(deviceId: string): Promise<void> {
    if (this.options.transport.revokeDevice) {
      await this.options.transport.revokeDevice(deviceId);
    } else if (this.options.transport.fetchJson) {
      await this.options.transport.fetchJson<void>(
        "DELETE",
        `/v1/devices/${encodeURIComponent(deviceId)}`,
      );
    } else {
      throw new Error(
        "Cannot revoke device: transport does not implement revokeDevice or fetchJson.",
      );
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
        this.setState({
          hostId: event.host_id,
          hostEpoch: event.host_epoch,
          lastSeq: event.seq,
          resyncing: false,
          sessions: [...event.sessions],
          openTickets: [...event.open_approvals],
        });
        break;
      }

      case "session_delta": {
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
          hostId: event.host_id,
          sessions: nextSessions,
        });
        break;
      }

      case "approval_created": {
        const filtered = this.state.openTickets.filter(
          (t) => t.ticket_id !== event.ticket.ticket_id,
        );
        this.setState({
          openTickets: [event.ticket, ...filtered],
        });
        break;
      }

      case "approval_resolved": {
        const { resolved } = event;
        const remaining = this.state.openTickets.filter((t) => t.ticket_id !== resolved.ticket_id);
        this.setState({
          openTickets: remaining,
        });
        if (resolved.outcome === "not_applied") {
          this.pushBanner({
            severity: "warning",
            kind: "not_applied",
            title: "Decision Not Applied",
            message:
              resolved.reason ??
              `Ticket ${resolved.ticket_id} was already cancelled or handled locally on desktop (user returned or pressed Esc/Ctrl-C).`,
            ticket_id: resolved.ticket_id,
          });
        }
        break;
      }

      case "steering_preview_resp": {
        const pending = this.pendingSteeringPreviews.get(event.resp.request_id);
        if (pending) {
          this.pendingSteeringPreviews.delete(event.resp.request_id);
          this.clearTimer(pending.timer);
          pending.resolve(event.resp);
        }
        break;
      }

      case "steering_confirm_resp": {
        const pending = this.pendingSteeringConfirms.get(event.resp.request_id);
        if (pending) {
          this.pendingSteeringConfirms.delete(event.resp.request_id);
          this.clearTimer(pending.timer);
          pending.resolve(event.resp);
        }
        break;
      }

      case "steering_expired": {
        this.pushBanner({
          severity: "warning",
          kind: "steering_expired",
          title: "Queued Steering Expired",
          message: `Queued steering request ${event.request_id} expired undelivered at ${new Date(event.expired_at * 1000).toISOString()}.`,
          session_key: event.session_key,
        });
        break;
      }

      case "pty_output": {
        for (const listener of this.ptyOutputListeners) {
          listener(event.session_key, event.data_b64);
        }
        break;
      }

      case "cursor_gap": {
        // Opus R6: Relay ring dropped frames; immediately request authoritative inbox_snapshot from host.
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

      case "approval_decide":
      case "steering_preview_req":
      case "steering_confirm_req":
      case "snapshot_resync_req":
      case "pty_input":
      case "ping":
      case "pong":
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
    this.rejectPendingSteering(reason);
    this.tunnel?.close(1000, "revoked");
    this.tunnel = null;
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

  private rejectPendingSteering(reason: string): void {
    const error = new Error(reason);
    for (const entry of this.pendingSteeringPreviews.values()) {
      this.clearTimer(entry.timer);
      entry.reject(error);
    }
    this.pendingSteeringPreviews.clear();

    for (const entry of this.pendingSteeringConfirms.values()) {
      this.clearTimer(entry.timer);
      entry.reject(error);
    }
    this.pendingSteeringConfirms.clear();
  }

  private sendControlFrame(payload: ControlPlaneEvent): void {
    if (!this.tunnel) {
      return;
    }
    this.tunnel.sendEncryptedEvent(payload as unknown as Record<string, unknown>);
  }

  private scheduleReconnect(): void {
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
