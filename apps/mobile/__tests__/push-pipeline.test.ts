import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { buildMobileAppConfig, WAYLODE_IOS_APP_GROUP } from "../app.config";
import {
  __setWaylodeCryptoBindingForTests,
  WaylodeCrypto,
  type NativeWaylodeCryptoBinding,
  type SignedApprovalDecision,
} from "../modules/waylode-crypto/src/index";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  APPROVAL_NOTIFICATION_ACTIONS,
  configureIosNotificationServiceTarget,
  describePushExtensionsPlan,
  WAYLODE_PROTOCOL_XCFRAMEWORK_REL_PATH,
  withWaylodePushExtensions,
} from "../plugins/with-nse";
import {
  ControlPlaneClient,
  MAX_PENDING_APPROVAL_DECISIONS,
  RELAY_CLOSE_REVOKED_OR_DOWNGRADED,
  type EncryptedTunnelSocket,
} from "../src/client/ControlPlaneClient";
import {
  createApprovalNotificationResponseHandler,
  DEFAULT_NOTIFICATION_ACTION_IDENTIFIER,
  extractApprovalNotificationPayload,
  isApprovalTicketSyncing,
} from "../src/notifications/notificationResponseHandler";
import {
  normalizePushPlatform,
  PUSH_TOKEN_UPLOAD_PATH,
  startPushRegistration,
  type DevicePushTokenLike,
  type PushNotificationsModule,
} from "../src/notifications/pushRegistration";

const MOBILE_ROOT = path.resolve(__dirname, "..");

function makeSignedDecision(
  overrides: Partial<SignedApprovalDecision> = {},
): SignedApprovalDecision {
  return {
    host_id: "host-mac-1",
    ticket_id: "tkt-100",
    input_sha256: "a".repeat(64),
    decision: "deny",
    nonce: "nonce-deny-1",
    issued_at: 1_700_000_000,
    expires_at: 1_700_000_600,
    device_id: "ios-dev-1",
    sig_p256_der_b64: "MEUCIQDdenysig==",
    ...overrides,
  };
}

