// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  computeReconnectDelayMs as coreComputeReconnectDelayMs,
  ControlPlaneClient as CoreControlPlaneClient,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  WS_CLOSE_REVOKED,
  type ControlPlaneState as CoreControlPlaneState,
  type WebSocketLike,
} from "@waylode/core/client";
import { DEFAULT_QUEUED_STEERING_TTL_SEC } from "@waylode/core/capabilities";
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

export type ConnectionState =
  | "disconnected"
  | "connecting"
  | "handshaking"
  | "connected"
  | "revoked";

/**
 * Thrown when an approval decision, steering message or PTY input is handed over while the
 * encrypted tunnel is not open, so the caller never reports a frame as sent when it was not.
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

export interface VerifiedOuterFrameMeta {
  readonly hostEpoch: number;
  readonly seq: number;
  readonly streamId: string;
  readonly fromDevice: string;
}

export interface EncryptedTunnelSocket {
  sendEncryptedEvent(payload: Record<string, unknown>): void;
  close(code?: number, reason?: string): void;
  onopen: (() => void) | null;
  onmessage: ((event: { data: string; outerFrame?: VerifiedOuterFrameMeta }) => void) | null;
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

/** `wire.rs` omits these lists when empty; the UI reads them unconditionally. */
function withSessionListDefaults(session: MobileSessionSnapshot): MobileSessionSnapshot {
  return {
    ...session,
    active_subagents: session.active_subagents ?? [],
    pending_approval_ids: session.pending_approval_ids ?? [],
  };
}

