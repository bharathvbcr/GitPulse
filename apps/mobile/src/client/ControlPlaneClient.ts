import {
  WaylodeCrypto,
  type VerifyRevocationListParams,
} from "@waylode/crypto";
import {
  computeReconnectDelayMs as coreComputeReconnectDelayMs,
  RECONNECT_MAX_MS,
  RECONNECT_MIN_MS,
  WS_CLOSE_REVOKED,
} from "@waylode/core/client";
import {
  WorkspaceStreamAssembler,
  type WorkspaceStreamProgress,
} from "@waylode/core/workspace-stream";
import {
  assertCleanSignedWorkspaceTxCommit,
  assertValidSignedAgentLifecycle,
  assertValidSignedApprovalDecision,
  assertValidSignedSessionStop,
  assertValidSignedSteeringConfirm,
  deriveDevicePairingSafetyCode,
  type ApprovalResolvedEvent,
  type AgentLifecycleReq,
  type AgentLifecycleResp,
  assertValidSignedWorkspaceTxCommit,
  type ApprovalTicket,
  type BannerAlert,
  type ControlPlaneEvent,
  type PairedDeviceInfo,
  type PairingEnrollmentRequest,
  type PairingEnrollmentResult,
  type PendingMutation,
  type PendingMutationKind,
  type PendingMutationStatus,
  type ProbeGap,
  type PtyConsentGrant,
  type SessionDiffReq,
  type SessionDiffResp,
  type SessionSnapshot,
  type SessionStopAck,
  type SessionStopReq,
  type SignedApprovalDecision,
  type SignedRevocationList,
  type SignedWorkspaceTxCommit,
  type SpendBreakerState,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type WorkspaceInspectReq,
  type WorkspaceStepReceipt,
  type WorkspaceTxPlan,
  type WorkspaceTxPlanReq,
  type WorkspaceTxResult,
} from "../protocol/types";
import { isBreakerTripped } from "../protocol/spend";
import { assertSecureRelayUrl } from "./noiseRelayTransport";
import {
  createSecureRevocationVersionStore,
  type RevocationVersionStore,
} from "./revocationStore";

export { RECONNECT_MIN_MS, RECONNECT_MAX_MS };
export const RELAY_CLOSE_REVOKED_OR_DOWNGRADED = WS_CLOSE_REVOKED;
export const RESYNC_TIMEOUT_MS = 10_000;
export const DEFAULT_MUTATION_TIMEOUT_MS = 15_000;
export const MAX_RESOLVED_TICKETS = 100;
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

export class ControlPlaneDisconnectedError extends Error {
  public readonly code = "DISCONNECTED" as const;
  public readonly connectionState: ConnectionState;

  constructor(connectionState: ConnectionState, message?: string) {
    super(
      message ??
        `Control plane tunnel is not connected (state: ${connectionState}). Action aborted fail-closed.`,
    );
    this.name = "ControlPlaneDisconnectedError";
    this.connectionState = connectionState;
  }
}

export class ControlPlaneMutationTimeoutError extends Error {
  public readonly code = "TIMEOUT" as const;
  public readonly mutationId: string;
  public readonly timeoutMs: number;

  constructor(mutationId: string, timeoutMs: number, message?: string) {
    super(
      message ??
        `Timed out after ${Math.round(timeoutMs / 1000)}s waiting for host confirmation (${mutationId}).`,
    );
    this.name = "ControlPlaneMutationTimeoutError";
    this.mutationId = mutationId;
    this.timeoutMs = timeoutMs;
  }
}

export interface ControlPlaneState {
  readonly connectionState: ConnectionState;
  readonly hostEpoch: number;
  readonly lastSeq: number;
  readonly resyncing: boolean;
  readonly lastSyncedAtMs: number | null;
  readonly sessions: readonly SessionSnapshot[];
  readonly openTickets: readonly ApprovalTicket[];
  readonly resolvedTickets: Readonly<Record<string, ApprovalResolvedEvent>>;
  readonly pendingMutations: Readonly<Record<string, PendingMutation>>;
  readonly probeGaps: readonly ProbeGap[];
  readonly ptyGrants: Readonly<Record<string, PtyConsentGrant>>;
  readonly pairedDevices: readonly PairedDeviceInfo[];
  readonly banners: readonly BannerAlert[];
  readonly lastStopAcks: Readonly<Record<string, SessionStopAck>>;
  readonly workspaceStreams: Readonly<Record<string, WorkspaceStreamProgress>>;
  readonly workspacePlans: Readonly<Record<string, WorkspaceTxPlan>>;
  readonly workspaceReceipts: Readonly<Record<string, readonly WorkspaceStepReceipt[]>>;
  readonly workspaceResults: Readonly<Record<string, WorkspaceTxResult>>;
}

/**
 * Header metadata of a `GPTF` v1 `OuterFrame` that the transport authenticated
 * (stream/host binding checked and Noise-decrypted) before handing up its plaintext.
 */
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
  requestSessionDiff?(req: SessionDiffReq): Promise<SessionDiffResp>;
  sendAgentLifecycle?(req: AgentLifecycleReq): Promise<AgentLifecycleResp>;
  revokeDevice?(deviceId: string): Promise<void>;
  submitPairingEnrollment?(req: PairingEnrollmentRequest): Promise<PairingEnrollmentResult>;
}

export interface ControlPlaneClientOptions {
  readonly relayWsBaseUrl: string;
  readonly deviceId: string;
  readonly accountKey?: string;
  readonly transport: ControlPlaneTransport;
  readonly mutationTimeoutMs?: number;
  readonly revocationVersionStore?: RevocationVersionStore;
  readonly verifyRevocationList?: (params: VerifyRevocationListParams) => Promise<number>;
  readonly now?: () => number;
  readonly random?: () => number;
  readonly resyncTimeoutMs?: number;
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

interface PendingRequestWaiter<T> {
  readonly mutationId: string;
  readonly resolve: (value: T) => void;
  readonly reject: (err: Error) => void;
}

/**
 * Mobile Control-Plane State Machine & WebSocket Client.
 * Aligned 100% with `src-tauri/crates/waylode-protocol/src/wire.rs` (board #18).
 *
 * Implements:
 * - Fail-closed outbound framing (`ControlPlaneDisconnectedError` when tunnel is not `connected`)
 * - Unified host-confirmed `PendingMutation` state machine with bounded timeouts
 * - Cursor tracking (`after_epoch`, `after_seq`) + bounded jittered reconnect (`250ms..15s`)
 * - Authoritative `cursor_gap` -> `snapshot_resync_req` -> `inbox_snapshot` full resync (Opus R6)
 * - Bounded `resolvedTickets` tracking + late-decision `not_applied` banners (Opus P0-1)
 * - Honest Antigravity `steering_expired` alerts (2h TTL)
 * - Immediate eviction & zero-reconnect on relay close `4003` or `revocation_list_update`
 * - Host-correlated two-step `preview` -> `confirm` steering with `expect_route` & idempotent `request_id`
 * - Strict Opus P0-4 validation on outgoing `approval_decide` messages
 */
export class ControlPlaneClient {
  private state: ControlPlaneState = {
    connectionState: "disconnected",
    hostEpoch: 0,
    lastSeq: 0,
    resyncing: false,
    lastSyncedAtMs: null,
    sessions: [],
    openTickets: [],
    resolvedTickets: {},
    pendingMutations: {},
    probeGaps: [],
    ptyGrants: {},
    pairedDevices: [],
    banners: [],
    workspaceStreams: {},
    workspacePlans: {},
    workspaceReceipts: {},
    workspaceResults: {},
    lastStopAcks: {},
  };

