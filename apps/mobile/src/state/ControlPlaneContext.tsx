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
  DEFAULT_NOTIFICATION_ACTION_ID,
  drainPendingDenials,
  handleApprovalNotificationResponse,
  type ApprovalRouterLike,
  type NotificationResponseLike,
} from "../notifications/notificationResponse";
import {
  normalizePushPlatform,
  registerDevicePushToken,
  submitDevicePushTokenToRelay,
  type PushNotificationsPermissionsModule,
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

  // Persist paired host's Ed25519 public key for local NSE / FCM preview verification.
  useEffect(() => {
    if (!pairedHost?.remoteCertJson) return;
    try {
      const cert = JSON.parse(pairedHost.remoteCertJson) as { ed25519_pub_b64?: unknown };
      if (typeof cert.ed25519_pub_b64 === "string" && cert.ed25519_pub_b64.trim().length > 0) {
        void WaylodeCrypto.pinHostEd25519PubKey(
          pairedHost.hostId,
          cert.ed25519_pub_b64.trim(),
        ).catch(() => {});
      }
    } catch {
      // Ignore malformed cert JSON; Noise IK transport will fail closed on connect.
    }
  }, [pairedHost?.hostId, pairedHost?.remoteCertJson]);

  const inFlightDenialsRef = useRef(new Set<string>());
  const deferredResponsesRef = useRef<Map<string, NotificationResponseLike>>(new Map());

  // Request notification permissions, retrieve native APNs/FCM token, and register with relay
  // using Ed25519 headers from WaylodeCrypto.signRelayRequest once device keys are ready.
  // Serializes initial registration and token refreshes so an older lookup cannot overwrite a newer token,
  // and retries transient relay/network failures with bounded exponential backoff.
  useEffect(() => {
    if (!deviceKeys) return;
    let active = true;
    let registrationGen = 0;
    let registrationChain: Promise<void> = Promise.resolve();
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    let tokenSubRemove: (() => void) | undefined;

    const enqueue = (task: () => Promise<void>) => {
      registrationChain = registrationChain.then(task, task);
    };

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as PushNotificationsPermissionsModule;

      const scheduleInitialRegistration = (attempt: number) => {
        const myGen = ++registrationGen;
        enqueue(async () => {
          if (!active || registrationGen !== myGen) return;
          try {
            const res = await registerDevicePushToken({
              notifications: Notifications,
              relayWsBaseUrl,
              shouldCommit: () => active && registrationGen === myGen,
            });
            if (!res.registered && res.reason === "relay_error" && active && registrationGen === myGen) {
              if (attempt < 3) {
                const delayMs = 2000 * 2 ** attempt;
                retryTimer = setTimeout(() => scheduleInitialRegistration(attempt + 1), delayMs);
              } else {
                console.warn("[Waylode] Push token registration failed after retries (relay_error).");
              }
            }
          } catch (err) {
            if (!active || registrationGen !== myGen) return;
            if (attempt < 3) {
              const delayMs = 2000 * 2 ** attempt;
              retryTimer = setTimeout(() => scheduleInitialRegistration(attempt + 1), delayMs);
            } else {
              console.warn("[Waylode] Push token registration failed after retries:", err);
            }
          }
        });
      };

      scheduleInitialRegistration(0);

      const tokenSub = Notifications.addPushTokenListener?.((refreshed) => {
        const token = typeof refreshed?.data === "string" ? refreshed.data.trim() : "";
        if (!token) return;
        if (retryTimer !== null) {
          clearTimeout(retryTimer);
          retryTimer = null;
        }
        const refreshGen = ++registrationGen;
        const platform = normalizePushPlatform(String(refreshed.type ?? ""));
        enqueue(async () => {
          if (!active || registrationGen !== refreshGen) return;
          try {
            const ok = await submitDevicePushTokenToRelay({
              relayWsBaseUrl,
              platform,
              token,
              shouldCommit: () => active && registrationGen === refreshGen,
            });
            if (!ok && active && registrationGen === refreshGen) {
              console.warn("[Waylode] Refreshed push token registration returned non-OK from relay.");
            }
          } catch (err) {
            if (active && registrationGen === refreshGen) {
              console.warn("[Waylode] Refreshed push token registration failed:", err);
            }
          }
        });
      });
      tokenSubRemove = () => tokenSub?.remove();
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      active = false;
      registrationGen += 1;
      if (retryTimer !== null) {
        clearTimeout(retryTimer);
      }
      tokenSubRemove?.();
    };
  }, [deviceKeys, relayWsBaseUrl]);

  // Drain queued Android pending denials and any deferred foreground notification denials
  // once the encrypted tunnel connects.
  useEffect(() => {
    if (state.connectionState !== "connected") return;
    void drainPendingDenials({
      client,
      inFlightTicketIds: inFlightDenialsRef.current,
    }).catch(() => {});

    if (deferredResponsesRef.current.size > 0) {
      const pending = Array.from(deferredResponsesRef.current.entries());
      for (const [key, deferredResponse] of pending) {
        void handleApprovalNotificationResponse({
          response: deferredResponse,
          client,
        })
          .then((outcome) => {
            if (outcome !== "deferred") {
              deferredResponsesRef.current.delete(key);
            }
          })
          .catch(() => {});
      }
    }
  }, [client, state.connectionState, state.openTickets.length]);

  // Register lock-screen notification categories (Opus M1: Deny & Deny+Stop ONLY — NEVER Approve),
  // handle warm & cold notification tap deep-linking to /approvals/[ticketId], and drain Android
  // `gitpulse_pending_denials` on launch and foreground resume.
  useEffect(() => {
    assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
    let subRemove: (() => void) | undefined;
    let appStateRemove: (() => void) | undefined;
    const handledResponseKeys = new Set<string>();

    const resolveRouter = (): ApprovalRouterLike | null => {
      try {
        // eslint-disable-next-line @typescript-eslint/no-require-imports
        const expoRouter = require("expo-router") as { router?: ApprovalRouterLike };
        return expoRouter.router ?? null;
      } catch {
        return null;
      }
    };

    const runDrainPendingDenials = () => {
      void drainPendingDenials({
        client,
        inFlightTicketIds: inFlightDenialsRef.current,
      }).catch(() => {});
    };

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as ApprovalNotificationsModule & {
        DEFAULT_ACTION_IDENTIFIER?: string;
        getLastNotificationResponseAsync?: () => Promise<NotificationResponseLike | null>;
        addNotificationResponseReceivedListener?: (
          cb: (response: NotificationResponseLike) => void,
        ) => { remove: () => void };
      };

      void registerApprovalNotificationPresentation(Notifications, NOTIFICATION_CATEGORIES);

      const defaultActionId =
        Notifications.DEFAULT_ACTION_IDENTIFIER ?? DEFAULT_NOTIFICATION_ACTION_ID;

      const dispatchResponse = (response: NotificationResponseLike | null | undefined) => {
        if (!response) return;
        const responseKey = `${response.notification.request.identifier ?? ""}:${response.actionIdentifier}`;
        if (responseKey !== ":" && handledResponseKeys.has(responseKey)) {
          return;
        }
        handledResponseKeys.add(responseKey);
        void handleApprovalNotificationResponse({
          response,
          client,
          router: resolveRouter(),
          defaultActionIdentifier: defaultActionId,
        })
          .then((outcome) => {
            if (outcome === "deferred") {
              handledResponseKeys.delete(responseKey);
              deferredResponsesRef.current.set(responseKey, response);
            }
          })
          .catch(() => {
            handledResponseKeys.delete(responseKey);
          });
      };

      // Warm launch / background resume tap or lock-screen Deny response
      const subscription = Notifications.addNotificationResponseReceivedListener?.((response) => {
        dispatchResponse(response);
      });
      subRemove = () => subscription?.remove();

      // Cold launch notification tap / action
      void Notifications.getLastNotificationResponseAsync?.()
        .then((lastResponse) => {
          dispatchResponse(lastResponse);
        })
        .catch(() => {});
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    // Drain Android `gitpulse_pending_denials` on startup and whenever app returns to foreground.
    runDrainPendingDenials();
    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const rn = require("react-native") as {
        AppState?: {
          addEventListener?: (
            type: "change",
            listener: (nextState: string) => void,
          ) => { remove: () => void };
        };
      };
      const appStateSub = rn.AppState?.addEventListener?.("change", (nextState) => {
        if (nextState === "active") {
          runDrainPendingDenials();
        }
      });
      appStateRemove = () => appStateSub?.remove();
    } catch {
      // react-native AppState unavailable outside native runtime
    }

    return () => {
      subRemove?.();
      appStateRemove?.();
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
