// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The one place a decrypted payload becomes a typed `ControlPlaneEvent`.
 *
 * `wire.rs` omits empty lists, so a value cast straight to the TypeScript type
 * is missing arrays the type promises. This restores them, and refuses a
 * payload that lacks a field the state machine reads, so one bad frame is
 * reported instead of leaving `undefined` in a client's state.
 */

import type {
  ApprovalTicket,
  ControlPlaneEvent,
  MaviThreadSummary,
  MaviWireEntry,
  SessionSnapshot,
} from "./types";

type Kind = "string" | "number" | "boolean" | "object" | "array";
type Fields = Readonly<Record<string, Kind>>;

const EVENT_FIELDS: Readonly<Record<ControlPlaneEvent["type"], Fields>> = {
  inbox_snapshot: {
    host_id: "string",
    host_epoch: "number",
    seq: "number",
    sessions: "array",
    open_approvals: "array",
  },
  session_delta: { host_id: "string", session: "object" },
  approval_created: { ticket: "object" },
  approval_decide: { decision: "object" },
  approval_resolved: { resolved: "object" },
  steering_preview_req: { req: "object" },
  steering_preview_resp: { resp: "object" },
  steering_confirm_req: { req: "object" },
  steering_confirm_resp: { resp: "object" },
  steering_expired: { request_id: "string", session_key: "string", expired_at: "number" },
  cursor_gap: { current_epoch: "number", oldest_available_seq: "number", latest_seq: "number" },
  snapshot_resync_req: { request_id: "string" },
  pty_output: { session_key: "string", chunk_seq: "number", data_b64: "string" },
  pty_input: { session_key: "string", consent_grant_id: "string", data_b64: "string" },
  pty_consent_granted: { grant: "object" },
  pty_consent_revoked: { session_key: "string", consent_grant_id: "string", reason: "string" },
  revocation_list_update: { list: "object" },
  mavi_list_req: { request_id: "string" },
  mavi_list_resp: { request_id: "string" },
  mavi_start_req: { request_id: "string", repo_path: "string", mode: "string" },
  mavi_start_resp: { request_id: "string" },
  mavi_events_req: { request_id: "string", thread_id: "string", after_seq: "number" },
  mavi_events_resp: { request_id: "string", thread_id: "string", next_seq: "number" },
  mavi_event_batch: { thread_id: "string", entries: "array" },
  mavi_status_update: { summary: "object" },
  mavi_send_req: { request_id: "string", thread_id: "string", text: "string" },
  mavi_send_resp: { request_id: "string", thread_id: "string", ok: "boolean" },
  mavi_interrupt_req: { request_id: "string", thread_id: "string" },
  mavi_interrupt_resp: { request_id: "string", thread_id: "string", ok: "boolean" },
  mavi_answer_req: {
    request_id: "string",
    thread_id: "string",
    permission_request_id: "string",
    decision: "object",
  },
  mavi_answer_resp: {
    request_id: "string",
    thread_id: "string",
    permission_request_id: "string",
    ok: "boolean",
  },
  mavi_file_diff_req: { request_id: "string", thread_id: "string", path: "string" },
  mavi_file_diff_resp: {
    request_id: "string",
    thread_id: "string",
    path: "string",
    patch: "string",
    chunk_index: "number",
    total_chunks: "number",
    truncated: "boolean",
  },
  ping: { ts_ms: "number" },
  pong: { ts_ms: "number" },
};

/** The fields of a nested value that client state is keyed by or calls methods on. */
const SESSION: Fields = {
  session_key: "string",
  repo_label: "string",
  harness: "string",
  title: "string",
  presence: "string",
  capabilities: "object",
};
const TICKET: Fields = {
  ticket_id: "string",
  host_id: "string",
  session_id: "string",
  tool_name: "string",
  cwd: "string",
  input_sha256: "string",
  expires_at: "number",
};
const GRANT: Fields = {
  consent_grant_id: "string",
  session_key: "string",
  device_id: "string",
  scope: "string",
  granted_at_ms: "number",
  expires_at_ms: "number",
};
const RESOLVED: Fields = { ticket_id: "string", outcome: "string" };
const PREVIEW_RESP: Fields = {
  request_id: "string",
  session_key: "string",
  expect_route: "string",
  delivery_mode: "string",
};
const CONFIRM_RESP: Fields = { request_id: "string", session_key: "string", status: "string" };
const MAVI_SUMMARY: Fields = {
  id: "string",
  backend: "string",
  target: "object",
  mode: "string",
  phase: "string",
  pending: "number",
  turns: "number",
  cost_usd: "number",
  background_tasks: "number",
  started_at_ms: "number",
  last_activity_ms: "number",
  exit_ok: "boolean",
};
const MAVI_ENTRY: Fields = {
  seq: "number",
  line: "string",
  at_ms: "number",
};

export class ControlPlaneDecodeError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ControlPlaneDecodeError";
  }
}

function matches(value: unknown, kind: Kind): boolean {
  switch (kind) {
    case "array":
      return Array.isArray(value);
    case "object":
      return typeof value === "object" && value !== null && !Array.isArray(value);
    case "number":
      return typeof value === "number" && Number.isFinite(value);
    case "boolean":
      return typeof value === "boolean";
    case "string":
      return typeof value === "string";
  }
}

