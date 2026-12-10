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
  type DevicePublicKeys,
  type PairedDeviceInfo,
  type PairingQrPayload,
  type ProbeGap,
  type PtyConsentGrant,
  type SessionSnapshot,
  type SignedApprovalDecision,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
} from "../protocol/types";
import {
  ApprovalResolutionLedger,
  classifyApprovalResolutionSource,
  type ApprovalResolutionRecord,
} from "./ApprovalResolutionLedger";
import {
  isActiveOutboxStatus,
  MutationOutbox,
  type ApprovalOutboxItem,
  type KeyValueStorage,
  type MutationOutboxItem,
  type OutboxItemKind,
  type OutboxItemStatus,
  type SteeringOutboxItem,
} from "./MutationOutbox";
import { assertSecureRelayUrl, TunnelDisconnectedError } from "./noiseRelayTransport";

export {
  RECONNECT_MIN_MS,
  RECONNECT_MAX_MS,
  TunnelDisconnectedError,
  type ApprovalOutboxItem,
  type ApprovalResolutionRecord,
  type KeyValueStorage,
  type MutationOutboxItem,
  type OutboxItemKind,
  type OutboxItemStatus,
  type SteeringOutboxItem,
};
export const RELAY_CLOSE_REVOKED_OR_DOWNGRADED = WS_CLOSE_REVOKED;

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
  readonly outbox: readonly MutationOutboxItem[];
  readonly approvalResolutions: Readonly<Record<string, ApprovalResolutionRecord>>;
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
  readonly storage?: KeyValueStorage;
  readonly outboxStorageKey?: string;
  readonly approvalLedgerStorageKey?: string;
  readonly requestTimeoutMs?: number;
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
 * - Durable idempotent `MutationOutbox` for signed steering & approvals with host reconciliation
 * - Bounded persisted `ApprovalResolutionLedger` distinguishing mobile-confirmed vs desktop outcomes
 * - Fail-closed `sendControlFrame`, `previewSteering`, `sendPtyInput`, `revokeDevice`, and pairing
 * - Immediate eviction & zero-reconnect on relay close `4003` or `revocation_list_update`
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
    outbox: [],
    approvalResolutions: {},
  };

  private tunnel: EncryptedTunnelSocket | null = null;
  private listeners = new Set<(state: ControlPlaneState) => void>();
  private ptyOutputListeners = new Set<(sessionKey: string, chunkB64: string) => void>();
  private reconnectAttempt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private closedByUser = false;
  private bannerCounter = 0;

  private readonly now: () => number;
  private readonly random: () => number;
  private readonly scheduleTimer: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  private readonly clearTimer: (id: ReturnType<typeof setTimeout>) => void;
  private readonly requestTimeoutMs: number;
  private readonly outbox: MutationOutbox;
  private readonly approvalLedger: ApprovalResolutionLedger;

  private pendingPreviewRequests = new Map<
    string,
    {
      resolve: (resp: SteeringPreviewResp) => void;
      reject: (err: Error) => void;
      timer: ReturnType<typeof setTimeout>;
    }
  >();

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
    this.requestTimeoutMs = options.requestTimeoutMs ?? 15_000;

    this.outbox = new MutationOutbox({
      storage: options.storage,
      storageKey: options.outboxStorageKey,
    });
    this.approvalLedger = new ApprovalResolutionLedger({
      storage: options.storage,
      storageKey: options.approvalLedgerStorageKey,
    });

    this.outbox.hydrate(() => this.syncDurableState());
    this.approvalLedger.hydrate(() => this.syncDurableState());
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
      // Pending outbox reconciliation happens strictly AFTER inbox_snapshot arrives.
      this.requestInboxSnapshot();
    };

    socket.onmessage = (event) => {
      this.handleRawMessage(event.data);
    };

    socket.onclose = (event) => {
      this.tunnel = null;
      this.rejectPendingPreviews("Tunnel disconnected while awaiting steering_preview_resp.");
      if (event.code === RELAY_CLOSE_REVOKED_OR_DOWNGRADED) {
        this.handleRevocationOrDowngrade(
          event.reason || "Device revoked or remote_control entitlement downgraded (close 4003).",
        );
        return;
      }
      const expired = this.outbox.transitionPendingOnDisconnect(this.now());
      this.setState({
        connectionState: "disconnected",
        resyncing: false,
        outbox: this.outbox.list(),
      });
      this.notifyExpiredOutboxItems(expired);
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
    this.rejectPendingPreviews("Tunnel disconnected by operator.");
    this.tunnel?.close(1000, "client_disconnect");
    this.tunnel = null;
    if (this.state.connectionState !== "revoked") {
      const expired = this.outbox.transitionPendingOnDisconnect(this.now());
      this.setState({
        connectionState: "disconnected",
        resyncing: false,
        outbox: this.outbox.list(),
      });
      this.notifyExpiredOutboxItems(expired);
    }
  }

  requestInboxSnapshot(): void {
    this.sendControlFrame({
      type: "snapshot_resync_req",
      after_epoch: this.state.hostEpoch,
      after_seq: this.state.lastSeq,
    });
    this.setState({ resyncing: true });
  }

  /**
   * Persists a hardware-signed P-256 `approval_decide` envelope in the durable outbox
   * and dispatches it when connected, or keeps it in `awaiting_reconnect` if offline.
   * Enforces Opus P0-4 before serialization (rejects `updatedInput`/`updatedPermissions`).
   */
  submitApprovalDecision(signedDecision: SignedApprovalDecision): ApprovalOutboxItem {
    assertValidSignedApprovalDecision(signedDecision);
    const nowMs = this.now();
    const nowSec = Math.floor(nowMs / 1000);
    if (nowSec >= signedDecision.expires_at) {
      const expiredItem = this.outbox.enqueueApproval(
        signedDecision,
        "expired",
        nowMs,
        "Signed approval decision expired before dispatch.",
      );
      this.syncDurableState();
      this.notifyExpiredOutboxItems([expiredItem]);
      throw new Error(
        `Signed approval decision for ticket ${signedDecision.ticket_id} has expired.`,
      );
    }

    if (!this.isConnected()) {
      const queued = this.outbox.enqueueApproval(
        signedDecision,
        "awaiting_reconnect",
        nowMs,
      );
      this.syncDurableState();
      return queued;
    }

    const pending = this.outbox.enqueueApproval(signedDecision, "pending_host", nowMs);
    this.syncDurableState();
    try {
      this.sendControlFrame({
        type: "approval_decide",
        decision: signedDecision,
      });
    } catch (err) {
      if (err instanceof TunnelDisconnectedError) {
        const downgraded =
          (this.outbox.markAwaitingReconnect(
            "approval",
            signedDecision.ticket_id,
            this.now(),
          ) as ApprovalOutboxItem | undefined) ?? pending;
        this.syncDurableState();
        return downgraded;
      }
      throw err;
    }
    return pending;
  }

  /**
   * Requests a live steering delivery-route preview from the host.
   * Fails closed immediately when disconnected; never uses local heuristics.
   */
  async previewSteering(req: SteeringPreviewReq): Promise<SteeringPreviewResp> {
    if (!this.isConnected()) {
      throw new TunnelDisconnectedError(
        "Cannot preview steering route while tunnel is disconnected.",
        this.state.connectionState,
      );
    }
    if (this.options.transport.previewSteering) {
      return this.options.transport.previewSteering(req);
    }
    return new Promise<SteeringPreviewResp>((resolve, reject) => {
      const timer = this.scheduleTimer(() => {
        this.pendingPreviewRequests.delete(req.request_id);
        reject(
          new Error(
            `Timed out waiting for host steering_preview_resp (${req.request_id}).`,
          ),
        );
      }, this.requestTimeoutMs);
      this.pendingPreviewRequests.set(req.request_id, { resolve, reject, timer });
      try {
        this.sendControlFrame({
          type: "steering_preview_req",
          ...req,
        });
      } catch (err) {
        this.clearTimer(timer);
        this.pendingPreviewRequests.delete(req.request_id);
        reject(err instanceof Error ? err : new Error(String(err)));
      }
    });
  }

  /**
   * Persists a hardware P-256 signed steering confirmation in the durable outbox and
   * dispatches it when connected, or retains it in `awaiting_reconnect` if offline.
   * Never fabricates local success receipts; resolves only on host `steering_confirm_resp`.
   */
  async confirmSteering(req: SteeringConfirmReq): Promise<SteeringOutboxItem> {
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

    const nowMs = this.now();
    const nowSec = Math.floor(nowMs / 1000);
    if (nowSec >= req.signed.expires_at) {
      const expiredItem = this.outbox.enqueueSteering(
        req,
        "expired",
        nowMs,
        "Signed steering confirmation expired before dispatch.",
      );
      this.syncDurableState();
      this.notifyExpiredOutboxItems([expiredItem]);
      throw new Error(
        `Signed steering confirmation (${req.request_id}) has expired.`,
      );
    }

    if (!this.isConnected()) {
      const queued = this.outbox.enqueueSteering(req, "awaiting_reconnect", nowMs);
      this.syncDurableState();
      return queued;
    }

    const pending = this.outbox.enqueueSteering(req, "pending_host", nowMs);
    this.syncDurableState();
    return this.dispatchSteeringConfirm(req, pending);
  }

  cancelOutboxItem(kind: OutboxItemKind, id: string): boolean {
    const cancelled = this.outbox.cancel(kind, id, this.now());
    if (cancelled) {
      this.syncDurableState();
    }
    return cancelled;
  }

  async retryOutboxItem(
    kind: OutboxItemKind,
    id: string,
  ): Promise<MutationOutboxItem | null> {
    const expired = this.outbox.purgeExpired(this.now());
    if (expired.length > 0) {
      this.syncDurableState();
      this.notifyExpiredOutboxItems(expired);
    }

    const item =
      kind === "steering" ? this.outbox.getSteering(id) : this.outbox.getApproval(id);
    if (!item || item.status !== "awaiting_reconnect") {
      return item ?? null;
    }

    if (!this.isConnected()) {
      if (this.state.connectionState === "disconnected") {
        this.connect();
      }
      return item;
    }

    const pending = this.outbox.markPendingHost(kind, id, this.now());
    this.syncDurableState();
    if (!pending) return null;

    if (pending.kind === "steering") {
      return this.dispatchSteeringConfirm(
        {
          request_id: pending.request_id,
          session_key: pending.session_key,
          expect_route: pending.expect_route,
          text: pending.text,
          confirm_token: pending.confirm_token,
          signed: pending.signed,
        },
        pending,
      );
    }

    try {
      this.sendControlFrame({
        type: "approval_decide",
        decision: pending.signed,
      });
    } catch (err) {
      if (err instanceof TunnelDisconnectedError) {
        const downgraded = this.outbox.markAwaitingReconnect(
          "approval",
          pending.ticket_id,
          this.now(),
        );
        this.syncDurableState();
        return downgraded ?? pending;
      }
      throw err;
    }
    return pending;
  }

  /**
   * Sends PTY input ONLY when Opus P0-7 Desktop time-boxed consent + local biometric step-up
   * are both valid AND the tunnel is connected. Fails closed otherwise; never queued offline.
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

  /**
   * Revokes a paired device via signed relay REST endpoint.
   * Fails closed when offline/unreachable and never mutates local `pairedDevices` optimistically.
   */
  async revokeDevice(deviceId: string): Promise<void> {
    const trimmed = deviceId.trim();
    if (!trimmed) {
      throw new Error("Device revocation requires a non-empty device_id.");
    }
    if (this.options.transport.revokeDevice) {
      await this.options.transport.revokeDevice(trimmed);
    } else if (this.options.transport.fetchJson) {
      await this.options.transport.fetchJson<void>(
        "DELETE",
        `/v1/devices/${encodeURIComponent(trimmed)}`,
      );
    } else {
      throw new Error(
        "Fail-closed: Signed relay REST revocation endpoint is unavailable on this transport.",
      );
    }
    // Wait for authoritative `revocation_list_update` or `inbox_snapshot` to update `pairedDevices`.
    if (this.isConnected()) {
      this.requestInboxSnapshot();
    }
  }

  /**
   * Completes mobile device enrollment against the signed relay REST API.
   * Fails closed on missing keys, expired QR payload, insecure URL, or offline relay.
   */
  async enrollPairedDevice(
    payload: PairingQrPayload,
    deviceKeys: DevicePublicKeys | null,
  ): Promise<{ readonly device_id: string; readonly host_id: string }> {
    if (!deviceKeys || !deviceKeys.device_id || deviceKeys.device_id === "mobile-pending") {
      throw new Error(
        "Fail-closed: Hardware device keys must be initialized before pairing enrollment.",
      );
    }
    assertSecureRelayUrl(payload.relay_url);
    if (this.now() >= payload.expires_at_ms) {
      throw new Error(
        "Pairing QR code has expired. Generate a fresh pairing QR on Waylode Desktop.",
      );
    }
    if (!this.options.transport.fetchJson) {
      throw new Error(
        "Fail-closed: Signed relay REST transport is unavailable for pairing enrollment.",
      );
    }
    const resp = await this.options.transport.fetchJson<{ device_id?: string }>(
      "POST",
      "/v1/devices",
      {
        name: "Waylode Mobile",
        kind: "mobile",
        ed25519_public_key: deviceKeys.ed25519_pub_b64,
        x25519_public_key: deviceKeys.x25519_pub_b64,
        approval_pub_p256_b64: deviceKeys.approval_pub_p256_b64,
        host_id: payload.host_id,
        pairing_token: payload.pairing_token,
      },
    );
    return {
      device_id: resp?.device_id ?? deviceKeys.device_id,
      host_id: payload.host_id,
    };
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
          hostEpoch: event.host_epoch,
          lastSeq: event.seq,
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
        this.reconcileOutboxAfterSnapshot(event.open_tickets);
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
          hostEpoch: event.host_epoch,
          lastSeq: Math.max(this.state.lastSeq, event.seq),
          sessions: nextSessions,
        });
        break;
      }

      case "approval_created": {
        const filtered = this.state.openTickets.filter(
          (t) => t.ticket_id !== event.ticket.ticket_id,
        );
        this.setState({
          hostEpoch: event.host_epoch,
          lastSeq: Math.max(this.state.lastSeq, event.seq),
          openTickets: [event.ticket, ...filtered],
        });
        break;
      }

      case "approval_resolved": {
        const existingOutbox = this.outbox.getApproval(event.ticket_id);
        const hadPendingMobileDecision = Boolean(
          existingOutbox && isActiveOutboxStatus(existingOutbox.status),
        );
        this.outbox.resolveApproval(event, this.now());

        const source = classifyApprovalResolutionSource({
          event,
          localDeviceId: this.options.deviceId,
          hadPendingMobileDecision,
        });
        this.approvalLedger.record({
          ticket_id: event.ticket_id,
          host_id: event.host_id,
          outcome: event.outcome,
          applied_decision: event.applied_decision,
          resolved_by: event.resolved_by,
          reason: event.reason,
          resolved_at: event.resolved_at,
          source,
          mobile_decision_attempted: existingOutbox?.decision,
          recorded_at_ms: this.now(),
        });

        const remaining = this.state.openTickets.filter((t) => t.ticket_id !== event.ticket_id);
        this.setState({
          hostEpoch: event.host_epoch ?? this.state.hostEpoch,
          lastSeq:
            event.seq !== undefined
              ? Math.max(this.state.lastSeq, event.seq)
              : this.state.lastSeq,
          openTickets: remaining,
          outbox: this.outbox.list(),
          approvalResolutions: this.approvalLedger.toRecordMap(),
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

      case "steering_preview_resp": {
        const resp = event.payload ?? event.resp;
        if (resp?.request_id) {
          const pending = this.pendingPreviewRequests.get(resp.request_id);
          if (pending) {
            this.clearTimer(pending.timer);
            this.pendingPreviewRequests.delete(resp.request_id);
            pending.resolve(resp);
          }
        }
        break;
      }

      case "steering_confirm_resp": {
        const resp = event.payload ?? event.resp;
        if (resp?.request_id) {
          const resolved = this.outbox.resolveSteering(resp, this.now());
          if (resolved) {
            this.syncDurableState();
          }
        }
        break;
      }

      case "steering_expired": {
        const existingSteer = this.outbox.getSteering(event.request_id);
        if (existingSteer && isActiveOutboxStatus(existingSteer.status)) {
          this.outbox.resolveSteering(
            {
              request_id: event.request_id,
              session_key: event.session_key,
              status: "expired",
              reason: event.message,
            },
            this.now(),
          );
        }
        this.setState({
          hostEpoch: event.host_epoch,
          lastSeq: Math.max(this.state.lastSeq, event.seq),
          outbox: this.outbox.list(),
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
        this.setState({
          hostEpoch: event.host_epoch,
          lastSeq: Math.max(this.state.lastSeq, event.seq),
          ptyGrants: {
            ...this.state.ptyGrants,
            [event.grant.session_key]: event.grant,
          },
        });
        break;
      }

      case "pty_consent_revoked": {
        const nextGrants = { ...this.state.ptyGrants };
        delete nextGrants[event.session_key];
        this.setState({
          hostEpoch: event.host_epoch,
          lastSeq: Math.max(this.state.lastSeq, event.seq),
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
        if (this.isConnected()) {
          this.requestInboxSnapshot();
        }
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

      case "approval_decide":
      case "snapshot_resync_req":
      case "ping":
      case "pong":
        break;
    }
  }

  private async dispatchSteeringConfirm(
    req: SteeringConfirmReq,
    pendingItem: SteeringOutboxItem,
  ): Promise<SteeringOutboxItem> {
    if (this.options.transport.confirmSteering) {
      try {
        const resp = await this.options.transport.confirmSteering(req);
        const resolved = this.outbox.resolveSteering(resp, this.now());
        this.syncDurableState();
        return resolved ?? this.outbox.getSteering(req.request_id) ?? pendingItem;
      } catch (err) {
        const nowMs = this.now();
        if (Math.floor(nowMs / 1000) >= req.signed.expires_at) {
          const expired = this.outbox.purgeExpired(nowMs);
          this.syncDurableState();
          this.notifyExpiredOutboxItems(expired);
          return this.outbox.getSteering(req.request_id) ?? pendingItem;
        }
        if (err instanceof TunnelDisconnectedError || !this.isConnected()) {
          const downgraded = this.outbox.markAwaitingReconnect(
            "steering",
            req.request_id,
            nowMs,
          ) as SteeringOutboxItem | undefined;
          this.syncDurableState();
          return downgraded ?? pendingItem;
        }
        const downgraded = this.outbox.markAwaitingReconnect(
          "steering",
          req.request_id,
          nowMs,
          err instanceof Error ? err.message : String(err),
        ) as SteeringOutboxItem | undefined;
        this.syncDurableState();
        return downgraded ?? pendingItem;
      }
    }

    try {
      this.sendControlFrame({
        type: "steering_confirm_req",
        ...req,
      });
    } catch (err) {
      if (err instanceof TunnelDisconnectedError) {
        const downgraded = this.outbox.markAwaitingReconnect(
          "steering",
          req.request_id,
          this.now(),
        ) as SteeringOutboxItem | undefined;
        this.syncDurableState();
        return downgraded ?? pendingItem;
      }
      throw err;
    }
    return this.outbox.getSteering(req.request_id) ?? pendingItem;
  }

  private reconcileOutboxAfterSnapshot(openTickets: readonly ApprovalTicket[]): void {
    const nowMs = this.now();
    const newlyExpired = this.outbox.purgeExpired(nowMs);
    const openTicketIds = new Set(openTickets.map((t) => t.ticket_id));
    const replayable = this.outbox.getReplayable(nowMs);
    const supersededBanners: Array<{ ticketId: string; message: string }> = [];

    for (const item of replayable) {
      if (item.kind === "approval") {
        if (!openTicketIds.has(item.ticket_id)) {
          const reason =
            "Ticket was already resolved or closed on desktop while this device was disconnected.";
          this.outbox.markApprovalSuperseded(item.ticket_id, reason, nowMs);
          if (!this.approvalLedger.get(item.ticket_id)) {
            this.approvalLedger.record({
              ticket_id: item.ticket_id,
              host_id: item.host_id,
              outcome: "not_applied",
              reason,
              resolved_at: Math.floor(nowMs / 1000),
              source: "desktop_superseded",
              mobile_decision_attempted: item.decision,
              recorded_at_ms: nowMs,
            });
          }
          supersededBanners.push({ ticketId: item.ticket_id, message: reason });
          continue;
        }
        if (this.isConnected()) {
          this.outbox.markPendingHost("approval", item.ticket_id, nowMs);
          try {
            this.sendControlFrame({
              type: "approval_decide",
              decision: item.signed,
            });
          } catch (err) {
            if (err instanceof TunnelDisconnectedError) {
              this.outbox.markAwaitingReconnect("approval", item.ticket_id, this.now());
            }
          }
        }
      } else if (item.kind === "steering") {
        if (this.isConnected()) {
          const pending = this.outbox.markPendingHost(
            "steering",
            item.request_id,
            nowMs,
          ) as SteeringOutboxItem | undefined;
          if (pending) {
            void this.dispatchSteeringConfirm(
              {
                request_id: pending.request_id,
                session_key: pending.session_key,
                expect_route: pending.expect_route,
                text: pending.text,
                confirm_token: pending.confirm_token,
                signed: pending.signed,
              },
              pending,
            );
          }
        }
      }
    }

    this.syncDurableState();
    this.notifyExpiredOutboxItems(newlyExpired);
    for (const sup of supersededBanners) {
      this.pushBanner({
        severity: "warning",
        kind: "not_applied",
        title: "Decision Superseded on Desktop",
        message: sup.message,
        ticket_id: sup.ticketId,
      });
    }
  }

  private notifyExpiredOutboxItems(items: readonly MutationOutboxItem[]): void {
    for (const item of items) {
      if (item.kind === "steering") {
        this.pushBanner({
          severity: "warning",
          kind: "outbox_expired",
          title: "Signed Steering Expired Before Reconnect",
          message: `Steering request ${item.request_id} expired before the tunnel reconnected and was not sent.`,
          session_key: item.session_key,
        });
      } else {
        this.pushBanner({
          severity: "warning",
          kind: "outbox_expired",
          title: "Signed Approval Expired Before Reconnect",
          message: `Signed approval for ticket ${item.ticket_id} expired before the tunnel reconnected and was not sent.`,
          ticket_id: item.ticket_id,
        });
      }
    }
  }

  private rejectPendingPreviews(reason: string): void {
    const err = new TunnelDisconnectedError(reason, "disconnected");
    for (const [reqId, pending] of this.pendingPreviewRequests.entries()) {
      this.clearTimer(pending.timer);
      this.pendingPreviewRequests.delete(reqId);
      pending.reject(err);
    }
  }

  private isConnected(): boolean {
    return Boolean(this.tunnel) && this.state.connectionState === "connected";
  }

  private syncDurableState(): void {
    this.setState({
      outbox: this.outbox.list(),
      approvalResolutions: this.approvalLedger.toRecordMap(),
    });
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
    this.rejectPendingPreviews(reason);
    this.tunnel?.close(1000, "revoked");
    this.tunnel = null;
    this.outbox.rejectAllActive(reason, this.now());
    this.setState({
      connectionState: "revoked",
      resyncing: false,
      openTickets: [],
      ptyGrants: {},
      outbox: this.outbox.list(),
    });
    this.pushBanner({
      severity: "error",
      kind: "revoked",
      title: "Remote Control Disconnected",
      message: reason,
    });
  }

  private sendControlFrame(payload: Record<string, unknown>): void {
    if (!this.tunnel || this.state.connectionState !== "connected") {
      throw new TunnelDisconnectedError(
        `Cannot send control frame "${String(payload.type ?? "unknown")}" while tunnel is ${this.state.connectionState}.`,
        this.state.connectionState,
      );
    }
    this.tunnel.sendEncryptedEvent(payload);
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