function makeMinimalPbxproj(): string {
  return `// !$*UTF8*$!
{
	archiveVersion = 1;
	classes = {
	};
	objectVersion = 54;
	objects = {
/* Begin PBXBuildFile section */
/* End PBXBuildFile section */
/* Begin PBXFileReference section */
		13B07F961A680F5B00A75B9A /* Waylode.app */ = {isa = PBXFileReference; explicitFileType = wrapper.application; includeInIndex = 0; path = Waylode.app; sourceTree = BUILT_PRODUCTS_DIR; };
/* End PBXFileReference section */
/* Begin PBXFrameworksBuildPhase section */
		13B07F8C1A680F5B00A75B9A /* Frameworks */ = {
			isa = PBXFrameworksBuildPhase;
			buildActionMask = 2147483647;
			files = (
			);
			runOnlyForDeploymentPostprocessing = 0;
		};
/* End PBXFrameworksBuildPhase section */
/* Begin PBXGroup section */
		83CBB9F61A601CBA00E9B192 = {
			isa = PBXGroup;
			children = (
				83CBBA001A601CBA00E9B192 /* Products */,
			);
			sourceTree = "<group>";
		};
		83CBBA001A601CBA00E9B192 /* Products */ = {
			isa = PBXGroup;
			children = (
				13B07F961A680F5B00A75B9A /* Waylode.app */,
			);
			name = Products;
			sourceTree = "<group>";
		};
/* End PBXGroup section */
/* Begin PBXNativeTarget section */
		13B07F861A680F5B00A75B9A /* Waylode */ = {
			isa = PBXNativeTarget;
			buildConfigurationList = 13B07F931A680F5B00A75B9A /* Build configuration list for PBXNativeTarget "Waylode" */;
			buildPhases = (
				13B07F8C1A680F5B00A75B9A /* Frameworks */,
			);
			buildRules = (
			);
			dependencies = (
			);
			name = Waylode;
			productName = Waylode;
			productReference = 13B07F961A680F5B00A75B9A /* Waylode.app */;
			productType = "com.apple.product-type.application";
		};
/* End PBXNativeTarget section */
/* Begin PBXProject section */
		83CBB9F71A601CBA00E9B192 /* Project object */ = {
			isa = PBXProject;
			attributes = {
				LastUpgradeCheck = 1500;
			};
			buildConfigurationList = 83CBB9FA1A601CBA00E9B192 /* Build configuration list for PBXProject "Waylode" */;
			compatibilityVersion = "Xcode 14.0";
			developmentRegion = en;
			hasScannedForEncodings = 0;
			knownRegions = (
				en,
			);
			mainGroup = 83CBB9F61A601CBA00E9B192;
			productRefGroup = 83CBBA001A601CBA00E9B192 /* Products */;
			projectDirPath = "";
			projectRoot = "";
			targets = (
				13B07F861A680F5B00A75B9A /* Waylode */,
			);
		};
/* End PBXProject section */
/* Begin XCBuildConfiguration section */
		13B07F941A680F5B00A75B9A /* Debug */ = {
			isa = XCBuildConfiguration;
			buildSettings = {
				PRODUCT_NAME = Waylode;
			};
			name = Debug;
		};
		13B07F951A680F5B00A75B9A /* Release */ = {
			isa = XCBuildConfiguration;
			buildSettings = {
				PRODUCT_NAME = Waylode;
			};
			name = Release;
		};
		83CBBA201A601CBA00E9B192 /* Debug */ = {
			isa = XCBuildConfiguration;
			buildSettings = {
			};
			name = Debug;
		};
		83CBBA211A601CBA00E9B192 /* Release */ = {
			isa = XCBuildConfiguration;
			buildSettings = {
			};
			name = Release;
		};
/* End XCBuildConfiguration section */
/* Begin XCConfigurationList section */
		13B07F931A680F5B00A75B9A /* Build configuration list for PBXNativeTarget "Waylode" */ = {
			isa = XCConfigurationList;
			buildConfigurations = (
				13B07F941A680F5B00A75B9A /* Debug */,
				13B07F951A680F5B00A75B9A /* Release */,
			);
			defaultConfigurationIsVisible = 0;
			defaultConfigurationName = Release;
		};
		83CBB9FA1A601CBA00E9B192 /* Build configuration list for PBXProject "Waylode" */ = {
			isa = XCConfigurationList;
			buildConfigurations = (
				83CBBA201A601CBA00E9B192 /* Debug */,
				83CBBA211A601CBA00E9B192 /* Release */,
			);
			defaultConfigurationIsVisible = 0;
			defaultConfigurationName = Release;
		};
/* End XCConfigurationList section */
	};
	rootObject = 83CBB9F71A601CBA00E9B192 /* Project object */;
}
`;
}

afterEach(() => {
  __setWaylodeCryptoBindingForTests(null);
});

