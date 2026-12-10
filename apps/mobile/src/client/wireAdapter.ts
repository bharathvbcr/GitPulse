/**
 * Transitional wire-translation compatibility layer between canonical
 * `src-tauri/crates/waylode-protocol/src/wire.rs` (`GPTF` v1) inner payloads
 * and `apps/mobile`'s legacy `ControlPlaneEvent` / command shapes.
 *
 * Architectural note:
 * This adapter is intentionally isolated at the mobile transport boundary
 * (strictly inside the E2EE decrypted boundary: after `tunnelDecrypt` on
 * ingress and before `tunnelEncrypt` on egress) so existing mobile screens,
 * hooks, and view models continue working without broad property renames.
 * Future work should retire duplicate mobile types in `apps/mobile/src/protocol/types.ts`
 * in favor of `@waylode/core` and remove this adapter.
 *
 * Security invariants:
 * - Never mutates or rewrites hardware P-256 signed envelopes
 *   (`SignedApprovalDecision` or `SignedSteeringConfirm`).
 * - Fails closed (`WireAdapterError`) whenever an inbound event or outbound
 *   command lacks required canonical fields or uses an unrecognized type.
 */

import type {
  ApprovalChannel,
  ApprovalDecisionKind,
  ApprovalResolvedEvent,
  ApprovalTicket,
  CapabilitySet,
  ControlPlaneEvent,
  HarnessKind,
  SessionSnapshot,
  SignedRevocationList,
  SteeringConfirmResp,
  SteeringDeliveryMode,
  SteeringPreviewResp,
  SubagentSummary,
} from "../protocol/types";

export class WireAdapterError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "WireAdapterError";
  }
}

export interface VerifiedOuterFrameMeta {
  readonly hostEpoch: number;
  readonly seq: number;
}

export interface OutboundAdaptOptions {
  readonly generateRequestId?: () => string;
}

const VALID_APPROVAL_CHANNELS = new Set<ApprovalChannel>([
  "presence_gated_hook",
  "codex_app_server",
  "codex_tui_hook",
  "manvi_policy",
  "native_only",
  "pty_human",
  "observe_only",
]);

const VALID_APPROVAL_OUTCOMES = new Set<ApprovalResolvedEvent["outcome"]>([
  "applied",
  "not_applied",
  "expired",
  "cancelled",
  "rejected",
  "revoked",
]);

const VALID_DECISION_KINDS = new Set<ApprovalDecisionKind>([
  "allow_once",
  "deny",
  "deny_and_interrupt",
]);

const VALID_DELIVERY_MODES = new Set<SteeringDeliveryMode>([
  "immediate",
  "queued_next_turn",
  "wake_resume",
  "unsupported",
]);

const VALID_STEERING_STATUSES = new Set<SteeringConfirmResp["status"]>([
  "delivered",
  "queued",
  "expired",
  "rejected",
]);

let requestIdCounter = 0;

function defaultGenerateRequestId(): string {
  requestIdCounter += 1;
  const g = globalThis as unknown as {
    crypto?: { randomUUID?: () => string };
  };
  if (typeof g.crypto?.randomUUID === "function") {
    return `resync-${g.crypto.randomUUID()}`;
  }
  return `resync-${Date.now()}-${requestIdCounter}`;
}

/**
 * Normalizes a canonical `wire.rs` harness identifier into the mobile UI's
 * `HarnessKind` (`"agy"` -> `"antigravity"`).
 */
export function normalizeHarnessToMobile(harness: string): HarnessKind {
  if (harness === "agy" || harness === "antigravity") {
    return "antigravity";
  }
  if (harness === "claude" || harness === "codex" || harness === "manvi") {
    return harness;
  }
  throw new WireAdapterError(`Unsupported harness identifier "${harness}".`);
}

/**
 * Normalizes a mobile `HarnessKind` back into the canonical `wire.rs` harness
 * identifier (`"antigravity"` -> `"agy"`).
 */
export function normalizeHarnessToWire(harness: string): string {
  if (harness === "antigravity") {
    return "agy";
  }
  return harness;
}

function asRecord(value: unknown, label: string): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new WireAdapterError(`Fail-closed: Expected JSON object for ${label}.`);
  }
  return value as Record<string, unknown>;
}

