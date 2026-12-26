// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  WaylodeCrypto,
  assertNoRawKeyMaterial,
} from "@waylode/crypto";
import { MAX_CONTROL_FRAME_BYTES, MAX_PTY_FRAME_BYTES } from "@waylode/core/protocol";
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
  /**
   * The newest revocation list the native side verified. An older one is a
   * rollback: a relay serving it would be hiding a revocation. Pass one object
   * to every transport for the same account, so a new transport remembers.
   */
  readonly revocationMark?: { version: number };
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

/** An inbound frame did not arrive, or did not decrypt, so an event is missing. */
export class TunnelFrameLostError extends Error {
  constructor(cause: unknown) {
    super(`An inbound frame was lost (${String(cause)}).`);
    this.name = "TunnelFrameLostError";
  }
}

/**
 * `TunnelSession` refuses frame 100,000 in either direction and cannot rekey in
 * place, so the tunnel is replaced before that.
 */
export const REKEY_AFTER_FRAMES = 90_000;

/** The frame's own number, from the 8 bytes `TunnelSession` puts first, or 0. */
function sealedFrameNumber(ciphertextB64: string): number {
  try {
    const head = atob(ciphertextB64.slice(0, 12));
    let n = 0;
    for (let i = 0; i < 8; i += 1) n = n * 256 + head.charCodeAt(i);
    return Number.isSafeInteger(n) ? n : 0;
  } catch {
    return 0;
  }
}

/** The 8-byte sequence prefix and the 16-byte tag `TunnelSession` adds. */
const TUNNEL_OVERHEAD_BYTES = 24;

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