  private tunnel: EncryptedTunnelSocket | null = null;
  private activeTunnelEpoch: number | null = null;
  private listeners = new Set<(state: ControlPlaneState) => void>();
  private ptyOutputListeners = new Set<(sessionKey: string, dataB64: string) => void>();
  private ptySnapshotListeners = new Set<
    (
      sessionKey: string,
      snapshot: { data_b64: string; truncated: boolean; cols?: number; rows?: number },
    ) => void
  >();
  private pendingDiffRequests = new Map<string, (resp: SessionDiffResp) => void>();
  private pendingLifecycleRequests = new Map<string, (resp: AgentLifecycleResp) => void>();
  private workspaceAssemblers = new Map<string, WorkspaceStreamAssembler>();
  private lastBreakerStateBySession = new Map<string, SpendBreakerState>();
  private reconnectAttempt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private heartbeatTimer: ReturnType<typeof setTimeout> | null = null;
  private livenessTimer: ReturnType<typeof setTimeout> | null = null;
  private lastInboundAtMs = 0;
  private resyncTimer: ReturnType<typeof setTimeout> | null = null;
  private closedByUser = false;
  private bannerCounter = 0;
  private resyncCounter = 0;
  private resolvedTicketOrder: string[] = [];
  private revocationQueue: Promise<void> = Promise.resolve();

  private mutationTimers = new Map<string, ReturnType<typeof setTimeout>>();
  private pendingSteeringPreviews = new Map<string, PendingRequestWaiter<SteeringPreviewResp>>();
  private pendingSteeringConfirms = new Map<string, PendingRequestWaiter<SteeringConfirmResp>>();
  private disconnectRejectors = new Map<string, (err: ControlPlaneDisconnectedError) => void>();

  private readonly mutationTimeoutMs: number;
  private readonly now: () => number;
  private readonly random: () => number;
  private readonly resyncTimeoutMs: number;
  private readonly scheduleTimer: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  private readonly clearTimer: (id: ReturnType<typeof setTimeout>) => void;
  private readonly heartbeatIntervalMs: number;
  private readonly livenessTimeoutMs: number;
  private readonly revocationVersionStore: RevocationVersionStore;
  private readonly verifyRevocationListFn: (
    params: VerifyRevocationListParams,
  ) => Promise<number>;
  private readonly accountKey: string;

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
    this.mutationTimeoutMs = options.mutationTimeoutMs ?? DEFAULT_MUTATION_TIMEOUT_MS;
    this.now = options.now ?? (() => Date.now());
    this.random = options.random ?? (() => Math.random());
    this.resyncTimeoutMs = options.resyncTimeoutMs ?? RESYNC_TIMEOUT_MS;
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
    this.revocationVersionStore =
      options.revocationVersionStore ?? createSecureRevocationVersionStore();
    this.verifyRevocationListFn =
      options.verifyRevocationList ??
      ((params) => WaylodeCrypto.verifyRevocationList(params));
    this.accountKey = options.accountKey ?? `device:${options.deviceId}`;
  }

  /**
   * Awaits completion of any in-flight cryptographic `revocation_list_update`
   * verification queued by `applyEvent`.
   */
  flushPendingRevocationChecks(): Promise<void> {
    return this.revocationQueue;
  }

