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
  base64ToUtf8,
  createNoiseRelayTransport,
  type PairedRelayHost,
} from "../client/noiseRelayTransport";
import {
  type ApprovalTicket,
  type CertRenewRespEvent,
  type DeviceCertificateV2,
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

export const CERT_RENEW_THRESHOLD_SECS = 7 * 24 * 60 * 60;

export type CertRenewalStatus = "idle" | "renewing" | "failed";

/**
 * Validates that a parsed certificate conforms to `DeviceCertificate` v2 structure
 * before trusting or persisting it (fail closed).
 */
export function validateDeviceCertificateV2(
  candidate: unknown,
  nowSec: number = Math.floor(Date.now() / 1000),
): DeviceCertificateV2 {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    throw new Error("Invalid DeviceCertificate v2: expected JSON object.");
  }
  const cert = candidate as Partial<DeviceCertificateV2>;
  if (cert.version !== 2) {
    throw new Error(`Invalid DeviceCertificate: expected version 2, got ${String(cert.version)}.`);
  }
  const requiredStrings = [
    "device_id",
    "name",
    "ed25519_pub_b64",
    "x25519_pub_b64",
    "identity_sig_b64",
  ] as const;
  for (const field of requiredStrings) {
    if (typeof cert[field] !== "string" || cert[field]!.trim().length === 0) {
      throw new Error(`Invalid DeviceCertificate v2: missing non-empty "${field}".`);
    }
  }
  if (cert.kind !== "desktop" && cert.kind !== "mobile") {
    throw new Error(`Invalid DeviceCertificate v2: invalid kind "${String(cert.kind)}".`);
  }
  if (typeof cert.created_at !== "number" || !Number.isFinite(cert.created_at)) {
    throw new Error("Invalid DeviceCertificate v2: missing created_at.");
  }
  if (
    typeof cert.expires_at !== "number" ||
    !Number.isFinite(cert.expires_at) ||
    cert.expires_at <= nowSec
  ) {
    throw new Error("Invalid DeviceCertificate v2: certificate is expired or missing expires_at.");
  }
  return cert as DeviceCertificateV2;
}

/**
 * Extracts `expires_at` (Unix epoch seconds) from a serialized `DeviceCertificate` JSON string.
 */
export function parseCertExpiresAt(deviceCertJson: string | undefined | null): number | null {
  if (!deviceCertJson || !deviceCertJson.trim()) return null;
  try {
    const parsed = JSON.parse(deviceCertJson) as { expires_at?: unknown };
    return typeof parsed.expires_at === "number" && Number.isFinite(parsed.expires_at)
      ? parsed.expires_at
      : null;
  } catch {
    return null;
  }
}

/**
 * Returns true when an active `DeviceCertificate` v2 has fewer than 7 days remaining.
 */
export function shouldRenewDeviceCert(
  deviceCertJson: string | undefined | null,
  nowSec = Math.floor(Date.now() / 1000),
): boolean {
  const expiresAt = parseCertExpiresAt(deviceCertJson);
  if (expiresAt === null || expiresAt <= nowSec) return false;
  return expiresAt - nowSec < CERT_RENEW_THRESHOLD_SECS;
}

/**
 * Checks whether a paired host's `deviceCertJson` has `< 7d` remaining, requests a
 * co-signed `CertRenewResp` over the encrypted tunnel, submits `POST /v1/devices/me/cert-renew`,
 * and returns the updated `PairedRelayHost`.
 */
export async function renewDeviceCertificateIfExpiring(params: {
  pairedHost: PairedRelayHost;
  deviceId: string;
  requestCertRenew: (deviceId: string) => Promise<CertRenewRespEvent>;
  fetchJson: <T>(method: "POST", path: string, body: unknown) => Promise<T>;
  nowSec?: number;
  onRenewed?: (updated: PairedRelayHost) => Promise<void> | void;
}): Promise<PairedRelayHost | null> {
  const nowSec = params.nowSec ?? Math.floor(Date.now() / 1000);
  if (!shouldRenewDeviceCert(params.pairedHost.deviceCertJson, nowSec)) {
    return null;
  }
  const resp = await params.requestCertRenew(params.deviceId);
  if (
    !resp.ok ||
    !resp.certificate_b64 ||
    typeof resp.issued_at !== "number" ||
    typeof resp.expires_at !== "number" ||
    !resp.identity_sig_b64
  ) {
    throw new Error(resp.error || "Desktop refused certificate renewal.");
  }
  const decodedJson = base64ToUtf8(resp.certificate_b64);
  const validCert = validateDeviceCertificateV2(JSON.parse(decodedJson), nowSec);
  const relayReply = await params.fetchJson<{ renewed?: boolean }>(
    "POST",
    "/v1/devices/me/cert-renew",
    {
      certificate: resp.certificate_b64,
      issued_at: resp.issued_at,
      expires_at: resp.expires_at,
      identity_sig_b64: resp.identity_sig_b64,
    },
  );
  if (relayReply && relayReply.renewed === false) {
    throw new Error("Relay did not acknowledge certificate renewal.");
  }
  const updated: PairedRelayHost = {
    ...params.pairedHost,
    deviceCertJson: JSON.stringify(validCert),
  };
  await params.onRenewed?.(updated);
  return updated;
}

