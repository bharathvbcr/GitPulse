import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  buildMobileAppConfig,
  WAYLODE_IOS_APP_GROUP,
  validateMobileAppConfig,
} from "../app.config";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  APPROVAL_NOTIFICATION_ACTIONS,
  assertNoLockScreenApproveActions,
  describePushExtensionsPlan,
  NOTIFICATION_CATEGORIES,
  withWaylodePushExtensions,
} from "../plugins/with-nse";
import {
  __setWaylodeCryptoBindingForTests,
  __setWaylodeJsiModuleForTests,
  assertJsiBoundaryClean,
  assertNoRawKeyMaterial,
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
  JSI_FORBIDDEN_KEY_BEARING_EXPORTS,
  JSI_SAFE_ALLOWED_EXPORTS,
  WaylodeCrypto,
  type NativeWaylodeCryptoBinding,
  type SignedApprovalDecision,
  type SignedSteeringConfirm,
  type WaylodeJsiTurboModule,
} from "../modules/waylode-crypto/src/index";
import {
  ControlPlaneClient,
  isPtyInputUnlocked,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import { parsePairingQrPayload } from "../src/protocol/types";

const MOBILE_ROOT = path.resolve(__dirname, "..");

function makeValidDecision(
  overrides: Partial<SignedApprovalDecision> = {},
): SignedApprovalDecision {
  return {
    host_id: "host-mac-1",
    ticket_id: "tkt-123",
    input_sha256: "a".repeat(64),
    decision: "allow_once",
    nonce: "nonce-1",
    issued_at: 1_700_000_000,
    expires_at: 1_700_001_800,
    device_id: "ios-dev-1",
    sig_p256_der_b64: "MEUCIQDfakep256sig==",
    ...overrides,
  };
}

function makeMockBinding(
  overrides: Partial<NativeWaylodeCryptoBinding> = {},
): NativeWaylodeCryptoBinding {
  return {
    async ensureDeviceKeys() {
      return {
        device_id: "ios-dev-1",
        ed25519_pub_b64: "edPubB64==",
        x25519_pub_b64: "xPubB64==",
        approval_pub_p256_b64: "BAp256Sec1PubB64==",
        hardware_backed: true,
        key_storage_backend: "ios_secure_enclave",
      };
    },
    async hashCanonical() {
      return "a".repeat(64);
    },
    async renderCanonicalToolInput(_toolName, toolInputJson) {
      return toolInputJson;
    },
    async signRelayRequest() {
      return {
        "X-GitPulse-Device": "ios-dev-1",
        "X-GitPulse-Timestamp": "1700000000000",
        "X-GitPulse-Signature": "sigB64==",
      };
    },
    async openPreview() {
      return {
        ticket_id: "tkt-123",
        title: "Approval Required",
        subtitle: "Bash",
        body: "Open Waylode to inspect",
      };
    },
    async tunnelInitiatorNew() {
      return { session_id: "sess-1", handshake_init_b64: "initB64==" };
    },
    async tunnelHandshakeComplete() {
      return { session_id: "sess-1", handshake_hash_b64: "hashB64==" };
    },
    async tunnelEncrypt() {
      return "ctB64==";
    },
    async tunnelDecrypt() {
      return "ptB64==";
    },
    async tunnelClose() {},
    async presentApprovalSheet(req) {
      return {
        status: "signed",
        computed_input_sha256: req.expected_input_sha256,
        signed_decision: makeValidDecision({
          host_id: req.host_id,
          ticket_id: req.ticket_id,
          input_sha256: req.expected_input_sha256,
          decision: "allow_once",
        }),
      };
    },
    async presentSteeringConfirmSheet(req) {
      const sha = "c".repeat(64);
      return {
        status: "signed",
        computed_text_sha256: sha,
        signed_confirm: {
          host_id: req.host_id,
          session_key: req.session_key,
          request_id: req.request_id,
          expect_route: req.expect_route,
          text_sha256: sha,
          issued_at: 1_700_000_000,
          expires_at: 1_700_000_300,
          nonce: "steer-nonce-1",
          device_id: "ios-dev-1",
          sig_p256_der_b64: "MEUCIQDsteeringp256sig==",
        },
      };
    },
    async signDenyDecision(req) {
      return makeValidDecision({
        host_id: req.host_id,
        ticket_id: req.ticket_id,
        input_sha256: req.input_sha256,
        decision: req.decision,
      });
    },
    async verifyApprovalDecision() {
      return "allow_once";
    },
    async authenticateBiometricStepUp() {
      return { ok: true, attested_at_ms: Date.now() };
    },
    async pinAccountIdentityKey() {},
    async pinHostEd25519PubKey() {},
    ...overrides,
  };
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
  __setWaylodeJsiModuleForTests(null);
});

