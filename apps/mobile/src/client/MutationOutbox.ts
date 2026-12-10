import {
  assertNoRawKeyMaterial,
  assertValidSignedApprovalDecision,
  assertValidSignedSteeringConfirm,
} from "@waylode/crypto";
import type {
  ApprovalDecisionKind,
  ApprovalResolvedEvent,
  SignedApprovalDecision,
  SignedSteeringConfirm,
  SteeringConfirmReq,
  SteeringConfirmResp,
} from "../protocol/types";

export type OutboxItemStatus =
  | "awaiting_reconnect"
  | "pending_host"
  | "host_confirmed"
  | "rejected"
  | "expired"
  | "cancelled";

export type OutboxItemKind = "steering" | "approval";

export interface SteeringOutboxItem {
  readonly kind: "steering";
  /** Correlated by idempotent `request_id`. */
  readonly id: string;
  readonly request_id: string;
  readonly session_key: string;
  readonly expect_route: string;
  readonly text: string;
  readonly confirm_token?: string;
  readonly signed: SignedSteeringConfirm;
  readonly status: OutboxItemStatus;
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
  /** Unix timestamp in seconds (from `signed.expires_at`). */
  readonly expires_at: number;
  readonly attempts: number;
  readonly host_receipt?: SteeringConfirmResp;
  readonly reason?: string;
}

export interface ApprovalOutboxItem {
  readonly kind: "approval";
  /** Correlated by idempotent `ticket_id`. */
  readonly id: string;
  readonly ticket_id: string;
  readonly host_id: string;
  readonly decision: ApprovalDecisionKind;
  readonly signed: SignedApprovalDecision;
  readonly status: OutboxItemStatus;
  readonly created_at_ms: number;
  readonly updated_at_ms: number;
  /** Unix timestamp in seconds (from `signed.expires_at`). */
  readonly expires_at: number;
  readonly attempts: number;
  readonly resolution?: ApprovalResolvedEvent;
  readonly reason?: string;
}

export type MutationOutboxItem = SteeringOutboxItem | ApprovalOutboxItem;

export interface KeyValueStorage {
  getItem(key: string): string | null | Promise<string | null>;
  setItem(key: string, value: string): void | Promise<void>;
  removeItem(key: string): void | Promise<void>;
}

export const DEFAULT_OUTBOX_STORAGE_KEY = "waylode.mobile.mutation_outbox.v1";
const MAX_TERMINAL_ITEMS = 50;

export function createDefaultKeyValueStorage(): KeyValueStorage {
  const g = globalThis as unknown as {
    localStorage?: {
      getItem(k: string): string | null;
      setItem(k: string, v: string): void;
      removeItem(k: string): void;
    };
  };
  if (
    g.localStorage &&
    typeof g.localStorage.getItem === "function" &&
    typeof g.localStorage.setItem === "function" &&
    typeof g.localStorage.removeItem === "function"
  ) {
    return g.localStorage;
  }
  const memory = new Map<string, string>();
  return {
    getItem(key) {
      return memory.get(key) ?? null;
    },
    setItem(key, value) {
      memory.set(key, value);
    },
    removeItem(key) {
      memory.delete(key);
    },
  };
}

function makeCompositeKey(kind: OutboxItemKind, id: string): string {
  return `${kind}:${id}`;
}

export function isActiveOutboxStatus(status: OutboxItemStatus): boolean {
  return status === "awaiting_reconnect" || status === "pending_host";
}

function isValidOutboxStatus(value: unknown): value is OutboxItemStatus {
  return (
    value === "awaiting_reconnect" ||
    value === "pending_host" ||
    value === "host_confirmed" ||
    value === "rejected" ||
    value === "expired" ||
    value === "cancelled"
  );
}