  getDeviceId(): string {
    return this.options.deviceId;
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

  subscribePtyOutput(listener: (sessionKey: string, dataB64: string) => void): () => void {
    this.ptyOutputListeners.add(listener);
    return () => {
      this.ptyOutputListeners.delete(listener);
    };
  }

  subscribePtySnapshot(
    listener: (
      sessionKey: string,
      snapshot: { data_b64: string; truncated: boolean; cols?: number; rows?: number },
    ) => void,
  ): () => void {
    this.ptySnapshotListeners.add(listener);
    return () => {
      this.ptySnapshotListeners.delete(listener);
    };
  }

  /**
   * Subscribes to live PTY output and requests bounded initial scrollback (`pty_snapshot`).
   */
  subscribePtySession(sessionKey: string, maxSnapshotBytes?: number): void {
    this.sendControlFrame({
      type: "pty_subscribe",
      session_key: sessionKey,
      ...(maxSnapshotBytes !== undefined ? { max_snapshot_bytes: maxSnapshotBytes } : {}),
    });
  }

  connect(): void {
    if (this.state.connectionState === "revoked") {
      return;
    }
    assertSecureRelayUrl(this.options.relayWsBaseUrl);
    this.closedByUser = false;
    this.clearReconnectTimer();
    this.clearResyncTimer();
    this.clearHeartbeatTimers();
    if (this.tunnel) {
      this.detachAndCloseTunnel(1000, "reconnect_superseded");
      // The superseded tunnel's onclose is ignored by the socket identity guards, so fail
      // its in-flight host-confirmed mutations here instead of leaving them to time out.
      this.failInFlightMutationsOnDisconnect(
        this.state.connectionState,
        "Tunnel superseded by a reconnect before host confirmation arrived.",
      );
    }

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
      // Events without their own `seq` (session_delta, approval_created, ...) still move the
      // relay resume cursor via the verified OuterFrame header; applied after the event so an
      // authoritative inbox_snapshot cannot pull the cursor behind a frame already received.
      if (event.outerFrame && this.tunnel === socket) {
        this.setState(this.advanceCursor(event.outerFrame.hostEpoch, event.outerFrame.seq));
      }
    };

    socket.onclose = (event) => {
      if (this.tunnel !== socket) return;
      this.tunnel = null;
      this.activeTunnelEpoch = null;
      this.clearHeartbeatTimers();
      this.clearResyncTimer();
      if (event.code === RELAY_CLOSE_REVOKED_OR_DOWNGRADED) {
        this.failInFlightMutationsOnDisconnect(
          "revoked",
          event.reason || "Device revoked or remote_control entitlement downgraded (close 4003).",
        );
        this.handleRevocationOrDowngrade(
          event.reason || "Device revoked or remote_control entitlement downgraded (close 4003).",
        );
        return;
      }
      this.setState({ connectionState: "disconnected", resyncing: false });
      this.failInFlightMutationsOnDisconnect(
        "disconnected",
        event.reason || "Tunnel closed before host confirmation arrived.",
      );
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
    this.clearResyncTimer();
    this.clearHeartbeatTimers();
    this.detachAndCloseTunnel(1000, "client_disconnect");
    if (this.state.connectionState !== "revoked") {
      this.setState({ connectionState: "disconnected", resyncing: false });
    }
    this.failInFlightMutationsOnDisconnect(
      this.state.connectionState,
      "Tunnel disconnected before host confirmation arrived.",
    );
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
    if (this.state.connectionState !== "connected" || !this.tunnel) {
      return;
    }
    this.clearResyncTimer();
    this.setState({ resyncing: true });
    this.resyncTimer = this.scheduleTimer(() => {
      this.resyncTimer = null;
      if (this.state.resyncing) {
        this.setState({ resyncing: false });
      }
    }, this.resyncTimeoutMs);
    this.resyncCounter += 1;
    this.sendControlFrame({
      type: "snapshot_resync_req",
      // `wire.rs` `SnapshotResyncReq` requires a client-generated correlation id.
      request_id: `resync-${this.now()}-${this.resyncCounter}`,
      after_epoch: this.state.hostEpoch,
      after_seq: this.state.lastSeq,
    });
  }

  /**
   * Sends a hardware-signed P-256 `approval_decide` event over the tunnel.
   * Enforces Opus P0-4 before serialization (rejects `updatedInput`/`updatedPermissions`).
   * Fails closed if the tunnel is not connected and tracks `pending_host` until `approval_resolved`.
   */
  submitApprovalDecision(signedDecision: SignedApprovalDecision): void {
    assertValidSignedApprovalDecision(signedDecision);
    this.sendControlFrame({
      type: "approval_decide",
      decision: signedDecision,
    });

    const mutationId = `approval:${signedDecision.ticket_id}`;
    this.upsertMutation({
      id: mutationId,
      kind: "approval_decide",
      status: "pending_host",
      ticketId: signedDecision.ticket_id,
      decision: signedDecision.decision,
      hostId: signedDecision.host_id,
    });
    this.armMutationTimeout(mutationId, () => {
      const current = this.state.pendingMutations[mutationId];
      if (!current || current.status !== "pending_host") {
        return;
      }
      this.updateMutationStatus(
        mutationId,
        "failed_timeout",
        `Timed out after ${Math.round(this.mutationTimeoutMs / 1000)}s waiting for host ${signedDecision.host_id} to confirm ${signedDecision.decision}.`,
      );
      if (this.tunnel && this.state.connectionState === "connected") {
        this.requestInboxSnapshot();
      }
    });
  }

  /**
   * Requests a resumable chunked `FrameClass::Workspace` inspection stream (unified diffs +
   * DevMap blast radius) from the host daemon.
   */
  requestWorkspaceInspection(req: WorkspaceInspectReq): void {
    this.sendControlFrame({
      type: "workspace_inspect_req",
      req,
    });
  }

  /**
   * Requests a dry-run host workspace transaction plan for a multi-step Git/agent recipe.
   * Mutating commands are NEVER executed until the user signs the returned `plan_sha256`.
   */
  requestWorkspaceTxPlan(req: WorkspaceTxPlanReq): void {
    this.sendControlFrame({
      type: "workspace_tx_plan_req",
      req,
    });
  }

  /**
   * Submits a single hardware P-256 `SignedWorkspaceTxCommit` authorizing the host broker
   * to execute the exact dry-run plan bound by `plan_sha256`.
   */
  commitWorkspaceTx(commit: SignedWorkspaceTxCommit): void {
    assertCleanSignedWorkspaceTxCommit(commit);
    assertValidSignedWorkspaceTxCommit(commit);
    this.sendControlFrame({
      type: "workspace_tx_commit_req",
      commit,
    });
  }

  /**
   * Sends a hardware P-256 signed standalone `session_stop_req` over the encrypted tunnel.
   * Requires zero open approval tickets and zero Desktop `pty.input` consent.
   */
  requestSessionStop(req: SessionStopReq): void {
    if (!req.request_id || req.request_id.trim().length === 0) {
      throw new Error("Session stop request requires an idempotent request_id.");
    }
    assertValidSignedSessionStop(req.signed);
    if (
      req.signed.request_id !== req.request_id ||
      req.signed.session_key !== req.session_key ||
      req.signed.mode !== req.mode
    ) {
      throw new Error(
        "SECURITY VIOLATION: SessionStopReq fields do not match SignedSessionStop envelope.",
      );
    }
    this.sendControlFrame({
      type: "session_stop_req",
      req,
    });
  }

  async previewSteering(req: SteeringPreviewReq): Promise<SteeringPreviewResp> {
    if (!req.request_id || req.request_id.trim().length === 0) {
      throw new Error("Steering preview requires a non-empty request_id.");
    }
    this.assertConnected();

    const mutationId = `preview:${req.request_id}`;
    this.upsertMutation({
      id: mutationId,
      kind: "steering_preview",
      status: "pending_host",
      sessionKey: req.session_key,
    });

    if (this.options.transport.previewSteering) {
      return this.awaitTransportMutation(
        mutationId,
        () => this.options.transport.previewSteering!(req),
        () => ({ status: "host_confirmed" }),
      );
    }

    return new Promise<SteeringPreviewResp>((resolve, reject) => {
      this.pendingSteeringPreviews.set(req.request_id, { mutationId, resolve, reject });
      this.armMutationTimeout(mutationId, () => {
        const waiter = this.pendingSteeringPreviews.get(req.request_id);
        if (!waiter) return;
        this.pendingSteeringPreviews.delete(req.request_id);
        const err = new ControlPlaneMutationTimeoutError(mutationId, this.mutationTimeoutMs);
        this.updateMutationStatus(mutationId, "failed_timeout", err.message);
        waiter.reject(err);
      });

      try {
        this.sendControlFrame({
          type: "steering_preview_req",
          req,
          ...req,
        });
      } catch (err) {
        this.clearMutationTimer(mutationId);
        this.pendingSteeringPreviews.delete(req.request_id);
        const error = err instanceof Error ? err : new Error(String(err));
        this.updateMutationStatus(
          mutationId,
          error instanceof ControlPlaneDisconnectedError ? "failed_disconnected" : "rejected",
          error.message,
        );
        reject(error);
      }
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
    this.assertConnected();

    const mutationId = `confirm:${req.request_id}`;
    this.upsertMutation({
      id: mutationId,
      kind: "steering_confirm",
      status: "pending_host",
      sessionKey: req.session_key,
      hostId: req.signed.host_id,
    });

    if (this.options.transport.confirmSteering) {
      return this.awaitTransportMutation(
        mutationId,
        () => this.options.transport.confirmSteering!(req),
        (resp) => this.classifySteeringConfirmResponse(resp),
      );
    }

    return new Promise<SteeringConfirmResp>((resolve, reject) => {
      this.pendingSteeringConfirms.set(req.request_id, { mutationId, resolve, reject });
      this.armMutationTimeout(mutationId, () => {
        const waiter = this.pendingSteeringConfirms.get(req.request_id);
        if (!waiter) return;
        this.pendingSteeringConfirms.delete(req.request_id);
        const err = new ControlPlaneMutationTimeoutError(mutationId, this.mutationTimeoutMs);
        this.updateMutationStatus(mutationId, "failed_timeout", err.message);
        if (this.tunnel && this.state.connectionState === "connected") {
          this.requestInboxSnapshot();
        }
        waiter.reject(err);
      });

      try {
        this.sendControlFrame({
          type: "steering_confirm_req",
          req,
          ...req,
        });
      } catch (err) {
        this.clearMutationTimer(mutationId);
        this.pendingSteeringConfirms.delete(req.request_id);
        const error = err instanceof Error ? err : new Error(String(err));
        this.updateMutationStatus(
          mutationId,
          error instanceof ControlPlaneDisconnectedError ? "failed_disconnected" : "rejected",
          error.message,
        );
        reject(error);
      }
    });
  }

  /**
   * Sends a session-scoped hardware P-256 `pty_unlock_session` frame to activate
   * the Desktop consent window (Opus P0-7 / Review Board #23).
   */
  unlockPtySession(sessionKey: string, stepUp: SignedApprovalDecision): void {
    assertValidSignedApprovalDecision(stepUp);
    const grant = this.state.ptyGrants[sessionKey];
    if (!grant || grant.session_key !== sessionKey || grant.device_id !== this.options.deviceId) {
      throw new Error(
        "SECURITY VIOLATION (Opus P0-7): pty_unlock_session refused without matching Desktop consent grant.",
      );
    }
    const consentGrantId = grant.consent_grant_id ?? grant.audit_id;
    this.sendControlFrame({
      type: "pty_unlock_session",
      session_key: sessionKey,
      consent_grant_id: consentGrantId,
      step_up: stepUp,
    });
  }

  /**
   * Fetches read-only unified diff hunks for a session (single file or bounded page)
   * over the encrypted control-plane tunnel (`session_diff_req` -> `session_diff_resp`).
   */
  async requestSessionDiff(req: SessionDiffReq): Promise<SessionDiffResp> {
    if (!req.request_id || req.request_id.trim().length === 0) {
      throw new Error("SessionDiffReq requires a non-empty request_id.");
    }
    if (this.options.transport.requestSessionDiff) {
      return this.options.transport.requestSessionDiff(req);
    }
    if (!this.tunnel) {
      const cached = this.state.sessions.find((s) => s.session_key === req.session_key);
      const cachedFiles = cached?.diff_files ?? [];
      const filtered = req.file_path
        ? cachedFiles.filter((f) => f.path === req.file_path)
        : cachedFiles;
      return {
        request_id: req.request_id,
        session_key: req.session_key,
        files: filtered,
        total_files: cachedFiles.length,
        page_offset: req.page_offset ?? 0,
        has_more: false,
        truncated: false,
        error:
          filtered.length === 0
            ? "Host tunnel is disconnected; reconnect to fetch live diff hunks."
            : undefined,
      };
    }

    return new Promise<SessionDiffResp>((resolve) => {
      const timeout = this.scheduleTimer(() => {
        if (this.pendingDiffRequests.delete(req.request_id)) {
          resolve({
            request_id: req.request_id,
            session_key: req.session_key,
            files: [],
            total_files: 0,
            page_offset: req.page_offset ?? 0,
            has_more: false,
            truncated: false,
            error: "Timed out waiting for host session_diff_resp.",
          });
        }
      }, 15_000);

      this.pendingDiffRequests.set(req.request_id, (resp) => {
        this.clearTimer(timeout);
        resolve(resp);
      });

      this.sendControlFrame({
        type: "session_diff_req",
        req,
      });
    });
  }

  /**
   * Sends a hardware P-256 signed standalone agent lifecycle command (`interrupt`, `stop`, `resume`)
   * over the encrypted tunnel and awaits `agent_lifecycle_resp`.
   */
  async sendAgentLifecycle(req: AgentLifecycleReq): Promise<AgentLifecycleResp> {
    if (!req.request_id || req.request_id.trim().length === 0) {
      throw new Error("AgentLifecycleReq requires an idempotent request_id.");
    }
    assertValidSignedAgentLifecycle(req.signed);
    if (
      req.signed.request_id !== req.request_id ||
      req.signed.session_key !== req.session_key ||
      req.signed.action !== req.action
    ) {
      throw new Error(
        "SECURITY VIOLATION: AgentLifecycleReq fields do not match SignedAgentLifecycle envelope.",
      );
    }
    if (this.options.transport.sendAgentLifecycle) {
      const resp = await this.options.transport.sendAgentLifecycle(req);
      this.applyLifecycleRespState(resp);
      return resp;
    }
    if (!this.tunnel) {
      return {
        request_id: req.request_id,
        session_key: req.session_key,
        action: req.action,
        status: "rejected",
        reason: "Host tunnel is disconnected.",
        updated_at_ms: this.now(),
      };
    }

    return new Promise<AgentLifecycleResp>((resolve) => {
      const timeout = this.scheduleTimer(() => {
        if (this.pendingLifecycleRequests.delete(req.request_id)) {
          resolve({
            request_id: req.request_id,
            session_key: req.session_key,
            action: req.action,
            status: "rejected",
            reason: "Timed out waiting for host agent_lifecycle_resp.",
            updated_at_ms: this.now(),
          });
        }
      }, 15_000);

      this.pendingLifecycleRequests.set(req.request_id, (resp) => {
        this.clearTimer(timeout);
        resolve(resp);
      });

      this.sendControlFrame({
        type: "agent_lifecycle_req",
        req,
      });
    });
  }

  /**
   * Sends PTY input ONLY when the Noise IK tunnel is connected AND Opus P0-7 Desktop
   * time-boxed consent + local biometric step-up are both valid. Fails closed otherwise.
   * Field names match `src-tauri/crates/waylode-protocol/src/wire.rs` `PtyInput`.
   */
  sendPtyInput(
    sessionKey: string,
    dataB64: string,
    biometricAttestedAtMs: number | null,
  ): void {
    if (!this.tunnel || this.state.connectionState !== "connected") {
      throw new ControlPlaneDisconnectedError(
        this.state.connectionState,
        `SECURITY VIOLATION (Opus P0-7): pty_input refused because the control plane tunnel is not connected (state: ${this.state.connectionState}). Action aborted fail-closed.`,
      );
    }
    const grant = this.state.ptyGrants[sessionKey];
    const sessionActive = this.state.sessions.some((s) => s.session_key === sessionKey);
    const unlocked =
      this.state.connectionState === "connected" &&
      sessionActive &&
      isPtyInputUnlocked({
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
    const consentGrantId = grant.consent_grant_id ?? grant.audit_id;
    this.sendControlFrame({
      type: "pty_input",
      session_key: sessionKey,
      consent_grant_id: consentGrantId,
      data_b64: dataB64,
    });
  }

  /**
   * Sends a `pty_resize` frame ONLY when the session is unlocked (never from read-only viewers,
   * so passive mobile viewers cannot shrink active Desktop terminal dimensions).
   */
  sendPtyResize(
    sessionKey: string,
    cols: number,
    rows: number,
    biometricAttestedAtMs: number | null,
  ): boolean {
    if (!Number.isInteger(cols) || !Number.isInteger(rows) || cols <= 0 || rows <= 0) {
      return false;
    }
    const grant = this.state.ptyGrants[sessionKey];
    const unlocked = isPtyInputUnlocked({
      grant,
      sessionKey,
      deviceId: this.options.deviceId,
      biometricAttestedAtMs,
      nowMs: this.now(),
    });
    if (!unlocked || !grant) {
      return false;
    }
    const consentGrantId = grant.consent_grant_id ?? grant.audit_id;
    this.sendControlFrame({
      type: "pty_resize",
      session_key: sessionKey,
      consent_grant_id: consentGrantId,
      cols,
      rows,
    });
    return true;
  }

  /**
   * Revokes a paired device via signed relay REST (`DELETE /v1/devices/{id}`).
   * Never writes optimistic `revoked: true` locally; waits for relay confirmation and
   * authoritative `revocation_list_update` / `inbox_snapshot`.
   */
  async revokeDevice(deviceId: string): Promise<void> {
    const trimmed = deviceId.trim();
    if (!trimmed) {
      throw new Error("Device revocation requires a non-empty deviceId.");
    }
    this.assertConnected();

    const mutationId = `revoke:${trimmed}`;
    this.upsertMutation({
      id: mutationId,
      kind: "device_revoke",
      status: "pending_host",
      deviceId: trimmed,
    });

    const invokeRevoke = async (): Promise<void> => {
      if (this.options.transport.revokeDevice) {
        await this.options.transport.revokeDevice(trimmed);
        return;
      }
      if (this.options.transport.fetchJson) {
        await this.options.transport.fetchJson<unknown>(
          "DELETE",
          `/v1/devices/${encodeURIComponent(trimmed)}`,
        );
        return;
      }
      throw new Error(
        "Relay REST transport is unavailable for device revocation. Refusing unconfirmed local revocation.",
      );
    };

    try {
      await invokeRevoke();
      this.updateMutationStatus(
        mutationId,
        "host_confirmed",
        "Relay confirmed device revocation; awaiting SignedRevocationList update.",
      );
    } catch (err) {
      const error = err instanceof Error ? err : new Error(String(err));
      this.updateMutationStatus(
        mutationId,
        error instanceof ControlPlaneDisconnectedError ? "failed_disconnected" : "rejected",
        error.message,
      );
      throw error;
    }
  }

  /**
   * Submits a fail-closed host pairing enrollment to the relay after verifying the
   * locally derived safety code against `(host_x25519_pub_b64, device_x25519_pub_b64)`.
   */
  async submitPairingEnrollment(req: PairingEnrollmentRequest): Promise<PairingEnrollmentResult> {
    const expectedSafetyCode = deriveDevicePairingSafetyCode(
      req.host_x25519_pub_b64,
      req.device_x25519_pub_b64,
    );
    if (req.derived_safety_code !== expectedSafetyCode) {
      throw new Error(
        "SECURITY VIOLATION: Pairing safety code does not match locally derived host/device key fingerprint.",
      );
    }

    const mutationId = `enroll:${req.host_id}`;
    this.upsertMutation({
      id: mutationId,
      kind: "device_enroll",
      status: "pending_host",
      hostId: req.host_id,
    });

    if (!this.options.transport.submitPairingEnrollment) {
      const err = new Error(
        "Relay enrollment transport is unavailable. Pairing cannot complete without relay DeviceCertificate v2 confirmation.",
      );
      this.updateMutationStatus(mutationId, "rejected", err.message);
      throw err;
    }

    try {
      const result = await this.options.transport.submitPairingEnrollment(req);
      if (result.status === "approved" && (result.certificate || result.certificate_b64)) {
        this.updateMutationStatus(
          mutationId,
          "host_confirmed",
          result.reason ?? "Relay confirmed DeviceCertificate v2 issuance.",
        );
      } else if (result.status === "pending") {
        this.updateMutationStatus(
          mutationId,
          "pending_host",
          result.reason ?? "Enrollment submitted to relay; awaiting Desktop host approval.",
        );
      } else {
        this.updateMutationStatus(
          mutationId,
          "rejected",
          result.reason ?? "Relay rejected pairing enrollment.",
        );
      }
      return result;
    } catch (err) {
      const error = err instanceof Error ? err : new Error(String(err));
      this.updateMutationStatus(mutationId, "rejected", error.message);
      throw error;
    }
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
        this.clearResyncTimer();
        const cursor = this.advanceCursor(event.host_epoch, event.seq, true);
        this.setState({
          ...cursor,
          resyncing: false,
          lastSyncedAtMs: this.now(),
          sessions: [...event.sessions],
          // `wire.rs` names this `open_approvals`; `open_tickets` is the legacy mobile name.
          openTickets: [...(event.open_approvals ?? event.open_tickets ?? [])],
          probeGaps: [...(event.probe_gaps ?? [])],
          ptyGrants: event.pty_grants
            ? Object.fromEntries(event.pty_grants.map((g) => [g.session_key, g]))
            : {},
          pairedDevices: event.paired_devices ? [...event.paired_devices] : [],
        });
        for (const session of event.sessions) {
          this.trackBreakerTransition(session);
        }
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
          lastSyncedAtMs: this.now(),
          sessions: nextSessions,
        });
        this.trackBreakerTransition(event.session);
        break;
      }

      case "approval_created": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const filtered = this.state.openTickets.filter(
          (t) => t.ticket_id !== event.ticket.ticket_id,
        );
        const ticketId = event.ticket.ticket_id;
        const ticketSessionId = event.ticket.session_id;
        const nextSessions = this.state.sessions.map((session) => {
          const matchesSession =
            session.session_key === ticketSessionId ||
            (session.provider_session_id !== undefined &&
              session.provider_session_id === ticketSessionId);
          if (!matchesSession || session.pending_approval_ids.includes(ticketId)) {
            return session;
          }
          return {
            ...session,
            pending_approval_ids: [...session.pending_approval_ids, ticketId],
          };
        });
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          lastSyncedAtMs: this.now(),
          openTickets: [event.ticket, ...filtered],
          sessions: nextSessions,
        });
        break;
      }

