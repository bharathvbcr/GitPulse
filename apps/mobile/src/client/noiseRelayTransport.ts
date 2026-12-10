import {
  WaylodeCrypto,
  assertNoRawKeyMaterial,
  type NativeTransportEvent,
  type NativeTransportState,
  type NativeTransportSubscription,
} from "@waylode/crypto";
import type {
  ConnectionState,
  ControlPlaneTransport,
  EncryptedTunnelSocket,
} from "./ControlPlaneClient";

const LOOPBACK_HOSTS = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);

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
  | "transportOpen"
  | "transportSendEvent"
  | "transportNotifyForeground"
  | "transportNotifyNetworkChanged"
  | "transportUpdateHostEpoch"
  | "transportClose"
  | "addTransportListener"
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
  readonly getLastSeq?: () => number;
  readonly fetchImpl?: RelayFetchImpl;
  readonly crypto?: NoiseRelayCryptoFacade;
  readonly now?: () => number;
  readonly heartbeatIntervalMs?: number;
  readonly readTimeoutMs?: number;
  readonly handshakeTimeoutMs?: number;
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

function assertNativeTransportFacadeAvailable(crypto: NoiseRelayCryptoFacade): void {
  const required: Array<keyof NoiseRelayCryptoFacade> = [
    "signRelayRequest",
    "transportOpen",
    "transportSendEvent",
    "transportNotifyForeground",
    "transportNotifyNetworkChanged",
    "transportUpdateHostEpoch",
    "transportClose",
    "addTransportListener",
  ];
  for (const fnName of required) {
    if (typeof crypto[fnName] !== "function") {
      throw new Error(
        `Fail-closed: Native WaylodeCrypto.${fnName} is unavailable. Plaintext or JS-socket fallback is forbidden.`,
      );
    }
  }
}

function parseCursorFromRequestUri(
  urlOrPath: string,
  fallbackEpoch: number,
  fallbackSeq: number,
): { epoch: number; seq: number } {
  let epoch = fallbackEpoch;
  let seq = fallbackSeq;
  try {
    const queryIdx = urlOrPath.indexOf("?");
    if (queryIdx >= 0) {
      const params = new URLSearchParams(urlOrPath.slice(queryIdx + 1));
      const epRaw = params.get("after_epoch");
      const seqRaw = params.get("after_seq");
      if (epRaw !== null) {
        const parsedEp = Number.parseInt(epRaw, 10);
        if (Number.isFinite(parsedEp) && parsedEp >= 0) {
          epoch = parsedEp;
        }
      }
      if (seqRaw !== null) {
        const parsedSeq = Number.parseInt(seqRaw, 10);
        if (Number.isFinite(parsedSeq) && parsedSeq >= 0) {
          seq = parsedSeq;
        }
      }
    }
  } catch {
    // Use fallback cursor
  }
  return { epoch, seq };
}

function mapNativeState(state: NativeTransportState): ConnectionState {
  return state;
}

/**
 * Thin TypeScript adapter over the native Rust UniFFI transport owner
 * (`waylode-protocol::supervisor::MobileTransportSession`).
 *
 * Native Rust owns:
 * - Ed25519 request-signed WebSocket carrier & `rustls` (`ring` + OS roots) TLS
 * - `/v1/identity/revocations` fetch & monotonicity enforcement
 * - 2-step Noise `IK` handshake with handshake timeout and epoch-change re-handshake
 * - WebSocket `Ping`/`Pong` heartbeat watchdog and jittered reconnect backoff
 * - Strict `OuterFrame` encryption/decryption and fail-closed plaintext rejection
 * - Permanent termination on relay close code `4003`
 *
 * TypeScript only subscribes to decrypted events and connection state callbacks,
 * and forwards OS foreground / network-change lifecycle notifications.
 */
