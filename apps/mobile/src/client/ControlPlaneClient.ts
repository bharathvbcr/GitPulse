import {
  ControlPlaneClient as CoreControlPlaneClient,
  computeReconnectDelayMs as coreComputeReconnectDelayMs,
  DEFAULT_RPC_TIMEOUT_MS,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  WS_CLOSE_REVOKED,
  type ConnectionState as CoreConnectionState,
  type ControlPlaneState as CoreControlPlaneState,
  type ControlPlaneTransport as CoreControlPlaneTransport,
  type TimerAdapter,
  type WebSocketLike,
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

export { DEFAULT_RPC_TIMEOUT_MS, RECONNECT_MIN_MS, RECONNECT_MAX_MS };
export const RELAY_CLOSE_REVOKED_OR_DOWNGRADED = WS_CLOSE_REVOKED;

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
  revokeDevice?(deviceId: string): Promise<void>;
}

export interface ControlPlaneClientOptions {
  readonly relayWsBaseUrl: string;
  readonly deviceId: string;
  readonly transport: ControlPlaneTransport;
  readonly rpcTimeoutMs?: number;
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

function mapCoreConnection(
  coreConnection: CoreConnectionState,
): { connectionState: ConnectionState; resyncing: boolean } {
  switch (coreConnection) {
    case "connected":
      return { connectionState: "connected", resyncing: false };
    case "resyncing":
      return { connectionState: "connected", resyncing: true };
    case "connecting":
      return { connectionState: "connecting", resyncing: false };
    case "revoked":
      return { connectionState: "revoked", resyncing: false };
    case "reconnecting":
    case "disconnected":
    default:
      return { connectionState: "disconnected", resyncing: false };
  }
}

function buildMobileRequestUri(relayWsBaseUrl: string, coreRequestUri: string): string {
  const parsed = assertSecureRelayUrl(relayWsBaseUrl);
  const basePath = parsed.pathname && parsed.pathname !== "/" ? parsed.pathname : "/v1/tunnel/ws";
  const existingQuery = parsed.search ? parsed.search.slice(1) : "";
  const coreQueryIdx = coreRequestUri.indexOf("?");
  const coreQuery = coreQueryIdx >= 0 ? coreRequestUri.slice(coreQueryIdx + 1) : "";
  const combinedQuery = [existingQuery, coreQuery].filter(Boolean).join("&");
  return combinedQuery ? `${basePath}?${combinedQuery}` : basePath;
}

function adaptEncryptedTunnelSocket(
  socket: EncryptedTunnelSocket,
  onTunnelOpened: () => void,
): WebSocketLike {
  return {
    send(data: string) {
      const parsed = JSON.parse(data) as Record<string, unknown>;
      socket.sendEncryptedEvent(parsed);
    },
    close(code?: number, reason?: string) {
      socket.close(code, reason);
    },
    onOpen(handler: () => void) {
      socket.onopen = () => {
        handler();
        onTunnelOpened();
      };
    },
    onMessage(handler: (data: string) => void) {
      socket.onmessage = (event) => {
        handler(event.data);
      };
    },
    onClose(handler: (code: number, reason: string) => void) {
      socket.onclose = (event) => {
        handler(event.code, event.reason ?? "");
      };
    },
    onError(handler: (error: unknown) => void) {
      socket.onerror = handler;
    },
  };
}

/**
 * Thin mobile adapter around `@waylode/core/client`'s `ControlPlaneClient`.
 *
 * Preserves all mobile security invariants:
 * - Fail-closed Noise `IK` E2EE transport (`noise_ik_gptf_v1`) and HTTPS/WSS enforcement.
 * - Opus P0-4 strict approval decision validation before serialization.
 * - Opus #23 P1 hardware P-256 `SignedSteeringConfirm` validation and envelope parity.
 * - Opus P0-7 read-only PTY defaults requiring Desktop consent + biometric step-up.
 * - Immediate eviction without reconnect on close code `4003` or self-revocation.
 */
export class ControlPlaneClient {
  private readonly core: CoreControlPlaneClient;
  private readonly now: () => number;
  private readonly listeners = new Set<(state: ControlPlaneState) => void>();
  private readonly ptyOutputListeners = new Set<(sessionKey: string, chunkB64: string) => void>();

