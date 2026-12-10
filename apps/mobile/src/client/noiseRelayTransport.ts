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
>;

export type RelayFetchImpl = (
  url: string,
  init: { method: string; headers: Record<string, string>; body?: string },
) => Promise<{ ok: boolean; status: number; json(): Promise<unknown> }>;

export const DEFAULT_NOISE_HANDSHAKE_TIMEOUT_MS = 10_000;

export interface HostEpochMetadata {
  readonly host_id?: string;
  readonly host_epoch: number;
}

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
  /** Bounded Noise IK handshake timeout in ms (`0` disables; defaults to `10_000`). */
  readonly handshakeTimeoutMs?: number;
  readonly scheduleTimer?: (fn: () => void, ms: number) => unknown;
  readonly clearTimer?: (id: unknown) => void;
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
    typeof obj.issued_at === "number" &&
    typeof obj.expires_at === "number" &&
    Array.isArray(obj.revoked_device_ids) &&
    typeof obj.identity_sig_b64 === "string" &&
    obj.identity_sig_b64.trim().length > 0
  );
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
function parseAfterEpochFromUri(requestUri: string): number | null {
  try {
    const parsed = new URL(requestUri, "https://relay.invalid");
    const raw = parsed.searchParams.get("after_epoch");
    if (raw === null || raw.trim() === "") return null;
    const num = Number(raw);
    if (Number.isSafeInteger(num) && num >= 0) {
      return num;
    }
  } catch {
    // Ignore malformed query string
  }
  return null;
}

function isValidHostEpochMetadata(
  candidate: unknown,
  expectedHostId: string,
): candidate is HostEpochMetadata {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    return false;
  }
  const obj = candidate as Partial<HostEpochMetadata>;
  if (
    typeof obj.host_epoch !== "number" ||
    !Number.isSafeInteger(obj.host_epoch) ||
    obj.host_epoch < 0
  ) {
    return false;
  }
  if (obj.host_id !== undefined && obj.host_id !== expectedHostId) {
    return false;
  }
  return true;
}

export function createNoiseRelayTransport(
  options: NoiseRelayTransportOptions,
): ControlPlaneTransport {
  const crypto = (options.crypto ?? WaylodeCrypto) as NoiseRelayCryptoFacade;
  const createRawSocket = options.createRawSocket ?? defaultCreateRawSocket;
  const now = options.now ?? (() => Date.now());
  const handshakeTimeoutMs =
    options.handshakeTimeoutMs ?? DEFAULT_NOISE_HANDSHAKE_TIMEOUT_MS;
  const scheduleTimer =
    options.scheduleTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer =
    options.clearTimer ??
    ((id: unknown) => clearTimeout(id as ReturnType<typeof setTimeout>));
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

  /**
   * Ed25519-signed zero-knowledge metadata lookup for the paired host's current
   * `host_epoch`. Returns `null` on older relays that do not serve the endpoint
   * or on transient errors so callers can gracefully fall back to `cursor_gap`.
   */
  async function discoverHostEpoch(): Promise<number | null> {
    const pairedHost = options.getPairedHost();
    if (!pairedHost?.hostId) {
      return null;
    }
    const deviceId = options.getDeviceId();
    if (!deviceId || deviceId === "mobile-pending") {
      return null;
    }
    try {
      const meta = await fetchJson<HostEpochMetadata>(
        "GET",
        `/v1/tunnel/epoch?host_id=${encodeURIComponent(pairedHost.hostId)}`,
      );
      if (!isValidHostEpochMetadata(meta, pairedHost.hostId)) {
        return null;
      }
      return meta.host_epoch;
    } catch {
      return null;
    }
  }

  return {
    protocol: "noise_ik_gptf_v1",
    fetchJson,
    discoverHostEpoch,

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
      let tunnelReady = false;
      let flushing = false;
      let outSeq = 0;
      let handshakeTimer: unknown | null = null;
      const pendingOutbound: string[] = [];

      const clearHandshakeTimer = () => {
        if (handshakeTimer !== null) {
          clearTimer(handshakeTimer);
          handshakeTimer = null;
        }
      };

      const armHandshakeTimer = () => {
        clearHandshakeTimer();
        if (handshakeTimeoutMs <= 0) return;
        handshakeTimer = scheduleTimer(() => {
          handshakeTimer = null;
          if (!closed && !tunnelReady) {
            failClosedClose(
              4000,
              "noise_ik_handshake_timeout",
              new Error(
                `Fail-closed: Noise IK handshake did not complete within ${handshakeTimeoutMs}ms.`,
              ),
            );
          }
        }, handshakeTimeoutMs);
      };

      const failClosedClose = (code: number, reason: string, err?: unknown) => {
        if (err !== undefined) {
          errorHandler?.(err);
        }
        if (closed) return;
        closed = true;
        clearHandshakeTimer();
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

        const uriAfterEpoch = parseAfterEpochFromUri(requestUri);

        let socket: RawCarrierSocketLike;
        try {
          socket = createRawSocket(fullUrl, authHeaders);
        } catch (err) {
          failClosedClose(1006, err instanceof Error ? err.message : String(err), err);
          return;
        }
        rawWs = socket;
        armHandshakeTimer();

        socket.onopen = () => {
          if (closed) return;
          const activeHost = options.getPairedHost();
          const setupTunnel = async () => {
            if (!activeHost?.remoteCertJson) {
              throw new Error(
                "Fail-closed: Missing paired host DeviceCertificate v2 during Noise IK setup.",
              );
            }

            const revocations = await fetchJson<SignedRevocationList>(
              "GET",
              "/v1/identity/revocations",
            );
            if (!isValidSignedRevocationList(revocations)) {
              throw new Error(
                "Fail-closed: Relay returned invalid or unsigned SignedRevocationList.",
              );
            }

            const configuredEpoch = options.getHostEpoch();
            const hostEpoch =
              uriAfterEpoch !== null
                ? Math.max(configuredEpoch, uriAfterEpoch)
                : configuredEpoch;
            const streamId = `${activeHost.hostId}:${hostEpoch}`;
            const init = await crypto.tunnelInitiatorNew({
              remote_cert_json: activeHost.remoteCertJson,
              revocations_json: JSON.stringify(revocations),
              min_revocation_version: revocations.version,
              now_sec: Math.floor(now() / 1000),
              stream_id: streamId,
              host_epoch: hostEpoch,
            });
            assertNoRawKeyMaterial(init, "tunnelInitiatorNew");

            tunnelSessionId = init.session_id;
            activeStreamId = streamId;
            activeHostId = activeHost.hostId;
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
                clearHandshakeTimer();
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
          clearHandshakeTimer();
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
          clearHandshakeTimer();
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
