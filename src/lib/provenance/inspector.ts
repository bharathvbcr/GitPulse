import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { TaskRevision } from "../workbench/client";
import type { GreenRefEntry, LandIdentityRecord } from "./types";

export type ProvenanceTab = "revisions" | "events" | "landings" | "green-refs";

export interface ProvenanceInspectorState {
  open: boolean;
  tab: ProvenanceTab;
  taskId: string | null;
  taskTitle: string | null;
  branch: string | null;
}

export interface OpenProvenanceOptions {
  tab?: ProvenanceTab;
  taskId?: string | null;
  taskTitle?: string | null;
  branch?: string | null;
}

const INITIAL_STATE: ProvenanceInspectorState = {
  open: false,
  tab: "landings",
  taskId: null,
  taskTitle: null,
  branch: null,
};

function createProvenanceInspectorStore() {
  const { subscribe, update, set } = writable<ProvenanceInspectorState>(INITIAL_STATE);

  return {
    subscribe,
    open(options: OpenProvenanceOptions = {}) {
      update((current) => ({
        open: true,
        tab: options.tab ?? (options.taskId ? "revisions" : options.branch ? "landings" : current.tab),
        taskId: options.taskId !== undefined ? options.taskId : current.taskId,
        taskTitle: options.taskTitle !== undefined ? options.taskTitle : current.taskTitle,
        branch: options.branch !== undefined ? options.branch : current.branch,
      }));
    },
    close() {
      update((current) => ({ ...current, open: false }));
    },
    setTab(tab: ProvenanceTab) {
      update((current) => ({ ...current, tab }));
    },
    setTaskFilter(taskId: string | null, taskTitle: string | null = null) {
      update((current) => ({ ...current, taskId, taskTitle }));
    },
    setBranchFilter(branch: string | null) {
      update((current) => ({ ...current, branch }));
    },
    reset() {
      set(INITIAL_STATE);
    },
  };
}

export const provenanceInspectorStore = createProvenanceInspectorStore();

/** Opens the lazy-loaded Provenance Inspector drawer with optional tab and entity filters. */
export function openProvenanceInspector(options: OpenProvenanceOptions = {}): void {
  provenanceInspectorStore.open(options);
}

/** Closes the Provenance Inspector drawer without discarding its lazy chunk. */
export function closeProvenanceInspector(): void {
  provenanceInspectorStore.close();
}

/** Lists persisted landing identity records for `repoPath` via read-only Tauri IPC. */
export async function listLandIdentities(
  repoPath: string,
  options: { targetRef?: string | null; includeAborted?: boolean; limit?: number } = {},
  invokeFn: typeof invoke = invoke,
): Promise<LandIdentityRecord[]> {
  return invokeFn<LandIdentityRecord[]>("cmd_list_land_identities", {
    repoPath,
    targetRef: options.targetRef?.trim() || null,
    includeAborted: options.includeAborted ?? false,
    limit: options.limit ?? 50,
  });
}

/** Lists `refs/gitpulse/green/<branch>` watermarks for `repoPath` via read-only Tauri IPC. */
export async function listGreenRefs(
  repoPath: string,
  options: { branch?: string | null } = {},
  invokeFn: typeof invoke = invoke,
): Promise<GreenRefEntry[]> {
  return invokeFn<GreenRefEntry[]>("cmd_list_green_refs", {
    repoPath,
    branch: options.branch?.trim() || null,
  });
}

export interface TaskFieldDiff {
  field: string;
  before: string;
  after: string;
}

function formatDiffValue(value: unknown): string {
  if (value === null || value === undefined || value === "") return "(empty)";
  if (typeof value === "boolean") return value ? "yes" : "no";
  if (typeof value === "number") return String(value);
  if (Array.isArray(value)) {
    if (value.length === 0) return "(none)";
    return value
      .map((entry) => {
        if (typeof entry === "string") return entry;
        if (entry && typeof entry === "object" && "text" in entry && "done" in entry) {
          const item = entry as { text: string; done: boolean };
          return `${item.done ? "[x]" : "[ ]"} ${item.text}`;
        }
        if (entry && typeof entry === "object" && "kind" in entry && "item_id" in entry) {
          const link = entry as { kind: string; item_id: string };
          return `${link.kind}:${link.item_id}`;
        }
        return JSON.stringify(entry);
      })
      .join(", ");
  }
  return String(value);
}

