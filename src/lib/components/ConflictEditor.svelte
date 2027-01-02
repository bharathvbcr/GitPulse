<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import type {
    ConflictChunk,
    ConflictDocument,
    ConflictResolutionChoice,
  } from "../diff/conflict";
  import { writable } from "svelte/store";
  import { recordEditorDrafts } from "../files/editorDraftRegistry";
  import type {
    AutoResolveAllOutcome,
    AutoResolveAllRequest,
    ProposalFileResolutionInput,
    ProposalResolutionChoiceInput,
    ProposalSessionFile,
    ProposalSessionSnapshot,
    ResolutionTier,
    ResolvedProposalLandOutcome,
  } from "../diff/conflictSession";

  export const MAX_CONFLICT_CHUNKS = 2000;
  export const MAX_CONFLICT_TEXT_BYTES = 4 * 1024 * 1024;
  export const MAX_PROPOSAL_CONTENT_BYTES = 16 * 1024 * 1024;
  const MAX_PROPOSAL_HISTORY = 50;
  const utf8Encoder = new TextEncoder();

  /** `undecided` is a file nobody resolved whose text can be shown: opening it must not pick a side. */
  export type ProposalFileMode = "undecided" | "accept_proposal" | "chunks" | "content" | "ours" | "theirs";

  export interface ProposalFileSnapshotState {
    mode: ProposalFileMode;
    choices: ConflictResolutionChoice[];
    custom: Record<string, string>;
    fullText: string;
    /**
     * Real file text has been in the full-text box. Until then an empty box
     * means "never shown", not "empty this file". Kept in the snapshot so undo,
     * redo and mode changes carry it with the text it describes.
     */
    textSeen: boolean;
  }

  export interface ProposalFileEditState extends ProposalFileSnapshotState {
    undo: ProposalFileSnapshotState[];
    redo: ProposalFileSnapshotState[];
  }

  export interface ProposalFileResolutionStatus {
    resolved: boolean;
    choice: ProposalResolutionChoiceInput | null;
    badge: string;
    reason: string | null;
  }

  /** Mirrors Rust `ConflictResolver::validate_marker_free` line-start marker detection. */
  export function hasConflictMarkers(text: string, markerSize = 7): boolean {
    const width = Math.max(1, Math.min(256, markerSize));
    const lines = text.split("\n");
    for (let raw of lines) {
      if (raw.endsWith("\r")) raw = raw.slice(0, -1);
      if (raw.length < width) continue;
      const ch = raw[0];
      if (ch !== "<" && ch !== ">" && ch !== "|") continue;
      let run = 0;
      while (run < raw.length && raw[run] === ch) run += 1;
      if (run === width && (raw.length === width || raw[width] === " " || raw[width] === "\t")) {
        return true;
      }
    }
    return false;
  }

  const REGULAR_MODES = ["100644", "100755"];

  /**
   * Text can only replace a regular file. Mirrors `text_resolution_mode` in
   * conflict_session.rs, which refuses a submodule or symbolic link on either side.
   */
  export function proposalTextEditable(file: ProposalSessionFile): boolean {
    return REGULAR_MODES.includes(file.snapshot.worktree_mode) &&
      file.snapshot.stages.every((stage) => stage.stage === 1 || REGULAR_MODES.includes(stage.mode));
  }

  /** The text "Load …" can put in the full-text box, or null when there is none to show. */
  export function proposalSeedText(
    file: ProposalSessionFile,
    source: "ours" | "theirs" | "proposed",
  ): string | null {
    if (!proposalTextEditable(file)) return null;
    if (source === "proposed") return file.proposed_text ?? null;
    const stageNum = source === "ours" ? 2 : 3;
    return file.snapshot.stages.find((stage) => stage.stage === stageNum)?.text ?? null;
  }

  export function proposalSeedUnavailable(file: ProposalSessionFile, source: "ours" | "theirs" | "proposed"): string {
    if (source !== "proposed" && !file.snapshot.stages.some((stage) => stage.stage === (source === "ours" ? 2 : 3))) {
      return "This side deleted the file, so there is no text to load";
    }
    return "This version cannot be shown as text here";
  }

  /** Whether the proposed version may be accepted at all; an unshown one still needs the user's own click. */
  export function canAcceptProposal(file: ProposalSessionFile): boolean {
    return file.proposed_state !== "HasMarkers" && file.proposed_state !== "Absent";
  }

  /** What accepting the proposed version means, in words the user can act on. */
  export function describeProposedFile(file: ProposalSessionFile): string {
    switch (file.proposed_state) {
      case "Resolved":
        return "The proposal resolved this file without conflict markers. You can inspect the result on the right, or switch to another choice above.";
      case "LeftByGit": {
        const kept = file.proposed_oid !== null && file.proposed_oid === file.key.ours_oid
          ? " It is the current (ours) version, so accepting it drops the incoming change."
          : file.proposed_oid !== null && file.proposed_oid === file.key.theirs_oid
            ? " It is the incoming (theirs) version, so accepting it drops the current change."
            : "";
        return `Nobody resolved this file: Git could not merge it and left this version in place.${kept}`;
      }
      case "NotShown":
        return "This proposed version is binary, a link, or too large to show here, so check it another way before accepting it.";
      case "HasMarkers":
        return "The proposed file still contains conflict markers.";
      case "Absent":
        return "The proposal has no version of this file.";
    }
  }

  /**
   * Restores the line endings a textarea drops. Its value always uses LF, so
   * unchanged lines at the start and end keep the terminators they had and the
   * edited lines between them take the one beside them.
   */
  export function restoreLineEndings(previous: string, edited: string, fallbackCrlf: boolean): string {
    if (!previous.includes("\r") && (previous.includes("\n") || !fallbackCrlf)) return edited;
    const oldLines = previous.split(/\r\n|\r|\n/);
    const oldEnds = previous.match(/\r\n|\r|\n/g) ?? [];
    const lines = edited.split("\n");
    const ends = lines.length - 1;
    const same = (a: number, b: number) => oldLines[a] === lines[b];
    let head = 0;
    while (head < Math.min(oldEnds.length, ends) && same(head, head)) head += 1;
    let tail = 0;
    while (
      tail < Math.min(oldEnds.length, ends) - head &&
      same(oldLines.length - 1 - tail, lines.length - 1 - tail)
    ) tail += 1;
    const beside = oldEnds[head - 1] ?? oldEnds[head] ?? (fallbackCrlf ? "\r\n" : "\n");
    let out = "";
    for (let i = 0; i < lines.length; i += 1) {
      out += lines[i];
      if (i >= ends) break;
      if (i < head) out += oldEnds[i];
      else if (i >= ends - tail) out += oldEnds[oldEnds.length - (ends - i)];
      else out += beside;
    }
    return out;
  }

  /** Whether this file uses CRLF, for text typed into a box that holds no line ending yet. */
  export function proposalUsesCrlf(file: ProposalSessionFile): boolean {
    return file.snapshot.document?.crlf ??
      [file.proposed_text, ...file.snapshot.stages.map((stage) => stage.text)].some((text) => text?.includes("\r\n"));
  }

  /** Starts a file as AcceptProposal only when its resolved text can be read; everything else waits for a choice. */
  export function createInitialProposalFileState(file: ProposalSessionFile): ProposalFileEditState {
    const doc = file.snapshot.document;
    const choices: ConflictResolutionChoice[] = doc
      ? doc.segments.flatMap((segment) => (segment.Conflict ? ["Unresolved" as const] : []))
      : [];
    const canEditChunks = Boolean(doc && doc.diagnostics.length === 0 && doc.total_conflicts > 0);
    const textSeen = proposalSeedText(file, "proposed") !== null;
    const mode: ProposalFileMode = file.proposed_state === "Resolved"
      ? "accept_proposal"
      : canEditChunks
        ? "chunks"
        : textSeen && file.proposed_state === "LeftByGit"
          ? "undecided"
          : "content";
    return {
      mode,
      choices,
      custom: {},
      fullText: proposalSeedText(file, "proposed") ?? "",
      textSeen,
      undo: [],
      redo: [],
    };
  }

  function copyChoice(choice: ConflictResolutionChoice): ConflictResolutionChoice {
    return typeof choice === "object" ? { Custom: choice.Custom } : choice;
  }

  /** Copies a proposal file's parsed ConflictDocument with the current in-memory chunk choices applied. */
  export function materializeProposalDocument(
    file: ProposalSessionFile,
    state: ProposalFileEditState | undefined,
  ): ConflictDocument | null {
    const doc = file.snapshot.document;
    if (!doc) return null;
    // Copied by hand: structuredClone throws DataCloneError on a `$state` proxy.
    return {
      ...doc,
      segments: doc.segments.map((segment) => segment.Conflict
        ? {
            ...segment,
            Conflict: {
              ...segment.Conflict,
              resolution: copyChoice(state?.choices[segment.Conflict.chunk_index] ?? "Unresolved"),
            },
          }
        : segment),
    };
  }

  /** Evaluates whether a proposal file has a complete, marker-free resolution and builds its IPC choice. */
  export function evaluateProposalFileResolution(
    file: ProposalSessionFile,
    state: ProposalFileEditState | undefined,
  ): ProposalFileResolutionStatus {
    const doc = file.snapshot.document;
    const markerSize = doc?.marker_size ?? 7;
    if (!state) {
      return {
        resolved: false,
        choice: null,
        badge: "Unresolved",
        reason: "No resolution selected",
      };
    }

    switch (state.mode) {
      case "undecided":
        return {
          resolved: false,
          choice: null,
          badge: "Choose a version",
          reason: "Git could not merge this file and nobody resolved it; choose Accept proposal, Custom text, Ours, or Theirs",
        };
      case "accept_proposal":
        if (!canAcceptProposal(file)) {
          const absent = file.proposed_state === "Absent";
          return {
            resolved: false,
            choice: null,
            badge: absent ? "Not in proposal" : "Contains markers",
            reason: absent ? "The proposal has no version of this file" : "Proposed file still contains conflict markers",
          };
        }
        return {
          resolved: true,
          choice: "AcceptProposal",
          badge: "Accept proposal",
          reason: null,
        };
      case "ours":
        return {
          resolved: true,
          choice: { SessionChoice: "Ours" },
          badge: "Ours",
          reason: null,
        };
      case "theirs":
        return {
          resolved: true,
          choice: { SessionChoice: "Theirs" },
          badge: "Theirs",
          reason: null,
        };
      case "content": {
        if (!proposalTextEditable(file)) {
          return {
            resolved: false,
            choice: null,
            badge: "Choose a side",
            reason: "A submodule or symbolic link cannot be replaced with text; choose Ours or Theirs",
          };
        }
        // No text of this file was ever in the box (binary, not UTF-8, over the
        // snapshot limit, or deleted), so an empty box is something nobody
        // chose: landing it would erase a file the user never saw.
        if (!state.textSeen && state.fullText === "") {
          return {
            resolved: false,
            choice: null,
            badge: "Choose a side",
            reason: "This file is binary or too large to show here; choose Ours or Theirs, or enter its full text",
          };
        }
        const byteLen = utf8Encoder.encode(state.fullText).length;
        if (byteLen > MAX_PROPOSAL_CONTENT_BYTES) {
          return {
            resolved: false,
            choice: null,
            badge: "Too large",
            reason: "Custom content exceeds the 16 MiB resolution limit",
          };
        }
        if (hasConflictMarkers(state.fullText, markerSize)) {
          return {
            resolved: false,
            choice: null,
            badge: "Custom · markers",
            reason: "Custom text still contains conflict markers",
          };
        }
        return {
          resolved: true,
          choice: { SessionChoice: { Content: state.fullText } },
          badge: "Custom text",
          reason: null,
        };
      }
      case "chunks": {
        if (!doc || doc.diagnostics.length > 0 || doc.total_conflicts === 0) {
          return {
            resolved: false,
            choice: null,
            badge: doc?.diagnostics.length ? "Malformed" : "Manual needed",
            reason:
              doc?.diagnostics.join(" · ") ||
              "Hunk editing is unavailable for this file; choose Custom full-file text, Ours, or Theirs",
          };
        }
        if (state.choices.length > MAX_CONFLICT_CHUNKS) {
          return {
            resolved: false,
            choice: null,
            badge: "Limit exceeded",
            reason: `File exceeds the ${MAX_CONFLICT_CHUNKS} conflict block limit`,
          };
        }
        if (state.choices.length !== doc.total_conflicts) {
          return {
            resolved: false,
            choice: null,
            badge: "Unresolved",
            reason: "Resolution choices do not match conflict blocks",
          };
        }
        let customBytes = 0;
        let resolvedCount = 0;
        for (const choice of state.choices) {
          if (choice !== "Unresolved") resolvedCount += 1;
          if (typeof choice === "object") {
            customBytes += utf8Encoder.encode(choice.Custom).length;
            if (hasConflictMarkers(choice.Custom, markerSize)) {
              return {
                resolved: false,
                choice: null,
                badge: "Markers remain",
                reason: "Custom hunk text still contains conflict markers",
              };
            }
          }
        }
        if (customBytes > MAX_CONFLICT_TEXT_BYTES) {
          return {
            resolved: false,
            choice: null,
            badge: "Limit exceeded",
            reason: "Custom hunk text exceeds the 4 MiB editor limit",
          };
        }
        const remaining = doc.total_conflicts - resolvedCount;
        if (remaining > 0) {
          return {
            resolved: false,
            choice: null,
            badge: `${resolvedCount}/${doc.total_conflicts}`,
            reason: `${remaining} unresolved hunk${remaining === 1 ? "" : "s"} remaining`,
          };
        }
        return {
          resolved: true,
          choice: { SessionChoice: { Chunks: state.choices.map(copyChoice) } },
          badge: `${resolvedCount}/${doc.total_conflicts}`,
          reason: null,
        };
      }
    }
  }

  /** Builds the complete per-file resolutions payload when every proposal file is resolved and marker-free. */
  export function buildProposalResolutionsPayload(
    snapshot: ProposalSessionSnapshot,
    states: Record<string, ProposalFileEditState>,
  ): ProposalFileResolutionInput[] | null {
    if (snapshot.files.length === 0) return null;
    const resolutions: ProposalFileResolutionInput[] = [];
    for (const file of snapshot.files) {
      const status = evaluateProposalFileResolution(file, states[file.file_path]);
      if (!status.resolved || !status.choice) return null;
      resolutions.push({
        file_path: file.file_path,
        revision: file.snapshot.revision ?? null,
        choice: status.choice,
      });
    }
    return resolutions;
  }

  export function resolutionTierLabel(tier: ResolutionTier | null): string {
    switch (tier) {
      case "Tier1Imports": return "Tier 1 · Imports";
      case "Tier1ManifestJson": return "Tier 1 · JSON manifest";
      case "Tier1ManifestToml": return "Tier 1 · TOML manifest";
      case "Tier1Lockfile": return "Tier 1 · Lockfile";
      case "Tier2DevMapSymbolDisjoint": return "Tier 2 · DevMap symbols";
      default: return "Manual review";
    }
  }

  /** Builds a guarded batch apply request carrying every resolved file's preview revision token. */
  export function buildAutoResolveApplyRequest(
    preview: AutoResolveAllOutcome,
  ): AutoResolveAllRequest {
    return {
      apply: true,
      expected_revisions: preview.files
        .filter((file) => file.resolved)
        .map((file) => ({ file_path: file.file_path, revision: file.revision })),
    };
  }

  export function summarizeAutoResolveOutcome(outcome: AutoResolveAllOutcome): string {
    if (outcome.apply) {
      return `${outcome.applied_count} of ${outcome.resolved_count} resolved file${outcome.resolved_count === 1 ? "" : "s"} staged · ${outcome.unresolved_count} remaining for manual review`;
    }
    return `${outcome.resolved_count} of ${outcome.total_conflicted} conflicted file${outcome.total_conflicted === 1 ? "" : "s"} deterministically resolvable · ${outcome.unresolved_count} require manual review`;
  }

  export interface ConflictCustomDraft {
    value: string;
    /** True only while this chunk is actively using its custom resolution. */
    active: boolean;
  }

  export type ConflictCustomDrafts = Record<string, ConflictCustomDraft>;

  /** An edited proposal, held while its repository or the editor is off screen. */
  export interface KeptProposal {
    snapshot: ProposalSessionSnapshot;
    fileStates: Record<string, ProposalFileEditState>;
    customDrafts: ConflictCustomDrafts;
    targetBranch: string;
    selectedFile: string | null;
  }

  const keptProposals = new Map<string, KeptProposal>();

  export function proposalFileEdited(state: ProposalFileEditState): boolean {
    return state.undo.length > 0 || state.redo.length > 0;
  }

  /**
   * Holds `repo`'s proposal edits in memory and lists their files with the other
   * unsaved drafts, which closing the app and hibernating ask about. `null`, or
   * a proposal without edits, removes both.
   */
  export function keepProposalEdits(repo: string, kept: KeptProposal | null): void {
    const edited = Object.entries(kept?.fileStates ?? {})
      .filter(([, state]) => proposalFileEdited(state))
      .map(([path]) => path);
    if (kept && edited.length > 0) keptProposals.set(repo, kept);
    else keptProposals.delete(repo);
    recordEditorDrafts(repo, edited, "proposals");
  }

  export function keptProposalEdits(repo: string | null): KeptProposal | null {
    return (repo && keptProposals.get(repo)) || null;
  }

  /** The last landing to finish, for an editor that was opened while it ran. */
  const lastLanding = writable<{
    states: KeptProposal["fileStates"];
    outcome: ResolvedProposalLandOutcome;
  } | null>(null);

  /** A write may finalize only if no resolution changed while it was in flight. */
  export function canFinalizeConflictSave(savedRevision: number, currentRevision: number): boolean {
    return savedRevision === currentRevision;
  }

  /** Repository paths and file paths cannot contain NUL, so this identity is collision-free. */
  export function conflictDraftKey(repo: string, file: string, chunkIndex: number): string {
    return `${repo}\u0000${file}\u0000${chunkIndex}`;
  }

  function resolutionForCustomDraft(value: string): ConflictResolutionChoice {
    return { Custom: value };
  }

  /** Choices are reusable only for an identical source document, including EOLs. The ancestor read from the index is not in the source. */
  export function sameConflictSource(next: ConflictDocument, current: ConflictDocument): boolean {
    const source = (doc: ConflictDocument) => JSON.stringify({
      ...doc,
      segments: doc.segments.map((segment) => segment.Conflict
        ? { Conflict: { ...segment.Conflict, stage_base: undefined, resolution: "Unresolved" } }
        : segment),
    });
    return source(next) === source(current);
  }

  export function resolutionLabel(choice: ConflictResolutionChoice): string {
    if (typeof choice === "object") return choice.Custom === "" ? "Custom · empty" : "Custom";
    switch (choice) {
      case "Unresolved": return "Needs resolution";
      case "AcceptOurs": return "Current selected";
      case "AcceptTheirs": return "Incoming selected";
      case "AcceptBothOursFirst": return "Both · current first";
      case "AcceptBothTheirsFirst": return "Both · incoming first";
    }
  }

  /**
   * Copy every active draft for this exact repo/file into the wire document.
   * Save calls this synchronously before serialization, independently of the
   * debounced preview.
   */
  export function flushCustomDrafts(
    document: ConflictDocument,
    repo: string,
    file: string,
    drafts: ConflictCustomDrafts,
  ): ConflictDocument {
    if (document.file_path !== file) return document;
    for (const segment of document.segments) {
      const chunk = segment.Conflict;
      if (!chunk) continue;
      const draft = drafts[conflictDraftKey(repo, file, chunk.chunk_index)];
      if (draft?.active) chunk.resolution = resolutionForCustomDraft(draft.value);
    }
    return document;
  }

  /** Called only after the resolved file has been written successfully. */
  export function clearCustomDraftsForDocument(
    drafts: ConflictCustomDrafts,
    repo: string,
    file: string,
    document: ConflictDocument,
  ): void {
    if (document.file_path !== file) return;
    for (const segment of document.segments) {
      const chunk = segment.Conflict;
      if (chunk) delete drafts[conflictDraftKey(repo, file, chunk.chunk_index)];
    }
  }

  /**
   * A fresh parse lands every chunk back at Unresolved. When it belongs to
   * the file the user is already editing (e.g. they flipped files and came
   * back mid-merge), assigning it wholesale would silently discard their
   * chunk resolutions — so carry choices over only for identical source.
   * A different or externally changed file starts from its own parse untouched.
   */
  export function adoptResolutions(next: ConflictDocument, current: ConflictDocument | null): ConflictDocument {
    if (!current || !sameConflictSource(next, current)) return next;
    const carried = new Map<number, ConflictResolutionChoice>();
    for (const seg of current.segments) {
      const chunk = seg.Conflict;
      if (chunk && chunk.resolution !== "Unresolved") {
        carried.set(chunk.chunk_index, chunk.resolution);
      }
    }
    if (carried.size === 0) return next;
    for (const seg of next.segments) {
      const chunk = seg.Conflict;
      const carriedResolution = chunk ? carried.get(chunk.chunk_index) : undefined;
      if (chunk && carriedResolution) chunk.resolution = carriedResolution;
    }
    return next;
  }