/** A socket may refuse a close code, or be closed already; either way it is done. */
function closeSocket(socket: RawCarrierSocketLike | null, code?: number, reason?: string): void {
  try {
    socket?.close(code, reason);
  } catch {
    try {
      socket?.close();
    } catch {
      // Already gone.
    }
  }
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

function parseHostEpochFromStreamId(streamId: string): number | null {
  const idx = streamId.lastIndexOf(":");
  if (idx < 0 || idx === streamId.length - 1) return null;
  const parsed = Number(streamId.slice(idx + 1));
  if (!Number.isSafeInteger(parsed) || parsed < 0) return null;
  return parsed;
}

/**
 * Fail-closed Noise `IK` (`GPTF` v1) + Ed25519 request-signed `ControlPlaneTransport`.
 *
 * Security invariants:
 * - Enforces non-loopback `https://` / `wss://` only (`http://` / `ws://` strictly for
 *   `127.0.0.1`, `localhost`, `[::1]`).
 * - Signs every relay HTTP request and WebSocket upgrade with Ed25519 via `WaylodeCrypto.signRelayRequest`.
 * - Completes a 2-step Noise `IK` handshake wrapped inside `GPTF` v1 `OuterFrame` envelopes
 *   (`class: "control"`, `seq: 0`, `msg1` -> `msg2` -> `tunnelHandshakeComplete`) bound to
 *   `(stream_id = "<host_id>:<host_epoch>", host_epoch)` and a 1024-bit sliding replay window
 *   in Rust `TunnelSession`.
 * - Never sends or accepts unencrypted `ControlPlaneEvent` JSON on the wire.
 */
export function createNoiseRelayTransport(
  options: NoiseRelayTransportOptions,
): ControlPlaneTransport {
  const crypto = (options.crypto ?? WaylodeCrypto) as NoiseRelayCryptoFacade;
  const createRawSocket = options.createRawSocket ?? defaultCreateRawSocket;
  const now = options.now ?? (() => Date.now());
  const httpBase = toHttpBaseUrl(options.relayBaseUrl);
  const wsOrigin = toWsOrigin(options.relayBaseUrl);
  const revocationMark = options.revocationMark ?? { version: 0 };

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

    connectEncrypted(urlOrUri: string, extraHeaders?: Record<string, string>): EncryptedTunnelSocket {
      let openHandler: (() => void) | null = null;
      let messageHandler: EncryptedTunnelSocket["onmessage"] = null;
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
      const pendingOutbound: string[] = [];
      // Decrypts run one at a time, in arrival order. Started together they
      // finish in any order, and a delta could land after the one replacing it.
      let inbound: Promise<void> = Promise.resolve();
      // The host numbers a tunnel's frames 1, 2, 3 under encryption, so a jump
      // shows a frame the relay dropped without a word.
      let highestInbound = 0;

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
        const socket = rawWs;
        rawWs = null;
        closeSocket(socket, code, reason);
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
            if (closed || !rawWs) return;
            outSeq += 1;
            const frameClass = classifyOutboundFrame(plaintext);
            const frame: OuterFrame = {
              v: 1,
              frame_id: `${activeStreamId}:${outSeq}`,
              stream_id: activeStreamId,
              seq: outSeq,
              from_device: options.getDeviceId(),
              to_devices: [pairedHost.hostId],
              // The relay must never keep a keystroke to deliver later.
              ttl_sec: frameClass === "pty" ? 0 : 120,
              class: frameClass,
              ciphertext_b64: ct,
            };
            rawWs.send(JSON.stringify(frame));
            if (outSeq >= REKEY_AFTER_FRAMES) {
              failClosedClose(1012, "rekey_required");
              return;
            }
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

            const revocations = await fetchJson<SignedRevocationList>(
              "GET",
              "/v1/identity/revocations",
            );
            if (!isValidSignedRevocationList(revocations)) {
              throw new Error(
                "Fail-closed: Relay returned invalid or unsigned SignedRevocationList.",
              );
            }

            const hostEpoch = options.getHostEpoch();
            const streamId = `${activeHost.hostId}:${hostEpoch}`;
            const init = await crypto.tunnelInitiatorNew({
              remote_cert_json: activeHost.remoteCertJson,
              revocations_json: JSON.stringify(revocations),
              min_revocation_version: revocationMark.version,
              now_sec: Math.floor(now() / 1000),
              stream_id: streamId,
              host_epoch: hostEpoch,
            });
            assertNoRawKeyMaterial(init, "tunnelInitiatorNew");
            revocationMark.version = Math.max(revocationMark.version, revocations.version);
            if (closed) {
              void crypto.tunnelClose(init.session_id).catch(() => {});
              return;
            }

            tunnelSessionId = init.session_id;
            activeStreamId = streamId;
            activeHostId = activeHost.hostId;
            tunnelReady = false;

            const hsFrame1: OuterFrame = {
              v: 1,
              frame_id: `${streamId}:hs1`,
              stream_id: streamId,
              seq: 0,
              from_device: deviceId,
              to_devices: [activeHost.hostId],
              ttl_sec: 30,
              class: "control",
              ciphertext_b64: init.handshake_init_b64,
            };
            socket.send(JSON.stringify(hsFrame1));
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

          if (rec.v === 1 && typeof rec.ciphertext_b64 === "string") {
            const frame = parsed as OuterFrame;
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

            if (!tunnelReady) {
              if (
                !tunnelSessionId ||
                frame.class !== "control" ||
                frame.seq !== 0 ||
                !frame.ciphertext_b64
              ) {
                // Live or relay-buffered host frames can race the handshake; drop
                // them and keep it alive (the client resyncs once it opens).
                errorHandler?.(
                  new Error("Fail-closed: Received GPTF OuterFrame before Noise IK completed."),
                );
                return;
              }
              void crypto
                .tunnelHandshakeComplete(tunnelSessionId, frame.ciphertext_b64)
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

            if (!tunnelSessionId) {
              errorHandler?.(
                new Error("Fail-closed: Noise IK session missing during transport decrypt."),
              );
              return;
            }

            const hostEpoch = parseHostEpochFromStreamId(frame.stream_id) ?? undefined;
            const sessionId = tunnelSessionId;
            inbound = inbound.then(async () => {
              if (closed) return;
              const number = sealedFrameNumber(frame.ciphertext_b64);
              let data: string;
              try {
                data = base64ToUtf8(await crypto.tunnelDecrypt(sessionId, frame.ciphertext_b64));
              } catch (err) {
                // A second copy of a frame that did arrive leaves no hole.
                const repeat = number > 0 && number <= highestInbound;
                if (!closed) errorHandler?.(repeat ? err : new TunnelFrameLostError(err));
                return;
              }
              if (closed) return;
              try {
                messageHandler?.({ data, seq: frame.seq, hostEpoch });
              } catch (err) {
                errorHandler?.(err);
              }
              if (closed || number === 0) return;
              if (number > highestInbound + 1) {
                errorHandler?.(
                  new TunnelFrameLostError(`frame ${number} followed ${highestInbound}`),
                );
              }
              highestInbound = Math.max(highestInbound, number);
              // The host's own count: lost frames use up its limit too.
              if (number >= REKEY_AFTER_FRAMES) {
                failClosedClose(1012, "rekey_required");
              }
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
          const plaintext = JSON.stringify(payload);
          const limit =
            classifyOutboundFrame(plaintext) === "pty"
              ? MAX_PTY_FRAME_BYTES
              : MAX_CONTROL_FRAME_BYTES;
          if (new TextEncoder().encode(plaintext).length + TUNNEL_OVERHEAD_BYTES > limit) {
            throw new Error("This message is too long to send to the host.");
          }
          pendingOutbound.push(plaintext);
          if (rawWs && tunnelReady && tunnelSessionId) {
            // The frame being sent is gone, so this tunnel has a hole in it.
            void flushOutbound().catch((err) =>
              failClosedClose(1011, "tunnel_encrypt_failed", err),
            );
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
          const socket = rawWs;
          rawWs = null;
          closeSocket(socket, code, reason);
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
        set onmessage(handler: EncryptedTunnelSocket["onmessage"]) {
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
