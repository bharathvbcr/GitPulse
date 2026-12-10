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
  type PinnedPairedHostRecord,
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
  type RelayFetchImpl,
} from "../client/noiseRelayTransport";
import {
  EnrolmentCancelledError,
  enrolMobileDevice,
  type EnrolmentCryptoFacade,
  type EnrolmentPhase,
} from "../client/relayEnrolment";
import {
  type ApprovalTicket,
  type PairingQrPayload,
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

export type PairingFlowPhase = "idle" | EnrolmentPhase | "error";

export interface PairingFlowState {
  readonly phase: PairingFlowPhase;
  readonly activeHostId: string | null;
  readonly error: string | null;
}

export type RelayHeaderStatus =
  | "UNPAIRED"
  | "CONNECTING"
  | "HANDSHAKING"
  | "CONNECTED"
  | "DISCONNECTED"
  | "REVOKED";

export const INITIAL_PAIRING_FLOW_STATE: PairingFlowState = {
  phase: "idle",
  activeHostId: null,
  error: null,
};

/** Converts a native Keychain/Keystore `PinnedPairedHostRecord` into a `PairedRelayHost`. */
export function toPairedRelayHost(record: PinnedPairedHostRecord): PairedRelayHost {
  assertSecureRelayUrl(record.relay_url);
  return {
    hostId: record.host_id,
    hostLabel: record.host_label,
    relayUrl: record.relay_url,
    remoteCertJson: record.remote_cert_json,
    deviceCertJson: record.device_cert_json,
  };
}

/** Returns true iff `ControlPlaneClient.connect()` should run automatically. */
export function shouldAutoConnect(params: {
  readonly deviceKeys: DevicePublicKeys | null;
  readonly pairedHost: PairedRelayHost | null;
  readonly connectionState: ConnectionState;
}): boolean {
  return (
    params.deviceKeys !== null &&
    params.pairedHost !== null &&
    params.connectionState !== "revoked"
  );
}

/** Derives the header status badge shown on `apps/mobile/app/index.tsx`. */
export function deriveRelayHeaderStatus(
  pairedHost: PairedRelayHost | null,
  connectionState: ConnectionState,
): RelayHeaderStatus {
  if (connectionState === "revoked") {
    return "REVOKED";
  }
  if (!pairedHost) {
    return "UNPAIRED";
  }
  switch (connectionState) {
    case "connecting":
      return "CONNECTING";
    case "handshaking":
      return "HANDSHAKING";
    case "connected":
      return "CONNECTED";
    case "disconnected":
    default:
      return "DISCONNECTED";
  }
}

/** Hydrates a paired host from native Keychain/Keystore storage (returns null if unpaired). */
export async function hydratePairedHostFromStorage(
  crypto: Pick<typeof WaylodeCrypto, "loadPairedHost"> = WaylodeCrypto,
): Promise<PairedRelayHost | null> {
  const record = await crypto.loadPairedHost();
  if (!record) return null;
  return toPairedRelayHost(record);
}

/**
 * Runs relay enrolment and pins the Account IdentityKey + PairedRelayHost into native
 * Keychain/Keystore storage, reporting live phase transitions.
 */
export async function completePairingAndPin(params: {
  readonly qr: PairingQrPayload;
  readonly deviceKeys: DevicePublicKeys;
  readonly confirmedSafetyCode: string;
  readonly signal?: AbortSignal;
  readonly onPhase?: (phase: EnrolmentPhase) => void;
  readonly crypto?: EnrolmentCryptoFacade & Pick<typeof WaylodeCrypto, "pinPairedHost">;
  readonly fetchImpl?: RelayFetchImpl;
  readonly pollIntervalMs?: number;
  readonly maxTimeoutMs?: number;
  readonly now?: () => number;
  readonly sleep?: (ms: number, signal?: AbortSignal) => Promise<void>;
}): Promise<PairedRelayHost> {
  const crypto = params.crypto ?? WaylodeCrypto;
  const bundle = await enrolMobileDevice({
    qr: params.qr,
    deviceKeys: params.deviceKeys,
    confirmedSafetyCode: params.confirmedSafetyCode,
    signal: params.signal,
    onProgress: params.onPhase,
    crypto,
    fetchImpl: params.fetchImpl,
    pollIntervalMs: params.pollIntervalMs,
    maxTimeoutMs: params.maxTimeoutMs,
    now: params.now,
    sleep: params.sleep,
  });

  params.onPhase?.("pinning_keys");
  const pinned = await crypto.pinPairedHost(bundle.pinParams);
  params.onPhase?.("connecting");
  return toPairedRelayHost(pinned);
}

/** Disconnects the control-plane client and deletes the pinned account key and host record. */
export async function unpairAndClearHost(
  client: Pick<ControlPlaneClient, "disconnect">,
  crypto: Pick<typeof WaylodeCrypto, "clearPairedHost"> = WaylodeCrypto,
): Promise<void> {
  client.disconnect();
  await crypto.clearPairedHost();
}

export interface ControlPlaneContextValue {
  readonly state: ControlPlaneState;
  readonly deviceKeys: DevicePublicKeys | null;
  readonly pairedHost: PairedRelayHost | null;
  readonly pairingStatus: PairingFlowState;
  readonly client: ControlPlaneClient;
  readonly confirmPairing: (
    qr: PairingQrPayload,
    confirmedSafetyCode: string,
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
  pairedHost: pairedHostProp = null,
  children,
}: {
  relayWsBaseUrl?: string;
  pairedHost?: PairedRelayHost | null;
  children: ReactNode;
}) {
  assertSecureRelayUrl(relayWsBaseUrl);

  const [deviceKeys, setDeviceKeys] = useState<DevicePublicKeys | null>(null);
  const [pairedHost, setPairedHost] = useState<PairedRelayHost | null>(pairedHostProp);
  const [pairingStatus, setPairingStatus] = useState<PairingFlowState>(INITIAL_PAIRING_FLOW_STATE);

  const deviceIdRef = useRef("mobile-pending");
  const pairedHostRef = useRef<PairedRelayHost | null>(pairedHost);
  const hostEpochRef = useRef(0);
  const enrolmentAbortRef = useRef<AbortController | null>(null);

  pairedHostRef.current = pairedHost;

  // Keep local state in sync when an explicit pairedHost prop is passed (e.g., tests/previews).
  useEffect(() => {
    if (pairedHostProp !== null) {
      setPairedHost(pairedHostProp);
    }
  }, [pairedHostProp]);

  const effectiveRelayWsBaseUrl = useMemo(() => {
    const candidate = pairedHost?.relayUrl ?? relayWsBaseUrl;
    assertSecureRelayUrl(candidate);
    return candidate;
  }, [pairedHost?.relayUrl, relayWsBaseUrl]);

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
    [effectiveRelayWsBaseUrl, deviceKeys?.device_id, pairedHost?.hostId, relayTransport],
  );

  const [state, setState] = useState<ControlPlaneState>(() => client.getState());

  useEffect(() => {
    setState(client.getState());
    hostEpochRef.current = client.getState().hostEpoch;
    const unsub = client.subscribe((next) => {
      hostEpochRef.current = next.hostEpoch;
      setState(next);
    });
    return unsub;
  }, [client]);

  // Initialize hardware P-256 + Keychain/Keystore identity public keys (NEVER private bytes)
  // and hydrate any previously pinned PairedRelayHost on mount.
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

    if (pairedHostProp === null) {
      hydratePairedHostFromStorage()
        .then((loaded) => {
          if (active && loaded) {
            pairedHostRef.current = loaded;
            setPairedHost(loaded);
          }
        })
        .catch(() => {
          // Native Keychain/Keystore unavailable or unpaired; stay unpaired.
        });
    }

    return () => {
      active = false;
    };
  }, [pairedHostProp]);

  // Auto-connect whenever both deviceKeys and pairedHost are present and device is not revoked.
  useEffect(() => {
    if (
      !shouldAutoConnect({
        deviceKeys,
        pairedHost,
        connectionState: state.connectionState,
      })
    ) {
      return;
    }

    client.connect();
    return () => {
      client.disconnect();
    };
  }, [client, deviceKeys, pairedHost]);

  // Mark pairing flow as "paired" once the tunnel transitions to connected.
  useEffect(() => {
    if (state.connectionState === "connected" && pairingStatus.phase === "connecting") {
      setPairingStatus({
        phase: "paired",
        activeHostId: pairedHost?.hostId ?? null,
        error: null,
      });
    }
  }, [state.connectionState, pairingStatus.phase, pairedHost?.hostId]);

  // On relay close 4003 / revocation_list_update: clear pinned account key and host record.
  useEffect(() => {
    if (state.connectionState !== "revoked" || pairedHost === null) {
      return;
    }
    enrolmentAbortRef.current?.abort();
    enrolmentAbortRef.current = null;
    pairedHostRef.current = null;
    setPairedHost(null);
    setPairingStatus(INITIAL_PAIRING_FLOW_STATE);
    void unpairAndClearHost(client).catch(() => {});
  }, [state.connectionState, pairedHost, client]);

  // Abort any in-flight enrolment on provider unmount.
  useEffect(() => {
    return () => {
      enrolmentAbortRef.current?.abort();
      enrolmentAbortRef.current = null;
    };
  }, []);

  const cancelPairing = useCallback(() => {
    enrolmentAbortRef.current?.abort();
    enrolmentAbortRef.current = null;
    setPairingStatus(INITIAL_PAIRING_FLOW_STATE);
  }, []);

  const confirmPairing = useCallback(
    async (qr: PairingQrPayload, confirmedSafetyCode: string): Promise<PairedRelayHost> => {
      if (!deviceKeys) {
        throw new Error(
          "Hardware device keys are not initialized yet. Wait a moment and try again.",
        );
      }
      if (pairedHostRef.current !== null) {
        throw new Error(
          "A desktop host is already paired. Unpair the existing host before pairing a new one.",
        );
      }

      enrolmentAbortRef.current?.abort();
      const controller = new AbortController();
      enrolmentAbortRef.current = controller;

      setPairingStatus({
        phase: "publishing_key",
        activeHostId: qr.host_id,
        error: null,
      });

      try {
        const nextHost = await completePairingAndPin({
          qr,
          deviceKeys,
          confirmedSafetyCode,
          signal: controller.signal,
          onPhase: (phase) => {
            setPairingStatus({
              phase,
              activeHostId: qr.host_id,
              error: null,
            });
          },
        });
        pairedHostRef.current = nextHost;
        setPairedHost(nextHost);
        return nextHost;
      } catch (err) {
        if (err instanceof EnrolmentCancelledError) {
          setPairingStatus(INITIAL_PAIRING_FLOW_STATE);
        } else {
          setPairingStatus({
            phase: "error",
            activeHostId: qr.host_id,
            error: err instanceof Error ? err.message : String(err),
          });
        }
        throw err;
      } finally {
        if (enrolmentAbortRef.current === controller) {
          enrolmentAbortRef.current = null;
        }
      }
    },
    [deviceKeys],
  );

  const unpairHost = useCallback(async (): Promise<void> => {
    enrolmentAbortRef.current?.abort();
    enrolmentAbortRef.current = null;
    await unpairAndClearHost(client);
    pairedHostRef.current = null;
    setPairedHost(null);
    setPairingStatus(INITIAL_PAIRING_FLOW_STATE);
  }, [client]);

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
      pairedHost,
      pairingStatus,
      client,
      confirmPairing,
      cancelPairing,
      unpairHost,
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
    [state, deviceKeys, pairedHost, pairingStatus, client, confirmPairing, cancelPairing, unpairHost],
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
