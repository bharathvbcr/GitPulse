/**
 * Generation-guarded tunnel session supervisor shared across TypeScript clients.
 *
 * Owns:
 * - Monotonic connection generation IDs so superseded socket callbacks (`onopen`,
 *   `onmessage`, `onclose`, `onerror`) and in-flight async epoch lookups are
 *   strictly discarded without mutating active state or spawning duplicate timers.
 * - Pre-handshake authoritative `host_epoch` discovery with graceful fallback.
 * - Bounded jittered exponential reconnect backoff (`250ms..15_000ms`), failing
 *   closed on close code `4003` (`WS_CLOSE_REVOKED`) or explicit revocation.
 * - Bounded handshake timeout and encrypted `ping`/`pong` heartbeat watchdogs.
 * - Mobile/desktop lifecycle triggers (`handleAppStateChange`, `handleNetworkChange`,
 *   `reconnectForEpoch`).
 *
 * Pure TypeScript — zero DOM, Svelte, React Native, or Tauri imports.
 */

import {
  computeReconnectDelayMs,
  WS_CLOSE_REVOKED,
  type TimerAdapter,
} from "./ControlPlaneClient";

export const DEFAULT_HANDSHAKE_TIMEOUT_MS = 10_000;
export const DEFAULT_HEARTBEAT_INTERVAL_MS = 15_000;
export const DEFAULT_HEARTBEAT_TIMEOUT_MS = 10_000;
export const WS_CLOSE_HEARTBEAT_TIMEOUT = 4000;
export const WS_CLOSE_HANDSHAKE_TIMEOUT = 4000;

export interface SupervisedSocket {
  close(code?: number, reason?: string): void;
  sendPing?(tsMs: number): void;
}

export interface SupervisedSocketCallbacks {
  readonly onOpen: () => void;
  readonly onMessage: (raw: string) => void;
  readonly onClose: (code: number, reason: string) => void;
  readonly onError: (error: unknown) => void;
}

export interface TunnelSessionSupervisorOptions<
  TSocket extends SupervisedSocket = SupervisedSocket,
> {
  /**
   * Opens a new transport socket for `generation`, wiring the supervisor's
   * generation-guarded callbacks. `epoch` is provided when pre-handshake
   * discovery or an explicit epoch-advance reconnect resolved an authoritative epoch.
   */
  readonly openSocket: (
    epoch: number | undefined,
    callbacks: SupervisedSocketCallbacks,
    generation: number,
  ) => TSocket;
  /** Optional async pre-handshake host epoch discovery hook. */
  readonly discoverEpoch?: () => Promise<number | null>;
  /** Invoked whenever an authoritative host epoch is discovered or requested. */
  readonly onEpochDiscovered?: (epoch: number) => void;
  /** Invoked when the active generation's socket completes handshake/open. */
  readonly onOpen?: (socket: TSocket, generation: number) => void;
  /** Invoked when a message arrives on the active generation's socket. */
  readonly onMessage?: (raw: string, generation: number) => void;
  /** Invoked when an error occurs on the active generation's socket. */
  readonly onError?: (error: unknown, generation: number) => void;
  /** Invoked when the active generation's socket closes (non-revoked). */
  readonly onClose?: (
    code: number,
    reason: string,
    willReconnect: boolean,
    generation: number,
  ) => void;
  /** Invoked when close code `4003` (`WS_CLOSE_REVOKED`) is received. */
  readonly onRevoked?: (reason: string) => void;
  /** Invoked when a reconnect backoff timer is scheduled. */
  readonly onReconnectScheduled?: (delayMs: number, attempt: number) => void;
  /** Optional heartbeat ping sender for the active socket. */
  readonly sendPing?: (socket: TSocket, tsMs: number) => void;
  /** Handshake deadline in ms (`0` disables; defaults to `10_000`). */
  readonly handshakeTimeoutMs?: number;
  /** Heartbeat ping interval in ms (`0` disables; defaults to `15_000`). */
  readonly heartbeatIntervalMs?: number;
  /** Heartbeat pong deadline in ms (`0` disables; defaults to `10_000`). */
  readonly heartbeatTimeoutMs?: number;
  readonly now?: () => number;
  readonly random?: () => number;
  readonly timers?: TimerAdapter;
}

