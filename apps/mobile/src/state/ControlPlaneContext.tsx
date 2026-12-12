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
  type AgentLifecycleAction,
  type DevicePublicKeys,
  type NativeApprovalSheetOutcome,
  type NativeLifecycleSheetOutcome,
  type NativeSteeringSheetOutcome,
  type NativeWorkspaceTxSheetOutcome,
  type NativeStopSheetOutcome,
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
import { createSecureRevocationVersionStore } from "../client/revocationStore";
import {
  enrollMobileDevice,
  type PairingStatus,
} from "../client/relayEnrollment";
import {
  derivePairingSafetyCode,
  type AgentLifecycleResp,
  type ApprovalTicket,
  type PairingEnrollmentRequest,
  type PairingEnrollmentResult,
  type PairingQrPayload,
  type SessionDiffReq,
  type SessionDiffResp,
  type SessionSnapshot,
  type SignedApprovalDecision,
  type SignedWorkspaceTxCommit,
  type SessionStopMode,
  type SessionStopReq,
  type SteeringConfirmReq,
  type SteeringConfirmResp,
  type SteeringPreviewReq,
  type SteeringPreviewResp,
  type WorkspaceInspectReq,
  type WorkspaceTxPlan,
  type WorkspaceTxPlanReq,
} from "../protocol/types";
import {
  registerApprovalNotificationPresentation,
  type ApprovalNotificationsModule,
} from "../notifications/approvalPresentation";
import { deriveWorktreeLabel, resolveTicketSession } from "./approvalSheetHelpers";
import {
  createSecurePairedHostStorage,
  type PairedHostStorage,
} from "./pairedHostStorage";

export { deriveWorktreeLabel, resolveTicketSession };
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

export type { PairingStatus };
export type AppStateStatusLike = "active" | "background" | "inactive" | "unknown" | "extension";

export interface AppStateListenerModule {
  readonly currentState?: AppStateStatusLike;
  addEventListener(
    type: "change",
    listener: (nextAppState: AppStateStatusLike) => void,
  ): { remove: () => void } | (() => void);
}

export interface NetworkConnectivitySnapshot {
  readonly isConnected: boolean | null;
  readonly isInternetReachable?: boolean | null;
  readonly type?: string;
}

export type NetworkConnectivityListener = (
  onChange: (snapshot: NetworkConnectivitySnapshot) => void,
) => () => void;

function resolveDefaultAppStateModule(): AppStateListenerModule | null {
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const rn = require("react-native") as { AppState?: AppStateListenerModule };
    if (rn?.AppState && typeof rn.AppState.addEventListener === "function") {
      return rn.AppState;
    }
  } catch {
    // react-native AppState unavailable outside native mobile runtime
  }
  return null;
}

function resolveDefaultNetworkListener(): NetworkConnectivityListener | null {
  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const netInfo = require("@react-native-community/netinfo") as {
      addEventListener?: (
        cb: (state: {
          isConnected: boolean | null;
          isInternetReachable?: boolean | null;
          type?: string;
        }) => void,
      ) => () => void;
    };
    if (typeof netInfo?.addEventListener === "function") {
      return (onChange) =>
        netInfo.addEventListener!((state) => {
          onChange({
            isConnected: state.isConnected,
            isInternetReachable: state.isInternetReachable,
            type: state.type,
          });
        });
    }
  } catch {
    // @react-native-community/netinfo not installed; fall back to expo-network
  }

  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const expoNetwork = require("expo-network") as {
      addNetworkStateListener?: (
        cb: (state: {
          isConnected?: boolean;
          isInternetReachable?: boolean;
          type?: string;
        }) => void,
      ) => { remove: () => void };
    };
    if (typeof expoNetwork?.addNetworkStateListener === "function") {
      return (onChange) => {
        const sub = expoNetwork.addNetworkStateListener!((state) => {
          onChange({
            isConnected: state.isConnected ?? null,
            isInternetReachable: state.isInternetReachable ?? null,
            type: state.type,
          });
        });
        return () => sub.remove();
      };
    }
  } catch {
    // expo-network unavailable outside native mobile runtime
  }

  return null;
}

/**
 * Subscribes a `ControlPlaneClient` to React Native `AppState` foreground resumes
 * and network interface transitions so stale sockets recover promptly without ever
 * reconnecting revoked devices.
 */
