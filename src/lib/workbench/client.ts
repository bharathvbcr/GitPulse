import { listen } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import { invoke, type IpcOptions } from "../ipc/invoke";
import { createWorkbenchChanges, type WorkbenchSubscriber } from "./changes";
import { bindForegroundChanges, readBackgroundDocument } from "../runtime/foreground";
import { decideCadence, readEventLoopDelay } from "../runtime/loadCadence";
import { selectionWire, type ModelSelection } from "./taskModel";
import type { ProposalMethod } from "./proposals";
import { isSessionId } from "../terminal/tabs";
import type { ModelChoice as LaunchModelChoice } from "../terminal/agentDefaults";
import { PERMISSION_MODES, asAgentProvider, asTaskStatus, supportsManaged, type AgentProvider, type ManagedProvider, type PermissionMode, type RunKind, type TaskStatus } from "./vocabulary";

export type { ModelSelection };
export type { WorkbenchChange, WorkbenchSubscriber } from "./changes";

const workbenchChanges = createWorkbenchChanges({ listen, explain: (cause) => explainError(cause) });
/**
 * Follow the host's `workbench-changed` events through the one shared
 * subscription (`changes.ts`): each write reaches a subscriber once. Outside
 * the desktop host there is no event, and nothing is subscribed.
 */
export function subscribeWorkbenchChanges(subscriber: WorkbenchSubscriber): () => void {
  return isTauri() ? workbenchChanges.subscribe(subscriber) : () => {};
}

export { STATUSES, STATUS_LABELS, asTaskStatus, PERMISSION_MODES, AGENT_PROVIDERS, asAgentProvider } from "./vocabulary";
export type { TaskStatus, PermissionMode, RunKind, AgentProvider } from "./vocabulary";
export interface RecordVersion { id: string; revision: number; updated_at: number }
export interface Repository extends RecordVersion { name: string; identity_key: string; remote_url: string | null }
export interface WorkspaceCard extends RecordVersion { name: string; icon: string; color: string; position: number; pinned: boolean; archived: boolean; repository_count: number }
export interface Workspace extends Omit<WorkspaceCard, "repository_count"> { description: string; repository_ids: string[] }
export interface TaskCard extends RecordVersion {
  title: string; kind: string; status: TaskStatus; priority: number; severity: string | null;
  owner: string | null; due_at: number | null; labels: string[]; repository_ids: string[];
  primary_repository_id: string; home_workspace_id: string | null; position: number;
  /** In the archive. Independent of `status`: a Done task can stay on the board. */
  archived: boolean;
  /** When the task last entered Done (Unix seconds); null while it is not Done. The store's, never sent. */
  completed_at: number | null;
  /**
   * The live task this one is a subtask of, from `items.lineage`. Absent when
   * the lineage was not read for this card: absent is unknown, never "no
   * parent" (that is `null`). Never sent on a write.
   */
  parent_item_id?: string | null;
  /** Live subtasks and how many of them are Done, from `items.lineage`. Absent is unknown, never 0 of 0. Never sent. */
  children?: ChildProgress;
  /** External issue tracker that originated this task (e.g. `linear`, `jira`, `github`). */
  source_tracker?: string | null;
  /** Human-readable external tracker key (e.g. `ENG-142`). */
  external_key?: string | null;
  /** Stable external tracker identifier. */
  external_id?: string | null;
  /** Canonical URL on the external issue tracker. */
  external_url?: string | null;
}
/** How many live subtasks a task has, and how many of those are Done. */
export interface ChildProgress { total: number; done: number }
/** How one task names another. Read from the other end, `parent` is a subtask and `blocks` is blocked-by. */
export const LINK_KINDS = ["parent", "blocks", "related", "duplicate_of"] as const;
export type LinkKind = (typeof LINK_KINDS)[number];
export interface TaskLink { kind: LinkKind; item_id: string }
export interface ChecklistEntry { text: string; done: boolean }
/** The store's caps (dc-store `workbench/items.rs`). */
export const MAX_CHECKLIST = 128, MAX_CHECKLIST_TEXT = 4096, MAX_TASK_LINKS = 64;
export type EnhancementField = "title" | "description";
/** What a refinement proposal (dc-store schema 12) may propose; accepting selects among them. */
export const REFINE_PARTS = ["acceptance_criteria", "split_into", "duplicate_of"] as const;
export type RefinePart = (typeof REFINE_PARTS)[number];
/** A task field a person can lock against Manvi: `acceptance_criteria` joined the text fields in schema 12. */
export type LockableField = EnhancementField | "acceptance_criteria";
export const ENHANCEMENT_STATES = ["pending", "running", "cancel_requested", "ready", "failed", "cancelled", "interrupted", "dismissed", "accepted", "undone"] as const;
export type EnhancementState = (typeof ENHANCEMENT_STATES)[number];
export interface EnhancementSummary extends RecordVersion {
  task_id: string; source_revision: number; fields: EnhancementField[]; state: EnhancementState;
  provider: string; model: string; automatic: boolean; created_at: number; expires_at: number;
  worker_id: string | null; failure: string; accepted_fields: EnhancementField[]; edited_fields: EnhancementField[]; outcome_uncertain: boolean;
}
export interface Enhancement extends EnhancementSummary {
  source: Task; proposed: Partial<Record<EnhancementField, string>>; original_proposed: Partial<Record<EnhancementField, string>> | null; rationale: string;
}
export interface EnhancementConfiguration { provider: string; model: string; model_source: string; providers: string[] }
export interface AutomationSettings extends RecordVersion { enabled: boolean; provider: string | null; model: string | null }
export const AUTOMATIC_STATES = ["not_started", "checking", "idle", "disabled", "waiting", "generating", "stopping", "paused", "stopped"] as const;
export interface AutomaticStatus { state: typeof AUTOMATIC_STATES[number]; reason: string; task_id: string; proposal_id: string; next_check_at: number }
export type EnhancementMutation = "enhancements.create" | "enhancements.generate" | "enhancements.accept" | "enhancements.dismiss" | "enhancements.undo" | "enhancements.recover" | "enhancements.revise";
export interface Task extends TaskCard { description: string; acceptance_criteria: string[]; checklist: ChecklistEntry[]; links: TaskLink[]; locked_fields?: LockableField[]; logs?: string }
export interface BriefReference extends RecordVersion { name: string }
export interface TaskBrief extends RecordVersion { format_version: 1; task: Task; repositories: BriefReference[]; workspace: BriefReference | null; markdown: string }
export const RUN_STATES = ["prepared", "starting", "running", "exited", "failed", "cancelled", "unresolved"] as const;
export const PROVIDER_STATES = ["ready", "running", "completed", "failed", "interrupted", "unresolved"] as const;
export interface TaskRun extends RecordVersion {
  kind: RunKind;
  provider_state?: typeof PROVIDER_STATES[number]; provider_thread_id?: string; provider_turn_id?: string | null;
  effective_configuration?: string; output?: string; output_truncated?: boolean;
  task_id: string; source_revision: number; task_title: string; repository_id: string;
  provider: AgentProvider; permission_mode: PermissionMode; state: typeof RUN_STATES[number];
  cwd: string; created_at: number; expires_at: number; session_id: string | null;
  exit_code: number | null; reason: string; outcome_uncertain: boolean;
  /**
   * The attempt's own clock, in epoch seconds as the store writes it. Each is
   * absent until that happens (an attempt never claimed has no `claimed_at`),
   * and absent means "did not happen or was not recorded", never zero.
   */
  claimed_at?: number | null; started_at?: number | null; finished_at?: number | null;
  /** The checkout's Git directories as preparation observed them; the store's key for "this checkout is taken". */
  git_dir?: string; git_common_dir?: string;
  /** The model fields this attempt was launched with; null when it used the launcher's own default. */
  model_choice?: RecordedModelChoice | null;
  /** Optional worktree & Mavi thread metadata recorded on Mavi task runs. */
  start_point?: string; branch_name?: string; worktree_path?: string; mavi_thread_key?: string;
}
/**
 * A run's model fields as the store records them, e.g. `{ model: "opus", effort: "high" }`:
 * one string per field, `fallback` joined by commas. Fields are the launcher's.
 */
export type RecordedModelChoice = Record<string, string>;
export interface RunPreparation {
  kind?: RunKind;
  id: string; request_id: string; task_id: string; source_revision: number;
  repository_id: string; repository_revision: number; repo_path: string;
  provider: AgentProvider; permission_mode: PermissionMode; acknowledge_bypass: boolean;
  /** Run in a fresh worktree the host creates from `repo_path` (and removes if refused). */
  worktree?: boolean;
  /** This launch's model fields, each overriding the saved default's; the result is recorded on the attempt. */
  model_choice?: LaunchModelChoice;
  /** Optional worktree & Mavi thread parameters persisted on the run. */
  start_point?: string; branch_name?: string; worktree_path?: string; mavi_thread_key?: string;
}
/** What a write sends: everything but the store's own stamps. */
export type TaskDraft = Omit<Task, keyof RecordVersion | "completed_at" | "parent_item_id" | "children">;
export type WorkspaceDraft = Omit<Workspace, keyof RecordVersion>;
export interface Page<T> { items: T[]; total: number; shown: number; has_more: boolean; next_cursor: string | null }
export type Scope = { kind: "global" } | { kind: "workspace" | "repository"; id: string };
/**
 * Every store method this client names. `signals.record` is listed so the union covers the store's methods, but
 * it is the host watcher's alone: `WorkbenchState::request` refuses it from here with `host_only`, because a CI
 * result is the host's observation of GitHub or of a local run and a renderer must not be able to write one.
 */
export type WorkbenchMethod ="decisions.get" | "decisions.list" | "decisions.decide" | "notifications.settings.get" | "notifications.settings.put" | "notifications.delivery.get" | "notifications.ack" | "notifications.native.pending" | "notifications.native.status" | "notifications.native.authorize" | "attention.list" | "attention.get" | "attention.update" | "signals.record" | EnhancementMutation | "runs.prepare_managed" | "runs.prepare_mavi" | "runs.launch_managed" | "runs.stop_managed" | "runs.prepare_terminal" | "runs.bind_thread" | "runs.bind_terminal_thread" | "runs.bind_mavi_thread" | "runs.get" | "runs.list" | "runs.live_snapshot" | "runs.cancel" | "runs.release" | "runs.conversation" | "runs.send_to_agent" | "runs.checkout_identity" | "workspaces.list" | "workspaces.get" | "workspaces.put" | "workspaces.delete" | "repositories.list" | "repositories.get" | "repositories.put" | "items.list" | "items.get" | "items.brief.get" | "items.put" | "items.delete" | "items.restore" | "items.merge" | "items.lineage" | "items.history" | "events.list" | "enhancements.complete" | "verifications.status" | "verifications.run" | "verifications.board" | "enhancements.get" | "enhancements.list" | "enhancements.configuration" | "enhancements.wake" | "enhancements.worker" | "automation.get" | "automation.put" | "automation.list" | "tasks.suggest" | "tasks.organize" | "routines.list" | "routines.get" | "routines.put" | "routines.delete" | "routines.runs.list" | "routines.runs.get" | "routines.run_now" | "routines.status";

export interface WorkbenchError {
  readonly code: string;
  message: string;
  retryable?: boolean;
}

export const ATTENTION_TITLES = {
  run_exited: "Coding agent exited", run_failed: "Coding agent couldn't start",
  run_exit_failed: "Coding agent exited with an error",
  run_unresolved: "Coding agent outcome needs attention",
  enhancement_ready: "Task enhancement ready to review", enhancement_failed: "Task enhancement failed",
  enhancement_interrupted: "Task enhancement outcome is uncertain",
  decision_permission: "Coding agent needs permission", decision_question: "Coding agent needs input",
  // A host watcher's CI result on an agent's branch (dc-store `signals.record`). They are `run` targets with a
  // `run_` kind because every reader holds the closed set run|enhancement|decision and requires the prefix.
  run_ci_passed: "Coding agent branch passed CI", run_ci_failed: "Coding agent branch failed CI",
  run_ci_cancelled: "Coding agent branch CI was canceled",
  run_routine_completed: "Routine run completed",
  run_routine_failed: "Routine run failed",
  run_routine_skipped: "Routine run skipped",
} as const;
/** Where a CI or routine result was observed. */
export const CI_SOURCES = ["github", "gitlab", "bitbucket", "ci_local", "routine"] as const;
/**
 * The facts a signal notice carries (dc-store `signals.record`). `conclusion` is the source's own word, `url` is null
 * when the source gave none, and nothing here is output: the run's log never reaches the inbox.
 */