      case "approval_resolved": {
        if (event.host_epoch !== undefined && event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const resolved = this.extractApprovalResolved(event);
        if (!resolved) {
          break;
        }
        const remaining = this.state.openTickets.filter((t) => t.ticket_id !== resolved.ticket_id);
        const nextSessions = this.state.sessions.map((session) => {
          if (!session.pending_approval_ids.includes(resolved.ticket_id)) {
            return session;
          }
          return {
            ...session,
            pending_approval_ids: session.pending_approval_ids.filter(
              (id) => id !== resolved.ticket_id,
            ),
          };
        });
        const nextResolvedTickets = this.recordResolvedTicket(resolved);
        const mutationId = `approval:${resolved.ticket_id}`;
        this.clearMutationTimer(mutationId);

        const existingMutation = this.state.pendingMutations[mutationId];
        let nextMutations = this.state.pendingMutations;
        if (existingMutation) {
          const { status, reason } = this.classifyApprovalResolution(resolved);
          nextMutations = {
            ...this.state.pendingMutations,
            [mutationId]: {
              ...existingMutation,
              status,
              reason,
              updatedAtMs: this.now(),
            },
          };
        }
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          lastSyncedAtMs: this.now(),
          openTickets: remaining,
          resolvedTickets: nextResolvedTickets,
          pendingMutations: nextMutations,
          sessions: nextSessions,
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
        const resp = event.payload ?? event.resp;
        if (!resp) break;
        const waiter = this.pendingSteeringPreviews.get(resp.request_id);
        if (waiter) {
          this.pendingSteeringPreviews.delete(resp.request_id);
          this.clearMutationTimer(waiter.mutationId);
          this.updateMutationStatus(waiter.mutationId, "host_confirmed");
          waiter.resolve(resp);
        }
        break;
      }

      case "steering_confirm_resp": {
        const resp = event.payload ?? event.resp;
        if (!resp) break;
        const waiter = this.pendingSteeringConfirms.get(resp.request_id);
        const mutationId = waiter?.mutationId ?? `confirm:${resp.request_id}`;
        const classification = this.classifySteeringConfirmResponse(resp);
        if (waiter) {
          this.pendingSteeringConfirms.delete(resp.request_id);
          this.clearMutationTimer(mutationId);
          this.updateMutationStatus(mutationId, classification.status, classification.reason);
          waiter.resolve(resp);
        } else if (this.state.pendingMutations[mutationId]) {
          this.clearMutationTimer(mutationId);
          this.updateMutationStatus(mutationId, classification.status, classification.reason);
        }
        break;
      }

      case "steering_expired": {
        if (event.host_epoch < this.state.hostEpoch) {
          return;
        }
        const mutationId = `confirm:${event.request_id}`;
        const existingMutation = this.state.pendingMutations[mutationId];
        // `wire.rs` `SteeringExpired` carries `expired_at` (epoch seconds) and no message.
        const expiredMessage =
          event.message ??
          (event.expired_at !== undefined
            ? `Queued steering request ${event.request_id} expired undelivered at ${new Date(event.expired_at * 1000).toISOString()}.`
            : `Queued steering request ${event.request_id} expired undelivered.`);
        this.setState({
          ...this.advanceCursor(event.host_epoch, event.seq),
          pendingMutations: existingMutation
            ? {
                ...this.state.pendingMutations,
                [mutationId]: {
                  ...existingMutation,
                  status: "expired",
                  reason: expiredMessage,
                  updatedAtMs: this.now(),
                },
              }
            : this.state.pendingMutations,
        });
        this.pushBanner({
          severity: "warning",
          kind: "steering_expired",
          title: "Queued Steering Expired",
          message: expiredMessage,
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
          lastSyncedAtMs: this.now(),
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
          lastSyncedAtMs: this.now(),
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

      case "pty_snapshot": {
        for (const listener of this.ptySnapshotListeners) {
          listener(event.session_key, {
            data_b64: event.data_b64,
            truncated: Boolean(event.truncated),
            cols: event.cols,
            rows: event.rows,
          });
        }
        break;
      }

      case "pty_output": {
        for (const listener of this.ptyOutputListeners) {
          listener(event.session_key, event.data_b64);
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
        // `wire.rs` names this `list`; `revocation_list` is the legacy mobile name.
        const revocationList = event.list ?? event.revocation_list;
        if (!revocationList) {
          break;
        }
        this.enqueueRevocationListUpdate(revocationList);
        break;
      }

      case "session_diff_resp": {
        const resolver = this.pendingDiffRequests.get(event.resp.request_id);
        if (resolver) {
          this.pendingDiffRequests.delete(event.resp.request_id);
          resolver(event.resp);
        }
        break;
      }

      case "agent_lifecycle_resp": {
        this.applyLifecycleRespState(event.resp);
        const resolver = this.pendingLifecycleRequests.get(event.resp.request_id);
        if (resolver) {
          this.pendingLifecycleRequests.delete(event.resp.request_id);
          resolver(event.resp);
        }
        break;
      }

      case "ping": {
        // Reply only while a tunnel is live; sendControlFrame fails closed otherwise.
        if (this.tunnel && this.state.connectionState === "connected") {
          this.sendControlFrame({
            type: "pong",
            ts_ms: event.ts_ms,
          });
        }
        break;
      }

      case "pong": {
        if (this.tunnel) {
          this.recordInboundActivity(this.tunnel);
        }
        break;
      }

      case "workspace_stream_chunk": {
        const { chunk } = event;
        let assembler = this.workspaceAssemblers.get(chunk.stream_id);
        if (!assembler) {
          assembler = new WorkspaceStreamAssembler(chunk);
          this.workspaceAssemblers.set(chunk.stream_id, assembler);
        } else {
          assembler.pushChunk(chunk);
        }
        const progress = assembler.getProgress();
        const highestContiguous = assembler.highestContiguousChunk();
        if (highestContiguous !== undefined) {
          this.sendControlFrame({
            type: "workspace_stream_ack",
            ack: {
              stream_id: chunk.stream_id,
              request_id: chunk.request_id,
              last_chunk_index: highestContiguous,
              complete: progress.complete,
            },
          });
        }
        if (progress.complete) {
          const payload = assembler.finishPayload();
          this.workspaceAssemblers.delete(chunk.stream_id);
          const nextSessions = this.state.sessions.map((s) =>
            s.session_key === payload.session_key
              ? {
                  ...s,
                  branch: payload.branch ?? s.branch,
                  dirty_files: payload.dirty_files,
                  diff_files: payload.diff_files,
                  blast_radius: payload.blast_radius ?? s.blast_radius,
                }
              : s,
          );
          this.setState({
            sessions: nextSessions,
            workspaceStreams: {
              ...this.state.workspaceStreams,
              [chunk.session_key]: progress,
            },
          });
        } else {
          this.setState({
            workspaceStreams: {
              ...this.state.workspaceStreams,
              [chunk.session_key]: progress,
            },
          });
        }
        break;
      }

      case "workspace_tx_plan_resp": {
        this.setState({
          workspacePlans: {
            ...this.state.workspacePlans,
            [event.plan.session_key]: event.plan,
          },
        });
        break;
      }

      case "workspace_tx_step_receipt": {
        const existing = this.state.workspaceReceipts[event.receipt.session_key] ?? [];
        const filtered = existing.filter(
          (r) =>
            !(r.tx_id === event.receipt.tx_id && r.step_index === event.receipt.step_index),
        );
        const nextReceipts = [...filtered, event.receipt].sort(
          (a, b) => a.step_index - b.step_index,
        );
        this.setState({
          workspaceReceipts: {
            ...this.state.workspaceReceipts,
            [event.receipt.session_key]: nextReceipts,
          },
        });
        break;
      }

      case "workspace_tx_result": {
        const { result } = event;
        const nextSessions = this.state.sessions.map((s) =>
          s.session_key === result.session_key
            ? {
                ...s,
                branch: result.post_branch ?? s.branch,
                dirty_files:
                  result.post_dirty_files !== undefined ? result.post_dirty_files : s.dirty_files,
              }
            : s,
        );
        this.setState({
          sessions: nextSessions,
          workspaceReceipts: {
            ...this.state.workspaceReceipts,
            [result.session_key]: result.step_receipts,
          },
          workspaceResults: {
            ...this.state.workspaceResults,
            [result.session_key]: result,
          },
        });
        if (result.outcome === "rolled_back") {
          this.pushBanner({
            severity: "warning",
            kind: "tx_rollback",
            title: "Workspace Transaction Rolled Back",
            message:
              result.rollback_summary ??
              result.failure_reason ??
              `Transaction ${result.tx_id} failed and was rolled back on host.`,
            session_key: result.session_key,
          });
        } else if (result.outcome === "manual_recovery_required") {
          this.pushBanner({
            severity: "error",
            kind: "tx_manual_recovery",
            title: "Manual Recovery Required on Host",
            message:
              result.manual_recovery_instructions ??
              result.failure_reason ??
              `Transaction ${result.tx_id} requires manual recovery on desktop.`,
            session_key: result.session_key,
          });
        }
        break;
      }

      case "session_stop_ack": {
        const { ack } = event;
        this.setState({
          hostEpoch: event.host_epoch ?? this.state.hostEpoch,
          lastSeq:
            event.seq !== undefined ? Math.max(this.state.lastSeq, event.seq) : this.state.lastSeq,
          lastStopAcks: {
            ...this.state.lastStopAcks,
            [ack.session_key]: ack,
          },
        });
        const severity =
          ack.outcome === "rejected" || ack.outcome === "revoked"
            ? "error"
            : ack.outcome === "unsupported"
              ? "warning"
              : "info";
        const title =
          ack.outcome === "interrupted"
            ? "Turn Interrupted"
            : ack.outcome === "stopped"
              ? "Session Stopped"
              : ack.outcome === "already_idle"
                ? "Session Already Idle"
                : ack.outcome === "unsupported"
                  ? "Remote Stop Unsupported"
                  : ack.outcome === "revoked"
                    ? "Stop Revoked"
                    : "Stop Rejected";
        this.pushBanner({
          severity,
          kind: "session_stop",
          title,
          message:
            ack.reason ??
            `Session ${ack.session_key} (${ack.mode}) resolved with outcome "${ack.outcome}".`,
          session_key: ack.session_key,
        });
        break;
      }

      case "session_stop_req":
      case "approval_decide":
      case "snapshot_resync_req":
      case "session_diff_req":
      case "agent_lifecycle_req":
      case "pty_subscribe":
      case "pty_unlock_session":
      case "pty_input":
      case "pty_resize":
      case "workspace_inspect_req":
      case "workspace_stream_ack":
      case "workspace_tx_plan_req":
      case "workspace_tx_commit_req":
        break;
    }
  }

  /**
   * Sends an encrypted control-plane frame over the active Noise IK tunnel.
   * Fails closed with `ControlPlaneDisconnectedError` whenever the tunnel is not `connected`.
   */
  sendControlFrame(payload: Record<string, unknown>): void {
    this.assertConnected();
    this.tunnel!.sendEncryptedEvent(payload);
  }

  private assertConnected(): void {
    if (!this.tunnel || this.state.connectionState !== "connected") {
      throw new ControlPlaneDisconnectedError(this.state.connectionState);
    }
  }

  private async awaitTransportMutation<T>(
    mutationId: string,
    fn: () => Promise<T>,
    classify: (result: T) => { status: PendingMutationStatus; reason?: string },
  ): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      let settled = false;
      const finish = (cb: () => void) => {
        if (settled) return;
        settled = true;
        this.clearMutationTimer(mutationId);
        this.disconnectRejectors.delete(mutationId);
        cb();
      };

      this.disconnectRejectors.set(mutationId, (err) => {
        finish(() => {
          this.updateMutationStatus(mutationId, "failed_disconnected", err.message);
          reject(err);
        });
      });

      this.armMutationTimeout(mutationId, () => {
        finish(() => {
          const err = new ControlPlaneMutationTimeoutError(mutationId, this.mutationTimeoutMs);
          this.updateMutationStatus(mutationId, "failed_timeout", err.message);
          if (this.tunnel && this.state.connectionState === "connected") {
            this.requestInboxSnapshot();
          }
          reject(err);
        });
      });

      void fn().then(
        (result) => {
          finish(() => {
            const { status, reason } = classify(result);
            this.updateMutationStatus(mutationId, status, reason);
            resolve(result);
          });
        },
        (err) => {
          finish(() => {
            const error = err instanceof Error ? err : new Error(String(err));
            const status: PendingMutationStatus =
              error instanceof ControlPlaneDisconnectedError
                ? "failed_disconnected"
                : error instanceof ControlPlaneMutationTimeoutError
                  ? "failed_timeout"
                  : "rejected";
            this.updateMutationStatus(mutationId, status, error.message);
            reject(error);
          });
        },
      );
    });
  }

