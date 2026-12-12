import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  WaylodeCrypto,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeSteeringSheetOutcome,
} from "@waylode/crypto";
import {
  ControlPlaneClient,
  type ControlPlaneState,
} from "../client/ControlPlaneClient";
import {
  assertSecureRelayUrl,
  createNoiseRelayTransport,
  type PairedRelayHost,
} from "../client/noiseRelayTransport";
import {
  type ApprovalTicket,
  type SessionSnapshot,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
} from "../protocol/types";
import { registerApprovalNotificationPresentation, type ApprovalNotificationsModule } from "../notifications/approvalPresentation";
import {
  executeForegroundDenyAction,
  handleApprovalNotificationResponse,
  parseAndroidDenyDeepLinkUrl,
  registerDevicePushToken,
  type NotificationResponseLike,
  type PushNotificationsRuntime,
} from "../notifications/pushRegistration";
import {
  assertNoLockScreenApproveActions,
  NOTIFICATION_CATEGORIES,
} from "../../plugins/with-nse";

export interface ControlPlaneContextValue {
  readonly state: ControlPlaneState;
  readonly deviceKeys: DevicePublicKeys | null;
  readonly client: ControlPlaneClient;
  readonly launchNativeApprovalSheet: (
    ticket: ApprovalTicket,
  ) => Promise<NativeApprovalSheetOutcome>;
  readonly launchNativeSteeringConfirmSheet: (
    session: SessionSnapshot,
    preview: SteeringPreviewResp,
    text: string,
  ) => Promise<{
    sheet: NativeSteeringSheetOutcome;
    receipt?: SteeringConfirmResp;
  }>;
  readonly previewSteering: (req: SteeringPreviewReq) => Promise<SteeringPreviewResp>;
  readonly confirmSteering: (req: SteeringConfirmReq) => Promise<SteeringConfirmResp>;
  readonly sendPtyInput: (
    sessionKey: string,
    dataB64: string,
    biometricAttestedAtMs: number | null,
  ) => void;
  readonly revokeDevice: (deviceId: string) => Promise<void>;
  readonly dismissBanner: (bannerId: string) => void;
  readonly resyncNow: () => void;
}

const ControlPlaneContext = createContext<ControlPlaneContextValue | null>(null);

