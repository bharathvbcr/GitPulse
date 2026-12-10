import {
  WaylodeCrypto,
  assertNoRawKeyMaterial,
} from "@waylode/crypto";
import type { OuterFrame, SignedRevocationList } from "../protocol/types";
import type {
  ControlPlaneTransport,
  EncryptedTunnelSocket,
} from "./ControlPlaneClient";

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);

export interface RawCarrierSocketLike {
  send(data: string): void;
  close(code?: number, reason?: string): void;
  onopen: (() => void) | null;
  onmessage: ((event: { data: string }) => void) | null;
  onclose: ((event: { code: number; reason?: string }) => void) | null;
  onerror: ((event: unknown) => void) | null;
}

export interface PairedRelayHost {
  readonly hostId: string;
  readonly hostLabel?: string;
  readonly relayUrl?: string;
  readonly remoteCertJson: string;
  readonly deviceCertJson?: string;
}

export type NoiseRelayCryptoFacade = Pick<
  typeof WaylodeCrypto,
  | "signRelayRequest"
  | "tunnelInitiatorNew"
  | "tunnelHandshakeComplete"
  | "tunnelEncrypt"
  | "tunnelDecrypt"
  | "tunnelClose"
> & {
  readonly verifyRevocationList?: typeof WaylodeCrypto.verifyRevocationList;
};

/**
 * Persistent monotonic high-water mark store for `SignedRevocationList.version`.
 * Prevents a compromised relay from rolling back revocation lists to an older version.
 */
export interface RevocationVersionFloorStore {
  getMinVersion(): number | Promise<number>;
  setMinVersion(version: number): void | Promise<void>;
}

/**
 * Minimal async or sync key-value storage interface (compatible with SecureStore / AsyncStorage).
 */
export interface KeyValueFloorStorage {
  getItem(key: string): string | null | Promise<string | null>;
  setItem(key: string, value: string): void | Promise<void>;
}

export const DEFAULT_REVOCATION_FLOOR_STORAGE_KEY = "waylode.revocation_min_version.v1";

/**
 * Creates an in-memory monotonic `RevocationVersionFloorStore`.
 */
export function createMemoryRevocationFloorStore(initialFloor = 0): RevocationVersionFloorStore {
  let floor = Number.isFinite(initialFloor) && initialFloor >= 0 ? Math.floor(initialFloor) : 0;
  return {
    getMinVersion() {
      return floor;
    },
    setMinVersion(version: number) {
      if (Number.isFinite(version) && version > floor) {
        floor = Math.floor(version);
      }
    },
  };
}

/**
 * Creates a persistent monotonic `RevocationVersionFloorStore` backed by
 * device storage (e.g. Keychain / SecureStore / AsyncStorage).
 */
export function createStorageRevocationFloorStore(
  storage: KeyValueFloorStorage,
  key = DEFAULT_REVOCATION_FLOOR_STORAGE_KEY,
): RevocationVersionFloorStore {
  let cachedFloor = 0;
  return {
    async getMinVersion() {
      const raw = await storage.getItem(key);
      if (raw !== null) {
        const parsed = Number.parseInt(raw, 10);
        if (Number.isFinite(parsed) && parsed > cachedFloor) {
          cachedFloor = parsed;
        }
      }
      return cachedFloor;
    },
    async setMinVersion(version: number) {
      if (!Number.isFinite(version) || version < 0) return;
      const next = Math.floor(version);
      const current = await this.getMinVersion();
      if (next > current) {
        cachedFloor = next;
        await storage.setItem(key, String(next));
      }
    },
  };
}

export type RelayFetchImpl = (
  url: string,
  init: { method: string; headers: Record<string, string>; body?: string },
) => Promise<{ ok: boolean; status: number; json(): Promise<unknown> }>;

export interface NoiseRelayTransportOptions {
  readonly relayBaseUrl: string;
  readonly getDeviceId: () => string;
  readonly getPairedHost: () => PairedRelayHost | null;
  readonly getHostEpoch: () => number;
  readonly createRawSocket?: (
    url: string,
    headers: Record<string, string>,
  ) => RawCarrierSocketLike;
  readonly fetchImpl?: RelayFetchImpl;
  readonly crypto?: NoiseRelayCryptoFacade;
  readonly now?: () => number;
  /** Persistent monotonic SRL version floor store (defaults to an in-memory monotonic floor). */
  readonly revocationFloorStore?: RevocationVersionFloorStore;
  /** Optional enterprise short-lived OIDC certificate maximum TTL in seconds (e.g. 900..3600). */
  readonly maxCertTtlSec?: number;
}