export interface ControlPlaneContextValue {
  readonly state: ControlPlaneState;
  readonly deviceKeys: DevicePublicKeys | null;
  readonly client: ControlPlaneClient;
  readonly certRenewalStatus: CertRenewalStatus;
  readonly certRenewalError: string | null;
  readonly certDaysRemaining: number | null;
  readonly certRenewalDismissed: boolean;
  readonly pairedHostLabel: string | null;
  readonly dismissCertRenewalBanner: () => void;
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
  onPairedHostUpdated,
  children,
}: {
  relayWsBaseUrl?: string;
  pairedHost?: PairedRelayHost | null;
  onPairedHostUpdated?: (updated: PairedRelayHost) => Promise<void> | void;
  children: ReactNode;
}) {
  assertSecureRelayUrl(relayWsBaseUrl);

  const [deviceKeys, setDeviceKeys] = useState<DevicePublicKeys | null>(null);
  const [activePairedHost, setActivePairedHost] = useState<PairedRelayHost | null>(pairedHost);
  const [certRenewalStatus, setCertRenewalStatus] = useState<CertRenewalStatus>("idle");
  const [certRenewalError, setCertRenewalError] = useState<string | null>(null);
  const [certRenewalDismissed, setCertRenewalDismissed] = useState(false);

  const deviceIdRef = useRef("mobile-pending");
  const pairedHostRef = useRef<PairedRelayHost | null>(activePairedHost);
  const hostEpochRef = useRef(0);
  const certRenewInFlightRef = useRef<Set<string>>(new Set());

  useEffect(() => {
    setActivePairedHost(pairedHost);
    pairedHostRef.current = pairedHost;
  }, [pairedHost]);

  pairedHostRef.current = activePairedHost;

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

  // Automatic <7d certificate renewal over active encrypted tunnel
  useEffect(() => {
    if (state.connectionState !== "connected") return;
    const active = pairedHostRef.current;
    if (!active?.deviceCertJson) return;
    if (!shouldRenewDeviceCert(active.deviceCertJson)) return;
    if (certRenewInFlightRef.current.has(active.hostId)) return;
    if (!relayTransport.fetchJson) return;

    let cancelled = false;
    certRenewInFlightRef.current.add(active.hostId);
    setCertRenewalDismissed(false);
    setCertRenewalStatus("renewing");
    setCertRenewalError(null);

    void renewDeviceCertificateIfExpiring({
      pairedHost: active,
      deviceId: deviceIdRef.current,
      requestCertRenew: (devId) => client.requestCertRenew(devId),
      fetchJson: (method, path, body) => relayTransport.fetchJson!(method, path, body),
      onRenewed: onPairedHostUpdated,
    })
      .then((updated) => {
        if (cancelled) return;
        if (updated) {
          pairedHostRef.current = updated;
          setActivePairedHost(updated);
        }
        setCertRenewalStatus("idle");
        setCertRenewalError(null);
      })
      .catch((err) => {
        if (cancelled) return;
        setCertRenewalStatus("failed");
        setCertRenewalError(
          err instanceof Error ? err.message : "Automatic certificate renewal failed.",
        );
      })
      .finally(() => {
        certRenewInFlightRef.current.delete(active.hostId);
      });

    return () => {
      cancelled = true;
    };
  }, [state.connectionState, activePairedHost, client, relayTransport, onPairedHostUpdated]);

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

  const certDaysRemaining = useMemo(() => {
    const expiresAt = parseCertExpiresAt(activePairedHost?.deviceCertJson);
    if (expiresAt === null) return null;
    const remainingSec = expiresAt - Math.floor(Date.now() / 1000);
    return remainingSec <= 0 ? 0 : Math.ceil(remainingSec / 86_400);
  }, [activePairedHost?.deviceCertJson]);

  const value = useMemo<ControlPlaneContextValue>(
    () => ({
      state,
      deviceKeys,
      client,
      certRenewalStatus,
      certRenewalError,
      certDaysRemaining,
      certRenewalDismissed,
      pairedHostLabel: activePairedHost?.hostLabel ?? activePairedHost?.hostId ?? null,
      dismissCertRenewalBanner: () => setCertRenewalDismissed(true),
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
    [
      state,
      deviceKeys,
      client,
      certRenewalStatus,
      certRenewalError,
      certDaysRemaining,
      certRenewalDismissed,
      activePairedHost?.hostLabel,
      activePairedHost?.hostId,
    ],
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