export interface AttentionSignal {
  source: (typeof CI_SOURCES)[number]; external_id: string;
  kind: "ci_passed" | "ci_failed" | "ci_cancelled" | "routine_completed" | "routine_failed" | "routine_skipped";
  conclusion: string; workflow: string; branch: string; url: string | null; head_sha: string;
}
export interface Attention extends RecordVersion {
  source_sequence: number; task_id: string; task_revision: number; target_type: "run" | "enhancement" | "decision";
  target_id: string; target_revision: number; target_status: "current" | "changed" | "task_changed" | "task_deleted" | "unavailable";
  kind: keyof typeof ATTENTION_TITLES; title: string; created_at: number;
  read_at: number | null; dismissed_at: number | null; snoozed_until: number | null;
  /** Present exactly on the `run_ci_*` kinds. */
  signal?: AttentionSignal;
}
/**
 * A notice whose kind this build does not know: a newer GitPulse (or an agent on a newer store) recorded something
 * this one cannot describe. It is a row, not an error, so one new kind cannot blank the page. It carries only what
 * every notice has; it says it cannot be read and offers nothing to open, because what it targets is unknown.
 */
export interface UnreadAttention extends RecordVersion {
  unreadable: true; source_sequence: number; kind: string; title: typeof UNREADABLE_TITLE; created_at: number;
  read_at: number | null; dismissed_at: number | null; snoozed_until: number | null;
}
export type AttentionRow = Attention | UnreadAttention;
export const UNREADABLE_TITLE = "A notice this version of Waylode cannot read";
const SIGNAL_KIND_OF = {
  run_ci_passed: "ci_passed",
  run_ci_failed: "ci_failed",
  run_ci_cancelled: "ci_cancelled",
  run_routine_completed: "routine_completed",
  run_routine_failed: "routine_failed",
  run_routine_skipped: "routine_skipped",
} as const;
function attentionSignal(value: unknown, kind: keyof typeof SIGNAL_KIND_OF): AttentionSignal {
  const raw = object(value), source = CI_SOURCES.find((s) => s === raw.source);
  const externalID = text(raw.external_id), conclusion = text(raw.conclusion), workflow = text(raw.workflow), branch = text(raw.branch);
  const url = nullableText(raw.url), sha = text(raw.head_sha);
  if (!source || raw.kind !== SIGNAL_KIND_OF[kind] || !/^[A-Za-z0-9_-]{1,128}$/.test(externalID) || !/^[a-z0-9_-]{1,32}$/.test(conclusion) ||
      !workflow.trim() || workflow.length > 200 || !branch.trim() || branch.length > 1024 || /\p{Cc}/u.test(workflow + branch) ||
      (url !== null && (url.length > 2048 || !/^https:\/\/\S+$/u.test(url) || /\p{Cc}/u.test(url))) || !/^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(sha)) return invalid();
  return { source, external_id: externalID, kind: SIGNAL_KIND_OF[kind], conclusion, workflow, branch, url, head_sha: sha };
}
export type AttentionFilter = "active" | "unread" | "all";
export type AttentionAction = "read" | "unread" | "dismiss" | "restore" | "snooze" | "unsnooze";
export interface AttentionWrite { id: string; request_id: string; expected_revision: number; action: AttentionAction; seconds?: number }
export function attention(value: unknown): Attention {
  const raw = object(value), base = version(raw);
  const kind = Object.keys(ATTENTION_TITLES).find((key): key is keyof typeof ATTENTION_TITLES => key === raw.kind);
  const target = raw.target_type, status = raw.target_status;
  const sequence = integer(raw.source_sequence), taskRevision = integer(raw.task_revision), targetRevision = integer(raw.target_revision);
  const taskID = text(raw.task_id), targetID = text(raw.target_id);
  if (!kind || !sequence || base.id !== `event-${sequence}` || !taskRevision || !targetRevision ||
      (target !== "run" && target !== "enhancement" && target !== "decision") || !kind.startsWith(`${target}_`) ||
      (status !== "current" && status !== "changed" && status !== "task_changed" && status !== "task_deleted" && status !== "unavailable") ||
      ![taskID, targetID].every((id) => /^[A-Za-z0-9_-]{1,128}$/.test(id)) || raw.title !== ATTENTION_TITLES[kind]) return invalid();
  // The CI kinds carry their facts and no other kind does: a signal on a run notice, or none on a CI one, is a
  // store this reader does not understand, and is refused like any other mismatch.
  const ci = Object.hasOwn(SIGNAL_KIND_OF, kind) ? (kind as keyof typeof SIGNAL_KIND_OF) : null;
  if ((ci === null) !== (raw.signal === undefined)) return invalid();
  const signal = ci === null ? undefined : attentionSignal(raw.signal, ci);
  return { ...base, source_sequence: sequence, task_id: taskID, task_revision: taskRevision, target_type: target,
    target_id: targetID, target_revision: targetRevision, target_status: status, kind, title: ATTENTION_TITLES[kind], created_at: integer(raw.created_at),
    read_at: raw.read_at === null ? null : integer(raw.read_at), dismissed_at: raw.dismissed_at === null ? null : integer(raw.dismissed_at), snoozed_until: raw.snoozed_until === null ? null : integer(raw.snoozed_until),
    ...(signal ? { signal } : {}) };
}
/**
 * One row of an inbox page. A kind this build does not know becomes an {@link UnreadAttention} row; everything else
 * is decoded exactly as {@link attention} does, and a known kind that is malformed still refuses the page, because
 * that is corruption and not a newer writer. A kind that is not even a plain word is corruption too.
 */
export function attentionRow(value: unknown): AttentionRow {
  const raw = object(value);
  if (typeof raw.kind !== "string" || Object.hasOwn(ATTENTION_TITLES, raw.kind)) return attention(value);
  const base = version(raw), sequence = integer(raw.source_sequence);
  if (!/^[a-z][a-z0-9_]{0,63}$/.test(raw.kind) || !sequence || base.id !== `event-${sequence}`) return invalid();
  return { ...base, unreadable: true, source_sequence: sequence, kind: raw.kind, title: UNREADABLE_TITLE, created_at: integer(raw.created_at),
    read_at: raw.read_at === null ? null : integer(raw.read_at), dismissed_at: raw.dismissed_at === null ? null : integer(raw.dismissed_at), snoozed_until: raw.snoozed_until === null ? null : integer(raw.snoozed_until) };
}
export async function listAttention(scope: Scope, filter: AttentionFilter, cursor?: string): Promise<Page<AttentionRow>> {
  return page(await request("attention.list", { ...scopeParams(scope), filter, limit: 30, ...(cursor ? { cursor } : {}) }), attentionRow);
}
export async function getAttention(id: string): Promise<Attention> {
  const result = record(await request("attention.get", { id }), attention);
  return result.id === id ? result : invalid();
}
export function attentionWrite(item: Pick<AttentionRow, "id" | "revision">, action: AttentionAction): AttentionWrite {
  return { id: item.id, expected_revision: item.revision, request_id: newID(), action, ...(action === "snooze" ? { seconds: 3600 } : {}) };
}
/**
 * The store applies an action to a notice of any kind, so the receipt is decoded as an inbox row: a kind this build
 * cannot read can still be dismissed, and its receipt comes back as the same {@link UnreadAttention} row it was.
 */
export async function updateAttention(input: AttentionWrite): Promise<AttentionRow> {
  const result = record(await request("attention.update", { ...input }), attentionRow);
  if (result.id !== input.id || result.revision !== input.expected_revision + 1) return invalid();
  return result;
}
export interface AgentDecision extends RecordVersion {
  run_id: string; task_id: string; source_revision: number; repository_id: string; repository_revision: number;
  owner_id: string; session_id: string; provider_thread_id: string; provider_turn_id: string; protocol_request_id: string;
  provider: ManagedProvider; permission_mode: PermissionMode; policy_revision: 1; cwd: string;
  kind: "permission" | "question"; payload: string; payload_digest: string; created_at: number; expires_at: number;
  state: "pending" | "decided" | "dispatching" | "resolved" | "cancelled";
  decision: "allow_once" | "deny" | "answer" | null; answer: string | null; actionable: boolean; reason: string;
}
export interface DecisionWrite { id: string; request_id: string; expected_revision: number; payload_digest: string; decision: "allow_once" | "deny" | "answer"; answer?: string }
export function agentDecision(value: unknown): AgentDecision {
  const raw = object(value), base = version(raw);
  const id = (v: unknown) => { const s = text(v); return /^[A-Za-z0-9_-]{1,128}$/.test(s) ? s : invalid(); };
  const opaque = (v: unknown) => { const s = text(v); return s.trim() && new TextEncoder().encode(s).length <= 256 && !s.includes("\0") ? s : invalid(); };
  const positive = (v: unknown) => { const n = integer(v); return n > 0 ? n : invalid(); };
  const provider = raw.provider, kind = raw.kind, state = raw.state, decision = raw.decision, actionable = boolean(raw.actionable);
  const mode = PERMISSION_MODES.find((mode) => mode === raw.permission_mode);
  const payload = text(raw.payload), digest = text(raw.payload_digest), answer = nullableText(raw.answer), cwd = text(raw.cwd);
  const created = integer(raw.created_at), expires = integer(raw.expires_at);
  const named = asAgentProvider(provider);
  if (!named || !supportsManaged(named) || (kind !== "permission" && kind !== "question") || !mode || raw.policy_revision !== 1 ||
      (state !== "pending" && state !== "decided" && state !== "dispatching" && state !== "resolved" && state !== "cancelled") ||
      (decision !== null && decision !== "allow_once" && decision !== "deny" && decision !== "answer") ||
      (decision === "answer" && (kind !== "question" || !answer?.trim())) || (decision === "allow_once" && kind !== "permission") ||
      (decision !== "answer" && answer !== null) || ((state === "decided" || state === "dispatching") && decision === null) ||
      (state === "pending" && decision !== null) || (actionable && state !== "pending") ||
      !/^[a-f0-9]{64}$/.test(digest) || !payload || new TextEncoder().encode(payload).length > 65536 || payload.includes("\0") ||
      (answer !== null && new TextEncoder().encode(answer).length > 16384) || expires <= created || expires > created + 300 ||
      !cwd || new TextEncoder().encode(cwd).length > 4096 || cwd.includes("\0")) return invalid();
  let parsed: unknown; try { parsed = JSON.parse(payload); } catch { return invalid(); } object(parsed);
  return { ...base, id: id(base.id), run_id: id(raw.run_id), task_id: id(raw.task_id), source_revision: positive(raw.source_revision),
    repository_id: id(raw.repository_id), repository_revision: positive(raw.repository_revision), owner_id: id(raw.owner_id), session_id: id(raw.session_id),
    provider_thread_id: opaque(raw.provider_thread_id), provider_turn_id: opaque(raw.provider_turn_id), protocol_request_id: opaque(raw.protocol_request_id),
    provider: named, permission_mode: mode, policy_revision: 1, cwd, kind, payload, payload_digest: digest, created_at: created, expires_at: expires,
    state, decision, answer, actionable, reason: text(raw.reason) };
}
/**
 * Review records the host raises on an ended attempt share its run's decision
 * list but are not provider requests: nothing answers them here, and they are
 * read through `cmd_attempt_review`. They are left out of the provider list
 * rather than refused as malformed, which would fail the whole page.
 */
const HOST_REVIEW_KINDS: ReadonlySet<unknown> = new Set(["change_review", "merge_unreviewed"]);
function providerDecisions(value: unknown): Page<AgentDecision> {
  const result = page(value, (raw) => (HOST_REVIEW_KINDS.has(object(raw).kind) ? null : agentDecision(raw)));
  const items = result.items.filter((item): item is AgentDecision => item !== null);
  return { ...result, items, shown: items.length };
}
export async function listAgentDecisions(runID: string, cursor?: string): Promise<Page<AgentDecision>> {
  const result = providerDecisions(await request("decisions.list", { run_id: runID, limit: 30, ...(cursor ? { cursor } : {}) }));
  return result.items.every((item) => item.run_id === runID) ? result : invalid();
}
/**
 * The first page of a run's requests still pending. The store lists a run's
 * decisions oldest first, so an unfiltered first page of a long run is its
 * oldest, long-answered requests, and the ones waiting now are past it.
 */
export async function listPendingDecisions(runID: string): Promise<Page<AgentDecision>> {
  const result = providerDecisions(await request("decisions.list", { run_id: runID, state: "pending", limit: 30 }));
  return result.items.every((item) => item.run_id === runID && item.state === "pending") ? result : invalid();
}

