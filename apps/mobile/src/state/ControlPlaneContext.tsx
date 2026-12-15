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
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  assertNoLockScreenApproveActions,
  NOTIFICATION_CATEGORIES,
} from "../../plugins/with-nse";

export interface ControlPlaneContextValue {
  readonly state: ControlPlaneState;
  readonly deviceKeys: DevicePublicKeys | null;
  readonly pairedHost: PairedRelayHost | null;
  readonly client: ControlPlaneClient;
  readonly completePairing: (host: PairedRelayHost) => Promise<void>;
  readonly unpairHost: () => Promise<void>;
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
  const [activePairedHost, setActivePairedHost] = useState<PairedRelayHost | null>(pairedHost);
  const deviceIdRef = useRef("mobile-pending");
  const pairedHostRef = useRef<PairedRelayHost | null>(pairedHost);
  const hostEpochRef = useRef(0);

  useEffect(() => {
    if (pairedHost) {
      pairedHostRef.current = pairedHost;
      setActivePairedHost(pairedHost);
    }
  }, [pairedHost]);

  // Hydrate persisted PairedRelayHost from native Keychain / Keystore on launch.
  useEffect(() => {
    if (pairedHost) {
      return;
    }
    let active = true;
    WaylodeCrypto.loadPairedHost()
      .then((persisted) => {
        if (active && persisted?.remoteCertJson) {
          pairedHostRef.current = persisted;
          setActivePairedHost(persisted);
        }
      })
      .catch(() => {
        // Native module unavailable in preview/non-dev-client environments; stay unpaired.
      });
    return () => {
      active = false;
    };
  }, [pairedHost]);

  pairedHostRef.current = activePairedHost;

  const effectiveRelayWsBaseUrl = activePairedHost?.relayUrl ?? relayWsBaseUrl;
  assertSecureRelayUrl(effectiveRelayWsBaseUrl);

  const relayTransport = useMemo(
    () =>
      createNoiseRelayTransport({
        relayBaseUrl: effectiveRelayWsBaseUrl,
        getDeviceId: () => deviceIdRef.current,
        getPairedHost: () => pairedHostRef.current,
        getHostEpoch: () => hostEpochRef.current,
      }),
    [effectiveRelayWsBaseUrl],
  );

  const client = useMemo(
    () =>
      new ControlPlaneClient({
        relayWsBaseUrl: effectiveRelayWsBaseUrl,
        deviceId: deviceKeys?.device_id ?? "mobile-pending",
        transport: relayTransport,
      }),
    [effectiveRelayWsBaseUrl, deviceKeys?.device_id, relayTransport],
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

  // Automatically open the Noise IK tunnel once both hardware deviceKeys and pairedHost are hydrated.
  useEffect(() => {
    if (deviceKeys && activePairedHost?.remoteCertJson) {
      client.connect();
    }
  }, [client, deviceKeys, activePairedHost]);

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

  // Register lock-screen notification categories (Opus M1: Deny & Deny+Stop ONLY — NEVER Approve)
  // expo-notifications 58 presents a foreground notification (banner, list, sound) with no
  // handler at all, so an approval is not dropped on iOS. The handler installed below
  // exists for ordering only: it holds that presentation until the categories are
  // registered, so the alert never shows before its Deny actions exist.
  useEffect(() => {
    assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
    let subRemove: (() => void) | undefined;

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as ApprovalNotificationsModule & {
        addNotificationResponseReceivedListener?: (
          cb: (response: {
            actionIdentifier: string;
            notification: { request: { content: { data?: Record<string, unknown> } } };
          }) => void,
        ) => { remove: () => void };
      };

      void registerApprovalNotificationPresentation(Notifications, NOTIFICATION_CATEGORIES);

      const subscription = Notifications.addNotificationResponseReceivedListener?.((response) => {
        const actionId = response.actionIdentifier;
        if (actionId !== ACTION_DENY_ID && actionId !== ACTION_DENY_AND_INTERRUPT_ID) {
          return;
        }
        const data = response.notification.request.content.data ?? {};
        const ticketId = typeof data.ticket_id === "string" ? data.ticket_id : "";
        const hostId = typeof data.host_id === "string" ? data.host_id : "";
        const inputSha256 = typeof data.input_sha256 === "string" ? data.input_sha256 : "";
        const expiresAt =
          typeof data.expires_at === "number"
            ? data.expires_at
            : Math.floor(Date.now() / 1000) + 300;
        if (!ticketId || !hostId || !inputSha256) return;

        const decision = actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny";
        void WaylodeCrypto.signDenyWithoutApprove({
          host_id: hostId,
          ticket_id: ticketId,
          input_sha256: inputSha256,
          decision,
          expires_at: expiresAt,
        }).then((signed) => {
          client.submitApprovalDecision(signed);
        });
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
      pairedHost: activePairedHost,
      client,
      async completePairing(host: PairedRelayHost): Promise<void> {
        if (host.relayUrl) {
          assertSecureRelayUrl(host.relayUrl);
        }
        await WaylodeCrypto.savePairedHost(host);
        pairedHostRef.current = host;
        setActivePairedHost(host);
        if (deviceIdRef.current && deviceIdRef.current !== "mobile-pending") {
          client.connect();
        }
      },
      async unpairHost(): Promise<void> {
        await WaylodeCrypto.clearPairedHost();
        pairedHostRef.current = null;
        setActivePairedHost(null);
        client.disconnect();
      },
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
    [state, deviceKeys, activePairedHost, client],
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
