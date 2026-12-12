import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { buildMobileAppConfig, WAYLODE_IOS_APP_GROUP } from "../app.config";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  APPROVAL_NOTIFICATION_ACTIONS,
  describePushExtensionsPlan,
  withWaylodePushExtensions,
} from "../plugins/with-nse";
import {
  __setWaylodeCryptoBindingForTests,
  WaylodeCrypto,
  type NativeWaylodeCryptoBinding,
  type PendingDenialEntry,
  type SignedApprovalDecision,
} from "../modules/waylode-crypto/src/index";
import {
  DEFAULT_NOTIFICATION_ACTION_ID,
  drainPendingDenials,
  handleApprovalNotificationResponse,
} from "../src/notifications/notificationResponse";
import { registerDevicePushToken } from "../src/notifications/pushRegistration";
import { parsePairingQrPayload } from "../src/protocol/types";

const MOBILE_ROOT = path.resolve(__dirname, "..");

const VALID_32B_KEY_B64 = Buffer.alloc(32, 0x2a).toString("base64");

function makeSignedDecision(
  overrides: Partial<SignedApprovalDecision> = {},
): SignedApprovalDecision {
  return {
    host_id: "host-mac-1",
    ticket_id: "host-mac-1:tkt-1",
    input_sha256: "a".repeat(64),
    decision: "deny",
    nonce: "nonce-deny-1",
    issued_at: 1_800_000_000,
    expires_at: 1_800_000_300,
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
        ed25519_pub_b64: VALID_32B_KEY_B64,
        x25519_pub_b64: VALID_32B_KEY_B64,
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
        "X-GitPulse-Timestamp": "1800000000123",
        "X-GitPulse-Signature": "ed25519SigB64==",
      };
    },
    async openPreview() {
      return {
        ticket_id: "host-mac-1:tkt-1",
        title: "Approval: Bash",
        subtitle: "GitPulse",
        body: "Bash in GitPulse — tap to inspect full command",
      };
    },
    async pinHostEd25519PubKey() {},
    async getPendingDenials() {
      return [];
    },
    async clearPendingDenial() {},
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
        signed_decision: makeSignedDecision({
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
          issued_at: 1_800_000_000,
          expires_at: 1_800_000_300,
          nonce: "steer-nonce-1",
          device_id: "ios-dev-1",
          sig_p256_der_b64: "MEUCIQDsteering==",
        },
      };
    },
    async signDenyDecision(req) {
      return makeSignedDecision({
        host_id: req.host_id,
        ticket_id: req.ticket_id,
        input_sha256: req.input_sha256,
        decision: req.decision,
        expires_at: req.expires_at,
      });
    },
    async verifyApprovalDecision() {
      return "deny";
    },
    async authenticateBiometricStepUp() {
      return { ok: true, attested_at_ms: Date.now() };
    },
    ...overrides,
  };
}