export interface DecisionQuestion { id: string; question: string; options: {label: string; description: string}[] }
export function decisionQuestions(source: AgentDecision): DecisionQuestion[] {
  if (source.kind !== "question") return [];
  const payload = object(decodeJSON(source.payload));
  if (payload.method !== "item/tool/requestUserInput") return [];
  const raw = object(payload.params).questions;
  if (!Array.isArray(raw) || raw.length < 1 || raw.length > 3) return invalid();
  const ids = new Set<string>();
  return raw.map((value: unknown) => {
    const q = object(value), key = text(q.id), question = text(q.question);
    if (!key.trim() || ids.has(key) || q.isSecret === true || !question.trim()) return invalid();
    ids.add(key);
    const options = q.options == null ? [] : q.options;
    if (!Array.isArray(options) || options.length > 32) return invalid();
    return {id:key, question, options:options.map((option: unknown) => { const row = object(option); return {label:text(row.label),description:text(row.description)}; })};
  });
}
export function structuredDecisionAnswer(source: AgentDecision, values: Record<string, string>): string {
  const questions = decisionQuestions(source);
  if (!questions.length || Object.keys(values).length !== questions.length) return invalid();
  const pairs = questions.map((q): [string, string[]] => {
    const answer = values[q.id];
    if (typeof answer !== "string" || !answer.trim()) return invalid();
    return [q.id, [answer]];
  });
  const answer = questions.length === 1 ? pairs[0][1][0] : JSON.stringify(Object.fromEntries(pairs));
  if (new TextEncoder().encode(answer).byteLength > 16384) return invalid();
  return answer;
}
export async function decisionWrite(item: AgentDecision, decision: DecisionWrite["decision"], answer?: string): Promise<DecisionWrite> {
  if (!item.actionable || item.state !== "pending" || (decision === "allow_once" && item.kind !== "permission") ||
      (decision === "answer" && (item.kind !== "question" || !answer?.trim())) || (decision !== "answer" && answer !== undefined)) return invalid();
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(item.payload));
  const encoded = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
  if (encoded !== item.payload_digest) throw new WorkbenchError("protocol_error", "The stored request does not match its payload digest. No decision was saved.");
  return { id: item.id, request_id: newID(), expected_revision: item.revision, payload_digest: encoded, decision, ...(answer !== undefined ? { answer } : {}) };
}
export async function saveAgentDecision(source: AgentDecision, input: DecisionWrite): Promise<AgentDecision> {
  if (input.id !== source.id || input.expected_revision !== source.revision || input.payload_digest !== source.payload_digest) return invalid();
  const result = record(await request("decisions.decide", { ...input }), agentDecision);
  if (result.id !== source.id || result.revision !== source.revision + 1 || result.state !== "decided" || result.decision !== input.decision || result.answer !== (input.answer ?? null)) return invalid();
  for (const key of ["run_id", "task_id", "source_revision", "repository_id", "repository_revision", "owner_id", "session_id", "provider_thread_id", "provider_turn_id", "protocol_request_id", "payload", "payload_digest", "policy_revision", "permission_mode", "cwd", "expires_at"] as const) {
    if (result[key] !== source[key]) return invalid();
  }
  return result;
}
export interface NotificationSettings extends RecordVersion {
  profile_id: string; enabled: boolean; sound: boolean; background: boolean; after_sequence: number;
  quiet_start: number | null; quiet_end: number | null;
  muted_workspace_ids: string[]; muted_repository_ids: string[]; muted_task_ids: string[];
}
export type NotificationDraft = Omit<NotificationSettings, "id" | "revision" | "updated_at" | "profile_id" | "after_sequence">;
export type NotificationWrite = NotificationDraft & { id: "profile"; expected_revision: number; request_id: string };
export interface NativeNotificationStatus { available: boolean; authorization: "unavailable" | "unknown" | "not_determined" | "denied" | "authorized" | "provisional"; error: string | null }
export interface NotificationDelivery extends RecordVersion { task_id: string; native_id: string; state: "uncertain" | "submitted" | "failed"; created_at: number; updated_at: number; activated_at: number | null; acknowledged_at: number | null }
export function notificationSettings(value: unknown): NotificationSettings {
  const raw = object(value), base = version(raw), profile = text(raw.profile_id);
  const minute = (v: unknown) => { if (v === null) return null; const n = integer(v); return n < 1440 ? n : invalid(); };
  const scopes = (v: unknown) => { const ids = strings(v); return ids.length <= 64 && new Set(ids).size === ids.length && ids.every((id) => /^[A-Za-z0-9_-]{1,128}$/.test(id)) ? ids : invalid(); };
  const start = minute(raw.quiet_start), end = minute(raw.quiet_end);
  if (base.id !== "profile" || !/^[a-f0-9]{32}$/.test(profile) || (start === null) !== (end === null) || start !== null && start === end) return invalid();
  return { ...base, profile_id: profile, enabled: boolean(raw.enabled), sound: boolean(raw.sound), background: boolean(raw.background), after_sequence: integer(raw.after_sequence), quiet_start: start, quiet_end: end, muted_workspace_ids: scopes(raw.muted_workspace_ids), muted_repository_ids: scopes(raw.muted_repository_ids), muted_task_ids: scopes(raw.muted_task_ids) };
}
export function notificationDraft(settings: NotificationSettings): NotificationDraft {
  return { enabled: settings.enabled, sound: settings.sound, background: settings.background, quiet_start: settings.quiet_start, quiet_end: settings.quiet_end, muted_workspace_ids: [...settings.muted_workspace_ids], muted_repository_ids: [...settings.muted_repository_ids], muted_task_ids: [...settings.muted_task_ids] };
}
export async function getNotificationSettings(): Promise<NotificationSettings> { return record(await request("notifications.settings.get", { id: "profile" }), notificationSettings); }
export async function putNotificationSettings(write: NotificationWrite): Promise<NotificationSettings> {
  const result = record(await request("notifications.settings.put", { ...write }), notificationSettings);
  return result.revision === write.expected_revision + 1 ? result : invalid();
}
export async function nativeNotificationStatus(authorize = false): Promise<NativeNotificationStatus> {
  const raw = object(await request(authorize ? "notifications.native.authorize" : "notifications.native.status", {}));
  const authorization = raw.authorization;
  if (authorization !== "unavailable" && authorization !== "unknown" && authorization !== "not_determined" && authorization !== "denied" && authorization !== "authorized" && authorization !== "provisional") return invalid();
  const available = boolean(raw.available);
  if (!available && authorization !== "unavailable") return invalid();
  return { available, authorization, error: nullableText(raw.error) };
}
export function notificationDelivery(value: unknown): NotificationDelivery {
  const raw = object(value), base = version(raw), state = raw.state, native = text(raw.native_id), task = text(raw.task_id);
  if ((state !== "uncertain" && state !== "submitted" && state !== "failed") || !/^event-[0-9]{1,16}$/.test(base.id) || !new RegExp(`^gitpulse\\.[a-f0-9]{32}\\.${base.id}$`).test(native) || !/^[A-Za-z0-9_-]{1,128}$/.test(task)) return invalid();
  const activated = raw.activated_at === null ? null : integer(raw.activated_at), acknowledged = raw.acknowledged_at === null ? null : integer(raw.acknowledged_at);
  if (acknowledged !== null && activated === null) return invalid();
  return { ...base, state, native_id: native, task_id: task, created_at: integer(raw.created_at), updated_at: integer(raw.updated_at), activated_at: activated, acknowledged_at: acknowledged };
}
export async function getNotificationDelivery(id: string): Promise<NotificationDelivery> {
  const result = record(await request("notifications.delivery.get", { id }), notificationDelivery);
  return result.id === id ? result : invalid();
}
export async function pendingNotificationActivation(): Promise<NotificationDelivery | null> {
  const result = page(await request("notifications.native.pending", {}), notificationDelivery);
  if (result.items.length > 1 || result.items.some((d) => d.activated_at === null || d.acknowledged_at !== null)) return invalid();
  return result.items[0] ?? null;
}
export async function acknowledgeNotification(id: string): Promise<void> {
  const current = await getNotificationDelivery(id);
  if (current.acknowledged_at !== null) return;
  const write = { id, expected_revision: current.revision, request_id: newID() };
  const result = record(await request("notifications.ack", write), notificationDelivery);
  if (result.id !== id || result.revision !== current.revision + 1 || result.acknowledged_at === null) return invalid();
}