export class RelayHttpError extends Error {
  public readonly status: number;
  public readonly code: string | null;

  constructor(message: string, status: number, code: string | null = null) {
    super(message);
    this.name = "RelayHttpError";
    this.status = status;
    this.code = code;
  }
}

/**
 * Enforces fail-closed relay transport security:
 * - Non-loopback endpoints MUST use `https://` or `wss://`.
 * - Cleartext `http://` / `ws://` is permitted ONLY for strict loopback hosts
 *   (`127.0.0.1`, `localhost`, `[::1]`).
 */
export function assertSecureRelayUrl(rawUrl: string): URL {
  const trimmed = rawUrl.trim();
  if (!trimmed) {
    throw new Error("SECURITY VIOLATION: Relay URL must be non-empty.");
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`SECURITY VIOLATION: Malformed relay URL "${rawUrl}".`);
  }

  if (parsed.username || parsed.password) {
    throw new Error("SECURITY VIOLATION: Relay URL must not contain embedded credentials.");
  }

  const proto = parsed.protocol.toLowerCase();
  if (proto === "https:" || proto === "wss:") {
    return parsed;
  }

  if (proto === "http:" || proto === "ws:") {
    const hostname = parsed.hostname.toLowerCase();
    if (LOOPBACK_HOSTS.has(hostname)) {
      return parsed;
    }
    throw new Error(
      `SECURITY VIOLATION: Cleartext ${proto} relay URL is forbidden for non-loopback host "${parsed.hostname}". Use https:// or wss://.`,
    );
  }

  throw new Error(
    `SECURITY VIOLATION: Unsupported relay URL scheme "${parsed.protocol}". Use https:// or wss://.`,
  );
}

