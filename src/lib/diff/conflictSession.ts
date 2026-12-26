// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import type { Guarded } from "../stores/harnessStore";
import type { CommitSessionContext } from "../stores/repoStore";
import { recordEditorDrafts } from "../files/editorDraftRegistry";
import { flushOnPageHide } from "../async/deferredWrite";
import type { ConflictDocument, ConflictResolutionChoice } from "./conflict";
import type { PolicyVerdict } from "../stores/harnessStore";
import { isRecord } from "../record";

export interface ConflictFileKey {
  path: string;
  base_oid: string;
  ours_oid: string;
  theirs_oid: string;
  base_mode: string;
  ours_mode: string;
  theirs_mode: string;
}

/**
 * What a proposal holds for one file. Mirrors Rust `ProposedFileState`: only
 * `Resolved` text was both resolved by someone and sent here to be read.
 */
export type ProposedFileState = "Resolved" | "HasMarkers" | "LeftByGit" | "NotShown" | "Absent";

export interface ProposalSessionFile {
  file_path: string;
  key: ConflictFileKey;
  snapshot: ConflictSnapshot;
  proposed_mode: string | null;
  proposed_oid: string | null;
  proposed_text: string | null;
  /** Text that was checked and holds no markers; false for content that could not be checked as text. */
  proposed_marker_free: boolean;
  proposed_state: ProposedFileState;
}

export interface ProposalSessionSnapshot {
  repo_path: string;
  proposal_ref: string;
  target_branch?: string | null;
  proposal_commit_oid: string;
  tip_oid: string;
  source_commit_oid: string;
  resolver: string;
  requested_by: string;
  files: ProposalSessionFile[];
}

export type ProposalResolutionChoiceInput = "AcceptProposal" | { SessionChoice: ConflictFileChoice };

export interface ProposalFileResolutionInput {
  file_path: string;
  revision: string | null;
  choice: ProposalResolutionChoiceInput;
}

export interface BuildProposalTreeInput {
  proposal_ref: string;
  expected_proposal_commit_oid: string | null;
  target_tip_oid: string | null;
  resolutions: ProposalFileResolutionInput[];
}

export interface ResolvedProposalTree {
  proposal_ref: string;
  proposal_commit_oid: string;
  target_tip_oid: string;
  source_commit_oid: string;
  tree_oid: string;
  resolved_files: string[];
  keys: ConflictFileKey[];
}

export interface LandResolvedProposalInput {
  proposal_ref: string;
  target_branch: string;
  expected_proposal_commit_oid: string | null;
  expected_target_tip_oid: string | null;
  tree_oid: string | null;
  resolutions: ProposalFileResolutionInput[];
  resolver: string | null;
  requested_by: string | null;
  commit_message: string | null;
  session?: CommitSessionContext | null;
  resolver_session?: CommitSessionContext | null;
}

export interface ResolvedProposalLandOutcome {
  proposal_ref: string;
  target_branch: string;
  source_commit_oid: string;
  tree_oid: string;
  verified_tree_oid: string;
  landed_oid: string;
  green_ref_advanced: boolean;
  green_ref_note: string | null;
  checkout_advanced: boolean;
  checkout_note: string | null;
  /** Set when the secret scan did not read everything the landing added. */
  scan_note?: string;
  proposal_dropped: boolean;
  proposes: boolean;
}

export interface ProposalSummary {
  ref_name: string;
  branch_hash: string;
  source_commit_oid: string;
  proposal_commit_oid: string;
  tree_oid: string;
  tip_oid: string;
  committer_unix: number;
  resolver: string;
  requested_by: string;
}

export interface ProposalListReport {
  proposals: ProposalSummary[];
  skipped: number;
}

/** Lists all valid parked ODB conflict proposals newest first without diagnostic inventory truncation. */
export async function listConflictProposals(
  repoPath: string,
  branch?: string | null,
): Promise<ProposalListReport> {
  return invoke<ProposalListReport>("cmd_list_conflict_proposals", {
    repoPath,
    branch: branch ?? null,
  });
}