export class WorkbenchError extends Error {
  constructor(readonly code: string, message: string) { super(message); }
}
function invalid(): never { throw new WorkbenchError("protocol_error", "Task storage returned an invalid response."); }
function object(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return invalid();
  return value as Record<string, unknown>;
}
function text(value: unknown): string { return typeof value === "string" ? value : invalid(); }
function integer(value: unknown): number { return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : invalid(); }
function nullableText(value: unknown): string | null { return value === null ? null : text(value); }
function boolean(value: unknown): boolean { return typeof value === "boolean" ? value : invalid(); }
function strings(value: unknown): string[] { if (!Array.isArray(value) || value.length > 10_000) return invalid(); return value.map(text); }
function version(raw: Record<string, unknown>): RecordVersion {
  const revision = integer(raw.revision);
  const id = text(raw.id);
  if (!revision || !/^[A-Za-z0-9_-]{1,128}$/.test(id)) return invalid();
  return { id, revision, updated_at: integer(raw.updated_at) };
}
export function repository(value: unknown): Repository {
  const raw = object(value);
  return { ...version(raw), name: text(raw.name), identity_key: text(raw.identity_key), remote_url: nullableText(raw.remote_url) };
}
function workspaceBase(raw: Record<string, unknown>) {
  return { ...version(raw), name: text(raw.name), icon: text(raw.icon), color: text(raw.color), position: integer(raw.position), archived: boolean(raw.archived), pinned: boolean(raw.pinned) };
}
export function workspaceCard(value: unknown): WorkspaceCard { const raw = object(value); return { ...workspaceBase(raw), repository_count: integer(raw.repository_count) }; }
export function workspace(value: unknown): Workspace { const raw = object(value); return { ...workspaceBase(raw), description: text(raw.description), repository_ids: strings(raw.repository_ids) }; }
export function taskCard(value: unknown): TaskCard {
  const raw = object(value);
  const status = asTaskStatus(raw.status);
  const priority = integer(raw.priority);
  const repositories = strings(raw.repository_ids);
  const primary = text(raw.primary_repository_id);
  if (!status || priority > 3 || repositories.length > 64 || new Set(repositories).size !== repositories.length || !repositories.includes(primary)) return invalid();
  return { ...version(raw), title: text(raw.title), kind: text(raw.kind), status, priority,
    severity: nullableText(raw.severity), owner: nullableText(raw.owner), due_at: raw.due_at === null ? null : integer(raw.due_at),
    labels: strings(raw.labels), repository_ids: repositories, primary_repository_id: primary,
    home_workspace_id: nullableText(raw.home_workspace_id), position: integer(raw.position),
    // Absent on a task no schema 11 write has touched: not archived, not completed.
    archived: raw.archived === undefined ? false : boolean(raw.archived),
    completed_at: raw.completed_at === undefined || raw.completed_at === null ? null : integer(raw.completed_at),
    ...(raw.source_tracker === undefined ? {} : { source_tracker: nullableText(raw.source_tracker) }),
    ...(raw.external_key === undefined ? {} : { external_key: nullableText(raw.external_key) }),
    ...(raw.external_id === undefined ? {} : { external_id: nullableText(raw.external_id) }),
    ...(raw.external_url === undefined ? {} : { external_url: nullableText(raw.external_url) }) };
}
function checklist(value: unknown): ChecklistEntry[] {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.length > MAX_CHECKLIST) return invalid();
  return value.map((entry) => {
    const raw = object(entry), text_ = text(raw.text);
    if (!text_.trim() || new TextEncoder().encode(text_).length > MAX_CHECKLIST_TEXT) return invalid();
    return { text: text_, done: boolean(raw.done) };
  });
}
function links(value: unknown): TaskLink[] {
  if (value === undefined) return [];
  if (!Array.isArray(value) || value.length > MAX_TASK_LINKS) return invalid();
  return value.map((entry) => {
    const raw = object(entry), id = text(raw.item_id);
    const kind = LINK_KINDS.find((kind) => kind === raw.kind);
    if (!kind || !/^[A-Za-z0-9_-]{1,128}$/.test(id)) return invalid();
    return { kind, item_id: id };
  });
}
function distinct(value: unknown, max: number): string[] {
  const fields = strings(value);
  if (fields.length > max || new Set(fields).size !== fields.length) return invalid();
  return fields;
}
function lockFields(value: unknown): EnhancementField[] {
  return distinct(value, 2).map((field) => field === "title" || field === "description" ? field : invalid());
}
function taskLocks(value: unknown): LockableField[] {
  return distinct(value, 3).map((field) => field === "title" || field === "description" || field === "acceptance_criteria" ? field : invalid());
}
function refineParts(value: unknown): RefinePart[] {
  return distinct(value, REFINE_PARTS.length).map((part) => REFINE_PARTS.find((known) => known === part) ?? invalid());
}
export function task(value: unknown): Task {
  const raw = object(value);
  const logs = raw.logs === undefined ? undefined : text(raw.logs);
  if (logs !== undefined && (logs.includes("\0") || new TextEncoder().encode(logs).length > 1024 * 1024)) return invalid();
  return { ...taskCard(raw), description: text(raw.description), acceptance_criteria: strings(raw.acceptance_criteria), checklist: checklist(raw.checklist), links: links(raw.links), ...(logs === undefined ? {} : { logs }), ...(raw.locked_fields === undefined ? {} : { locked_fields: taskLocks(raw.locked_fields) }) };
}
/** Stored proposals are text (title/description) or, from schema 12, refinements; a body written before it has no kind. */
export function enhancementKind(value: unknown): "text" | "refine" {
  const kind = object(value).kind;
  return kind === undefined || kind === "text" ? "text" : kind === "refine" ? "refine" : invalid();
}
export function enhancementSummary(value: unknown): EnhancementSummary {
  const raw = object(value);
  if (enhancementKind(raw) !== "text") return invalid();
  const state = ENHANCEMENT_STATES.find((state) => state === raw.state);
  const fields = lockFields(raw.fields);
  const taskID = text(raw.task_id), sourceRevision = integer(raw.source_revision);
  const provider = text(raw.provider), model = text(raw.model);
  const worker = raw.worker_id === undefined ? null : text(raw.worker_id);
  const failure = raw.failure === undefined ? "" : text(raw.failure);
  const accepted = raw.accepted_fields === undefined ? [] : lockFields(raw.accepted_fields);
  const edited = raw.edited_fields === undefined ? [] : lockFields(raw.edited_fields);
  const uncertain = raw.outcome_uncertain === undefined ? false : boolean(raw.outcome_uncertain);
  if (!state || !fields.length || !sourceRevision || !/^[A-Za-z0-9_-]{1,128}$/.test(taskID) ||
      !provider.trim() || provider.length > 128 || !model.trim() || model.length > 512 ||
      (worker !== null && !/^[A-Za-z0-9_-]{1,128}$/.test(worker)) ||
      (["running", "cancel_requested"].includes(state) && worker === null) ||
      (["failed", "cancelled", "interrupted"].includes(state) && !failure.trim()) ||
      (state === "interrupted" && !uncertain) ||
      (["accepted", "undone"].includes(state) && !accepted.length) ||
      [...accepted, ...edited].some((field) => !fields.includes(field))) return invalid();
  return { ...version(raw), task_id: taskID, source_revision: sourceRevision, fields, state, provider, model,
    automatic: boolean(raw.automatic), created_at: integer(raw.created_at), expires_at: integer(raw.expires_at),
    worker_id: worker, failure, accepted_fields: accepted, edited_fields: edited, outcome_uncertain: uncertain };
}
function proposalFields(value: unknown, requested: EnhancementField[], required: boolean): Partial<Record<EnhancementField, string>> {
  const proposed: Partial<Record<EnhancementField, string>> = {};
  if (value !== undefined) {
    const fields = object(value);
    for (const [field, value] of Object.entries(fields)) {
      if ((field !== "title" && field !== "description") || !requested.includes(field)) return invalid();
      const content = text(value);
      if (content.includes("\0") || (field === "title" && (!content.trim() || [...content].length > 300)) ||
          new TextEncoder().encode(content).length > (field === "title" ? 1200 : 65_536)) return invalid();
      proposed[field] = content;
    }
    if (requested.some((field) => proposed[field] === undefined)) return invalid();
  } else if (required) return invalid();
  return proposed;
}
export function enhancement(value: unknown): Enhancement {
  const raw = object(value), summary = enhancementSummary(raw), source = task(raw.source);
  if (source.id !== summary.task_id || source.revision !== summary.source_revision) return invalid();
  const proposed = proposalFields(raw.proposed, summary.fields, ["ready", "accepted", "undone"].includes(summary.state));
  const original = raw.original_proposed === undefined ? null : proposalFields(raw.original_proposed, summary.fields, true);
  if ((summary.edited_fields.length && original === null) || (original && summary.fields.some((field) => (original[field] !== proposed[field]) !== summary.edited_fields.includes(field)))) return invalid();
  return { ...summary, source, proposed, original_proposed: original, rationale: raw.rationale === undefined ? "" : text(raw.rationale) };
}
/** A stored refinement proposal, as the review of it needs it. */
export interface StoredRefinement extends RecordVersion {
  task_id: string; source_revision: number; state: EnhancementState; fields: RefinePart[]; accepted_fields: RefinePart[];
  created_item_ids: string[]; applied_task_revision: number | null;
  proposed: { acceptance_criteria: string[]; split_into: { title: string; description: string }[]; duplicate_of: { id: string; reason: string }[] };
}
export function storedRefinement(value: unknown): StoredRefinement {
  const raw = object(value);
  if (enhancementKind(raw) !== "refine") return invalid();
  const state = ENHANCEMENT_STATES.find((state) => state === raw.state);
  const taskID = text(raw.task_id), sourceRevision = integer(raw.source_revision), fields = refineParts(raw.fields);
  const proposed = raw.proposed === undefined ? {} : object(raw.proposed);
  const list = (value: unknown): unknown[] => value === undefined ? [] : Array.isArray(value) && value.length <= 64 ? value : invalid();
  const ids = list(raw.created_item_ids).map(text);
  if (!state || !fields.length || !sourceRevision || !/^[A-Za-z0-9_-]{1,128}$/.test(taskID) || ids.some((id) => !/^[A-Za-z0-9_-]{1,128}$/.test(id))) return invalid();
  return {
    ...version(raw), task_id: taskID, source_revision: sourceRevision, state, fields,
    accepted_fields: raw.accepted_fields === undefined ? [] : refineParts(raw.accepted_fields),
    created_item_ids: ids, applied_task_revision: raw.applied_task_revision === undefined ? null : integer(raw.applied_task_revision),
    proposed: {
      acceptance_criteria: list(proposed.acceptance_criteria).map(text),
      split_into: list(proposed.split_into).map((entry) => { const row = object(entry); return { title: text(row.title), description: row.description === undefined ? "" : text(row.description) }; }),
      duplicate_of: list(proposed.duplicate_of).map((entry) => { const row = object(entry); return { id: text(row.id), reason: row.reason === undefined ? "" : text(row.reason) }; }),
    },
  };
}
export function page<T>(value: unknown, decode: (raw: unknown) => T): Page<T> {
  const raw = object(value);
  if (raw.ok !== true || !Array.isArray(raw.items) || raw.items.length > 200) return invalid();
  const total = integer(raw.total), shown = integer(raw.shown), more = boolean(raw.has_more), cursor = nullableText(raw.next_cursor);
  if (shown !== raw.items.length || total < shown || (more && (!cursor || shown === 0)) || (!more && cursor !== null)) return invalid();
  return { items: raw.items.map(decode), total, shown, has_more: more, next_cursor: cursor };
}
export function explainError(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null && "message" in error && typeof error.message === "string") return error.message;
  return typeof error === "string" ? error : "Task storage is unavailable. Try again.";
}
export function newID(): string { return crypto.randomUUID(); }
export const WORKBENCH_REQUEST_TIMEOUT_MS = 30_000;
export async function request(method: WorkbenchMethod | ProposalMethod, input: Record<string, unknown>, options?: IpcOptions): Promise<unknown> {
  try { return decodeJSON(await invoke<unknown>("cmd_workbench_request", { method, input: JSON.stringify(input) }, options)); }
  catch (error) {
    const code = typeof error === "object" && error !== null && "code" in error && typeof error.code === "string" ? error.code : "transport_error";
    throw new WorkbenchError(code, explainError(error));
  }
}
function decodeJSON(value: unknown): unknown {
  if (typeof value !== "string" || value.length > 2 * 1024 * 1024) return invalid();
  try { return JSON.parse(value); } catch { return invalid(); }
}
export function taskRun(value: unknown): TaskRun {
  const raw = object(value);
  const state = RUN_STATES.find((state) => state === raw.state);
  const permission = PERMISSION_MODES.find((mode) => mode === raw.permission_mode);
  const provider = raw.provider;
  const kind = raw.kind;
  if (kind !== "external_terminal" && kind !== "managed" && kind !== "mavi") return invalid();
  const providerState = PROVIDER_STATES.find((value) => value === raw.provider_state);
  if (raw.provider_state !== undefined && (!providerState || kind !== "managed")) return invalid();
  const thread = raw.provider_thread_id === undefined ? undefined : text(raw.provider_thread_id);
  const turn = raw.provider_turn_id === undefined ? undefined : nullableText(raw.provider_turn_id);
  if (providerState && ["ready", "running", "completed"].includes(providerState) && !thread?.trim()) return invalid();
  if (providerState && ["running", "completed"].includes(providerState) && !turn?.trim()) return invalid();
  if (thread !== undefined && (!thread.trim() || (kind === "external_terminal" && state === "prepared") || (kind === "managed" && !providerState))) return invalid();
  if (turn !== undefined && (!providerState || !thread?.trim())) return invalid();
  const named = asAgentProvider(provider);
  if (!state || !permission || !named) return invalid();
  const source = integer(raw.source_revision);
  if (!source) return invalid();
  return { ...version(raw), kind,
    ...(providerState ? {provider_state: providerState} : {}),
    ...(thread === undefined ? {} : {provider_thread_id: thread}),
    ...(turn === undefined ? {} : {provider_turn_id: turn}),
    ...(raw.effective_configuration === undefined ? {} : {effective_configuration: text(raw.effective_configuration)}),
    ...(raw.output === undefined ? {} : {output: text(raw.output)}),
    ...(raw.output_truncated === undefined ? {} : {output_truncated: boolean(raw.output_truncated)}),
    task_id: text(raw.task_id), source_revision: source, task_title: text(raw.task_title), repository_id: text(raw.repository_id), provider: named, permission_mode: permission, state,
    cwd: text(raw.cwd), created_at: integer(raw.created_at), expires_at: integer(raw.expires_at), session_id: nullableText(raw.session_id),
    exit_code: raw.exit_code === null ? null : integer(raw.exit_code), reason: text(raw.reason), outcome_uncertain: boolean(raw.outcome_uncertain),
    ...(raw.model_choice === undefined ? {} : { model_choice: modelChoice(raw.model_choice) }),
    // The attempt's own clock. Absent stays absent (never zero). An outcome nobody observed is
    // stored two ways in dc-store `runs.rs`: a finish that records it as uncertain leaves
    // `finished_at` null (kept: a statement, not a gap), while the reconciler's release stamps
    // `finished_at` with the time it noticed and sets `outcome_uncertain`. That stamp is not
    // when the agent ended, so a reader of `finished_at` must also read `outcome_uncertain`
    // (see `runWindowOf`).
    ...(raw.claimed_at == null ? {} : { claimed_at: integer(raw.claimed_at) }),
    ...(raw.started_at == null ? {} : { started_at: integer(raw.started_at) }),
    ...(raw.finished_at === undefined ? {} : { finished_at: raw.finished_at === null ? null : integer(raw.finished_at) }),
    ...(raw.git_dir === undefined ? {} : { git_dir: text(raw.git_dir) }),
    ...(raw.git_common_dir === undefined ? {} : { git_common_dir: text(raw.git_common_dir) }),
    ...(raw.start_point === undefined ? {} : { start_point: text(raw.start_point) }),
    ...(raw.branch_name === undefined ? {} : { branch_name: text(raw.branch_name) }),
    ...(raw.worktree_path === undefined ? {} : { worktree_path: text(raw.worktree_path) }),
    ...(raw.mavi_thread_key === undefined ? {} : { mavi_thread_key: text(raw.mavi_thread_key) }) };
}
/** A run's recorded model fields. Absent on attempts stored before schema 11. */
function modelChoice(value: unknown): RecordedModelChoice | null {
  if (value === undefined || value === null) return null;
  const raw = object(value), entries = Object.entries(raw);
  if (entries.length > 8) return invalid();
  return Object.fromEntries(entries.map(([key, entry]) => /^[a-z_]{1,32}$/.test(key) ? [key, text(entry)] : invalid()));
}
export async function getRepository(id: string): Promise<Repository> {
  const repo = record(await request("repositories.get", { id }), repository);
  return repo.id === id ? repo : invalid();
}
export async function prepareTaskRun(input: RunPreparation): Promise<TaskRun> {
  const { kind = "external_terminal", ...body } = input;
  const method: WorkbenchMethod =
    kind === "managed"
      ? "runs.prepare_managed"
      : kind === "mavi"
        ? "runs.prepare_mavi"
        : "runs.prepare_terminal";
  const run = record(await request(method, body), taskRun);
  if (run.kind !== kind || run.id !== input.id || run.task_id !== input.task_id || run.source_revision !== input.source_revision || run.repository_id !== input.repository_id || run.provider !== input.provider || run.permission_mode !== input.permission_mode || run.state !== "prepared") return invalid();
  return run;
}
export async function bindMaviRunThread(id: string, maviThreadKey: string): Promise<TaskRun> {
  const run = record(await request("runs.bind_mavi_thread", { id, mavi_thread_key: maviThreadKey }), taskRun);
  if (run.id !== id || run.kind !== "mavi" || run.mavi_thread_key !== maviThreadKey.trim()) return invalid();
  return run;
}
export const MAX_MANAGED_CONTINUATIONS = 8;
export async function launchManagedRun(
  id: string,
  options?: { maxContinuations?: number },
): Promise<TaskRun> {
  const max = options?.maxContinuations;
  if (
    max !== undefined &&
    (!Number.isInteger(max) || max < 0 || max > MAX_MANAGED_CONTINUATIONS)
  ) {
    throw new WorkbenchError(
      "invalid_input",
      `Managed follow-ups may be at most ${MAX_MANAGED_CONTINUATIONS} turns.`,
    );
  }
  const body = max && max > 0 ? { id, max_continuations: max } : { id };
  const run = record(await request("runs.launch_managed", body), taskRun);
  return run.id === id && run.kind === "managed" && supportsManaged(run.provider) ? run : invalid();
}
export async function stopManagedRun(id: string): Promise<void> {
  const result = object(await request("runs.stop_managed", {id}));
  if (result.ok !== true) invalid();
}
/** The Git identity of the checkout holding a directory, by the probe a preparation records. */
export interface CheckoutIdentity { cwd: string; git_dir: string; git_common_dir: string }
/**
 * Asks the host which checkout holds `path`, so "is it taken" can be asked by
 * the key the store refuses on (`git_dir`) — not by the directory, which may
 * be a subfolder of the checkout another attempt is working in.
 */