/**
 * Mobile Control-Plane State Machine & WebSocket Client.
 * Delegates canonical wire event reduction, `snapshot_resync_req` correlation IDs,
 * and `OuterFrame` cursor tracking to `@waylode/core/client`, aligned 100% with
 * `src-tauri/crates/waylode-protocol/src/wire.rs` (board #18).
 *
 * Implements:
 * - Cursor tracking (`after_epoch`, `after_seq`) + bounded jittered reconnect (`250ms..15s`)
 * - Authoritative `cursor_gap` -> `snapshot_resync_req` -> `inbox_snapshot` full resync (Opus R6)
 * - Late-decision `not_applied` banners from `approval_resolved` (Opus P0-1)
 * - Honest Antigravity (`"agy"`) `steering_expired` alerts (2h TTL)
 * - Immediate eviction & zero-reconnect on relay close `4003` or `revocation_list_update`
 * - Two-step `preview` -> `confirm` steering with `expect_route` & idempotent `request_id`
 * - Strict Opus P0-4 validation on outgoing `approval_decide` messages
 * - Signed REST `DELETE /v1/devices/{id}` revocation via `fetchJson`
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

  private readonly coreClient: CoreControlPlaneClient;
  private tunnel: EncryptedTunnelSocket | null = null;
  private socketOpen = false;
  private listeners = new Set<(state: ControlPlaneState) => void>();
  private ptyOutputListeners = new Set<(sessionKey: string, chunkB64: string) => void>();
  private bannerCounter = 0;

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

    this.coreClient = new CoreControlPlaneClient({
      role: "client",
      random: this.random,
      timers: {
        setTimeout: (fn, ms) => this.scheduleTimer(fn, ms),
        clearTimeout: (handle) => this.clearTimer(handle as ReturnType<typeof setTimeout>),
      },
      transport: {
        fetchJson: async <TResponse>(
          method: "GET" | "POST" | "PUT" | "DELETE",
          path: string,
          body?: unknown,
        ): Promise<TResponse> => {
          if (!this.options.transport.fetchJson) {
            throw new Error("Relay REST fetchJson is unavailable on the configured transport.");
          }
          return this.options.transport.fetchJson<TResponse>(method, path, body);
        },
        openWebSocket: (requestUri: string): WebSocketLike => {
          const finalUri = this.buildMobileRequestUri(requestUri);
          const socket = this.options.transport.connectEncrypted(finalUri);
          this.tunnel = socket;
          this.socketOpen = false;

          let coreOnOpen: (() => void) | null = null;
          let coreOnMessage: ((data: string) => void) | null = null;
          let coreOnClose: ((code: number, reason: string) => void) | null = null;
          let coreOnError: ((error: unknown) => void) | null = null;

          socket.onopen = () => {
            if (this.tunnel === socket) this.socketOpen = true;
            coreOnOpen?.();
            // Opus R6: Host is source of truth; request full inbox_snapshot on connect/reconnect.
            this.requestInboxSnapshot();
          };

          socket.onmessage = (event) => {
            if (event.outerFrame) {
              this.coreClient.advanceCursor(event.outerFrame.hostEpoch, event.outerFrame.seq);
            }
            coreOnMessage?.(event.data);
          };

          socket.onclose = (event) => {
            if (this.tunnel === socket) {
              this.socketOpen = false;
              this.tunnel = null;
            }
            coreOnClose?.(event.code, event.reason ?? "");
          };

          socket.onerror = (error) => {
            coreOnError?.(error);
          };

          return {
            send: (data: string) => {
              const payload = JSON.parse(data) as Record<string, unknown>;
              socket.sendEncryptedEvent(payload);
            },
            close: (code?: number, reason?: string) => {
              this.socketOpen = false;
              if (this.tunnel === socket) {
                this.tunnel = null;
              }
              socket.close(code, reason);
            },
            onOpen: (handler) => {
              coreOnOpen = handler;
            },
            onMessage: (handler) => {
              coreOnMessage = handler;
            },
            onClose: (handler) => {
              coreOnClose = handler;
            },
            onError: (handler) => {
              coreOnError = handler;
            },
          };
        },
      },
      callbacks: {
        onStateChange: (coreState) => {
          this.syncFromCoreState(coreState);
        },
        onEvent: (event) => {
          this.handleMobileSideEffects(event);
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
        onRevoked: (reason) => {
          this.handleRevocationOrDowngrade(
            reason || "Device revoked or remote_control entitlement downgraded (close 4003).",
            true,
          );
        },
      },
    });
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
    this.coreClient.connect();
  }

  disconnect(): void {
    if (this.state.connectionState === "revoked") {
      return;
    }
    this.coreClient.disconnect();
  }

  /**
   * Advances the tracked relay cursor from a verified `OuterFrame` header,
   * delegating monotonic enforcement to `@waylode/core/client`.
   */
  advanceCursor(epoch: number, seq: number): void {
    this.coreClient.advanceCursor(epoch, seq);
    this.syncFromCoreState(this.coreClient.getState());
  }

  requestInboxSnapshot(): void {
    if (!this.tunnel) {
      this.setState({ resyncing: true });
      return;
    }
    this.coreClient.requestSnapshotResync();
  }

  /**
   * Sends a hardware-signed P-256 `approval_decide` event over the tunnel.
   * Enforces Opus P0-4 before serialization (rejects `updatedInput`/`updatedPermissions`).
   * Throws `NotConnectedError` when the tunnel is not open. It also leaves a banner, because a
   * decision made from a lock-screen notification has no screen to show the error on.
   */
  submitApprovalDecision(signedDecision: SignedApprovalDecision): void {
    assertValidSignedApprovalDecision(signedDecision);
    if (!this.isTunnelOpen()) {
      const error = new NotConnectedError(this.state.connectionState, "the approval decision");
      this.pushBanner({
        severity: "warning",
        kind: "not_applied",
        title: "Decision Not Sent",
        message: error.message,
        ticket_id: signedDecision.ticket_id,
      });
      throw error;
    }
    this.coreClient.sendApprovalDecision(signedDecision);
  }

  async previewSteering(req: SteeringPreviewReq): Promise<SteeringPreviewResp> {
    if (this.options.transport.previewSteering) {
      return this.options.transport.previewSteering(req);
    }
    const session = this.state.sessions.find((s) => s.session_key === req.session_key);
    if (!session) {
      throw new Error(`Session not found: ${req.session_key}`);
    }
    if (session.harness === "agy" && session.fully_idle) {
      return {
        request_id: req.request_id,
        session_key: req.session_key,
        expect_route: "queued_next_turn",
        delivery_mode: "queued_next_turn",
        queued_ttl_sec:
          session.capabilities.queued_steering_ttl_sec ?? DEFAULT_QUEUED_STEERING_TTL_SEC,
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
    if (!this.isTunnelOpen()) {
      throw new NotConnectedError(this.state.connectionState, "the steering message");
    }
    this.coreClient.sendSteeringConfirm(req);
    const isQueued = req.expect_route === "queued_next_turn";
    return {
      request_id: req.request_id,
      session_key: req.session_key,
      status: isQueued ? "queued" : "delivered",
      route_used: req.expect_route,
      expires_at: isQueued
        ? Math.floor(this.now() / 1000) + DEFAULT_QUEUED_STEERING_TTL_SEC
        : undefined,
      reason: isQueued
        ? "Queued (next turn) — 2h TTL. You will be notified if it expires."
        : `Delivered via ${req.expect_route} (hardware P-256 signed).`,
    };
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
    if (!this.isTunnelOpen()) {
      throw new NotConnectedError(this.state.connectionState, "the terminal input");
    }
    this.coreClient.sendEvent({
      type: "pty_input",
      session_key: sessionKey,
      consent_grant_id: grant.audit_id,
      data_b64: dataB64,
    });
  }

  /**
   * Local mobile UI state helper for recording a Desktop-granted time-boxed PTY consent.
   */
  setPtyGrant(grant: PtyConsentGrant): void {
    this.setState({
      ptyGrants: {
        ...this.state.ptyGrants,
        [grant.session_key]: grant,
      },
    });
  }

  /**
   * Local mobile UI state helper for clearing a revoked PTY consent.
   */
  revokePtyGrant(sessionKey: string, reason?: string): void {
    const nextGrants = { ...this.state.ptyGrants };
    delete nextGrants[sessionKey];
    this.setState({ ptyGrants: nextGrants });
    if (reason) {
      this.pushBanner({
        severity: "info",
        kind: "pty_locked",
        title: "PTY Returned to Read-Only",
        message: reason,
        session_key: sessionKey,
      });
    }
  }

  /**
   * Revokes a paired device via Ed25519-signed REST `DELETE /v1/devices/{id}` through
   * `transport.fetchJson` (never sends a nonexistent `device_revoke_req` WS frame).
   */
  async revokeDevice(deviceId: string): Promise<void> {
    if (this.options.transport.revokeDevice) {
      await this.options.transport.revokeDevice(deviceId);
    } else if (this.options.transport.fetchJson) {
      await this.options.transport.fetchJson(
        "DELETE",
        `/v1/devices/${encodeURIComponent(deviceId)}`,
      );
    } else {
      throw new Error(
        "Fail-closed: Device revocation requires signed REST transport.fetchJson for DELETE /v1/devices/{id}.",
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
    this.coreClient.handleEvent(event);
  }

  private handleMobileSideEffects(event: ControlPlaneEvent): void {
    switch (event.type) {
      case "inbox_snapshot": {
        const snapshotExt = event as ControlPlaneEvent & {
          probe_gaps?: readonly ProbeGap[];
          pty_grants?: readonly PtyConsentGrant[];
          paired_devices?: readonly PairedDeviceInfo[];
        };
        this.setState({
          probeGaps: Array.isArray(snapshotExt.probe_gaps) ? [...snapshotExt.probe_gaps] : [],
          ptyGrants: Array.isArray(snapshotExt.pty_grants)
            ? Object.fromEntries(snapshotExt.pty_grants.map((g) => [g.session_key, g]))
            : this.state.ptyGrants,
          pairedDevices: Array.isArray(snapshotExt.paired_devices)
            ? [...snapshotExt.paired_devices]
            : this.state.pairedDevices,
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
        this.pushBanner({
          severity: "info",
          kind: "cursor_gap",
          title: "Resyncing Control Plane",
          message: `Cursor gap detected (oldest available seq ${event.oldest_available_seq}, latest ${event.latest_seq}); requesting full inbox_snapshot from host.`,
        });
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

      default:
        break;
    }
  }

  private syncFromCoreState(coreState: CoreControlPlaneState): void {
    if (this.state.connectionState === "revoked" && coreState.connection !== "revoked") {
      return;
    }

    let connectionState: ConnectionState;
    let resyncing = false;
    switch (coreState.connection) {
      case "revoked":
        connectionState = "revoked";
        resyncing = false;
        break;
      case "resyncing":
        connectionState = this.socketOpen ? "connected" : this.state.connectionState;
        resyncing = true;
        break;
      case "connected":
        connectionState = "connected";
        resyncing = false;
        break;
      case "connecting":
        connectionState = "connecting";
        resyncing = false;
        break;
      case "reconnecting":
      case "disconnected":
        connectionState = "disconnected";
        resyncing = false;
        break;
    }

    this.setState({
      connectionState,
      hostEpoch: coreState.cursor.after_epoch,
      lastSeq: coreState.cursor.after_seq,
      resyncing,
      sessions: Array.from(coreState.sessions.values(), withSessionListDefaults),
      openTickets:
        connectionState === "revoked" ? [] : Array.from(coreState.openApprovals.values()),
    });
  }

  /** A tunnel still in its handshake only queues frames, and drops them if it never opens. */
  private isTunnelOpen(): boolean {
    return this.tunnel !== null && this.socketOpen;
  }

  private buildMobileRequestUri(coreRequestUri: string): string {
    const parsed = assertSecureRelayUrl(this.options.relayWsBaseUrl);
    const basePath = parsed.pathname && parsed.pathname !== "/" ? parsed.pathname : "/v1/tunnel/ws";
    const existingQuery = parsed.search ? parsed.search.slice(1) : "";
    const coreQueryIdx = coreRequestUri.indexOf("?");
    const coreQuery = coreQueryIdx >= 0 ? coreRequestUri.slice(coreQueryIdx + 1) : "";
    const combinedQuery = existingQuery && coreQuery
      ? `${existingQuery}&${coreQuery}`
      : existingQuery || coreQuery;
    return combinedQuery ? `${basePath}?${combinedQuery}` : basePath;
  }

  private handleRevocationOrDowngrade(reason: string, fromCoreRevoked = false): void {
    this.socketOpen = false;
    if (!fromCoreRevoked) {
      this.coreClient.disconnect();
    }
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