export async function loadConflictProposal(
  repoPath: string,
  proposalRef: string,
): Promise<ProposalSessionSnapshot> {
  return invoke<ProposalSessionSnapshot>("cmd_load_conflict_proposal", { repoPath, proposalRef });
}

export async function buildResolvedProposalTree(
  repoPath: string,
  request: BuildProposalTreeInput,
): Promise<ResolvedProposalTree> {
  return invoke<ResolvedProposalTree>("cmd_build_resolved_proposal_tree", { repoPath, request });
}

/** Verifies a resolved conflict proposal in scratch, evaluates `decide_land`, and lands via CAS. */
export async function landResolvedProposal(
  repoPath: string,
  request: LandResolvedProposalInput,
): Promise<ResolvedProposalLandOutcome> {
  return invoke<ResolvedProposalLandOutcome>("cmd_land_resolved_proposal", { repoPath, request });
}

export type ResolutionTier =
  | "Tier1Imports"
  | "Tier1ManifestJson"
  | "Tier1ManifestToml"
  | "Tier1Lockfile"
  | "Tier2DevMapSymbolDisjoint";

export interface AutoResolveFilePreview {
  file_path: string;
  revision: string;
  resolved: boolean;
  tier: ResolutionTier | null;
  reason: string | null;
  resolved_text: string | null;
}

export interface AutoResolveBatchFileInput {
  file_path: string;
  revision: string;
}

export interface AutoResolveAllRequest {
  apply: boolean;
  expected_revisions: AutoResolveBatchFileInput[];
}

export interface AutoResolveFileOutcome {
  file_path: string;
  revision: string;
  resolved: boolean;
  applied: boolean;
  staged: boolean;
  tier: ResolutionTier | null;
  reason: string | null;
}

export interface AutoResolveAllOutcome {
  apply: boolean;
  total_conflicted: number;
  resolved_count: number;
  applied_count: number;
  unresolved_count: number;
  stopped_on_error: string | null;
  policy: PolicyVerdict | null;
  files: AutoResolveFileOutcome[];
}

export async function autoResolveConflict(
  repoPath: string,
  filePath: string,
): Promise<AutoResolveFilePreview> {
  return invoke<AutoResolveFilePreview>("cmd_auto_resolve_conflict", { repoPath, filePath });
}

export async function autoResolveAllConflicts(
  repoPath: string,
  request: AutoResolveAllRequest,
): Promise<AutoResolveAllOutcome> {
  return invoke<AutoResolveAllOutcome>("cmd_auto_resolve_all_conflicts", { repoPath, request });
}

export interface MergetoolConfig {
  configured: boolean;
  tool: string | null;
}

export type BulkResolveSide = "Ours" | "Theirs";

export interface BulkResolveFileError {
  path: string;
  error: string;
}

export interface BulkResolveConflictsOutcome {
  op_snapshot_ref: string;
  resolved: string[];
  failed: BulkResolveFileError[];
}

export async function getMergetoolConfig(repoPath: string): Promise<MergetoolConfig> {
  return invoke<MergetoolConfig>("cmd_get_mergetool_config", { repoPath });
}

export async function launchMergetool(
  repoPath: string,
  filePath: string,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_launch_mergetool", { repoPath, filePath });
}

export async function bulkResolveConflicts(
  repoPath: string,
  paths: string[],
  side: BulkResolveSide,
): Promise<Guarded<BulkResolveConflictsOutcome>> {
  return invoke<Guarded<BulkResolveConflictsOutcome>>("cmd_bulk_resolve_conflicts", {
    repoPath,
    paths,
    side,
  });
}

export interface ConflictStage {
  stage: number;
  mode: string;
  oid: string;
  size: number;
  text: string | null;
}
export interface ConflictSnapshot {
  file_path: string;
  revision: string;
  operation: string;
  document: ConflictDocument | null;
  stages: ConflictStage[];
  reason: string | null;
  worktree_mode: string;
}
export type WholeFileChoice = "Ours" | "Theirs" | "WorkingTree";
export type ConflictFileChoice =
  | { Chunks: ConflictResolutionChoice[] }
  | { Content: string }
  | WholeFileChoice
  | "StageOnly";
