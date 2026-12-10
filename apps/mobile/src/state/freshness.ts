import {
  isPtyInputUnlocked,
  type ConnectionState,
  type ControlPlaneState,
} from "../client/ControlPlaneClient";
import type { PtyConsentGrant, SessionSnapshot } from "../protocol/types";

/**
 * Formats an elapsed timestamp in milliseconds as a concise operator-facing age label.
 * Returns `"Never synced"` when no authoritative host event has been observed yet.
 */
export function formatRelativeAge(timestampMs: number | null, nowMs: number = Date.now()): string {
  if (timestampMs === null) {
    return "Never synced";
  }
  const diffSec = Math.max(0, Math.floor((nowMs - timestampMs) / 1000));
  if (diffSec < 5) return "just now";
  if (diffSec < 60) return `${diffSec}s ago`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  return `${diffDay}d ago`;
}

/** Formats a remaining duration in seconds as a compact countdown (`42s`, `2m 15s`, `0s`). */
export function formatCountdownSeconds(remainingSec: number): string {
  const clamped = Math.max(0, Math.floor(remainingSec));
  if (clamped < 60) return `${clamped}s`;
  const mins = Math.floor(clamped / 60);
  const secs = clamped % 60;
  return secs > 0 ? `${mins}m ${secs}s` : `${mins}m`;
}

export interface ExpiryState {
  readonly remainingSec: number;
  readonly expired: boolean;
  readonly label: string;
}

/** Computes live expiry status for an approval ticket (`expires_at` in Unix seconds). */
export function getTicketExpiryState(
  expiresAtSec: number,
  nowMs: number = Date.now(),
): ExpiryState {
  const remainingSec = Math.max(0, expiresAtSec - Math.floor(nowMs / 1000));
  const expired = remainingSec <= 0;
  return {
    remainingSec,
    expired,
    label: expired ? "Expired" : `Expires in ${formatCountdownSeconds(remainingSec)}`,
  };
}

/** Computes live expiry status for a scanned pairing QR payload (`expires_at_ms` in Unix ms). */
export function getPairExpiryState(
  expiresAtMs: number,
  nowMs: number = Date.now(),
): ExpiryState {
  const remainingMs = expiresAtMs - nowMs;
  const remainingSec = remainingMs > 0 ? Math.ceil(remainingMs / 1000) : 0;
  const expired = remainingMs <= 0;
  return {
    remainingSec,
    expired,
    label: expired ? "Expired" : `Expires in ${formatCountdownSeconds(remainingSec)}`,
  };
}

export type FreshnessBannerTone = "connected" | "warning" | "info" | "danger";

export interface FreshnessBannerModel {
  readonly statusLabel: string;
  readonly syncLabel: string;
  readonly tone: FreshnessBannerTone;
  readonly isReadOnly: boolean;
  readonly canResync: boolean;
  readonly showBanner: boolean;
  readonly bannerTitle: string | null;
  readonly bannerMessage: string | null;
}

/**
 * Derives the shared freshness banner presentation and `Resync` enablement from `ControlPlaneState`.
 * Ensures all five mobile screens report identical connection and staleness semantics.
 */
export function getFreshnessBannerModel(
  state: Pick<ControlPlaneState, "connectionState" | "resyncing" | "lastSyncedAtMs">,
  nowMs: number = Date.now(),
): FreshnessBannerModel {
  const syncAge = formatRelativeAge(state.lastSyncedAtMs, nowMs);
  const syncLabel = state.lastSyncedAtMs === null ? "Never synced" : `Synced ${syncAge}`;
  const statusLabel = `Relay: ${state.connectionState.toUpperCase()}${state.resyncing ? " · RESYNCING" : ""}`;

  if (state.connectionState === "revoked") {
    return {
      statusLabel,
      syncLabel,
      tone: "danger",
      isReadOnly: true,
      canResync: false,
      showBanner: true,
      bannerTitle: "Device Access Revoked",
      bannerMessage:
        "This device was revoked or remote control entitlement was downgraded. Cached host data has been cleared.",
    };
  }

  if (state.connectionState === "disconnected") {
    return {
      statusLabel,
      syncLabel,
      tone: "warning",
      isReadOnly: true,
      canResync: false,
      showBanner: true,
      bannerTitle: "Showing Cached Snapshot (Read-Only)",
      bannerMessage:
        state.lastSyncedAtMs !== null
          ? `Relay disconnected (last synced ${syncAge}). Actions are locked until host resyncs.`
          : "Relay disconnected. Actions are locked until host connects and syncs.",
    };
  }

  if (state.connectionState === "connecting" || state.connectionState === "handshaking") {
    return {
      statusLabel,
      syncLabel,
      tone: "info",
      isReadOnly: true,
      canResync: false,
      showBanner: true,
      bannerTitle: "Connecting to Host Relay (Read-Only)",
      bannerMessage:
        "Establishing encrypted Noise IK tunnel. Actions remain locked until host state is live.",
    };
  }

  if (state.resyncing) {
    return {
      statusLabel,
      syncLabel,
      tone: "info",
      isReadOnly: false,
      canResync: false,
      showBanner: true,
      bannerTitle: "Resyncing Host Snapshot",
      bannerMessage:
        "Refreshing authoritative sessions and approvals from host. Mutating actions are paused.",
    };
  }

  return {
    statusLabel,
    syncLabel,
    tone: "connected",
    isReadOnly: false,
    canResync: true,
    showBanner: false,
    bannerTitle: null,
    bannerMessage: null,
  };
}