function makeMinimalPbxproj(): string {
  return `// !$*UTF8*$!
{
  archiveVersion = 1;
  classes = {};
  objectVersion = 54;
  objects = {

/* Begin PBXBuildFile section */
/* End PBXBuildFile section */

/* Begin PBXContainerItemProxy section */
/* End PBXContainerItemProxy section */

/* Begin PBXCopyFilesBuildPhase section */
/* End PBXCopyFilesBuildPhase section */

/* Begin PBXFileReference section */
    AA0000000000000000000008 /* Waylode.app */ = {isa = PBXFileReference; explicitFileType = wrapper.application; includeInIndex = 0; path = Waylode.app; sourceTree = BUILT_PRODUCTS_DIR; };
/* End PBXFileReference section */

/* Begin PBXFrameworksBuildPhase section */
    AA0000000000000000000006 /* Frameworks */ = {
      isa = PBXFrameworksBuildPhase;
      buildActionMask = 2147483647;
      files = (
      );
      runOnlyForDeploymentPostprocessing = 0;
    };
/* End PBXFrameworksBuildPhase section */

/* Begin PBXGroup section */
    AA0000000000000000000009 = {
      isa = PBXGroup;
      children = (
        AA0000000000000000000010 /* Products */,
        AA0000000000000000000011 /* Frameworks */,
      );
      sourceTree = "<group>";
    };
    AA0000000000000000000010 /* Products */ = {
      isa = PBXGroup;
      children = (
        AA0000000000000000000008 /* Waylode.app */,
      );
      name = Products;
      sourceTree = "<group>";
    };
    AA0000000000000000000011 /* Frameworks */ = {
      isa = PBXGroup;
      children = (
      );
      name = Frameworks;
      sourceTree = "<group>";
    };
/* End PBXGroup section */

/* Begin PBXNativeTarget section */
    AA0000000000000000000001 /* Waylode */ = {
      isa = PBXNativeTarget;
      buildConfigurationList = AA0000000000000000000002 /* Build configuration list for PBXNativeTarget "Waylode" */;
      buildPhases = (
        AA0000000000000000000005 /* Sources */,
        AA0000000000000000000006 /* Frameworks */,
        AA0000000000000000000007 /* Resources */,
      );
      buildRules = (
      );
      dependencies = (
      );
      name = Waylode;
      productName = Waylode;
      productReference = AA0000000000000000000008 /* Waylode.app */;
      productType = "com.apple.product-type.application";
    };
/* End PBXNativeTarget section */

/* Begin PBXProject section */
    AA0000000000000000000012 /* Project object */ = {
      isa = PBXProject;
      attributes = {
      };
      buildConfigurationList = AA0000000000000000000013 /* Build configuration list for PBXProject "Waylode" */;
      compatibilityVersion = "Xcode 14.0";
      mainGroup = AA0000000000000000000009;
      productRefGroup = AA0000000000000000000010 /* Products */;
      projectDirPath = "";
      projectRoot = "";
      targets = (
        AA0000000000000000000001 /* Waylode */,
      );
    };
/* End PBXProject section */

/* Begin PBXResourcesBuildPhase section */
    AA0000000000000000000007 /* Resources */ = {
      isa = PBXResourcesBuildPhase;
      buildActionMask = 2147483647;
      files = (
      );
      runOnlyForDeploymentPostprocessing = 0;
    };
/* End PBXResourcesBuildPhase section */

/* Begin PBXSourcesBuildPhase section */
    AA0000000000000000000005 /* Sources */ = {
      isa = PBXSourcesBuildPhase;
      buildActionMask = 2147483647;
      files = (
      );
      runOnlyForDeploymentPostprocessing = 0;
    };
/* End PBXSourcesBuildPhase section */

/* Begin PBXTargetDependency section */
/* End PBXTargetDependency section */

/* Begin XCBuildConfiguration section */
    AA0000000000000000000003 /* Debug */ = {
      isa = XCBuildConfiguration;
      buildSettings = {
        PRODUCT_BUNDLE_IDENTIFIER = "com.gitpulse.mobile";
      };
      name = Debug;
    };
    AA0000000000000000000014 /* Debug */ = {
      isa = XCBuildConfiguration;
      buildSettings = {
      };
      name = Debug;
    };
/* End XCBuildConfiguration section */

/* Begin XCConfigurationList section */
    AA0000000000000000000002 /* Build configuration list for PBXNativeTarget "Waylode" */ = {
      isa = XCConfigurationList;
      buildConfigurations = (
        AA0000000000000000000003 /* Debug */,
      );
      defaultConfigurationIsVisible = 0;
      defaultConfigurationName = Debug;
    };
    AA0000000000000000000013 /* Build configuration list for PBXProject "Waylode" */ = {
      isa = XCConfigurationList;
      buildConfigurations = (
        AA0000000000000000000014 /* Debug */,
      );
      defaultConfigurationIsVisible = 0;
      defaultConfigurationName = Debug;
    };
/* End XCConfigurationList section */
  };
  rootObject = AA0000000000000000000012 /* Project object */;
}
`;
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("Requirement 2: Mobile push permission and Ed25519-signed relay token registration", () => {
  it("requests notification permissions, fetches native APNs/FCM token, and registers via WaylodeCrypto.signRelayRequest", async () => {
    const signCalls: Array<{ method: string; uri: string; ts: number; bodyB64: string }> = [];
    const fetchCalls: Array<{
      url: string;
      method: string;
      headers: Record<string, string>;
      body?: string;
    }> = [];

    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async signRelayRequest(method, uri, ts, bodyB64) {
          signCalls.push({ method, uri, ts, bodyB64 });
          return {
            "X-GitPulse-Device": "ios-dev-1",
            "X-GitPulse-Timestamp": String(ts),
            "X-GitPulse-Signature": "signed-push-token-req",
          };
        },
      }),
    );

    const requestPermissionsAsync = vi.fn(async () => ({ status: "granted" }));
    const res = await registerDevicePushToken({
      notifications: {
        getPermissionsAsync: async () => ({ status: "undetermined" }),
        requestPermissionsAsync,
        getDevicePushTokenAsync: async () => ({ type: "ios", data: "sample-ios-push-id" }),
      },
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      now: () => 1_800_000_000_555,
      fetchImpl: async (url, init) => {
        fetchCalls.push({ url, method: init.method, headers: init.headers, body: init.body });
        return { ok: true, status: 200, json: async () => ({ ok: true }) };
      },
    });

    expect(requestPermissionsAsync).toHaveBeenCalledTimes(1);
    expect(res).toEqual({
      registered: true,
      platform: "apns",
      token: "sample-ios-push-id",
    });
    expect(signCalls).toHaveLength(1);
    expect(signCalls[0]!.method).toBe("PUT");
    expect(signCalls[0]!.uri).toBe("/v1/devices/me/push-token");
    expect(fetchCalls).toHaveLength(1);
    expect(fetchCalls[0]!.url).toBe("https://relay.gitpulse.dev/v1/devices/me/push-token");
    expect(fetchCalls[0]!.headers["X-GitPulse-Device"]).toBe("ios-dev-1");
    expect(fetchCalls[0]!.headers["X-GitPulse-Signature"]).toBe("signed-push-token-req");
    expect(JSON.parse(fetchCalls[0]!.body!)).toEqual({
      platform: "apns",
      token: "sample-ios-push-id",
    });
  });

  it("aborts cleanly when notification permissions are denied", async () => {
    const fetchMock = vi.fn();
    const res = await registerDevicePushToken({
      notifications: {
        getPermissionsAsync: async () => ({ status: "denied" }),
        requestPermissionsAsync: async () => ({ status: "denied" }),
        getDevicePushTokenAsync: async () => ({ type: "android", data: "fcm-tok" }),
      },
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      fetchImpl: fetchMock as never,
    });
    expect(res).toEqual({ registered: false, reason: "permission_denied" });
    expect(fetchMock).not.toHaveBeenCalled();
  });
});