export function attachControlPlaneLifecycleListeners(params: {
  readonly client: Pick<ControlPlaneClient, "getState" | "probeLiveness">;
  readonly appStateModule?: AppStateListenerModule | null;
  readonly networkListener?: NetworkConnectivityListener | null;
  readonly canConnect?: () => boolean;
}): () => void {
  const { client } = params;
  const canConnect = params.canConnect ?? (() => true);
  const appState =
    params.appStateModule !== undefined ? params.appStateModule : resolveDefaultAppStateModule();
  const networkListener =
    params.networkListener !== undefined
      ? params.networkListener
      : resolveDefaultNetworkListener();

  const cleanups: Array<() => void> = [];

  if (appState && typeof appState.addEventListener === "function") {
    let lastAppState: AppStateStatusLike = appState.currentState ?? "active";
    const sub = appState.addEventListener("change", (nextState) => {
      const wasBackgrounded = lastAppState !== "active";
      lastAppState = nextState;
      if (!wasBackgrounded || nextState !== "active") {
        return;
      }
      if (client.getState().connectionState === "revoked" || !canConnect()) {
        return;
      }
      client.probeLiveness({ forceReconnect: false });
    });
    cleanups.push(() => {
      if (typeof sub === "function") {
        sub();
      } else {
        sub?.remove();
      }
    });
  }

  if (networkListener) {
    let lastSnapshot: NetworkConnectivitySnapshot | null = null;
    const unsubNet = networkListener((snapshot) => {
      const prev = lastSnapshot;
      lastSnapshot = snapshot;
      if (client.getState().connectionState === "revoked" || !canConnect()) {
        return;
      }
      if (snapshot.isConnected === false || snapshot.isInternetReachable === false) {
        return;
      }
      const cameBackOnline =
        prev !== null &&
        (prev.isConnected === false || prev.isInternetReachable === false);
      const interfaceChanged =
        prev !== null &&
        prev.type !== undefined &&
        snapshot.type !== undefined &&
        prev.type !== snapshot.type;
      client.probeLiveness({ forceReconnect: cameBackOnline || interfaceChanged });
    });
    cleanups.push(unsubNet);
  }

  return () => {
    for (const cleanup of cleanups) {
      cleanup();
    }
  };
}

export interface ControlPlaneContextValue {
  readonly state: ControlPlaneState;
  readonly deviceKeys: DevicePublicKeys | null;
  readonly pairedHost: PairedRelayHost | null;
  readonly pairingStatus: PairingStatus;
  readonly client: ControlPlaneClient;
  readonly pairHost: (
    payload: PairingQrPayload,
    options?: { deviceName?: string },
  ) => Promise<PairedRelayHost>;
  readonly cancelPairing: () => void;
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
  readonly launchNativeStopConfirmSheet: (
    session: SessionSnapshot,
    mode: SessionStopMode,
  ) => Promise<{ sheet: NativeStopSheetOutcome }>;
  readonly requestSessionStop: (req: SessionStopReq) => void;
  readonly previewSteering: (req: SteeringPreviewReq) => Promise<SteeringPreviewResp>;
  readonly confirmSteering: (req: SteeringConfirmReq) => Promise<SteeringConfirmResp>;
  readonly subscribePtySession: (sessionKey: string, maxSnapshotBytes?: number) => void;
  readonly unlockPtySession: (sessionKey: string, stepUp: SignedApprovalDecision) => void;
  readonly requestSessionDiff: (req: SessionDiffReq) => Promise<SessionDiffResp>;
  readonly launchNativeLifecycleSheet: (
    session: SessionSnapshot,
    action: AgentLifecycleAction,
  ) => Promise<{
    sheet: NativeLifecycleSheetOutcome;
    resp?: AgentLifecycleResp;
  }>;
  readonly sendPtyInput: (
    sessionKey: string,
    dataB64: string,
    biometricAttestedAtMs: number | null,
  ) => void;
  readonly sendPtyResize: (
    sessionKey: string,
    cols: number,
    rows: number,
    biometricAttestedAtMs: number | null,
  ) => boolean;
  readonly revokeDevice: (deviceId: string) => Promise<void>;
  readonly submitPairingEnrollment: (
    req: PairingEnrollmentRequest,
  ) => Promise<PairingEnrollmentResult>;
  readonly dismissBanner: (bannerId: string) => void;
  readonly resyncNow: () => void;
  readonly requestWorkspaceInspection: (req: WorkspaceInspectReq) => void;
  readonly requestWorkspaceTxPlan: (req: WorkspaceTxPlanReq) => void;
  readonly commitWorkspaceTx: (commit: SignedWorkspaceTxCommit) => void;
  readonly launchNativeWorkspaceTxSheet: (
    session: SessionSnapshot,
    plan: WorkspaceTxPlan,
  ) => Promise<NativeWorkspaceTxSheetOutcome>;
}

