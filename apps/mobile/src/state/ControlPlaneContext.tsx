import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Platform } from "react-native";
import { useRouter } from "expo-router";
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
  registerApprovalNotificationPresentation,
  registerExpoPushToken,
  subscribeApprovalNotificationTaps,
  type ApprovalNotificationsModule,
} from "../notifications/approvalPresentation";
import {
  assertNoLockScreenApproveActions,
  NOTIFICATION_CATEGORIES,
} from "../../plugins/with-nse";

export interface ControlPlaneContextValue {
  readonly state: ControlPlaneState;
  readonly deviceKeys: DevicePublicKeys | null;
  readonly pairedHost: PairedRelayHost | null;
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

  const router = useRouter();
  const [deviceKeys, setDeviceKeys] = useState<DevicePublicKeys | null>(null);
  const deviceIdRef = useRef("mobile-pending");
  const pairedHostRef = useRef<PairedRelayHost | null>(pairedHost);
  const hostEpochRef = useRef(0);
  const retryPushTokenRef = useRef<(() => Promise<string | null>) | null>(null);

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

  // Own the Noise IK tunnel lifecycle: connect once hardware device keys and a paired host
  // certificate are both ready, and disconnect cleanly on unmount or when dependencies change.
  useEffect(() => {
    if (!deviceKeys || !pairedHost?.remoteCertJson) {
      return;
    }
    client.connect();
    return () => {
      client.disconnect();
    };
  }, [client, deviceKeys, pairedHost]);

  // Retry any transiently failed Expo push-token upload when tunnel connectivity is restored.
  useEffect(() => {
    if (state.connectionState === "connected") {
      void retryPushTokenRef.current?.();
    }
  }, [state.connectionState]);

  // Register notification presentation (Opus M1: Deny / Deny & Stop ONLY — NEVER Approve),
  // route default taps to `/approvals/[ticketId]`, and recover cold-start taps via
  // `getLastNotificationResponseAsync`.
  useEffect(() => {
    assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
    let subRemove: (() => void) | undefined;

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as ApprovalNotificationsModule;

      void registerApprovalNotificationPresentation(Notifications, NOTIFICATION_CATEGORIES);

      subRemove = subscribeApprovalNotificationTaps({
        notifications: Notifications,
        onOpenTicket: (ticketId) => {
          router.push({
            pathname: "/approvals/[ticketId]",
            params: { ticketId },
          });
        },
      });
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      subRemove?.();
    };
  }, [router]);

  // Request notification permissions, obtain Expo push token, listen for refreshes, and upload
  // the token to the relay via signed `fetchJson` once hardware device keys are ready.
  useEffect(() => {
    if (!deviceKeys || !relayTransport.fetchJson) {
      return;
    }
    let cleanup: (() => void) | undefined;

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as ApprovalNotificationsModule;
      let projectId: string | undefined;
      try {
        // eslint-disable-next-line @typescript-eslint/no-require-imports
        const Constants = require("expo-constants") as {
          default?: {
            expoConfig?: { extra?: { eas?: { projectId?: string } } };
            easConfig?: { projectId?: string };
          };
          expoConfig?: { extra?: { eas?: { projectId?: string } } };
          easConfig?: { projectId?: string };
        };
        const resolved = Constants.default ?? Constants;
        projectId =
          resolved.easConfig?.projectId ?? resolved.expoConfig?.extra?.eas?.projectId;
      } catch {
        // expo-constants optional outside Expo runtime
      }

      const registration = registerExpoPushToken({
        notifications: Notifications,
        fetchJson: (method, path, body) => relayTransport.fetchJson!(method, path, body),
        platform: Platform.OS,
        projectId,
      });
      retryPushTokenRef.current = registration.retryPendingUpload;
      cleanup = registration.cleanup;
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      retryPushTokenRef.current = null;
      cleanup?.();
    };
  }, [deviceKeys, relayTransport]);

  const value = useMemo<ControlPlaneContextValue>(
    () => ({
      state,
      deviceKeys,
      pairedHost,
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
      resyncNow: () => {
        if (
          client.getState().connectionState === "disconnected" &&
          deviceKeys &&
          pairedHost?.remoteCertJson
        ) {
          client.connect();
        } else {
          client.requestInboxSnapshot();
        }
      },
    }),
    [state, deviceKeys, pairedHost, client],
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