function check(value: unknown, fields: Fields, where: string): Record<string, unknown> {
  if (!matches(value, "object")) {
    throw new ControlPlaneDecodeError(`${where} is not an object`);
  }
  const record = value as Record<string, unknown>;
  for (const [name, kind] of Object.entries(fields)) {
    if (!matches(record[name], kind)) {
      throw new ControlPlaneDecodeError(`${where}.${name} is not a ${kind}`);
    }
  }
  return record;
}

/** An absent list is empty; a present one must be a list. */
function list(value: unknown, where: string): unknown[] {
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value)) throw new ControlPlaneDecodeError(`${where} is not an array`);
  return value;
}

function session(value: unknown, where: string): SessionSnapshot {
  const s = check(value, SESSION, where);
  return {
    ...s,
    active_subagents: list(s.active_subagents, `${where}.active_subagents`),
    pending_approval_ids: list(s.pending_approval_ids, `${where}.pending_approval_ids`),
  } as unknown as SessionSnapshot;
}

function ticket(value: unknown, where: string): ApprovalTicket {
  return check(value, TICKET, where) as unknown as ApprovalTicket;
}

function maviSummary(value: unknown, where: string): MaviThreadSummary {
  const s = check(value, MAVI_SUMMARY, where);
  return {
    ...s,
    touched: list(s.touched, `${where}.touched`),
  } as unknown as MaviThreadSummary;
}

function maviEntry(value: unknown, where: string): MaviWireEntry {
  return check(value, MAVI_ENTRY, where) as unknown as MaviWireEntry;
}

/**
 * Decodes one payload. Returns `null` for an event type this build does not
 * know (a newer host may send one) and throws `ControlPlaneDecodeError` for a
 * known type that is malformed.
 */
export function decodeControlPlaneEvent(value: unknown): ControlPlaneEvent | null {
  const type = check(value, { type: "string" }, "event").type as string;
  if (!Object.hasOwn(EVENT_FIELDS, type)) return null;
  const e = check(value, EVENT_FIELDS[type as ControlPlaneEvent["type"]], type);

  switch (type as ControlPlaneEvent["type"]) {
    case "inbox_snapshot":
      return {
        ...e,
        sessions: (e.sessions as unknown[]).map((s, i) => session(s, `${type}.sessions[${i}]`)),
        open_approvals: (e.open_approvals as unknown[]).map((t, i) =>
          ticket(t, `${type}.open_approvals[${i}]`),
        ),
        probe_gaps: list(e.probe_gaps, `${type}.probe_gaps`),
        pty_grants: list(e.pty_grants, `${type}.pty_grants`).map((g, i) =>
          check(g, GRANT, `${type}.pty_grants[${i}]`),
        ),
        paired_devices: list(e.paired_devices, `${type}.paired_devices`).map((d, i) =>
          check(d, { device_id: "string" }, `${type}.paired_devices[${i}]`),
        ),
        mavi_chat_enabled: e.mavi_chat_enabled === true,
      } as unknown as ControlPlaneEvent;
    case "session_delta":
      return { ...e, session: session(e.session, `${type}.session`) } as ControlPlaneEvent;
    case "approval_created":
      ticket(e.ticket, `${type}.ticket`);
      break;
    case "approval_resolved":
      check(e.resolved, RESOLVED, `${type}.resolved`);
      break;
    case "steering_preview_resp":
      check(e.resp, PREVIEW_RESP, `${type}.resp`);
      break;
    case "steering_confirm_resp":
      check(e.resp, CONFIRM_RESP, `${type}.resp`);
      break;
    case "pty_consent_granted":
      check(e.grant, GRANT, `${type}.grant`);
      break;
    case "revocation_list_update":
      check(e.list, { version: "number", revoked_device_ids: "array" }, `${type}.list`);
      break;
    case "mavi_list_resp":
      return {
        ...e,
        threads: list(e.threads, `${type}.threads`).map((t, i) =>
          maviSummary(t, `${type}.threads[${i}]`),
        ),
      } as unknown as ControlPlaneEvent;
    case "mavi_start_resp":
      return {
        ...e,
        ...(e.thread !== undefined ? { thread: maviSummary(e.thread, `${type}.thread`) } : {}),
      } as unknown as ControlPlaneEvent;
    case "mavi_events_resp":
      return {
        ...e,
        entries: list(e.entries, `${type}.entries`).map((item, i) =>
          maviEntry(item, `${type}.entries[${i}]`),
        ),
        has_more: typeof e.has_more === "boolean" ? e.has_more : false,
        ...(e.summary !== undefined ? { summary: maviSummary(e.summary, `${type}.summary`) } : {}),
      } as unknown as ControlPlaneEvent;
    case "mavi_event_batch":
      return {
        ...e,
        entries: (e.entries as unknown[]).map((item, i) =>
          maviEntry(item, `${type}.entries[${i}]`),
        ),
      } as unknown as ControlPlaneEvent;
    case "mavi_status_update":
      return {
        ...e,
        summary: maviSummary(e.summary, `${type}.summary`),
      } as unknown as ControlPlaneEvent;
    default:
      break;
  }
  return e as unknown as ControlPlaneEvent;
}