function validateRestoredItem(candidate: unknown): MutationOutboxItem | null {
  if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) {
    return null;
  }
  try {
    assertNoRawKeyMaterial(candidate, "MutationOutbox.hydrate");
  } catch {
    return null;
  }
  const obj = candidate as Partial<MutationOutboxItem>;
  if (!isValidOutboxStatus(obj.status)) return null;
  if (typeof obj.expires_at !== "number" || !Number.isFinite(obj.expires_at)) return null;
  if (typeof obj.created_at_ms !== "number" || typeof obj.updated_at_ms !== "number") return null;

  if (obj.kind === "steering") {
    const steer = obj as Partial<SteeringOutboxItem>;
    if (
      typeof steer.request_id !== "string" ||
      typeof steer.session_key !== "string" ||
      typeof steer.expect_route !== "string" ||
      typeof steer.text !== "string" ||
      !steer.signed
    ) {
      return null;
    }
    try {
      assertValidSignedSteeringConfirm(steer.signed);
    } catch {
      return null;
    }
    return {
      kind: "steering",
      id: steer.request_id,
      request_id: steer.request_id,
      session_key: steer.session_key,
      expect_route: steer.expect_route,
      text: steer.text,
      confirm_token: steer.confirm_token,
      signed: steer.signed,
      status: steer.status!,
      created_at_ms: steer.created_at_ms!,
      updated_at_ms: steer.updated_at_ms!,
      expires_at: steer.signed.expires_at,
      attempts: typeof steer.attempts === "number" ? steer.attempts : 0,
      host_receipt: steer.host_receipt,
      reason: steer.reason,
    };
  }

  if (obj.kind === "approval") {
    const approval = obj as Partial<ApprovalOutboxItem>;
    if (
      typeof approval.ticket_id !== "string" ||
      typeof approval.host_id !== "string" ||
      !approval.signed
    ) {
      return null;
    }
    try {
      assertValidSignedApprovalDecision(approval.signed);
    } catch {
      return null;
    }
    return {
      kind: "approval",
      id: approval.ticket_id,
      ticket_id: approval.ticket_id,
      host_id: approval.signed.host_id,
      decision: approval.signed.decision,
      signed: approval.signed,
      status: approval.status!,
      created_at_ms: approval.created_at_ms!,
      updated_at_ms: approval.updated_at_ms!,
      expires_at: approval.signed.expires_at,
      attempts: typeof approval.attempts === "number" ? approval.attempts : 0,
      resolution: approval.resolution,
      reason: approval.reason,
    };
  }

  return null;
}

/**
 * Durable, idempotent local outbox for hardware-signed mobile mutations (approvals & steering).
 *
 * Security & correctness invariants:
 * - Stores ONLY verified signed envelopes and metadata; raw private keys are rejected via
 *   `assertNoRawKeyMaterial`.
 * - Keyed by idempotent `request_id` (steering) and `ticket_id` (approvals).
 * - Never replays expired payloads (`nowSec >= expires_at`); transitions them to `expired`.
 * - Live interactive mutations (`pty_input`, `steering_preview_req`, `revokeDevice`, pairing)
 *   must never be placed in this outbox.
 */
export class MutationOutbox {
  private items = new Map<string, MutationOutboxItem>();
  private readonly storage: KeyValueStorage;
  private readonly storageKey: string;

  constructor(options?: { storage?: KeyValueStorage; storageKey?: string }) {
    this.storage = options?.storage ?? createDefaultKeyValueStorage();
    this.storageKey = options?.storageKey ?? DEFAULT_OUTBOX_STORAGE_KEY;
  }

  /**
   * Synchronously or asynchronously restores persisted outbox entries.
   * Any previously `pending_host` entries found on cold start are downgraded to
   * `awaiting_reconnect` so they reconcile cleanly after the next `inbox_snapshot`.
   */
  hydrate(onHydrated?: () => void): void {
    let raw: string | null | Promise<string | null>;
    try {
      raw = this.storage.getItem(this.storageKey);
    } catch {
      return;
    }
    if (raw && typeof (raw as Promise<string | null>).then === "function") {
      void (raw as Promise<string | null>)
        .then((resolved) => {
          this.loadSerialized(resolved);
          onHydrated?.();
        })
        .catch(() => {});
      return;
    }
    this.loadSerialized(raw as string | null);
    onHydrated?.();
  }