  private probeGaps: readonly ProbeGap[] = [];
  private ptyGrants: Readonly<Record<string, PtyConsentGrant>> = {};
  private pairedDevices: readonly PairedDeviceInfo[] = [];
  private banners: readonly BannerAlert[] = [];
  private bannerCounter = 0;
  private state: ControlPlaneState;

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

    const timers: TimerAdapter | undefined =
      options.scheduleTimer || options.clearTimer
        ? {
            setTimeout: (fn, ms) =>
              (options.scheduleTimer ?? ((cb, delay) => setTimeout(cb, delay)))(fn, ms),
            clearTimeout: (handle) =>
              (options.clearTimer ?? ((id) => clearTimeout(id)))(
                handle as ReturnType<typeof setTimeout>,
              ),
          }
        : undefined;

    const coreTransport: CoreControlPlaneTransport = {
      fetchJson: <TResponse>(
        method: "GET" | "POST" | "PUT" | "DELETE",
        path: string,
        body?: unknown,
      ): Promise<TResponse> => {
        if (!options.transport.fetchJson) {
          return Promise.reject(
            new Error("ControlPlaneTransport does not provide a signed fetchJson implementation."),
          );
        }
        return options.transport.fetchJson<TResponse>(method, path, body);
      },
      openWebSocket: (coreRequestUri: string): WebSocketLike => {
        const requestUri = buildMobileRequestUri(options.relayWsBaseUrl, coreRequestUri);
        const tunnelSocket = options.transport.connectEncrypted(requestUri);
        return adaptEncryptedTunnelSocket(tunnelSocket, () => {
          // Opus R6: Host is source of truth; request full inbox_snapshot on connect/reconnect.
          this.requestInboxSnapshot();
        });
      },
    };

    this.core = new CoreControlPlaneClient({
      transport: coreTransport,
      role: "client",
      deviceId: options.deviceId,
      rpcTimeoutMs: options.rpcTimeoutMs,
      random: options.random,
      timers,
      callbacks: {
        onStateChange: (coreState) => {
          this.syncFromCore(coreState);
        },
        onApprovalResolved: (resolved) => {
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
        },
        onSteeringExpired: (info) => {
          this.pushBanner({
            severity: "warning",
            kind: "steering_expired",
            title: "Queued Steering Expired",
            message: `Queued steering request ${info.request_id} expired before the next turn.`,
            session_key: info.session_key,
          });
        },
        onCursorGap: (info) => {
          this.pushBanner({
            severity: "info",
            kind: "cursor_gap",
            title: "Resyncing Control Plane",
            message: `Cursor gap detected (oldest available seq ${info.oldest_available_seq}, latest ${info.latest_seq}); requesting full inbox_snapshot from host.`,
          });
        },
        onPtyOutput: (info) => {
          for (const listener of this.ptyOutputListeners) {
            listener(info.session_key, info.data_b64);
          }
        },
        onRevocationListUpdate: (list) => {
          const revokedSet = new Set(list.revoked_device_ids);
          if (!revokedSet.has(options.deviceId) && this.pairedDevices.length > 0) {
            this.pairedDevices = this.pairedDevices.map((d) =>
              revokedSet.has(d.device_id) ? { ...d, revoked: true } : d,
            );
            this.syncFromCore(this.core.getState());
          }
        },
        onRevoked: (reason) => {
          this.ptyGrants = {};
          this.pushBanner({
            severity: "error",
            kind: "revoked",
            title: "Remote Control Disconnected",
            message: reason,
          });
        },
      },
    });

    this.state = this.buildState(this.core.getState());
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
    this.core.connect();
  }

  disconnect(): void {
    this.core.disconnect();
  }

  requestInboxSnapshot(): string | null {
    try {
      return this.core.requestSnapshotResync();
    } catch {
      return null;
    }
  }

  /**
   * Sends a hardware-signed P-256 `approval_decide` event over the tunnel.
   * Enforces Opus P0-4 before serialization (rejects `updatedInput`/`updatedPermissions`).
   */
  submitApprovalDecision(signedDecision: SignedApprovalDecision): void {
    assertValidSignedApprovalDecision(signedDecision);
    this.core.sendApprovalDecision(signedDecision);
  }