function defaultSupervisorTimers(): TimerAdapter {
  const g = globalThis as unknown as {
    setTimeout?: (fn: () => void, ms: number) => unknown;
    clearTimeout?: (handle: unknown) => void;
  };
  return {
    setTimeout: (fn, ms) => {
      if (typeof g.setTimeout !== "function") {
        throw new Error("TimerAdapter.setTimeout unavailable in this runtime");
      }
      return g.setTimeout(fn, ms);
    },
    clearTimeout: (handle) => {
      if (typeof g.clearTimeout === "function") {
        g.clearTimeout(handle);
      }
    },
  };
}

export class TunnelSessionSupervisor<
  TSocket extends SupervisedSocket = SupervisedSocket,
> {
  private readonly now: () => number;
  private readonly random: () => number;
  private readonly timers: TimerAdapter;
  private readonly handshakeTimeoutMs: number;
  private readonly heartbeatIntervalMs: number;
  private readonly heartbeatTimeoutMs: number;

  private generation = 0;
  private activeSocket: TSocket | null = null;
  private connected = false;
  private manuallyStopped = false;
  private revoked = false;
  private networkOnline = true;
  private reconnectAttempt = 0;

  private reconnectTimer: unknown | null = null;
  private handshakeTimer: unknown | null = null;
  private heartbeatIntervalTimer: unknown | null = null;
  private heartbeatTimeoutTimer: unknown | null = null;

  constructor(
    private readonly options: TunnelSessionSupervisorOptions<TSocket>,
  ) {
    this.now = options.now ?? (() => Date.now());
    this.random = options.random ?? (() => Math.random());
    this.timers = options.timers ?? defaultSupervisorTimers();
    this.handshakeTimeoutMs =
      options.handshakeTimeoutMs ?? DEFAULT_HANDSHAKE_TIMEOUT_MS;
    this.heartbeatIntervalMs =
      options.heartbeatIntervalMs ?? DEFAULT_HEARTBEAT_INTERVAL_MS;
    this.heartbeatTimeoutMs =
      options.heartbeatTimeoutMs ?? DEFAULT_HEARTBEAT_TIMEOUT_MS;
  }

  public getGeneration(): number {
    return this.generation;
  }

  public getActiveSocket(): TSocket | null {
    return this.activeSocket;
  }

  public getReconnectAttempt(): number {
    return this.reconnectAttempt;
  }

  public isConnected(): boolean {
    return this.connected;
  }

  public isRevoked(): boolean {
    return this.revoked;
  }

  public isNetworkOnline(): boolean {
    return this.networkOnline;
  }

  /** Starts or recycles the supervised connection under a fresh generation ID. */
  public connect(): void {
    if (this.revoked) {
      return;
    }
    this.manuallyStopped = false;
    this.startConnection(undefined, false);
  }

  /** Stops the supervisor cleanly, closing any active socket and clearing all timers. */
  public disconnect(reason = "client_disconnect"): void {
    this.manuallyStopped = true;
    this.generation += 1;
    this.clearAllTimers();
    const prev = this.activeSocket;
    this.activeSocket = null;
    this.connected = false;
    prev?.close(1000, reason);
  }

  /** Permanently revokes the session so no future connect or lifecycle event reconnects. */
  public markRevoked(reason = "revoked"): void {
    this.revoked = true;
    this.manuallyStopped = true;
    this.generation += 1;
    this.clearAllTimers();
    const prev = this.activeSocket;
    this.activeSocket = null;
    this.connected = false;
    prev?.close(1000, reason);
  }

  /**
   * Handles OS foreground/background transitions (e.g. React Native `AppState`).
   * Returning to `"active"` increments the generation, closes any stale socket,
   * re-discovers the active host epoch, and reconnects cleanly.
   */
  public handleAppStateChange(nextState: string): void {
    if (this.revoked || this.manuallyStopped) {
      return;
    }
    if (nextState === "active") {
      this.reconnectAttempt = 0;
      if (this.networkOnline) {
        this.startConnection(undefined, false);
      }
    }
  }

  /**
   * Handles network reachability or interface changes (e.g. Wi-Fi <-> cellular).
   * Going offline tears down the active socket and pauses retries; coming online
   * or switching interfaces advances generation, re-discovers epoch, and reconnects.
   */
  public handleNetworkChange(connected: boolean): void {
    this.networkOnline = connected;
    if (this.revoked || this.manuallyStopped) {
      return;
    }
    if (!connected) {
      const gen = ++this.generation;
      this.clearAllTimers();
      const prev = this.activeSocket;
      this.activeSocket = null;
      this.connected = false;
      prev?.close(1001, "network_offline");
      this.options.onClose?.(1001, "network_offline", false, gen);
      return;
    }
    this.reconnectAttempt = 0;
    this.startConnection(undefined, false);
  }

  /**
   * Forces an immediate generation-guarded re-handshake for a newer `host_epoch`
   * (e.g. when a mid-session `cursor_gap` reports a newer `current_epoch`).
   */
  public reconnectForEpoch(newEpoch: number): void {
    if (this.revoked || this.manuallyStopped) {
      return;
    }
    this.reconnectAttempt = 0;
    this.startConnection(newEpoch, true);
  }

  /**
   * Records inbound encrypted activity or a `pong` frame, clearing any pending
   * heartbeat pong deadline and resetting the heartbeat interval.
   */
  public recordInboundActivity(): void {
    if (!this.connected || this.revoked || this.manuallyStopped) {
      return;
    }
    if (this.heartbeatTimeoutTimer !== null) {
      this.clearHeartbeatTimeoutTimer();
      this.scheduleNextHeartbeat(this.generation);
    }
  }

  private startConnection(
    explicitEpoch: number | undefined,
    skipDiscovery: boolean,
  ): void {
    const gen = ++this.generation;
    this.clearAllTimers();
    const prev = this.activeSocket;
    this.activeSocket = null;
    this.connected = false;
    prev?.close(1000, "superseded");

    if (!skipDiscovery && this.options.discoverEpoch) {
      void this.options
        .discoverEpoch()
        .then((discovered) => {
          if (gen !== this.generation || this.manuallyStopped || this.revoked) {
            return;
          }
          if (
            typeof discovered === "number" &&
            Number.isSafeInteger(discovered) &&
            discovered >= 0
          ) {
            this.options.onEpochDiscovered?.(discovered);
            this.openForGeneration(gen, discovered);
          } else {
            this.openForGeneration(gen, explicitEpoch);
          }
        })
        .catch(() => {
          if (gen !== this.generation || this.manuallyStopped || this.revoked) {
            return;
          }
          // Graceful fallback when epoch discovery endpoint is unavailable.
          this.openForGeneration(gen, explicitEpoch);
        });
      return;
    }

    if (explicitEpoch !== undefined) {
      this.options.onEpochDiscovered?.(explicitEpoch);
    }
    this.openForGeneration(gen, explicitEpoch);
  }

  private openForGeneration(gen: number, epoch: number | undefined): void {
    if (gen !== this.generation || this.manuallyStopped || this.revoked) {
      return;
    }

    let socketRef: TSocket | null = null;

    const callbacks: SupervisedSocketCallbacks = {
      onOpen: () => {
        if (gen !== this.generation) {
          return;
        }
        this.clearHandshakeTimer();
        this.reconnectAttempt = 0;
        this.connected = true;
        if (socketRef) {
          this.options.onOpen?.(socketRef, gen);
        }
        this.scheduleNextHeartbeat(gen);
      },
      onMessage: (raw) => {
        if (gen !== this.generation) {
          return;
        }
        this.recordInboundActivity();
        this.options.onMessage?.(raw, gen);
      },
      onError: (err) => {
        if (gen !== this.generation) {
          return;
        }
        this.options.onError?.(err, gen);
      },
      onClose: (code, reason) => {
        if (gen !== this.generation) {
          return;
        }
        this.activeSocket = null;
        this.connected = false;
        this.clearAllTimers();

        if (code === WS_CLOSE_REVOKED) {
          this.revoked = true;
          this.manuallyStopped = true;
          this.generation += 1;
          this.options.onRevoked?.(
            reason ||
              "Device revoked or remote_control entitlement downgraded (close 4003).",
          );
          return;
        }

        const willReconnect =
          !this.manuallyStopped && !this.revoked && this.networkOnline;
        this.options.onClose?.(code, reason, willReconnect, gen);
        if (willReconnect) {
          this.scheduleReconnect(gen);
        }
      },
    };

    const socket = this.options.openSocket(epoch, callbacks, gen);
    socketRef = socket;

    // Only keep socket if openSocket did not synchronously supersede or close it.
    if (gen !== this.generation) {
      socket.close(1000, "superseded");
      return;
    }
    this.activeSocket = socket;

    if (!this.connected && this.handshakeTimeoutMs > 0) {
      this.armHandshakeTimer(gen, socket);
    }
  }

  private armHandshakeTimer(gen: number, socket: TSocket): void {
    this.clearHandshakeTimer();
    this.handshakeTimer = this.timers.setTimeout(() => {
      this.handshakeTimer = null;
      if (
        gen !== this.generation ||
        this.connected ||
        this.manuallyStopped ||
        this.revoked
      ) {
        return;
      }
      this.recycleTimedOutSocket(
        gen,
        socket,
        WS_CLOSE_HANDSHAKE_TIMEOUT,
        "handshake_timeout",
      );
    }, this.handshakeTimeoutMs);
  }

  private scheduleNextHeartbeat(gen: number): void {
    if (
      gen !== this.generation ||
      !this.connected ||
      !this.activeSocket ||
      this.heartbeatIntervalMs <= 0
    ) {
      return;
    }
    const canSendPing =
      typeof this.options.sendPing === "function" ||
      typeof this.activeSocket.sendPing === "function";
    if (!canSendPing) {
      return;
    }

    this.clearHeartbeatTimers();
    this.heartbeatIntervalTimer = this.timers.setTimeout(() => {
      this.heartbeatIntervalTimer = null;
      if (
        gen !== this.generation ||
        !this.connected ||
        !this.activeSocket ||
        this.manuallyStopped ||
        this.revoked
      ) {
        return;
      }
      const socket = this.activeSocket;
      const tsMs = this.now();
      if (this.options.sendPing) {
        this.options.sendPing(socket, tsMs);
      } else {
        socket.sendPing?.(tsMs);
      }
      if (this.heartbeatTimeoutMs > 0) {
        this.heartbeatTimeoutTimer = this.timers.setTimeout(() => {
          this.heartbeatTimeoutTimer = null;
          if (
            gen !== this.generation ||
            !this.connected ||
            this.manuallyStopped ||
            this.revoked
          ) {
            return;
          }
          this.recycleTimedOutSocket(
            gen,
            socket,
            WS_CLOSE_HEARTBEAT_TIMEOUT,
            "heartbeat_timeout",
          );
        }, this.heartbeatTimeoutMs);
      } else {
        this.scheduleNextHeartbeat(gen);
      }
    }, this.heartbeatIntervalMs);
  }

  private recycleTimedOutSocket(
    gen: number,
    socket: TSocket,
    code: number,
    reason: string,
  ): void {
    // Advance generation first so any close callback from `socket.close()` is discarded.
    const nextGen = ++this.generation;
    this.activeSocket = null;
    this.connected = false;
    this.clearAllTimers();
    socket.close(code, reason);

    const willReconnect =
      !this.manuallyStopped && !this.revoked && this.networkOnline;
    this.options.onClose?.(code, reason, willReconnect, gen);
    if (willReconnect) {
      this.scheduleReconnect(nextGen);
    }
  }

  private scheduleReconnect(expectedGen: number): void {
    this.clearAllTimers();
    const delayMs = computeReconnectDelayMs(
      this.reconnectAttempt,
      this.random(),
    );
    this.reconnectAttempt += 1;
    this.options.onReconnectScheduled?.(delayMs, this.reconnectAttempt);
    this.reconnectTimer = this.timers.setTimeout(() => {
      this.reconnectTimer = null;
      if (
        expectedGen !== this.generation ||
        this.manuallyStopped ||
        this.revoked ||
        !this.networkOnline
      ) {
        return;
      }
      this.startConnection(undefined, false);
    }, delayMs);
  }

  private clearAllTimers(): void {
    this.clearReconnectTimer();
    this.clearHandshakeTimer();
    this.clearHeartbeatTimers();
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      this.timers.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private clearHandshakeTimer(): void {
    if (this.handshakeTimer !== null) {
      this.timers.clearTimeout(this.handshakeTimer);
      this.handshakeTimer = null;
    }
  }

  private clearHeartbeatTimers(): void {
    if (this.heartbeatIntervalTimer !== null) {
      this.timers.clearTimeout(this.heartbeatIntervalTimer);
      this.heartbeatIntervalTimer = null;
    }
    this.clearHeartbeatTimeoutTimer();
  }

  private clearHeartbeatTimeoutTimer(): void {
    if (this.heartbeatTimeoutTimer !== null) {
      this.timers.clearTimeout(this.heartbeatTimeoutTimer);
      this.heartbeatTimeoutTimer = null;
    }
  }
}