function requireNonEmptyString(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string {
  const val = rec[field];
  if (typeof val !== "string" || val.trim().length === 0) {
    throw new WireAdapterError(
      `Fail-closed: Missing or empty required string "${field}" in ${context}.`,
    );
  }
  return val;
}

function requireString(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string {
  const val = rec[field];
  if (typeof val !== "string") {
    throw new WireAdapterError(
      `Fail-closed: Missing or non-string "${field}" in ${context}.`,
    );
  }
  return val;
}

function requireSafeInt(
  rec: Record<string, unknown>,
  field: string,
  context: string,
  minValue?: number,
): number {
  const val = rec[field];
  if (typeof val !== "number" || !Number.isSafeInteger(val)) {
    throw new WireAdapterError(
      `Fail-closed: Missing or non-integer "${field}" in ${context}.`,
    );
  }
  if (minValue !== undefined && val < minValue) {
    throw new WireAdapterError(
      `Fail-closed: Field "${field}" in ${context} must be >= ${minValue}.`,
    );
  }
  return val;
}

function requireBoolean(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): boolean {
  const val = rec[field];
  if (typeof val !== "boolean") {
    throw new WireAdapterError(
      `Fail-closed: Missing or non-boolean "${field}" in ${context}.`,
    );
  }
  return val;
}

function optionalString(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string | undefined {
  const val = rec[field];
  if (val === undefined || val === null) return undefined;
  if (typeof val !== "string") {
    throw new WireAdapterError(
      `Fail-closed: Optional field "${field}" in ${context} must be a string.`,
    );
  }
  return val;
}

function optionalSafeInt(
  rec: Record<string, unknown>,
  field: string,
  context: string,
  minValue?: number,
): number | undefined {
  const val = rec[field];
  if (val === undefined || val === null) return undefined;
  if (typeof val !== "number" || !Number.isSafeInteger(val)) {
    throw new WireAdapterError(
      `Fail-closed: Optional field "${field}" in ${context} must be an integer.`,
    );
  }
  if (minValue !== undefined && val < minValue) {
    throw new WireAdapterError(
      `Fail-closed: Optional field "${field}" in ${context} must be >= ${minValue}.`,
    );
  }
  return val;
}

function assertValidFrameMeta(meta: VerifiedOuterFrameMeta): void {
  if (
    !meta ||
    typeof meta.hostEpoch !== "number" ||
    !Number.isSafeInteger(meta.hostEpoch) ||
    meta.hostEpoch < 0
  ) {
    throw new WireAdapterError(
      `Fail-closed: Invalid verified OuterFrame hostEpoch (${String(meta?.hostEpoch)}).`,
    );
  }
  if (
    typeof meta.seq !== "number" ||
    !Number.isSafeInteger(meta.seq) ||
    meta.seq < 0
  ) {
    throw new WireAdapterError(
      `Fail-closed: Invalid verified OuterFrame seq (${String(meta?.seq)}).`,
    );
  }
}

function adaptCapabilitySet(raw: unknown, context: string): CapabilitySet {
  const rec = asRecord(raw, `${context}.capabilities`);
  const harness = normalizeHarnessToMobile(
    requireNonEmptyString(rec, "harness", `${context}.capabilities`),
  );
  const approvalChannelRaw = requireNonEmptyString(
    rec,
    "approval_channel",
    `${context}.capabilities`,
  );
  if (!VALID_APPROVAL_CHANNELS.has(approvalChannelRaw as ApprovalChannel)) {
    throw new WireAdapterError(
      `Fail-closed: Unknown approval_channel "${approvalChannelRaw}" in ${context}.capabilities.`,
    );
  }
  const ptyInputEnabled =
    rec.pty_input_enabled === undefined
      ? false
      : requireBoolean(rec, "pty_input_enabled", `${context}.capabilities`);
  const queuedTtl = optionalSafeInt(
    rec,
    "queued_steering_ttl_sec",
    `${context}.capabilities`,
    0,
  );
  return {
    harness,
    approval_channel: approvalChannelRaw as ApprovalChannel,
    supports_remote_approval: requireBoolean(
      rec,
      "supports_remote_approval",
      `${context}.capabilities`,
    ),
    supports_active_steering: requireBoolean(
      rec,
      "supports_active_steering",
      `${context}.capabilities`,
    ),
    supports_idle_wake: requireBoolean(
      rec,
      "supports_idle_wake",
      `${context}.capabilities`,
    ),
    ungated: requireBoolean(rec, "ungated", `${context}.capabilities`),
    ...(queuedTtl !== undefined ? { queued_steering_ttl_sec: queuedTtl } : {}),
    pty_input_enabled: ptyInputEnabled,
  };
}

function adaptSubagentSummary(raw: unknown, context: string): SubagentSummary {
  const rec = asRecord(raw, context);
  const label = optionalString(rec, "label", context);
  return {
    agent_id: requireNonEmptyString(rec, "agent_id", context),
    parent_session_id: requireNonEmptyString(rec, "parent_session_id", context),
    kind: requireNonEmptyString(rec, "kind", context),
    status: requireNonEmptyString(rec, "status", context),
    ...(label !== undefined ? { label } : {}),
    started_at_ms: requireSafeInt(rec, "started_at_ms", context),
    updated_at_ms: requireSafeInt(rec, "updated_at_ms", context),
  };
}

function adaptSessionSnapshot(
  raw: unknown,
  context: string,
  fallbackHostId?: string,
): SessionSnapshot {
  const rec = asRecord(raw, context);
  const harness = normalizeHarnessToMobile(
    requireNonEmptyString(rec, "harness", context),
  );
  const capabilities = adaptCapabilitySet(rec.capabilities, context);

  // `wire.rs` marks `active_subagents` and `pending_approval_ids` with
  // `#[serde(default, skip_serializing_if = "Vec::is_empty")]`, so absent
  // arrays deserialize cleanly to `[]`.
  let activeSubagents: SubagentSummary[] = [];
  if (rec.active_subagents !== undefined) {
    if (!Array.isArray(rec.active_subagents)) {
      throw new WireAdapterError(
        `Fail-closed: "${context}.active_subagents" must be an array.`,
      );
    }
    activeSubagents = rec.active_subagents.map((item, idx) =>
      adaptSubagentSummary(item, `${context}.active_subagents[${idx}]`),
    );
  }

  let pendingApprovalIds: string[] = [];
  if (rec.pending_approval_ids !== undefined) {
    if (
      !Array.isArray(rec.pending_approval_ids) ||
      !rec.pending_approval_ids.every((id) => typeof id === "string")
    ) {
      throw new WireAdapterError(
        `Fail-closed: "${context}.pending_approval_ids" must be an array of strings.`,
      );
    }
    pendingApprovalIds = [...rec.pending_approval_ids];
  }

  const fullyIdle =
    rec.fully_idle === undefined
      ? false
      : requireBoolean(rec, "fully_idle", context);
  const hostId = optionalString(rec, "host_id", context) ?? fallbackHostId;
  const branch = optionalString(rec, "branch", context);
  const providerSessionId = optionalString(rec, "provider_session_id", context);
  const attention = optionalString(rec, "attention", context);
  const attentionDetail = optionalString(rec, "attention_detail", context);
  const dirtyFiles = optionalSafeInt(rec, "dirty_files", context, 0);

  return {
    session_key: requireNonEmptyString(rec, "session_key", context),
    ...(hostId !== undefined ? { host_id: hostId } : {}),
    repo_path: requireNonEmptyString(rec, "repo_path", context),
    repo_label: requireNonEmptyString(rec, "repo_label", context),
    worktree_path: requireNonEmptyString(rec, "worktree_path", context),
    ...(branch !== undefined ? { branch } : {}),
    harness,
    title: requireString(rec, "title", context),
    presence: requireNonEmptyString(rec, "presence", context),
    fully_idle: fullyIdle,
    ...(providerSessionId !== undefined
      ? { provider_session_id: providerSessionId }
      : {}),
    ...(attention !== undefined ? { attention } : {}),
    ...(attentionDetail !== undefined ? { attention_detail: attentionDetail } : {}),
    capabilities,
    active_subagents: activeSubagents,
    pending_approval_ids: pendingApprovalIds,
    ...(dirtyFiles !== undefined ? { dirty_files: dirtyFiles } : {}),
    updated_at_ms: requireSafeInt(rec, "updated_at_ms", context),
  };
}

function adaptApprovalTicket(raw: unknown, context: string): ApprovalTicket {
  const rec = asRecord(raw, context);
  const harness = normalizeHarnessToMobile(
    requireNonEmptyString(rec, "harness", context),
  );
  const channelRaw = requireNonEmptyString(rec, "channel", context);
  if (!VALID_APPROVAL_CHANNELS.has(channelRaw as ApprovalChannel)) {
    throw new WireAdapterError(
      `Fail-closed: Unknown approval channel "${channelRaw}" in ${context}.`,
    );
  }
  if (!("tool_input" in rec) || rec.tool_input === undefined) {
    throw new WireAdapterError(
      `Fail-closed: Missing required "tool_input" in ${context}.`,
    );
  }
  const summary = optionalString(rec, "summary", context);
  const repoLabel = optionalString(rec, "repo_label", context);

  return {
    ticket_id: requireNonEmptyString(rec, "ticket_id", context),
    host_id: requireNonEmptyString(rec, "host_id", context),
    session_id: requireNonEmptyString(rec, "session_id", context),
    dedup_key: requireNonEmptyString(rec, "dedup_key", context),
    harness,
    channel: channelRaw as ApprovalChannel,
    tool_name: requireNonEmptyString(rec, "tool_name", context),
    tool_input: rec.tool_input,
    cwd: requireNonEmptyString(rec, "cwd", context),
    input_sha256: requireNonEmptyString(rec, "input_sha256", context),
    ...(summary !== undefined ? { summary } : {}),
    ...(repoLabel !== undefined ? { repo_label: repoLabel } : {}),
    issued_at: requireSafeInt(rec, "issued_at", context),
    expires_at: requireSafeInt(rec, "expires_at", context),
  };
}

function adaptSignedRevocationList(
  raw: unknown,
  context: string,
): SignedRevocationList {
  const rec = asRecord(raw, context);
  const revokedIds = rec.revoked_device_ids;
  if (
    !Array.isArray(revokedIds) ||
    !revokedIds.every((id) => typeof id === "string")
  ) {
    throw new WireAdapterError(
      `Fail-closed: Missing or invalid "revoked_device_ids" in ${context}.`,
    );
  }
  return {
    version: requireSafeInt(rec, "version", context, 0),
    issued_at: requireSafeInt(rec, "issued_at", context),
    expires_at: requireSafeInt(rec, "expires_at", context),
    revoked_device_ids: [...revokedIds],
    identity_sig_b64: requireNonEmptyString(rec, "identity_sig_b64", context),
  };
}

function inferHarnessFromSessionKey(sessionKey: string): HarnessKind {
  const lower = sessionKey.toLowerCase();
  if (lower.startsWith("claude:")) return "claude";
  if (lower.startsWith("codex:")) return "codex";
  if (lower.startsWith("manvi:")) return "manvi";
  return "antigravity";
}

/**
 * Translates a decrypted canonical `waylode-protocol::wire::ControlPlaneEvent`
 * JSON object into the mobile client's `ControlPlaneEvent` shape.
 *
 * Must be invoked strictly after `tunnelDecrypt` using the verified `OuterFrame`
 * `hostEpoch` and `seq`. Fails closed on missing canonical fields or unknown types.
 */
export function adaptInboundWireEvent(
  raw: unknown,
  frameMeta: VerifiedOuterFrameMeta,
): ControlPlaneEvent {
  assertValidFrameMeta(frameMeta);
  const rec = asRecord(raw, "inbound ControlPlaneEvent");
  const eventType = requireNonEmptyString(rec, "type", "inbound ControlPlaneEvent");

  switch (eventType) {
    case "inbox_snapshot": {
      const hostId = requireNonEmptyString(rec, "host_id", "inbox_snapshot");
      const hostEpoch = requireSafeInt(rec, "host_epoch", "inbox_snapshot", 0);
      const seq = requireSafeInt(rec, "seq", "inbox_snapshot", 0);
      requireSafeInt(rec, "generated_at_ms", "inbox_snapshot");
      if (!Array.isArray(rec.sessions)) {
        throw new WireAdapterError(
          'Fail-closed: Missing or non-array "sessions" in inbox_snapshot.',
        );
      }
      if (!Array.isArray(rec.open_approvals)) {
        throw new WireAdapterError(
          'Fail-closed: Missing or non-array "open_approvals" in inbox_snapshot.',
        );
      }
      const sessions = rec.sessions.map((s, idx) =>
        adaptSessionSnapshot(s, `inbox_snapshot.sessions[${idx}]`, hostId),
      );
      const openTickets = rec.open_approvals.map((t, idx) =>
        adaptApprovalTicket(t, `inbox_snapshot.open_approvals[${idx}]`),
      );
      return {
        type: "inbox_snapshot",
        host_epoch: hostEpoch,
        seq,
        sessions,
        open_tickets: openTickets,
        probe_gaps: [],
      };
    }

    case "session_delta": {
      const hostId = requireNonEmptyString(rec, "host_id", "session_delta");
      const session = adaptSessionSnapshot(
        rec.session,
        "session_delta.session",
        hostId,
      );
      return {
        type: "session_delta",
        host_epoch: frameMeta.hostEpoch,
        seq: frameMeta.seq,
        session,
      };
    }

    case "approval_created": {
      const ticket = adaptApprovalTicket(rec.ticket, "approval_created.ticket");
      return {
        type: "approval_created",
        host_epoch: frameMeta.hostEpoch,
        seq: frameMeta.seq,
        ticket,
      };
    }

    case "approval_resolved": {
      const resolved = asRecord(rec.resolved, "approval_resolved.resolved");
      const outcomeRaw = requireNonEmptyString(
        resolved,
        "outcome",
        "approval_resolved.resolved",
      );
      if (
        !VALID_APPROVAL_OUTCOMES.has(
          outcomeRaw as ApprovalResolvedEvent["outcome"],
        )
      ) {
        throw new WireAdapterError(
          `Fail-closed: Unknown approval outcome "${outcomeRaw}" in approval_resolved.resolved.`,
        );
      }
      const appliedDecision = optionalString(
        resolved,
        "applied_decision",
        "approval_resolved.resolved",
      );
      if (
        appliedDecision !== undefined &&
        !VALID_DECISION_KINDS.has(appliedDecision as ApprovalDecisionKind)
      ) {
        throw new WireAdapterError(
          `Fail-closed: Unknown applied_decision "${appliedDecision}" in approval_resolved.resolved.`,
        );
      }
      const resolvedBy = optionalString(
        resolved,
        "resolved_by",
        "approval_resolved.resolved",
      );
      const reason = optionalString(
        resolved,
        "reason",
        "approval_resolved.resolved",
      );
      return {
        type: "approval_resolved",
        host_epoch: frameMeta.hostEpoch,
        seq: frameMeta.seq,
        ticket_id: requireNonEmptyString(
          resolved,
          "ticket_id",
          "approval_resolved.resolved",
        ),
        host_id: requireNonEmptyString(
          resolved,
          "host_id",
          "approval_resolved.resolved",
        ),
        outcome: outcomeRaw as ApprovalResolvedEvent["outcome"],
        ...(appliedDecision !== undefined
          ? { applied_decision: appliedDecision as ApprovalDecisionKind }
          : {}),
        ...(resolvedBy !== undefined ? { resolved_by: resolvedBy } : {}),
        ...(reason !== undefined ? { reason } : {}),
        resolved_at: requireSafeInt(
          resolved,
          "resolved_at",
          "approval_resolved.resolved",
        ),
      };
    }

    case "steering_preview_resp": {
      const resp = asRecord(rec.resp, "steering_preview_resp.resp");
      const deliveryModeRaw = requireNonEmptyString(
        resp,
        "delivery_mode",
        "steering_preview_resp.resp",
      );
      if (!VALID_DELIVERY_MODES.has(deliveryModeRaw as SteeringDeliveryMode)) {
        throw new WireAdapterError(
          `Fail-closed: Unknown delivery_mode "${deliveryModeRaw}" in steering_preview_resp.resp.`,
        );
      }
      const queuedTtl = optionalSafeInt(
        resp,
        "queued_ttl_sec",
        "steering_preview_resp.resp",
        0,
      );
      const confirmToken = optionalString(
        resp,
        "confirm_token",
        "steering_preview_resp.resp",
      );
      const warning = optionalString(
        resp,
        "warning",
        "steering_preview_resp.resp",
      );
      const payload: SteeringPreviewResp = {
        request_id: requireNonEmptyString(
          resp,
          "request_id",
          "steering_preview_resp.resp",
        ),
        session_key: requireNonEmptyString(
          resp,
          "session_key",
          "steering_preview_resp.resp",
        ),
        expect_route: requireNonEmptyString(
          resp,
          "expect_route",
          "steering_preview_resp.resp",
        ),
        delivery_mode: deliveryModeRaw as SteeringDeliveryMode,
        ...(queuedTtl !== undefined ? { queued_ttl_sec: queuedTtl } : {}),
        ...(confirmToken !== undefined ? { confirm_token: confirmToken } : {}),
        ...(warning !== undefined ? { warning } : {}),
      };
      return {
        type: "steering_preview_resp",
        payload,
      };
    }

    case "steering_confirm_resp": {
      const resp = asRecord(rec.resp, "steering_confirm_resp.resp");
      const statusRaw = requireNonEmptyString(
        resp,
        "status",
        "steering_confirm_resp.resp",
      );
      if (
        !VALID_STEERING_STATUSES.has(statusRaw as SteeringConfirmResp["status"])
      ) {
        throw new WireAdapterError(
          `Fail-closed: Unknown status "${statusRaw}" in steering_confirm_resp.resp.`,
        );
      }
      const routeUsed = optionalString(
        resp,
        "route_used",
        "steering_confirm_resp.resp",
      );
      const expiresAt = optionalSafeInt(
        resp,
        "expires_at",
        "steering_confirm_resp.resp",
      );
      const reason = optionalString(resp, "reason", "steering_confirm_resp.resp");
      const payload: SteeringConfirmResp = {
        request_id: requireNonEmptyString(
          resp,
          "request_id",
          "steering_confirm_resp.resp",
        ),
        session_key: requireNonEmptyString(
          resp,
          "session_key",
          "steering_confirm_resp.resp",
        ),
        status: statusRaw as SteeringConfirmResp["status"],
        ...(routeUsed !== undefined ? { route_used: routeUsed } : {}),
        ...(expiresAt !== undefined ? { expires_at: expiresAt } : {}),
        ...(reason !== undefined ? { reason } : {}),
      };
      return {
        type: "steering_confirm_resp",
        payload,
      };
    }

    case "steering_expired": {
      const requestId = requireNonEmptyString(
        rec,
        "request_id",
        "steering_expired",
      );
      const sessionKey = requireNonEmptyString(
        rec,
        "session_key",
        "steering_expired",
      );
      const expiredAt = requireSafeInt(rec, "expired_at", "steering_expired");
      return {
        type: "steering_expired",
        host_epoch: frameMeta.hostEpoch,
        seq: frameMeta.seq,
        request_id: requestId,
        session_key: sessionKey,
        harness: inferHarnessFromSessionKey(sessionKey),
        message: `Queued steering message (${requestId}) expired undelivered at ${new Date(expiredAt * 1000).toISOString()}.`,
      };
    }

    case "pty_output": {
      const sessionKey = requireNonEmptyString(rec, "session_key", "pty_output");
      requireSafeInt(rec, "chunk_seq", "pty_output", 0);
      const dataB64 = requireString(rec, "data_b64", "pty_output");
      return {
        type: "pty_output",
        host_epoch: frameMeta.hostEpoch,
        seq: frameMeta.seq,
        session_key: sessionKey,
        chunk_b64: dataB64,
      };
    }

    case "revocation_list_update": {
      const list = adaptSignedRevocationList(
        rec.list,
        "revocation_list_update.list",
      );
      return {
        type: "revocation_list_update",
        revocation_list: list,
      };
    }

    case "cursor_gap": {
      return {
        type: "cursor_gap",
        current_epoch: requireSafeInt(rec, "current_epoch", "cursor_gap", 0),
        oldest_available_seq: requireSafeInt(
          rec,
          "oldest_available_seq",
          "cursor_gap",
          0,
        ),
        latest_seq: requireSafeInt(rec, "latest_seq", "cursor_gap", 0),
      };
    }

    case "ping": {
      return {
        type: "ping",
        ts_ms: requireSafeInt(rec, "ts_ms", "ping"),
      };
    }

    case "pong": {
      return {
        type: "pong",
        ts_ms: requireSafeInt(rec, "ts_ms", "pong"),
      };
    }

    default:
      throw new WireAdapterError(
        `Fail-closed: Unsupported canonical inbound ControlPlaneEvent type "${eventType}".`,
      );
  }
}

/**
 * Translates an outbound mobile command object into a canonical
 * `waylode-protocol::wire::ControlPlaneEvent` JSON object before `tunnelEncrypt`.
 *
 * Security invariants:
 * - Never modifies signed P-256 payloads (`SignedApprovalDecision`, `SignedSteeringConfirm`).
 * - Rejects unknown or non-wire commands such as `device_revoke_req`.
 */
export function adaptOutboundWireCommand(
  payload: Record<string, unknown>,
  options: OutboundAdaptOptions = {},
): Record<string, unknown> {
  const rec = asRecord(payload, "outbound ControlPlaneEvent");
  const eventType = requireNonEmptyString(rec, "type", "outbound ControlPlaneEvent");
  const generateRequestId = options.generateRequestId ?? defaultGenerateRequestId;

  switch (eventType) {
    case "snapshot_resync_req": {
      const existingReqId =
        typeof rec.request_id === "string" && rec.request_id.trim().length > 0
          ? rec.request_id
          : generateRequestId();
      return {
        type: "snapshot_resync_req",
        request_id: existingReqId,
      };
    }

    case "approval_decide": {
      asRecord(rec.decision, "approval_decide.decision");
      // Pass SignedApprovalDecision through untouched.
      return {
        type: "approval_decide",
        decision: rec.decision,
      };
    }

    case "steering_preview_req": {
      const source =
        rec.req && typeof rec.req === "object" && !Array.isArray(rec.req)
          ? (rec.req as Record<string, unknown>)
          : rec;
      return {
        type: "steering_preview_req",
        req: {
          request_id: requireNonEmptyString(
            source,
            "request_id",
            "steering_preview_req",
          ),
          session_key: requireNonEmptyString(
            source,
            "session_key",
            "steering_preview_req",
          ),
          text: requireString(source, "text", "steering_preview_req"),
        },
      };
    }

    case "steering_confirm_req": {
      const source =
        rec.req && typeof rec.req === "object" && !Array.isArray(rec.req)
          ? (rec.req as Record<string, unknown>)
          : rec;
      const requestId = requireNonEmptyString(
        source,
        "request_id",
        "steering_confirm_req",
      );
      const sessionKey = requireNonEmptyString(
        source,
        "session_key",
        "steering_confirm_req",
      );
      const expectRoute = requireNonEmptyString(
        source,
        "expect_route",
        "steering_confirm_req",
      );
      const text = requireString(source, "text", "steering_confirm_req");
      const confirmToken = optionalString(
        source,
        "confirm_token",
        "steering_confirm_req",
      );
      // Pass SignedSteeringConfirm through untouched (if present, validate it is an object).
      if (source.signed !== undefined) {
        asRecord(source.signed, "steering_confirm_req.signed");
      }
      return {
        type: "steering_confirm_req",
        req: {
          request_id: requestId,
          session_key: sessionKey,
          expect_route: expectRoute,
          text,
          ...(confirmToken !== undefined ? { confirm_token: confirmToken } : {}),
          ...(source.signed !== undefined ? { signed: source.signed } : {}),
        },
      };
    }

    case "pty_input": {
      const sessionKey = requireNonEmptyString(rec, "session_key", "pty_input");
      const consentGrantId =
        typeof rec.consent_grant_id === "string" &&
        rec.consent_grant_id.trim().length > 0
          ? rec.consent_grant_id
          : requireNonEmptyString(rec, "audit_id", "pty_input");
      const dataB64 = requireString(rec, "data_b64", "pty_input");
      return {
        type: "pty_input",
        session_key: sessionKey,
        consent_grant_id: consentGrantId,
        data_b64: dataB64,
      };
    }

    case "ping": {
      return {
        type: "ping",
        ts_ms: requireSafeInt(rec, "ts_ms", "ping"),
      };
    }

    case "pong": {
      return {
        type: "pong",
        ts_ms: requireSafeInt(rec, "ts_ms", "pong"),
      };
    }

    default:
      throw new WireAdapterError(
        `Fail-closed: Unsupported outbound ControlPlaneEvent type "${eventType}".`,
      );
  }
}