  private classifySteeringConfirmResponse(resp: SteeringConfirmResp): {
    status: PendingMutationStatus;
    reason?: string;
  } {
    if (resp.status === "delivered" || resp.status === "queued") {
      return { status: "host_confirmed", reason: resp.reason };
    }
    if (resp.status === "expired") {
      return { status: "expired", reason: resp.reason ?? "Steering request expired." };
    }
    return { status: "rejected", reason: resp.reason ?? "Steering request rejected by host." };
  }

  private classifyApprovalResolution(resolved: ApprovalResolvedEvent): {
    status: PendingMutationStatus;
    reason?: string;
  } {
    if (resolved.outcome === "applied" && resolved.resolved_by === this.options.deviceId) {
      return {
        status: "host_confirmed",
        reason: resolved.reason ?? `Host confirmed ${resolved.applied_decision ?? "decision"}.`,
      };
    }
    if (resolved.outcome === "expired") {
      return { status: "expired", reason: resolved.reason ?? "Approval ticket expired." };
    }
    if (resolved.outcome === "applied") {
      return {
        status: "rejected",
        reason:
          resolved.reason ??
          `Resolved on ${resolved.resolved_by ?? "desktop"} before this device's decision was applied.`,
      };
    }
    return {
      status: "rejected",
      reason: resolved.reason ?? `Approval ticket resolved with outcome "${resolved.outcome}".`,
    };
  }