describe("Opus M1: No lock-screen Approve action exists anywhere", () => {
  it("notification categories expose ONLY Deny and Deny & Stop", () => {
    expect(NOTIFICATION_CATEGORIES).toHaveLength(1);
    const approvalCat = NOTIFICATION_CATEGORIES[0]!;
    expect(approvalCat.allowApproveOnLockScreen).toBe(false);
    expect(APPROVAL_NOTIFICATION_ACTIONS.map((a) => a.identifier)).toEqual([
      ACTION_DENY_ID,
      ACTION_DENY_AND_INTERRUPT_ID,
    ]);
    expect(APPROVAL_NOTIFICATION_ACTIONS.map((a) => a.buttonTitle)).toEqual([
      "Deny",
      "Deny & Stop",
    ]);
    expect(() => assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES)).not.toThrow();

    const plan = describePushExtensionsPlan();
    expect(plan.iosUsesHermes).toBe(false);
    expect(plan.iosMemoryBudgetMb).toBe(24);
    expect(plan.androidAlwaysPostsVisibleNotification).toBe(true);
    expect(plan.androidBudgetSeconds).toBe(10);
  });

  it("assertNoLockScreenApproveActions fails closed if any Approve/Allow action is injected", () => {
    expect(() =>
      assertNoLockScreenApproveActions([
        {
          identifier: "WAYLODE_APPROVAL",
          actions: [{ identifier: "WAYLODE_ACTION_APPROVE", buttonTitle: "Approve" }],
        },
      ]),
    ).toThrow(/Opus M1/i);

    expect(() =>
      assertNoLockScreenApproveActions([
        {
          identifier: "WAYLODE_APPROVAL",
          actions: [{ identifier: "ALLOW_ONCE", buttonTitle: "Allow Once" }],
        },
      ]),
    ).toThrow(/Opus M1/i);
  });

  it("iOS NotificationService.swift never loads Hermes and never registers Approve actions", () => {
    const swiftSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/ios/NotificationService.swift"),
      "utf8",
    );
    expect(swiftSrc).toContain("UNNotificationServiceExtension");
    expect(swiftSrc).toContain("maxPreviewCiphertextBytes = 2048");
    expect(swiftSrc).toContain("WAYLODE_APPROVAL");
    expect(swiftSrc).not.toMatch(/import\s+React|import\s+Hermes|RCTBridge/i);
    expect(swiftSrc).not.toMatch(/WAYLODE_ACTION_APPROVE|UNNotificationAction\(identifier:.*allow/i);
  });

  it("Android WaylodeMessagingService.kt always posts visible notification, omits full-screen intent, and exposes Deny-only actions", () => {
    const ktService = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/android/WaylodeMessagingService.kt"),
      "utf8",
    );
    const ktReceiver = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/android/WaylodeNotificationActionReceiver.kt"),
      "utf8",
    );

    expect(ktService).toContain("postVisibleApprovalNotification");
    expect(ktService).toContain('addAction(0, "Deny", denyPendingIntent)');
    expect(ktService).toContain('addAction(0, "Deny & Stop", denyStopPendingIntent)');
    expect(ktService).not.toMatch(/addAction\([^)]*Approve|addAction\([^)]*Allow/i);
    expect(ktService).not.toMatch(/\.setFullScreenIntent\s*\(/);

    expect(ktReceiver).toContain("ACTION_DENY");
    expect(ktReceiver).toContain("ACTION_DENY_AND_INTERRUPT");
    expect(ktReceiver).not.toMatch(/allow_once/i);
  });

  it("withWaylodePushExtensions executes iOS NSE + Android FCM mods and enforces AndroidManifest hygiene", async () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "gitpulse-nse-test-"));
    const iosRoot = path.join(tmpRoot, "ios");
    const androidRoot = path.join(tmpRoot, "android");
    fs.mkdirSync(iosRoot, { recursive: true });
    fs.mkdirSync(androidRoot, { recursive: true });

    try {
      const base = buildMobileAppConfig({});
      const modded = withWaylodePushExtensions(base, {
        appGroup: WAYLODE_IOS_APP_GROUP,
        nseBundleIdentifier: "com.gitpulse.mobile.NotificationService",
        androidPackage: "com.gitpulse.mobile",
      }) as unknown as {
        mods?: {
          ios?: {
            dangerous?: (cfg: {
              modRequest: { projectRoot: string; platformProjectRoot: string };
            }) => Promise<unknown>;
          };
          android?: {
            dangerous?: (cfg: {
              modRequest: { projectRoot: string; platformProjectRoot: string };
            }) => Promise<unknown>;
            manifest?: (cfg: {
              modResults: { manifest: { application: Array<Record<string, unknown>> } };
            }) => Promise<{
              modResults: { manifest: { application: Array<Record<string, unknown>> } };
            }>;
          };
        };
      };

      expect(typeof modded.mods?.ios?.dangerous).toBe("function");
      expect(typeof modded.mods?.android?.dangerous).toBe("function");
      expect(typeof modded.mods?.android?.manifest).toBe("function");

      await modded.mods!.ios!.dangerous!({
        modRequest: { projectRoot: tmpRoot, platformProjectRoot: iosRoot },
      });
      const nseDir = path.join(iosRoot, "WaylodeNotificationService");
      const renderedSwift = fs.readFileSync(path.join(nseDir, "NotificationService.swift"), "utf8");
      const renderedPlist = fs.readFileSync(path.join(nseDir, "Info.plist"), "utf8");
      const renderedEntitlements = fs.readFileSync(
        path.join(nseDir, "WaylodeNotificationService.entitlements"),
        "utf8",
      );
      expect(renderedSwift).toContain(`appGroup = "${WAYLODE_IOS_APP_GROUP}"`);
      expect(renderedSwift).not.toContain("__APP_GROUP__");
      expect(renderedPlist).toContain("com.gitpulse.mobile.NotificationService");
      expect(renderedEntitlements).toContain(WAYLODE_IOS_APP_GROUP);

      await modded.mods!.android!.dangerous!({
        modRequest: { projectRoot: tmpRoot, platformProjectRoot: androidRoot },
      });
      const pushDir = path.join(androidRoot, "app/src/main/java/com/gitpulse/mobile/push");
      expect(fs.existsSync(path.join(pushDir, "WaylodeMessagingService.kt"))).toBe(true);
      expect(fs.existsSync(path.join(pushDir, "WaylodeNotificationActionReceiver.kt"))).toBe(true);

      const manifestRes = await modded.mods!.android!.manifest!({
        modResults: { manifest: { application: [{}] } },
      });
      const appNode = manifestRes.modResults.manifest.application[0]!;
      const services = appNode.service as Array<{ $: Record<string, string> }>;
      const receivers = appNode.receiver as Array<{ $: Record<string, string> }>;
      expect(services).toHaveLength(1);
      expect(services[0]!.$["android:name"]).toBe(".push.WaylodeMessagingService");
      expect(services[0]!.$["android:exported"]).toBe("false");
      expect(receivers).toHaveLength(1);
      expect(receivers[0]!.$["android:name"]).toBe(".push.WaylodeNotificationActionReceiver");
      expect(receivers[0]!.$["android:exported"]).toBe("false");
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });
});