describe("Requirement 3 & 7: Notification tap deep linking and lock-screen Deny handoff", () => {
  it("routes default notification tap to /approvals/[ticketId] and requests snapshot if ticket is not loaded", async () => {
    const push = vi.fn();
    const requestInboxSnapshot = vi.fn();
    const submitApprovalDecision = vi.fn();

    const outcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: DEFAULT_NOTIFICATION_ACTION_ID,
        notification: {
          request: {
            identifier: "notif-1",
            content: {
              data: {
                ticket_id: "host-1:tkt-99",
              },
            },
          },
        },
      },
      client: {
        getState: () => ({ openTickets: [] }),
        requestInboxSnapshot,
        submitApprovalDecision,
      },
      router: { push },
    });

    expect(outcome).toBe("navigated");
    expect(requestInboxSnapshot).toHaveBeenCalledTimes(1);
    expect(push).toHaveBeenCalledWith({
      pathname: "/approvals/[ticketId]",
      params: { ticketId: "host-1:tkt-99" },
    });
    expect(submitApprovalDecision).not.toHaveBeenCalled();
  });

  it("extracts ticketId from deep_link fallback and skips snapshot if ticket is already loaded", async () => {
    const push = vi.fn();
    const requestInboxSnapshot = vi.fn();

    const outcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: DEFAULT_NOTIFICATION_ACTION_ID,
        notification: {
          request: {
            identifier: "notif-2",
            content: {
              data: {
                deep_link: "gitpulse://approvals/host-1%3Atkt-7",
              },
            },
          },
        },
      },
      client: {
        getState: () => ({
          openTickets: [
            {
              ticket_id: "host-1:tkt-7",
              host_id: "host-1",
              session_id: "s1",
              dedup_key: "d1",
              harness: "claude",
              channel: "presence_gated_hook",
              tool_name: "Bash",
              tool_input: {},
              cwd: "/repo",
              input_sha256: "a".repeat(64),
              issued_at: 1_800_000_000,
              expires_at: 1_800_000_300,
            },
          ],
        }),
        requestInboxSnapshot,
        submitApprovalDecision: vi.fn(),
      },
      router: { push },
    });

    expect(outcome).toBe("navigated");
    expect(requestInboxSnapshot).not.toHaveBeenCalled();
    expect(push).toHaveBeenCalledWith({
      pathname: "/approvals/[ticketId]",
      params: { ticketId: "host-1:tkt-7" },
    });
  });

  it("sets opensAppToForeground: true and isAuthenticationRequired: true for iOS biometric Deny actions", () => {
    for (const action of APPROVAL_NOTIFICATION_ACTIONS) {
      expect([ACTION_DENY_ID, ACTION_DENY_AND_INTERRUPT_ID]).toContain(action.identifier);
      expect(action.options.opensAppToForeground).toBe(true);
      expect(action.options.isAuthenticationRequired).toBe(true);
      expect(action.options.isDestructive).toBe(true);
    }
  });

  it("drains Android gitpulse_pending_denials, signs with P-256, dispatches approval_decide, and clears entries", async () => {
    const queue: PendingDenialEntry[] = [
      {
        ticket_id: "host-1:tkt-55",
        host_id: "host-1",
        input_sha256: "b".repeat(64),
        decision: "deny_and_interrupt",
        expires_at: 1_800_000_900,
        created_at_ms: 1_800_000_100_000,
      },
    ];
    const cleared: string[] = [];
    const submitted: SignedApprovalDecision[] = [];

    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async getPendingDenials() {
          return [...queue];
        },
        async clearPendingDenial(ticketId) {
          cleared.push(ticketId);
        },
      }),
    );

    const processed = await drainPendingDenials({
      client: {
        getState: () => ({ openTickets: [], connectionState: "connected" }),
        submitApprovalDecision: (signed) => {
          submitted.push(signed);
          return true;
        },
      },
      nowSec: () => 1_800_000_100,
    });

    expect(processed).toHaveLength(1);
    expect(submitted).toHaveLength(1);
    expect(submitted[0]!.ticket_id).toBe("host-1:tkt-55");
    expect(submitted[0]!.decision).toBe("deny_and_interrupt");
    expect(cleared).toEqual(["host-1:tkt-55"]);
  });

  it("rejects unverified notification Deny actions (including forged preview_authenticated) and allows trusted openTickets or verified previews", async () => {
    const submitApprovalDecision = vi.fn(() => true);
    const requestInboxSnapshot = vi.fn();
    __setWaylodeCryptoBindingForTests(makeMockBinding());

    // Even if an attacker injects preview_authenticated: true into push data, it must be ignored
    // without a trusted openTickets match or independently verified preview.
    const forgedOutcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: ACTION_DENY_ID,
        notification: {
          request: {
            identifier: "notif-forged",
            content: {
              data: {
                ticket_id: "host-1:tkt-spoofed",
                host_id: "host-1",
                input_sha256: "f".repeat(64),
                expires_at: 1_800_000_900,
                preview_authenticated: true,
              },
            },
          },
        },
      },
      client: {
        getState: () => ({ openTickets: [], connectionState: "connected" }),
        requestInboxSnapshot,
        submitApprovalDecision,
      },
      nowSec: () => 1_800_000_100,
    });
    expect(forgedOutcome).toBe("ignored");
    expect(requestInboxSnapshot).toHaveBeenCalledTimes(1);
    expect(submitApprovalDecision).not.toHaveBeenCalled();

    // Independently verified preview metadata is accepted when connected
    const verifiedOutcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: ACTION_DENY_ID,
        notification: {
          request: {
            identifier: "notif-verified",
            content: {
              data: {
                ticket_id: "host-1:tkt-auth",
              },
            },
          },
        },
      },
      client: {
        getState: () => ({ openTickets: [], connectionState: "connected" }),
        requestInboxSnapshot,
        submitApprovalDecision,
      },
      resolveAuthenticatedPreview: async (ticketId) => ({
        ticket_id: ticketId,
        host_id: "host-1",
        input_sha256: "e".repeat(64),
        expires_at: 1_800_000_900,
      }),
      nowSec: () => 1_800_000_100,
    });
    expect(verifiedOutcome).toBe("denied");
    expect(submitApprovalDecision).toHaveBeenCalledTimes(1);

    // Returns "deferred" when tunnel is disconnected so caller retains and retries on reconnect
    const deferredOutcome = await handleApprovalNotificationResponse({
      response: {
        actionIdentifier: ACTION_DENY_ID,
        notification: {
          request: {
            identifier: "notif-deferred",
            content: {
              data: {
                ticket_id: "host-1:tkt-auth",
              },
            },
          },
        },
      },
      client: {
        getState: () => ({ openTickets: [], connectionState: "disconnected" }),
        requestInboxSnapshot,
        submitApprovalDecision,
      },
      resolveAuthenticatedPreview: async (ticketId) => ({
        ticket_id: ticketId,
        host_id: "host-1",
        input_sha256: "e".repeat(64),
        expires_at: 1_800_000_900,
      }),
      nowSec: () => 1_800_000_100,
    });
    expect(deferredOutcome).toBe("deferred");
    expect(submitApprovalDecision).toHaveBeenCalledTimes(1);
  });

  it("retains queued pending denial when submitApprovalDecision returns false (disconnect during signing)", async () => {
    const queue: PendingDenialEntry[] = [
      {
        ticket_id: "host-1:tkt-race",
        host_id: "host-1",
        input_sha256: "a".repeat(64),
        decision: "deny",
        expires_at: 1_800_000_900,
        created_at_ms: 1_800_000_000_000,
      },
    ];
    const cleared: string[] = [];

    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async getPendingDenials() {
          return [...queue];
        },
        async clearPendingDenial(ticketId) {
          cleared.push(ticketId);
        },
      }),
    );

    const processed = await drainPendingDenials({
      client: {
        getState: () => ({ openTickets: [], connectionState: "connected" }),
        submitApprovalDecision: () => false,
      },
      nowSec: () => 1_800_000_100,
    });

    expect(processed).toHaveLength(0);
    expect(cleared).toEqual([]);
  });

  it("discards expired pending denials without signing and preserves queued denials while disconnected", async () => {
    const queue: PendingDenialEntry[] = [
      {
        ticket_id: "host-1:tkt-expired",
        host_id: "host-1",
        input_sha256: "c".repeat(64),
        decision: "deny",
        expires_at: 1_799_999_900,
        created_at_ms: 1_799_999_000_000,
      },
      {
        ticket_id: "host-1:tkt-active",
        host_id: "host-1",
        input_sha256: "d".repeat(64),
        decision: "deny",
        expires_at: 1_800_000_900,
        created_at_ms: 1_800_000_000_000,
      },
    ];
    const cleared: string[] = [];
    const submitted: SignedApprovalDecision[] = [];

    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async getPendingDenials() {
          return [...queue];
        },
        async clearPendingDenial(ticketId) {
          cleared.push(ticketId);
        },
      }),
    );

    const processedWhileDisconnected = await drainPendingDenials({
      client: {
        getState: () => ({ openTickets: [], connectionState: "disconnected" }),
        submitApprovalDecision: (signed) => {
          submitted.push(signed);
          return true;
        },
      },
      nowSec: () => 1_800_000_000,
    });

    expect(processedWhileDisconnected).toHaveLength(0);
    expect(submitted).toHaveLength(0);
    // Expired entry is cleared without signing; active entry remains queued while disconnected
    expect(cleared).toEqual(["host-1:tkt-expired"]);
  });
});