  private extractApprovalResolved(
    event: Extract<ControlPlaneEvent, { type: "approval_resolved" }>,
  ): ApprovalResolvedEvent | null {
    if (event.resolved) {
      return event.resolved;
    }
    if (
      typeof event.ticket_id === "string" &&
      typeof event.host_id === "string" &&
      typeof event.outcome === "string" &&
      typeof event.resolved_at === "number"
    ) {
      return {
        ticket_id: event.ticket_id,
        host_id: event.host_id,
        outcome: event.outcome,
        applied_decision: event.applied_decision,
        resolved_by: event.resolved_by,
        reason: event.reason,
        resolved_at: event.resolved_at,
      };
    }
    return null;
  }

  private recordResolvedTicket(
    resolved: ApprovalResolvedEvent,
  ): Readonly<Record<string, ApprovalResolvedEvent>> {
    const next: Record<string, ApprovalResolvedEvent> = {
      ...this.state.resolvedTickets,
      [resolved.ticket_id]: resolved,
    };
    this.resolvedTicketOrder = this.resolvedTicketOrder.filter((id) => id !== resolved.ticket_id);
    this.resolvedTicketOrder.push(resolved.ticket_id);
    while (this.resolvedTicketOrder.length > MAX_RESOLVED_TICKETS) {
      const oldest = this.resolvedTicketOrder.shift();
      if (oldest) {
        delete next[oldest];
      }
    }
    return next;
  }

