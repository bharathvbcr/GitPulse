import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  formatCountdownSeconds,
  formatRelativeAge,
  getApprovalActionGate,
  getFreshnessBannerModel,
  getPairExpiryState,
  getPtyActionGate,
  getRevokeActionGate,
  getSteeringActionGate,
  getSteeringSessionFingerprint,
  getTicketExpiryState,
} from "../src/state/freshness";
import type { PtyConsentGrant, SessionSnapshot } from "../src/protocol/types";

const MOBILE_ROOT = path.resolve(__dirname, "..");

function makeSession(overrides: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    session_key: "claude:repo:1",
    repo_path: "/repo",
    repo_label: "GitPulse",
    worktree_path: "/repo",
    branch: "main",
    harness: "claude",
    title: "Fix relay reconnect state",
    presence: "running",
    fully_idle: false,
    capabilities: {
      harness: "claude",
      approval_channel: "presence_gated_hook",
      supports_remote_approval: true,
      supports_active_steering: true,
      supports_idle_wake: true,
      ungated: false,
      pty_input_enabled: true,
    },
    active_subagents: [],
    pending_approval_ids: [],
    updated_at_ms: 1_700_000_000_000,
    ...overrides,
  };
}

describe("Shared freshness formatting and banner state machine", () => {
  it("formats relative ages and countdowns accurately", () => {
    const now = 1_700_000_120_000;
    expect(formatRelativeAge(null, now)).toBe("Never synced");
    expect(formatRelativeAge(now - 2_000, now)).toBe("just now");
    expect(formatRelativeAge(now - 42_000, now)).toBe("42s ago");
    expect(formatRelativeAge(now - 120_000, now)).toBe("2m ago");
    expect(formatRelativeAge(now - 7_200_000, now)).toBe("2h ago");
    expect(formatRelativeAge(now - 172_800_000, now)).toBe("2d ago");

    expect(formatCountdownSeconds(0)).toBe("0s");
    expect(formatCountdownSeconds(42)).toBe("42s");
    expect(formatCountdownSeconds(60)).toBe("1m");
    expect(formatCountdownSeconds(135)).toBe("2m 15s");
  });

  it("derives FreshnessBanner model for connected, resyncing, disconnected, connecting, and revoked states", () => {
    const now = 1_700_000_120_000;

    const connected = getFreshnessBannerModel(
      { connectionState: "connected", resyncing: false, lastSyncedAtMs: now - 10_000 },
      now,
    );
    expect(connected.showBanner).toBe(false);
    expect(connected.canResync).toBe(true);
    expect(connected.isReadOnly).toBe(false);
    expect(connected.syncLabel).toBe("Synced 10s ago");

    const resyncing = getFreshnessBannerModel(
      { connectionState: "connected", resyncing: true, lastSyncedAtMs: now - 10_000 },
      now,
    );
    expect(resyncing.showBanner).toBe(true);
    expect(resyncing.canResync).toBe(false);
    expect(resyncing.bannerTitle).toContain("Resyncing");

    const disconnected = getFreshnessBannerModel(
      { connectionState: "disconnected", resyncing: false, lastSyncedAtMs: now - 120_000 },
      now,
    );
    expect(disconnected.showBanner).toBe(true);
    expect(disconnected.canResync).toBe(false);
    expect(disconnected.isReadOnly).toBe(true);
    expect(disconnected.tone).toBe("warning");
    expect(disconnected.bannerTitle).toBe("Showing Cached Snapshot (Read-Only)");
    expect(disconnected.bannerMessage).toContain("2m ago");

    const connecting = getFreshnessBannerModel(
      { connectionState: "connecting", resyncing: false, lastSyncedAtMs: null },
      now,
    );
    expect(connecting.showBanner).toBe(true);
    expect(connecting.canResync).toBe(false);
    expect(connecting.isReadOnly).toBe(true);
    expect(connecting.syncLabel).toBe("Never synced");

    const revoked = getFreshnessBannerModel(
      { connectionState: "revoked", resyncing: false, lastSyncedAtMs: null },
      now,
    );
    expect(revoked.showBanner).toBe(true);
    expect(revoked.canResync).toBe(false);
    expect(revoked.isReadOnly).toBe(true);
    expect(revoked.tone).toBe("danger");
  });
});