describe("Requirement 4: Expo prebuild wiring for iOS Xcode NSE target and Android custom package", () => {
  it("creates and embeds WaylodeNotificationService target, links WaylodeProtocol.xcframework, and rewrites Android package", async () => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "gitpulse-prebuild-test-"));
    const androidRoot = path.join(tmpRoot, "android");
    const pbxPath = path.join(tmpRoot, "project.pbxproj");
    fs.mkdirSync(androidRoot, { recursive: true });
    fs.writeFileSync(pbxPath, makeMinimalPbxproj(), "utf8");

    try {
      const customPkg = "com.acme.waylode.custom";
      const plan = describePushExtensionsPlan({
        appGroup: WAYLODE_IOS_APP_GROUP,
        nseBundleIdentifier: "com.gitpulse.mobile.NotificationService",
        androidPackage: customPkg,
      });
      expect(plan.androidMessagingServiceClass).toBe(`${customPkg}.push.WaylodeMessagingService`);
      expect(plan.androidActionReceiverClass).toBe(
        `${customPkg}.push.WaylodeNotificationActionReceiver`,
      );

      const base = buildMobileAppConfig({});
      const modded = withWaylodePushExtensions(base, {
        appGroup: WAYLODE_IOS_APP_GROUP,
        nseBundleIdentifier: "com.gitpulse.mobile.NotificationService",
        androidPackage: customPkg,
      }) as unknown as {
        mods?: {
          ios?: {
            xcodeproj?: (cfg: { modResults: unknown }) => Promise<{ modResults: unknown }>;
          };
          android?: {
            dangerous?: (cfg: {
              modRequest: { projectRoot: string; platformProjectRoot: string };
            }) => Promise<unknown>;
          };
        };
      };

      expect(typeof modded.mods?.ios?.xcodeproj).toBe("function");

      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const xcode = require("xcode") as {
        project: (p: string) => {
          parseSync(): void;
          writeSync(): string;
          pbxNativeTargetSection(): Record<string, { name?: string } | string>;
        };
      };
      const proj = xcode.project(pbxPath);
      proj.parseSync();

      await modded.mods!.ios!.xcodeproj!({ modResults: proj });
      // Running a second time must be idempotent
      await modded.mods!.ios!.xcodeproj!({ modResults: proj });

      const writtenPbx = proj.writeSync();
      const nseTargets = Object.entries(proj.pbxNativeTargetSection()).filter(
        ([k, v]) =>
          !k.endsWith("_comment") &&
          typeof v === "object" &&
          v?.name?.replace(/^"|"$/g, "") === "WaylodeNotificationService",
      );
      expect(nseTargets).toHaveLength(1);
      // Verify single CopyFiles embed phase and single PBXTargetDependency (no duplicate .appex embed)
      const copyPhases = writtenPbx.match(/isa = PBXCopyFilesBuildPhase;/g) ?? [];
      const targetDeps = writtenPbx.match(/isa = PBXTargetDependency;/g) ?? [];
      expect(copyPhases).toHaveLength(1);
      expect(targetDeps).toHaveLength(1);
      expect(writtenPbx).toContain("WaylodeNotificationService.appex");
      expect(writtenPbx).toContain("WaylodeProtocol.xcframework");
      expect(writtenPbx).toContain("WaylodeNotificationService/WaylodeNotificationService.entitlements");
      expect(writtenPbx).toContain("WaylodeNotificationService/Info.plist");
      expect(writtenPbx).toContain("com.gitpulse.mobile.NotificationService");
      expect(writtenPbx).not.toMatch(/hermes\.xcframework|ReactNative/i);
      expect((modded as unknown as { ios?: { infoPlist?: Record<string, unknown> } }).ios?.infoPlist?.WaylodeAppGroup).toBe(
        WAYLODE_IOS_APP_GROUP,
      );

      await modded.mods!.android!.dangerous!({
        modRequest: { projectRoot: tmpRoot, platformProjectRoot: androidRoot },
      });
      const pushDir = path.join(
        androidRoot,
        "app/src/main/java/com/acme/waylode/custom/push",
      );
      const serviceKt = fs.readFileSync(path.join(pushDir, "WaylodeMessagingService.kt"), "utf8");
      const receiverKt = fs.readFileSync(
        path.join(pushDir, "WaylodeNotificationActionReceiver.kt"),
        "utf8",
      );
      expect(serviceKt).toMatch(/^package com\.acme\.waylode\.custom\.push$/m);
      expect(receiverKt).toMatch(/^package com\.acme\.waylode\.custom\.push$/m);
      expect(serviceKt).not.toMatch(/^package com\.gitpulse\.mobile\.push$/m);
      expect(receiverKt).not.toMatch(/^package com\.gitpulse\.mobile\.push$/m);
    } finally {
      fs.rmSync(tmpRoot, { recursive: true, force: true });
    }
  });
});