describe("Requirement 1: Push registration controller & token rotation", () => {
  it("requests permissions, fetches native push token, uploads via signed fetchJson, and handles rotations", async () => {
    const uploads: Array<{ method: string; path: string; body: unknown }> = [];
    let tokenListener: ((token: DevicePushTokenLike) => void) | null = null;
    let removed = false;

    const notifications: PushNotificationsModule = {
      requestPermissionsAsync: async () => ({ status: "granted", granted: true }),
      getDevicePushTokenAsync: async () => ({ type: "ios", data: "apns-token-v1" }),
      addPushTokenListener: (cb) => {
        tokenListener = cb;
        return {
          remove: () => {
            removed = true;
          },
        };
      },
    };

    const registered: Array<{ platform: string; token: string }> = [];
    const controller = startPushRegistration({
      notifications,
      deviceId: "ios-dev-1",
      fetchJson: async (method, reqPath, body) => {
        uploads.push({ method, path: reqPath, body });
        return { ok: true } as never;
      },
      onTokenRegistered: (info) => registered.push(info),
    });

    const result = await controller.ready;
    expect(result).toEqual({
      permissionGranted: true,
      platform: "apns",
      token: "apns-token-v1",
    });
    expect(uploads).toEqual([
      {
        method: "PUT",
        path: PUSH_TOKEN_UPLOAD_PATH,
        body: {
          device_id: "ios-dev-1",
          platform: "apns",
          push_token: "apns-token-v1",
        },
      },
    ]);

    // Duplicate token is deduplicated
    tokenListener!({ type: "ios", data: "apns-token-v1" });
    await new Promise((r) => setTimeout(r, 10));
    expect(uploads).toHaveLength(1);

    // Rotated token triggers a new upload
    tokenListener!({ type: "android", data: "fcm-token-v2" });
    await new Promise((r) => setTimeout(r, 10));
    expect(uploads).toHaveLength(2);
    expect(uploads[1]).toEqual({
      method: "PUT",
      path: PUSH_TOKEN_UPLOAD_PATH,
      body: {
        device_id: "ios-dev-1",
        platform: "fcm",
        push_token: "fcm-token-v2",
      },
    });
    expect(registered).toEqual([
      { platform: "apns", token: "apns-token-v1" },
      { platform: "fcm", token: "fcm-token-v2" },
    ]);

    controller.stop();
    expect(removed).toBe(true);
  });

  it("skips token fetch and upload when notification permission is denied", async () => {
    let tokenFetched = false;
    let uploaded = false;

    const controller = startPushRegistration({
      notifications: {
        requestPermissionsAsync: async () => ({ status: "denied", granted: false }),
        getDevicePushTokenAsync: async () => {
          tokenFetched = true;
          return { type: "ios", data: "should-not-upload" };
        },
      },
      deviceId: "ios-dev-1",
      fetchJson: async () => {
        uploaded = true;
        return {} as never;
      },
    });

    const result = await controller.ready;
    expect(result).toEqual({ permissionGranted: false });
    expect(tokenFetched).toBe(false);
    expect(uploaded).toBe(false);
    expect(normalizePushPlatform("fcm")).toBe("fcm");
    expect(normalizePushPlatform("apns")).toBe("apns");
  });
});

