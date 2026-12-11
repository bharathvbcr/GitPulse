import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  WaylodeCrypto,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeSteeringSheetOutcome,
} from "@waylode/crypto";
import {
  ControlPlaneClient,
  type ConnectionState,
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

export const DEFAULT_BACKGROUND_SUSPEND_GRACE_MS = 5_000;

export interface NetworkFailoverState {
  readonly isConnected: boolean;
  readonly interfaceType?: string | null;
}

export function handleNetworkChangeFailover(params: {
  previous: NetworkFailoverState;
  next: NetworkFailoverState;
  hasPairedHost: boolean;
  currentConnection: ConnectionState;
  client: Pick<ControlPlaneClient, "connect" | "disconnect" | "requestInboxSnapshot">;
}): NetworkFailoverState {
  const { previous, next, hasPairedHost, currentConnection, client } = params;
  const ifaceChanged =
    Boolean(previous.interfaceType) &&
    Boolean(next.interfaceType) &&
    previous.interfaceType !== next.interfaceType;

  if (next.isConnected && hasPairedHost && currentConnection !== "revoked") {
    if (!previous.isConnected || ifaceChanged || currentConnection === "disconnected") {
      if (
        ifaceChanged &&
        (currentConnection === "connected" ||
          currentConnection === "connecting" ||
          currentConnection === "handshaking")
      ) {
        client.disconnect();
      }
      client.connect();
    } else if (currentConnection === "connected") {
      client.requestInboxSnapshot();
    }
  }
  return next;
}

export interface AppStateLifecycleController {
  handleAppStateChange: (nextState: string) => void;
  dispose: () => void;
}

export function createAppStateLifecycleHandler(params: {
  client: Pick<ControlPlaneClient, "getState" | "connect" | "disconnect" | "requestInboxSnapshot">;
  hasPairedHost: () => boolean;
  graceMs?: number;
  scheduleTimer?: (fn: () => void, ms: number) => ReturnType<typeof setTimeout>;
  clearTimer?: (id: ReturnType<typeof setTimeout>) => void;
}): AppStateLifecycleController {
  const graceMs = params.graceMs ?? DEFAULT_BACKGROUND_SUSPEND_GRACE_MS;
  const scheduleTimer = params.scheduleTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = params.clearTimer ?? ((id) => clearTimeout(id));
  let backgroundPauseTimer: ReturnType<typeof setTimeout> | null = null;
  let wasBackgroundPaused = false;

  const clearPendingTimer = () => {
    if (backgroundPauseTimer !== null) {
      clearTimer(backgroundPauseTimer);
      backgroundPauseTimer = null;
    }
  };

  return {
    handleAppStateChange(nextState: string) {
      if (nextState === "background") {
        clearPendingTimer();
        backgroundPauseTimer = scheduleTimer(() => {
          backgroundPauseTimer = null;
          wasBackgroundPaused = true;
          if (params.client.getState().connectionState !== "revoked") {
            params.client.disconnect();
          }
        }, graceMs);
      } else if (nextState === "active") {
        clearPendingTimer();
        const currentConn = params.client.getState().connectionState;
        if (currentConn === "revoked") {
          wasBackgroundPaused = false;
          return;
        }
        if (wasBackgroundPaused || (currentConn === "disconnected" && params.hasPairedHost())) {
          wasBackgroundPaused = false;
          params.client.connect();
        } else if (currentConn === "connected") {
          params.client.requestInboxSnapshot();
        }
      }
    },
    dispose() {
      clearPendingTimer();
    },
  };
}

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
  readonly reconnectNow: () => void;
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
    return () => {
      unsub();
      client.disconnect();
    };
  }, [client]);

  // Background battery discipline (5s grace suspend) + foreground reconnect & resync
  useEffect(() => {
    let removeListener: (() => void) | undefined;
    const lifecycle = createAppStateLifecycleHandler({
      client,
      hasPairedHost: () => Boolean(pairedHostRef.current),
      graceMs: DEFAULT_BACKGROUND_SUSPEND_GRACE_MS,
    });

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const rn = require("react-native") as {
        AppState?: {
          addEventListener: (
            event: "change",
            cb: (nextState: string) => void,
          ) => { remove: () => void };
        };
      };
      const sub = rn.AppState?.addEventListener("change", (nextState: string) => {
        lifecycle.handleAppStateChange(nextState);
      });
      removeListener = () => sub?.remove();
    } catch {
      // AppState unavailable in Node/Vitest environment
    }

    return () => {
      lifecycle.dispose();
      removeListener?.();
    };
  }, [client]);

  // Network reachability failover (Wi-Fi <-> cellular) via expo-network, optional NetInfo, and online/offline fallback
  useEffect(() => {
    let disposed = false;
    let netState: NetworkFailoverState = { isConnected: true, interfaceType: null };
    const cleanups: Array<() => void> = [];
    const dispatchFailover = (next: NetworkFailoverState) => {
      if (disposed) return;
      netState = handleNetworkChangeFailover({
        previous: netState,
        next,
        hasPairedHost: Boolean(pairedHostRef.current),
        currentConnection: client.getState().connectionState,
        client,
      });
    };

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const expoNetwork = require("expo-network") as {
        getNetworkStateAsync?: () => Promise<{
          isConnected?: boolean | null;
          type?: string | null;
        }>;
        addNetworkStateListener?: (
          cb: (state: { isConnected?: boolean | null; type?: string | null }) => void,
        ) => { remove: () => void };
      };
      if (typeof expoNetwork.getNetworkStateAsync === "function") {
        void expoNetwork
          .getNetworkStateAsync()
          .then((initial) => {
            if (disposed || !initial) return;
            netState = {
              isConnected: Boolean(initial.isConnected),
              interfaceType: initial.type ? String(initial.type) : null,
            };
          })
          .catch(() => {});
      }
      if (typeof expoNetwork.addNetworkStateListener === "function") {
        const sub = expoNetwork.addNetworkStateListener((s) =>
          dispatchFailover({
            isConnected: Boolean(s.isConnected),
            interfaceType: s.type ? String(s.type) : null,
          }),
        );
        cleanups.push(() => sub.remove());
      }
    } catch {
      // expo-network unavailable in Node/Vitest environment
    }

    try {
      // Optional NetInfo if installed in host native bundle
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const netInfo = require("@react-native-community/netinfo") as {
        addEventListener?: (
          cb: (state: { isConnected?: boolean | null; type?: string | null }) => void,
        ) => () => void;
      };
      if (typeof netInfo.addEventListener === "function") {
        cleanups.push(
          netInfo.addEventListener((s) =>
            dispatchFailover({
              isConnected: Boolean(s.isConnected),
              interfaceType: s.type ?? null,
            }),
          ),
        );
      }
    } catch {
      // Optional native NetInfo unavailable
    }

    const g = globalThis as unknown as {
      addEventListener?: (type: string, listener: () => void) => void;
      removeEventListener?: (type: string, listener: () => void) => void;
    };
    if (typeof g.addEventListener === "function") {
      const onOnline = () => dispatchFailover({ isConnected: true, interfaceType: "online" });
      const onOffline = () => dispatchFailover({ isConnected: false, interfaceType: "none" });
      g.addEventListener("online", onOnline);
      g.addEventListener("offline", onOffline);
      cleanups.push(() => {
        g.removeEventListener?.("online", onOnline);
        g.removeEventListener?.("offline", onOffline);
      });
    }

    return () => {
      disposed = true;
      for (const cleanup of cleanups) cleanup();
    };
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
        if (!ticketId || !hostId || !inputSha256) return;

        const decision = actionId === ACTION_DENY_AND_INTERRUPT_ID ? "deny_and_interrupt" : "deny";
        void WaylodeCrypto.signDenyWithoutApprove({
          host_id: hostId,
          ticket_id: ticketId,
          input_sha256: inputSha256,
          decision,
          expires_at: expiresAt,
        })
          .then((signed) => {
            client.submitApprovalDecision(signed);
          })
          .catch(() => {
            // Offline NotConnectedError already posts an offline alert banner; never queue/replay signatures.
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
      reconnectNow: () => {
        const conn = client.getState().connectionState;
        if (conn === "revoked") return;
        if (conn === "connected") {
          client.requestInboxSnapshot();
        } else {
          client.connect();
        }
      },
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