describe("Requirement 5 & 6: Pinned host key persistence and bounded Android JNI preview decryption", () => {
  it("WaylodeCrypto.pinHostEd25519PubKey validates 32-byte base64 key and calls native binding", async () => {
    const pinned: Array<{ hostId: string; pub: string }> = [];
    __setWaylodeCryptoBindingForTests(
      makeMockBinding({
        async pinHostEd25519PubKey(hostId, ed25519PubB64) {
          pinned.push({ hostId, pub: ed25519PubB64 });
        },
      }),
    );

    await WaylodeCrypto.pinHostEd25519PubKey("host-mac-1", VALID_32B_KEY_B64);
    expect(pinned).toEqual([{ hostId: "host-mac-1", pub: VALID_32B_KEY_B64 }]);

    await expect(WaylodeCrypto.pinHostEd25519PubKey("", VALID_32B_KEY_B64)).rejects.toThrow(
      /non-empty hostId/i,
    );
    await expect(WaylodeCrypto.pinHostEd25519PubKey("host-mac-1", "not-32-bytes")).rejects.toThrow(
      /32-byte Ed25519/i,
    );

    const parsed = parsePairingQrPayload(
      JSON.stringify({
        v: 1,
        host_id: "host-mac-1",
        relay_url: "wss://relay.gitpulse.dev/v1/tunnel/ws",
        host_x25519_pub_b64: VALID_32B_KEY_B64,
        host_ed25519_pub_b64: VALID_32B_KEY_B64,
        pairing_token: "a".repeat(32),
        safety_code: "123-456",
        expires_at_ms: Date.now() + 60_000,
      }),
    );
    expect(parsed.host_ed25519_pub_b64).toBe(VALID_32B_KEY_B64);
  });

  it("Swift and Kotlin native modules persist pinned host keys to App Group Keychain and SharedPreferences", () => {
    const swiftModule = fs.readFileSync(
      path.join(MOBILE_ROOT, "modules/waylode-crypto/ios/WaylodeCryptoModule.swift"),
      "utf8",
    );
    expect(swiftModule).toContain('AsyncFunction("pinHostEd25519PubKey")');
    expect(swiftModule).toContain("gitpulse.host.\\(trimmedHost).ed25519_pub");
    expect(swiftModule).toContain("kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly");
    expect(swiftModule).toContain("WaylodeAppGroup");

    const kotlinModule = fs.readFileSync(
      path.join(
        MOBILE_ROOT,
        "modules/waylode-crypto/android/src/main/java/com/gitpulse/crypto/WaylodeCryptoModule.kt",
      ),
      "utf8",
    );
    expect(kotlinModule).toContain('AsyncFunction("pinHostEd25519PubKey")');
    expect(kotlinModule).toContain("gitpulse_pinned_hosts");
    expect(kotlinModule).toContain("ed25519_pub_$trimmedHost");
    expect(kotlinModule).toContain('AsyncFunction("getPendingDenials")');
    expect(kotlinModule).toContain('AsyncFunction("clearPendingDenial")');
  });

  it("Android WaylodeMessagingService uses single-thread ExecutorService + 8s Future.get timeout (no runBlocking) and ActionReceiver launches app", () => {
    const ktService = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/android/WaylodeMessagingService.kt"),
      "utf8",
    );
    expect(ktService).toContain("Executors.newSingleThreadExecutor");
    expect(ktService).toContain("future.get(DECRYPT_BUDGET_MS, TimeUnit.MILLISECONDS)");
    expect(ktService).toContain("DECRYPT_BUDGET_MS = 8_000L");
    expect(ktService).toContain("future.cancel(true)");
    expect(ktService).not.toContain("runBlocking");
    expect(ktService).not.toContain("withTimeoutOrNull");
    expect(ktService).not.toMatch(/\.setFullScreenIntent\s*\(/);
    expect(ktService).toContain("if (allowDenyActions)");

    const ktReceiver = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/android/WaylodeNotificationActionReceiver.kt"),
      "utf8",
    );
    expect(ktReceiver).toContain("gitpulse_pending_denials");
    expect(ktReceiver).toContain(".commit()");
    expect(ktReceiver).toContain("if (!persisted)");
    expect(ktReceiver).toContain("getLaunchIntentForPackage");
    expect(ktReceiver).toContain("context.startActivity(launchIntent)");
  });
});