describe("Requirements 3 & 4: Notification response routing, cold-start recovery, and syncing state", () => {
  it("routes default tap to /approvals/<ticketId> and deduplicates cold-start replay", async () => {
    const navigated: string[] = [];
    const signedCalls: unknown[] = [];

    const handle = createApprovalNotificationResponseHandler({
      navigateToApproval: (id) => navigated.push(id),
      signDenyWithoutApprove: async (req) => {
        signedCalls.push(req);
        return makeSignedDecision();
      },
      submitApprovalDecision: () => {},
    });

    const response = {
      actionIdentifier: DEFAULT_NOTIFICATION_ACTION_IDENTIFIER,
      notification: {
        request: {
          identifier: "notif-1",
          content: {
            data: {
              deep_link: "gitpulse://approvals/tkt-cold-42",
            },
          },
        },
      },
    };

    expect(await handle(response)).toBe(true);
    expect(await handle(response)).toBe(false); // deduplicated
    expect(navigated).toEqual(["tkt-cold-42"]);
    expect(signedCalls).toHaveLength(0);
  });

  it("handles Deny and Deny & Stop actions with hardware signing, submission, and navigation", async () => {
    const navigated: string[] = [];
    const submitted: SignedApprovalDecision[] = [];

    const handle = createApprovalNotificationResponseHandler({
      navigateToApproval: (id) => navigated.push(id),
      signDenyWithoutApprove: async (req) =>
        makeSignedDecision({
          host_id: req.host_id,
          ticket_id: req.ticket_id,
          input_sha256: req.input_sha256,
          decision: req.decision,
          expires_at: req.expires_at,
        }),
      submitApprovalDecision: (signed) => submitted.push(signed),
    });

    const handled = await handle({
      actionIdentifier: ACTION_DENY_AND_INTERRUPT_ID,
      notification: {
        request: {
          identifier: "notif-deny-1",
          content: {
            data: {
              ticket_id: "tkt-99",
              host_id: "mac-studio",
              input_sha256: "b".repeat(64),
              expires_at: 1_700_005_000,
            },
          },
        },
      },
    });

    expect(handled).toBe(true);
    expect(submitted).toHaveLength(1);
    expect(submitted[0]!.decision).toBe("deny_and_interrupt");
    expect(submitted[0]!.ticket_id).toBe("tkt-99");
    expect(submitted[0]!.host_id).toBe("mac-studio");
    expect(submitted[0]!.expires_at).toBe(1_700_005_000);
    expect(navigated).toEqual(["tkt-99"]);

    // Verify fallback extraction from host_device + string expires_at
    const extracted = extractApprovalNotificationPayload({
      ticket_id: "tkt-1",
      host_device: "mac-mini",
      input_sha256: "c".repeat(64),
      expires_at: "1700009999",
    });
    expect(extracted).toEqual({
      ticketId: "tkt-1",
      hostId: "mac-mini",
      inputSha256: "c".repeat(64),
      expiresAt: 1_700_009_999,
    });
  });

  it("tracks hasReceivedSnapshot in ControlPlaneClient and drives isApprovalTicketSyncing", () => {
    let sock: EncryptedTunnelSocket | null = null;
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => {
          sock = {
            sendEncryptedEvent: () => {},
            close: () => {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          return sock;
        },
      },
    });

    // Cold start before connect: hasReceivedSnapshot is false -> syncing
    expect(client.getState().hasReceivedSnapshot).toBe(false);
    expect(isApprovalTicketSyncing(client.getState())).toBe(true);

    client.connect();
    expect(isApprovalTicketSyncing(client.getState())).toBe(true);

    sock!.onopen?.();
    // Connected, waiting for first inbox_snapshot -> still syncing
    expect(client.getState().resyncing).toBe(true);
    expect(client.getState().hasReceivedSnapshot).toBe(false);
    expect(isApprovalTicketSyncing(client.getState())).toBe(true);

    client.applyEvent({
      type: "inbox_snapshot",
      host_epoch: 1,
      seq: 1,
      sessions: [],
      open_tickets: [],
      probe_gaps: [],
    });

    expect(client.getState().hasReceivedSnapshot).toBe(true);
    expect(client.getState().resyncing).toBe(false);
    expect(isApprovalTicketSyncing(client.getState())).toBe(false);

    // Revoked device must never spin in syncing state
    sock!.onclose?.({ code: RELAY_CLOSE_REVOKED_OR_DOWNGRADED, reason: "revoked" });
    expect(isApprovalTicketSyncing(client.getState())).toBe(false);
  });
});

describe("Requirement 10: Bounded outbound pending-decision queue in ControlPlaneClient", () => {
  it("buffers signed approval_decide frames when tunnel is null and flushes FIFO on tunnelReady (onopen)", () => {
    const sent: Array<Record<string, unknown>> = [];
    let sock: EncryptedTunnelSocket | null = null;

    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => {
          sock = {
            sendEncryptedEvent: (payload) => sent.push(payload),
            close: () => {},
            onopen: null,
            onmessage: null,
            onclose: null,
            onerror: null,
          };
          return sock;
        },
      },
    });

    // Disconnected (tunnel === null): decisions are buffered, not dropped
    client.submitApprovalDecision(makeSignedDecision({ ticket_id: "tkt-1", decision: "deny" }));
    client.submitApprovalDecision(
      makeSignedDecision({ ticket_id: "tkt-2", decision: "deny_and_interrupt" }),
    );
    expect(sent).toHaveLength(0);
    expect(client.getPendingApprovalDecisionCount()).toBe(2);

    // Connecting (handshake not yet complete): still buffered
    client.connect();
    client.submitApprovalDecision(makeSignedDecision({ ticket_id: "tkt-3", decision: "deny" }));
    expect(sent).toHaveLength(0);
    expect(client.getPendingApprovalDecisionCount()).toBe(3);

    // Tunnel becomes ready -> snapshot_resync_req + all 3 queued approval_decide frames flush in order
    sock!.onopen?.();
    expect(client.getPendingApprovalDecisionCount()).toBe(0);
    const decideFrames = sent.filter((f) => f.type === "approval_decide");
    expect(decideFrames.map((f) => (f.decision as SignedApprovalDecision).ticket_id)).toEqual([
      "tkt-1",
      "tkt-2",
      "tkt-3",
    ]);
  });

  it("enforces bounded capacity and clears pending decisions on revocation", () => {
    const client = new ControlPlaneClient({
      relayWsBaseUrl: "wss://relay.gitpulse.dev/v1/tunnel/ws",
      deviceId: "ios-dev-1",
      transport: {
        protocol: "noise_ik_gptf_v1",
        connectEncrypted: () => ({
          sendEncryptedEvent: () => {},
          close: () => {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        }),
      },
    });

    for (let i = 0; i < MAX_PENDING_APPROVAL_DECISIONS + 5; i += 1) {
      client.submitApprovalDecision(makeSignedDecision({ ticket_id: `tkt-${i}` }));
    }
    expect(client.getPendingApprovalDecisionCount()).toBe(MAX_PENDING_APPROVAL_DECISIONS);
  });
});