</script>

<script lang="ts">
  import { currentRepoPath, repoStore, type DiffPayload } from "../stores/repoStore";
  import { hostPlatform } from "../stores/platformStore";
  import { platformChord } from "../ui/platformCopy";
  import { onMount, tick, untrack } from "svelte";
  import { registerViewScope } from "../keyboard/viewDispatcher";
  import { invoke } from "../ipc/invoke";
  import { harnessStore, type Guarded } from "../stores/harnessStore";
  import Check from "@lucide/svelte/icons/check";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import ChevronUp from "@lucide/svelte/icons/chevron-up";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import FileCode2 from "@lucide/svelte/icons/file-code-2";
  import Search from "@lucide/svelte/icons/search";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Loader2 from "@lucide/svelte/icons/loader-2";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import Checkbox from "./Checkbox.svelte";
  import { LAYERS } from "../ui/layers";
  import OperationBanner from "./OperationBanner.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { repoScope } from "../repos/repoScope.svelte";
  import { formatError } from "../ui/formatError";
  import { announcePolite } from "../ui/announcer";
  import { reportPanelError } from "../diagnostics/report";
  import {
    conflictSessions,
    hasResolution,
    materializeResolution,
    loadConflictProposal,
    buildResolvedProposalTree,
    landResolvedProposal,
    autoResolveConflict,
    autoResolveAllConflicts,
    type AutoResolveFilePreview,
    getMergetoolConfig,
    launchMergetool,
    bulkResolveConflicts,
    listConflictProposals,
    type BulkResolveSide,
    type ConflictDraft,
    type ConflictSnapshot,
    type ConflictSaveRequest,
    type ConflictSaveOutcome,
    type MergetoolConfig,
    type ProposalSummary,
    type ResolutionState,
    type ResolvedProposalTree,
    type WholeFileChoice,
  } from "../diff/conflictSession";
  import { conflictsProposalRequest, takeConflictsProposalRef } from "../ui/workConflicts";
  import { editorFileSaveQueue, fileSaveKey } from "../files/serialSave";
  import { askConfirm } from "../stores/modalStore";
  import { copyText } from "../desktop/clipboard";
  import ConflictComparison from "./ConflictComparison.svelte";

  const contentRevisions = repoStore.contentRevisions;
  // Identity-compared: a walk of `$repoStore.statuses` here was a fresh array
  // on every keystroke and status poll, re-running the selection effect below.
  const conflictStatuses = $derived($repoStore.statuses);
  let conflictedFiles = $derived(conflictStatuses.filter(s => s.is_conflicted));
  let operationState = $derived($repoStore.operation);
  let parked = $derived(operationState.operation !== null);
  let selectedFile = $state<string | null>(null);
  let parsedDoc = $state<ConflictDocument | null>(null);
  // Raw: every draft is a fresh copy from `conflictSessions` (source document,
  // history and recovery included) and is only ever replaced, never edited in
  // place, so a deep proxy over it would only cost.
  let draft = $state.raw<ConflictDraft | null>(null);
  let sessionVersion = $state(0);
  let retained = $derived.by(() => { sessionVersion; return $currentRepoPath ? conflictSessions.summaries($currentRepoPath) : []; });
  let storageNotice = $state(conflictSessions.warning);
  let recoveryOpen = $state(false);
  let recoveryFile = $state<string | null>(null);
  let recoveryVersion = $state(0);
  let recoveryDraft = $derived.by(() => { sessionVersion; return recoveryOpen && recoveryFile && $currentRepoPath ? conflictSessions.get($currentRepoPath, recoveryFile) : null; });
  let recoveryVersions = $derived(recoveryDraft ? recoveryDraft.recovery.length ? recoveryDraft.recovery : [{ snapshot: recoveryDraft.snapshot, state: recoveryDraft.state }] : []);
  let recoveryText = $derived(recoveryVersions[recoveryVersion] ? JSON.stringify(recoveryVersions[recoveryVersion], null, 2) : "");
  $effect(() => conflictSessions.subscribeWarning(value => { storageNotice = value; }));
  let loadError = $state<string | null>(null);
  let previewError = $state<string | null>(null);
  let resolvedPreview = $state<string | null>(null);
  let isLoading = $state(false);
  let isPreviewing = $state(false);
  let fileFilter = $state("");
  let activeChunk = $state<number | null>(null);
  let previewExpanded = $state(false);
  let sourceNotice = $state<string | null>(null);
  let retryRevision = $state(0);
  let inspector = $state<HTMLDivElement>();
  let pageRoot = $state<HTMLDivElement>();
  let visibleFiles = $derived(conflictedFiles.filter(file => file.path.toLowerCase().includes(fileFilter.toLowerCase())));
  let chunks = $derived(parsedDoc?.segments.flatMap(segment => segment.Conflict ? [segment.Conflict] : []) ?? []);
  let remaining = $derived(chunks.filter(chunk => chunk.resolution === "Unresolved").length);
  let resolvedCount = $derived(chunks.length - remaining);
  let isSaving = $state(false);
  let saveError = $state<string | null>(null);
  let customDrafts = $state<ConflictCustomDrafts>({});
  let editRevision = 0;
  let loadGuard: AsyncGuard | null = null;
  let previewGuard: AsyncGuard | null = null;
  let saveGuard: AsyncGuard | null = null;
  const customTimers = new Map<string, ReturnType<typeof setTimeout>>();
  let blockPage = $state(0);
  const PAGE_SIZE = 25;
  let wholeChoice = $derived(draft?.state.whole ?? null);
  let pendingStage = $derived(Boolean(draft?.pending));
  let diagnostics = $derived(parsedDoc?.diagnostics ?? []);
  let hasUnresolved = $derived(!wholeChoice && !pendingStage && (parsedDoc === null || chunks.length === 0 || remaining > 0 || diagnostics.length > 0));
  let canSave = $derived(Boolean(draft) && !isSaving && !isLoading && (wholeChoice !== null || pendingStage || (!hasUnresolved && !isPreviewing && !previewError && resolvedPreview !== null)));
  let reviewPath = $state<string | null>(null);
  let reviewDiff = $state.raw<DiffPayload | null>(null);
  let reviewError = $state<string | null>(null);
  let reviewLoading = $state(false);
  let reviewGuard: AsyncGuard | null = null;
  let autoResolveLoading = $state(false);
  let autoResolveApplying = $state(false);
  let autoResolveError = $state<string | null>(null);
  let autoResolveReport = $state.raw<AutoResolveAllOutcome | null>(null);
  let singleAutoPreview = $state.raw<AutoResolveFilePreview | null>(null);
  let singleAutoLoading = $state(false);

  async function previewAutoResolveAll() {
    const repo = $repoStore.currentPath;
    if (!repo || isSaving || autoResolveLoading || autoResolveApplying) return;
    autoResolveLoading = true;
    autoResolveError = null;
    try {
      autoResolveReport = await autoResolveAllConflicts(repo, {
        apply: false,
        expected_revisions: [],
      });
    } catch (error) {
      autoResolveError = formatError(error);
    } finally {
      autoResolveLoading = false;
    }
  }

  async function confirmAutoResolveAll() {
    const repo = $repoStore.currentPath;
    const preview = autoResolveReport;
    if (!repo || !preview || preview.apply || preview.resolved_count === 0) return;
    if (isSaving || autoResolveApplying) return;
    autoResolveApplying = true;
    autoResolveError = null;
    try {
      const request = buildAutoResolveApplyRequest(preview);
      const outcome = await autoResolveAllConflicts(repo, request);
      if (outcome.policy) harnessStore.recordVerdict(outcome.policy, repo);
      harnessStore.recordAction({
        repoPath: repo,
        kind: "resolve",
        label: `Auto-resolve ${outcome.applied_count}/${outcome.resolved_count} files`,
        ok: outcome.stopped_on_error === null,
      });
      autoResolveReport = outcome;
      if (outcome.stopped_on_error) {
        autoResolveError = outcome.stopped_on_error;
      }
      await repoStore.refresh(repo);
    } catch (error) {
      harnessStore.recordAction({ repoPath: repo, kind: "resolve", label: "Auto-resolve all", ok: false });
      autoResolveError = formatError(error);
    } finally {
      autoResolveApplying = false;
    }
  }

  async function previewAutoResolveCurrentFile() {
    const repo = $repoStore.currentPath;
    const file = selectedFile;
    if (!repo || !file || isSaving || singleAutoLoading) return;
    singleAutoLoading = true;
    saveError = null;
    try {
      singleAutoPreview = await autoResolveConflict(repo, file);
    } catch (error) {
      saveError = formatError(error);
    } finally {
      singleAutoLoading = false;
    }
  }

  async function applySingleAutoResolve() {
    const repo = $repoStore.currentPath;
    const preview = singleAutoPreview;
    if (!repo || !preview || !preview.resolved || preview.resolved_text === null || isSaving) return;
    isSaving = true;
    saveError = null;
    try {
      const request: ConflictSaveRequest = {
        file_path: preview.file_path,
        revision: preview.revision,
        choice: { Content: preview.resolved_text },
      };
      const result = await editorFileSaveQueue.run(fileSaveKey(repo, preview.file_path), async () => {
        const guarded = await invoke<Guarded<ConflictSaveOutcome>>("cmd_save_conflict", { repoPath: repo, request });
        harnessStore.recordVerdict(guarded.policy, repo);
        harnessStore.recordAction({ repoPath: repo, kind: "resolve", label: preview.file_path, ok: guarded.output.staged });
        return guarded.output;
      });
      if (result.staged) {
        singleAutoPreview = null;
      } else {
        saveError = result.message;
      }
      await repoStore.refresh(repo);
    } catch (error) {
      saveError = formatError(error);
    } finally {
      isSaving = false;
    }
  }

  let mergetoolConfig = $state<MergetoolConfig>({ configured: false, tool: null });
  let isLaunchingMergetool = $state(false);
  let mergetoolNotice = $state<string | null>(null);
  let mergetoolError = $state<string | null>(null);
  let mergetoolGuard: AsyncGuard | null = null;
  let selectedBulkPaths = $state<string[]>([]);
  let isBulkResolving = $state(false);
  let bulkNotice = $state<string | null>(null);
  let bulkError = $state<string | null>(null);
  let allVisibleSelected = $derived(
    visibleFiles.length > 0 && visibleFiles.every(file => selectedBulkPaths.includes(file.path)),
  );
  let selectedBulkCount = $derived(selectedBulkPaths.length);
  let mergetoolTooltip = $derived(
    mergetoolConfig.configured && mergetoolConfig.tool
      ? `Open in external merge tool (${mergetoolConfig.tool})`
      : "No merge tool configured. Run: git config merge.tool <tool>",
  );

  function customText(chunk: ConflictChunk): string {
    const saved = draft?.state.custom[String(chunk.chunk_index)];
    return saved ?? (typeof chunk.resolution === "object" ? chunk.resolution.Custom : "");
  }
  function applyDraft(next: ConflictDraft) {
    draft = next;
    parsedDoc = materializeResolution(next);
    customDrafts = {};
    for (const [index, value] of Object.entries(next.state.custom)) {
      customDrafts[conflictDraftKey(next.repo, next.snapshot.file_path, Number(index))] = { value, active: typeof next.state.choices[Number(index)] === "object" };
    }
    sessionVersion += 1;
    storageNotice = conflictSessions.warning;
  }
  function persistChoice(group: string | null = null, whole: WholeFileChoice | null = null) {
    if (!draft) return false;
    const state: ResolutionState = { choices: chunks.map(chunk => $state.snapshot(chunk.resolution)), custom: { ...draft.state.custom }, whole };
    for (const chunk of chunks) if (typeof chunk.resolution === "object") state.custom[String(chunk.chunk_index)] = chunk.resolution.Custom;
    try { draft = conflictSessions.edit(draft.repo, draft.snapshot.file_path, state, group); }
    catch (error) {
      const retained = conflictSessions.get(draft.repo, draft.snapshot.file_path);
      if (retained) applyDraft(retained);
      saveError = formatError(error);
      if (parsedDoc) void updatePreview(parsedDoc);
      return false;
    }
    sessionVersion += 1;
    editRevision += 1;
    storageNotice = conflictSessions.warning;
    return true;
  }
  async function acceptSnapshot(repo: string, snapshot: ConflictSnapshot) {
    const next = conflictSessions.open(repo, snapshot);
    if (next.recovery.length) sourceNotice = "This file changed on disk or belongs to a new operation. Previous drafts are retained in Draft recovery below.";
    applyDraft(next);
    activeChunk = chunks.find(chunk => chunk.resolution === "Unresolved")?.chunk_index ?? chunks[0]?.chunk_index ?? null;
    blockPage = Math.floor((activeChunk ?? 0) / PAGE_SIZE);
    if (parsedDoc) await updatePreview(parsedDoc);
  }
  $effect(() => {
    const activePaths = new Set(conflictedFiles.map(file => file.path));
    untrack(() => {
      if (selectedBulkPaths.some(path => !activePaths.has(path))) {
        selectedBulkPaths = selectedBulkPaths.filter(path => activePaths.has(path));
      }
      if (!conflictedFiles.some(file => file.path === selectedFile)) {
        selectedFile = conflictedFiles[0]?.path ?? null;
      }
    });
  });
  $effect(() => {
    const repo = $currentRepoPath;
    untrack(() => {
      mergetoolGuard?.cancel();
      mergetoolConfig = { configured: false, tool: null };
      mergetoolNotice = null;
      mergetoolError = null;
      bulkNotice = null;
      bulkError = null;
      selectedBulkPaths = [];
      if (!repo) return;
      const nextMergetoolGuard = createAsyncGuard();
      mergetoolGuard = nextMergetoolGuard;
      void (async () => {
        try {
          const cfg = await getMergetoolConfig(repo);
          if (nextMergetoolGuard.isLive() && $currentRepoPath === repo) mergetoolConfig = cfg;
        } catch {
          if (nextMergetoolGuard.isLive() && $currentRepoPath === repo) mergetoolConfig = { configured: false, tool: null };
        }
      })();
    });
  });
  $effect(() => () => {
    loadGuard?.cancel(); previewGuard?.cancel(); saveGuard?.cancel(); reviewGuard?.cancel(); mergetoolGuard?.cancel();
    proposalLoadGuard?.cancel(); proposalListGuard?.cancel(); proposalPreviewGuard?.cancel(); proposalBuildGuard?.cancel();
    for (const timer of customTimers.values()) clearTimeout(timer);
    for (const timer of proposalCustomTimers.values()) clearTimeout(timer);
    conflictSessions.flush();
    rememberProposalEdits();
  });

  // Loads on a new repository, file or Retry, each compared by value.
  $effect(() => {
    const repo = $currentRepoPath;
    const file = selectedFile;
    void retryRevision;
    untrack(() => loadConflict(repo, file));
  });
  function loadConflict(repo: string | null, file: string | null) {
    loadGuard?.cancel(); previewGuard?.cancel(); saveGuard?.cancel();
    parsedDoc = null; draft = null; resolvedPreview = null;
    isLoading = Boolean(repo && file); isPreviewing = false; isSaving = false;
    loadError = null; saveError = null; previewError = null; sourceNotice = null; activeChunk = null;
    if (!repo || !file) return;
    const guard = createAsyncGuard(); loadGuard = guard;
    void (async () => {
      try {
        // A remounted view must wait for an accepted save before it can edit
        // the same source. App quit observes this same process-lifetime queue.
        await editorFileSaveQueue.whenIdle(fileSaveKey(repo, file));
        if (!guard.isLive()) return;
        const snapshot = await invoke<ConflictSnapshot>("cmd_conflict_snapshot", { repoPath: repo, filePath: file });
        if (!guard.isLive()) return;
        await acceptSnapshot(repo, snapshot);
      } catch (error) {
        if (guard.isLive()) loadError = reportPanelError("conflict", error);
      } finally { if (guard.isLive()) isLoading = false; }
    })();
  }

  // Real repository refreshes may change bytes without changing the UU status.
  // Probe in the background; identical snapshots leave focus and keystrokes alone.
  let checkedContent = "";
  let probeSequence = 0;
  $effect(() => {
    const repo = $currentRepoPath;
    const revision = repo ? $contentRevisions[repo] ?? "" : "";
    const file = selectedFile;
    const current = draft?.pending?.revision ?? draft?.snapshot.revision;
    if (!repo || !file || !current || !revision || isSaving || isLoading) return;
    const checkKey = `${repo}\u0000${file}\u0000${revision}`;
    if (checkedContent === checkKey) return;
    checkedContent = checkKey;
    const sequence = ++probeSequence;
    const guard = loadGuard;
    void (async () => {
      try {
        const snapshot = await invoke<ConflictSnapshot>("cmd_conflict_snapshot", { repoPath: repo, filePath: file });
        if (sequence !== probeSequence || !guard?.isLive() || isSaving || $currentRepoPath !== repo || selectedFile !== file) return;
        if (snapshot.revision !== (draft?.pending?.revision ?? draft?.snapshot.revision)) await acceptSnapshot(repo, snapshot);
      } catch (error) {
        if (sequence === probeSequence && guard?.isLive() && $currentRepoPath === repo && selectedFile === file) sourceNotice = `Couldn't refresh the source. ${formatError(error)}. Your draft is retained; refresh before saving.`;
      }
    })();
  });

  async function jumpToConflict(direction: -1 | 1, unresolvedOnly = false) {
    const eligible = chunks.filter(chunk => !unresolvedOnly || chunk.resolution === "Unresolved");
    if (!eligible.length) return;
    const ordered = direction === 1 ? eligible : [...eligible].reverse();
    const next = ordered.find(chunk => direction === 1 ? chunk.chunk_index > (activeChunk ?? -1) : chunk.chunk_index < (activeChunk ?? 0)) ?? ordered[0];
    const document = parsedDoc;
    activeChunk = next.chunk_index; blockPage = Math.floor(next.chunk_index / PAGE_SIZE); previewExpanded = false;
    await tick();
    if (parsedDoc !== document) return;
    const block = inspector?.querySelector<HTMLElement>(`[data-conflict-index="${next.chunk_index}"]`);
    block?.scrollIntoView({ block: "start", behavior: "instant" }); block?.focus({ preventScroll: true });
  }
  function setDocumentChunkResolution(document: ConflictDocument, chunkIndex: number, choice: ConflictResolutionChoice) {
    const chunk = document.segments.find(segment => segment.Conflict?.chunk_index === chunkIndex)?.Conflict;
    if (chunk) chunk.resolution = choice;
  }
  function deactivateCustomDraft(repo: string, file: string, chunkIndex: number) {
    const key = conflictDraftKey(repo, file, chunkIndex);
    const draft = customDrafts[key]; if (draft) customDrafts[key] = { ...draft, active: false };
    clearTimeout(customTimers.get(key)); customTimers.delete(key);
  }
  function setChunkResolution(chunkIndex: number, choice: ConflictResolutionChoice) {
    const repo = $repoStore.currentPath; const document = parsedDoc;
    if (!repo || !document || isSaving || document.file_path !== selectedFile) return;
    deactivateCustomDraft(repo, document.file_path, chunkIndex);
    if (typeof choice === "object") customDrafts[conflictDraftKey(repo, document.file_path, chunkIndex)] = { value: choice.Custom, active: true };
    setDocumentChunkResolution(document, chunkIndex, choice); activeChunk = chunkIndex;
    if (persistChoice()) void updatePreview(document);
  }
  function resolveAll(choice: ConflictResolutionChoice, replace = false) {
    const repo = $repoStore.currentPath; const document = parsedDoc;
    if (!repo || !document || isSaving || document.file_path !== selectedFile) return;
    for (const chunk of chunks) {
      if (!replace && choice !== "Unresolved" && chunk.resolution !== "Unresolved") continue;
      deactivateCustomDraft(repo, document.file_path, chunk.chunk_index); chunk.resolution = choice;
    }
    if (persistChoice()) void updatePreview(document);
  }
  function onCustomInput(chunkIndex: number, value: string) {
    const repo = $repoStore.currentPath; const document = parsedDoc;
    if (!repo || !document || isSaving || selectedFile !== document.file_path) return;
    if (value.length > 1024 * 1024) { saveError = "A custom block is limited to 1 MiB. Copy larger edits to an external editor."; return; }
    const file = document.file_path; const key = conflictDraftKey(repo, file, chunkIndex);
    customDrafts[key] = { value, active: true }; activeChunk = chunkIndex;
    previewGuard?.cancel(); isPreviewing = true; resolvedPreview = null;
    setDocumentChunkResolution(document, chunkIndex, resolutionForCustomDraft(value));
    if (!persistChoice(`custom:${chunkIndex}`)) return;
    clearTimeout(customTimers.get(key));
    customTimers.set(key, setTimeout(() => {
      customTimers.delete(key);
      if ($repoStore.currentPath === repo && selectedFile === file && parsedDoc === document) void updatePreview(document);
      storageNotice = conflictSessions.warning;
    }, 250));
  }
  async function updatePreview(doc: ConflictDocument) {
    const repo = $repoStore.currentPath; const file = selectedFile;
    previewGuard?.cancel(); const guard = createAsyncGuard(); previewGuard = guard;
    isPreviewing = true; resolvedPreview = null;
    try {
      const res = await invoke<string>("cmd_preview_conflict", { document: $state.snapshot(doc) });
      if (!guard.isLive() || $repoStore.currentPath !== repo || selectedFile !== file || selectedFile !== doc.file_path) return;
      previewError = null; resolvedPreview = res;
    } catch (err) {
      if (guard.isLive() && $repoStore.currentPath === repo && selectedFile === file) { resolvedPreview = null; previewError = formatError(err); }
    } finally { if (guard.isLive()) isPreviewing = false; }
  }
  function travel(direction: "undo" | "redo") {
    if (!draft || isSaving) return;
    const next = conflictSessions.travel(draft.repo, draft.snapshot.file_path, direction);
    if (next) { applyDraft(next); editRevision += 1; if (parsedDoc) void updatePreview(parsedDoc); }
  }
  function chooseWhole(choice: WholeFileChoice) {
    if (!draft || isSaving) return;
    persistChoice(null, wholeChoice === choice ? null : choice);
  }
  onMount(() =>
    registerViewScope({
      scope: "view:conflicts",
      getRoot: () => pageRoot,
      requireTargetInRoot: true,
      handlers: {
        "conflicts.save": () => {
          if (inProposalMode) return false;
          if (canSave) void saveResolved();
          return true;
        },
        "conflicts.next": (event) => {
          if (inProposalMode) {
            void jumpToProposalConflict(1, event.shiftKey);
            return true;
          }
          void jumpToConflict(1, event.shiftKey);
          return true;
        },
        "conflicts.prev": (event) => {
          if (inProposalMode) {
            void jumpToProposalConflict(-1, event.shiftKey);
            return true;
          }
          void jumpToConflict(-1, event.shiftKey);
          return true;
        },
      },
    }),
  );

  function handleKeys(event: KeyboardEvent) {
    if (event.defaultPrevented || !(event.target instanceof Node) || !pageRoot?.contains(event.target)) return;
    if (event.isComposing) return;
    const editing = event.target instanceof HTMLElement && (event.target.matches("input,textarea") || event.target.isContentEditable);
    // Textareas retain their native undo/redo; toolbar history is for choices (OS Edit shortcut).
    if (!editing && (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "z") {
      event.preventDefault();
      if (inProposalMode) travelProposal(event.shiftKey ? "redo" : "undo");
      else travel(event.shiftKey ? "redo" : "undo");
    }
  }
  async function discardRetained(file: string) {
    const repo = $repoStore.currentPath; if (!repo || isSaving) return;
    if (!await askConfirm({ title: "Discard retained conflict draft?", message: `This removes the retained choices and recovery copies for ${file}. Files on disk are unchanged.`, confirmLabel: "Discard draft", cancelLabel: "Keep draft" })) return;
    conflictSessions.discard(repo, file); sessionVersion += 1; if (file === selectedFile) retryRevision += 1;
  }
  async function copyRecovery(value: unknown) {
    sourceNotice = await copyText(JSON.stringify(value, null, 2)) ? "Draft recovery copied." : "Couldn't copy the recovery. Select and copy the displayed text.";
  }
  function reapplyLatestRecovery() {
    if (!draft || !parsedDoc || isSaving) return;
    const previous = draft.recovery.at(-1);
    const recovered = previous ? materializeResolution(previous) : null;
    if (!recovered || !sameConflictSource(parsedDoc, recovered)) {
      sourceNotice = "The previous source differs. Compare the retained version and copy the custom replacements you want to keep.";
      return;
    }
    customDrafts = {};
    parsedDoc = adoptResolutions($state.snapshot(parsedDoc), recovered);
    if (!persistChoice()) return;
    sourceNotice = "Matching previous choices reapplied. Review the preview before saving.";
    void updatePreview(parsedDoc);
  }
  async function saveResolved() {
    const repo = $repoStore.currentPath; const file = selectedFile; const document = parsedDoc;
    if (!file || !repo || !draft || !canSave) return;
    if (document && document.file_path !== file) return;
    if (document) flushCustomDrafts(document, repo, file, customDrafts);
    const request: ConflictSaveRequest = {
      file_path: file, revision: draft.pending?.revision ?? draft.snapshot.revision,
      choice: pendingStage ? "StageOnly" : wholeChoice ?? { Chunks: chunks.map(chunk => $state.snapshot(chunk.resolution)) },
    };
    const saveRevision = editRevision;
    const savedState = $state.snapshot(draft.state);
    saveGuard?.cancel(); const guard = createAsyncGuard(); saveGuard = guard;
    isSaving = true; saveError = null;
    try {
      const outcome = await editorFileSaveQueue.run(fileSaveKey(repo, file), async () => {
        const result = await invoke<Guarded<ConflictSaveOutcome>>("cmd_save_conflict", { repoPath: repo, request });
        harnessStore.recordVerdict(result.policy, repo);
        harnessStore.recordAction({ repoPath: repo, kind: "resolve", label: file, ok: result.output.staged });
        try {
          if (result.output.staged) conflictSessions.complete(repo, file, request.revision, savedState);
          else if (result.output.snapshot) conflictSessions.pending(repo, file, result.output.snapshot, request.revision, savedState);
        } catch (error) {
          result.output.message += ` Couldn't update the draft recovery. ${formatError(error)}. Refresh and inspect the saved file before another action.`;
        }
        return result.output;
      });
      if (!guard.isLive() || $repoStore.currentPath !== repo || selectedFile !== file) return;
      if (!canFinalizeConflictSave(saveRevision, editRevision)) { saveError = "A newer draft remains in memory. Review the current repository state before another save."; return; }
      if (outcome.staged) {
        if (document) clearCustomDraftsForDocument(customDrafts, repo, file, document);
        announcePolite(`Saved conflict resolution for ${file}`);
      } else {
        const pending = conflictSessions.get(repo, file); if (pending) applyDraft(pending);
        saveError = outcome.message + (outcome.recovery_path ? ` Original retained at ${outcome.recovery_path}` : "");
      }
      sessionVersion += 1;
      await repoStore.refresh(repo);
    } catch (error) {
      harnessStore.recordAction({ repoPath: repo, kind: "resolve", label: file, ok: false });
      if (guard.isLive() && $repoStore.currentPath === repo && selectedFile === file) saveError = formatError(error);
    } finally {
      if (guard.isLive()) isSaving = false;
      // A completed save still refreshes its repository after the view unmounts.
      if (!guard.isLive()) void repoStore.refresh(repo);
    }
  }
  async function reviewStaged(path: string) {
    const repo = $repoStore.currentPath; if (!repo) return;
    reviewGuard?.cancel(); const guard = createAsyncGuard(); reviewGuard = guard;
    reviewPath = path; reviewDiff = null; reviewError = null; reviewLoading = true;
    try { const result = await invoke<DiffPayload>("cmd_get_file_diff", { repoPath: repo, filePath: path, isStaged: true, ignoreWhitespace: false }); if (guard.isLive() && $repoStore.currentPath === repo) reviewDiff = result; }
    catch (error) { if (guard.isLive()) reviewError = formatError(error); }
    finally { if (guard.isLive()) reviewLoading = false; }
  }
  function toggleBulkPath(path: string) {
    if (selectedBulkPaths.includes(path)) {
      selectedBulkPaths = selectedBulkPaths.filter(item => item !== path);
    } else {
      selectedBulkPaths = [...selectedBulkPaths, path];
    }
  }
  function toggleSelectAllVisible() {
    if (allVisibleSelected) {
      const visibleSet = new Set(visibleFiles.map(file => file.path));
      selectedBulkPaths = selectedBulkPaths.filter(path => !visibleSet.has(path));
    } else {
      const merged = new Set(selectedBulkPaths);
      for (const file of visibleFiles) merged.add(file.path);
      selectedBulkPaths = [...merged];
    }
  }
  async function openExternalMergetool(filePath: string | null) {
    const repo = $repoStore.currentPath;
    if (!repo || !filePath || isLaunchingMergetool) return;
    isLaunchingMergetool = true;
    mergetoolError = null;
    mergetoolNotice = null;
    try {
      const result = await launchMergetool(repo, filePath);
      harnessStore.recordVerdict(result.policy, repo);
      harnessStore.recordAction({ repoPath: repo, kind: "resolve", label: `${filePath} (${result.output})`, ok: true });
      mergetoolNotice = `Launched ${result.output} for ${filePath}. Save in the external tool, then refresh the source.`;
    } catch (error) {
      harnessStore.recordAction({ repoPath: repo, kind: "resolve", label: filePath, ok: false });
      mergetoolError = formatError(error);
    } finally {
      isLaunchingMergetool = false;
    }
  }
  async function runBulkResolve(targets: string[], side: BulkResolveSide) {
    const repo = $repoStore.currentPath;
    if (!repo || targets.length === 0 || isBulkResolving || isSaving) return;
    const sideLabel = side === "Ours" ? "Ours (current)" : "Theirs (incoming)";
    const countLabel = `${targets.length} file${targets.length === 1 ? "" : "s"}`;
    const confirmed = await askConfirm({
      title: `Resolve ${countLabel} as ${sideLabel}?`,
      message: `This will resolve and stage ${countLabel} using ${sideLabel}. An undo snapshot will be recorded before modifying any files.`,
      confirmLabel: `Resolve as ${side}`,
      cancelLabel: "Cancel",
    });
    if (!confirmed) return;

    isBulkResolving = true;
    bulkError = null;
    bulkNotice = null;
    try {
      const result = await bulkResolveConflicts(repo, targets, side);
      harnessStore.recordVerdict(result.policy, repo);
      const outcome = result.output;
      harnessStore.recordAction({
        repoPath: repo,
        kind: "resolve",
        label: `Bulk ${side} (${outcome.resolved.length}/${targets.length})`,
        ok: outcome.failed.length === 0,
      });
      for (const path of outcome.resolved) {
        conflictSessions.discard(repo, path);
      }
      const resolvedSet = new Set(outcome.resolved);
      selectedBulkPaths = selectedBulkPaths.filter(path => !resolvedSet.has(path));
      sessionVersion += 1;
      await repoStore.refresh(repo);
      if (outcome.resolved.length > 0) {
        bulkNotice = `Resolved ${outcome.resolved.length} file${outcome.resolved.length === 1 ? "" : "s"} as ${side}. Undo snapshot recorded at ${outcome.op_snapshot_ref}.`;
        announcePolite(`Resolved ${outcome.resolved.length} conflicted ${outcome.resolved.length === 1 ? "file" : "files"} as ${side}`);
      }
      if (outcome.failed.length > 0) {
        bulkError = outcome.failed.map(item => `${item.path}: ${item.error}`).join(" · ");
      }
    } catch (error) {
      harnessStore.recordAction({ repoPath: repo, kind: "resolve", label: `Bulk ${side}`, ok: false });
      bulkError = formatError(error);
    } finally {
      isBulkResolving = false;
    }
  }
  const reviewedRepository = $derived(
    JSON.stringify([$currentRepoPath, $currentRepoPath ? $contentRevisions[$currentRepoPath] : null]),
  );
  let proposalItems = $state<ProposalSummary[]>([]);
  let proposalPanelOpen = $state(false);
  let selectedProposalRef = $state("");
  // Raw: a loaded proposal is only ever replaced, never edited in place.
  let proposalSnapshot = $state.raw<ProposalSessionSnapshot | null>(null);
  let proposalTargetBranch = $state("");
  let proposalChoices = $state<Record<string, ProposalResolutionChoiceInput>>({});
  // Raw: every edit commits a new record (see `commitProposalState`).
  let proposalFileStates = $state.raw<Record<string, ProposalFileEditState>>({});
  let proposalSelectedFile = $state<string | null>(null);
  let proposalFileFilter = $state("");
  let proposalCustomDrafts = $state<ConflictCustomDrafts>({});
  let proposalPreview = $state<string | null>(null);
  let proposalPreviewError = $state<string | null>(null);
  let proposalPreviewing = $state(false);
  let proposalActiveChunk = $state<number | null>(null);
  let proposalBlockPage = $state(0);
  let proposalPreviewExpanded = $state(false);
  let proposalInspector = $state<HTMLDivElement>();
  let proposalLoading = $state(false);
  let proposalBuilding = $state(false);
  let proposalLanding = $state(false);
  let proposalError = $state<string | null>(null);
  let resolvedProposalTree = $state<ResolvedProposalTree | null>(null);
  let landedProposal = $state<ResolvedProposalLandOutcome | null>(null);
  let proposalLoadGuard: AsyncGuard | null = null;
  let proposalListGuard: AsyncGuard | null = null;
  let proposalPreviewGuard: AsyncGuard | null = null;
  let proposalBuildGuard: AsyncGuard | null = null;
  const proposalCustomTimers = new Map<string, ReturnType<typeof setTimeout>>();

  let inProposalMode = $derived(proposalSnapshot !== null);
  let proposalVisibleFiles = $derived(
    (proposalSnapshot?.files ?? []).filter((file) =>
      file.file_path.toLowerCase().includes(proposalFileFilter.toLowerCase()),
    ),
  );
  let activeProposalFile = $derived(
    proposalSnapshot?.files.find((file) => file.file_path === proposalSelectedFile) ??
      proposalSnapshot?.files[0] ??
      null,
  );
  let activeProposalState = $derived(
    activeProposalFile ? proposalFileStates[activeProposalFile.file_path] : undefined,
  );
  let activeProposalStatus = $derived(
    activeProposalFile ? evaluateProposalFileResolution(activeProposalFile, activeProposalState) : null,
  );
  let activeProposalDoc = $derived(
    activeProposalFile ? materializeProposalDocument(activeProposalFile, activeProposalState) : null,
  );
  let activeProposalChunks = $derived(
    activeProposalDoc?.segments.flatMap((segment) => (segment.Conflict ? [segment.Conflict] : [])) ?? [],
  );
  let activeProposalRemaining = $derived(
    activeProposalChunks.filter((chunk) => chunk.resolution === "Unresolved").length,
  );
  let activeProposalResolvedCount = $derived(activeProposalChunks.length - activeProposalRemaining);
  let activeProposalDiagnostics = $derived(activeProposalDoc?.diagnostics ?? []);
  let proposalResolvedFileCount = $derived(
    (proposalSnapshot?.files ?? []).filter((file) =>
      evaluateProposalFileResolution(file, proposalFileStates[file.file_path]).resolved,
    ).length,
  );
  let allProposalFilesResolved = $derived(
    Boolean(
      proposalSnapshot &&
        proposalSnapshot.files.length > 0 &&
        proposalResolvedFileCount === proposalSnapshot.files.length,
    ),
  );
  let proposalBusy = $derived(proposalLoading || proposalBuilding || proposalLanding);

  function clearProposalTimers() {
    for (const timer of proposalCustomTimers.values()) clearTimeout(timer);
    proposalCustomTimers.clear();
  }

  /**
   * A built tree belongs to one proposal and one set of choices. Anything that
   * changes either drops it, including a build that has not returned yet.
   */
  function invalidateProposalTree() {
    proposalBuildGuard?.cancel();
    proposalBuildGuard = null;
    proposalBuilding = false;
    resolvedProposalTree = null;
    landedProposal = null;
  }

  let proposalHasEdits = $derived(
    landedProposal === null &&
      Object.values(proposalFileStates).some(proposalFileEdited),
  );

  /** Whose proposal this is; the active repository may already be the next one. */
  let proposalRepo: string | null = null;

  function rememberProposalEdits() {
    if (!proposalRepo || !proposalSnapshot) return;
    keepProposalEdits(proposalRepo, landedProposal ? null : {
      snapshot: proposalSnapshot,
      fileStates: proposalFileStates,
      customDrafts: $state.snapshot(proposalCustomDrafts),
      targetBranch: proposalTargetBranch,
      selectedFile: proposalSelectedFile,
    });
  }

  /** Shows `snap` with `states`; the choices are derived from both. */
  function openProposal(repo: string, snap: ProposalSessionSnapshot, states: Record<string, ProposalFileEditState>) {
    proposalRepo = repo;
    proposalSnapshot = snap;
    proposalFileStates = states;
    const choices: Record<string, ProposalResolutionChoiceInput> = {};
    for (const file of snap.files) {
      const { choice } = evaluateProposalFileResolution(file, states[file.file_path]);
      if (choice) choices[file.file_path] = choice;
    }
    proposalChoices = choices;
  }

  /** Reopens the edits this repository had when it, or the editor, was left. */
  function restoreProposalEdits(repo: string | null) {
    const kept = keptProposalEdits(repo);
    if (!repo || !kept) return;
    proposalPanelOpen = true;
    selectedProposalRef = kept.snapshot.proposal_ref;
    openProposal(repo, kept.snapshot, kept.fileStates);
    proposalTargetBranch = kept.targetBranch;
    proposalCustomDrafts = kept.customDrafts;
    const file = kept.selectedFile ?? kept.snapshot.files[0]?.file_path;
    if (file) selectProposalFile(file);
  }

  /** Proposal edits live only in memory, so replacing them asks first. */
  async function confirmDiscardProposalEdits(): Promise<boolean> {
    if (!proposalHasEdits) return true;
    const repo = $currentRepoPath;
    const snap = proposalSnapshot;
    const confirmed = await askConfirm({
      title: "Discard proposal edits?",
      message: "Your choices and custom text for this proposal are kept only in memory and will be lost. Files on disk are unchanged.",
      confirmLabel: "Discard edits",
      cancelLabel: "Keep editing",
    });
    return confirmed && $currentRepoPath === repo && proposalSnapshot === snap;
  }

  async function exitProposalMode() {
    if (!await confirmDiscardProposalEdits()) return;
    if (proposalRepo) keepProposalEdits(proposalRepo, null);
    resetProposalWorkspaceState();
  }

  /** Clears the view only. What {@link keepProposalEdits} holds stays. */
  function resetProposalWorkspaceState() {
    invalidateProposalTree();
    proposalRepo = null;
    proposalLoadGuard?.cancel();
    proposalPreviewGuard?.cancel();
    clearProposalTimers();
    proposalLoading = false;
    proposalSnapshot = null;
    proposalTargetBranch = "";
    proposalChoices = {};
    proposalFileStates = {};
    proposalSelectedFile = null;
    proposalFileFilter = "";
    proposalCustomDrafts = {};
    proposalPreview = null;
    proposalPreviewError = null;
    proposalPreviewing = false;
    proposalActiveChunk = null;
    proposalBlockPage = 0;
    proposalPreviewExpanded = false;
    proposalError = null;
  }

  function proposalDraftKey(file: string, chunkIndex: number): string {
    return conflictDraftKey(proposalSnapshot?.proposal_ref ?? "proposal", file, chunkIndex);
  }

  function syncProposalChoiceRecord(file: ProposalSessionFile, state: ProposalFileEditState) {
    const status = evaluateProposalFileResolution(file, state);
    const next = { ...proposalChoices };
    if (status.choice) next[file.file_path] = status.choice;
    else delete next[file.file_path];
    proposalChoices = next;
  }

  function snapshotOfProposalState(state: ProposalFileEditState): ProposalFileSnapshotState {
    return {
      mode: state.mode,
      choices: state.choices.map(copyChoice),
      custom: { ...state.custom },
      fullText: state.fullText,
      textSeen: state.textSeen,
    };
  }

  function commitProposalState(
    file: ProposalSessionFile,
    updater: (prev: ProposalFileSnapshotState) => ProposalFileSnapshotState,
    recordUndo = true,
  ): ProposalFileEditState {
    const current = proposalFileStates[file.file_path] ?? createInitialProposalFileState(file);
    const prevSnap = snapshotOfProposalState(current);
    const nextSnap = updater(prevSnap);
    const undo = recordUndo ? [...current.undo, prevSnap].slice(-MAX_PROPOSAL_HISTORY) : current.undo;
    const nextState: ProposalFileEditState = {
      ...nextSnap,
      undo,
      redo: recordUndo ? [] : current.redo,
    };
    proposalFileStates = { ...proposalFileStates, [file.file_path]: nextState };
    syncProposalChoiceRecord(file, nextState);
    invalidateProposalTree();
    rememberProposalEdits();
    return nextState;
  }

  async function updateProposalPreview(file: ProposalSessionFile, state: ProposalFileEditState | undefined) {
    const snapRef = proposalSnapshot?.proposal_ref;
    if (!snapRef || !state) {
      proposalPreview = null;
      proposalPreviewError = null;
      proposalPreviewing = false;
      return;
    }
    proposalPreviewGuard?.cancel();
    if (state.mode === "accept_proposal" || state.mode === "undecided") {
      proposalPreviewing = false;
      proposalPreviewError = null;
      proposalPreview = file.proposed_text ?? "(Binary, linked or large proposed blob: not shown)";
      return;
    }
    if (state.mode === "content") {
      proposalPreviewing = false;
      proposalPreviewError = null;
      proposalPreview = state.fullText;
      return;
    }
    if (state.mode === "ours" || state.mode === "theirs") {
      const stageNum = state.mode === "ours" ? 2 : 3;
      const stage = file.snapshot.stages.find((s) => s.stage === stageNum);
      proposalPreviewing = false;
      proposalPreviewError = null;
      proposalPreview = stage ? (stage.text ?? `(Binary or large ${state.mode} blob)`) : "(File deleted on this side)";
      return;
    }
    const doc = materializeProposalDocument(file, state);
    if (!doc) {
      proposalPreviewing = false;
      proposalPreviewError = null;
      proposalPreview = null;
      return;
    }
    const guard = createAsyncGuard();
    proposalPreviewGuard = guard;
    proposalPreviewing = true;
    proposalPreviewError = null;
    try {
      const res = await invoke<string>("cmd_preview_conflict", { document: doc });
      if (!guard.isLive() || proposalSnapshot?.proposal_ref !== snapRef || activeProposalFile?.file_path !== file.file_path) return;
      proposalPreview = res;
      proposalPreviewError = null;
    } catch (err) {
      if (guard.isLive() && proposalSnapshot?.proposal_ref === snapRef && activeProposalFile?.file_path === file.file_path) {
        proposalPreview = null;
        proposalPreviewError = formatError(err);
      }
    } finally {
      if (guard.isLive()) proposalPreviewing = false;
    }
  }

  function selectProposalFile(filePath: string) {
    if (!proposalSnapshot) return;
    const file = proposalSnapshot.files.find((f) => f.file_path === filePath);
    if (!file) return;
    proposalSelectedFile = filePath;
    const state = proposalFileStates[filePath];
    const doc = materializeProposalDocument(file, state);
    const fileChunks = doc?.segments.flatMap((s) => (s.Conflict ? [s.Conflict] : [])) ?? [];
    proposalActiveChunk = fileChunks.find((c) => c.resolution === "Unresolved")?.chunk_index ?? fileChunks[0]?.chunk_index ?? null;
    proposalBlockPage = Math.floor((proposalActiveChunk ?? 0) / PAGE_SIZE);
    proposalPreviewExpanded = false;
    void updateProposalPreview(file, state);
  }

  function setProposalMode(file: ProposalSessionFile, mode: ProposalFileMode) {
    if (proposalBusy) return;
    if (mode === "accept_proposal" && !canAcceptProposal(file)) return;
    if (mode === "content" && !proposalTextEditable(file)) return;
    const nextState = commitProposalState(file, (prev) => {
      // The box keeps whatever it held, including a deliberate empty. Only a
      // box that never held real text takes the hunk preview on screen.
      if (mode === "content" && prev.mode === "chunks" && !prev.textSeen && prev.fullText === "" && proposalPreview !== null && !proposalPreviewing) {
        return { ...prev, mode, fullText: proposalPreview, textSeen: true };
      }
      return { ...prev, mode };
    });
    void updateProposalPreview(file, nextState);
  }

  function proposalCustomText(file: ProposalSessionFile, chunk: ConflictChunk): string {
    const state = proposalFileStates[file.file_path];
    const saved = state?.custom[String(chunk.chunk_index)];
    return saved ?? (typeof chunk.resolution === "object" ? chunk.resolution.Custom : "");
  }

  function setProposalChunkResolution(file: ProposalSessionFile, chunkIndex: number, choice: ConflictResolutionChoice) {
    if (proposalBusy) return;
    const key = proposalDraftKey(file.file_path, chunkIndex);
    clearTimeout(proposalCustomTimers.get(key));
    proposalCustomTimers.delete(key);
    if (typeof choice === "object") {
      proposalCustomDrafts[key] = { value: choice.Custom, active: true };
    } else if (proposalCustomDrafts[key]) {
      proposalCustomDrafts[key] = { ...proposalCustomDrafts[key], active: false };
    }
    const nextState = commitProposalState(file, (prev) => {
      const choices = [...prev.choices];
      choices[chunkIndex] = choice;
      const custom = { ...prev.custom };
      if (typeof choice === "object") custom[String(chunkIndex)] = choice.Custom;
      return { ...prev, mode: "chunks", choices, custom };
    });
    proposalActiveChunk = chunkIndex;
    void updateProposalPreview(file, nextState);
  }

  function resolveAllProposalChunks(file: ProposalSessionFile, choice: ConflictResolutionChoice, replace = false) {
    if (proposalBusy) return;
    const nextState = commitProposalState(file, (prev) => {
      const choices = prev.choices.map((existing, idx) => {
        if (!replace && choice !== "Unresolved" && existing !== "Unresolved") return existing;
        const key = proposalDraftKey(file.file_path, idx);
        clearTimeout(proposalCustomTimers.get(key));
        proposalCustomTimers.delete(key);
        if (proposalCustomDrafts[key]) proposalCustomDrafts[key] = { ...proposalCustomDrafts[key], active: false };
        return choice;
      });
      return { ...prev, mode: "chunks", choices };
    });
    void updateProposalPreview(file, nextState);
  }

  function onProposalCustomChunkInput(file: ProposalSessionFile, chunkIndex: number, value: string) {
    if (proposalBusy) return;
    if (value.length > 1024 * 1024) {
      proposalError = "A custom block is limited to 1 MiB. Edit larger files in whole-file custom text mode.";
      return;
    }
    const key = proposalDraftKey(file.file_path, chunkIndex);
    proposalCustomDrafts[key] = { value, active: true };
    proposalActiveChunk = chunkIndex;
    const nextState = commitProposalState(file, (prev) => {
      const choices = [...prev.choices];
      choices[chunkIndex] = { Custom: value };
      return { ...prev, mode: "chunks", choices, custom: { ...prev.custom, [String(chunkIndex)]: value } };
    });
    proposalPreviewGuard?.cancel();
    proposalPreviewing = true;
    clearTimeout(proposalCustomTimers.get(key));
    proposalCustomTimers.set(
      key,
      setTimeout(() => {
        proposalCustomTimers.delete(key);
        if (activeProposalFile?.file_path === file.file_path) {
          void updateProposalPreview(file, proposalFileStates[file.file_path] ?? nextState);
        }
      }, 250),
    );
  }

  function onProposalFullTextInput(file: ProposalSessionFile, value: string) {
    if (proposalBusy) return;
    const nextState = commitProposalState(file, (prev) => ({
      ...prev,
      mode: "content",
      fullText: restoreLineEndings(prev.fullText, value, proposalUsesCrlf(file)),
    }));
    void updateProposalPreview(file, nextState);
  }

  function seedProposalFullText(file: ProposalSessionFile, source: "ours" | "theirs" | "proposed") {
    if (proposalBusy) return;
    const text = proposalSeedText(file, source);
    if (text === null) return;
    const nextState = commitProposalState(file, (prev) => ({
      ...prev,
      mode: "content",
      fullText: text,
      textSeen: true,
    }));
    void updateProposalPreview(file, nextState);
  }

  function travelProposal(direction: "undo" | "redo") {
    const file = activeProposalFile;
    if (!file || proposalBusy) return;
    const current = proposalFileStates[file.file_path];
    if (!current) return;
    const sourceStack = direction === "undo" ? [...current.undo] : [...current.redo];
    const target = sourceStack.pop();
    if (!target) return;
    const currentSnap = snapshotOfProposalState(current);
    const otherStack = direction === "undo" ? [...current.redo, currentSnap] : [...current.undo, currentSnap];
    const nextState: ProposalFileEditState = {
      ...target,
      undo: direction === "undo" ? sourceStack : otherStack.slice(-MAX_PROPOSAL_HISTORY),
      redo: direction === "undo" ? otherStack.slice(-MAX_PROPOSAL_HISTORY) : sourceStack,
    };
    proposalFileStates = { ...proposalFileStates, [file.file_path]: nextState };
    syncProposalChoiceRecord(file, nextState);
    invalidateProposalTree();
    rememberProposalEdits();
    void updateProposalPreview(file, nextState);
  }

  async function jumpToProposalConflict(direction: -1 | 1, unresolvedOnly = false) {
    const eligible = activeProposalChunks.filter((chunk) => !unresolvedOnly || chunk.resolution === "Unresolved");
    if (!eligible.length) return;
    const ordered = direction === 1 ? eligible : [...eligible].reverse();
    const next =
      ordered.find((chunk) =>
        direction === 1
          ? chunk.chunk_index > (proposalActiveChunk ?? -1)
          : chunk.chunk_index < (proposalActiveChunk ?? 0),
      ) ?? ordered[0];
    proposalActiveChunk = next.chunk_index;
    proposalBlockPage = Math.floor(next.chunk_index / PAGE_SIZE);
    proposalPreviewExpanded = false;
    await tick();
    const block = proposalInspector?.querySelector<HTMLElement>(`[data-conflict-index="${next.chunk_index}"]`);
    block?.scrollIntoView({ block: "start", behavior: "instant" });
    block?.focus({ preventScroll: true });
  }

  async function refreshProposalRefs(surfaceError = false) {
    const repo = $currentRepoPath;
    proposalListGuard?.cancel();
    if (!repo) {
      proposalItems = [];
      return;
    }
    const guard = createAsyncGuard();
    proposalListGuard = guard;
    try {
      const report = await listConflictProposals(repo);
      if (!guard.isLive() || $currentRepoPath !== repo) return;
      proposalItems = report.proposals ?? [];
      if (!selectedProposalRef && proposalItems.length > 0) {
        selectedProposalRef = proposalItems[0].ref_name;
      }
    } catch (e) {
      if (surfaceError && guard.isLive() && $currentRepoPath === repo) {
        proposalError = formatError(e);
      }
    }
  }

  async function inspectProposal(refOverride?: string) {
    const repo = $currentRepoPath;
    const targetRef = (refOverride ?? selectedProposalRef).trim();
    if (!repo || !targetRef) return;
    if (proposalLanding) {
      proposalError = "This proposal is still landing. Load another one when it finishes.";
      return;
    }
    if (!await confirmDiscardProposalEdits()) return;
    if ($currentRepoPath !== repo || proposalLanding) return;
    proposalLoadGuard?.cancel();
    proposalPreviewGuard?.cancel();
    clearProposalTimers();
    invalidateProposalTree();
    const guard = createAsyncGuard();
    proposalLoadGuard = guard;
    proposalLoading = true;
    proposalError = null;
    try {
      const snap = await loadConflictProposal(repo, targetRef);
      if (!guard.isLive() || $currentRepoPath !== repo) return;
      keepProposalEdits(repo, null);
      proposalTargetBranch = snap.target_branch ?? "";
      proposalFileFilter = "";
      proposalCustomDrafts = {};
      const nextStates = Object.fromEntries(
        snap.files.map((file) => [file.file_path, createInitialProposalFileState(file)]),
      );
      openProposal(repo, snap, nextStates);
      const firstUnresolved = snap.files.find((f) => !evaluateProposalFileResolution(f, nextStates[f.file_path]).resolved);
      const initialFile = firstUnresolved ?? snap.files[0] ?? null;
      proposalSelectedFile = initialFile?.file_path ?? null;
      if (initialFile) {
        selectProposalFile(initialFile.file_path);
      } else {
        proposalPreview = null;
      }
    } catch (e) {
      if (!guard.isLive() || $currentRepoPath !== repo) return;
      proposalError = formatError(e);
      reportPanelError("conflict", e);
    } finally {
      if (guard.isLive()) proposalLoading = false;
    }
  }

  async function buildProposalTree() {
    const repo = $currentRepoPath;
    const snap = proposalSnapshot;
    if (!repo || !snap) return;
    const resolutions = buildProposalResolutionsPayload(snap, proposalFileStates);
    if (!resolutions) {
      proposalError = "Resolve every file without conflict markers before building the ODB tree.";
      return;
    }
    invalidateProposalTree();
    const guard = createAsyncGuard();
    proposalBuildGuard = guard;
    proposalBuilding = true;
    proposalError = null;
    try {
      const built = await buildResolvedProposalTree(repo, {
        proposal_ref: snap.proposal_ref,
        expected_proposal_commit_oid: snap.proposal_commit_oid,
        target_tip_oid: snap.tip_oid,
        resolutions,
      });
      if (guard.isLive()) resolvedProposalTree = built;
    } catch (e) {
      if (!guard.isLive()) return;
      proposalError = formatError(e);
      reportPanelError("conflict", e);
    } finally {
      if (guard.isLive()) proposalBuilding = false;
    }
  }

  async function verifyAndLandProposal() {
    const repo = $currentRepoPath;
    const snap = proposalSnapshot;
    const targetBranch = proposalTargetBranch.trim();
    if (!repo || !snap || !targetBranch) return;
    const states = proposalFileStates;
    const resolutions = buildProposalResolutionsPayload(snap, states);
    if (!resolutions) {
      proposalError = "Resolve every file without conflict markers before verifying and landing.";
      return;
    }
    proposalLanding = true;
    proposalError = null;
    landedProposal = null;
    try {
      const outcome = await landResolvedProposal(repo, {
        proposal_ref: snap.proposal_ref,
        target_branch: targetBranch,
        expected_proposal_commit_oid: snap.proposal_commit_oid,
        expected_target_tip_oid: snap.tip_oid,
        tree_oid: resolvedProposalTree?.tree_oid ?? null,
        resolutions,
        resolver: snap.resolver || null,
        requested_by: snap.requested_by || null,
        commit_message: null,
      });
      if (proposalSnapshot === snap) landedProposal = outcome;
      // Landed, also when the reader has left. Edits made since are not in it.
      lastLanding.set({ states, outcome });
      if (keptProposalEdits(repo)?.fileStates === states) keepProposalEdits(repo, null);
      await Promise.all([refreshProposalRefs(false), repoStore.refresh(repo)]);
    } catch (e) {
      if (proposalSnapshot === snap) proposalError = formatError(e);
      reportPanelError("conflict", e);
    } finally {
      proposalLanding = false;
    }
  }

  $effect(() => {
    const landed = $lastLanding;
    if (landed && landed.states === proposalFileStates) landedProposal = landed.outcome;
  });

  untrack(() => restoreProposalEdits($currentRepoPath));
  repoScope(() => $currentRepoPath, (repo) => {
    rememberProposalEdits();
    proposalListGuard?.cancel();
    proposalItems = [];
    selectedProposalRef = "";
    resetProposalWorkspaceState();
    restoreProposalEdits(repo);
  });

  $effect(() => {
    void reviewedRepository;
    untrack(() => {
      reviewGuard?.cancel(); reviewPath = null; reviewDiff = null; reviewError = null; reviewLoading = false;
      recoveryFile = null; recoveryVersion = 0;
      void refreshProposalRefs(false);
    });
  });

  $effect(() => {
    const requestedRef = $conflictsProposalRequest;
    const repo = $currentRepoPath;
    if (!requestedRef || !repo) return;
    untrack(() => {
      const refName = takeConflictsProposalRef();
      if (!refName) return;
      proposalPanelOpen = true;
      selectedProposalRef = refName;
      // Coming back to a proposal with edits continues it.
      if (proposalHasEdits && proposalSnapshot?.proposal_ref === refName) return;
      void inspectProposal(refName);
    });
  });
</script>

<svelte:window onkeydown={handleKeys} />
<div class="resolve-page bg-background" bind:this={pageRoot}>
  <header class="page-heading">
    <div class="heading-copy">
      <span class="heading-icon"><GitMerge size={19} /></span>
      <div>
        <h2>{inProposalMode ? "Resolve Pure-ODB proposal" : "Resolve conflicts"}</h2>
        <p>{inProposalMode ? "Edit conflict hunks or custom text in memory without touching your working tree or index." : "Compare changes, choose what to keep, then stage each file."}</p>
      </div>
    </div>
    {#if inProposalMode && proposalSnapshot}
      <span class="file-count" data-testid="proposal-progress-count">{proposalResolvedFileCount}/{proposalSnapshot.files.length} proposal file{proposalSnapshot.files.length === 1 ? "" : "s"} resolved</span>
    {:else if conflictedFiles.length > 0}
      <span class="file-count">{conflictedFiles.length} file{conflictedFiles.length === 1 ? "" : "s"} to resolve</span>
    {/if}
  </header>
  {#if storageNotice}<div class="source-notice" role="status">{storageNotice}</div>{/if}
  <details class="recovery-panel" data-testid="odb-proposal-panel" bind:open={proposalPanelOpen}>
    <summary>Pure-ODB conflict proposals{#if proposalItems.length > 0} · {proposalItems.length}{/if}</summary>
    <div class="mt-2 flex flex-col gap-2">
      <div class="flex flex-wrap items-center gap-1.5">
        {#if proposalItems.length > 0}
          <select
            class="gp-select"
            aria-label="Conflict proposal"
            data-testid="proposal-ref-select"
            bind:value={selectedProposalRef}
          >
            {#each proposalItems as item (item.ref_name)}
              <option value={item.ref_name}>
                {item.requested_by} · {item.resolver} · {item.ref_name}
              </option>
            {/each}
          </select>
        {/if}
        <input
          type="text"
          class="gp-field min-w-56 flex-1 font-mono text-meta"
          data-testid="proposal-ref-input"
          bind:value={selectedProposalRef}
          aria-label="Proposal ref"
          placeholder="refs/gitpulse/proposals/…"
        />
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="proposal-refresh-btn"
          onclick={() => void refreshProposalRefs(true)}
        >Refresh refs</button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          data-testid="proposal-load-btn"
          disabled={!selectedProposalRef.trim() || proposalLoading || proposalLanding}
          onclick={() => void inspectProposal()}
        >{proposalLoading ? "Loading…" : "Load proposal"}</button>
      </div>
      {#if proposalError}
        <div class="source-notice" role="alert" data-testid="proposal-error">{proposalError}</div>
      {/if}
      {#if proposalSnapshot}
        <div data-testid="proposal-snapshot" class="flex flex-col gap-2 rounded-md border border-edgeSoft p-2">
          <div class="flex flex-wrap items-center justify-between gap-2 text-meta">
            <span><strong>{proposalSnapshot.proposal_ref}</strong> · resolver: {proposalSnapshot.resolver} · by: {proposalSnapshot.requested_by}</span>
            <span class="flex items-center gap-2 font-mono text-textMuted">
              <span data-testid="proposal-target-branch">target {proposalTargetBranch || "unset"}</span>
              <span>tip {proposalSnapshot.tip_oid.slice(0, 8)}</span>
              <span>{proposalResolvedFileCount}/{proposalSnapshot.files.length} resolved</span>
            </span>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            {#if !proposalSnapshot.target_branch}
              <input
                type="text"
                class="gp-field w-44 font-mono text-meta"
                data-testid="proposal-target-branch-input"
                bind:value={proposalTargetBranch}
                aria-label="Target branch"
                placeholder="Target branch (e.g. main)"
              />
            {/if}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="proposal-build-tree-btn"
              disabled={!allProposalFilesResolved || proposalBuilding || proposalLanding}
              title={allProposalFilesResolved ? "Build a Pure-ODB resolved tree without touching the working tree" : "Resolve every file without conflict markers first"}
              onclick={() => void buildProposalTree()}
            >{proposalBuilding ? "Building ODB tree…" : "Build resolved ODB tree"}</button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              data-testid="proposal-verify-land-btn"
              disabled={!allProposalFilesResolved || proposalLanding || proposalBuilding || !proposalTargetBranch.trim()}
              title={allProposalFilesResolved ? "Verify in scratch and land onto target branch" : "Resolve every file without conflict markers first"}
              onclick={() => void verifyAndLandProposal()}
            >{proposalLanding ? "Verifying & landing…" : "Verify & Land"}</button>
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              data-testid="proposal-exit-btn"
              disabled={proposalBusy}
              onclick={() => void exitProposalMode()}
            >Exit proposal mode</button>
          </div>
        </div>
      {/if}
      {#if resolvedProposalTree}
        <div class="source-notice" role="status" data-testid="proposal-resolved-tree">
          Resolved ODB tree <code>{resolvedProposalTree.tree_oid}</code> ({resolvedProposalTree.resolved_files.length} file{resolvedProposalTree.resolved_files.length === 1 ? "" : "s"}).
        </div>
      {/if}
      {#if landedProposal}
        <div class="source-notice" role="status" data-testid="proposal-landed-outcome">
          Landed commit <code>{landedProposal.landed_oid}</code> onto <code>{landedProposal.target_branch}</code> ·
          {landedProposal.green_ref_advanced ? "green ref advanced" : "green ref not advanced"}{#if landedProposal.green_ref_note} ({landedProposal.green_ref_note}){/if}.{#if landedProposal.scan_note} <span class="text-warn">{landedProposal.scan_note}</span>{/if}
        </div>
      {/if}
    </div>
  </details>
  {#if !inProposalMode && retained.some(item => item.recoveryCount || !conflictedFiles.some(file => file.path === item.file))}
    <details class="recovery-panel" bind:open={recoveryOpen}><summary>Draft recovery · retained choices</summary>
      {#if recoveryOpen}<div class="recovery-list">
        {#each retained.filter(item => item.recoveryCount || !conflictedFiles.some(file => file.path === item.file)) as item (item.file)}
          <button class="gp-btn" data-variant="ghost" data-size="sm" aria-pressed={recoveryFile === item.file} onclick={() => { recoveryFile = item.file; recoveryVersion = Math.max(0, item.recoveryCount - 1); }}>{item.file} · {item.recoveryCount || 1} retained version{item.recoveryCount > 1 ? "s" : ""}</button>
        {/each}
        {#if recoveryDraft}
          <p>These choices belong to an earlier source or operation. Compare them with the current file before copying a custom replacement.</p>
          <select class="gp-select" aria-label="Retained source version" bind:value={recoveryVersion}>{#each recoveryVersions as version, index}<option value={index}>Version {index + 1} · {version.snapshot.revision.slice(0, 12)}</option>{/each}</select>
          {#if recoveryText.length > 250_000}<p role="status">Showing 250,000 of {recoveryText.length.toLocaleString()} characters. Copy this version for the complete recovery.</p>{/if}
          <pre class="source-code">{recoveryText.slice(0, 250_000)}</pre>
          <button class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => copyRecovery(recoveryVersions[recoveryVersion])}>Copy recovery version</button>
          {#if recoveryFile === selectedFile && recoveryDraft.recovery.length}<button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving} onclick={reapplyLatestRecovery}>Reapply latest matching draft</button>{/if}
          <button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving} onclick={() => recoveryFile && discardRetained(recoveryFile)}>Discard retained draft</button>
        {/if}
      </div>{/if}
    </details>
  {/if}
  {#if !inProposalMode && (operationState.operation || operationState.probeFailed)}
    <div class="operation" inert={isSaving}><OperationBanner {operationState} /></div>
  {/if}
  {#if !inProposalMode}
  {#if conflictedFiles.length === 0}
    <EmptyState icon={Check} title={parked ? "All conflicts resolved" : "No merge conflicts"}
      hint={parked ? "Review the staged changes below, then continue the operation above." : "No conflicted files are listed in this repository."} />
    {#if parked}
      <section class="staged-review" aria-label="Final staged review"><h3>Review staged changes</h3><p>Includes all staged files in this repository.</p>
        <div class="review-files">{#each conflictStatuses.filter(file => file.is_staged) as file (file.path)}<button class="gp-btn" data-variant="ghost" data-size="sm" aria-pressed={reviewPath === file.path} onclick={() => reviewStaged(file.path)}>{file.path}</button>{/each}</div>
        {#if reviewLoading}<p role="status">Loading staged diff…</p>{:else if reviewError}<p role="alert">{reviewError}</p><button class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => reviewPath && reviewStaged(reviewPath)}>Try again</button>
        {:else if reviewDiff}{#if reviewDiff.truncated}<p role="status">Partial staged diff: {reviewDiff.truncation_reason ?? "the display limit was reached"}. Review the complete diff in Git before continuing.</p>{/if}<pre class="source-code">{reviewDiff.text || "No textual changes for this file. Check its status and Git mode."}</pre>{/if}
      </section>
    {/if}
  {:else}
    <div class="resolve-workspace">
      <aside class="file-rail gp-float-card" aria-label="Conflicted files">
        <div class="rail-heading"><span>Files to resolve</span><span>{conflictedFiles.length}</span></div>
        <label class="file-search"><Search size={13} /><input type="search" placeholder="Filter files…" aria-label="Filter conflicted files" bind:value={fileFilter} /></label>
        <div class="rail-select-bar">
          <Checkbox
            label="Select all"
            checked={allVisibleSelected}
            indeterminate={selectedBulkCount > 0 && !allVisibleSelected}
            disabled={isSaving || isBulkResolving || visibleFiles.length === 0}
            testId="bulk-select-all"
            onchange={() => toggleSelectAllVisible()}
          />
          {#if selectedBulkCount > 0}<span class="rail-selected-count">{selectedBulkCount} selected</span>{/if}
        </div>
        <nav class="file-list" aria-label="Choose a conflicted file">
          {#each visibleFiles as file (file.path)}
            {@const saved = retained.find(item => item.file === file.path)}
            <div class="file-item" class:current={selectedFile === file.path}>
              <span class="file-check">
                <Checkbox
                  ariaLabel={`Select ${file.path} for bulk resolution`}
                  checked={selectedBulkPaths.includes(file.path)}
                  disabled={isSaving || isBulkResolving}
                  onchange={() => toggleBulkPath(file.path)}
                />
              </span>
              <button class="file-row" class:current={selectedFile === file.path} disabled={isSaving || isBulkResolving}
                aria-current={selectedFile === file.path ? "true" : undefined} title={file.path}
                onclick={() => selectedFile = file.path}>
                <FileCode2 size={15} />
                <span class="file-name"><strong>{file.path.split("/").pop()}</strong><small>{file.path.includes("/") ? file.path.slice(0, file.path.lastIndexOf("/")) : "Repository root"}</small></span>
                {#if saved}<small>{saved.pending ? "Stage pending" : saved.whole ? "Side chosen" : `${saved.resolved}/${saved.total}`}</small>{:else}<span class="file-dot" aria-hidden="true"></span><span class="sr-only">Unmerged</span>{/if}
              </button>
            </div>
          {/each}
          {#if visibleFiles.length === 0}<p class="rail-empty">No matching files.<button class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => fileFilter = ""}>Clear filter</button></p>{/if}
        </nav>
        <div class="rail-bulk-actions" role="group" aria-label="Bulk conflict resolution">
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" data-testid="bulk-selected-ours"
            disabled={selectedBulkCount === 0 || isSaving || isBulkResolving}
            onclick={() => void runBulkResolve(selectedBulkPaths, "Ours")}>Resolve selected as Ours</button>
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" data-testid="bulk-selected-theirs"
            disabled={selectedBulkCount === 0 || isSaving || isBulkResolving}
            onclick={() => void runBulkResolve(selectedBulkPaths, "Theirs")}>Resolve selected as Theirs</button>
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" data-testid="bulk-remaining-ours"
            disabled={conflictedFiles.length === 0 || isSaving || isBulkResolving}
            onclick={() => void runBulkResolve(conflictedFiles.map(file => file.path), "Ours")}>Resolve remaining as Ours</button>
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" data-testid="bulk-remaining-theirs"
            disabled={conflictedFiles.length === 0 || isSaving || isBulkResolving}
            onclick={() => void runBulkResolve(conflictedFiles.map(file => file.path), "Theirs")}>Resolve remaining as Theirs</button>
        </div>
        <p class="rail-note">Drafts survive view changes. {platformChord("⌘S", "Ctrl+S", $hostPlatform.os)} saves; Alt ↑/↓ navigates. Add Shift to skip resolved blocks.</p>
      </aside>
      <section class="editor-main" aria-label="Conflict resolution editor">
        <div class="file-toolbar">
          <div class="file-title"><FileCode2 size={15} /><span title={selectedFile ?? ""}>{selectedFile}</span></div>
          <select class="gp-select mobile-file-select" aria-label="Conflicted file" bind:value={selectedFile} disabled={isSaving}>
            {#each conflictedFiles as file (file.path)}<option value={file.path}>{file.path}</option>{/each}
          </select>
          <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" data-testid="toolbar-mergetool-btn"
            disabled={!selectedFile || isSaving || isBulkResolving || isLaunchingMergetool}
            title={mergetoolTooltip}
            onclick={() => void openExternalMergetool(selectedFile)}>
            <ExternalLink size={13} />Open in external merge tool
          </button>
          <button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving || isLoading} onclick={() => retryRevision += 1} title="Re-read and compare the source; retains previous drafts">Refresh source</button>
          <button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving || autoResolveLoading || autoResolveApplying || conflictedFiles.length === 0} onclick={previewAutoResolveAll} title="Preview deterministic Tier 1 and Tier 2 auto-resolution across all conflicted files">
            {#if autoResolveLoading}<Loader2 size={13} class="animate-spin" />{/if}
            {autoResolveLoading ? "Scanning conflicts…" : "Auto-resolve all"}
          </button>
          <button onclick={saveResolved} disabled={!canSave}
            class="gp-btn shrink-0" data-variant="success" data-size="md" title={hasUnresolved ? "Resolve every block in this file before saving" : "Write the resolved file and stage it"}>
            {#if isSaving}<Loader2 size={14} class="animate-spin" />{:else}<Check size={14} />{/if}
            {isSaving ? "Saving & staging…" : pendingStage ? "Stage file again" : wholeChoice === "WorkingTree" ? "Stage working file" : "Save & stage file"}
          </button>
        </div>
        {#if saveError}<div class="error-notice" role="alert"><AlertTriangle size={14} /><span>{saveError}</span></div>{/if}
        {#if bulkError}<div class="error-notice" role="alert" data-testid="bulk-error"><AlertTriangle size={14} /><span>{bulkError}</span></div>{/if}
        {#if mergetoolError}<div class="error-notice" role="alert" data-testid="mergetool-error"><AlertTriangle size={14} /><span>{mergetoolError}</span></div>{/if}
        {#if bulkNotice}<div class="source-notice" role="status" data-testid="bulk-notice"><span>{bulkNotice}</span></div>{/if}
        {#if mergetoolNotice}<div class="source-notice" role="status" data-testid="mergetool-notice"><span>{mergetoolNotice}</span></div>{/if}
        {#if sourceNotice}<div class="source-notice" role="status"><AlertTriangle size={14} /><span>{sourceNotice}</span></div>{/if}
        {#if autoResolveError}<div class="error-notice" role="alert"><AlertTriangle size={14} /><span>{autoResolveError}</span></div>{/if}
        {#if singleAutoPreview}
          <section class="auto-resolve-review" aria-label="Single-file auto-resolve preview">
            <div class="auto-resolve-header">
              <div>
                <strong>{singleAutoPreview.file_path}</strong>
                {#if singleAutoPreview.resolved}
                  <span class="tier-badge">{resolutionTierLabel(singleAutoPreview.tier)}</span>
                {:else}
                  <span class="tier-badge unresolved">Fail-closed</span>
                {/if}
              </div>
              <div class="auto-resolve-actions">
                {#if singleAutoPreview.resolved && singleAutoPreview.resolved_text !== null}
                  <button class="gp-btn" data-variant="success" data-size="sm" disabled={isSaving} onclick={applySingleAutoResolve}>Apply & stage file</button>
                {/if}
                <button class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => singleAutoPreview = null}>Dismiss</button>
              </div>
            </div>
            {#if singleAutoPreview.resolved && singleAutoPreview.resolved_text !== null}
              <pre class="source-code auto-resolve-preview-code">{singleAutoPreview.resolved_text}</pre>
            {:else if singleAutoPreview.reason}
              <p class="auto-resolve-reason">{singleAutoPreview.reason}</p>
            {/if}
          </section>
        {/if}
        {#if autoResolveReport}
          <section class="auto-resolve-review" aria-label="Batch auto-resolve review">
            <div class="auto-resolve-header">
              <div>
                <strong>Auto-resolve summary</strong>
                <span class="auto-resolve-summary">{summarizeAutoResolveOutcome(autoResolveReport)}</span>
              </div>
              <div class="auto-resolve-actions">
                {#if !autoResolveReport.apply && autoResolveReport.resolved_count > 0}
                  <button class="gp-btn" data-variant="success" data-size="sm" disabled={autoResolveApplying || isSaving} onclick={confirmAutoResolveAll}>
                    {#if autoResolveApplying}<Loader2 size={13} class="animate-spin" />{/if}
                    {autoResolveApplying ? "Applying & staging…" : `Confirm & stage ${autoResolveReport.resolved_count} resolved file${autoResolveReport.resolved_count === 1 ? "" : "s"}`}
                  </button>
                {/if}
                <button class="gp-btn" data-variant="ghost" data-size="sm" disabled={autoResolveApplying} onclick={() => { autoResolveReport = null; autoResolveError = null; }}>Dismiss</button>
              </div>
            </div>
            <ul class="auto-resolve-list">
              {#each autoResolveReport.files as entry (entry.file_path)}
                <li class="auto-resolve-row" class:is-unresolved={!entry.resolved}>
                  <span class="auto-resolve-path">{entry.file_path}</span>
                  {#if entry.resolved}
                    <span class="tier-badge">{resolutionTierLabel(entry.tier)}</span>
                    {#if entry.staged}
                      <span class="auto-resolve-state staged">Staged</span>
                    {:else if entry.reason}
                      <span class="auto-resolve-reason">{entry.reason}</span>
                    {/if}
                  {:else}
                    <span class="tier-badge unresolved">Unresolved</span>
                    <span class="auto-resolve-reason">{entry.reason ?? "Requires manual resolution"}</span>
                  {/if}
                </li>
              {/each}
            </ul>
          </section>
        {/if}
        {#if draft && !isLoading && !loadError}
          <div class="whole-file-actions">
            {#if hasResolution(draft)}<button class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => draft && copyRecovery({ snapshot: draft.snapshot, state: draft.state })}>Copy current draft</button>{/if}
            <details open={!parsedDoc || Boolean(wholeChoice)}><summary>Whole-file resolution {wholeChoice ? "· side chosen" : ""}</summary>
              <p>{draft.snapshot.reason ?? "A complete side replaces this file, including changes outside the text conflict blocks. Git modes and binary bytes are preserved."}</p>
              <div class="whole-choices">{#each ["Ours", "Theirs"] as side (side)}
                {@const stage = draft.snapshot.stages.find(stage => stage.stage === (side === "Ours" ? 2 : 3))}
                <button class="gp-btn" disabled={isSaving || Boolean(stage && stage.size > 16 * 1024 * 1024)} aria-pressed={wholeChoice === side} onclick={() => chooseWhole(side === "Ours" ? "Ours" : "Theirs")}>
                  {side === "Ours" ? "Use current file" : "Use incoming file"}{stage ? ` · ${stage.mode} · ${stage.size.toLocaleString()} bytes` : " · keep deletion"}
                </button>
              {/each}
                <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" data-testid="fallback-mergetool-btn"
                  disabled={!selectedFile || isSaving || isBulkResolving || isLaunchingMergetool}
                  title={mergetoolTooltip}
                  onclick={() => void openExternalMergetool(selectedFile)}>
                  <ExternalLink size={13} />Open in external merge tool
                </button>
              </div>
              {#if !mergetoolConfig.configured}
                <p class="mergetool-hint">No external merge tool configured. Run <code>git config merge.tool &lt;tool&gt;</code> to enable one-click launch.</p>
              {/if}
              {#if wholeChoice && wholeChoice !== "WorkingTree"}
                {@const selected = draft.snapshot.stages.find(stage => stage.stage === (wholeChoice === "Ours" ? 2 : 3))}
                <p role="status">{selected ? `Selected ${wholeChoice === "Ours" ? "current" : "incoming"} Git object ${selected.oid}. This complete side will replace the working file.` : "The selected side deleted this path. Saving will keep the deletion."}</p>
                {#if selected?.text !== null && selected?.text !== undefined}<pre class="source-code">{selected.text || "(Empty file)"}</pre>{/if}
              {/if}
            </details>
            {#if chunks.length === 0 && diagnostics.length === 0 && draft.snapshot.worktree_mode !== "160000"}<button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving} aria-pressed={wholeChoice === "WorkingTree"} onclick={() => chooseWhole("WorkingTree")}>Use the working file resolved externally</button>{/if}
            {#if wholeChoice === "WorkingTree"}<p role="status">Working file selected. Staging preserves the bytes and file type loaded with this source.</p>{/if}
          </div>
          {#if diagnostics.length}<div class="error-notice" role="alert"><span>{diagnostics.join(" · ")}. Repair these markers externally and refresh the source, or choose a complete side.</span></div>{/if}
        {/if}
        {#if isLoading}
          <div class="editor-state" role="status"><Skeleton variant="code-lines" count={6} class="max-w-md" /><h3>Loading conflicts…</h3><p>Reading the selected file.</p></div>
        {:else if loadError}
          <div class="editor-state" role="alert"><AlertTriangle size={24} /><h3>Couldn't load this file</h3><p>{loadError}</p><button class="gp-btn" data-size="md" onclick={() => retryRevision += 1}><RotateCcw size={13} />Try again</button></div>
        {:else if parsedDoc}
          <div class="resolution-toolbar">
            <div class="progress-copy" role="status"><span class:all-resolved={!hasUnresolved}>{resolvedCount} / {chunks.length} resolved</span><progress max={Math.max(1, chunks.length)} value={resolvedCount} aria-label="Conflicts resolved in this file"></progress></div>
            <div class="chunk-navigation" role="group" aria-label="Conflict navigation">
              <button class="gp-icon-btn" data-size="sm" title="Previous conflict" aria-label="Previous conflict" disabled={chunks.length === 0} onclick={() => jumpToConflict(-1)}><ChevronUp size={14} /></button>
              <button class="gp-icon-btn" data-size="sm" title="Next conflict" aria-label="Next conflict" disabled={chunks.length === 0} onclick={() => jumpToConflict(1)}><ChevronDown size={14} /></button>
              <button class="gp-btn" data-variant="ghost" data-size="sm" disabled={remaining === 0} onclick={() => jumpToConflict(1, true)}>Next unresolved <span>{remaining}</span></button>
            </div>
            <button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving || !draft?.undo.length} onclick={() => travel("undo")}>Undo</button>
            <button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving || !draft?.redo.length} onclick={() => travel("redo")}>Redo</button>
            <details class="bulk-actions"><summary>Resolve all…</summary><div class="bulk-menu gp-menu" style="z-index: {LAYERS.STICKY}">
              <p>Applies to unresolved blocks. Existing choices are preserved.</p>
              <button class="gp-menu-item" disabled={isSaving || singleAutoLoading} onclick={previewAutoResolveCurrentFile}>Auto-resolve this file (preview)</button>
              <button class="gp-menu-item" disabled={isSaving || autoResolveLoading || autoResolveApplying} onclick={previewAutoResolveAll}>Auto-resolve all conflicted files…</button>
              <button class="gp-menu-item" disabled={isSaving} onclick={() => resolveAll("AcceptOurs")}>Accept all current (ours)</button>
              <button class="gp-menu-item" disabled={isSaving} onclick={() => resolveAll("AcceptTheirs")}>Accept all incoming (theirs)</button>
              <button class="gp-menu-item" disabled={isSaving} onclick={() => resolveAll("Unresolved")}>Reset all choices</button>
              <button class="gp-menu-item" disabled={isSaving} onclick={() => resolveAll("AcceptOurs", true)}>Replace every choice with current</button>
              <button class="gp-menu-item" disabled={isSaving} onclick={() => resolveAll("AcceptTheirs", true)}>Replace every choice with incoming</button>
            </div></details>
          </div>
          {#if operationState.operation?.kind === "Rebase" || operationState.operation?.kind === "RebaseApply"}
            <p class="rebase-note">During a rebase, Current is the branch being rebased onto; Incoming is the commit being replayed. Check the labels below.</p>
          {/if}
          {#if chunks.length > PAGE_SIZE}<div class="resolution-toolbar"><span>Showing conflicts {blockPage * PAGE_SIZE + 1}–{Math.min(chunks.length, (blockPage + 1) * PAGE_SIZE)} of {chunks.length}</span><button class="gp-btn" data-variant="ghost" data-size="sm" disabled={blockPage === 0} onclick={() => blockPage -= 1}>Previous blocks</button><button class="gp-btn" data-variant="ghost" data-size="sm" disabled={(blockPage + 1) * PAGE_SIZE >= chunks.length} onclick={() => blockPage += 1}>Next blocks</button></div>{/if}
          <div class="editor-panes" class:preview-expanded={previewExpanded}>
            <div class="conflict-inspector" bind:this={inspector}>
              {#if chunks.length === 0}<div class="source-notice">No text conflict blocks were found. Review the file result carefully before staging; this may be a conflict resolved outside Waylode.</div>{/if}
              {#each parsedDoc.segments.filter(segment => segment.Conflict ? Math.floor(segment.Conflict.chunk_index / PAGE_SIZE) === blockPage : blockPage === 0) as segment, segmentIndex (segmentIndex)}
                {#if segment.Conflict}
                  {@const chunk = segment.Conflict}
                  {@const ancestor = chunk.base_content ?? chunk.stage_base}
                  <section class="conflict-block" class:active-block={activeChunk === chunk.chunk_index} class:resolved-block={chunk.resolution !== "Unresolved"}
                    data-conflict-index={chunk.chunk_index} tabindex="-1" aria-label={`Conflict ${chunk.chunk_index + 1}`}>
                    <div class="block-heading">
                      <div><strong>Conflict {chunk.chunk_index + 1}</strong><span class="line-range">Lines {chunk.start_line}–{chunk.end_line}</span></div>
                      <div><span class="choice-status" class:resolved={chunk.resolution !== "Unresolved"}>{#if chunk.resolution !== "Unresolved"}<Check size={12} />{/if}{resolutionLabel(chunk.resolution)}</span>
                        <button class="gp-icon-btn" data-size="sm" title="Reset this conflict" aria-label={`Reset conflict ${chunk.chunk_index + 1}`} disabled={isSaving || chunk.resolution === "Unresolved"} onclick={() => setChunkResolution(chunk.chunk_index, "Unresolved")}><RotateCcw size={12} /></button></div>
                    </div>
                    <ConflictComparison {chunk} disabled={isSaving} choose={(choice) => setChunkResolution(chunk.chunk_index, choice)} />
                    {#if ancestor !== undefined && ancestor !== null}<details class="base-context"><summary>Common ancestor</summary><pre class="source-code">{ancestor || "(Empty ancestor)"}</pre></details>{/if}
                    <details class="custom-resolution" open={typeof chunk.resolution === "object"}>
                      <summary>Custom resolution <span>Write the exact replacement</span></summary>
                      <div class="custom-body"><textarea class="gp-field-multi" rows={4} maxlength={1024 * 1024} aria-label={`Custom resolution for conflict ${chunk.chunk_index + 1}`} placeholder="Type the exact content this conflict should resolve to…" disabled={isSaving}
                        value={customText(chunk)} oninput={(event) => onCustomInput(chunk.chunk_index, event.currentTarget.value)}></textarea>
                        <div class="custom-footer"><span>Empty content removes this block. Reset clears your choice.</span><button class="gp-btn" data-variant="ghost" data-size="sm" disabled={isSaving} onclick={() => setChunkResolution(chunk.chunk_index, { Custom: "" })}>Use empty resolution</button></div>
                      </div>
                    </details>
                  </section>
                {:else if segment.Normal !== undefined && segment.Normal !== ""}
                  <details class="unchanged-context"><summary>Unchanged context <span>{segment.Normal.split("\n").length} lines</span></summary><pre class="source-code">{segment.Normal}</pre></details>
                {/if}
              {/each}
            </div>
            <section class="result-pane" aria-label="Resolved file preview">
              <div class="result-heading"><div><span class="eyebrow">File result</span><strong>Resolved preview</strong></div><button class="gp-btn" data-variant="ghost" data-size="sm" aria-pressed={previewExpanded} onclick={() => previewExpanded = !previewExpanded}>{previewExpanded ? "Split view" : "Expand"}</button></div>
              <p class="result-description">{wholeChoice ? "A whole-file choice is selected above. This block preview is retained for comparison." : diagnostics.length ? "Malformed markers block text resolution." : hasUnresolved ? "Unresolved blocks still include conflict markers." : "Review this result, then save and stage the file."}</p>
              {#if isPreviewing}<div class="preview-state" role="status">Updating preview…</div>
              {:else if previewError}<div class="error-notice" role="alert"><span>Couldn't update the preview. {previewError}</span><button class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => parsedDoc && updatePreview(parsedDoc)}>Try again</button></div>
              {:else if resolvedPreview === ""}<div class="preview-state">Empty file — this resolution removes all content.</div>
              {:else if resolvedPreview !== null}<div class="result-code" role="textbox" aria-readonly="true" aria-multiline="true" tabindex="0" aria-label="Resolved file content">{resolvedPreview}</div>{/if}
              <div class="result-footer"><span>{parsedDoc.crlf ? "Contains CRLF" : "LF"} · {parsedDoc.trailing_newline ? "Final newline" : "No final newline"}</span><span>{isPreviewing ? "Updating…" : previewError ? "Preview unavailable" : hasUnresolved ? `${remaining} remaining` : "Ready to stage"}</span></div>
            </section>
          </div>
        {/if}
      </section>
    </div>
  {/if}
  {:else if proposalSnapshot}
    <div class="resolve-workspace" data-testid="proposal-workspace">
      <aside class="file-rail gp-float-card" aria-label="Proposal conflicted files" data-testid="proposal-file-rail">
        <div class="rail-heading"><span>Proposal files</span><span>{proposalResolvedFileCount}/{proposalSnapshot.files.length}</span></div>
        <label class="file-search"><Search size={13} /><input type="search" placeholder="Filter proposal files…" aria-label="Filter proposal files" bind:value={proposalFileFilter} /></label>
        <nav class="file-list" aria-label="Choose a proposal file">
          {#each proposalVisibleFiles as pfile (pfile.file_path)}
            {@const fstate = proposalFileStates[pfile.file_path]}
            {@const fstatus = evaluateProposalFileResolution(pfile, fstate)}
            <div class="file-item" class:current={activeProposalFile?.file_path === pfile.file_path} data-testid="proposal-file-row">
              <button
                type="button"
                class="file-row"
                class:current={activeProposalFile?.file_path === pfile.file_path}
                disabled={proposalBusy}
                aria-current={activeProposalFile?.file_path === pfile.file_path ? "true" : undefined}
                title={pfile.file_path}
                onclick={() => selectProposalFile(pfile.file_path)}
              >
                <FileCode2 size={15} />
                <span class="file-name">
                  <strong>{pfile.file_path.split("/").pop()}</strong>
                  <small>{pfile.file_path.includes("/") ? pfile.file_path.slice(0, pfile.file_path.lastIndexOf("/")) : "Repository root"}</small>
                </span>
                <span class="proposal-file-badge" class:resolved={fstatus.resolved} data-testid="proposal-file-badge">{fstatus.badge}</span>
              </button>
            </div>
          {/each}
          {#if proposalVisibleFiles.length === 0}
            <p class="rail-empty">No matching files.<button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => proposalFileFilter = ""}>Clear filter</button></p>
          {/if}
        </nav>
        <p class="rail-note">Pure-ODB mode: edits stay in memory and never modify your working tree or index. Alt ↑/↓ navigates hunks.</p>
      </aside>
      <section class="editor-main" aria-label="Proposal conflict resolution editor">
        {#if activeProposalFile && activeProposalState && activeProposalStatus}
          <div class="file-toolbar" data-testid="proposal-file-toolbar">
            <div class="file-title">
              <FileCode2 size={15} />
              <span title={activeProposalFile.file_path}>{activeProposalFile.file_path}</span>
              <span class="tier-badge">Pure-ODB</span>
            </div>
            <select
              class="gp-select mobile-file-select"
              aria-label="Proposal conflicted file"
              value={activeProposalFile.file_path}
              disabled={proposalBusy}
              onchange={(event) => selectProposalFile(event.currentTarget.value)}
            >
              {#each proposalSnapshot.files as pfile (pfile.file_path)}
                <option value={pfile.file_path}>{pfile.file_path}</option>
              {/each}
            </select>
            <div class="proposal-mode-tabs" role="group" aria-label="File resolution mode">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="proposal-choice-accept"
                disabled={proposalBusy || !canAcceptProposal(activeProposalFile)}
                aria-pressed={activeProposalState.mode === "accept_proposal"}
                title={describeProposedFile(activeProposalFile)}
                onclick={() => setProposalMode(activeProposalFile, "accept_proposal")}
              >Accept proposal</button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="proposal-choice-chunks"
                disabled={proposalBusy || !activeProposalDoc || activeProposalDiagnostics.length > 0 || activeProposalChunks.length === 0}
                aria-pressed={activeProposalState.mode === "chunks"}
                title={activeProposalDoc && activeProposalDiagnostics.length === 0 && activeProposalChunks.length > 0 ? "Resolve each conflict hunk individually" : "No parseable conflict hunks; use Custom full-file text, Ours, or Theirs"}
                onclick={() => setProposalMode(activeProposalFile, "chunks")}
              >Hunk editor</button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="proposal-choice-content"
                disabled={proposalBusy || !proposalTextEditable(activeProposalFile)}
                aria-pressed={activeProposalState.mode === "content"}
                title={proposalTextEditable(activeProposalFile) ? "Edit the full file text directly and submit ConflictFileChoice::Content" : "A submodule or symbolic link cannot be replaced with text"}
                onclick={() => setProposalMode(activeProposalFile, "content")}
              >Custom text</button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="proposal-choice-ours"
                disabled={proposalBusy}
                aria-pressed={activeProposalState.mode === "ours"}
                onclick={() => setProposalMode(activeProposalFile, "ours")}
              >Ours</button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="proposal-choice-theirs"
                disabled={proposalBusy}
                aria-pressed={activeProposalState.mode === "theirs"}
                onclick={() => setProposalMode(activeProposalFile, "theirs")}
              >Theirs</button>
            </div>
          </div>

          {#if activeProposalStatus.reason}
            <div class="source-notice" role="status" data-testid="proposal-file-status">
              <AlertTriangle size={14} /><span>{activeProposalStatus.reason}</span>
            </div>
          {/if}

          {#if activeProposalState.mode === "chunks" && activeProposalDoc}
            <div class="resolution-toolbar">
              <div class="progress-copy" role="status">
                <span class:all-resolved={activeProposalRemaining === 0 && activeProposalChunks.length > 0}>{activeProposalResolvedCount} / {activeProposalChunks.length} resolved</span>
                <progress max={Math.max(1, activeProposalChunks.length)} value={activeProposalResolvedCount} aria-label="Proposal conflicts resolved in this file"></progress>
              </div>
              <div class="chunk-navigation" role="group" aria-label="Proposal conflict navigation">
                <button type="button" class="gp-icon-btn" data-size="sm" title="Previous conflict" aria-label="Previous conflict" disabled={activeProposalChunks.length === 0} onclick={() => void jumpToProposalConflict(-1)}><ChevronUp size={14} /></button>
                <button type="button" class="gp-icon-btn" data-size="sm" title="Next conflict" aria-label="Next conflict" disabled={activeProposalChunks.length === 0} onclick={() => void jumpToProposalConflict(1)}><ChevronDown size={14} /></button>
                <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={activeProposalRemaining === 0} onclick={() => void jumpToProposalConflict(1, true)}>Next unresolved <span>{activeProposalRemaining}</span></button>
              </div>
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy || activeProposalState.undo.length === 0} onclick={() => travelProposal("undo")}>Undo</button>
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy || activeProposalState.redo.length === 0} onclick={() => travelProposal("redo")}>Redo</button>
              <details class="bulk-actions"><summary>Resolve all…</summary><div class="bulk-menu gp-menu" style="z-index: {LAYERS.STICKY}">
                <p>Applies to unresolved blocks. Existing choices are preserved.</p>
                <button type="button" class="gp-menu-item" disabled={proposalBusy} onclick={() => resolveAllProposalChunks(activeProposalFile, "AcceptOurs")}>Accept all current (ours)</button>
                <button type="button" class="gp-menu-item" disabled={proposalBusy} onclick={() => resolveAllProposalChunks(activeProposalFile, "AcceptTheirs")}>Accept all incoming (theirs)</button>
                <button type="button" class="gp-menu-item" disabled={proposalBusy} onclick={() => resolveAllProposalChunks(activeProposalFile, "Unresolved")}>Reset all choices</button>
                <button type="button" class="gp-menu-item" disabled={proposalBusy} onclick={() => resolveAllProposalChunks(activeProposalFile, "AcceptOurs", true)}>Replace every choice with current</button>
                <button type="button" class="gp-menu-item" disabled={proposalBusy} onclick={() => resolveAllProposalChunks(activeProposalFile, "AcceptTheirs", true)}>Replace every choice with incoming</button>
              </div></details>
            </div>
            {#if activeProposalChunks.length > PAGE_SIZE}
              <div class="resolution-toolbar">
                <span>Showing conflicts {proposalBlockPage * PAGE_SIZE + 1}–{Math.min(activeProposalChunks.length, (proposalBlockPage + 1) * PAGE_SIZE)} of {activeProposalChunks.length}</span>
                <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBlockPage === 0} onclick={() => proposalBlockPage -= 1}>Previous blocks</button>
                <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={(proposalBlockPage + 1) * PAGE_SIZE >= activeProposalChunks.length} onclick={() => proposalBlockPage += 1}>Next blocks</button>
              </div>
            {/if}
            <div class="editor-panes" class:preview-expanded={proposalPreviewExpanded}>
              <div class="conflict-inspector" bind:this={proposalInspector}>
                {#each activeProposalDoc.segments.filter((segment) => segment.Conflict ? Math.floor(segment.Conflict.chunk_index / PAGE_SIZE) === proposalBlockPage : proposalBlockPage === 0) as segment, segmentIndex (segmentIndex)}
                  {#if segment.Conflict}
                    {@const chunk = segment.Conflict}
                    <section
                      class="conflict-block"
                      class:active-block={proposalActiveChunk === chunk.chunk_index}
                      class:resolved-block={chunk.resolution !== "Unresolved"}
                      data-conflict-index={chunk.chunk_index}
                      tabindex="-1"
                      aria-label={`Proposal conflict ${chunk.chunk_index + 1}`}
                    >
                      <div class="block-heading">
                        <div><strong>Conflict {chunk.chunk_index + 1}</strong><span class="line-range">Lines {chunk.start_line}–{chunk.end_line}</span></div>
                        <div>
                          <span class="choice-status" class:resolved={chunk.resolution !== "Unresolved"}>{#if chunk.resolution !== "Unresolved"}<Check size={12} />{/if}{resolutionLabel(chunk.resolution)}</span>
                          <button type="button" class="gp-icon-btn" data-size="sm" title="Reset this conflict" aria-label={`Reset conflict ${chunk.chunk_index + 1}`} disabled={proposalBusy || chunk.resolution === "Unresolved"} onclick={() => setProposalChunkResolution(activeProposalFile, chunk.chunk_index, "Unresolved")}><RotateCcw size={12} /></button>
                        </div>
                      </div>
                      <ConflictComparison {chunk} disabled={proposalBusy} choose={(choice) => setProposalChunkResolution(activeProposalFile, chunk.chunk_index, choice)} />
                      {#if chunk.base_content !== undefined && chunk.base_content !== null}
                        <details class="base-context"><summary>Common ancestor</summary><pre class="source-code">{chunk.base_content || "(Empty ancestor)"}</pre></details>
                      {/if}
                      <details class="custom-resolution" open={typeof chunk.resolution === "object"}>
                        <summary>Custom resolution <span>Write the exact replacement</span></summary>
                        <div class="custom-body">
                          <textarea
                            class="gp-field-multi"
                            rows={4}
                            maxlength={1024 * 1024}
                            aria-label={`Custom resolution for proposal conflict ${chunk.chunk_index + 1}`}
                            placeholder="Type the exact content this conflict should resolve to…"
                            disabled={proposalBusy}
                            value={proposalCustomText(activeProposalFile, chunk)}
                            oninput={(event) => onProposalCustomChunkInput(activeProposalFile, chunk.chunk_index, event.currentTarget.value)}
                          ></textarea>
                          <div class="custom-footer">
                            <span>Empty content removes this block. Reset clears your choice.</span>
                            <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy} onclick={() => setProposalChunkResolution(activeProposalFile, chunk.chunk_index, { Custom: "" })}>Use empty resolution</button>
                          </div>
                        </div>
                      </details>
                    </section>
                  {:else if segment.Normal !== undefined && segment.Normal !== ""}
                    <details class="unchanged-context"><summary>Unchanged context <span>{segment.Normal.split("\n").length} lines</span></summary><pre class="source-code">{segment.Normal}</pre></details>
                  {/if}
                {/each}
              </div>
              <section class="result-pane" aria-label="Proposal resolved file preview">
                <div class="result-heading"><div><span class="eyebrow">Pure-ODB result</span><strong>Resolved preview</strong></div><button type="button" class="gp-btn" data-variant="ghost" data-size="sm" aria-pressed={proposalPreviewExpanded} onclick={() => proposalPreviewExpanded = !proposalPreviewExpanded}>{proposalPreviewExpanded ? "Split view" : "Expand"}</button></div>
                <p class="result-description">{activeProposalStatus.resolved ? "All hunks resolved without conflict markers." : activeProposalStatus.reason ?? "Unresolved blocks still include conflict markers."}</p>
                {#if proposalPreviewing}<div class="preview-state" role="status">Updating preview…</div>
                {:else if proposalPreviewError}<div class="error-notice" role="alert"><span>Couldn't update the preview. {proposalPreviewError}</span><button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => void updateProposalPreview(activeProposalFile, activeProposalState)}>Try again</button></div>
                {:else if proposalPreview === ""}<div class="preview-state">Empty file — this resolution removes all content.</div>
                {:else if proposalPreview !== null}<div class="result-code" role="textbox" aria-readonly="true" aria-multiline="true" tabindex="0" aria-label="Resolved proposal file content">{proposalPreview}</div>{/if}
                <div class="result-footer"><span>{activeProposalDoc.crlf ? "Contains CRLF" : "LF"} · {activeProposalDoc.trailing_newline ? "Final newline" : "No final newline"}</span><span>{proposalPreviewing ? "Updating…" : proposalPreviewError ? "Preview unavailable" : activeProposalStatus.resolved ? "Ready for ODB tree" : `${activeProposalRemaining} remaining`}</span></div>
              </section>
            </div>
          {:else if activeProposalState.mode === "content"}
            <div class="resolution-toolbar">
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy || activeProposalState.undo.length === 0} onclick={() => travelProposal("undo")}>Undo</button>
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy || activeProposalState.redo.length === 0} onclick={() => travelProposal("redo")}>Redo</button>
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy || proposalSeedText(activeProposalFile, "proposed") === null} title={proposalSeedText(activeProposalFile, "proposed") === null ? proposalSeedUnavailable(activeProposalFile, "proposed") : undefined} onclick={() => seedProposalFullText(activeProposalFile, "proposed")}>Load proposed</button>
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy || proposalSeedText(activeProposalFile, "ours") === null} title={proposalSeedText(activeProposalFile, "ours") === null ? proposalSeedUnavailable(activeProposalFile, "ours") : undefined} onclick={() => seedProposalFullText(activeProposalFile, "ours")}>Load ours</button>
              <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={proposalBusy || proposalSeedText(activeProposalFile, "theirs") === null} title={proposalSeedText(activeProposalFile, "theirs") === null ? proposalSeedUnavailable(activeProposalFile, "theirs") : undefined} onclick={() => seedProposalFullText(activeProposalFile, "theirs")}>Load theirs</button>
              <span class="choice-status" class:resolved={activeProposalStatus.resolved}>{activeProposalStatus.resolved ? "Marker-free · submits Content" : activeProposalStatus.reason}</span>
            </div>
            <div class="editor-panes" class:preview-expanded={proposalPreviewExpanded}>
              <div class="conflict-inspector proposal-content-pane">
                <p class="result-description">Edit the complete file text below. Useful when conflict markers are malformed or edits are needed outside conflict blocks.</p>
                <textarea
                  class="gp-field-multi proposal-full-editor"
                  data-testid="proposal-full-text-editor"
                  aria-label={`Full-file custom text for ${activeProposalFile.file_path}`}
                  disabled={proposalBusy}
                  value={activeProposalState.fullText}
                  oninput={(event) => onProposalFullTextInput(activeProposalFile, event.currentTarget.value)}
                ></textarea>
              </div>
              <section class="result-pane" aria-label="Proposal custom text preview">
                <div class="result-heading"><div><span class="eyebrow">Pure-ODB result</span><strong>Custom text preview</strong></div><button type="button" class="gp-btn" data-variant="ghost" data-size="sm" aria-pressed={proposalPreviewExpanded} onclick={() => proposalPreviewExpanded = !proposalPreviewExpanded}>{proposalPreviewExpanded ? "Split view" : "Expand"}</button></div>
                <p class="result-description">{activeProposalStatus.resolved ? "Marker-free custom text will be submitted as ConflictFileChoice::Content." : activeProposalStatus.reason}</p>
                {#if activeProposalState.fullText === ""}<div class="preview-state">{activeProposalStatus.resolved ? "Empty file — this resolution removes all content." : activeProposalStatus.reason}</div>
                {:else}<div class="result-code" role="textbox" aria-readonly="true" aria-multiline="true" tabindex="0" aria-label="Custom proposal file preview">{activeProposalState.fullText}</div>{/if}
                <div class="result-footer"><span>Custom full-file content</span><span>{activeProposalStatus.resolved ? "Ready for ODB tree" : activeProposalStatus.badge}</span></div>
              </section>
            </div>
          {:else}
            {@const selectedStage = activeProposalState.mode === "ours" ? activeProposalFile.snapshot.stages.find((s) => s.stage === 2) : activeProposalState.mode === "theirs" ? activeProposalFile.snapshot.stages.find((s) => s.stage === 3) : null}
            <div class="editor-panes" class:preview-expanded={proposalPreviewExpanded}>
              <div class="conflict-inspector">
                <div class="whole-file-actions rounded-md border border-edgeSoft">
                  {#if activeProposalState.mode === "accept_proposal" || activeProposalState.mode === "undecided"}
                    <strong>{activeProposalState.mode === "undecided" ? "Choose a version for this file" : "Accepting the proposed version"}</strong>
                    <p data-testid="proposal-accept-explanation">{describeProposedFile(activeProposalFile)}</p>
                  {:else}
                    <strong>Using whole-file {activeProposalState.mode === "ours" ? "current (ours)" : "incoming (theirs)"} stage</strong>
                    <p>{selectedStage ? `Git object ${selectedStage.oid.slice(0, 12)} · mode ${selectedStage.mode} · ${selectedStage.size.toLocaleString()} bytes.` : "This side deleted the file; landing will keep the deletion."}</p>
                  {/if}
                </div>
              </div>
              <section class="result-pane" aria-label="Proposal selected resolution preview">
                <div class="result-heading"><div><span class="eyebrow">Pure-ODB result</span><strong>{activeProposalStatus.badge}</strong></div><button type="button" class="gp-btn" data-variant="ghost" data-size="sm" aria-pressed={proposalPreviewExpanded} onclick={() => proposalPreviewExpanded = !proposalPreviewExpanded}>{proposalPreviewExpanded ? "Split view" : "Expand"}</button></div>
                <p class="result-description">Read-only preview of the Pure-ODB blob that will be written to the resolved tree.</p>
                {#if proposalPreview === ""}<div class="preview-state">(Empty file)</div>
                {:else if proposalPreview !== null}<div class="result-code" role="textbox" aria-readonly="true" aria-multiline="true" tabindex="0" aria-label="Selected proposal resolution preview">{proposalPreview}</div>{/if}
                <div class="result-footer"><span>{activeProposalStatus.badge}</span><span>{activeProposalStatus.resolved ? "Ready for ODB tree" : "Unresolved"}</span></div>
              </section>
            </div>
          {/if}
        {:else}
          <EmptyState icon={Check} title="No files in proposal" hint="This parked proposal does not list any conflicted files." />
        {/if}
      </section>
    </div>
  {/if}
</div>

<style>
  .resolve-page { container-type: inline-size; display: flex; flex-direction: column; height: 100%; min-height: 0; overflow: hidden; color: rgb(var(--c-text)); font-size: var(--text-xs); }
  .page-heading { display: flex; align-items: center; justify-content: space-between; gap: 16px; padding: 20px 22px 16px; flex-shrink: 0; }
  .heading-copy { display: flex; align-items: center; gap: 12px; min-width: 0; }
  .heading-icon { display: grid; place-items: center; width: 38px; height: 38px; border-radius: var(--gp-r-md); color: rgb(var(--c-accent)); background: rgb(var(--c-accent) / .1); }
  h2 { margin: 0; font-size: var(--text-lg); font-weight: 600; }
  .heading-copy p, .rail-note { margin: 4px 0 0; color: rgb(var(--c-text-muted)); font-size: var(--text-meta); line-height: 1.6; }
  .file-count { border-radius: var(--gp-r-full); padding: 6px 10px; background: rgb(var(--c-surface-hover) / .7); color: rgb(var(--c-text-muted)); white-space: nowrap; font-size: var(--text-meta); }
  .operation { padding: 0 16px 12px; }
  .whole-file-actions, .recovery-panel, .staged-review { padding: 10px 18px; background: var(--mac-fill-surface, rgb(var(--c-surface))); font-size: var(--text-meta); }
  .whole-file-actions p, .recovery-panel p, .staged-review p { color: rgb(var(--c-text-muted)); line-height: 1.6; margin: 8px 0; }
  .whole-choices, .review-files { display: flex; flex-wrap: wrap; gap: 8px; }
  .whole-choices button[aria-pressed="true"] { outline: 2px solid rgb(var(--c-accent)); }
  .whole-file-actions pre { max-height: 160px; }
  .recovery-list { overflow: auto; max-height: 220px; }
  .recovery-list pre { max-height: 140px; }
  .staged-review { flex: 1; min-height: 160px; overflow: auto; }
  .resolve-workspace { display: flex; flex: 1; min-height: 0; }
  .file-rail { width: 210px; flex-shrink: 0; display: flex; flex-direction: column; padding: 16px 10px; }
  .rail-heading { display: flex; justify-content: space-between; padding: 0 6px 12px; font-size: var(--text-meta); font-weight: 600; color: rgb(var(--c-text-muted)); }
  .file-search { display: flex; align-items: center; gap: 7px; margin: 0 3px 12px; padding: 7px 8px; border: 1px solid var(--gp-edge); border-radius: var(--gp-r-full); color: rgb(var(--c-text-muted)); }
  .file-search input { width: 100%; min-width: 0; background: transparent; outline: none; font-size: var(--text-meta); }
  .file-search:focus-within { outline: 2px solid rgb(var(--c-accent)); }
  .file-list { overflow: auto; flex: 1; }
  .rail-select-bar { display: flex; align-items: center; justify-content: space-between; gap: 6px; padding: 0 6px 8px; font-size: var(--text-micro); color: rgb(var(--c-text-muted)); }
  .rail-selected-count { font-variant-numeric: tabular-nums; color: rgb(var(--c-accent)); }
  .file-item { display: flex; align-items: center; gap: 4px; margin-bottom: 4px; border-radius: var(--gp-r-sm); }
  .file-item.current { background: rgb(var(--c-accent) / .12); }
  .file-check { margin-left: 6px; flex-shrink: 0; display: inline-flex; align-items: center; }
  .file-row { width: 100%; min-width: 0; flex: 1; display: flex; align-items: center; gap: 9px; padding: 11px 9px; border-radius: var(--gp-r-sm); text-align: left; color: rgb(var(--c-text-muted)); cursor: pointer; transition: background-color var(--gp-dur-instant) var(--gp-ease-effect); }
  .file-row:hover:not(:disabled) { background-color: rgb(var(--c-accent) / .12); }
  .file-row:disabled { opacity: .4; cursor: default; }
  .file-row.current { color: rgb(var(--c-accent)); }
  .rail-bulk-actions { display: flex; flex-direction: column; gap: 4px; padding: 10px 4px 0; }
  .rail-bulk-actions button { justify-content: flex-start; text-align: left; font-size: var(--text-micro); }
  .mergetool-hint { font-size: var(--text-micro); color: rgb(var(--c-text-muted)); margin: 6px 0 0; }
  .file-name { min-width: 0; flex: 1; }
  .file-name strong, .file-name small { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .file-name strong { font-size: var(--text-xs); color: rgb(var(--c-text)); font-weight: 500; }
  .file-name small { margin-top: 4px; font-size: var(--text-micro); color: rgb(var(--c-text-muted)); }
  .file-dot { width: 5px; height: 5px; border-radius: 50%; background: rgb(var(--c-warn)); }
  .rail-note { padding: 14px 6px 0; font-size: var(--text-micro); }
  .rail-empty { padding: 10px; line-height: 1.8; color: rgb(var(--c-text-muted)); }
  .editor-main { flex: 1; display: flex; flex-direction: column; min-width: 0; min-height: 0; overflow: hidden; }
  .file-toolbar { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 10px; padding: 13px 18px; background: rgb(var(--c-surface) / .4); }
  .file-title { display: flex; gap: 8px; align-items: center; min-width: 0; flex: 1; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--text-meta); }
  .file-title span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .mobile-file-select { display: none; }
  .resolution-toolbar { display: flex; align-items: center; flex-wrap: wrap; gap: 12px; padding: 10px 18px; font-size: var(--text-meta); }
  .progress-copy { display: flex; gap: 10px; align-items: center; font-variant-numeric: tabular-nums; }
  progress { width: 62px; height: 4px; border: 0; border-radius: var(--gp-r-xs); overflow: hidden; appearance: none; }
  progress::-webkit-progress-bar { background: var(--gp-edge); }
  progress::-webkit-progress-value { background: rgb(var(--c-accent)); }
  progress::-moz-progress-bar { background: rgb(var(--c-accent)); }
  .all-resolved { color: rgb(var(--c-accent)); }
  .chunk-navigation { display: flex; gap: 4px; align-items: center; }
  .chunk-navigation span { color: rgb(var(--c-text-muted)); font-variant-numeric: tabular-nums; }
  summary:focus-visible, textarea:focus-visible, pre:focus-visible { outline: 2px solid rgb(var(--c-accent)); outline-offset: 2px; }
  .bulk-actions { margin-left: auto; position: relative; }
  summary { cursor: pointer; color: rgb(var(--c-text-muted)); font-size: var(--text-meta); }
  .bulk-actions > summary { padding: 5px 7px; border-radius: var(--gp-r-sm); }
  .bulk-menu { position: absolute; right: 0; top: 30px; width: 230px; padding: 7px; }
  .bulk-menu p { margin: 5px 7px; font-size: var(--text-micro); color: rgb(var(--c-text-muted)); }
  .bulk-menu button { padding: 9px 7px; font-size: var(--text-meta); }
  .bulk-menu button:disabled { opacity: .4; cursor: default; }
  .editor-panes { display: grid; grid-template-columns: minmax(0, 1.65fr) minmax(260px, 1fr); flex: 1; min-height: 0; }
  .conflict-inspector { min-height: 0; overflow: auto; padding: 16px; scroll-padding-top: 16px; }
  .conflict-block { border: 1px solid var(--gp-edge); border-radius: var(--gp-r-md); overflow: hidden; margin-bottom: 14px; background: rgb(var(--c-surface) / .35); }
  .conflict-block.active-block { border-color: rgb(var(--c-accent)); }
  .conflict-block:focus { outline: 2px solid rgb(var(--c-accent)); outline-offset: 2px; }
  .block-heading, .block-heading > div { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .block-heading { justify-content: space-between; padding: 10px 12px; background: rgb(var(--c-surface-hover) / .4); }
  .block-heading strong { font-size: var(--text-meta); font-weight: 600; }
  .line-range { font-size: var(--text-micro); color: rgb(var(--c-text-muted)); }
  .choice-status { display: inline-flex; gap: 4px; align-items: center; font-size: var(--text-micro); color: rgb(var(--c-text-muted)); }
  .choice-status.resolved { color: rgb(var(--c-accent)); }
  .source-code { overflow: auto; padding: 10px 12px; margin: 0; font-size: var(--text-meta); line-height: 1.8; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; white-space: pre; user-select: text; }
  .custom-resolution, .base-context { background: rgb(var(--c-surface-hover) / .3); }
  .custom-resolution > summary, .base-context > summary { padding: 11px 12px; }
  .custom-resolution summary span { margin-left: 8px; font-size: var(--text-micro); color: rgb(var(--c-text-faint)); }
  .custom-body { padding: 0 12px 10px; }
  textarea { width: 100%; resize: vertical; min-height: 78px; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--text-meta); line-height: 1.7; user-select: text; }
  .custom-footer { display: flex; justify-content: space-between; flex-wrap: wrap; align-items: center; gap: 6px; color: rgb(var(--c-text-muted)); font-size: var(--text-micro); margin-top: 5px; }
  .unchanged-context { margin: 0 0 14px; }
  .unchanged-context summary { padding: 5px 2px; font-size: var(--text-micro); }
  .unchanged-context summary span { margin-left: 8px; color: rgb(var(--c-text-faint)); }
  .result-pane { display: flex; flex-direction: column; min-width: 0; min-height: 0; background: rgb(var(--c-surface) / .35); }
  .result-heading { display: flex; justify-content: space-between; align-items: center; padding: 17px 16px 6px; }
  .result-heading strong { display: block; font-size: var(--text-xs); font-weight: 500; margin-top: 4px; }
  .eyebrow { font-size: var(--text-meta); font-weight: 500; color: rgb(var(--c-text-muted)); }
  .result-description { color: rgb(var(--c-text-muted)); font-size: var(--text-micro); padding: 0 16px 12px; line-height: 1.6; }
  .result-code { flex: 1; min-height: 0; overflow: auto; padding: 15px 16px; margin: 0; background: rgb(var(--c-bg) / .55); font: var(--text-meta)/1.9 ui-monospace, SFMono-Regular, Menlo, monospace; white-space: pre; user-select: text; }
  .result-footer { display: flex; justify-content: space-between; flex-wrap: wrap; gap: 6px; padding: 10px 14px; font-size: var(--text-micro); color: rgb(var(--c-text-muted)); margin-top: auto; }
  .preview-expanded { grid-template-columns: minmax(0, 1fr); }
  .preview-expanded .conflict-inspector { display: none; }
  .editor-state { display: flex; flex: 1; flex-direction: column; justify-content: center; align-items: center; padding: 24px; gap: 10px; color: rgb(var(--c-text-muted)); overflow: auto; }
  .editor-state h3 { color: rgb(var(--c-text)); font-weight: 600; }
  .editor-state p { max-width: 600px; overflow-wrap: anywhere; text-align: center; }
  .error-notice, .source-notice { display: flex; align-items: flex-start; gap: 8px; padding: 11px 13px; margin: 10px 14px; background: rgb(var(--c-accent) / .07); border-radius: var(--gp-r-md); font-size: var(--text-meta); line-height: 1.7; overflow-wrap: anywhere; }
  .error-notice { color: rgb(var(--c-danger)); background: rgb(var(--c-danger) / .08); }
  .source-notice { color: rgb(var(--c-text-muted)); }
  .preview-state { display: flex; align-items: center; gap: 8px; padding: 22px 16px; font-size: var(--text-meta); color: rgb(var(--c-text-muted)); }
  .rebase-note { font-size: var(--text-micro); padding: 9px 18px; background: rgb(var(--c-accent) / .06); color: rgb(var(--c-text-muted)); line-height: 1.6; }
  .auto-resolve-review { margin: 10px 14px; padding: 12px 14px; border: 1px solid var(--gp-edge); border-radius: var(--gp-r-md); background: rgb(var(--c-surface) / .65); font-size: var(--text-meta); }
  .auto-resolve-header { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 10px; margin-bottom: 10px; }
  .auto-resolve-header > div { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
  .auto-resolve-summary { color: rgb(var(--c-text-muted)); font-size: var(--text-micro); }
  .auto-resolve-actions { display: flex; align-items: center; gap: 8px; }
  .auto-resolve-list { list-style: none; margin: 0; padding: 0; display: flex; flex-direction: column; gap: 6px; max-height: 220px; overflow: auto; }
  .auto-resolve-row { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; padding: 6px 8px; border-radius: var(--gp-r-sm); background: rgb(var(--c-surface-hover) / .35); }
  .auto-resolve-path { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: var(--text-micro); }
  .tier-badge { display: inline-flex; align-items: center; padding: 2px 7px; border-radius: var(--gp-r-full); font-size: var(--text-micro); font-weight: 500; color: rgb(var(--c-accent)); background: rgb(var(--c-accent) / .12); }
  .tier-badge.unresolved { color: rgb(var(--c-warn)); background: rgb(var(--c-warn) / .14); }
  .auto-resolve-state.staged { font-size: var(--text-micro); color: rgb(var(--c-accent)); font-weight: 500; }
  .auto-resolve-reason { font-size: var(--text-micro); color: rgb(var(--c-text-muted)); }
  .auto-resolve-preview-code { max-height: 180px; border-radius: var(--gp-r-sm); background: rgb(var(--c-bg) / .55); }
  .proposal-mode-tabs { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
  .proposal-mode-tabs button[aria-pressed="true"] { border-color: rgb(var(--c-accent)); background: rgb(var(--c-accent) / .15); color: rgb(var(--c-text)); }
  .proposal-file-badge { flex-shrink: 0; font-size: var(--text-micro); padding: 2px 6px; border-radius: var(--gp-r-full); background: rgb(var(--c-warn) / .14); color: rgb(var(--c-warn)); font-variant-numeric: tabular-nums; }
  .proposal-file-badge.resolved { background: rgb(var(--c-accent) / .14); color: rgb(var(--c-accent)); }
  .proposal-content-pane { display: flex; flex-direction: column; gap: 10px; }
  .proposal-full-editor { flex: 1; min-height: 320px; }
  @container (max-width: 1150px) {
    .file-rail { width: 178px; }
    .editor-panes { grid-template-columns: minmax(0, 1fr); grid-template-rows: minmax(150px, 1fr) minmax(150px, 32%); }
    .result-heading { padding: 10px 14px 4px; }
    .result-heading > div { display: flex; align-items: center; gap: 10px; }
    .result-heading strong { margin: 0; }
    .result-description { padding-bottom: 6px; }
    .preview-expanded { grid-template-rows: minmax(0, 1fr); }
  }
  @container (max-width: 760px) {
    .file-rail { display: none; }
    .file-title { display: none; }
    .mobile-file-select { display: block; min-width: 0; flex: 1; max-width: 100%; }
    .page-heading { padding: 14px; }
    .heading-copy p { display: none; }
    .heading-icon { width: 30px; height: 30px; }
    .file-count { font-size: var(--text-micro); }
    .file-toolbar, .resolution-toolbar { padding: 10px 12px; }
  }
  @container (max-width: 480px) {
    .file-count { display: none; }
    .custom-resolution summary span { display: none; }
    progress { display: none; }
  }
</style>