export interface ConflictSaveRequest {
  file_path: string;
  revision: string;
  choice: ConflictFileChoice;
}
export interface ConflictSaveOutcome {
  written: boolean;
  staged: boolean;
  message: string;
  recovery_path: string | null;
  snapshot: ConflictSnapshot | null;
}
export interface ResolutionState {
  choices: ConflictResolutionChoice[];
  custom: Record<string, string>;
  whole: WholeFileChoice | null;
}
export interface RecoveredResolution {
  snapshot: ConflictSnapshot;
  state: ResolutionState;
}
export interface ConflictDraft extends RecoveredResolution {
  repo: string;
  undo: ResolutionState[];
  redo: ResolutionState[];
  recovery: RecoveredResolution[];
  pending: ConflictSnapshot | null;
  group: string | null;
  editedAt: number;
}

const STORAGE_KEY = "gitpulse.conflict-drafts.v1";
const MAX_STORAGE_CHARS = 2 * 1024 * 1024;
const MAX_HISTORY_CHARS = 1024 * 1024;
const MAX_RECORDS = 64;
const MAX_MEMORY_CHARS = 32 * 1024 * 1024;
const keyFor = (repo: string, file: string) => JSON.stringify([repo, file]);
const copy = <T>(value: T): T => structuredClone(value);
export const initialResolution = (snapshot: ConflictSnapshot): ResolutionState => ({
  choices: snapshot.document?.segments.flatMap(segment => segment.Conflict ? [segment.Conflict.resolution] : []) ?? [],
  custom: {}, whole: null,
});
export const hasResolution = (draft: RecoveredResolution): boolean => draft.state.whole !== null || draft.state.choices.some(choice => choice !== "Unresolved") || Object.keys(draft.state.custom).length > 0;
function isChoice(value: unknown): value is ConflictResolutionChoice {
  return typeof value === "string"
    ? ["Unresolved", "AcceptOurs", "AcceptTheirs", "AcceptBothOursFirst", "AcceptBothTheirsFirst"].includes(value)
    : isRecord(value) && typeof value.Custom === "string";
}
function isState(value: unknown): value is ResolutionState {
  if (!isRecord(value) || !Array.isArray(value.choices)) return false;
  const choices = value.choices;
  return choices.length <= 2000 && choices.every(isChoice)
    && choices.every(choice => typeof choice === "string" || choice.Custom.length <= 1024 * 1024)
    && isRecord(value.custom) && Object.keys(value.custom).length <= choices.length
    && Object.entries(value.custom).every(([key, text]) => /^(0|[1-9]\d*)$/.test(key) && Number(key) < choices.length && typeof text === "string" && text.length <= 1024 * 1024)
    && (value.whole === null || ["Ours", "Theirs", "WorkingTree"].includes(String(value.whole)));
}
function isDocument(value: unknown): value is ConflictDocument {
  if (!isRecord(value) || typeof value.file_path !== "string" || !Array.isArray(value.segments) || value.segments.length > 100_000
    || !Number.isInteger(value.total_conflicts) || typeof value.total_conflicts !== "number" || value.total_conflicts > 2000
    || !Number.isInteger(value.marker_size) || typeof value.marker_size !== "number" || value.marker_size < 1 || value.marker_size > 256
    || typeof value.crlf !== "boolean" || typeof value.trailing_newline !== "boolean" || typeof value.final_crlf !== "boolean"
    || !Array.isArray(value.diagnostics) || !value.diagnostics.every(item => typeof item === "string")
    || !Array.isArray(value.normal_crlf_flags) || !value.normal_crlf_flags.every(row => Array.isArray(row) && row.every(item => typeof item === "boolean"))) return false;
  let chunks = 0;
  for (const segment of value.segments) {
    if (!isRecord(segment)) return false;
    if (typeof segment.Normal === "string" && segment.Conflict === undefined) continue;
    const chunk = segment.Conflict;
    if (!isRecord(chunk) || segment.Normal !== undefined || chunk.chunk_index !== chunks++ || !isChoice(chunk.resolution)
      || typeof chunk.ours_content !== "string" || typeof chunk.theirs_content !== "string" || typeof chunk.ours_label !== "string" || typeof chunk.theirs_label !== "string"
      || !(chunk.base_content === null || chunk.base_content === undefined || typeof chunk.base_content === "string")
      || !(chunk.stage_base === null || chunk.stage_base === undefined || typeof chunk.stage_base === "string")
      || !Number.isInteger(chunk.start_line) || !Number.isInteger(chunk.end_line) || typeof chunk.local_crlf !== "boolean"
      || !Array.isArray(chunk.ours_crlf) || !chunk.ours_crlf.every(flag => typeof flag === "boolean")
      || !Array.isArray(chunk.theirs_crlf) || !chunk.theirs_crlf.every(flag => typeof flag === "boolean")
      || !(chunk.base_crlf === null || chunk.base_crlf === undefined || (Array.isArray(chunk.base_crlf) && chunk.base_crlf.every(flag => typeof flag === "boolean")))) return false;
  }
  return chunks === value.total_conflicts;
}
function isSnapshot(value: unknown): value is ConflictSnapshot {
  return isRecord(value) && typeof value.file_path === "string" && typeof value.revision === "string" && typeof value.operation === "string"
    && (value.document === null || (isDocument(value.document) && value.document.file_path === value.file_path))
    && typeof value.worktree_mode === "string" && (value.reason === null || typeof value.reason === "string")
    && Array.isArray(value.stages) && value.stages.length <= 3 && value.stages.every(stage => isRecord(stage)
      && Number.isInteger(stage.stage) && typeof stage.mode === "string" && typeof stage.oid === "string" && typeof stage.size === "number" && Number.isFinite(stage.size)
      && (stage.text === null || typeof stage.text === "string"));
}
function isRecovered(value: unknown): value is RecoveredResolution {
  return isRecord(value) && isSnapshot(value.snapshot) && isState(value.state)
    && value.state.choices.length === (value.snapshot.document?.total_conflicts ?? 0);
}
function isDraft(value: unknown): value is ConflictDraft {
  return isRecord(value) && isRecovered(value) && typeof value.repo === "string" && !value.repo.includes("\0")
    && Array.isArray(value.undo) && value.undo.length <= 50 && value.undo.every(state => isState(state) && state.choices.length === value.state.choices.length)
    && Array.isArray(value.redo) && value.redo.length <= 50 && value.redo.every(state => isState(state) && state.choices.length === value.state.choices.length)
    && Array.isArray(value.recovery) && value.recovery.length <= 8 && value.recovery.every(isRecovered)
    && (value.pending === null || (isSnapshot(value.pending) && value.pending.file_path === value.snapshot.file_path)) && (value.group === null || typeof value.group === "string")
    && typeof value.editedAt === "number" && Number.isFinite(value.editedAt);
}