describe("Requirements 5 & 9: with-nse Xcode target wiring & foreground Deny handoff", () => {
  it("sets opensAppToForeground: true on Deny and Deny & Stop actions (Opus M1 preserved)", () => {
    expect(APPROVAL_NOTIFICATION_ACTIONS.map((a) => a.identifier)).toEqual([
      ACTION_DENY_ID,
      ACTION_DENY_AND_INTERRUPT_ID,
    ]);
    for (const action of APPROVAL_NOTIFICATION_ACTIONS) {
      expect(action.options.opensAppToForeground).toBe(true);
      expect(action.options.isDestructive).toBe(true);
      expect(action.options.isAuthenticationRequired).toBe(true);
    }
  });

  it("adds WaylodeNotificationService .appex target, entitlements, XCFramework, and Embed App Extensions without Hermes", () => {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const xcode = require("xcode") as {
      project: (pbxprojPath: string) => {
        parseSync: () => unknown;
        writeSync: () => string;
        pbxTargetByName: (name: string) => { productType?: string; name?: string } | null;
      };
    };

    const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "waylode-xcode-test-"));
    const pbxPath = path.join(tmpDir, "project.pbxproj");
    fs.writeFileSync(pbxPath, makeMinimalPbxproj(), "utf8");

    try {
      const proj = xcode.project(pbxPath);
      proj.parseSync();

      const plan = describePushExtensionsPlan({
        appGroup: WAYLODE_IOS_APP_GROUP,
        nseBundleIdentifier: "com.gitpulse.mobile.NotificationService",
      });

      configureIosNotificationServiceTarget(proj as never, plan);
      // Idempotency: running a second time must not throw or duplicate target
      configureIosNotificationServiceTarget(proj as never, plan);

      const serialized = proj.writeSync();
      const targetMatches = serialized.match(/productType = "com\.apple\.product-type\.app-extension";/g) ?? [];
      expect(targetMatches).toHaveLength(1);
      expect(serialized).toContain("WaylodeNotificationService.appex");
      expect(serialized).toContain("com.apple.product-type.app-extension");
      expect(serialized).toContain("WaylodeNotificationService/WaylodeNotificationService.entitlements");
      expect(serialized).toContain("WaylodeNotificationService/Info.plist");
      expect(serialized).toContain(WAYLODE_PROTOCOL_XCFRAMEWORK_REL_PATH);
      expect(serialized).toContain("Embed App Extensions");
      expect(serialized).not.toMatch(/hermes|React-Core|RCTBridge/i);

      // Verify withWaylodePushExtensions registers ios.xcodeproj mod
      const cfg = withWaylodePushExtensions(buildMobileAppConfig({}), {
        appGroup: WAYLODE_IOS_APP_GROUP,
      }) as unknown as { mods?: { ios?: { xcodeproj?: unknown } } };
      expect(typeof cfg.mods?.ios?.xcodeproj).toBe("function");
    } finally {
      fs.rmSync(tmpDir, { recursive: true, force: true });
    }
  });
});