export function ControlPlaneProvider({
  relayWsBaseUrl = "wss://relay.gitpulse.dev/v1/tunnel/ws",
  pairedHost = null,
  children,
}: {
  relayWsBaseUrl?: string;
  pairedHost?: PairedRelayHost | null;
  children: ReactNode;
}) {
  assertSecureRelayUrl(relayWsBaseUrl);

  const [deviceKeys, setDeviceKeys] = useState<DevicePublicKeys | null>(null);
  const deviceIdRef = useRef("mobile-pending");
  const pairedHostRef = useRef<PairedRelayHost | null>(pairedHost);
  const hostEpochRef = useRef(0);

  pairedHostRef.current = pairedHost;

  const relayTransport = useMemo(
    () =>
      createNoiseRelayTransport({
        relayBaseUrl: relayWsBaseUrl,
        getDeviceId: () => deviceIdRef.current,
        getPairedHost: () => pairedHostRef.current,
        getHostEpoch: () => hostEpochRef.current,
      }),
    [relayWsBaseUrl],
  );

  const client = useMemo(
    () =>
      new ControlPlaneClient({
        relayWsBaseUrl,
        deviceId: deviceKeys?.device_id ?? "mobile-pending",
        transport: relayTransport,
      }),
    [relayWsBaseUrl, deviceKeys?.device_id, relayTransport],
  );

  const [state, setState] = useState<ControlPlaneState>(() => client.getState());

  useEffect(() => {
    hostEpochRef.current = client.getState().hostEpoch;
    const unsub = client.subscribe((next) => {
      hostEpochRef.current = next.hostEpoch;
      setState(next);
    });
    return unsub;
  }, [client]);

  // Initialize hardware P-256 + Keychain/Keystore identity public keys (NEVER private bytes)
  useEffect(() => {
    let active = true;
    WaylodeCrypto.ensureDeviceKeys()
      .then((keys) => {
        if (active) {
          deviceIdRef.current = keys.device_id;
          setDeviceKeys(keys);
        }
      })
      .catch(() => {
        // Native module unavailable in non-dev-client preview environment;
        // Noise IK transport fails closed if connect() is attempted without native crypto.
      });
    return () => {
      active = false;
    };
  }, []);

  // Request notification permissions, fetch APNs/FCM device token, and register with the relay
  // via WaylodeCrypto.signRelayRequest once hardware device keys are initialized.
  // Also observe token rotation and retry transient network/5xx failures with bounded backoff.
  const registeredPushKeyRef = useRef<string | null>(null);
  useEffect(() => {
    const deviceId = deviceKeys?.device_id;
    if (!deviceId || deviceId === "mobile-pending") {
      return;
    }

    let active = true;
    let tokenSubRemove: (() => void) | undefined;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    const retryDelaysMs = [5_000, 15_000, 45_000];

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as PushNotificationsRuntime;
      let osPlatform: string | undefined;
      try {
        // eslint-disable-next-line @typescript-eslint/no-require-imports
        const rn = require("react-native") as { Platform?: { OS?: string } };
        osPlatform = rn.Platform?.OS;
      } catch {
        // Platform unavailable in non-RN test runtime
      }

      const isTransientFailure = (reason?: string): boolean => {
        if (!reason) return true;
        if (reason === "permission_denied" || reason === "unsupported_platform") return false;
        if (reason.startsWith("relay_http_4") && reason !== "relay_http_429") return false;
        return true;
      };

      const attemptRegistration = (
        attempt: number,
        tokenOverride?: { type?: string; data?: string },
      ) => {
        if (!active) return;
        const overrideValue =
          typeof tokenOverride?.data === "string" ? tokenOverride.data.trim() : "";
        if (
          overrideValue &&
          registeredPushKeyRef.current === `${relayWsBaseUrl}|${deviceId}|${overrideValue}`
        ) {
          return;
        }

        void registerDevicePushToken({
          notifications: Notifications,
          relayWsBaseUrl,
          deviceId,
          crypto: WaylodeCrypto,
          osPlatform,
          tokenOverride,
        })
          .then((res) => {
            if (!active) return;
            if (res.registered && res.token) {
              registeredPushKeyRef.current = `${relayWsBaseUrl}|${deviceId}|${res.token}`;
              return;
            }
            if (isTransientFailure(res.reason) && attempt < retryDelaysMs.length) {
              const delay = retryDelaysMs[attempt]!;
              retryTimer = setTimeout(() => {
                retryTimer = null;
                attemptRegistration(attempt + 1, tokenOverride);
              }, delay);
            }
          })
          .catch(() => {
            if (!active || attempt >= retryDelaysMs.length) return;
            const delay = retryDelaysMs[attempt]!;
            retryTimer = setTimeout(() => {
              retryTimer = null;
              attemptRegistration(attempt + 1, tokenOverride);
            }, delay);
          });
      };

      attemptRegistration(0);

      const tokenSub = Notifications.addPushTokenListener?.((nextToken) => {
        if (!active) return;
        if (retryTimer !== null) {
          clearTimeout(retryTimer);
          retryTimer = null;
        }
        attemptRegistration(0, nextToken);
      });
      tokenSubRemove = () => tokenSub?.remove();
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      active = false;
      if (retryTimer !== null) {
        clearTimeout(retryTimer);
      }
      tokenSubRemove?.();
    };
  }, [deviceKeys?.device_id, relayWsBaseUrl]);

  // Keep deduplication state in refs so cold-launch responses are not replayed
  // when `client` is replaced after device-key initialization.
  const handledResponseKeysRef = useRef<Set<string>>(new Set());
  const handledDenyUrlsRef = useRef<Set<string>>(new Set());

  // Register lock-screen notification categories (Opus M1: Deny & Deny+Stop ONLY — NEVER Approve),
  // handle warm & cold notification taps (deep link + inbox snapshot sync), and route
  // foreground-assisted iOS & Android Deny actions to biometric P-256 signing.
  useEffect(() => {
    assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
    let subRemove: (() => void) | undefined;
    let linkingRemove: (() => void) | undefined;
    let active = true;

    const navigateToPath = (targetPath: string) => {
      try {
        // eslint-disable-next-line @typescript-eslint/no-require-imports
        const expoRouter = require("expo-router") as {
          router?: { push?: (href: string) => void };
        };
        expoRouter.router?.push?.(targetPath);
      } catch {
        // expo-router unavailable outside app runtime
      }
    };

    const actionTarget = {
      requestInboxSnapshot: () => client.requestInboxSnapshot(),
      submitApprovalDecision: (signed: Parameters<typeof client.submitApprovalDecision>[0]) =>
        client.submitApprovalDecision(signed),
      getOpenTickets: () => client.getState().openTickets,
    };

    const processNotificationResponse = (
      response: NotificationResponseLike | null | undefined,
      defaultActionId?: string,
      clearLastResponse?: () => Promise<void> | undefined,
    ) => {
      if (!active || !response) return;
      const key = `${response.notification.request.identifier ?? ""}:${response.actionIdentifier}`;
      if (handledResponseKeysRef.current.has(key)) return;
      handledResponseKeysRef.current.add(key);

      void handleApprovalNotificationResponse({
        response,
        defaultActionId,
        target: actionTarget,
        crypto: WaylodeCrypto,
        navigate: navigateToPath,
      })
        .then(() => {
          void clearLastResponse?.()?.catch(() => {});
        })
        .catch(() => {
          // Biometric cancelled or native module unavailable: allow retry.
          handledResponseKeysRef.current.delete(key);
        });
    };

    const processDenyDeepLink = (url: string | null | undefined) => {
      if (!active || !url || handledDenyUrlsRef.current.has(url)) return;
      const parsed = parseAndroidDenyDeepLinkUrl(url);
      if (!parsed) return;
      handledDenyUrlsRef.current.add(url);

      void executeForegroundDenyAction({
        decision: parsed.decision,
        ticketId: parsed.ticketId,
        hostId: parsed.hostId,
        inputSha256: parsed.inputSha256,
        expiresAt: parsed.expiresAt,
        target: actionTarget,
        crypto: WaylodeCrypto,
        navigate: navigateToPath,
        // External deep links must match a synced open ticket; untrusted URL
        // parameters are never signed directly.
        requireOpenTicketMatch: true,
      }).catch(() => {
        // Biometric cancelled or native module unavailable: allow retry.
        handledDenyUrlsRef.current.delete(url);
      });
    };

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as ApprovalNotificationsModule &
        PushNotificationsRuntime;

      void registerApprovalNotificationPresentation(Notifications, NOTIFICATION_CATEGORIES);

      // Cold-launch tap / action handling
      void Notifications.getLastNotificationResponseAsync?.()
        .then((lastResponse) => {
          processNotificationResponse(
            lastResponse,
            Notifications.DEFAULT_ACTION_IDENTIFIER,
            () => Notifications.clearLastNotificationResponseAsync?.(),
          );
        })
        .catch(() => {});

      // Warm-launch tap / action handling
      const subscription = Notifications.addNotificationResponseReceivedListener?.((response) => {
        processNotificationResponse(response, Notifications.DEFAULT_ACTION_IDENTIFIER);
      });
      subRemove = () => subscription?.remove();
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    // Android foreground-assisted Deny intents routed from WaylodeNotificationActionReceiver
    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Linking = require("expo-linking") as {
        getInitialURL?: () => Promise<string | null>;
        addEventListener?: (
          type: "url",
          handler: (event: { url: string }) => void,
        ) => { remove: () => void };
      };
      void Linking.getInitialURL?.()
        .then((initialUrl) => {
          processDenyDeepLink(initialUrl);
        })
        .catch(() => {});
      const linkSub = Linking.addEventListener?.("url", (event) => {
        processDenyDeepLink(event.url);
      });
      linkingRemove = () => linkSub?.remove();
    } catch {
      // expo-linking unavailable outside native mobile runtime
    }

    return () => {
      active = false;
      subRemove?.();
      linkingRemove?.();
    };
  }, [client]);

  const value = useMemo<ControlPlaneContextValue>(
    () => ({
      state,
      deviceKeys,
      client,
      async launchNativeApprovalSheet(ticket: ApprovalTicket): Promise<NativeApprovalSheetOutcome> {
        const outcome = await WaylodeCrypto.presentApprovalSheet({
          host_id: ticket.host_id,
          ticket_id: ticket.ticket_id,
          tool_name: ticket.tool_name,
          tool_input_json:
            typeof ticket.tool_input === "string"
              ? ticket.tool_input
              : JSON.stringify(ticket.tool_input),
          cwd: ticket.cwd,
          expected_input_sha256: ticket.input_sha256,
          repo_label: ticket.repo_label ?? ticket.cwd,
          harness_label: ticket.harness,
          expires_at: ticket.expires_at,
        });
        if (outcome.status === "signed" && outcome.signed_decision) {
          client.submitApprovalDecision(outcome.signed_decision);
        }
        return outcome;
      },
      async launchNativeSteeringConfirmSheet(
        session: SessionSnapshot,
        preview: SteeringPreviewResp,
        text: string,
      ) {
        const sheet = await WaylodeCrypto.presentSteeringConfirmSheet({
          host_id: session.host_id ?? "local-host",
          session_key: preview.session_key,
          request_id: preview.request_id,
          expect_route: preview.expect_route,
          delivery_mode: preview.delivery_mode,
          text,
          repo_label: session.repo_label,
          harness_label: session.harness,
          warning: preview.warning,
        });
        if (sheet.status === "signed" && sheet.signed_confirm) {
          const receipt = await client.confirmSteering({
            request_id: preview.request_id,
            session_key: preview.session_key,
            expect_route: preview.expect_route,
            text,
            confirm_token: preview.confirm_token,
            signed: sheet.signed_confirm,
          });
          return { sheet, receipt };
        }
        return { sheet };
      },
      previewSteering: (req) => client.previewSteering(req),
      confirmSteering: (req) => client.confirmSteering(req),
      sendPtyInput: (sessionKey, dataB64, biometricAttestedAtMs) =>
        client.sendPtyInput(sessionKey, dataB64, biometricAttestedAtMs),
      revokeDevice: (deviceId) => client.revokeDevice(deviceId),
      dismissBanner: (bannerId) => client.dismissBanner(bannerId),
      resyncNow: () => client.requestInboxSnapshot(),
    }),
    [state, deviceKeys, client],
  );

  return <ControlPlaneContext.Provider value={value}>{children}</ControlPlaneContext.Provider>;
}

export function useControlPlane(): ControlPlaneContextValue {
  const ctx = useContext(ControlPlaneContext);
  if (!ctx) {
    throw new Error("useControlPlane must be used inside <ControlPlaneProvider>.");
  }
  return ctx;
}