// Account for strings and collection entries without serializing every retained
// source on each keystroke. The bounded history and native document limits also
// apply; this cap protects the aggregate across files and recovered versions.
function stateSize(state: ResolutionState): number {
  return state.choices.reduce((size, choice) => size + (typeof choice === "string" ? 32 : choice.Custom.length), 0)
    + Object.values(state.custom).reduce((size, text) => size + text.length + 32, 0);
}
function snapshotSize(snapshot: ConflictSnapshot): number {
  const doc = snapshot.document;
  return snapshot.file_path.length + snapshot.revision.length + snapshot.operation.length + (snapshot.reason?.length ?? 0)
    + snapshot.stages.reduce((size, stage) => size + (stage.text?.length ?? 0) + 128, 0)
    + (doc ? doc.normal_crlf_flags.reduce((size, flags) => size + flags.length + 16, 0)
      + doc.segments.reduce((size, segment) => {
        const chunk = segment.Conflict;
        return size + (chunk ? chunk.ours_content.length + chunk.theirs_content.length + (chunk.base_content?.length ?? 0) + (chunk.stage_base?.length ?? 0) + chunk.ours_label.length + chunk.theirs_label.length
          + chunk.ours_crlf.length + chunk.theirs_crlf.length + (chunk.base_crlf?.length ?? 0) + 256 : (segment.Normal?.length ?? 0) + 32);
      }, 0) : 0);
}
// The retained states and snapshots inside `records` are never mutated in
// place: an edit replaces `state` with a fresh copy, travel moves whole states
// between the stacks, and callers only ever see copies. So their sizes and
// serialized text can be remembered by identity instead of being recomputed
// for every record on every keystroke. Never seed these with an object a
// caller still holds; it could change after it was measured.
const snapshotSizes = new WeakMap<ConflictSnapshot, number>();
const stateSizes = new WeakMap<ResolutionState, number>();
const stateTexts = new WeakMap<ResolutionState, string>();
const stateTextLengths = new WeakMap<ResolutionState, number>();
function retainedSnapshotSize(snapshot: ConflictSnapshot): number {
  let size = snapshotSizes.get(snapshot);
  if (size === undefined) { size = snapshotSize(snapshot); snapshotSizes.set(snapshot, size); }
  return size;
}
function retainedStateSize(state: ResolutionState): number {
  let size = stateSizes.get(state);
  if (size === undefined) { size = stateSize(state); stateSizes.set(state, size); }
  return size;
}
/** `JSON.stringify` of a retained current state, kept only while it is current. */
function retainedStateText(state: ResolutionState): string {
  let text = stateTexts.get(state);
  if (text === undefined) { text = JSON.stringify(state); stateTexts.set(state, text); stateTextLengths.set(state, text.length); }
  return text;
}
/** `JSON.stringify(state).length` of a retained state, without keeping the text. */
function retainedStateTextLength(state: ResolutionState): number {
  let length = stateTextLengths.get(state);
  if (length === undefined) { length = JSON.stringify(state).length; stateTextLengths.set(state, length); }
  return length;
}
/**
 * Drops the oldest entries until at most 50 remain and `JSON.stringify(undo)`
 * fits the history budget — the same stack the shift-and-reserialize loop
 * left, in one pass. The array's text is "[" + entries joined by "," + "]".
 */