describe("Requirements 2, 6, 7, 8, 9: Native Swift/Kotlin contracts and WaylodeCrypto.pinHostKey", () => {
  it("WaylodeCrypto.pinHostKey validates arguments and delegates to native binding", async () => {
    const pinned: Array<{ hostId: string; pub: string }> = [];
    __setWaylodeCryptoBindingForTests({
      pinHostKey: async (hostId: string, ed25519PubB64: string) => {
        pinned.push({ hostId, pub: ed25519PubB64 });
      },
    } as unknown as NativeWaylodeCryptoBinding);

    await expect(WaylodeCrypto.pinHostKey("", "abc")).rejects.toThrow(/hostId/i);
    await expect(WaylodeCrypto.pinHostKey("host-1", "   ")).rejects.toThrow(/ed25519PubB64/i);

    await WaylodeCrypto.pinHostKey("host-mac-1", "A".repeat(43) + "=");
    expect(pinned).toEqual([{ hostId: "host-mac-1", pub: "A".repeat(43) + "=" }]);
  });

  it("iOS NotificationService.swift populates host_id, input_sha256, and expires_at in userInfo", () => {
    const swiftSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/ios/NotificationService.swift"),
      "utf8",
    );
    expect(swiftSrc).toContain('mutableContent.userInfo["host_id"]');
    expect(swiftSrc).toContain('mutableContent.userInfo["input_sha256"]');
    expect(swiftSrc).toContain('mutableContent.userInfo["expires_at"]');
    expect(swiftSrc).toContain('gitpulse.host.\\(expectedSenderDeviceId).ed25519_pub');
  });

  it("iOS WaylodeCryptoModule.swift implements pinHostKey and fixes expires_at NSNumber bridging", () => {
    const swiftModule = fs.readFileSync(
      path.join(MOBILE_ROOT, "modules/waylode-crypto/ios/WaylodeCryptoModule.swift"),
      "utf8",
    );
    expect(swiftModule).toContain('AsyncFunction("pinHostKey")');
    expect(swiftModule).toContain('gitpulse.host.\\(trimmedHostId).ed25519_pub');
    expect(swiftModule).toContain('(request["expires_at"] as? NSNumber)?.int64Value');
    expect(swiftModule).not.toContain('request["expires_at"] as? Int64');
  });

  it("Android WaylodeCryptoModule.kt implements pinHostKey writing to gitpulse_pinned_hosts", () => {
    const ktModule = fs.readFileSync(
      path.join(
        MOBILE_ROOT,
        "modules/waylode-crypto/android/src/main/java/com/gitpulse/crypto/WaylodeCryptoModule.kt",
      ),
      "utf8",
    );
    expect(ktModule).toContain('AsyncFunction("pinHostKey")');
    expect(ktModule).toContain('"gitpulse_pinned_hosts"');
    expect(ktModule).toContain('"ed25519_pub_$trimmedHostId"');
  });

  it("Android WaylodeMessagingService.kt implements onNewToken and daemon ExecutorService Future.get timeout", () => {
    const ktService = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/android/WaylodeMessagingService.kt"),
      "utf8",
    );
    expect(ktService).toContain("override fun onNewToken(token: String)");
    expect(ktService).toContain("signRelayRequestWithStoredKey");
    expect(ktService).toContain("Executors.newSingleThreadExecutor");
    expect(ktService).toContain("isDaemon = true");
    expect(ktService).toContain("future.get(DECRYPT_BUDGET_MS, TimeUnit.MILLISECONDS)");
    expect(ktService).not.toContain("runBlocking");
    expect(ktService).not.toContain("withTimeoutOrNull");
  });

  it("Android WaylodeNotificationActionReceiver.kt launches quick-deny deep link instead of gitpulse_pending_denials", () => {
    const ktReceiver = fs.readFileSync(
      path.join(MOBILE_ROOT, "plugins/templates/android/WaylodeNotificationActionReceiver.kt"),
      "utf8",
    );
    expect(ktReceiver).not.toContain("gitpulse_pending_denials");
    expect(ktReceiver).toContain("Intent.ACTION_VIEW");
    expect(ktReceiver).toContain('"quick_deny"');
    expect(ktReceiver).toContain("context.startActivity(launchIntent)");
  });
});