describe("Opus P0-4: ApprovalDecision rejects updatedInput and updatedPermissions", () => {
  it("accepts strictly allow_once, deny, and deny_and_interrupt", () => {
    for (const decision of ["allow_once", "deny", "deny_and_interrupt"] as const) {
      expect(() =>
        assertValidSignedApprovalDecision(makeValidDecision({ decision })),
      ).not.toThrow();
    }
  });

  it("rejects updatedInput, updatedPermissions, unknown fields, and invalid decisions", () => {
    expect(() =>
      assertValidSignedApprovalDecision({
        ...makeValidDecision(),
        updatedInput: { command: "rm -rf /" },
      }),
    ).toThrow(/updatedInput/i);

    expect(() =>
      assertValidSignedApprovalDecision({
        ...makeValidDecision(),
        updated_input: { command: "ls" },
      }),
    ).toThrow(/updated_input/i);

    expect(() =>
      assertValidSignedApprovalDecision({
        ...makeValidDecision(),
        updatedPermissions: [{ tool: "Bash", allow: true }],
      }),
    ).toThrow(/updatedPermissions/i);

    expect(() =>
      assertValidSignedApprovalDecision({
        ...makeValidDecision(),
        updated_permissions: ["*"],
      }),
    ).toThrow(/updated_permissions/i);

    expect(() =>
      assertValidSignedApprovalDecision({
        ...makeValidDecision(),
        decision: "allow_always",
      }),
    ).toThrow(/Invalid approval decision/i);

    expect(() =>
      assertValidSignedApprovalDecision({
        ...makeValidDecision(),
        extra_field: true,
      }),
    ).toThrow(/Unknown field/i);
  });

  it("ControlPlaneClient.submitApprovalDecision blocks payloads containing updatedInput", () => {
    const sent: Array<Record<string, unknown>> = [];
    const mockWs: EncryptedTunnelSocket = {
      sendEncryptedEvent: (d) => sent.push(d),
      close: () => {},
      onopen: null,
      onmessage: null,
      onclose: null,
      onerror: null,
    };
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.example.test/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => mockWs,
      },
    });
    client.connect();

    expect(() =>
      client.submitApprovalDecision({
        ...makeValidDecision(),
        updatedInput: { cmd: "echo hacked" },
      } as unknown as SignedApprovalDecision),
    ).toThrow(/Opus P0-4/i);
    expect(sent.filter((s) => s.type === "approval_decide")).toHaveLength(0);
  });

  it("eliminates plaintext GlobalWs / JSON.stringify bypass in mobile client and context sources", () => {
    const ctxSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/state/ControlPlaneContext.tsx"),
      "utf8",
    );
    expect(ctxSrc).not.toContain("createBrowserOrRnWebSocket");
    expect(ctxSrc).not.toMatch(/new\s+GlobalWs\s*\(/);
    expect(ctxSrc).toContain("createNoiseRelayTransport");
    expect(ctxSrc).toContain("assertSecureRelayUrl");

    const clientSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/client/ControlPlaneClient.ts"),
      "utf8",
    );
    expect(clientSrc).not.toContain("this.ws.send(JSON.stringify(");
    expect(clientSrc).toContain("noise_ik_gptf_v1");

    expect(() =>
      parsePairingQrPayload(
        JSON.stringify({
          v: 1,
          host_id: "mac-1",
          relay_url: "ws://relay.attacker.example/v1/tunnel/ws",
          host_x25519_pub_b64: "pub==",
          pairing_token: "tok-1",
          safety_code: "482-910",
          expires_at_ms: 1_900_000_000_000,
        }),
      ),
      // The pairing parser owns this refusal and names the field. Its relay
      // check runs before the host key and token checks, so this payload's
      // malformed key never answers first; pinning the reason keeps it that way.
    ).toThrow(/"relay_url" must be a wss:\/\/ URL/);
  });
});