  private loadSerialized(raw: string | null): void {
    if (!raw) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return;
    }
    if (!Array.isArray(parsed)) return;
    for (const candidate of parsed) {
      const valid = validateRestoredItem(candidate);
      if (!valid) continue;
      // After app restart, an in-flight `pending_host` item has no live tunnel yet.
      const normalized: MutationOutboxItem =
        valid.status === "pending_host" ? { ...valid, status: "awaiting_reconnect" } : valid;
      const key = makeCompositeKey(normalized.kind, normalized.id);
      if (!this.items.has(key)) {
        this.items.set(key, normalized);
      }
    }
  }

  list(): readonly MutationOutboxItem[] {
    return Array.from(this.items.values()).sort((a, b) => b.updated_at_ms - a.updated_at_ms);
  }

  getSteering(requestId: string): SteeringOutboxItem | undefined {
    const item = this.items.get(makeCompositeKey("steering", requestId));
    return item && item.kind === "steering" ? item : undefined;
  }

  getApproval(ticketId: string): ApprovalOutboxItem | undefined {
    const item = this.items.get(makeCompositeKey("approval", ticketId));
    return item && item.kind === "approval" ? item : undefined;
  }

  enqueueSteering(
    req: SteeringConfirmReq,
    status: "awaiting_reconnect" | "pending_host" | "expired",
    nowMs: number,
    reason?: string,
  ): SteeringOutboxItem {
    assertValidSignedSteeringConfirm(req.signed);
    assertNoRawKeyMaterial(req, "MutationOutbox.enqueueSteering");
    if (
      req.signed.request_id !== req.request_id ||
      req.signed.session_key !== req.session_key ||
      req.signed.expect_route !== req.expect_route
    ) {
      throw new Error(
        "SECURITY VIOLATION (Opus #23 P1): SteeringConfirmReq fields do not match SignedSteeringConfirm envelope.",
      );
    }

    const existing = this.getSteering(req.request_id);
    const item: SteeringOutboxItem = {
      kind: "steering",
      id: req.request_id,
      request_id: req.request_id,
      session_key: req.session_key,
      expect_route: req.expect_route,
      text: req.text,
      confirm_token: req.confirm_token,
      signed: req.signed,
      status,
      created_at_ms: existing?.created_at_ms ?? nowMs,
      updated_at_ms: nowMs,
      expires_at: req.signed.expires_at,
      attempts: (existing?.attempts ?? 0) + (status === "pending_host" ? 1 : 0),
      reason,
    };
    this.items.set(makeCompositeKey("steering", req.request_id), item);
    this.persist();
    return item;
  }

  enqueueApproval(
    signed: SignedApprovalDecision,
    status: "awaiting_reconnect" | "pending_host" | "expired",
    nowMs: number,
    reason?: string,
  ): ApprovalOutboxItem {
    assertValidSignedApprovalDecision(signed);
    assertNoRawKeyMaterial(signed, "MutationOutbox.enqueueApproval");

    const existing = this.getApproval(signed.ticket_id);
    const item: ApprovalOutboxItem = {
      kind: "approval",
      id: signed.ticket_id,
      ticket_id: signed.ticket_id,
      host_id: signed.host_id,
      decision: signed.decision,
      signed,
      status,
      created_at_ms: existing?.created_at_ms ?? nowMs,
      updated_at_ms: nowMs,
      expires_at: signed.expires_at,
      attempts: (existing?.attempts ?? 0) + (status === "pending_host" ? 1 : 0),
      reason,
    };
    this.items.set(makeCompositeKey("approval", signed.ticket_id), item);
    this.persist();
    return item;
  }

  markPendingHost(
    kind: OutboxItemKind,
    id: string,
    nowMs: number,
  ): MutationOutboxItem | undefined {
    const key = makeCompositeKey(kind, id);
    const existing = this.items.get(key);
    if (!existing) return undefined;
    const next: MutationOutboxItem = {
      ...existing,
      status: "pending_host",
      updated_at_ms: nowMs,
      attempts: existing.attempts + 1,
      reason: undefined,
    };
    this.items.set(key, next);
    this.persist();
    return next;
  }

  markAwaitingReconnect(
    kind: OutboxItemKind,
    id: string,
    nowMs: number,
    reason?: string,
  ): MutationOutboxItem | undefined {
    const key = makeCompositeKey(kind, id);
    const existing = this.items.get(key);
    if (!existing || !isActiveOutboxStatus(existing.status)) return undefined;
    const next: MutationOutboxItem = {
      ...existing,
      status: "awaiting_reconnect",
      updated_at_ms: nowMs,
      reason,
    };
    this.items.set(key, next);
    this.persist();
    return next;
  }

  /**
   * Transitions all in-flight `pending_host` items back to `awaiting_reconnect`
   * when the tunnel disconnects, or to `expired` if their `expires_at` has elapsed.
   */
  transitionPendingOnDisconnect(nowMs: number): readonly MutationOutboxItem[] {
    const nowSec = Math.floor(nowMs / 1000);
    const expired: MutationOutboxItem[] = [];
    let changed = false;

    for (const [key, item] of this.items.entries()) {
      if (item.status !== "pending_host") continue;
      if (nowSec >= item.expires_at) {
        const next: MutationOutboxItem = {
          ...item,
          status: "expired",
          updated_at_ms: nowMs,
          reason: "Signed payload expired before host confirmation.",
        };
        this.items.set(key, next);
        expired.push(next);
        changed = true;
      } else {
        const next: MutationOutboxItem = {
          ...item,
          status: "awaiting_reconnect",
          updated_at_ms: nowMs,
        };
        this.items.set(key, next);
        changed = true;
      }
    }

    if (changed) {
      this.persist();
    }
    return expired;
  }

  /**
   * Cancels all active items when this device is revoked and can no longer reach the host.
   */
  rejectAllActive(reason: string, nowMs: number): void {
    let changed = false;
    for (const [key, item] of this.items.entries()) {
      if (!isActiveOutboxStatus(item.status)) continue;
      this.items.set(key, {
        ...item,
        status: "rejected",
        updated_at_ms: nowMs,
        reason,
      });
      changed = true;
    }
    if (changed) {
      this.persist();
    }
  }

  resolveSteering(
    resp: SteeringConfirmResp,
    nowMs: number,
  ): SteeringOutboxItem | undefined {
    const key = makeCompositeKey("steering", resp.request_id);
    const existing = this.items.get(key);
    if (!existing || existing.kind !== "steering") return undefined;

    let nextStatus: OutboxItemStatus;
    if (resp.status === "delivered" || resp.status === "queued") {
      nextStatus = "host_confirmed";
    } else if (resp.status === "expired") {
      nextStatus = "expired";
    } else {
      nextStatus = "rejected";
    }

    const next: SteeringOutboxItem = {
      ...existing,
      status: nextStatus,
      updated_at_ms: nowMs,
      host_receipt: resp,
      reason: resp.reason,
    };
    this.items.set(key, next);
    this.persist();
    return next;
  }

  resolveApproval(
    event: ApprovalResolvedEvent,
    nowMs: number,
  ): ApprovalOutboxItem | undefined {
    const key = makeCompositeKey("approval", event.ticket_id);
    const existing = this.items.get(key);
    if (!existing || existing.kind !== "approval") return undefined;

    let nextStatus: OutboxItemStatus;
    switch (event.outcome) {
      case "applied":
        nextStatus = "host_confirmed";
        break;
      case "expired":
        nextStatus = "expired";
        break;
      case "cancelled":
        nextStatus = "cancelled";
        break;
      case "not_applied":
      case "rejected":
      case "revoked":
        nextStatus = "rejected";
        break;
    }

    const next: ApprovalOutboxItem = {
      ...existing,
      status: nextStatus,
      updated_at_ms: nowMs,
      resolution: event,
      reason: event.reason,
    };
    this.items.set(key, next);
    this.persist();
    return next;
  }

  markApprovalSuperseded(
    ticketId: string,
    reason: string,
    nowMs: number,
  ): ApprovalOutboxItem | undefined {
    const key = makeCompositeKey("approval", ticketId);
    const existing = this.items.get(key);
    if (!existing || existing.kind !== "approval") return undefined;
    const next: ApprovalOutboxItem = {
      ...existing,
      status: "rejected",
      updated_at_ms: nowMs,
      reason,
    };
    this.items.set(key, next);
    this.persist();
    return next;
  }

  /**
   * Cancels an `awaiting_reconnect` item so it will never be replayed on reconnect.
   */
  cancel(kind: OutboxItemKind, id: string, nowMs: number): boolean {
    const key = makeCompositeKey(kind, id);
    const existing = this.items.get(key);
    if (!existing || existing.status !== "awaiting_reconnect") {
      return false;
    }
    this.items.set(key, {
      ...existing,
      status: "cancelled",
      updated_at_ms: nowMs,
      reason: "Cancelled by operator before reconnect.",
    });
    this.persist();
    return true;
  }

  /**
   * Transitions any active (`awaiting_reconnect` or `pending_host`) item whose
   * `expires_at` has passed (`nowSec >= expires_at`) to `expired` and returns them.
   */
  purgeExpired(nowMs: number): readonly MutationOutboxItem[] {
    const nowSec = Math.floor(nowMs / 1000);
    const newlyExpired: MutationOutboxItem[] = [];

    for (const [key, item] of this.items.entries()) {
      if (!isActiveOutboxStatus(item.status)) continue;
      if (nowSec >= item.expires_at) {
        const next: MutationOutboxItem = {
          ...item,
          status: "expired",
          updated_at_ms: nowMs,
          reason: "Signed payload expired before host confirmation.",
        };
        this.items.set(key, next);
        newlyExpired.push(next);
      }
    }

    if (newlyExpired.length > 0) {
      this.persist();
    }
    return newlyExpired;
  }

  /**
   * Returns all unexpired items in `awaiting_reconnect` state ordered oldest-first for FIFO replay.
   */
  getReplayable(nowMs: number): readonly MutationOutboxItem[] {
    const nowSec = Math.floor(nowMs / 1000);
    return Array.from(this.items.values())
      .filter((item) => item.status === "awaiting_reconnect" && nowSec < item.expires_at)
      .sort((a, b) => a.created_at_ms - b.created_at_ms);
  }

  private trimTerminalItems(): void {
    const terminal = Array.from(this.items.entries())
      .filter(([, item]) => !isActiveOutboxStatus(item.status))
      .sort((a, b) => b[1].updated_at_ms - a[1].updated_at_ms);

    if (terminal.length <= MAX_TERMINAL_ITEMS) return;
    for (const [key] of terminal.slice(MAX_TERMINAL_ITEMS)) {
      this.items.delete(key);
    }
  }

  private persist(): void {
    this.trimTerminalItems();
    const serialized = Array.from(this.items.values());
    assertNoRawKeyMaterial(serialized, "MutationOutbox.persist");
    try {
      void this.storage.setItem(this.storageKey, JSON.stringify(serialized));
    } catch {
      // Best-effort persistence if storage quota is exceeded
    }
  }
}