export async function checkoutIdentity(path: string): Promise<CheckoutIdentity> {
  const raw = object(await request("runs.checkout_identity", { repo_path: path }));
  if (raw.ok !== true) return invalid();
  const cwd = text(raw.cwd), gitDir = text(raw.git_dir), commonDir = text(raw.git_common_dir);
  if (!cwd || !gitDir || !commonDir) return invalid();
  return { cwd, git_dir: gitDir, git_common_dir: commonDir };
}
export async function getTaskRun(id: string): Promise<TaskRun> {
  const run = record(await request("runs.get", { id }), taskRun);
  return run.id === id ? run : invalid();
}
export async function listTaskRuns(taskID: string, cursor?: string): Promise<Page<TaskRun>> {
  const result = page(await request("runs.list", { task_id: taskID, limit: 30, newest: true, ...(cursor ? { cursor } : {}) }), taskRun);
  return result.items.every((run) => run.task_id === taskID) ? result : invalid();
}
/**
 * The newest `exited` attempts across tasks, for finding the ones a reconciler
 * released without an observed exit. `complete` is false when more exist than
 * one page shows: a reader must not treat the list as every uncertain run.
 */
export async function listRecentExitedRuns(): Promise<{ runs: TaskRun[]; complete: boolean }> {
  const result = page(await request("runs.list", { state: "exited", limit: 100, newest: true }), taskRun);
  return result.items.every((run) => run.state === "exited") ? { runs: result.items, complete: !result.has_more } : invalid();
}
/**
 * Every attempt in one repository, across tasks, in a state that can hold a
 * checkout — what the handoff form needs to see which checkouts already have
 * an agent. Asked per state, newest first, so a long-running agent can never
 * be pushed off the first page by later history; `prepared` rows past their
 * expiry are among them and are filtered by the caller's clock.
 */
export async function listHoldingRuns(repositoryID: string): Promise<TaskRun[]> {
  return (await holdingRuns({ repository_id: repositoryID }, (run) => run.repository_id === repositoryID)).runs;
}
/**
 * Every attempt of one task that can hold a checkout — the agents working on
 * it — independent of how far its history has been paged. `complete` is false
 * when a state had more than one page, so a caller can say the list is a floor.
 */
export async function listLiveTaskRuns(taskID: string): Promise<{ runs: TaskRun[]; complete: boolean }> {
  return holdingRuns({ task_id: taskID }, (run) => run.task_id === taskID);
}
/**
 * Every attempt, across tasks, that can hold a checkout: what the board needs
 * to mark the cards with agents working on them. Same paging as above.
 */
export async function listAllLiveRuns(): Promise<{ runs: TaskRun[]; complete: boolean; workingComplete: boolean }> {
  return holdingRuns({}, () => true);
}
/**
 * Above the store's live-attempt ceiling (64), so the live states fit on one
 * page; `prepared` can still overflow with expired rows, and `complete` says
 * so. It was 50, under that ceiling: with more agents running than that in
 * one repository, the handoff form could not see which checkouts they held.
 */
const HOLDING_PAGE = 100;
const HOLDING_SNAPSHOT_STATES: ReadonlySet<string> = new Set(["prepared", "starting", "running", "unresolved"]);

export interface LiveRunPending {
  count: number;
  more: boolean;
}

export interface LiveRunsSnapshot {
  runs: TaskRun[];
  complete: boolean;
  workingComplete: boolean;
  pending: Map<string, LiveRunPending>;
}

/** Validates a `runs.live_snapshot` response payload with strict type and bound checks. */
export function decodeLiveRunsSnapshot(value: unknown): LiveRunsSnapshot {
  const raw = object(value);
  if (raw.ok !== true || !Array.isArray(raw.runs) || raw.runs.length > HOLDING_PAGE * 4) return invalid();
  const runs = raw.runs.map(taskRun);
  if (!runs.every((run) => HOLDING_SNAPSHOT_STATES.has(run.state))) return invalid();
  const complete = boolean(raw.complete);
  const workingComplete = boolean(raw.working_complete);
  const pendingObj = object(raw.pending);
  const pending = new Map<string, LiveRunPending>();
  for (const [runId, entry] of Object.entries(pendingObj)) {
    const key = text(runId);
    if (!key || key.length > 128) return invalid();
    const row = object(entry);
    pending.set(key, { count: integer(row.count), more: boolean(row.more) });
  }
  return { runs, complete, workingComplete, pending };
}

/**
 * Reads all holding runs across tasks and per-run pending provider decision
 * counts in one read-only host round-trip (`runs.live_snapshot`).
 */
export async function readLiveRunsSnapshot(): Promise<LiveRunsSnapshot> {
  return decodeLiveRunsSnapshot(await request("runs.live_snapshot", {}));
}
async function holdingRuns(scope: { repository_id: string } | { task_id: string } | Record<string, never>, belongs: (run: TaskRun) => boolean): Promise<{ runs: TaskRun[]; complete: boolean; workingComplete: boolean }> {
  const states = ["prepared", "starting", "running", "unresolved"];
  const pages = await Promise.all(states.map(async (state) => {
    const result = page(await request("runs.list", { ...scope, state, limit: HOLDING_PAGE, newest: true }), taskRun);
    return result.items.every((run) => belongs(run) && run.state === state) ? result : invalid();
  }));
  // `workingComplete` leaves `prepared` out: a prepared row has not started,
  // can be a long backlog of expired rows, and says nothing about whether the
  // runs that are working were all seen. A caller deciding what a quit stops
  // asks this; `complete` stays the answer for every state.
  return {
    runs: pages.flatMap((result) => result.items),
    complete: pages.every((result) => !result.has_more),
    workingComplete: pages.every((result, index) => states[index] === "prepared" || !result.has_more),
  };
}
export interface RunRelease { released: boolean; reason: string; run: TaskRun }
/**
 * Asks the host to release an attempt that holds its checkout. The host
 * releases only on proof that the owner and agent process are gone; otherwise
 * `released` is false and `reason` says what it found ("still running as pid
 * N", "could not check …").
 */
export async function releaseTaskRun(id: string): Promise<RunRelease> {
  const raw = object(await request("runs.release", { id }));
  if (raw.ok !== true || typeof raw.released !== "boolean") return invalid();
  const run = taskRun(raw.item);
  if (run.id !== id || (raw.released && (run.state !== "exited" || !run.outcome_uncertain))) return invalid();
  return { released: raw.released, reason: text(raw.reason), run };
}
export const RESUMABLE_PROVIDERS = ["claude", "agy", "codex"] as const;
export type ResumableProvider = (typeof RESUMABLE_PROVIDERS)[number];
export type RunConversation =
  | { resumable: true; provider?: ResumableProvider; sessionId: string; cwd: string; mode: PermissionMode; reason: string }
  | { resumable: false; reason: string };
/**
 * Whether an ended attempt's Claude Code or Antigravity conversation can be
 * resumed. The host answers from the transcript saved on disk, so `resumable`
 * is evidence, not an inference from the attempt's id; `reason` says what it
 * found either way, including "could not check".
 */
export async function findConversation(id: string): Promise<RunConversation> {
  const raw = object(await request("runs.conversation", { id }));
  if (raw.ok !== true || typeof raw.resumable !== "boolean") return invalid();
  if (!raw.resumable) return { resumable: false, reason: text(raw.reason) };
  const mode = PERMISSION_MODES.find((mode) => mode === raw.permission_mode) ?? invalid();
  const provider = raw.provider === undefined ? undefined : (RESUMABLE_PROVIDERS.find((p) => p === raw.provider) ?? invalid());
  const sessionId = text(raw.session_id);
  if (!isSessionId(sessionId)) return invalid();
  return { resumable: true, ...(provider ? { provider } : {}), sessionId, cwd: text(raw.cwd), mode, reason: text(raw.reason) };
}
/** Immutably binds a dynamically discovered provider conversation id (`agy`) to an owned `external_terminal` run. */
export async function bindTerminalRunThread(id: string, sessionId: string, providerThreadId: string): Promise<void> {
  if (!isSessionId(providerThreadId)) return;
  await request("runs.bind_terminal_thread", { id, session_id: sessionId, provider_thread_id: providerThreadId.toLowerCase() });
}
/** The ways a message to an attempt's agent can go. `unavailable` is a route with a reason, not an error. */
export const SEND_ROUTES = ["mailbox", "resume", "managed", "unavailable"] as const;
export type SendRoute = (typeof SEND_ROUTES)[number];
/**
 * What a send would do, from the host (`runs.send_to_agent` without `confirm`). Nothing was sent. `reason` is
 * always present and says why this route, or why none: it is shown as it is.
 */
export interface AgentSendPreview {
  route: SendRoute; reason: string;
  /** Mailbox: whether a hook is waiting on the session right now. */
  listening?: boolean;
  /** Managed: Manvi's reading of the run, `parked` (between turns) or `running`. */
  managedState?: "parked" | "running";
  /** Resume: saved conversation provider (`"claude"` | `"agy"`), when reported by the host. */
  resumeProvider?: ResumableProvider;
}
/**
 * What a confirmed send did. `sent` is a tri-state. `true` is a message that left GitPulse: `queued` is in the
 * session's mailbox, `picked_up` is taken by its hook (not read), `delivered` is written to a managed run's
 * provider. `false` is a managed send known to have written nothing: `refused` with a code Manvi documents as
 * writing nothing, or `unsupported`. `null` is unknown: `pending` (Manvi had not learned the outcome; asking again
 * with the same request id reports it and never sends twice), `unresolved` (Manvi cannot tell it from a lost one and
 * will not resend), or `unconfirmed` (an answer this build cannot read). Unknown is never shown as "nothing was
 * sent". `resume` is not sent by the host at all: `action: "open_resume"` tells the renderer to open the
 * conversation with the text as its first prompt.
 */
