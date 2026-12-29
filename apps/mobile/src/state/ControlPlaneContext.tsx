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
import { AppState } from "react-native";
import {
  WaylodeCrypto,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeSteeringSheetOutcome,
} from "@waylode/crypto";
import {
  ControlPlaneClient,
  type ControlPlaneState,
  type MaviFileDiffResult,
  type MaviStartParams,
} from "../client/ControlPlaneClient";
import {
  assertSecureRelayUrl,
  createNoiseRelayTransport,
  type PairedRelayHost,
} from "../client/noiseRelayTransport";
import {
  type ApprovalTicket,
  type MaviThreadSummary,
  type MaviWireEntry,
  type SessionSnapshot,
  type SignedApprovalDecision,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
} from "../protocol/types";
import { bindConnectionToAppState } from "./appLifecycle";
import { PendingDenials } from "./pendingDenials";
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
  hostId: null,
  hostEpoch: 0,
  lastSeq: 0,
  resyncing: false,
  sessions: [],
  openTickets: [],
  probeGaps: [],
  ptyGrants: {},
  ptyGrantSeenAtMs: {},
  pairedDevices: [],
  banners: [],
  undeliveredDecisions: [],
  maviChatEnabled: false,
  maviThreads: [],
  maviTranscripts: {},
  maviCursors: {},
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
  readonly listMaviThreads: () => Promise<MaviThreadSummary[]>;
  readonly startMaviThread: (params: MaviStartParams) => Promise<MaviThreadSummary>;
  readonly replayMaviEvents: (threadId: string, afterSeq?: number) => Promise<MaviWireEntry[]>;
  readonly sendMaviTurn: (
    threadId: string,
    text: string,
  ) => Promise<{ ok: boolean; seq?: number; error?: string }>;
  readonly interruptMaviTurn: (threadId: string) => Promise<{ ok: boolean; error?: string }>;
  readonly answerMaviPermission: (
    threadId: string,
    permissionRequestId: string,
    signedDecision: SignedApprovalDecision,
    message?: string,
  ) => Promise<{ ok: boolean; error?: string }>;
  readonly fetchMaviFileDiff: (threadId: string, path: string) => Promise<MaviFileDiffResult>;
}

const ControlPlaneContext = createContext<ControlPlaneContextValue | null>(null);

type MaviActions = Pick<
  ControlPlaneContextValue,
  | "listMaviThreads"
  | "startMaviThread"
  | "replayMaviEvents"
  | "sendMaviTurn"
  | "interruptMaviTurn"
  | "answerMaviPermission"
  | "fetchMaviFileDiff"
>;

function maviActions(client: ControlPlaneClient | null): MaviActions {
  return {
    listMaviThreads: () =>
      client ? client.listMaviThreads() : Promise.reject(new Error(UNCONFIGURED_ERROR)),
    startMaviThread: (params) =>
      client ? client.startMaviThread(params) : Promise.reject(new Error(UNCONFIGURED_ERROR)),
    replayMaviEvents: (threadId, afterSeq) =>
      client
        ? client.replayMaviEvents(threadId, afterSeq)
        : Promise.reject(new Error(UNCONFIGURED_ERROR)),
    sendMaviTurn: (threadId, text) =>
      client ? client.sendMaviTurn(threadId, text) : Promise.reject(new Error(UNCONFIGURED_ERROR)),
    interruptMaviTurn: (threadId) =>
      client
        ? client.interruptMaviTurn(threadId)
        : Promise.reject(new Error(UNCONFIGURED_ERROR)),
    answerMaviPermission: (threadId, permissionRequestId, signedDecision, message) =>
      client
        ? client.answerMaviPermission(threadId, permissionRequestId, signedDecision, message)
        : Promise.reject(new Error(UNCONFIGURED_ERROR)),
    fetchMaviFileDiff: (threadId, path) =>
      client
        ? client.fetchMaviFileDiff(threadId, path)
        : Promise.reject(new Error(UNCONFIGURED_ERROR)),
  };
}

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

  // The newest revocation list verified, whatever relay served it. A new relay
  // address must not make an older list acceptable again.
  const revocationMarkRef = useRef({ version: 0 });

  const relayTransport = useMemo(() => {
    if (!configuredRelayUrl) {
      return null;
    }
    return createNoiseRelayTransport({
      relayBaseUrl: configuredRelayUrl,
      getDeviceId: () => deviceIdRef.current,
      getPairedHost: () => pairedHostRef.current,
      getHostEpoch: () => hostEpochRef.current,
      revocationMark: revocationMarkRef.current,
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

  // Nothing connects before there is a paired host and a device key to prove who is calling.
  const pairedHostId = pairedHost?.hostId ?? null;
  const deviceId = deviceKeys?.device_id ?? null;
  useEffect(() => {
    if (!client || !pairedHostId || !deviceId) return;
    return bindConnectionToAppState(client, AppState);
  }, [client, pairedHostId, deviceId]);

  // Denials tapped on a notification wait here until the host's snapshot says
  // what they apply to.
  const [denials] = useState(() => new PendingDenials());
  const drainDenialsRef = useRef<() => void>(() => {});
  drainDenialsRef.current = () => {
    if (!client) return;
    void denials.drain(() => client.getState(), {
      sign: (request) => WaylodeCrypto.signDenyWithoutApprove(request),
      submit: (signed) => void client.submitApprovalDecision(signed),
      report: (ticketId, error) => client.reportUnsentDecision(ticketId, error),
      forget: (ticketId) => void WaylodeCrypto.forgetPendingDenial(ticketId).catch(() => {}),
    });
  };
  useEffect(() => {
    drainDenialsRef.current();
  }, [client, state.connectionState, state.resyncing]);

  // Android keeps a tapped denial itself, since the app may not be running.
  useEffect(() => {
    const collect = () => {
      WaylodeCrypto.listPendingDenials()
        .then((found) => {
          found.forEach((denial) => denials.add(denial));
          drainDenialsRef.current();
        })
        .catch(() => {
          // No native module in a preview build.
        });
    };
    collect();
    const subscription = AppState.addEventListener("change", (next) => {
      if (next === "active") collect();
    });
    return () => subscription.remove();
  }, [denials]);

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
        const ticketId = response.notification.request.content.data?.ticket_id;
        if (typeof ticketId !== "string") return;
        denials.add({
          ticket_id: ticketId,
          decision: actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny",
        });
        drainDenialsRef.current();
      });
      subRemove = () => subscription?.remove();
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      subRemove?.();
    };
  }, [denials]);

  // Kept apart from `state`: screens call these from effects, and an answer
  // changes the state, so functions renewed with it would ask again forever.
  const mavi = useMemo(() => maviActions(client), [client]);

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
        session: SessionSnapshot,
        preview: SteeringPreviewResp,
        text: string,
      ) {
        if (!client) {
          throw new Error(UNCONFIGURED_ERROR);
        }
        // The signature names the host, so a stand-in here is always refused there.
        const hostId = client.getState().hostId;
        if (!hostId) {
          throw new Error("The phone has not heard from the host yet, so there is nothing to sign for.");
        }
        const sheet = await WaylodeCrypto.presentSteeringConfirmSheet({
          host_id: hostId,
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
      ...mavi,
    }),
    [state, deviceKeys, configuredRelayUrl, configureRelayUrl, client, mavi],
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