export function toHttpBaseUrl(wsOrHttpUrl: string): string {
  assertSecureRelayUrl(wsOrHttpUrl);
  const converted = wsOrHttpUrl
    .trim()
    .replace(/^wss:\/\//i, "https://")
    .replace(/^ws:\/\//i, "http://")
    .replace(/\/v1\/tunnel\/ws.*$/i, "")
    .replace(/\/+$/, "");
  assertSecureRelayUrl(converted);
  return converted;
}

export function toWsOrigin(wsOrHttpUrl: string): string {
  assertSecureRelayUrl(wsOrHttpUrl);
  const converted = wsOrHttpUrl
    .trim()
    .replace(/^https:\/\//i, "wss://")
    .replace(/^http:\/\//i, "ws://")
    .replace(/\/v1\/tunnel\/ws.*$/i, "")
    .replace(/\/+$/, "");
  assertSecureRelayUrl(converted);
  return converted;
}

export function utf8ToBase64(input: string): string {
  const g = globalThis as unknown as {
    Buffer?: { from(s: string, enc: string): { toString(enc: string): string } };
    btoa?: (s: string) => string;
  };
  if (g.Buffer) {
    return g.Buffer.from(input, "utf8").toString("base64");
  }
  const bytes = new TextEncoder().encode(input);
  let binary = "";
  for (let i = 0; i < bytes.length; i += 1) {
    binary += String.fromCharCode(bytes[i]!);
  }
  if (g.btoa) {
    return g.btoa(binary);
  }
  throw new Error("Base64 encoder unavailable in current runtime.");
}

export function base64ToUtf8(inputB64: string): string {
  const g = globalThis as unknown as {
    Buffer?: { from(s: string, enc: string): { toString(enc: string): string } };
    atob?: (s: string) => string;
  };
  if (g.Buffer) {
    return g.Buffer.from(inputB64, "base64").toString("utf8");
  }
  if (g.atob) {
    const binary = g.atob(inputB64);
    const bytes = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return new TextDecoder().decode(bytes);
  }
  throw new Error("Base64 decoder unavailable in current runtime.");
}

function defaultCreateRawSocket(
  url: string,
  headers: Record<string, string>,
): RawCarrierSocketLike {
  assertSecureRelayUrl(url);
  const RnWs = (globalThis as unknown as {
    WebSocket?: new (
      u: string,
      protocols?: string | string[],
      options?: { headers?: Record<string, string> },
    ) => RawCarrierSocketLike;
  }).WebSocket;
  if (!RnWs) {
    throw new Error("WebSocket carrier unavailable in current runtime.");
  }
  return new RnWs(url, undefined, { headers });
}

function classifyOutboundFrame(rawJson: string): OuterFrame["class"] {
  try {
    const parsed = JSON.parse(rawJson) as { type?: string };
    if (parsed.type === "approval_decide" || parsed.type === "approval_created") {
      return "approval";
    }
    if (
      parsed.type === "pty_input" ||
      parsed.type === "pty_output" ||
      parsed.type === "pty_resize"
    ) {
      return "pty";
    }
  } catch {
    // Fallback to control class
  }
  return "control";
}

function isValidSignedRevocationList(candidate: unknown): candidate is SignedRevocationList {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) return false;
  const obj = candidate as Partial<SignedRevocationList>;
  return (
    typeof obj.version === "number" &&
    Number.isFinite(obj.version) &&
    obj.version >= 0 &&
    typeof obj.issued_at === "number" &&
    Number.isFinite(obj.issued_at) &&
    typeof obj.expires_at === "number" &&
    Number.isFinite(obj.expires_at) &&
    Array.isArray(obj.revoked_device_ids) &&
    typeof obj.identity_sig_b64 === "string" &&
    obj.identity_sig_b64.trim().length > 0
  );
}

/**
 * Validates certificate expiry and optional enterprise short-lived TTL ceiling.
 * Returns `expires_at` when present, or `null` when omitted in minimal test fixtures
 * (unless `maxCertTtlSec` is set, in which case `created_at` and `expires_at` are mandatory).
 */
export function assertCertificateUnexpired(
  certJson: string,
  nowSec: number,
  maxCertTtlSec: number | undefined,
  label: string,
): number | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(certJson);
  } catch {
    throw new Error(`Fail-closed: ${label} is not valid JSON.`);
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`Fail-closed: ${label} must be a JSON object.`);
  }
  const rec = parsed as { created_at?: unknown; expires_at?: unknown };
  if (rec.expires_at === undefined) {
    if (maxCertTtlSec !== undefined) {
      throw new Error(`Fail-closed: ${label} missing required expires_at for short-lived cert.`);
    }
    return null;
  }
  if (typeof rec.expires_at !== "number" || !Number.isFinite(rec.expires_at)) {
    throw new Error(`Fail-closed: ${label} has invalid expires_at.`);
  }
  if (nowSec >= rec.expires_at) {
    throw new Error(`Fail-closed: ${label} has expired.`);
  }
  if (rec.created_at !== undefined) {
    if (typeof rec.created_at !== "number" || !Number.isFinite(rec.created_at)) {
      throw new Error(`Fail-closed: ${label} has invalid created_at.`);
    }
    if (rec.expires_at <= rec.created_at) {
      throw new Error(`Fail-closed: ${label} expires_at must be after created_at.`);
    }
    if (maxCertTtlSec !== undefined && rec.expires_at - rec.created_at > maxCertTtlSec) {
      throw new Error(
        `Fail-closed: ${label} TTL (${rec.expires_at - rec.created_at}s) exceeds maximum ${maxCertTtlSec}s.`,
      );
    }
  } else if (maxCertTtlSec !== undefined) {
    throw new Error(`Fail-closed: ${label} missing required created_at for short-lived cert.`);
  }
  return rec.expires_at;
}

function assertCryptoFacadeAvailable(crypto: NoiseRelayCryptoFacade): void {
  const required: Array<keyof NoiseRelayCryptoFacade> = [
    "signRelayRequest",
    "tunnelInitiatorNew",
    "tunnelHandshakeComplete",
    "tunnelEncrypt",
    "tunnelDecrypt",
    "tunnelClose",
  ];
  for (const fnName of required) {
    if (typeof crypto[fnName] !== "function") {
      throw new Error(
        `Fail-closed: Native WaylodeCrypto.${fnName} is unavailable. Plaintext fallback is forbidden.`,
      );
    }
  }
}