describe("Opus M2: JS bridge never exposes raw key bytes & enforces two-key hardware isolation", () => {
  it("ensureDeviceKeys returns ONLY public keys and throws if native returns private/seed bytes", async () => {
    __setWaylodeCryptoBindingForTests(makeMockBinding());
    const keys = await WaylodeCrypto.ensureDeviceKeys();
    expect(keys.approval_pub_p256_b64).toBeTruthy();
    expect(keys.ed25519_pub_b64).toBeTruthy();
    expect(keys.x25519_pub_b64).toBeTruthy();

    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async ensureDeviceKeys() {
          return {
            device_id: "ios-dev-1",
            ed25519_pub_b64: "pub",
            x25519_pub_b64: "pub",
            approval_pub_p256_b64: "pub",
            hardware_backed: true,
            key_storage_backend: "ios_secure_enclave",
            ed25519_seed: "LEAKED_SEED",
          } as unknown as Awaited<ReturnType<NativeWaylodeCryptoBinding["ensureDeviceKeys"]>>;
        },
      }),
    );

    await expect(WaylodeCrypto.ensureDeviceKeys()).rejects.toThrow(/Opus M2/i);
    expect(() => assertNoRawKeyMaterial({ raw: new Uint8Array([1, 2, 3]) })).toThrow(/Opus M2/i);
  });

  it("signDenyWithoutApprove refuses allow_once even if called dynamically", async () => {
    __setWaylodeCryptoBindingForTests(makeMockBinding());

    await expect(
      WaylodeCrypto.signDenyWithoutApprove({
        host_id: "host-1",
        ticket_id: "tkt-1",
        input_sha256: "a".repeat(64),
        decision: "allow_once" as unknown as "deny",
        expires_at: Math.floor(Date.now() / 1000) + 60,
      }),
    ).rejects.toThrow(/Opus M1/i);

    const denyResult = await WaylodeCrypto.signDenyWithoutApprove({
      host_id: "host-1",
      ticket_id: "tkt-1",
      input_sha256: "a".repeat(64),
      decision: "deny_and_interrupt",
      expires_at: Math.floor(Date.now() / 1000) + 60,
    });
    expect(denyResult.decision).toBe("deny_and_interrupt");
  });

  it("presentApprovalSheet rejects mismatched input_sha256 from native result", async () => {
    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async presentApprovalSheet(req) {
          return {
            status: "signed",
            computed_input_sha256: "b".repeat(64),
            signed_decision: makeValidDecision({
              host_id: req.host_id,
              ticket_id: req.ticket_id,
              input_sha256: "b".repeat(64),
            }),
          };
        },
      }),
    );

    await expect(
      WaylodeCrypto.presentApprovalSheet({
        host_id: "host-1",
        ticket_id: "tkt-1",
        tool_name: "Bash",
        tool_input_json: '{"command":"ls"}',
        cwd: "/repo",
        expected_input_sha256: "a".repeat(64),
        repo_label: "Waylode",
        harness_label: "claude",
        expires_at: Math.floor(Date.now() / 1000) + 600,
      }),
    ).rejects.toThrow(/does not match/i);
  });

  it("native Swift and Kotlin modules enforce Secure Enclave / StrongBox P-256 and zeroize secrets", () => {
    const swiftModule = fs.readFileSync(
      path.join(MOBILE_ROOT, "modules/waylode-crypto/ios/WaylodeCryptoModule.swift"),
      "utf8",
    );
    expect(swiftModule).toContain("kSecAttrTokenIDSecureEnclave");
    expect(swiftModule).toContain("kSecAttrAccessibleWhenUnlockedThisDeviceOnly");
    expect(swiftModule).toContain(".biometryCurrentSet");
    expect(swiftModule).toContain("kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly");
    expect(swiftModule).toContain("resetBytes");

    const kotlinModule = fs.readFileSync(
      path.join(
        MOBILE_ROOT,
        "modules/waylode-crypto/android/src/main/java/com/gitpulse/crypto/WaylodeCryptoModule.kt",
      ),
      "utf8",
    );
    expect(kotlinModule).toContain("setIsStrongBoxBacked(true)");
    expect(kotlinModule).toContain("setUserAuthenticationRequired(true)");
    expect(kotlinModule).toContain("setInvalidatedByBiometricEnrollment(true)");
    expect(kotlinModule).toContain("Arrays.fill");
  });
});