function trimHistory(undo: ResolutionState[]): void {
  const lengths = undo.map(retainedStateTextLength);
  let total = lengths.reduce((sum, length) => sum + length, 0);
  let drop = 0;
  const kept = () => undo.length - drop;
  while (kept() > 50 || 2 + total + Math.max(kept() - 1, 0) > MAX_HISTORY_CHARS) { total -= lengths[drop]; drop += 1; }
  if (drop) undo.splice(0, drop);
}
function draftSize(draft: ConflictDraft): number {
  return retainedSnapshotSize(draft.snapshot) + retainedStateSize(draft.state) + [...draft.undo, ...draft.redo].reduce((size, state) => size + retainedStateSize(state), 0)
    + draft.recovery.reduce((size, recovery) => size + retainedSnapshotSize(recovery.snapshot) + retainedStateSize(recovery.state), 0) + (draft.pending ? retainedSnapshotSize(draft.pending) : 0);
}

export function materializeResolution(draft: RecoveredResolution): ConflictDocument | null {
  const doc = copy(draft.snapshot.document);
  if (doc) for (const segment of doc.segments) {
    if (segment.Conflict) segment.Conflict.resolution = copy(draft.state.choices[segment.Conflict.chunk_index] ?? "Unresolved");
  }
  return doc;
}