function normalizeRequestUri(urlOrPath: string): string {
  const trimmed = urlOrPath.trim();
  if (trimmed.startsWith("/")) {
    return trimmed;
  }
  const parsed = assertSecureRelayUrl(trimmed);
  return `${parsed.pathname}${parsed.search}`;
}

/**
 * Fail-closed Noise `IK` (`GPTF` v1) + Ed25519 request-signed `ControlPlaneTransport`.
 *
 * Security invariants:
 * - Enforces non-loopback `https://` / `wss://` only (`http://` / `ws://` strictly for
 *   `127.0.0.1`, `localhost`, `[::1]`).
 * - Signs every relay HTTP request and WebSocket upgrade with Ed25519 via `WaylodeCrypto.signRelayRequest`.
 * - Completes a 2-step Noise `IK` handshake (`noise_ik_init` -> `noise_ik_resp` ->
 *   `tunnelHandshakeComplete`) bound to `(stream_id = "<host_id>:<host_epoch>", host_epoch)`
 *   and a 1024-bit sliding replay window in Rust `TunnelSession`.
 * - Never sends or accepts unencrypted `ControlPlaneEvent` JSON on the wire.
 */
export function createNoiseRelayTransport(
  options: NoiseRelayTransportOptions,
): ControlPlaneTransport {
  const crypto = (options.crypto ?? WaylodeCrypto) as NoiseRelayCryptoFacade;
  const createRawSocket = options.createRawSocket ?? defaultCreateRawSocket;
  const now = options.now ?? (() => Date.now());
  const revocationFloorStore =
    options.revocationFloorStore ?? createMemoryRevocationFloorStore(0);
  const httpBase = toHttpBaseUrl(options.relayBaseUrl);
  const wsOrigin = toWsOrigin(options.relayBaseUrl);

  async function fetchJson<TResponse>(
    method: "GET" | "POST" | "PUT" | "DELETE",
    path: string,
    body?: unknown,
    extraHeaders?: Record<string, string>,
  ): Promise<TResponse> {
    assertCryptoFacadeAvailable(crypto);
    const normalizedPath = path.startsWith("/") ? path : `/${path}`;
    const targetUrl = `${httpBase}${normalizedPath}`;
    assertSecureRelayUrl(targetUrl);

    const bodyStr = body !== undefined ? JSON.stringify(body) : "";
    const bodyB64 = bodyStr ? utf8ToBase64(bodyStr) : "";

    const signed = await crypto.signRelayRequest(method, normalizedPath, now(), bodyB64);
    assertNoRawKeyMaterial(signed, "signRelayRequest");
    const authHeaders: Record<string, string> = { ...signed, ...(extraHeaders ?? {}) };

    const fetchFn =
      options.fetchImpl ??
      ((globalThis as unknown as { fetch?: RelayFetchImpl }).fetch as RelayFetchImpl | undefined);
    if (!fetchFn) {
      throw new Error("Fetch API unavailable in current runtime.");
    }

    const resp = await fetchFn(targetUrl, {
      method,
      headers: {
        "Content-Type": "application/json",
        ...authHeaders,
      },
      body: bodyStr || undefined,
    });
    if (!resp.ok) {
      let code: string | null = null;
      let serverMsg: string | null = null;
      try {
        const parsed = (await resp.json()) as { error?: string; message?: string } | null;
        if (parsed && typeof parsed.error === "string") code = parsed.error;
        if (parsed && typeof parsed.message === "string") serverMsg = parsed.message;
      } catch {
        // Non-JSON error response
      }
      throw new RelayHttpError(
        serverMsg || `Relay REST ${method} ${normalizedPath} failed (${resp.status})`,
        resp.status,
        code,
      );
    }
    return (await resp.json()) as TResponse;
  }

  return {
    protocol: "noise_ik_gptf_v1",
    fetchJson,
    verifyRevocationList:
      typeof crypto.verifyRevocationList === "function"
        ? (revocationsJson: string, minVersion: number, nowSec: number) =>
            crypto.verifyRevocationList!(revocationsJson, minVersion, nowSec)
        : undefined,

    connectEncrypted(urlOrUri: string, extraHeaders?: Record<string, string>): EncryptedTunnelSocket {
      let openHandler: (() => void) | null = null;
      let messageHandler: ((event: { data: string }) => void) | null = null;
      let closeHandler: ((event: { code: number; reason?: string }) => void) | null = null;
      let errorHandler: ((error: unknown) => void) | null = null;

      let rawWs: RawCarrierSocketLike | null = null;
      let closed = false;
      let tunnelSessionId: string | null = null;
      let activeStreamId = "";
      let activeHostId = "";
      let activeRemoteCertExpiresAt: number | null = null;
      let activeDeviceCertExpiresAt: number | null = null;
      let tunnelReady = false;
      let flushing = false;
      let outSeq = 0;
      const pendingOutbound: string[] = [];

      const checkActiveCertExpiry = (): boolean => {
        const nowSec = Math.floor(now() / 1000);
        if (activeRemoteCertExpiresAt !== null && nowSec >= activeRemoteCertExpiresAt) {
          failClosedClose(
            1008,
            "device_cert_expired",
            new Error("Fail-closed: Paired host DeviceCertificate expired."),
          );
          return false;
        }
        if (activeDeviceCertExpiresAt !== null && nowSec >= activeDeviceCertExpiresAt) {
          failClosedClose(
            1008,
            "device_cert_expired",
            new Error("Fail-closed: Local mobile DeviceCertificate expired."),
          );
          return false;
        }
        return true;
      };

      const failClosedClose = (code: number, reason: string, err?: unknown) => {
        if (err !== undefined) {
          errorHandler?.(err);
        }
        if (closed) return;
        closed = true;
        const activeTunnel = tunnelSessionId;
        tunnelSessionId = null;
        tunnelReady = false;
        if (activeTunnel) {
          void crypto.tunnelClose(activeTunnel).catch(() => {});
        }
        rawWs?.close(code, reason);
        rawWs = null;
        closeHandler?.({ code, reason });
      };

      const flushOutbound = async (): Promise<void> => {
        if (flushing || !rawWs || closed || !tunnelSessionId || !tunnelReady) return;
        if (!checkActiveCertExpiry()) return;
        const pairedHost = options.getPairedHost();
        if (!pairedHost) {
          throw new Error("SECURITY VIOLATION: Cannot flush outbound frames without paired host.");
        }
        flushing = true;
        try {
          while (pendingOutbound.length > 0 && rawWs && !closed && tunnelSessionId && tunnelReady) {
            const plaintext = pendingOutbound.shift()!;
            const ct = await crypto.tunnelEncrypt(tunnelSessionId, utf8ToBase64(plaintext));
            outSeq += 1;
            const frame: OuterFrame = {
              v: 1,
              frame_id: `${activeStreamId}:${outSeq}`,
              stream_id: activeStreamId,
              seq: outSeq,
              from_device: options.getDeviceId(),
              to_devices: [pairedHost.hostId],
              ttl_sec: 120,
              class: classifyOutboundFrame(plaintext),
              ciphertext_b64: ct,
            };
            rawWs.send(JSON.stringify(frame));
          }
        } finally {
          flushing = false;
        }
      };

      const start = async () => {
        try {
          assertCryptoFacadeAvailable(crypto);
        } catch (err) {
          failClosedClose(1011, "noise_crypto_unavailable", err);
          return;
        }

        const deviceId = options.getDeviceId();
        if (!deviceId || deviceId === "mobile-pending") {
          failClosedClose(
            1008,
            "device_keys_uninitialized",
            new Error("Fail-closed: Hardware device keys are not initialized."),
          );
          return;
        }

        const pairedHost = options.getPairedHost();
        if (!pairedHost?.remoteCertJson) {
          failClosedClose(
            1008,
            "unpaired_no_remote_cert",
            new Error(
              "Fail-closed: Cannot open Noise IK tunnel without a paired host DeviceCertificate v2.",
            ),
          );
          return;
        }

        let requestUri: string;
        let fullUrl: string;
        try {
          requestUri = normalizeRequestUri(urlOrUri);
          fullUrl = `${wsOrigin}${requestUri}`;
          assertSecureRelayUrl(fullUrl);
        } catch (err) {
          failClosedClose(1008, "insecure_relay_url", err);
          return;
        }

        let authHeaders: Record<string, string>;
        try {
          const signed = await crypto.signRelayRequest("GET", requestUri, now(), "");
          assertNoRawKeyMaterial(signed, "signRelayRequest");
          authHeaders = { ...(extraHeaders ?? {}), ...signed };
        } catch (err) {
          failClosedClose(1008, "relay_auth_sign_failed", err);
          return;
        }

        if (closed) return;

        let socket: RawCarrierSocketLike;
        try {
          socket = createRawSocket(fullUrl, authHeaders);
        } catch (err) {
          failClosedClose(1006, err instanceof Error ? err.message : String(err), err);
          return;
        }
        rawWs = socket;

        socket.onopen = () => {
          if (closed) return;
          const activeHost = options.getPairedHost();
          const setupTunnel = async () => {
            if (!activeHost?.remoteCertJson) {
              throw new Error(
                "Fail-closed: Missing paired host DeviceCertificate v2 during Noise IK setup.",
              );
            }

            const nowSec = Math.floor(now() / 1000);
            const remoteCertExp = assertCertificateUnexpired(
              activeHost.remoteCertJson,
              nowSec,
              options.maxCertTtlSec,
              "remote host DeviceCertificate",
            );
            const localCertExp = activeHost.deviceCertJson
              ? assertCertificateUnexpired(
                  activeHost.deviceCertJson,
                  nowSec,
                  options.maxCertTtlSec,
                  "local mobile DeviceCertificate",
                )
              : null;

            const revocations = await fetchJson<SignedRevocationList>(
              "GET",
              "/v1/identity/revocations",
            );
            if (!isValidSignedRevocationList(revocations)) {
              throw new Error(
                "Fail-closed: Relay returned invalid or unsigned SignedRevocationList.",
              );
            }
            if (revocations.expires_at <= revocations.issued_at || nowSec >= revocations.expires_at) {
              throw new Error("Fail-closed: Relay returned an expired SignedRevocationList.");
            }

            const persistedMinVersion = await revocationFloorStore.getMinVersion();
            if (revocations.version < persistedMinVersion) {
              throw new Error(
                `Fail-closed: SignedRevocationList rollback detected (got v${revocations.version}, min v${persistedMinVersion}).`,
              );
            }

            const hostEpoch = options.getHostEpoch();
            const streamId = `${activeHost.hostId}:${hostEpoch}`;
            const init = await crypto.tunnelInitiatorNew({
              remote_cert_json: activeHost.remoteCertJson,
              revocations_json: JSON.stringify(revocations),
              min_revocation_version: persistedMinVersion,
              now_sec: nowSec,
              stream_id: streamId,
              host_epoch: hostEpoch,
            });
            assertNoRawKeyMaterial(init, "tunnelInitiatorNew");
            await revocationFloorStore.setMinVersion(
              Math.max(persistedMinVersion, revocations.version),
            );

            tunnelSessionId = init.session_id;
            activeStreamId = streamId;
            activeHostId = activeHost.hostId;
            activeRemoteCertExpiresAt = remoteCertExp;
            activeDeviceCertExpiresAt = localCertExp;
            tunnelReady = false;

            const initPayload: Record<string, unknown> = {
              v: 1,
              type: "noise_ik_init",
              stream_id: streamId,
              from_device: deviceId,
              to_devices: [activeHost.hostId],
              handshake_init_b64: init.handshake_init_b64,
            };
            if (activeHost.deviceCertJson) {
              initPayload.certificate_b64 = utf8ToBase64(activeHost.deviceCertJson);
            }
            socket.send(JSON.stringify(initPayload));
          };

          void setupTunnel().catch((err) => {
            failClosedClose(1011, "noise_ik_handshake_failed", err);
          });
        };

        socket.onmessage = (ev) => {
          if (closed) return;
          let parsed: unknown;
          try {
            parsed = JSON.parse(ev.data);
          } catch {
            return;
          }
          if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
            return;
          }
          const rec = parsed as Record<string, unknown>;

          if (rec.type === "noise_ik_resp") {
            const respStreamId = typeof rec.stream_id === "string" ? rec.stream_id : "";
            const msg2B64 =
              typeof rec.handshake_resp_b64 === "string"
                ? rec.handshake_resp_b64
                : typeof rec.msg2_b64 === "string"
                  ? rec.msg2_b64
                  : "";
            if (
              !tunnelSessionId ||
              tunnelReady ||
              (respStreamId && respStreamId !== activeStreamId) ||
              !msg2B64
            ) {
              failClosedClose(
                1011,
                "noise_ik_resp_invalid",
                new Error("Fail-closed: Invalid or mismatched noise_ik_resp."),
              );
              return;
            }
            void crypto
              .tunnelHandshakeComplete(tunnelSessionId, msg2B64)
              .then(async (res) => {
                assertNoRawKeyMaterial(res, "tunnelHandshakeComplete");
                if (closed) return;
                tunnelReady = true;
                openHandler?.();
                await flushOutbound();
              })
              .catch((err) => {
                failClosedClose(1011, "noise_ik_handshake_complete_failed", err);
              });
            return;
          }

          if (rec.v === 1 && typeof rec.ciphertext_b64 === "string") {
            if (!checkActiveCertExpiry()) {
              return;
            }
            const frame = parsed as OuterFrame;
            if (!tunnelSessionId || !tunnelReady) {
              errorHandler?.(
                new Error("Fail-closed: Received GPTF OuterFrame before Noise IK completed."),
              );
              return;
            }
            if (frame.stream_id !== activeStreamId) {
              errorHandler?.(
                new Error(
                  `Fail-closed: OuterFrame stream_id mismatch (expected ${activeStreamId}, got ${String(frame.stream_id)}).`,
                ),
              );
              return;
            }
            if (frame.from_device !== activeHostId) {
              errorHandler?.(
                new Error(
                  `Fail-closed: OuterFrame from_device mismatch (expected ${activeHostId}, got ${String(frame.from_device)}).`,
                ),
              );
              return;
            }
            void crypto
              .tunnelDecrypt(tunnelSessionId, frame.ciphertext_b64)
              .then((ptB64) => {
                if (!closed) {
                  messageHandler?.({ data: base64ToUtf8(ptB64) });
                }
              })
              .catch((err) => {
                errorHandler?.(err);
              });
            return;
          }

          if (rec.type === "cursor_gap") {
            messageHandler?.({ data: ev.data });
            return;
          }

          errorHandler?.(
            new Error(
              `Fail-closed: Rejected unencrypted inbound relay message type "${String(rec.type ?? "unknown")}".`,
            ),
          );
        };

        socket.onerror = (err) => {
          if (!closed) {
            errorHandler?.(err);
          }
        };

        socket.onclose = (ev) => {
          const activeTunnel = tunnelSessionId;
          tunnelSessionId = null;
          tunnelReady = false;
          if (activeTunnel) {
            void crypto.tunnelClose(activeTunnel).catch(() => {});
          }
          if (!closed) {
            closed = true;
            closeHandler?.({ code: ev.code, reason: ev.reason ?? "" });
          }
        };
      };

      void Promise.resolve().then(() => {
        if (!closed) {
          void start();
        }
      });

      return {
        sendEncryptedEvent(payload: Record<string, unknown>) {
          if (closed) return;
          pendingOutbound.push(JSON.stringify(payload));
          if (rawWs && tunnelReady && tunnelSessionId) {
            void flushOutbound().catch((err) => errorHandler?.(err));
          }
        },
        close(code?: number, reason?: string) {
          closed = true;
          const activeTunnel = tunnelSessionId;
          tunnelSessionId = null;
          tunnelReady = false;
          if (activeTunnel) {
            void crypto.tunnelClose(activeTunnel).catch(() => {});
          }
          rawWs?.close(code, reason);
          rawWs = null;
        },
        get onopen() {
          return openHandler;
        },
        set onopen(handler: (() => void) | null) {
          openHandler = handler;
        },
        get onmessage() {
          return messageHandler;
        },
        set onmessage(handler: ((event: { data: string }) => void) | null) {
          messageHandler = handler;
        },
        get onclose() {
          return closeHandler;
        },
        set onclose(handler: ((event: { code: number; reason?: string }) => void) | null) {
          closeHandler = handler;
        },
        get onerror() {
          return errorHandler;
        },
        set onerror(handler: ((event: unknown) => void) | null) {
          errorHandler = handler;
        },
      };
    },
  };
}