describe("Opus M3 & M5: app.config.ts mandates New Architecture & code-signed expo-updates", () => {
  it("default mobile config passes validation with New Arch, code signing, App Group, and no full-screen intent", () => {
    const cfg = buildMobileAppConfig({});
    expect(cfg.newArchEnabled).toBe(true);
    expect(cfg.updates.codeSigningCertificate).toBe("./certificates/code-signing-certificate.pem");
    expect(cfg.updates.codeSigningMetadata.alg).toBe("rsa-v1_5-sha256");
    expect(
      (cfg.ios?.entitlements as Record<string, unknown>)["com.apple.security.application-groups"],
    ).toContain(WAYLODE_IOS_APP_GROUP);
    expect(cfg.android?.permissions).not.toContain("android.permission.USE_FULL_SCREEN_INTENT");
  });

  it("validateMobileAppConfig fails closed on missing code signing or leaked private key", () => {
    const base = buildMobileAppConfig({});
    expect(() =>
      validateMobileAppConfig({
        ...base,
        updates: { ...base.updates, codeSigningCertificate: "" },
      }),
    ).toThrow(/Opus M3/i);

    expect(() =>
      validateMobileAppConfig({
        ...base,
        updates: { ...base.updates, codeSigningCertificate: "./private-key.pem" },
      }),
    ).toThrow(/Private signing keys/i);

    expect(() =>
      validateMobileAppConfig({ ...base, newArchEnabled: false }),
    ).toThrow(/New Architecture/i);
  });
});

describe("Opus P0-7: PTY input is read-only by default and requires Desktop consent + biometric step-up", () => {
  it("blocks pty_input without valid grant or biometric attestation and unlocks only when both match", () => {
    const now = 1_700_000_500_000;
    const grant = {
      session_key: "sess-1",
      host_id: "host-1",
      device_id: "ios-dev-1",
      scope: "pty.input" as const,
      granted_at_ms: now - 5_000,
      expires_at_ms: now + 60_000,
      audit_id: "aud-99",
    };

    // Missing grant -> locked
    expect(
      isPtyInputUnlocked({
        grant: undefined,
        sessionKey: "sess-1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: now,
        nowMs: now,
      }),
    ).toBe(false);

    // Missing biometric -> locked
    expect(
      isPtyInputUnlocked({
        grant,
        sessionKey: "sess-1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: null,
        nowMs: now,
      }),
    ).toBe(false);

    // Biometric before grant -> locked
    expect(
      isPtyInputUnlocked({
        grant,
        sessionKey: "sess-1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: grant.granted_at_ms - 1,
        nowMs: now,
      }),
    ).toBe(false);

    // Expired grant -> locked
    expect(
      isPtyInputUnlocked({
        grant,
        sessionKey: "sess-1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: now,
        nowMs: grant.expires_at_ms,
      }),
    ).toBe(false);

    // Valid grant + fresh biometric -> unlocked
    expect(
      isPtyInputUnlocked({
        grant,
        sessionKey: "sess-1",
        deviceId: "ios-dev-1",
        biometricAttestedAtMs: now - 1_000,
        nowMs: now,
      }),
    ).toBe(true);
  });
});