  private upsertMutation(input: {
    id: string;
    kind: PendingMutationKind;
    status: PendingMutationStatus;
    sessionKey?: string;
    ticketId?: string;
    deviceId?: string;
    decision?: PendingMutation["decision"];
    hostId?: string;
    reason?: string;
  }): void {
    const now = this.now();
    const existing = this.state.pendingMutations[input.id];
    const mutation: PendingMutation = {
      ...input,
      createdAtMs: existing?.createdAtMs ?? now,
      updatedAtMs: now,
    };
    this.setState({
      pendingMutations: {
        ...this.state.pendingMutations,
        [input.id]: mutation,
      },
    });
  }

  private updateMutationStatus(
    id: string,
    status: PendingMutationStatus,
    reason?: string,
  ): void {
    const existing = this.state.pendingMutations[id];
    if (!existing) return;
    this.setState({
      pendingMutations: {
        ...this.state.pendingMutations,
        [id]: {
          ...existing,
          status,
          reason: reason ?? existing.reason,
          updatedAtMs: this.now(),
        },
      },
    });
  }

  private armMutationTimeout(mutationId: string, onTimeout: () => void): void {
    this.clearMutationTimer(mutationId);
    const timer = this.scheduleTimer(() => {
      this.mutationTimers.delete(mutationId);
      onTimeout();
    }, this.mutationTimeoutMs);
    this.mutationTimers.set(mutationId, timer);
  }