/**
 * Resolves the authoritative `host_id` for steering signatures from the session snapshot
 * or the verified paired host certificate metadata. Fails closed if neither is available;
 * never falls back to a hardcoded placeholder host identifier.
 */
export function resolveVerifiedHostId(
  session: Pick<SessionSnapshot, "host_id">,
  pairedHost: Pick<PairedRelayHost, "hostId"> | null,
): string {
  const sessionHost = session.host_id?.trim();
  if (sessionHost) {
    return sessionHost;
  }
  const pairedHostId = pairedHost?.hostId?.trim();
  if (pairedHostId) {
    return pairedHostId;
  }
  throw new Error(
    "Fail-closed: Cannot sign steering payload without a verified host_id from the session or paired host.",
  );
}

const ControlPlaneContext = createContext<ControlPlaneContextValue | null>(null);

export function ControlPlaneProvider({
  relayWsBaseUrl = "wss://relay.gitpulse.dev/v1/tunnel/ws",
  pairedHost: initialPairedHostProp,
  pairedHostStorage,
  appStateModule,
  networkListener,
  children,
}: {
  relayWsBaseUrl?: string;
  pairedHost?: PairedRelayHost | null;
  pairedHostStorage?: PairedHostStorage;
  appStateModule?: AppStateListenerModule | null;
  networkListener?: NetworkConnectivityListener | null;
  children: ReactNode;
}) {
  assertSecureRelayUrl(relayWsBaseUrl);

  const storage = useMemo<PairedHostStorage>(
    () => pairedHostStorage ?? createSecurePairedHostStorage(),
    [pairedHostStorage],
  );

  const [deviceKeys, setDeviceKeys] = useState<DevicePublicKeys | null>(null);
  const [pairedHostState, setPairedHostState] = useState<PairedRelayHost | null>(
    initialPairedHostProp ?? null,
  );
  const [pairedHostLoaded, setPairedHostLoaded] = useState<boolean>(
    initialPairedHostProp !== undefined,
  );
  const [pairingStatus, setPairingStatus] = useState<PairingStatus>({ step: "idle" });

  const deviceIdRef = useRef("mobile-pending");
  const pairedHostRef = useRef<PairedRelayHost | null>(pairedHostState);
  const hostEpochRef = useRef(0);
  const pairingAbortRef = useRef<AbortController | null>(null);

  pairedHostRef.current = pairedHostState;

  // Sync controlled prop updates when tests or callers explicitly supply pairedHost.
  useEffect(() => {
    if (initialPairedHostProp !== undefined) {
      setPairedHostState(initialPairedHostProp);
      setPairedHostLoaded(true);
    }
  }, [initialPairedHostProp]);

  // Restore persisted PairedRelayHost from OS-backed secure storage on startup.
  useEffect(() => {
    if (initialPairedHostProp !== undefined) {
      return;
    }
    let active = true;
    storage
      .load()
      .then((loaded) => {
        if (active) {
          setPairedHostState(loaded);
          setPairedHostLoaded(true);
        }
      })
      .catch(() => {
        if (active) {
          setPairedHostLoaded(true);
        }
      });
    return () => {
      active = false;
    };
  }, [initialPairedHostProp, storage]);

  const activeRelayWsUrl = pairedHostState?.relayUrl ?? relayWsBaseUrl;
  assertSecureRelayUrl(activeRelayWsUrl);

  const revocationVersionStore = useMemo(() => createSecureRevocationVersionStore(), []);

  const accountKey =
    pairedHostState?.accountId ??
    (pairedHostState ? `host:${pairedHostState.hostId}` : undefined);

  const relayTransport = useMemo(
    () =>
      createNoiseRelayTransport({
        relayBaseUrl: activeRelayWsUrl,
        getDeviceId: () => deviceIdRef.current,
        getPairedHost: () => pairedHostRef.current,
        getHostEpoch: () => hostEpochRef.current,
        getAccountKey: () =>
          pairedHostRef.current?.accountId ??
          (pairedHostRef.current ? `host:${pairedHostRef.current.hostId}` : `device:${deviceIdRef.current}`),
        revocationVersionStore,
      }),
    [activeRelayWsUrl, revocationVersionStore],
  );

  const client = useMemo(
    () =>
      new ControlPlaneClient({
        relayWsBaseUrl: activeRelayWsUrl,
        deviceId: deviceKeys?.device_id ?? "mobile-pending",
        accountKey,
        transport: relayTransport,
        revocationVersionStore,
      }),
    [activeRelayWsUrl, deviceKeys?.device_id, accountKey, relayTransport, revocationVersionStore],
  );

  const [state, setState] = useState<ControlPlaneState>(() => client.getState());

  useEffect(() => {
    const initial = client.getState();
    hostEpochRef.current = initial.hostEpoch;
    setState(initial);
    const unsub = client.subscribe((next) => {
      hostEpochRef.current = next.hostEpoch;
      setState(next);
    });
    return () => {
      unsub();
      client.disconnect();
    };
  }, [client]);

  useEffect(() => {
    return attachControlPlaneLifecycleListeners({
      client,
      appStateModule,
      networkListener,
      canConnect: () => pairedHostRef.current !== null,
    });
  }, [client, appStateModule, networkListener]);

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

  // Automatically connect once both hardware deviceKeys and persisted pairedHost are ready;
  // cleanly disconnect on unpair, host switch, or unmount.
  useEffect(() => {
    if (!deviceKeys || !pairedHostLoaded || !pairedHostState) {
      return;
    }
    client.connect();
    return () => {
      client.disconnect();
    };
  }, [client, deviceKeys, pairedHostLoaded, pairedHostState]);

  // Reflect tunnel connection completion in pairingStatus.
  useEffect(() => {
    if (state.connectionState === "connected") {
      setPairingStatus((prev) =>
        prev.step === "connecting" ? { ...prev, step: "connected" } : prev,
      );
    }
  }, [state.connectionState]);

  const cancelPairing = useCallback(() => {
    pairingAbortRef.current?.abort();
    pairingAbortRef.current = null;
    setPairingStatus({ step: "idle" });
  }, []);

  const pairHost = useCallback(
    async (
      payload: PairingQrPayload,
      options?: { deviceName?: string },
    ): Promise<PairedRelayHost> => {
      if (!deviceKeys) {
        const msg = "Hardware device keys are still initializing. Try again in a moment.";
        setPairingStatus({ step: "error", hostId: payload.host_id, relayUrl: payload.relay_url, error: msg });
        throw new Error(msg);
      }

      const safetyCode = derivePairingSafetyCode(payload.host_id, payload.host_x25519_pub_b64);
      if (payload.safety_code !== safetyCode) {
        const msg = `Safety code mismatch for host ${payload.host_id}.`;
        setPairingStatus({
          step: "error",
          hostId: payload.host_id,
          hostLabel: payload.host_label,
          relayUrl: payload.relay_url,
          safetyCode,
          error: msg,
        });
        throw new Error(msg);
      }

      pairingAbortRef.current?.abort();
      const abortController = new AbortController();
      pairingAbortRef.current = abortController;

      const enrollmentTransport =
        payload.relay_url === activeRelayWsUrl
          ? relayTransport
          : createNoiseRelayTransport({
              relayBaseUrl: payload.relay_url,
              getDeviceId: () => deviceIdRef.current,
              getPairedHost: () => pairedHostRef.current,
              getHostEpoch: () => hostEpochRef.current,
              revocationVersionStore,
            });

      if (!enrollmentTransport.fetchJson) {
        throw new Error("Relay HTTP transport is unavailable.");
      }

      setPairingStatus({
        step: "registering",
        hostId: payload.host_id,
        hostLabel: payload.host_label,
        relayUrl: payload.relay_url,
        safetyCode,
      });

      try {
        const enrolledHost = await enrollMobileDevice({
          payload,
          deviceKeys,
          fetchJson: enrollmentTransport.fetchJson,
          deviceName: options?.deviceName,
          signal: abortController.signal,
          onStep: (step) => {
            setPairingStatus({
              step,
              hostId: payload.host_id,
              hostLabel: payload.host_label,
              relayUrl: payload.relay_url,
              safetyCode,
            });
          },
        });

        setPairingStatus({
          step: "connecting",
          hostId: enrolledHost.hostId,
          hostLabel: enrolledHost.hostLabel,
          relayUrl: enrolledHost.relayUrl,
          safetyCode,
        });

        await storage.save(enrolledHost);
        pairedHostRef.current = enrolledHost;
        setPairedHostState(enrolledHost);
        setPairedHostLoaded(true);
        return enrolledHost;
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        if (abortController.signal.aborted) {
          setPairingStatus({ step: "idle" });
        } else {
          setPairingStatus({
            step: "error",
            hostId: payload.host_id,
            hostLabel: payload.host_label,
            relayUrl: payload.relay_url,
            safetyCode,
            error: message,
          });
        }
        throw err;
      } finally {
        if (pairingAbortRef.current === abortController) {
          pairingAbortRef.current = null;
        }
      }
    },
    [activeRelayWsUrl, deviceKeys, relayTransport, revocationVersionStore, storage],
  );

  const unpairHost = useCallback(async () => {
    pairingAbortRef.current?.abort();
    pairingAbortRef.current = null;
    client.disconnect();
    await storage.clear();
    pairedHostRef.current = null;
    setPairedHostState(null);
    setPairingStatus({ step: "idle" });
  }, [client, storage]);

  // Persist paired host's Ed25519 public key for local NSE / FCM preview verification.
  useEffect(() => {
    if (!pairedHostState?.remoteCertJson) return;
    try {
      const cert = JSON.parse(pairedHostState.remoteCertJson) as { ed25519_pub_b64?: unknown };
      if (typeof cert.ed25519_pub_b64 === "string" && cert.ed25519_pub_b64.trim().length > 0) {
        void WaylodeCrypto.pinHostEd25519PubKey(
          pairedHostState.hostId,
          cert.ed25519_pub_b64.trim(),
        ).catch(() => {});
      }
    } catch {
      // Ignore malformed cert JSON; Noise IK transport will fail closed on connect.
    }
  }, [pairedHostState?.hostId, pairedHostState?.remoteCertJson]);

  // Request notification permissions, retrieve native APNs/FCM token, and register with relay
  // using Ed25519 headers from WaylodeCrypto.signRelayRequest once device keys are ready.
  useEffect(() => {
    if (!deviceKeys) return;
    let active = true;
    let registrationGen = 0;
    let tokenSubRemove: (() => void) | undefined;

    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      const Notifications = require("expo-notifications") as PushNotificationsPermissionsModule;

      const initialGen = ++registrationGen;
      void registerDevicePushToken({
        notifications: Notifications,
        relayWsBaseUrl: activeRelayWsUrl,
        shouldCommit: () => active && registrationGen === initialGen,
      }).catch(() => {});

      const tokenSub = Notifications.addPushTokenListener?.((refreshed) => {
        const token = typeof refreshed?.data === "string" ? refreshed.data.trim() : "";
        if (!token) return;
        const refreshGen = ++registrationGen;
        if (!active || registrationGen !== refreshGen) return;
        void submitDevicePushTokenToRelay({
          relayWsBaseUrl: activeRelayWsUrl,
          platform: normalizePushPlatform(String(refreshed.type ?? "")),
          token,
        }).catch(() => {});
      });
      tokenSubRemove = () => tokenSub?.remove();
    } catch {
      // expo-notifications unavailable outside native mobile runtime
    }

    return () => {
      active = false;
      registrationGen += 1;
      tokenSubRemove?.();
    };
  }, [deviceKeys, activeRelayWsUrl]);

  // Drain queued Android pending denials once the encrypted tunnel connects.
  useEffect(() => {
    if (state.connectionState !== "connected") return;
    void drainPendingDenials({ client }).catch(() => {});
  }, [client, state.connectionState]);

  // Register lock-screen notification categories (Opus M1: Deny & Deny+Stop ONLY — NEVER Approve),
  // handle warm & cold notification tap deep-linking to /approvals/[ticketId], and drain Android
  // `gitpulse_pending_denials` on launch and foreground resume.
  // expo-notifications 58 presents a foreground notification (banner, list, sound) with no
  // handler at all, so an approval is not dropped on iOS. The handler installed below
  // exists for ordering only: it holds that presentation until the categories are
  // registered, so the alert never shows before its Deny actions exist.
  useEffect(() => {
    assertNoLockScreenApproveActions(NOTIFICATION_CATEGORIES);
    let subRemove: (() => void) | undefined;
    let appStateRemove: (() => void) | undefined;
    const handledResponseKeys = new Set<string>();
    const inFlightDenials = new Set<string>();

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
        inFlightTicketIds: inFlightDenials,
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
        }).catch(() => {});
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
      pairedHost: pairedHostState,
      pairingStatus,
      client,
      pairHost,
      cancelPairing,
      unpairHost,
      async launchNativeApprovalSheet(ticket: ApprovalTicket): Promise<NativeApprovalSheetOutcome> {
        const matchingSession = resolveTicketSession(state.sessions, ticket);
        const worktreeLabel = deriveWorktreeLabel(matchingSession);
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
          ...(worktreeLabel ? { worktree_label: worktreeLabel } : {}),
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
        const verifiedHostId = resolveVerifiedHostId(session, pairedHostRef.current);
        const sheet = await WaylodeCrypto.presentSteeringConfirmSheet({
          host_id: verifiedHostId,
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
      async launchNativeStopConfirmSheet(session: SessionSnapshot, mode: SessionStopMode) {
        const requestId = `stop-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
        const sheet = await WaylodeCrypto.presentStopConfirmSheet({
          host_id: resolveVerifiedHostId(session, pairedHostRef.current),
          session_key: session.session_key,
          request_id: requestId,
          mode,
          repo_label: session.repo_label,
          session_title: session.title,
          harness_label: session.harness,
        });
        if (sheet.status === "signed" && sheet.signed_stop) {
          client.requestSessionStop({
            request_id: requestId,
            session_key: session.session_key,
            mode,
            signed: sheet.signed_stop,
          });
        }
        return { sheet };
      },
      requestSessionStop: (req) => client.requestSessionStop(req),
      previewSteering: (req) => client.previewSteering(req),
      confirmSteering: (req) => client.confirmSteering(req),
      subscribePtySession: (sessionKey, maxSnapshotBytes) =>
        client.subscribePtySession(sessionKey, maxSnapshotBytes),
      unlockPtySession: (sessionKey, stepUp) => client.unlockPtySession(sessionKey, stepUp),
      requestSessionDiff: (req) => client.requestSessionDiff(req),
      async launchNativeLifecycleSheet(
        session: SessionSnapshot,
        action: AgentLifecycleAction,
      ) {
        const requestId = `life-${action}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
        const sheet = await WaylodeCrypto.presentLifecycleConfirmSheet({
          host_id: resolveVerifiedHostId(session, pairedHostRef.current),
          session_key: session.session_key,
          request_id: requestId,
          action,
          repo_label: session.repo_label,
          harness_label: session.harness,
          session_title: session.title,
        });
        if (sheet.status === "signed" && sheet.signed_lifecycle) {
          const resp = await client.sendAgentLifecycle({
            request_id: requestId,
            session_key: session.session_key,
            action,
            signed: sheet.signed_lifecycle,
          });
          return { sheet, resp };
        }
        return { sheet };
      },
      sendPtyInput: (sessionKey, dataB64, biometricAttestedAtMs) =>
        client.sendPtyInput(sessionKey, dataB64, biometricAttestedAtMs),
      sendPtyResize: (sessionKey, cols, rows, biometricAttestedAtMs) =>
        client.sendPtyResize(sessionKey, cols, rows, biometricAttestedAtMs),
      revokeDevice: (deviceId) => client.revokeDevice(deviceId),
      submitPairingEnrollment: (req) => client.submitPairingEnrollment(req),
      dismissBanner: (bannerId) => client.dismissBanner(bannerId),
      resyncNow: () => client.requestInboxSnapshot(),
      requestWorkspaceInspection: (req) => client.requestWorkspaceInspection(req),
      requestWorkspaceTxPlan: (req) => client.requestWorkspaceTxPlan(req),
      commitWorkspaceTx: (commit) => client.commitWorkspaceTx(commit),
      async launchNativeWorkspaceTxSheet(
        session: SessionSnapshot,
        plan: WorkspaceTxPlan,
      ): Promise<NativeWorkspaceTxSheetOutcome> {
        const outcome = await WaylodeCrypto.presentWorkspaceTxSheet({
          host_id: plan.host_id,
          tx_id: plan.tx_id,
          session_key: plan.session_key,
          recipe: plan.recipe,
          plan_sha256: plan.plan_sha256,
          repo_label: session.repo_label,
          step_summaries: plan.steps.map(
            (step) => `${step.step_index + 1}. ${step.label} (${step.command_preview})`,
          ),
          warnings: plan.warnings ?? [],
          expires_at: plan.expires_at,
        });
        if (outcome.status === "signed" && outcome.signed_commit) {
          client.commitWorkspaceTx(outcome.signed_commit);
        }
        return outcome;
      },
    }),
    [state, deviceKeys, pairedHostState, pairingStatus, client, pairHost, cancelPairing, unpairHost],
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