describe("Opus #23 P1: Steering authenticity via native biometric P-256 SignedSteeringConfirm", () => {
  function makeValidSignedSteering(
    overrides: Partial<SignedSteeringConfirm> = {},
  ): SignedSteeringConfirm {
    return {
      host_id: "host-1",
      session_key: "claude:repo:1",
      request_id: "req-1",
      expect_route: "peer_inbox",
      text_sha256: "d".repeat(64),
      issued_at: 1_700_000_000,
      expires_at: 1_700_000_300,
      nonce: "nonce-steer-1",
      device_id: "ios-dev-1",
      sig_p256_der_b64: "MEUCIQDsteering==",
      ...overrides,
    };
  }

  it("validates SignedSteeringConfirm strictly and rejects malformed/unknown/expired fields", () => {
    expect(() => assertValidSignedSteeringConfirm(makeValidSignedSteering())).not.toThrow();

    expect(() =>
      assertValidSignedSteeringConfirm({
        ...makeValidSignedSteering(),
        text_sha256: "not-a-sha256",
      }),
    ).toThrow(/text_sha256/i);

    expect(() =>
      assertValidSignedSteeringConfirm({
        ...makeValidSignedSteering(),
        expires_at: 1_700_000_000,
      }),
    ).toThrow(/expires_at/i);

    expect(() =>
      assertValidSignedSteeringConfirm({
        ...makeValidSignedSteering(),
        extra_injected: true,
      }),
    ).toThrow(/Unknown field/i);
  });

  it("presentSteeringConfirmSheet enforces metadata & hash parity and rejects spoofing", async () => {
    __setWaylodeCryptoBindingForTests(makeMockBinding());
    const ok = await WaylodeCrypto.presentSteeringConfirmSheet({
      host_id: "host-1",
      session_key: "claude:repo:1",
      request_id: "req-1",
      expect_route: "peer_inbox",
      delivery_mode: "immediate",
      text: "Run cargo test",
      repo_label: "Waylode",
      harness_label: "claude",
    });
    expect(ok.status).toBe("signed");
    expect(ok.signed_confirm?.text_sha256).toBe("c".repeat(64));

    // Spoofed session_key in returned signed_confirm must fail closed
    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async presentSteeringConfirmSheet(req) {
          return {
            status: "signed",
            computed_text_sha256: "c".repeat(64),
            signed_confirm: makeValidSignedSteering({
              host_id: req.host_id,
              session_key: "other-session-hijacked",
              request_id: req.request_id,
              expect_route: req.expect_route,
              text_sha256: "c".repeat(64),
            }),
          };
        },
      }),
    );

    await expect(
      WaylodeCrypto.presentSteeringConfirmSheet({
        host_id: "host-1",
        session_key: "claude:repo:1",
        request_id: "req-1",
        expect_route: "peer_inbox",
        delivery_mode: "immediate",
        text: "Run cargo test",
        repo_label: "Waylode",
        harness_label: "claude",
      }),
    ).rejects.toThrow(/Opus #23 P1/i);
  });

  it("native Swift and Kotlin steering sheets render exact text and sign via hardware P-256", () => {
    const swiftSheet = fs.readFileSync(
      path.join(MOBILE_ROOT, "modules/waylode-crypto/ios/WaylodeSteeringSheetView.swift"),
      "utf8",
    );
    expect(swiftSheet).toContain("hashSteeringText");
    expect(swiftSheet).toContain("buildSteeringSigningBytes");
    expect(swiftSheet).toContain("textView.text = exactText");
    expect(swiftSheet).toContain('"text_sha256": textSha256');

    const kotlinSheet = fs.readFileSync(
      path.join(
        MOBILE_ROOT,
        "modules/waylode-crypto/android/src/main/java/com/gitpulse/crypto/WaylodeSteeringSheetView.kt",
      ),
      "utf8",
    );
    expect(kotlinSheet).toContain("nativeHashSteeringText");
    expect(kotlinSheet).toContain("nativeBuildSteeringSigningBytes");
    expect(kotlinSheet).toContain("text = exactText");
    expect(kotlinSheet).toContain("BiometricPrompt.CryptoObject(signature)");
    expect(kotlinSheet).toContain('"text_sha256" to textSha256');
  });
});