  /** Step 1 of two-step steering: sends `steering_preview_req` and awaits matching host `steering_preview_resp`. */
  previewSteering(req: SteeringPreviewReq, timeoutMs?: number): Promise<SteeringPreviewResp> {
    return this.core.previewSteering(req, timeoutMs);
  }

  /**
   * Step 2 of two-step steering: enforces hardware P-256 `SignedSteeringConfirm` parity (Opus #23 P1),
   * sends `steering_confirm_req`, and awaits matching host `steering_confirm_resp`.
   */
  async confirmSteering(
    req: SteeringConfirmReq,
    timeoutMs?: number,
  ): Promise<SteeringConfirmResp> {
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
    return this.core.confirmSteering(req, timeoutMs);
  }

  /**
   * Sends PTY input ONLY when Opus P0-7 Desktop time-boxed consent + local biometric step-up
   * are both valid. Fails closed otherwise and emits canonical `consent_grant_id`.
   */
  sendPtyInput(
    sessionKey: string,
    dataB64: string,
    biometricAttestedAtMs: number | null,
  ): void {
    const grant = this.ptyGrants[sessionKey];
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
    this.core.sendPtyInput(sessionKey, grant.audit_id, dataB64);
  }

  /** Records a Desktop-issued time-boxed `PtyConsentGrant` in local mobile state. */
  setPtyConsentGrant(grant: PtyConsentGrant): void {
    this.ptyGrants = {
      ...this.ptyGrants,
      [grant.session_key]: grant,
    };
    this.syncFromCore(this.core.getState());
  }

  /** Clears a `PtyConsentGrant` for a session in local mobile state. */
  clearPtyConsentGrant(sessionKey: string): void {
    if (!(sessionKey in this.ptyGrants)) return;
    const next = { ...this.ptyGrants };
    delete next[sessionKey];
    this.ptyGrants = next;
    this.syncFromCore(this.core.getState());
  }

  /** Updates the paired device list hydrated from relay REST endpoints. */
  setPairedDevices(devices: readonly PairedDeviceInfo[]): void {
    this.pairedDevices = [...devices];
    this.syncFromCore(this.core.getState());
  }

  /**
   * Revokes a paired device via the authenticated relay REST endpoint
   * `DELETE /v1/devices/{deviceId}` (never emits an undocumented wire frame).
   */
  async revokeDevice(deviceId: string): Promise<void> {
    const trimmed = deviceId.trim();
    if (!trimmed) {
      throw new Error("revokeDevice requires a non-empty deviceId.");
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
        "ControlPlaneTransport does not support signed REST device revocation (DELETE /v1/devices/{deviceId}).",
      );
    }
    this.pairedDevices = this.pairedDevices.map((d) =>
      d.device_id === trimmed ? { ...d, revoked: true } : d,
    );
    this.syncFromCore(this.core.getState());
  }

  dismissBanner(bannerId: string): void {
    this.banners = this.banners.filter((b) => b.id !== bannerId);
    this.syncFromCore(this.core.getState());
  }

  /** Exposed for deterministic unit tests and inbound decrypted event dispatch. */
  applyEvent(event: ControlPlaneEvent): void {
    this.core.handleEvent(event);
  }

  private buildState(coreState: CoreControlPlaneState): ControlPlaneState {
    const { connectionState, resyncing } = mapCoreConnection(coreState.connection);
    return {
      connectionState,
      hostId: coreState.hostId,
      hostEpoch: coreState.cursor.after_epoch,
      lastSeq: coreState.cursor.after_seq,
      resyncing,
      sessions: Array.from(coreState.sessions.values()),
      openTickets: Array.from(coreState.openApprovals.values()),
      probeGaps: this.probeGaps,
      ptyGrants: this.ptyGrants,
      pairedDevices: this.pairedDevices,
      banners: this.banners,
    };
  }

  private syncFromCore(coreState: CoreControlPlaneState): void {
    this.state = this.buildState(coreState);
    for (const listener of this.listeners) {
      listener(this.state);
    }
  }

  private pushBanner(input: Omit<BannerAlert, "id" | "created_at_ms">): void {
    this.bannerCounter += 1;
    const banner: BannerAlert = {
      ...input,
      id: `banner-${this.bannerCounter}`,
      created_at_ms: this.now(),
    };
    this.banners = [banner, ...this.banners].slice(0, 10);
    this.syncFromCore(this.core.getState());
  }
}
