import fs from "node:fs";
import path from "node:path";
import { describe, expect, it, vi } from "vitest";
import {
  formatLastSynced,
  getOfflineStripLabel,
} from "../src/components/offlineStatusFormatting";
import {
  handleAppStateTransition,
  type ForegroundResyncClient,
} from "../src/state/appStateLifecycle";
import type { ConnectionState } from "../src/client/ControlPlaneClient";

const MOBILE_ROOT = path.resolve(__dirname, "..");

function makeMockLifecycleClient(connectionState: ConnectionState) {
  const connect = vi.fn();
  const requestInboxSnapshot = vi.fn();
  const client: ForegroundResyncClient = {
    getState: () => ({ connectionState }),
    connect,
    requestInboxSnapshot,
  };
  return { client, connect, requestInboxSnapshot };
}

describe("Foreground AppState transition lifecycle", () => {
  it("triggers connect() when returning to active while disconnected", () => {
    const { client, connect, requestInboxSnapshot } = makeMockLifecycleClient("disconnected");
    expect(handleAppStateTransition("background", "active", client)).toBe("connect");
    expect(connect).toHaveBeenCalledTimes(1);
    expect(requestInboxSnapshot).not.toHaveBeenCalled();
  });

  it("triggers requestInboxSnapshot() when returning to active while connected", () => {
    const { client, connect, requestInboxSnapshot } = makeMockLifecycleClient("connected");
    expect(handleAppStateTransition("inactive", "active", client)).toBe("resync");
    expect(requestInboxSnapshot).toHaveBeenCalledTimes(1);
    expect(connect).not.toHaveBeenCalled();
  });

  it("does nothing on non-active transitions or when already active/connecting/revoked", () => {
    for (const [prev, next, conn] of [
      ["active", "background", "connected"],
      ["active", "inactive", "disconnected"],
      ["active", "active", "disconnected"],
      ["background", "inactive", "disconnected"],
      ["background", "active", "connecting"],
      ["background", "active", "handshaking"],
      ["background", "active", "revoked"],
    ] as const) {
      const { client, connect, requestInboxSnapshot } = makeMockLifecycleClient(conn);
      expect(handleAppStateTransition(prev, next, client)).toBe("noop");
      expect(connect).not.toHaveBeenCalled();
      expect(requestInboxSnapshot).not.toHaveBeenCalled();
    }
  });
});

describe("OfflineStatusStrip formatting", () => {
  const now = 1_700_000_000_000;

  it("formats relative last-synced timestamps across all ranges", () => {
    expect(formatLastSynced(null, now)).toBe("Never synced");
    expect(formatLastSynced(now, now)).toBe("Last synced just now");
    expect(formatLastSynced(now - 9_000, now)).toBe("Last synced just now");
    expect(formatLastSynced(now - 25_000, now)).toBe("Last synced 25s ago");
    expect(formatLastSynced(now - 4 * 60_000, now)).toBe("Last synced 4m ago");
    expect(formatLastSynced(now - 2 * 3_600_000, now)).toBe("Last synced 2h ago");
    expect(formatLastSynced(now - 3 * 86_400_000, now)).toBe("Last synced 3d ago");
  });

  it("maps connection states to concise offline strip labels", () => {
    expect(getOfflineStripLabel("disconnected")).toBe("Offline · Cached state");
    expect(getOfflineStripLabel("connecting")).toBe("Reconnecting · Cached state");
    expect(getOfflineStripLabel("handshaking")).toBe("Reconnecting · Cached state");
    expect(getOfflineStripLabel("revoked")).toBe("Revoked · Disconnected");
  });
});

describe("Mobile offline guardrails and screen wiring", () => {
  it("adds zero native network-state packages to apps/mobile/package.json", () => {
    const pkg = JSON.parse(
      fs.readFileSync(path.join(MOBILE_ROOT, "package.json"), "utf8"),
    ) as { dependencies: Record<string, string> };
    const depNames = Object.keys(pkg.dependencies);
    expect(depNames).not.toContain("@react-native-community/netinfo");
    expect(depNames).not.toContain("expo-network");
  });

  it("renders OfflineStatusStrip on inbox, session, and approval screens and guards approval dispatch", () => {
    const inboxSrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/index.tsx"), "utf8");
    const sessionSrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/sessions/[key].tsx"), "utf8");
    const approvalSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/approvals/[ticketId].tsx"),
      "utf8",
    );
    const steeringSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/components/SteeringBar.tsx"),
      "utf8",
    );

    expect(inboxSrc).toContain("<OfflineStatusStrip");
    expect(sessionSrc).toContain("<OfflineStatusStrip");
    expect(approvalSrc).toContain("<OfflineStatusStrip");

    // Approval screen must guard offline state, catch NotConnectedError, and gate "dispatched to host"
    expect(approvalSrc).toContain("NotConnectedError");
    expect(approvalSrc).toContain("Not sent: relay is disconnected.");
    expect(approvalSrc).toContain("disabled={busy || !isConnected}");
    expect(approvalSrc).toMatch(/outcome\.status === "signed" && outcome\.signed_decision && isConnected/);

    // SteeringBar must disable remote steering while disconnected
    expect(steeringSrc).toContain("NotConnectedError");
    expect(steeringSrc).toContain("!isConnected");
  });
});