describe("UniFFI JSI TurboModule boundary & dual-binding hygiene", () => {
  const REPO_ROOT = path.resolve(MOBILE_ROOT, "../..");

  it("Rust uniffi_api.rs pub mod jsi exports ONLY stateless & opaque-handle ops, never key-bearing ops", () => {
    const rustApi = fs.readFileSync(
      path.join(REPO_ROOT, "src-tauri/crates/waylode-protocol/src/uniffi_api.rs"),
      "utf8",
    );
    const jsiModStart = rustApi.indexOf("pub mod jsi {");
    const nativeModStart = rustApi.indexOf("pub mod native {");
    expect(jsiModStart).toBeGreaterThan(-1);
    expect(nativeModStart).toBeGreaterThan(jsiModStart);

    const jsiBlock = rustApi.slice(jsiModStart, nativeModStart);
    const nativeBlock = rustApi.slice(nativeModStart);

    for (const allowed of [
      "hash_canonical",
      "render_canonical_tool_input",
      "hash_steering_text",
      "tunnel_encrypt",
      "tunnel_decrypt",
      "tunnel_close",
    ]) {
      expect(jsiBlock).toContain(`pub fn ${allowed}(`);
    }

    for (const forbidden of [
      "sign_relay_request",
      "open_preview",
      "seal_preview",
      "tunnel_initiator_new",
      "tunnel_responder_accept",
      "tunnel_handshake_complete",
      "verify_approval_decision",
      "verify_steering_confirm",
      "derive_ed25519_public",
      "derive_x25519_public",
    ]) {
      expect(jsiBlock).not.toContain(`pub fn ${forbidden}(`);
      expect(nativeBlock).toContain(`pub fn ${forbidden}(`);
    }
  });

  it("assertJsiBoundaryClean rejects any JSI module exposing a key-bearing function", () => {
    const cleanJsi: WaylodeJsiTurboModule = {
      hashCanonical: () => "a".repeat(64),
      renderCanonicalToolInput: (_t, json) => json,
      hashSteeringText: () => "b".repeat(64),
      tunnelEncrypt: (_sid, pt) => pt,
      tunnelDecrypt: (_sid, ct) => ct,
      tunnelClose: () => {},
    };
    expect(() =>
      assertJsiBoundaryClean(cleanJsi as unknown as Record<string, unknown>),
    ).not.toThrow();
    expect(JSI_SAFE_ALLOWED_EXPORTS).toContain("tunnelEncrypt");
    expect(JSI_FORBIDDEN_KEY_BEARING_EXPORTS).toContain("signRelayRequest");

    for (const forbiddenName of JSI_FORBIDDEN_KEY_BEARING_EXPORTS) {
      const poisoned = { ...cleanJsi, [forbiddenName]: () => {} };
      expect(() => assertJsiBoundaryClean(poisoned)).toThrow(
        /SECURITY VIOLATION \(Opus M2\).*must NEVER be exposed on the JSI TurboModule/,
      );
    }
  });

  it("WaylodeCrypto routes stateless hashing and tunnel frame ops over JSI without touching Expo bridge", async () => {
    let bridgeCalls = 0;
    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async hashCanonical() {
          bridgeCalls += 1;
          return "0".repeat(64);
        },
        async renderCanonicalToolInput() {
          bridgeCalls += 1;
          return "bridge";
        },
        async tunnelEncrypt() {
          bridgeCalls += 1;
          return "bridge-ct";
        },
        async tunnelDecrypt() {
          bridgeCalls += 1;
          return "bridge-pt";
        },
        async tunnelClose() {
          bridgeCalls += 1;
        },
      }),
    );

    const closedSessions: string[] = [];
    __setWaylodeJsiModuleForTests({
      hashCanonical: (tool, json, cwd) => `jsi-hash:${tool}:${json}:${cwd}`,
      renderCanonicalToolInput: (tool, json, cwd) => `${tool}:${json}:${cwd}`,
      hashSteeringText: (text) => `jsi-steer:${text}`,
      tunnelEncrypt: (_sid, pt) => new Uint8Array(pt.map((b) => b ^ 0x5a)),
      tunnelDecrypt: (_sid, ct) => new Uint8Array(ct.map((b) => b ^ 0x5a)),
      tunnelClose: (sid) => {
        closedSessions.push(sid);
      },
    });

    expect(await WaylodeCrypto.hashCanonical("Bash", '{"a":1}', "/tmp")).toBe(
      'jsi-hash:Bash:{"a":1}:/tmp',
    );
    expect(await WaylodeCrypto.renderCanonicalToolInput("Bash", '{"cmd":"ls"}', "/tmp")).toBe(
      'Bash:{"cmd":"ls"}:/tmp',
    );

    const plain = new Uint8Array([1, 2, 3, 4, 255]);
    const ct = await WaylodeCrypto.tunnelEncryptBytes("sess-jsi-1", plain);
    const pt = await WaylodeCrypto.tunnelDecryptBytes("sess-jsi-1", ct);
    expect(Array.from(pt)).toEqual(Array.from(plain));

    await WaylodeCrypto.tunnelClose("sess-jsi-1");
    expect(closedSessions).toEqual(["sess-jsi-1"]);
    expect(bridgeCalls).toBe(0);
  });

  it("WaylodeRustBridge.kt uses generated UniFFI bindings with zero external JNI stubs or silent UnsatisfiedLinkError catches", () => {
    const kotlinBridge = fs.readFileSync(
      path.join(
        MOBILE_ROOT,
        "modules/waylode-crypto/android/src/main/java/com/gitpulse/crypto/WaylodeRustBridge.kt",
      ),
      "utf8",
    );
    expect(kotlinBridge).toContain("import uniffi.waylode_protocol.");
    expect(kotlinBridge).not.toMatch(/\bexternal\s+fun\s+native/);
    expect(kotlinBridge).not.toMatch(/catch\s*\([^)]*UnsatisfiedLinkError/);
  });

  it("build-rust-ffi.sh removes placeholder WaylodeProtocolFFI header fallback and enforces JSI symbol partitioning", () => {
    const buildScript = fs.readFileSync(
      path.join(MOBILE_ROOT, "scripts/build-rust-ffi.sh"),
      "utf8",
    );
    expect(buildScript).not.toContain("PLACEHOLDER_HEADER");
    expect(buildScript).toContain("uniffi-bindgen");
    expect(buildScript).toContain("uniffi-bindgen-react-native");
    expect(buildScript).toContain("verify_jsi_symbol_partition");
  });

  it("iOS NotificationService.swift stays Hermes/React-free and prefixes kSecAttrAccessGroup with AppIdentifierPrefix", () => {
    const nseSwift = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/ios/NotificationService.swift"),
      "utf8",
    );
    const nsePlist = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/ios/Info.plist"),
      "utf8",
    );
    const iosModule = fs.readFileSync(
      path.join(MOBILE_ROOT, "modules/waylode-crypto/ios/WaylodeCryptoModule.swift"),
      "utf8",
    );

    expect(nseSwift).not.toMatch(/import\s+(React|Hermes|ExpoModulesCore)/);
    expect(nseSwift).toContain("resolveKeychainAccessGroup");
    expect(nseSwift).toContain("AppIdentifierPrefix");
    expect(nsePlist).toContain("$(AppIdentifierPrefix)");
    expect(iosModule).toContain("resolveKeychainAccessGroup");
    expect(iosModule).toContain("AppIdentifierPrefix");
  });
});