const DIFF_FIELDS: readonly { key: keyof TaskRevision; label: string }[] = [
  { key: "title", label: "Title" },
  { key: "status", label: "Status" },
  { key: "priority", label: "Priority" },
  { key: "owner", label: "Owner" },
  { key: "due_at", label: "Due" },
  { key: "labels", label: "Labels" },
  { key: "archived", label: "Archived" },
  { key: "deleted", label: "Deleted" },
  { key: "description", label: "Description" },
  { key: "acceptance_criteria", label: "Acceptance criteria" },
  { key: "checklist", label: "Checklist" },
  { key: "links", label: "Links" },
];

/**
 * Computes human-readable field diffs between `current` and `previous` task
 * revisions. When `previous` is null (e.g. revision 1), reports the initial
 * non-empty fields recorded on creation.
 */
export function diffTaskRevisions(
  current: TaskRevision,
  previous: TaskRevision | null,
): TaskFieldDiff[] {
  const diffs: TaskFieldDiff[] = [];
  for (const { key, label } of DIFF_FIELDS) {
    const after = formatDiffValue(current[key]);
    if (!previous) {
      if (after !== "(empty)" && after !== "(none)" && after !== "no") {
        diffs.push({ field: label, before: "(initial)", after });
      }
      continue;
    }
    const before = formatDiffValue(previous[key]);
    if (before !== after) {
      diffs.push({ field: label, before, after });
    }
  }
  return diffs;
}

export type BadgeTone = "ok" | "danger" | "warn" | "neutral";

/** Shortens a full Git object ID for compact audit rows. */
export function shortOid(oid: string): string {
  return oid.length > 7 ? oid.slice(0, 7) : oid;
}

/** Classifies a landing record into a status chip matching the Provenance Inspector design. */
export function classifyLandingRecord(record: LandIdentityRecord): {
  label: string;
  tone: BadgeTone;
  mono?: boolean;
} {
  if (record.reverted_by) {
    return {
      label: `Reverted by ${shortOid(record.reverted_by)}`,
      tone: "danger",
      mono: true,
    };
  }
  if (record.status === "aborted") {
    return { label: "Aborted", tone: "neutral" };
  }
  if (!record.reachable) {
    return { label: "Already landed", tone: "neutral" };
  }
  if (record.status === "intent") {
    return { label: "Pending intent", tone: "warn" };
  }
  return { label: "Confirmed", tone: "ok" };
}

/** Summarizes how far a local branch tip has moved from its verified green watermark. */
export function describeGreenRefDistance(entry: GreenRefEntry): {
  label: string;
  tone: BadgeTone;
} {
  if (!entry.branch_tip_oid) {
    return { label: "Local branch missing", tone: "neutral" };
  }
  const ahead = entry.tip_distance;
  const behind = entry.behind_green;
  if (ahead === null || behind === null) {
    return { label: "Distance unmeasured", tone: "neutral" };
  }
  if (ahead === 0 && behind === 0) {
    return { label: "At green watermark", tone: "ok" };
  }
  if (behind > 0) {
    return { label: `Diverged (+${ahead} / -${behind})`, tone: "danger" };
  }
  return {
    label: ahead === 1 ? "1 commit ahead of green" : `${ahead} commits ahead of green`,
    tone: "warn",
  };
}

/** Formats Unix epoch seconds or an ISO-8601 timestamp as a compact relative time label. */
export function formatRelativeTime(
  value: number | string | null | undefined,
  nowMs: number = Date.now(),
): string {
  if (value === null || value === undefined || value === "") return "—";
  let tsMs: number;
  if (typeof value === "number") {
    if (!Number.isFinite(value) || value <= 0) return "—";
    tsMs = value > 1e12 ? value : value * 1000;
  } else {
    tsMs = Date.parse(value);
    if (!Number.isFinite(tsMs)) return value;
  }
  const diffSec = Math.max(0, Math.floor((nowMs - tsMs) / 1000));
  if (diffSec < 60) return "just now";
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  if (days === 1) return "Yesterday";
  if (days < 30) return `${days}d ago`;
  return new Date(tsMs).toLocaleDateString();
}