describe("Centralized action gating", () => {
  it("ticks ticket expiry to 0s and gates approval signing on expiry, offline, and resyncing", () => {
    const expiresAtSec = 1_700_000_010;
    expect(getTicketExpiryState(expiresAtSec, 1_700_000_005_000)).toEqual({
      remainingSec: 5,
      expired: false,
      label: "Expires in 5s",
    });
    expect(getTicketExpiryState(expiresAtSec, 1_700_000_010_000)).toEqual({
      remainingSec: 0,
      expired: true,
      label: "Expired",
    });

    // Connected + unexpired -> allowed
    expect(
      getApprovalActionGate({
        connectionState: "connected",
        resyncing: false,
        expiresAtSec,
        nowMs: 1_700_000_005_000,
      }),
    ).toEqual({ allowed: true, reason: null });

    // Expired at 0s -> blocked
    expect(
      getApprovalActionGate({
        connectionState: "connected",
        resyncing: false,
        expiresAtSec,
        nowMs: 1_700_000_010_000,
      }).allowed,
    ).toBe(false);

    // Offline -> blocked
    expect(
      getApprovalActionGate({
        connectionState: "disconnected",
        resyncing: false,
        expiresAtSec,
        nowMs: 1_700_000_005_000,
      }).allowed,
    ).toBe(false);

    // Resyncing -> blocked
    expect(
      getApprovalActionGate({
        connectionState: "connected",
        resyncing: true,
        expiresAtSec,
        nowMs: 1_700_000_005_000,
      }).allowed,
    ).toBe(false);
  });

  it("ticks pairing QR expiry and disables Revoke offline", () => {
    const expiresAtMs = 1_700_000_010_000;
    expect(getPairExpiryState(expiresAtMs, 1_700_000_008_500)).toEqual({
      remainingSec: 2,
      expired: false,
      label: "Expires in 2s",
    });
    expect(getPairExpiryState(expiresAtMs, 1_700_000_010_000)).toEqual({
      remainingSec: 0,
      expired: true,
      label: "Expired",
    });

    expect(getRevokeActionGate({ connectionState: "connected", resyncing: false }).allowed).toBe(true);
    expect(getRevokeActionGate({ connectionState: "disconnected", resyncing: false }).allowed).toBe(false);
    expect(getRevokeActionGate({ connectionState: "revoked", resyncing: false }).allowed).toBe(false);
    expect(getRevokeActionGate({ connectionState: "connected", resyncing: true }).allowed).toBe(false);
  });

  it("gates steering preview/confirm offline or resyncing and changes fingerprint on session updates", () => {
    expect(
      getSteeringActionGate({
        connectionState: "connected",
        resyncing: false,
        busy: false,
        hasDraft: true,
      }),
    ).toEqual({ canPreview: true, canConfirm: true, reason: null });

    expect(
      getSteeringActionGate({
        connectionState: "disconnected",
        resyncing: false,
        busy: false,
        hasDraft: true,
      }),
    ).toMatchObject({ canPreview: false, canConfirm: false });

    expect(
      getSteeringActionGate({
        connectionState: "connected",
        resyncing: true,
        busy: false,
        hasDraft: true,
      }),
    ).toMatchObject({ canPreview: false, canConfirm: false });

    const base = makeSession();
    const fpBase = getSteeringSessionFingerprint(base);
    expect(getSteeringSessionFingerprint(makeSession({ session_key: "other:1" }))).not.toBe(fpBase);
    expect(getSteeringSessionFingerprint(makeSession({ updated_at_ms: base.updated_at_ms + 1 }))).not.toBe(fpBase);
    expect(getSteeringSessionFingerprint(makeSession({ presence: "idle" }))).not.toBe(fpBase);
    expect(getSteeringSessionFingerprint(makeSession({ fully_idle: true }))).not.toBe(fpBase);
  });

  it("locks PTY input when disconnected or session disappears from state.sessions", () => {
    const nowMs = 1_700_000_010_000;
    const grant: PtyConsentGrant = {
      session_key: "claude:repo:1",
      host_id: "host-1",
      device_id: "ios-dev-1",
      scope: "pty.input",
      granted_at_ms: nowMs - 5_000,
      expires_at_ms: nowMs + 60_000,
      audit_id: "aud-1",
    };

    expect(
      getPtyActionGate({
        connectionState: "connected",
        sessionActive: true,
        grant,
        sessionKey: "claude:repo:1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: nowMs - 1_000,
        nowMs,
      }),
    ).toEqual({ inputUnlocked: true, canStepUp: false, reason: null });

    expect(
      getPtyActionGate({
        connectionState: "disconnected",
        sessionActive: true,
        grant,
        sessionKey: "claude:repo:1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: nowMs - 1_000,
        nowMs,
      }),
    ).toMatchObject({ inputUnlocked: false, canStepUp: false });

    expect(
      getPtyActionGate({
        connectionState: "connected",
        sessionActive: false,
        grant,
        sessionKey: "claude:repo:1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: nowMs - 1_000,
        nowMs,
      }),
    ).toMatchObject({ inputUnlocked: false, canStepUp: false });
  });

  it("mounts FreshnessBanner across all five mobile routes", () => {
    const routes = [
      "app/index.tsx",
      "app/sessions/[key].tsx",
      "app/approvals/[ticketId].tsx",
      "app/pty/[sessionKey].tsx",
      "app/pair.tsx",
    ];
    for (const relPath of routes) {
      const src = fs.readFileSync(path.join(MOBILE_ROOT, relPath), "utf8");
      expect(src, `${relPath} must import FreshnessBanner`).toContain("FreshnessBanner");
      expect(src, `${relPath} must render <FreshnessBanner`).toMatch(/<FreshnessBanner[\s/>]/);
    }
  });
});
