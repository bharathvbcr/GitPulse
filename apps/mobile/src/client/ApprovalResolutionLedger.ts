import type { ApprovalDecisionKind, ApprovalResolvedEvent } from "../protocol/types";
import { createDefaultKeyValueStorage, type KeyValueStorage } from "./MutationOutbox";

export type ApprovalResolutionSource =
  | "mobile_confirmed"
  | "desktop_superseded"
  | "desktop_resolved"
  | "cancelled"
  | "expired"
  | "rejected"
  | "revoked";

export interface ApprovalResolutionRecord {
  readonly ticket_id: string;
  readonly host_id: string;
  readonly outcome: ApprovalResolvedEvent["outcome"];
  readonly applied_decision?: ApprovalDecisionKind;
  readonly resolved_by?: string;
  readonly reason?: string;
  readonly resolved_at: number;
  readonly source: ApprovalResolutionSource;
  readonly mobile_decision_attempted?: ApprovalDecisionKind;
  readonly recorded_at_ms: number;
}

export const DEFAULT_APPROVAL_LEDGER_STORAGE_KEY =
  "waylode.mobile.approval_resolution_ledger.v1";
export const MAX_APPROVAL_LEDGER_ENTRIES = 100;

export function classifyApprovalResolutionSource(params: {
  event: ApprovalResolvedEvent;
  localDeviceId: string;
  hadPendingMobileDecision: boolean;
}): ApprovalResolutionSource {
  const { event, localDeviceId, hadPendingMobileDecision } = params;
  switch (event.outcome) {
    case "applied": {
      if (event.resolved_by) {
        return event.resolved_by === localDeviceId ? "mobile_confirmed" : "desktop_resolved";
      }
      return hadPendingMobileDecision ? "mobile_confirmed" : "desktop_resolved";
    }
    case "not_applied":
      return hadPendingMobileDecision ? "desktop_superseded" : "desktop_resolved";
    case "cancelled":
      return "cancelled";
    case "expired":
      return "expired";
    case "rejected":
      return "rejected";
    case "revoked":
      return "revoked";
  }
}

export interface ApprovalResolutionPresentation {
  readonly title: string;
  readonly body: string;
  readonly tone: "success" | "warning" | "danger" | "neutral";
}

/**
 * Pure presentation helper for `ApprovalTicketScreen` when a ticket is no longer open.
 * Distinguishes mobile-confirmed approvals from desktop-resolved, superseded, cancelled,
 * expired, or rejected tickets.
 */
export function describeApprovalResolution(
  record: ApprovalResolutionRecord | undefined,
): ApprovalResolutionPresentation {
  if (!record) {
    return {
      title: "Ticket No Longer Pending",
      body: "This approval request is no longer open on the host. No mobile confirmation receipt was recorded on this device.",
      tone: "neutral",
    };
  }

  switch (record.source) {
    case "mobile_confirmed":
      return {
        title: "Confirmed by Host (This Device)",
        body: record.applied_decision
          ? `Host ${record.host_id} confirmed and applied your hardware-signed "${record.applied_decision}" decision.`
          : `Host ${record.host_id} confirmed your hardware-signed mobile decision.`,
        tone: "success",
      };
    case "desktop_superseded":
      return {
        title: "Superseded on Desktop",
        body:
          record.reason ??
          `Your mobile decision${record.mobile_decision_attempted ? ` ("${record.mobile_decision_attempted}")` : ""} was not applied because this ticket was already resolved or closed on desktop.`,
        tone: "warning",
      };
    case "desktop_resolved":
      return {
        title: "Resolved on Desktop",
        body:
          record.reason ??
          `This approval ticket was resolved on desktop${record.applied_decision ? ` ("${record.applied_decision}")` : ""}.`,
        tone: "neutral",
      };
    case "cancelled":
      return {
        title: "Approval Cancelled",
        body:
          record.reason ??
          "This approval request was cancelled on the host (operator returned or pressed Esc/Ctrl-C).",
        tone: "neutral",
      };
    case "expired":
      return {
        title: "Approval Expired",
        body:
          record.reason ??
          "This approval ticket expired before a decision could be applied by the host.",
        tone: "warning",
      };
    case "rejected":
      return {
        title: "Decision Rejected by Host",
        body: record.reason ?? "The host rejected the submitted approval decision.",
        tone: "danger",
      };
    case "revoked":
      return {
        title: "Device Revoked",
        body:
          record.reason ??
          "This approval decision was rejected because the device was revoked.",
        tone: "danger",
      };
  }
}

/**
 * Bounded, persisted local ledger of recent `ApprovalResolvedEvent` outcomes.
 * Enables `ApprovalTicketScreen` to distinguish mobile-confirmed vs desktop-resolved,
 * superseded, cancelled, or expired tickets even after navigation or app restart.
 */
export class ApprovalResolutionLedger {
  private records = new Map<string, ApprovalResolutionRecord>();
  private readonly storage: KeyValueStorage;
  private readonly storageKey: string;
  private readonly maxEntries: number;

  constructor(options?: {
    storage?: KeyValueStorage;
    storageKey?: string;
    maxEntries?: number;
  }) {
    this.storage = options?.storage ?? createDefaultKeyValueStorage();
    this.storageKey = options?.storageKey ?? DEFAULT_APPROVAL_LEDGER_STORAGE_KEY;
    this.maxEntries = options?.maxEntries ?? MAX_APPROVAL_LEDGER_ENTRIES;
  }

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
    for (const item of parsed) {
      if (!item || typeof item !== "object" || Array.isArray(item)) continue;
      const rec = item as Partial<ApprovalResolutionRecord>;
      if (
        typeof rec.ticket_id !== "string" ||
        typeof rec.host_id !== "string" ||
        typeof rec.outcome !== "string" ||
        typeof rec.source !== "string" ||
        typeof rec.resolved_at !== "number" ||
        typeof rec.recorded_at_ms !== "number"
      ) {
        continue;
      }
      if (!this.records.has(rec.ticket_id)) {
        this.records.set(rec.ticket_id, rec as ApprovalResolutionRecord);
      }
    }
  }

  record(entry: ApprovalResolutionRecord): ApprovalResolutionRecord {
    this.records.set(entry.ticket_id, entry);
    this.trim();
    this.persist();
    return entry;
  }

  get(ticketId: string): ApprovalResolutionRecord | undefined {
    return this.records.get(ticketId);
  }

  toRecordMap(): Readonly<Record<string, ApprovalResolutionRecord>> {
    const out: Record<string, ApprovalResolutionRecord> = {};
    for (const [k, v] of this.records.entries()) {
      out[k] = v;
    }
    return out;
  }

  private trim(): void {
    if (this.records.size <= this.maxEntries) return;
    const sorted = Array.from(this.records.entries()).sort(
      (a, b) => b[1].recorded_at_ms - a[1].recorded_at_ms,
    );
    for (const [key] of sorted.slice(this.maxEntries)) {
      this.records.delete(key);
    }
  }

  private persist(): void {
    const serialized = Array.from(this.records.values());
    try {
      void this.storage.setItem(this.storageKey, JSON.stringify(serialized));
    } catch {
      // Best-effort persistence
    }
  }
}