export interface ActionGateResult {
  readonly allowed: boolean;
  readonly reason: string | null;
}

/** Centralized gate for hardware-signed approval decisions. */
export function getApprovalActionGate(params: {
  connectionState: ConnectionState;
  resyncing: boolean;
  expiresAtSec: number;
  nowMs?: number;
  busy?: boolean;
}): ActionGateResult {
  const nowMs = params.nowMs ?? Date.now();
  const { expired } = getTicketExpiryState(params.expiresAtSec, nowMs);
  if (params.busy) {
    return { allowed: false, reason: "Waiting for Biometric Signature..." };
  }
  if (expired) {
    return { allowed: false, reason: "Approval Ticket Expired" };
  }
  if (params.connectionState === "revoked") {
    return { allowed: false, reason: "Revoked — Signing Disabled" };
  }
  if (params.connectionState !== "connected") {
    return { allowed: false, reason: "Offline — Signing Disabled" };
  }
  if (params.resyncing) {
    return { allowed: false, reason: "Resyncing — Signing Paused" };
  }
  return { allowed: true, reason: null };
}

export interface SteeringActionGate {
  readonly canPreview: boolean;
  readonly canConfirm: boolean;
  readonly reason: string | null;
}

/** Centralized gate for two-step steering preview and biometric confirmation. */
export function getSteeringActionGate(params: {
  connectionState: ConnectionState;
  resyncing: boolean;
  busy: boolean;
  hasDraft: boolean;
}): SteeringActionGate {
  if (params.connectionState === "revoked") {
    return { canPreview: false, canConfirm: false, reason: "Revoked — Steering Disabled" };
  }
  if (params.connectionState !== "connected") {
    return { canPreview: false, canConfirm: false, reason: "Offline — Steering Disabled" };
  }
  if (params.resyncing) {
    return { canPreview: false, canConfirm: false, reason: "Resyncing — Steering Paused" };
  }
  return {
    canPreview: params.hasDraft && !params.busy,
    canConfirm: !params.busy,
    reason: null,
  };
}

/**
 * Produces a deterministic fingerprint of the session fields that can alter steering routing.
 * Any change invalidates a cached `SteeringPreviewResp` in `SteeringBar`.
 */
export function getSteeringSessionFingerprint(
  session: Pick<SessionSnapshot, "session_key" | "updated_at_ms" | "presence" | "fully_idle">,
): string {
  return `${session.session_key}|${session.updated_at_ms}|${session.presence}|${session.fully_idle ? "1" : "0"}`;
}

/** Centralized gate for revoking a paired device. */
export function getRevokeActionGate(params: {
  connectionState: ConnectionState;
  resyncing: boolean;
}): ActionGateResult {
  if (params.connectionState === "revoked") {
    return { allowed: false, reason: "Device access revoked" };
  }
  if (params.connectionState !== "connected") {
    return { allowed: false, reason: "Offline — reconnect to revoke" };
  }
  if (params.resyncing) {
    return { allowed: false, reason: "Resyncing — wait before revoking" };
  }
  return { allowed: true, reason: null };
}

export interface PtyActionGate {
  readonly inputUnlocked: boolean;
  readonly canStepUp: boolean;
  readonly reason: string | null;
}

/** Centralized gate for PTY input unlock and biometric step-up eligibility. */
export function getPtyActionGate(params: {
  connectionState: ConnectionState;
  sessionActive: boolean;
  grant: PtyConsentGrant | undefined;
  sessionKey: string;
  deviceId: string;
  biometricAttestedAtMs: number | null;
  nowMs?: number;
}): PtyActionGate {
  const nowMs = params.nowMs ?? Date.now();
  if (params.connectionState !== "connected") {
    return {
      inputUnlocked: false,
      canStepUp: false,
      reason:
        params.connectionState === "revoked"
          ? "Device access revoked — PTY input is locked."
          : "Relay disconnected — PTY input is locked until reconnected.",
    };
  }
  if (!params.sessionActive) {
    return {
      inputUnlocked: false,
      canStepUp: false,
      reason: "Session is no longer active on host — PTY input is locked.",
    };
  }
  const hasActiveGrant = Boolean(
    params.grant &&
      params.grant.scope === "pty.input" &&
      params.grant.session_key === params.sessionKey &&
      params.grant.device_id === params.deviceId &&
      params.grant.expires_at_ms > nowMs,
  );
  if (!hasActiveGrant) {
    return {
      inputUnlocked: false,
      canStepUp: false,
      reason:
        "Desktop has not granted active time-boxed `pty.input` consent for this session. Grant consent from Waylode Desktop first.",
    };
  }
  const inputUnlocked = isPtyInputUnlocked({
    grant: params.grant,
    sessionKey: params.sessionKey,
    deviceId: params.deviceId,
    biometricAttestedAtMs: params.biometricAttestedAtMs,
    nowMs,
  });
  return {
    inputUnlocked,
    canStepUp: !inputUnlocked,
    reason: null,
  };
}
