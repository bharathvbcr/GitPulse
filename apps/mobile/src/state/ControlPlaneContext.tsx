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
import {
  handleApprovalNotificationResponse,
  PUSH_TOKEN_UPLOAD_PATH,
  registerApprovalNotificationPresentation,
  registerPushTokenWithRelay,
  type ApprovalNotificationsModule,
} from "../notifications/approvalPresentation";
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

  // Persist paired host Ed25519 public key and relay URL into native shared storage
  // so iOS NSE, Android FCM, and native background deny workers can operate without JS.
  useEffect(() => {
    if (!pairedHost?.hostId || !pairedHost.remoteCertJson) return;
    try {
      const parsedCert = JSON.parse(pairedHost.remoteCertJson) as { ed25519_pub_b64?: string };
      if (typeof parsedCert.ed25519_pub_b64 === "string" && parsedCert.ed25519_pub_b64.length > 0) {
        void WaylodeCrypto.pinHostConfig({
          host_id: pairedHost.hostId,
          ed25519_pub_b64: parsedCert.ed25519_pub_b64,
          relay_base_url: pairedHost.relayUrl ?? relayWsBaseUrl,
        }).catch(() => {});
      }
    } catch {
      // Ignore malformed certificate JSON until pairing completes
    }
  }, [pairedHost, relayWsBaseUrl]);

  // Register native APNs/FCM push token and subscribe to rotations once device keys are ready.
  useEffect(() => {
    if (!deviceKeys || deviceKeys.device_id === "mobile-pending" || !relayTransport.fetchJson) {
      return;
    }
    let active = true;
    let removeTokenListener: (() => void) | undefined;

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as ApprovalNotificationsModule;
      const fetchJson = relayTransport.fetchJson;
      void registerPushTokenWithRelay(Notifications, (payload) =>
        fetchJson("PUT", PUSH_TOKEN_UPLOAD_PATH, payload),
      )
        .then((result) => {
          if (active) {
            removeTokenListener = result.removeListener;
          } else {
            result.removeListener();
          }
        })
        .catch(() => {});
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      active = false;
      removeTokenListener?.();
    };
  }, [deviceKeys, relayTransport]);

  // Register lock-screen notification categories (Opus M1: Deny & Deny+Stop ONLY — NEVER Approve)
  // and handle both default notification taps (including cold-start via getLastNotificationResponseAsync)
  // and Deny / Deny & Stop quick actions.
  useEffect(() => {
    assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
    let subRemove: (() => void) | undefined;
    const handledResponseIds = new Set<string>();

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as ApprovalNotificationsModule;
      let navigateToApproval = (_ticketId: string) => {};
      try {
        // eslint-disable-next-line @typescript-eslint/no-require-imports
        const expoRouter = require("expo-router") as {
          router?: { push: (href: string) => void };
        };
        if (expoRouter.router?.push) {
          const push = expoRouter.router.push.bind(expoRouter.router);
          navigateToApproval = (ticketId: string) => {
            push(`/approvals/${encodeURIComponent(ticketId)}`);
          };
        }
      } catch {
        // expo-router unavailable outside Expo runtime
      }

      void registerApprovalNotificationPresentation(Notifications, NOTIFICATION_CATEGORIES);

      const responseDeps = {
        defaultActionIdentifier: Notifications.DEFAULT_ACTION_IDENTIFIER,
        navigateToApproval,
        signDenyWithoutApprove: (req: Parameters<typeof WaylodeCrypto.signDenyWithoutApprove>[0]) =>
          WaylodeCrypto.signDenyWithoutApprove(req),
        submitApprovalDecision: (signed: Parameters<ControlPlaneClient["submitApprovalDecision"]>[0]) =>
          client.submitApprovalDecision(signed),
        handledIds: handledResponseIds,
      };

      // Handle cold-start notification tap that launched the app.
      void Notifications.getLastNotificationResponseAsync?.()
        .then((lastResponse) => handleApprovalNotificationResponse(lastResponse, responseDeps))
        .catch(() => {});

      const subscription = Notifications.addNotificationResponseReceivedListener?.((response) => {
        void handleApprovalNotificationResponse(response, responseDeps).catch(() => {});
      });
      subRemove = () => subscription?.remove();
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      subRemove?.();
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