export function createNoiseRelayTransport(
  options: NoiseRelayTransportOptions,
): ControlPlaneTransport {
  const crypto = (options.crypto ?? WaylodeCrypto) as NoiseRelayCryptoFacade;
  const now = options.now ?? (() => Date.now());
  const httpBase = toHttpBaseUrl(options.relayBaseUrl);
  const wsOrigin = toWsOrigin(options.relayBaseUrl);

  async function fetchJson<TResponse>(
    method: "GET" | "POST" | "PUT" | "DELETE",
    path: string,
    body?: unknown,
    extraHeaders?: Record<string, string>,
  ): Promise<TResponse> {
    if (typeof crypto.signRelayRequest !== "function") {
      throw new Error(
        "Fail-closed: Native WaylodeCrypto.signRelayRequest is unavailable.",
      );
    }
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
    managesLifecycle: true,
    fetchJson,

    connectEncrypted(urlOrUri: string): EncryptedTunnelSocket {
      let openHandler: (() => void) | null = null;
      let messageHandler: ((event: { data: string }) => void) | null = null;
      let closeHandler: ((event: { code: number; reason?: string }) => void) | null = null;
      let errorHandler: ((error: unknown) => void) | null = null;
      let stateChangeHandler: ((state: ConnectionState) => void) | null = null;

      let closed = false;
      let sessionId: string | null = null;
      let subscription: NativeTransportSubscription | null = null;
      const pendingOutbound: string[] = [];
      let pendingEpochUpdate: number | null = null;
      let pendingForeground = false;
      let pendingNetworkChange = false;

      const failClosedClose = (code: number, reason: string, err?: unknown) => {
        if (err !== undefined) {
          errorHandler?.(err);
        }
        if (closed) return;
        closed = true;
        subscription?.remove();
        subscription = null;
        const activeId = sessionId;
        sessionId = null;
        if (activeId) {
          void crypto.transportClose(activeId).catch(() => {});
        }
        closeHandler?.({ code, reason });
      };

      const dispatchNativeEvent = (event: NativeTransportEvent) => {
        if (closed || !sessionId || event.session_id !== sessionId) {
          return;
        }
        switch (event.kind) {
          case "state": {
            const mapped = mapNativeState(event.state);
            stateChangeHandler?.(mapped);
            if (mapped === "connected") {
              openHandler?.();
            }
            break;
          }
          case "message": {
            messageHandler?.({ data: event.data });
            break;
          }
          case "error": {
            errorHandler?.(new Error(event.message));
            break;
          }
          case "close": {
            if (event.code === 4003) {
              closed = true;
              subscription?.remove();
              subscription = null;
              sessionId = null;
            }
            closeHandler?.({ code: event.code, reason: event.reason });
            break;
          }
        }
      };

      const flushPendingCommands = async (activeId: string): Promise<void> => {
        if (pendingEpochUpdate !== null) {
          const ep = pendingEpochUpdate;
          pendingEpochUpdate = null;
          await crypto.transportUpdateHostEpoch(activeId, ep);
        }
        if (pendingForeground) {
          pendingForeground = false;
          await crypto.transportNotifyForeground(activeId);
        }
        if (pendingNetworkChange) {
          pendingNetworkChange = false;
          await crypto.transportNotifyNetworkChanged(activeId);
        }
        while (pendingOutbound.length > 0 && !closed && sessionId === activeId) {
          const payloadJson = pendingOutbound.shift()!;
          await crypto.transportSendEvent(activeId, payloadJson);
        }
      };

      const start = async () => {
        try {
          assertNativeTransportFacadeAvailable(crypto);
        } catch (err) {
          failClosedClose(1011, "native_transport_unavailable", err);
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

        try {
          assertSecureRelayUrl(wsOrigin);
          if (!urlOrUri.trim().startsWith("/")) {
            assertSecureRelayUrl(urlOrUri);
          }
        } catch (err) {
          failClosedClose(1008, "insecure_relay_url", err);
          return;
        }

        const cursor = parseCursorFromRequestUri(
          urlOrUri,
          options.getHostEpoch(),
          options.getLastSeq?.() ?? 0,
        );

        let queuedBeforeSessionId: NativeTransportEvent[] = [];
        try {
          subscription = crypto.addTransportListener((event) => {
            if (!sessionId) {
              queuedBeforeSessionId.push(event);
              return;
            }
            dispatchNativeEvent(event);
          });
        } catch (err) {
          failClosedClose(1011, "native_transport_unavailable", err);
          return;
        }

        try {
          const opened = await crypto.transportOpen({
            relay_base_url: `${wsOrigin}/v1/tunnel/ws`,
            host_id: pairedHost.hostId,
            remote_cert_json: pairedHost.remoteCertJson,
            device_cert_json: pairedHost.deviceCertJson,
            initial_host_epoch: Math.max(options.getHostEpoch(), cursor.epoch),
            initial_last_seq: cursor.seq,
            heartbeat_interval_ms: options.heartbeatIntervalMs,
            read_timeout_ms: options.readTimeoutMs,
            handshake_timeout_ms: options.handshakeTimeoutMs,
          });
          assertNoRawKeyMaterial(opened, "transportOpen");
          if (closed) {
            void crypto.transportClose(opened.session_id).catch(() => {});
            return;
          }
          sessionId = opened.session_id;
          const buffered = queuedBeforeSessionId;
          queuedBeforeSessionId = [];
          for (const ev of buffered) {
            dispatchNativeEvent(ev);
          }
          await flushPendingCommands(opened.session_id);
        } catch (err) {
          failClosedClose(1011, "native_transport_open_failed", err);
        }
      };

      void Promise.resolve().then(() => {
        if (!closed) {
          void start();
        }
      });

      return {
        sendEncryptedEvent(payload: Record<string, unknown>) {
          if (closed) return;
          const json = JSON.stringify(payload);
          if (sessionId) {
            void crypto.transportSendEvent(sessionId, json).catch((err) => errorHandler?.(err));
          } else {
            pendingOutbound.push(json);
          }
        },
        notifyForeground() {
          if (closed) return;
          if (sessionId) {
            void crypto.transportNotifyForeground(sessionId).catch((err) => errorHandler?.(err));
          } else {
            pendingForeground = true;
          }
        },
        notifyNetworkChanged() {
          if (closed) return;
          if (sessionId) {
            void crypto
              .transportNotifyNetworkChanged(sessionId)
              .catch((err) => errorHandler?.(err));
          } else {
            pendingNetworkChange = true;
          }
        },
        updateHostEpoch(newEpoch: number) {
          if (closed) return;
          if (sessionId) {
            void crypto
              .transportUpdateHostEpoch(sessionId, newEpoch)
              .catch((err) => errorHandler?.(err));
          } else {
            pendingEpochUpdate = newEpoch;
          }
        },
        close() {
          if (closed) return;
          closed = true;
          subscription?.remove();
          subscription = null;
          const activeId = sessionId;
          sessionId = null;
          if (activeId) {
            void crypto.transportClose(activeId).catch(() => {});
          }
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
        get onstatechange() {
          return stateChangeHandler;
        },
        set onstatechange(handler: ((state: ConnectionState) => void) | null) {
          stateChangeHandler = handler;
        },
      };
    },
  };
}