export function createConflictSessions(storage?: Pick<Storage, "getItem" | "setItem" | "removeItem">) {
  const records = new Map<string, ConflictDraft>();
  let warning: string | null = storage ? null : "Recovery storage is unavailable. Drafts remain in memory; copy them before closing this window.";
  const listeners = new Set<(warning: string | null) => void>();
  function setWarning(value: string | null) { warning = value; for (const listener of listeners) listener(warning); }
  function storeDraft(key: string, draft: ConflictDraft) {
    let size = draftSize(draft);
    for (const [otherKey, other] of records) if (otherKey !== key) size += draftSize(other);
    if (size > MAX_MEMORY_CHARS) throw new Error("Conflict recovery memory limit reached. Copy and discard older drafts before adding more content.");
    records.set(key, draft);
  }
  let timer: ReturnType<typeof setTimeout> | undefined;
  function syncRegistry(repo: string) {
    recordEditorDrafts(repo, [...records.values()].filter(draft => draft.repo === repo && (hasResolution(draft) || draft.recovery.length > 0 || draft.pending)).map(draft => draft.snapshot.file_path), "conflicts");
  }
  function flush() {
    clearTimeout(timer); timer = undefined;
    if (!storage) return;
    const dirty = [...records.values()].filter(draft => hasResolution(draft) || draft.recovery.length > 0 || draft.pending);
    const payload = JSON.stringify({ version: 1, drafts: dirty });
    if (payload.length > MAX_STORAGE_CHARS) { setWarning("Recovery storage limit reached. Drafts remain in memory; copy them before closing this window."); return; }
    try { storage.setItem(STORAGE_KEY, payload); setWarning(null); }
    catch { setWarning("Recovery storage is unavailable. Drafts remain in memory; copy them before closing this window."); }
  }
  function changed(repo: string) {
    syncRegistry(repo);
    clearTimeout(timer);
    timer = setTimeout(flush, 200);
  }
  if (storage) {
    try {
      const raw = storage.getItem(STORAGE_KEY);
      if (raw) {
        if (raw.length > MAX_STORAGE_CHARS) throw new Error("Recovery size exceeds limit");
        const parsed: unknown = JSON.parse(raw);
        if (!isRecord(parsed) || parsed.version !== 1 || !Array.isArray(parsed.drafts) || parsed.drafts.length > MAX_RECORDS || !parsed.drafts.every(isDraft)) throw new Error("Invalid recovery payload");
        if (new Set(parsed.drafts.map(draft => keyFor(draft.repo, draft.snapshot.file_path))).size !== parsed.drafts.length) throw new Error("Duplicate recovery identity");
        for (const draft of parsed.drafts) records.set(keyFor(draft.repo, draft.snapshot.file_path), draft);
        for (const repo of new Set([...records.values()].map(draft => draft.repo))) syncRegistry(repo);
      }
    } catch { warning = "Stored conflict recovery couldn't be read. It was left untouched; new drafts are kept in memory."; storage = undefined; }
  }
  return {
    get warning() { return warning; },
    subscribeWarning(listener: (warning: string | null) => void) { listeners.add(listener); listener(warning); return () => { listeners.delete(listener); }; },
    flush,
    get(repo: string, file: string) { const value = records.get(keyFor(repo, file)); return value ? copy(value) : null; },
    list(repo: string) { return [...records.values()].filter(value => value.repo === repo).map(copy); },
    summaries(repo: string) { return [...records.values()].filter(value => value.repo === repo).map(draft => ({
      file: draft.snapshot.file_path, total: draft.state.choices.length,
      resolved: draft.state.choices.filter(choice => choice !== "Unresolved").length,
      whole: draft.state.whole, pending: Boolean(draft.pending), recoveryCount: draft.recovery.length,
    })); },
    open(repo: string, snapshot: ConflictSnapshot): ConflictDraft {
      const key = keyFor(repo, snapshot.file_path);
      const previous = records.get(key);
      if (previous && (previous.snapshot.revision === snapshot.revision || previous.pending?.revision === snapshot.revision)) return copy(previous);
      if (!previous && records.size >= MAX_RECORDS) {
        for (const [key, draft] of records) if (!hasResolution(draft) && !draft.recovery.length && !draft.pending) records.delete(key);
        if (records.size >= MAX_RECORDS) throw new Error("64 conflict files have retained drafts. Save or discard a retained draft before opening another file.");
      }
      const recovery = previous ? [...previous.recovery] : [];
      if (previous && hasResolution(previous)) {
        if (recovery.length >= 8) throw new Error("This file has 8 retained source versions. Copy or discard the older recovery before loading another version.");
        recovery.push(copy({ snapshot: previous.snapshot, state: previous.state }));
      }
      const draft: ConflictDraft = { repo, snapshot: copy(snapshot), state: initialResolution(snapshot), undo: [], redo: [], recovery, pending: null, group: null, editedAt: 0 };
      storeDraft(key, draft); changed(repo); return copy(draft);
    },
    edit(repo: string, file: string, state: ResolutionState, group: string | null = null): ConflictDraft {
      const draft = records.get(keyFor(repo, file));
      if (!draft) throw new Error("Load this conflict before editing");
      const invalid = "Replacement state exceeds the conflict editor limit or does not match this source";
      if (!isState(state) || state.choices.length !== draft.state.choices.length) throw new Error(invalid);
      const size = stateSize(state);
      if (size > 4 * 1024 * 1024) throw new Error(invalid);
      // The caller's state is serialized once; the retained one is remembered.
      const text = JSON.stringify(state);
      if (retainedStateText(draft.state) === text) return copy(draft);
      const undo = [...draft.undo];
      if (!(group && draft.group === group && Date.now() - draft.editedAt < 750)) undo.push(draft.state);
      trimHistory(undo);
      // A copy has the same text and size as what was measured above, and
      // nobody else holds it, so it can be remembered from the start.
      const retained = copy(state);
      stateTexts.set(retained, text); stateTextLengths.set(retained, text.length); stateSizes.set(retained, size);
      const next = { ...draft, undo, state: retained, redo: [], group, editedAt: Date.now(), pending: null };
      storeDraft(keyFor(repo, file), next);
      // The previous state, now history only, needs its length, not its text.
      stateTexts.delete(draft.state);
      changed(repo); return copy(next);
    },
    travel(repo: string, file: string, direction: "undo" | "redo"): ConflictDraft | null {
      const draft = records.get(keyFor(repo, file)); if (!draft) return null;
      const source = draft[direction]; const next = source.pop(); if (!next) return copy(draft);
      draft[direction === "undo" ? "redo" : "undo"].push(copy(draft.state));
      draft.state = next; draft.group = null; draft.pending = null; changed(repo); return copy(draft);
    },
    pending(repo: string, file: string, snapshot: ConflictSnapshot, revision?: string, savedState?: ResolutionState) {
      const draft = records.get(keyFor(repo, file)); if (!draft) return;
      if (revision && draft.snapshot.revision !== revision && draft.pending?.revision !== revision) return;
      if (savedState && retainedStateText(draft.state) !== JSON.stringify(savedState)) return;
      if (snapshot.file_path !== file) throw new Error("Staging receipt belongs to a different file");
      storeDraft(keyFor(repo, file), { ...draft, pending: copy(snapshot) }); changed(repo); flush();
    },
    complete(repo: string, file: string, revision: string, savedState?: ResolutionState) {
      const key = keyFor(repo, file); const draft = records.get(key);
      if (draft && savedState && retainedStateText(draft.state) !== JSON.stringify(savedState)) return;
      if (draft && (draft.snapshot.revision === revision || draft.pending?.revision === revision)) {
        if (draft.recovery.length) { draft.state = initialResolution(draft.snapshot); draft.pending = null; draft.undo = []; draft.redo = []; }
        else records.delete(key);
        changed(repo); flush();
      }
    },
    discard(repo: string, file: string) { records.delete(keyFor(repo, file)); changed(repo); flush(); },
    discardRecovery(repo: string, file: string) {
      const draft = records.get(keyFor(repo, file)); if (!draft) return;
      draft.recovery = []; changed(repo); flush();
    },
    clear() { const repos = new Set([...records.values()].map(draft => draft.repo)); records.clear(); for (const repo of repos) syncRegistry(repo); flush(); },
  };
}

function recoveryStorage(): Storage | undefined {
  try { return typeof window === "undefined" ? undefined : window.localStorage; } catch { return undefined; }
}
export const conflictSessions = createConflictSessions(recoveryStorage());
flushOnPageHide(() => conflictSessions.flush());
