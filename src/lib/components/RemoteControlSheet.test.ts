import { describe, it, expect, vi, beforeEach } from "vitest";
import { render } from "svelte/server";
import RemoteControlSheet from "./RemoteControlSheet.svelte";
import {
  buildPairingMatrix,
  generatePairingQr,
  getRemoteControlStatus,
  grantPtyConsent,
  provisionRemoteKeychain,
  revokePairedDevice,
  revokePtyConsent,
  saveRemoteControlConfig,
  type RemoteControlStatusDto,
} from "../remote/remoteControl";

const invokeMock = vi.fn();

vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

function macStatus(overrides: Partial<RemoteControlStatusDto> = {}): RemoteControlStatusDto {
  return {
    platform_supported: true,
    platform_notice: null,
    keychain_status: { status: "unlocked", access_group: "com.gitpulse.desktop.shared" },
    keychain_provisioned: true,
    config: {
      version: 1,
      remote_control_enabled: true,
      tier: "pro",
      relay_url: "wss://relay.gitpulse.dev",
      keychain_access_group: "com.gitpulse.desktop.shared",
      pty_input_entitled: true,
      workspace_roots: [],
      allow_insecure_loopback: false,
    },
    gate_allowed: true,
    gate_reason: null,
    tunnel_state: "running",
    host_device_id: "host-aabbccdd11223344",
    paired_devices: [
      {
        device_id: "mob-iphone-1",
        label: "iPhone 16 Pro",
        connected: true,
        revoked: false,
        last_seen_ms: 1700000000000,
      },
    ],
    active_pty_consents: [],
    pty_input_entitled: true,
    ...overrides,
  };
}

describe("RemoteControlSheet", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("renders macOS Data Protection Keychain fail-closed notice on non-macOS hosts", () => {
    const { body } = render(RemoteControlSheet, {
      props: {
        isOpen: true,
        onClose: () => {},
        initialStatus: macStatus({
          platform_supported: false,
          platform_notice:
            "Remote Control requires the macOS Data Protection Keychain to store host trust anchors securely.",
          keychain_status: { status: "unavailable", reason: "non-macOS host" },
          keychain_provisioned: false,
          gate_allowed: false,
          tunnel_state: "blocked",
        }),
      },
    });

    expect(body).toContain('data-testid="remote-non-macos-notice"');
    expect(body).toContain("macOS Data Protection Keychain Required");
    expect(body).toContain("macOS Only");
    expect(body).not.toContain('data-testid="remote-provision-keychain-btn"');
  });

  it("renders the 3-step guided setup wizard on macOS hosts", () => {
    const { body } = render(RemoteControlSheet, {
      props: {
        isOpen: true,
        onClose: () => {},
        initialStatus: macStatus(),
      },
    });

    expect(body).toContain('data-testid="remote-step-1-tab"');
    expect(body).toContain('data-testid="remote-step-2-tab"');
    expect(body).toContain('data-testid="remote-step-3-tab"');
    expect(body).toContain('data-testid="remote-provision-keychain-btn"');
    expect(body).toContain('data-testid="remote-save-config-btn"');
    expect(body).toContain("Tunnel Running");
    expect(body).not.toContain('data-testid="remote-non-macos-notice"');
  });

  it("builds a deterministic ISO/IEC 18004 pairing QR matrix with finder patterns", () => {
    const m1 = buildPairingMatrix('{"v":1,"host_id":"h1"}');
    const m2 = buildPairingMatrix('{"v":1,"host_id":"h1"}');
    // 22-byte UTF-8 payload fits in QR Version 2 (25x25) at EC level L
    expect(m1).toHaveLength(25);
    expect(m1[0]).toHaveLength(25);
    expect(m1).toEqual(m2);
    // Top-left, top-right, and bottom-left 7x7 finder patterns
    const n = m1.length;
    for (const [r0, c0] of [
      [0, 0],
      [0, n - 7],
      [n - 7, 0],
    ]) {
      expect(m1[r0][c0]).toBe(true);
      expect(m1[r0][c0 + 6]).toBe(true);
      expect(m1[r0 + 6][c0]).toBe(true);
      expect(m1[r0 + 3][c0 + 3]).toBe(true);
      expect(m1[r0 + 1][c0 + 1]).toBe(false);
    }
    // Dark module at (4*v + 9, 8) = (17, 8) for Version 2
    expect(m1[n - 8][8]).toBe(true);
  });

  it("wires all 7 remote control IPC wrappers and clamps PTY consent TTL to <= 15m", async () => {
    invokeMock.mockResolvedValue({});
    await getRemoteControlStatus();
    expect(invokeMock).toHaveBeenCalledWith("cmd_remote_status");

    const cfg = macStatus().config;
    await saveRemoteControlConfig(cfg);
    expect(invokeMock).toHaveBeenCalledWith("cmd_remote_save_config", { config: cfg });

    await provisionRemoteKeychain(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_remote_provision_keychain", { rotate: true });

    await generatePairingQr();
    expect(invokeMock).toHaveBeenCalledWith("cmd_remote_generate_pairing_qr");

    await revokePairedDevice("mob-iphone-1");
    expect(invokeMock).toHaveBeenCalledWith("cmd_remote_revoke_device", {
      deviceId: "mob-iphone-1",
    });

    // Clamps requested 3600s down to 900s (15 min max)
    await grantPtyConsent("sess-1", "mob-iphone-1", 3600);
    expect(invokeMock).toHaveBeenCalledWith("cmd_remote_grant_pty_consent", {
      sessionId: "sess-1",
      mobileDeviceId: "mob-iphone-1",
      ttlSecs: 900,
    });

    await revokePtyConsent("tok-1");
    expect(invokeMock).toHaveBeenCalledWith("cmd_remote_revoke_pty_consent", {
      tokenId: "tok-1",
    });
  });
});