  private clearMutationTimer(mutationId: string): void {
    const timer = this.mutationTimers.get(mutationId);
    if (timer !== undefined) {
      this.clearTimer(timer);
      this.mutationTimers.delete(mutationId);
    }
  }

  private failInFlightMutationsOnDisconnect(
    connState: ConnectionState,
    reason: string,
  ): void {
    const disconnectError = new ControlPlaneDisconnectedError(connState, reason);

    for (const [reqId, waiter] of this.pendingSteeringPreviews) {
      this.pendingSteeringPreviews.delete(reqId);
      this.clearMutationTimer(waiter.mutationId);
      this.updateMutationStatus(waiter.mutationId, "failed_disconnected", reason);
      waiter.reject(disconnectError);
    }

    for (const [reqId, waiter] of this.pendingSteeringConfirms) {
      this.pendingSteeringConfirms.delete(reqId);
      this.clearMutationTimer(waiter.mutationId);
      this.updateMutationStatus(waiter.mutationId, "failed_disconnected", reason);
      waiter.reject(disconnectError);
    }

    for (const [mutationId, rejector] of this.disconnectRejectors) {
      this.disconnectRejectors.delete(mutationId);
      rejector(disconnectError);
    }

    let changed = false;
    const nextMutations: Record<string, PendingMutation> = { ...this.state.pendingMutations };
    for (const [id, mutation] of Object.entries(nextMutations)) {
      if (mutation.status === "pending_host" && mutation.kind !== "device_enroll") {
        this.clearMutationTimer(id);
        nextMutations[id] = {
          ...mutation,
          status: "failed_disconnected",
          reason,
          updatedAtMs: this.now(),
        };
        changed = true;
      }
    }
    if (changed) {
      this.setState({ pendingMutations: nextMutations });
    }
  }

  private applyLifecycleRespState(resp: AgentLifecycleResp): void {
    if (resp.status !== "applied") return;
    const idx = this.state.sessions.findIndex((s) => s.session_key === resp.session_key);
    if (idx < 0) return;
    const prev = this.state.sessions[idx];
    const nextSessions = [...this.state.sessions];
    nextSessions[idx] = {
      ...prev,
      presence: resp.presence ?? prev.presence,
      fully_idle: resp.fully_idle ?? prev.fully_idle,
      updated_at_ms: resp.updated_at_ms,
    };
    this.setState({ sessions: nextSessions });
  }

  private trackBreakerTransition(session: SessionSnapshot): void {
    const nextState = session.spend?.breaker_state;
    if (!nextState) {
      return;
    }
    const prevState = this.lastBreakerStateBySession.get(session.session_key);
    this.lastBreakerStateBySession.set(session.session_key, nextState);
    if (isBreakerTripped(nextState) && prevState !== nextState) {
      this.pushBanner({
        severity: "warning",
        kind: "spend_breaker",
        title:
          nextState === "tripped_daily"
            ? "Daily Spend Cap Tripped"
            : "Session Spend Cap Tripped",
        message:
          session.spend?.breaker_reason ??
          `${session.repo_label} (${session.title}) triggered the spend circuit breaker.`,
        session_key: session.session_key,
      });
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

  private enqueueRevocationListUpdate(list: SignedRevocationList): void {
    this.revocationQueue = this.revocationQueue.then(async () => {
      if (
        !list ||
        typeof list !== "object" ||
        typeof list.version !== "number" ||
        !Number.isInteger(list.version) ||
        list.version < 0 ||
        typeof list.issued_at !== "number" ||
        typeof list.expires_at !== "number" ||
        !Array.isArray(list.revoked_device_ids) ||
        typeof list.identity_sig_b64 !== "string" ||
        list.identity_sig_b64.trim().length === 0
      ) {
        this.pushBanner({
          severity: "error",
          kind: "revoked",
          title: "Unverified Revocation Update Rejected",
          message:
            "Rejected malformed or unsigned SignedRevocationList push (fail-closed).",
        });
        return;
      }

      const nowSec = Math.floor(this.now() / 1000);
      if (nowSec >= list.expires_at) {
        this.pushBanner({
          severity: "error",
          kind: "revoked",
          title: "Expired Revocation Update Rejected",
          message: `Rejected expired SignedRevocationList v${list.version} (fail-closed).`,
        });
        return;
      }

      try {
        const minVersion = await this.revocationVersionStore.getMinVersion(this.accountKey);
        if (list.version < minVersion) {
          throw new Error(
            `SignedRevocationList version rollback (got ${list.version}, min ${minVersion}).`,
          );
        }
        const verifiedVersion = await this.verifyRevocationListFn({
          revocations_json: JSON.stringify(list),
          min_revocation_version: minVersion,
          now_sec: nowSec,
        });
        if (!Number.isInteger(verifiedVersion) || verifiedVersion < minVersion) {
          throw new Error(
            `Verified revocation version (${String(verifiedVersion)}) below minimum (${minVersion}).`,
          );
        }
        await this.revocationVersionStore.advanceMinVersion(this.accountKey, verifiedVersion);
      } catch (err) {
        this.pushBanner({
          severity: "error",
          kind: "revoked",
          title: "Unverified Revocation Update Rejected",
          message: `Rejected revocation_list_update (fail-closed): ${
            err instanceof Error ? err.message : String(err)
          }`,
        });
        return;
      }

      const revokedSet = new Set(list.revoked_device_ids);
      if (revokedSet.has(this.options.deviceId)) {
        this.handleRevocationOrDowngrade(
          `This device was revoked (SignedRevocationList v${list.version}).`,
        );
      } else {
        let nextMutations = this.state.pendingMutations;
        for (const revokedId of revokedSet) {
          const mutationId = `revoke:${revokedId}`;
          const existing = nextMutations[mutationId];
          if (existing) {
            nextMutations = {
              ...nextMutations,
              [mutationId]: {
                ...existing,
                status: "host_confirmed",
                reason: `Revoked in SignedRevocationList v${list.version}.`,
                updatedAtMs: this.now(),
              },
            };
          }
        }
        this.setState({
          lastSyncedAtMs: this.now(),
          pairedDevices: this.state.pairedDevices.map((d) =>
            revokedSet.has(d.device_id) ? { ...d, revoked: true } : d,
          ),
          pendingMutations: nextMutations,
        });
      }
    });
  }

  private handleRevocationOrDowngrade(reason: string): void {
    this.closedByUser = true;
    this.clearReconnectTimer();
    this.clearResyncTimer();
    this.clearHeartbeatTimers();
    this.detachAndCloseTunnel(1000, "revoked");
    this.setState({
      connectionState: "revoked",
      resyncing: false,
      lastSyncedAtMs: null,
      sessions: [],
      openTickets: [],
      probeGaps: [],
      ptyGrants: {},
      pairedDevices: [],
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
        this.clearResyncTimer();
        this.detachAndCloseTunnel(4000, "heartbeat_timeout");
        this.setState({ connectionState: "disconnected", resyncing: false });
        this.failInFlightMutationsOnDisconnect(
          "disconnected",
          "Tunnel liveness deadline expired before host confirmation arrived.",
        );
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

  private clearResyncTimer(): void {
    if (this.resyncTimer !== null) {
      this.clearTimer(this.resyncTimer);
      this.resyncTimer = null;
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