describe("Account identity & host Ed25519 key pinning", () => {
  const VALID_PUB_B64 = Buffer.alloc(32, 0x2a).toString("base64");

  it("validates 32-byte Ed25519 public keys before calling native pinAccountIdentityKey / pinHostEd25519PubKey", async () => {
    const calls: string[] = [];
    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async pinAccountIdentityKey(pub) {
          calls.push(`account:${pub}`);
        },
        async pinHostEd25519PubKey(hostId, pub) {
          calls.push(`host:${hostId}:${pub}`);
        },
      }),
    );

    await WaylodeCrypto.pinAccountIdentityKey(VALID_PUB_B64);
    await WaylodeCrypto.pinHostEd25519PubKey("host-1", VALID_PUB_B64);
    expect(calls).toEqual([`account:${VALID_PUB_B64}`, `host:host-1:${VALID_PUB_B64}`]);

    await expect(
      WaylodeCrypto.pinAccountIdentityKey(Buffer.alloc(16, 1).toString("base64")),
    ).rejects.toThrow(/32 bytes/);
    await expect(WaylodeCrypto.pinHostEd25519PubKey("", VALID_PUB_B64)).rejects.toThrow(
      /Invalid hostDeviceId/,
    );
  });

  it("parsePairingQrPayload validates optional pinned Ed25519 keys and pair.tsx invokes both pinning APIs", () => {
    const baseQr = {
      v: 1,
      host_id: "host-1",
      relay_url: "wss://relay.waylode.dev",
      host_x25519_pub_b64: VALID_PUB_B64,
      pairing_token: "abcdefghijklmnopqrstuvwxyz123456",
      safety_code: "123-456",
      expires_at_ms: Date.now() + 60_000,
    };
    const parsed = parsePairingQrPayload(
      JSON.stringify({
        ...baseQr,
        account_identity_pub_ed25519_b64: VALID_PUB_B64,
        host_ed25519_pub_b64: VALID_PUB_B64,
      }),
    );
    expect(parsed.account_identity_pub_ed25519_b64).toBe(VALID_PUB_B64);
    expect(parsed.host_ed25519_pub_b64).toBe(VALID_PUB_B64);

    expect(() =>
      parsePairingQrPayload(
        JSON.stringify({
          ...baseQr,
          account_identity_pub_ed25519_b64: "short==",
        }),
      ),
    ).toThrow(/base64 of exactly 32 bytes/);

    const pairTsx = fs.readFileSync(path.join(MOBILE_ROOT, "app/pair.tsx"), "utf8");
    expect(pairTsx).toContain("WaylodeCrypto.pinAccountIdentityKey");
    expect(pairTsx).toContain("WaylodeCrypto.pinHostEd25519PubKey");
  });
});

describe("OTA certificate on-disk verification & dev override guardrails", () => {
  it("fails closed when release build is missing OTA certificate on disk", () => {
    const missingPath = path.join(os.tmpdir(), `waylode-missing-ota-${Date.now()}.pem`);
    const config = buildMobileAppConfig();
    config.updates.codeSigningCertificate = missingPath;
    expect(() =>
      validateMobileAppConfig(config, {
        isReleaseBuild: true,
        requireCertOnDisk: true,
      }),
    ).toThrow(/missing on disk/);
  });

  it("rejects WAYLODE_OTA_DEV_OVERRIDE in production/release builds", () => {
    const config = buildMobileAppConfig();
    expect(() =>
      validateMobileAppConfig(config, {
        devOtaOverride: true,
        isReleaseBuild: true,
      }),
    ).toThrow(/forbidden in release\/production builds/);
  });

  it("passes release validation when a real PEM certificate file exists on disk", () => {
    const tmpCert = path.join(os.tmpdir(), `waylode-valid-ota-${Date.now()}.pem`);
    fs.writeFileSync(
      tmpCert,
      "-----BEGIN CERTIFICATE-----\nMIIBFAKECERTDATA\n-----END CERTIFICATE-----\n",
      "utf8",
    );
    try {
      const config = buildMobileAppConfig();
      config.updates.codeSigningCertificate = tmpCert;
      expect(() =>
        validateMobileAppConfig(config, {
          isReleaseBuild: true,
          requireCertOnDisk: true,
        }),
      ).not.toThrow();
    } finally {
      fs.rmSync(tmpCert, { force: true });
    }
  });
});