export interface AgentSendResult extends AgentSendPreview {
  sent: boolean | null;
  status?: "queued" | "picked_up" | "delivered" | "unsupported" | "refused" | "pending" | "unresolved" | "unconfirmed";
  action?: "open_resume";
  retryable?: boolean;
  code?: string;
  expiresAtMs?: number;
  duplicate?: boolean;
}
const SEND_STATUSES = ["queued", "picked_up", "delivered", "unsupported", "refused", "pending", "unresolved", "unconfirmed"] as const;
const UNKNOWN_OUTCOMES: readonly string[] = ["pending", "unresolved", "unconfirmed"];
function sendPreview(raw: Record<string, unknown>): AgentSendPreview {
  const route = SEND_ROUTES.find((route) => route === raw.route);
  const reason = text(raw.reason);
  if (raw.ok !== true || !route || !reason.trim()) return invalid();
  const managed = raw.managed_state === undefined ? undefined : (raw.managed_state === "parked" || raw.managed_state === "running" ? raw.managed_state : invalid());
  const resumeProvider = raw.provider === undefined ? undefined : (RESUMABLE_PROVIDERS.find((p) => p === raw.provider) ?? invalid());
  return { route, reason, ...(raw.listening === undefined ? {} : { listening: boolean(raw.listening) }), ...(managed ? { managedState: managed } : {}), ...(resumeProvider ? { resumeProvider } : {}) };
}
/** Asks which way `text` would go to the agent behind an attempt, and sends nothing. */
export async function previewAgentMessage(runId: string, message: string, requestId: string): Promise<AgentSendPreview> {
  return sendPreview(object(await request("runs.send_to_agent", { id: runId, text: message, request_id: requestId, confirm: false })));
}
/** Sends `message` to the agent behind an attempt, but only along `route`: the one the person was shown. */
export async function sendAgentMessage(runId: string, message: string, requestId: string, route: Exclude<SendRoute, "unavailable">): Promise<AgentSendResult> {
  const raw = object(await request("runs.send_to_agent", { id: runId, text: message, request_id: requestId, confirm: true, expect_route: route }));
  const shown = sendPreview(raw);
  const status = raw.status === undefined ? undefined : (SEND_STATUSES.find((status) => status === raw.status) ?? invalid());
  const sent = raw.sent === null ? null : boolean(raw.sent);
  if (shown.route !== route || (sent && !status && route !== "resume")) return invalid();
  // Unknown is a claim about the delivery: it needs a status that says which kind of unknown, and no other
  // status may carry it, so a send of unknown outcome cannot be read as a plain "not sent".
  if ((sent === null) !== (status !== undefined && UNKNOWN_OUTCOMES.includes(status))) return invalid();
  return {
    ...shown, sent,
    ...(status ? { status } : {}),
    ...(raw.action === "open_resume" ? { action: "open_resume" as const } : {}),
    ...(raw.retryable === undefined ? {} : { retryable: boolean(raw.retryable) }),
    ...(raw.code === undefined ? {} : { code: text(raw.code) }),
    ...(raw.expires_at_ms === undefined ? {} : { expiresAtMs: integer(raw.expires_at_ms) }),
    ...(raw.duplicate === undefined ? {} : { duplicate: boolean(raw.duplicate) }),
  };
}
export async function cancelTaskRun(run: TaskRun): Promise<TaskRun> {
  const saved = record(await request("runs.cancel", { id: run.id, expected_revision: run.revision, request_id: newID() }), taskRun);
  return saved.id === run.id && saved.task_id === run.task_id && saved.state === "cancelled" ? saved : invalid();
}
function record<T>(response: unknown, decode: (value: unknown) => T): T { const raw = object(response); if (raw.ok !== true) return invalid(); return decode(raw.item); }
export async function registerRepository(path: string): Promise<Repository> {
  const raw = object(decodeJSON(await invoke<unknown>("cmd_workbench_register_repository", { repoPath: path, id: newID(), requestId: newID() })));
  return repository(raw.repository);
}
/**
 * Point a registered repository at the checkout it now lives in.
 *
 * The host resolves `path` to its git identity and the store keeps the
 * repository's id, so the tasks linked to it — and their history — stay put.
 * One `request_id` per attempt: the caller passes the same one to retry an
 * uncertain reply, so a lost answer cannot become a second relink.
 */
export async function relinkRepository(repo: Repository, path: string, requestId: string): Promise<Repository> {
  const raw = object(decodeJSON(await invoke<unknown>("cmd_workbench_relink_repository", { repositoryId: repo.id, expectedRevision: repo.revision, repoPath: path, requestId })));
  const saved = repository(raw.repository);
  return saved.id === repo.id && saved.revision === repo.revision + 1 ? saved : invalid();
}
/** Rows per `repositories.list` / `workspaces.list` page: the store's maximum. */
export const NAVIGATOR_PAGE_SIZE = 200;
export async function listRepositories(cursor?: string): Promise<Page<Repository>> { return page(await request("repositories.list", { limit: NAVIGATOR_PAGE_SIZE, ...(cursor ? { cursor } : {}) }), repository); }
export async function listWorkspaces(cursor?: string): Promise<Page<WorkspaceCard>> { return page(await request("workspaces.list", { limit: NAVIGATOR_PAGE_SIZE, include_archived: true, ...(cursor ? { cursor } : {}) }), workspaceCard); }
export async function getWorkspace(id: string): Promise<Workspace> { return record(await request("workspaces.get", { id }), workspace); }
export async function getTask(id: string): Promise<Task> { return record(await request("items.get", { id }), task); }
export async function getTaskBrief(id: string, expectedRevision: number): Promise<TaskBrief> {
  const brief = record(await request("items.brief.get", { id, expected_revision: expectedRevision }), taskBrief);
  if (brief.id !== id || brief.revision !== expectedRevision) return invalid();
  return brief;
}
export async function getEnhancement(id: string): Promise<Enhancement> { return record(await request("enhancements.get", { id }), enhancement); }
/** The stored refinement a Manvi refine reply named (`enhancement_id`): its revision is what accepting it is conditional on. */
export async function getRefinement(id: string): Promise<StoredRefinement> { return record(await request("enhancements.get", { id }), storedRefinement); }
/** A page of summaries with refinement proposals left out: those are reviewed in the refine panel, not as text suggestions. */
function textPage(value: unknown): Page<EnhancementSummary> {
  const rows = page(value, (raw) => enhancementKind(raw) === "text" ? enhancementSummary(raw) : null);
  return { ...rows, items: rows.items.filter((row): row is EnhancementSummary => row !== null) };
}
export async function listEnhancements(taskID: string, cursor?: string): Promise<Page<EnhancementSummary>> {
  return textPage(await request("enhancements.list", { task_id: taskID, newest: true, limit: 30, ...(cursor ? { cursor } : {}) }));
}
/** States in which a proposal still has a worker on it. */
export const LIVE_ENHANCEMENT_STATES = ["pending", "running", "cancel_requested"] as const satisfies readonly EnhancementState[];
/** Live, or waiting for the reader to accept or dismiss it. */
export const ACTIVE_ENHANCEMENT_STATES = [...LIVE_ENHANCEMENT_STATES, "ready"] as const satisfies readonly EnhancementState[];
/**
 * The task's newest proposal in one of `states`, wherever it sits in the
 * history, or null when it has none.
 *
 * One filtered read rather than a walk of the pages: the history is listed
 * thirty at a time, so the newest *live* attempt can be on a page nobody has
 * loaded, and a check that looked only at the first page let a second
 * generation start beside it.
 */
export async function latestEnhancement(taskID: string, states: readonly EnhancementState[]): Promise<EnhancementSummary | null> {
  const result = textPage(await request("enhancements.list", { task_id: taskID, newest: true, limit: 30, states: [...states] }));
  return result.items[0] ?? null;
}
export async function changeEnhancement(method: EnhancementMutation, input: Record<string, unknown>): Promise<Enhancement> {
  return record(await request(method, input), enhancement);
}
/**
 * Publishes a result for a proposal this host generated itself.
 *
 * `enhancements.generate` hands a pending proposal to the Manvi sidecar, which
 * later completes it. When GitPulse runs the model — Apple Intelligence is the
 * only such engine today — nothing else will, so the host completes the
 * proposal directly. Same store, same state machine, same accept/undo history;
 * only the author of the text is different.
 *
 * Exactly one of a proposal or a `failure` may be sent: the store refuses a
 * completion that carries both, which is what keeps a failed generation from
 * quietly publishing half a suggestion.
 */
export async function completeEnhancement(input: {
  id: string;
  request_id: string;
  expected_revision: number;
  title?: string;
  description?: string;
  rationale?: string;
  failure?: string;
}): Promise<Enhancement> {
  return record(await request("enhancements.complete", input), enhancement);
}
export async function enhancementConfiguration(selection?: ModelSelection | null): Promise<EnhancementConfiguration> {
  const raw = object(await request("enhancements.configuration", selectionWire(selection)));
  if (raw.ok !== true) return invalid();
  const providers = strings(raw.providers), provider = text(raw.provider), model = text(raw.model);
  if (!providers.length || providers.length > 64 || new Set(providers).size !== providers.length || !providers.includes(provider) || model.length > 512) return invalid();
  const model_source = text(raw.model_source);
  if (model_source.length > 64) return invalid();
  return { provider, model, model_source, providers };
}
export function scopeParams(scope: Scope): Record<string, string> { return scope.kind === "global" ? {} : scope.kind === "workspace" ? { workspace_id: scope.id } : { repository_id: scope.id }; }
/** How many tasks one column page holds. */
export const TASK_PAGE_SIZE = 30;
/**
 * Which side of the board a list reads, and in what order.
 *
 * `archived` omitted reads both sides; the board names `false` and the archive
 * `true`. `deleted` reads soft-deleted tasks instead of live ones. Each order
 * has its own cursor, so a cursor is only ever passed back with the filter it
 * was issued under.
 */
export interface TaskListFilter {
  archived?: boolean;
  deleted?: boolean;
  order?: "board" | "completed" | "updated";
}
export async function listTasks(
  scope: Scope,
  status?: TaskStatus | null,
  query = "",
  cursor?: string,
  limit = TASK_PAGE_SIZE,
  filter: TaskListFilter = {},
  options?: IpcOptions,
): Promise<Page<TaskCard>> {
  const effectiveOptions: IpcOptions = { deadlineMs: WORKBENCH_REQUEST_TIMEOUT_MS, ...options };
  const result = page(
    await request("items.list", {
      ...scopeParams(scope),
      ...(status ? { status } : {}),
      ...(filter.archived === undefined ? {} : { archived: filter.archived }),
      ...(filter.deleted ? { deleted: true } : {}),
      ...(filter.order && filter.order !== "board" ? { order: filter.order } : {}),
      query,
      limit,
      ...(cursor ? { cursor } : {}),
    }, effectiveOptions),
    taskCard,
  );
  // A store that ignored the filter would hand the board archived cards as
  // live ones; refuse the page rather than draw them in the wrong place.
  if (filter.archived !== undefined && result.items.some((card) => card.archived !== filter.archived)) return invalid();
  return result;
}
/** What a task that has never been saved starts with in the schema 11 fields. */
export function freshTaskFields(): Pick<TaskDraft, "archived" | "checklist" | "links"> {
  return { archived: false, checklist: [], links: [] };
}
export function taskDraft(full: Task): TaskDraft {
  const { id: _id, revision: _revision, updated_at: _updated, completed_at: _completed, parent_item_id: _parent, children: _children, ...draft } = full;
  return draft;
}
/** One merged source, as the merge reports it. */
export interface MergeSource { item_id: string; title: string; outcome: "merged" | "already_merged" | "not_merged"; detail: string | null }
/** What a board merge did: the target as it is now, and each source's outcome. */
export interface MergeResult { ok: boolean; outcome: "merged" | "partial" | "unchanged"; item_id: string; sources: MergeSource[]; next_step: string | null }
/**
 * Fold `sources` into `into` and delete them: the merge `gitpulse_merge_tasks`
 * runs, through the host's `items.merge`. Every card carries the revision the
 * board drew it at, so one changed since is refused rather than merged as it
 * no longer looks. A partial merge is a result, not an error: it says which
 * sources are still on the board and why.
 */
