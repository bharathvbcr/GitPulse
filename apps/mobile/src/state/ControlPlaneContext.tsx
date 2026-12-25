// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import {
  WaylodeCrypto,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeSteeringSheetOutcome,
} from "@waylode/crypto";
import {
  ControlPlaneClient,
  NotConnectedError,
  type ControlPlaneState,
} from "../client/ControlPlaneClient";
import {
  assertSecureRelayUrl,
  createNoiseRelayTransport,
  type PairedRelayHost,
} from "../client/noiseRelayTransport";
import {
  type ApprovalTicket,
  type MobileSessionSnapshot,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
} from "../protocol/types";
import {
  registerApprovalNotificationPresentation,
  type ApprovalNotificationsModule,
} from "../notifications/approvalPresentation";
import {
  ACTION_DENY_AND_INTERRUPT_ID,
  ACTION_DENY_ID,
  assertNoLockScreenApproveActions,
  NOTIFICATION_CATEGORIES,
} from "../../plugins/with-nse";

const UNCONFIGURED_STATE: ControlPlaneState = {
  connectionState: "disconnected",
  hostEpoch: 0,
  lastSeq: 0,
  resyncing: false,
  sessions: [],
  openTickets: [],
  probeGaps: [],
  ptyGrants: {},
  pairedDevices: [],
  banners: [],
};

const UNCONFIGURED_ERROR =
  "No self-hosted relay endpoint is configured. Supply an explicit wss:// relay URL before connecting.";

function normalizeConfiguredRelayUrl(rawUrl?: string | null): string | null {
  if (rawUrl == null) {
    return null;
  }
  const trimmed = rawUrl.trim();
  if (!trimmed) {
    return null;
  }
  assertSecureRelayUrl(trimmed);
  return trimmed;
}

export interface ControlPlaneContextValue {
  readonly state: ControlPlaneState;
  readonly deviceKeys: DevicePublicKeys | null;
  readonly relayWsBaseUrl: string | null;
  readonly isConfigured: boolean;
  readonly configureRelayUrl: (url: string | null) => void;
  readonly client: ControlPlaneClient | null;
  readonly launchNativeApprovalSheet: (
    ticket: ApprovalTicket,
  ) => Promise<NativeApprovalSheetOutcome>;
  readonly launchNativeSteeringConfirmSheet: (
    session: MobileSessionSnapshot,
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
  relayWsBaseUrl,
  pairedHost = null,
  children,
}: {
  relayWsBaseUrl?: string | null;
  pairedHost?: PairedRelayHost | null;
  children: ReactNode;
}) {
  const [configuredRelayUrl, setConfiguredRelayUrl] = useState<string | null>(() =>
    normalizeConfiguredRelayUrl(relayWsBaseUrl),
  );

  useEffect(() => {
    setConfiguredRelayUrl(normalizeConfiguredRelayUrl(relayWsBaseUrl));
  }, [relayWsBaseUrl]);

  const configureRelayUrl = useCallback((nextUrl: string | null) => {
    setConfiguredRelayUrl(normalizeConfiguredRelayUrl(nextUrl));
  }, []);

  const [deviceKeys, setDeviceKeys] = useState<DevicePublicKeys | null>(null);
  const deviceIdRef = useRef("mobile-pending");
  const pairedHostRef = useRef<PairedRelayHost | null>(pairedHost);
  const hostEpochRef = useRef(0);

  pairedHostRef.current = pairedHost;

  const relayTransport = useMemo(() => {
    if (!configuredRelayUrl) {
      return null;
    }
    return createNoiseRelayTransport({
      relayBaseUrl: configuredRelayUrl,
      getDeviceId: () => deviceIdRef.current,
      getPairedHost: () => pairedHostRef.current,
      getHostEpoch: () => hostEpochRef.current,
    });
  }, [configuredRelayUrl]);

  const client = useMemo(() => {
    if (!configuredRelayUrl || !relayTransport) {
      return null;
    }
    return new ControlPlaneClient({
      relayWsBaseUrl: configuredRelayUrl,
      deviceId: deviceKeys?.device_id ?? "mobile-pending",
      transport: relayTransport,
    });
  }, [configuredRelayUrl, deviceKeys?.device_id, relayTransport]);

  const [state, setState] = useState<ControlPlaneState>(
    () => client?.getState() ?? UNCONFIGURED_STATE,
  );

  useEffect(() => {
    if (!client) {
      hostEpochRef.current = 0;
      setState(UNCONFIGURED_STATE);
      return;
    }
    const initial = client.getState();
    hostEpochRef.current = initial.hostEpoch;
    setState(initial);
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
        if (!ticketId || !hostId || !inputSha256 || !client) return;

        const decision = actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny";
        void WaylodeCrypto.signDenyWithoutApprove({
          host_id: hostId,
          ticket_id: ticketId,
          input_sha256: inputSha256,
          decision,
          expires_at: expiresAt,
        }).then((signed) => {
          try {
            client.submitApprovalDecision(signed);
          } catch (e) {
            // The client already left a "Decision Not Sent" banner for the inbox.
            if (!(e instanceof NotConnectedError)) throw e;
          }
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
      relayWsBaseUrl: configuredRelayUrl,
      isConfigured: configuredRelayUrl !== null,
      configureRelayUrl,
      client,
      async launchNativeApprovalSheet(ticket: ApprovalTicket): Promise<NativeApprovalSheetOutcome> {
        if (!client) {
          throw new Error(UNCONFIGURED_ERROR);
        }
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
        session: MobileSessionSnapshot,
        preview: SteeringPreviewResp,
        text: string,
      ) {
        if (!client) {
          throw new Error(UNCONFIGURED_ERROR);
        }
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
      previewSteering: (req) =>
        client ? client.previewSteering(req) : Promise.reject(new Error(UNCONFIGURED_ERROR)),
      confirmSteering: (req) =>
        client ? client.confirmSteering(req) : Promise.reject(new Error(UNCONFIGURED_ERROR)),
      sendPtyInput: (sessionKey, dataB64, biometricAttestedAtMs) => {
        if (!client) {
          throw new Error(UNCONFIGURED_ERROR);
        }
        client.sendPtyInput(sessionKey, dataB64, biometricAttestedAtMs);
      },
      revokeDevice: (deviceId) =>
        client ? client.revokeDevice(deviceId) : Promise.reject(new Error(UNCONFIGURED_ERROR)),
      dismissBanner: (bannerId) => {
        client?.dismissBanner(bannerId);
      },
      resyncNow: () => {
        client?.requestInboxSnapshot();
      },
    }),
    [state, deviceKeys, configuredRelayUrl, configureRelayUrl, client],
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