export async function mergeTasks(repositoryId: string, into: TaskCard, sources: readonly TaskCard[], reason: string): Promise<MergeResult> {
  const raw = object(await request("items.merge", {
    repository_id: repositoryId,
    into: { id: into.id, expected_revision: into.revision },
    sources: sources.map((card) => ({ id: card.id, expected_revision: card.revision })),
    reason,
  }));
  const outcome = raw.outcome === "merged" || raw.outcome === "partial" || raw.outcome === "unchanged" ? raw.outcome : invalid();
  if (!Array.isArray(raw.sources) || raw.sources.length !== sources.length) return invalid();
  const rows = raw.sources.map((value): MergeSource => {
    const row = object(value);
    const state = row.outcome === "merged" || row.outcome === "already_merged" || row.outcome === "not_merged" ? row.outcome : invalid();
    return { item_id: text(row.item_id), title: typeof row.title === "string" ? row.title : "", outcome: state, detail: row.detail === null || row.detail === undefined ? null : text(row.detail) };
  });
  return { ok: boolean(raw.ok), outcome, item_id: text(raw.item_id), sources: rows, next_step: nullableText(raw.next_step ?? null) };
}
/**
 * Bring a deleted task back, at the revision its deletion produced.
 *
 * The same id, its history and its fields return; the board does not create
 * a copy. One `request_id` per attempt, kept for a retry of an uncertain reply.
 */
export async function restoreDeletedTask(id: string, expectedRevision: number, requestId: string): Promise<Task> {
  const saved = record(await request("items.restore", { id, expected_revision: expectedRevision, request_id: requestId }), task);
  return saved.id === id && saved.revision === expectedRevision + 1 ? saved : invalid();
}
export function workspaceDraft(full: Workspace): WorkspaceDraft { const { id: _id, revision: _revision, updated_at: _updated, ...draft } = full; return draft; }
// Keep the same mutation object for an uncertain retry; never regenerate its ID.
export function taskWrite(id: string, revision: number, draft: TaskDraft): Record<string, unknown> {
  const body: Record<string, unknown> = { ...draft, id, expected_revision: revision, request_id: newID() };
  // Null date is a read representation; omission clears it on a replacement.
  if (draft.due_at === null) delete body.due_at;
  for (const key of ["source_tracker", "external_key", "external_id", "external_url"] as const) {
    if (body[key] === null || body[key] === undefined) delete body[key];
  }
  return body;
}
export async function putTask(input: Record<string, unknown>): Promise<Task> {
  const receipt = object(await request("items.put", input));
  const saved = record(receipt, task);
  if (receipt.automatic_enhancement_queued === true) void wakeAutomatic();
  return saved;
}
export async function putWorkspace(input: Record<string, unknown>): Promise<Workspace> { return record(await request("workspaces.put", input), workspace); }

function mutationOk(response: unknown): void {
  if (object(response).ok !== true) return invalid();
}

/** Both task action callers share the same deletion receipt validation. */
export function deleteTask(input: Record<string, unknown>): Promise<void>;
export function deleteTask(id: string, expectedRevision: number, requestId: string): Promise<void>;
export async function deleteTask(inputOrId: Record<string, unknown> | string, expectedRevision?: number, requestId?: string): Promise<void> {
  const input = typeof inputOrId === "string"
    ? { id: inputOrId, expected_revision: expectedRevision, request_id: requestId }
    : inputOrId;
  const receipt = object(await request("items.delete", input));
  const saved = object(receipt.item);
  if (receipt.ok !== true || saved.deleted !== true || saved.id !== input.id ||
      typeof input.expected_revision !== "number" || saved.revision !== input.expected_revision + 1) return invalid();
}

export async function deleteWorkspace(id: string, expectedRevision: number, requestId: string): Promise<void> {
  mutationOk(await request("workspaces.delete", { id, expected_revision: expectedRevision, request_id: requestId }));
}

export function automationSettings(value: unknown): AutomationSettings {
  const raw = object(value), base = version(raw), provider = nullableText(raw.provider), model = nullableText(raw.model);
  if (base.id !== "profile" || (provider === null) !== (model === null) ||
      (provider !== null && (!provider.trim() || provider.length > 128)) ||
      (model !== null && (!model.trim() || model.length > 512))) return invalid();
  return { ...base, enabled: boolean(raw.enabled), provider, model };
}
export function automaticStatus(value: unknown): AutomaticStatus {
  const raw = object(value), state = AUTOMATIC_STATES.find((state) => state === raw.state);
  const taskID = text(raw.task_id), proposalID = text(raw.proposal_id), reason = text(raw.reason);
  if (raw.ok !== true || !state || reason.length > 4096 || [taskID, proposalID].some((id) => id !== "" && !/^[A-Za-z0-9_-]{1,128}$/.test(id))) return invalid();
  return { state, reason, task_id: taskID, proposal_id: proposalID, next_check_at: integer(raw.next_check_at) };
}
export async function getAutomation(): Promise<AutomationSettings> { return record(await request("automation.get", { id: "profile" }), automationSettings); }
export async function putAutomation(input: Record<string, unknown>): Promise<AutomationSettings> {
  const saved = record(await request("automation.put", input), automationSettings);
  void wakeAutomatic();
  return saved;
}
export async function automaticQueueCount(): Promise<number> {
  return page(await request("automation.list", { limit: 1 }), (value) => {
    const raw = object(value);
    if (!/^[A-Za-z0-9_-]{1,128}$/.test(text(raw.id)) || !integer(raw.revision)) return invalid();
    return { id: text(raw.id), not_before_ms: integer(raw.not_before_ms) };
  }).total;
}
export type AutomaticUpdate = { status: AutomaticStatus | null; error: string };
/**
 * Whether two published updates say the same thing to a reader: the state,
 * which task and proposal it is on, and the error. The status poll republishes
 * every 2 s while enhancement is busy; a countdown or a reworded reason is not
 * a change a list of attention should be re-read for.
 */
export function sameAutomaticUpdate(a: AutomaticUpdate, b: AutomaticUpdate): boolean {
  return a.error === b.error && a.status?.state === b.status?.state && a.status?.task_id === b.status?.task_id && a.status?.proposal_id === b.status?.proposal_id;
}
let automaticUpdate: AutomaticUpdate = { status: null, error: "" };
const automaticListeners = new Set<(value: AutomaticUpdate) => void>();
const AUTOMATIC_REFRESH_MS = 2_000;
let automaticWatchers = 0, automaticTimer: ReturnType<typeof setTimeout> | null = null;
let unbindAutomaticForeground: (() => void) | null = null;
function automaticBusy(): boolean {
  return Boolean(automaticUpdate.status && ["checking", "waiting", "generating", "stopping"].includes(automaticUpdate.status.state));
}
function clearAutomaticTimer(): void {
  if (automaticTimer !== null) { clearTimeout(automaticTimer); automaticTimer = null; }
}
function unbindAutomaticVisibility(): void {
  unbindAutomaticForeground?.();
  unbindAutomaticForeground = null;
}
function bindAutomaticVisibility(): void {
  if (unbindAutomaticForeground !== null || typeof document === "undefined") return;
  unbindAutomaticForeground = bindForegroundChanges(
    document,
    typeof window === "undefined" ? null : window,
    onAutomaticVisibility,
  );
}
function onAutomaticVisibility(): void { scheduleAutomaticRefresh(); }
function scheduleAutomaticRefresh() {
  const wanted = automaticWatchers > 0 && automaticBusy();
  if (!wanted) { clearAutomaticTimer(); unbindAutomaticVisibility(); return; }
  bindAutomaticVisibility();
  // A background window drops the timer. Focus or visibility arms it again;
  // leaving the interval in place would wake a coordinator nobody is watching.
  if (readBackgroundDocument()) { clearAutomaticTimer(); return; }
  if (automaticTimer !== null) return;
  const decision = decideCadence({ baseMs: AUTOMATIC_REFRESH_MS, lagMs: readEventLoopDelay(), paused: false });
  if (!decision.run) return;
  automaticTimer = setTimeout(() => {
    automaticTimer = null;
    void refreshAutomatic().finally(() => scheduleAutomaticRefresh());
  }, decision.delayMs);
}
// Visible boards share one status timer. Idle, paused and hidden boards use none.
export function watchAutomatic(): () => void {
  automaticWatchers++; scheduleAutomaticRefresh();
  let stopped = false;
  return () => { if (!stopped) { stopped = true; automaticWatchers--; scheduleAutomaticRefresh(); } };
}
export const automaticUpdates = { subscribe(listener: (value: AutomaticUpdate) => void) {
  automaticListeners.add(listener); listener(automaticUpdate);
  return () => { automaticListeners.delete(listener); };
} };
function publishAutomatic(value: AutomaticUpdate) {
  automaticUpdate = value;
  scheduleAutomaticRefresh();
  for (const listener of automaticListeners) listener(value);
}
let wakePending: Promise<void> | null = null, wakeAgain = false;
let automaticEpoch = 0;
// This is a delivery hint, not a second scheduler. Manvi owns debounce, claims,
// quotas and recovery. A failed wake never rejects an already committed save.
export function wakeAutomatic(selection?: ModelSelection | null): Promise<void> {
  automaticEpoch++;
  wakeAgain = true;
  if (wakePending) return wakePending;
  const wire = selectionWire(selection);
  wakePending = (async () => {
    do {
      wakeAgain = false;
      try { publishAutomatic({ status: automaticStatus(await request("enhancements.wake", wire)), error: "" }); }
      catch (error) { publishAutomatic({ status: null, error: explainError(error) }); }
    } while (wakeAgain);
  })().finally(() => { wakePending = null; if (wakeAgain) void wakeAutomatic(selection); });
  return wakePending;
}
let statusPending: Promise<void> | null = null;
export function refreshAutomatic(selection?: ModelSelection | null): Promise<void> {
  if (statusPending) return statusPending;
  const epoch = automaticEpoch;
  const wire = selectionWire(selection);
  statusPending = (async () => {
    try { const status = automaticStatus(await request("enhancements.worker", wire)); if (epoch === automaticEpoch) publishAutomatic({ status, error: "" }); }
    catch (error) { if (epoch === automaticEpoch) publishAutomatic({ status: null, error: explainError(error) }); }
  })().finally(() => { statusPending = null; });
  return statusPending;
}
function briefReference(value: unknown): BriefReference {
  const raw = object(value), name = text(raw.name);
  if (!name.trim() || name.includes("\0") || new TextEncoder().encode(name).length > 300) return invalid();
  return { ...version(raw), name };
}
export function taskBrief(value: unknown): TaskBrief {
  const raw = object(value), saved = version(raw), full = task(raw.task), markdown = text(raw.markdown);
  if (raw.format_version !== 1 || saved.id !== full.id || saved.revision !== full.revision || saved.updated_at !== full.updated_at ||
      !Array.isArray(raw.repositories) || raw.repositories.length !== full.repository_ids.length ||
      !markdown.trim() || markdown.includes("\0") || new TextEncoder().encode(markdown).length > 2 * 1024 * 1024) return invalid();
  const repositories = raw.repositories.map(briefReference);
  if (repositories.some((repo, index) => repo.id !== full.repository_ids[index])) return invalid();
  const workspace = raw.workspace === null ? null : briefReference(raw.workspace);
  if ((workspace?.id ?? null) !== full.home_workspace_id) return invalid();
  return { ...saved, format_version: 1, task: full, repositories, workspace, markdown };
}

/** Manvi's `work.tasks.suggest`: which open tasks to start next, ranked, with the reason for each. */
export interface TaskSuggestionSignal { name: string; points: number; detail: string }
export interface TaskSuggestion { rank: number; id: string; title: string; status: TaskStatus; priority: number; score: number; reason: string; signals: TaskSuggestionSignal[] }
export interface TaskSuggestions {
  generated_at: number;
  suggestions: TaskSuggestion[];
  blocked: { id: string; title: string; blocked_by: string[] }[];
  /**
   * `blocked` is tasks an open task is known to block. `unread` is tasks left out because their links were
   * never read; Manvi builds before the unread count existed fold them into `blocked`, so it is 0 there.
   */
  excluded: { in_progress: number; review: number; duplicate: number; blocked: number; unread: number; filtered: number };
  /**
   * False when a bound cut the read or any open task's links were not read: the list is then a ranking of
   * what was read. `unhydrated` counts open tasks, in any column, whose links were not read.
   */
  board: { scanned: number; complete: boolean; unhydrated: number };
  verification: { checked: number; unchecked: number; failed: number };
  candidates: number;
}
export interface SuggestParams { limit?: number; max_priority?: number; repository_id?: string }
export const MAX_SUGGESTIONS = 20;
function suggestion(value: unknown): TaskSuggestion {
  const raw = object(value);
  const priority = integer(raw.priority), status = asTaskStatus(text(raw.status));
  // Manvi builds before the fix sent `null` for a task that earned no points; that is no signals, not a bad answer.
  const signals = raw.signals === null ? [] : raw.signals;
  if (priority > 3 || !status || !Array.isArray(signals) || signals.length > 32) return invalid();
  return {
    rank: integer(raw.rank), id: text(raw.id), title: text(raw.title), status, priority, score: Number.isFinite(raw.score) ? (raw.score as number) : invalid(),
    reason: text(raw.reason),
    signals: signals.map((entry) => { const signal = object(entry); return { name: text(signal.name), points: Number.isFinite(signal.points) ? (signal.points as number) : invalid(), detail: text(signal.detail) }; }),
  };
}
export async function suggestTasks(params: SuggestParams = {}): Promise<TaskSuggestions> {
  return taskSuggestions(await request("tasks.suggest", { ...params }));
}
/** The decoder `suggestTasks` applies: a reply that is not exactly this shape is a protocol error, never a partial list. */
export function taskSuggestions(value: unknown): TaskSuggestions {
  const raw = object(value);
  if (raw.ok !== true || !Array.isArray(raw.suggestions) || raw.suggestions.length > MAX_SUGGESTIONS || !Array.isArray(raw.blocked) || raw.blocked.length > 100) return invalid();
  const excluded = object(raw.excluded), board = object(raw.board), verification = object(raw.verification);
  return {
    generated_at: integer(raw.generated_at),
    suggestions: raw.suggestions.map(suggestion),
    blocked: raw.blocked.map((entry) => { const item = object(entry); return { id: text(item.id), title: text(item.title), blocked_by: strings(item.blocked_by) }; }),
    excluded: { in_progress: integer(excluded.in_progress), review: integer(excluded.review), duplicate: integer(excluded.duplicate), blocked: integer(excluded.blocked), unread: excluded.unread === undefined ? 0 : integer(excluded.unread), filtered: integer(excluded.filtered) },
    board: { scanned: integer(board.scanned), complete: boolean(board.complete), unhydrated: integer(board.unhydrated) },
    verification: { checked: integer(verification.checked), unchecked: integer(verification.unchecked), failed: integer(verification.failed) },
    candidates: integer(raw.candidates),
  };
}

/** How many proposed rows one answer may carry. A larger reply is a protocol error, not a partial board. */
const MAX_ORGANIZE_ROWS = 10_000;

/** One priority Manvi would change. Nothing has been written. */
export interface TaskOrganizeChange {
  id: string;
  title: string;
  status: TaskStatus;
  revision: number;
  from: number;
  to: number;
  rule: string;
  reason: string;
}
/** One open column in proposed order: target priority, then due date, then id. */
export interface TaskOrganizeOrder { status: TaskStatus; ids: string[] }
/** Open tasks joined by duplicate_of. Keep is the one the duplicate rule says stays. Members includes keep. */
export interface TaskOrganizeGroup { kind: string; keep: string; members: string[] }
/**
 * How much of the board the proposal saw. `unread` is rows not fetched, from
 * `items.list` total, and it is not filtered by repository. `complete` is
 * false when a bound cut the read.
 */
export interface TaskOrganizeCoverage {
  read: number;
  unread: number;
  unhydrated: number;
  unrevisioned: number;
  complete: boolean;
  note: string;
}
/**
 * Manvi's `work.tasks.organize`: a reviewable priority proposal. `method` is
 * `deterministic`. Column order uses the proposed priority, then due date.
 * `differs` names what Suggest next also weighs.
 */
export interface TaskOrganization {
  generated_at: number;
  method: "deterministic";
  changes: TaskOrganizeChange[];
  order: TaskOrganizeOrder[];
  groups: TaskOrganizeGroup[];
  coverage: TaskOrganizeCoverage;
  order_note: string;
  differs: string[];
}
export interface OrganizeParams { repository_id?: string }
function organizeChange(value: unknown): TaskOrganizeChange {
  const raw = object(value);
  const from = integer(raw.from), to = integer(raw.to), revision = integer(raw.revision), status = asTaskStatus(text(raw.status));
  if (from > 3 || to > 3 || revision <= 0 || !status) return invalid();
  return { id: text(raw.id), title: text(raw.title), status, revision, from, to, rule: text(raw.rule), reason: text(raw.reason) };
}
function organizeOrder(value: unknown): TaskOrganizeOrder {
  const raw = object(value), status = asTaskStatus(text(raw.status));
  if (!status) return invalid();
  return { status, ids: strings(raw.ids) };
}
/** The decoder `organizeTasks` applies. A reply that is not this shape is a protocol error. */
export function taskOrganization(value: unknown): TaskOrganization {
  const raw = object(value);
  if (raw.ok !== true || raw.method !== "deterministic" || !Array.isArray(raw.changes) || raw.changes.length > MAX_ORGANIZE_ROWS || !Array.isArray(raw.order) || raw.order.length > 32 || !Array.isArray(raw.groups) || raw.groups.length > MAX_ORGANIZE_ROWS || !Array.isArray(raw.differs) || raw.differs.length > 16) return invalid();
  const coverage = object(raw.coverage);
  const note = coverage.note === undefined ? "" : text(coverage.note);
  return {
    generated_at: integer(raw.generated_at),
    method: "deterministic",
    changes: raw.changes.map(organizeChange),
    order: raw.order.map(organizeOrder),
    groups: raw.groups.map((entry) => {
      const group = object(entry);
      return { kind: text(group.kind), keep: text(group.keep), members: strings(group.members) };
    }),
    coverage: {
      read: integer(coverage.read), unread: integer(coverage.unread), unhydrated: integer(coverage.unhydrated),
      unrevisioned: integer(coverage.unrevisioned), complete: boolean(coverage.complete), note,
    },
    order_note: text(raw.order_note),
    differs: raw.differs.map(text),
  };
}
export async function organizeTasks(params: OrganizeParams = {}): Promise<TaskOrganization> {
  return taskOrganization(await request("tasks.organize", { ...params }));
}

export const ROUTINE_TRIGGER_KINDS = ["schedule", "github_pr", "github_ci_failure"] as const;
export type RoutineTriggerKind = (typeof ROUTINE_TRIGGER_KINDS)[number];
export const SCHEDULE_PRESETS = ["hourly", "daily", "weekdays", "weekly", "custom"] as const;
export type SchedulePreset = (typeof SCHEDULE_PRESETS)[number];
export const ROUTINE_RUN_STATUSES = ["queued", "running", "completed", "failed", "skipped"] as const;
export type RoutineRunStatus = (typeof ROUTINE_RUN_STATUSES)[number];

/** Recurring workbench routine definition persisted in `work_routines` (schema 18). */
export interface Routine extends RecordVersion {
  name: string;
  repository_id: string;
  repo_path: string;
  prompt: string;
  provider: ManagedProvider;
  permission_mode: Exclude<PermissionMode, "bypass">;
  trigger_kind: RoutineTriggerKind;
  schedule_preset: SchedulePreset | null;
  cron_expr: string | null;
  github_base_branch: string | null;
  github_author: string | null;
  github_labels: string[];
  catch_up: boolean;
  enabled: boolean;
  next_run_at: number | null;
  last_run_at: number | null;
  last_status: string | null;
  last_reason: string | null;
  created_at: number;
}

/** Input payload for creating or updating a routine via `routines.put`. */
export interface RoutineWrite {
  id: string;
  request_id: string;
  expected_revision: number;
  name: string;
  repository_id: string;
  repo_path: string;
  prompt: string;
  provider: ManagedProvider;
  permission_mode: Exclude<PermissionMode, "bypass">;
  trigger_kind: RoutineTriggerKind;
  schedule_preset?: SchedulePreset | null;
  cron_expr?: string | null;
  github_base_branch?: string | null;
  github_author?: string | null;
  github_labels?: string[];
  catch_up: boolean;
  enabled: boolean;
}

/** Durable routine execution history row persisted in `work_routine_runs` (schema 18). */
export interface RoutineRun extends RecordVersion {
  routine_id: string;
  repository_id: string;
  task_id: string | null;
  run_id: string | null;
  event_key: string | null;
  trigger_source: "schedule" | "github_pr" | "github_ci_failure" | "manual";
  event_id: string | null;
  status: RoutineRunStatus;
  reason: string;
  scheduled_for: number | null;
  skipped_intervals: number;
  started_at: number;
  finished_at: number | null;
}

/** Live host trust and RateGovernor status for a routine (`routines.status`). */
export interface RoutineRuntimeStatus {
  id: string;
  trusted: boolean;
  trust_reason: string;
  provider_backoff_ms: number;
  provider_in_flight: number;
  provider_cap: number;
}

function nullableInteger(value: unknown): number | null {
  return value === null || value === undefined ? null : integer(value);
}

/** Decodes one `Routine` record from `dc-store`. */
export function decodeRoutine(value: unknown): Routine {
  const raw = object(value);
  const base = version(raw);
  const trigger = ROUTINE_TRIGGER_KINDS.find((k) => k === raw.trigger_kind);
  const provider = asAgentProvider(text(raw.provider));
  const mode = PERMISSION_MODES.find((m) => m === raw.permission_mode && m !== "bypass") as Exclude<PermissionMode, "bypass"> | undefined;
  const presetRaw = nullableText(raw.schedule_preset);
  const preset = presetRaw === null ? null : SCHEDULE_PRESETS.find((p) => p === presetRaw) ?? invalid();
  if (!trigger || !provider || !supportsManaged(provider) || !mode) return invalid();
  return {
    ...base,
    name: text(raw.name),
    repository_id: text(raw.repository_id),
    repo_path: text(raw.repo_path),
    prompt: text(raw.prompt),
    provider,
    permission_mode: mode,
    trigger_kind: trigger,
    schedule_preset: preset,
    cron_expr: nullableText(raw.cron_expr),
    github_base_branch: nullableText(raw.github_base_branch),
    github_author: nullableText(raw.github_author),
    github_labels: strings(raw.github_labels),
    catch_up: boolean(raw.catch_up),
    enabled: boolean(raw.enabled),
    next_run_at: nullableInteger(raw.next_run_at),
    last_run_at: nullableInteger(raw.last_run_at),
    last_status: nullableText(raw.last_status),
    last_reason: nullableText(raw.last_reason),
    created_at: integer(raw.created_at),
  };
}

/** Decodes one `RoutineRun` history record from `dc-store`. */
export function decodeRoutineRun(value: unknown): RoutineRun {
  const raw = object(value);
  const base = version(raw);
  const status = ROUTINE_RUN_STATUSES.find((s) => s === raw.status);
  const source = (["schedule", "github_pr", "github_ci_failure", "manual"] as const).find((s) => s === raw.trigger_source);
  if (!status || !source) return invalid();
  return {
    ...base,
    routine_id: text(raw.routine_id),
    repository_id: text(raw.repository_id),
    task_id: nullableText(raw.task_id),
    run_id: nullableText(raw.run_id),
    event_key: nullableText(raw.event_key),
    trigger_source: source,
    event_id: nullableText(raw.event_id),
    status,
    reason: text(raw.reason),
    scheduled_for: nullableInteger(raw.scheduled_for),
    skipped_intervals: integer(raw.skipped_intervals),
    started_at: integer(raw.started_at),
    finished_at: nullableInteger(raw.finished_at),
  };
}

export async function listRoutines(repositoryId?: string): Promise<Page<Routine>> {
  return page(
    await request("routines.list", { limit: 100, ...(repositoryId ? { repository_id: repositoryId } : {}) }),
    decodeRoutine,
  );
}

export async function putRoutine(input: RoutineWrite): Promise<Routine> {
  return record(await request("routines.put", { ...input }), decodeRoutine);
}

export async function deleteRoutine(id: string, expectedRevision: number): Promise<void> {
  await request("routines.delete", { id, expected_revision: expectedRevision, request_id: newID() });
}

export async function listRoutineRuns(routineId?: string, limit = 25): Promise<Page<RoutineRun>> {
  return page(
    await request("routines.runs.list", { limit, ...(routineId ? { routine_id: routineId } : {}) }),
    decodeRoutineRun,
  );
}

export async function runRoutineNow(id: string): Promise<RoutineRun> {
  return record(await request("routines.run_now", { id }), decodeRoutineRun);
}

export async function getRoutinesStatus(): Promise<RoutineRuntimeStatus[]> {
  const raw = object(await request("routines.status", {}));
  if (raw.ok !== true || !Array.isArray(raw.items)) return invalid();
  return raw.items.map((entry) => {
    const item = object(entry);
    return {
      id: text(item.id),
      trusted: boolean(item.trusted),
      trust_reason: text(item.trust_reason),
      provider_backoff_ms: integer(item.provider_backoff_ms),
      provider_in_flight: integer(item.provider_in_flight),
      provider_cap: integer(item.provider_cap),
    };
  });
}
