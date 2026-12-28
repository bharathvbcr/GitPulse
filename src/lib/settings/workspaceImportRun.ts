// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Opening what an import preview found, and keeping its groups as workspaces.
 *
 * The preview reads other tools' files and writes nothing. Everything here
 * changes Waylode's own state only, and never grants trust: saving a
 * repository into a workspace needs the person's approval of that repository.
 * A group is saved whole or waits, because a workspace saved without a member
 * takes the name, and the member could not be imported into it later.
 *
 * The run lives outside the window. Approving a repository means closing
 * Settings to reach its tab, and the groups still waiting have to be there on
 * the way back.
 */
import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { OpenReposEntry, OpenReposResult } from "../repos/tabActions";
import { isFullyTrusted, type TrustPreview } from "../repos/repositoryTrust";
import { formatError } from "../ui/formatError";
import { listWorkspaces, type WorkspaceCard } from "../workbench/client";
import {
  importTabGroups,
  workspaceNameKey,
  type ImportReport,
  type TabGroupPlan,
} from "../workbench/workspaceImport";
import type { ImportedRepoEntry } from "./platformOps";

export interface ImportGroup {
  /** The file that defines it. */
  id: string;
  name: string;
}

/** One folder, however many tools and groups list it. */
export interface ImportRow {
  path: string;
  name: string;
  exists: boolean;
  sources: string[];
  groups: ImportGroup[];
}

const pathParts = (path: string) => path.split(/[\\/]/).filter(Boolean);

/** One name per group file: the folder it is in tells equal names apart, then a number. */
function groupNames(repositories: readonly ImportedRepoEntry[]): Map<string, string> {
  const raw = new Map<string, string>();
  for (const repo of repositories) {
    const name = repo.group?.trim();
    if (name && repo.group_id) raw.set(repo.group_id, name);
  }
  const uses = new Map<string, number>();
  for (const name of raw.values()) {
    uses.set(workspaceNameKey(name), (uses.get(workspaceNameKey(name)) ?? 0) + 1);
  }
  const taken = new Set([...raw.values()].map(workspaceNameKey).filter((key) => uses.get(key) === 1));
  const names = new Map<string, string>();
  for (const [id, name] of raw) {
    let unique = name;
    if ((uses.get(workspaceNameKey(name)) ?? 0) > 1) {
      const folder = pathParts(id).at(-2);
      const base = folder ? `${name} (${folder})` : name;
      unique = base;
      for (let n = 2; taken.has(workspaceNameKey(unique)); n += 1) unique = `${base} ${n}`;
      taken.add(workspaceNameKey(unique));
    }
    names.set(id, unique);
  }
  return names;
}

export function importRows(repositories: readonly ImportedRepoEntry[]): ImportRow[] {
  const names = groupNames(repositories);
  const rows = new Map<string, ImportRow>();
  for (const repo of repositories) {
    let row = rows.get(repo.path);
    if (!row) {
      row = { path: repo.path, name: repo.name, exists: repo.exists, sources: [], groups: [] };
      rows.set(repo.path, row);
    }
    // Most tools only have the folder's name. One that has another was told it.
    if (row.name === pathParts(row.path).at(-1)) row.name = repo.name;
    if (!row.sources.includes(repo.source)) row.sources.push(repo.source);
    const id = repo.group_id;
    const name = id ? names.get(id) : undefined;
    if (id && name && !row.groups.some((group) => group.id === id)) row.groups.push({ id, name });
  }
  return [...rows.values()];
}

/** A group on its way to becoming a workspace. */
export interface GroupPlan extends ImportGroup {
  paths: string[];
  /** Members that could not be opened. Saving anyway leaves them out. */
  failed: string[];
}

/** The chosen rows' groups, in the order they are listed. */
export function groupPlans(rows: readonly ImportRow[], failed: ReadonlySet<string> = new Set()): GroupPlan[] {
  const plans = new Map<string, GroupPlan>();
  for (const row of rows) {
    for (const group of row.groups) {
      const plan = plans.get(group.id) ?? { ...group, paths: [], failed: [] };
      (failed.has(row.path) ? plan.failed : plan.paths).push(row.path);
      plans.set(group.id, plan);
    }
  }
  return [...plans.values()];
}

/** Adds a run's groups to those still waiting. The latest outcome of a folder counts. */
export function mergePlans(waiting: readonly GroupPlan[], next: readonly GroupPlan[]): GroupPlan[] {
  const merged = new Map(waiting.map((plan) => [plan.id, plan]));
  for (const plan of next) {
    const old = merged.get(plan.id);
    const fresh = new Set([...plan.paths, ...plan.failed]);
    merged.set(plan.id, {
      ...plan,
      paths: [...(old?.paths ?? []).filter((path) => !fresh.has(path)), ...plan.paths],
      failed: [...(old?.failed ?? []).filter((path) => !fresh.has(path)), ...plan.failed],
    });
  }
  return [...merged.values()];
}

type ExistingWorkspace = Pick<WorkspaceCard, "name" | "position">;

export interface SaveGroupsIO {
  isTrusted: (path: string) => Promise<boolean>;
  workspaces: () => Promise<ExistingWorkspace[]>;
  save: (plans: readonly TabGroupPlan[], existing: readonly ExistingWorkspace[]) => Promise<ImportReport>;
}

/** Every workspace: the name check is wrong if a page is missing. */
async function allWorkspaces(): Promise<WorkspaceCard[]> {
  const items: WorkspaceCard[] = [];
  let cursor: string | undefined;
  for (let page = 0; page < 50; page += 1) {
    const next = await listWorkspaces(cursor);
    items.push(...next.items);
    if (!next.next_cursor) return items;
    cursor = next.next_cursor;
  }
  throw new Error("Not every workspace could be read, so none was added.");
}

const defaultIO: SaveGroupsIO = {
  isTrusted: async (path) =>
    isFullyTrusted(await invoke<TrustPreview>("cmd_repository_trust", { repoPath: path })),
  workspaces: allWorkspaces,
  save: (plans, existing) => importTabGroups(plans, existing),
};

export interface WaitingGroup {
  plan: GroupPlan;
  /** Members the person has not approved yet. */
  untrusted: string[];
}

export interface SaveGroupsResult {
  report: ImportReport;
  waiting: WaitingGroup[];
}

/**
 * Saves each group that is complete: every member opened and approved. With
 * `leaveOutFailed`, members that could not be opened no longer hold it back.
 *
 * Names are compared first, so nobody is asked to approve a repository for a
 * group that is skipped anyway. A group whose save failed waits too.
 */
export async function saveGroups(
  plans: readonly GroupPlan[],
  leaveOutFailed = false,
  io: SaveGroupsIO = defaultIO,
): Promise<SaveGroupsResult> {
  const report: ImportReport = { created: [], skipped: [], failed: [] };
  const waiting: WaitingGroup[] = [];
  // Nothing in the group could be opened: there is nothing to save.
  const candidates = plans.filter((plan) => plan.paths.length > 0);
  if (candidates.length === 0) return { report, waiting };

  const existing = await io.workspaces();
  const taken = new Set(existing.map((item) => workspaceNameKey(item.name)));
  const trusted = new Map<string, boolean>();
  const ready: GroupPlan[] = [];
  for (const plan of candidates) {
    if (taken.has(workspaceNameKey(plan.name))) {
      report.skipped.push({ name: plan.name, reason: "A workspace with this name already exists." });
      continue;
    }
    const untrusted: string[] = [];
    for (const path of plan.paths) {
      let known = trusted.get(path);
      if (known === undefined) {
        // An answer that cannot be read is not an approval.
        known = await io.isTrusted(path).catch(() => false);
        trusted.set(path, known);
      }
      if (!known) untrusted.push(path);
    }
    const kept = leaveOutFailed ? { ...plan, failed: [] } : plan;
    if (untrusted.length > 0 || kept.failed.length > 0) waiting.push({ plan: kept, untrusted });
    else ready.push(kept);
  }
  if (ready.length > 0) {
    const outcome = await io.save(ready.map(({ name, paths }) => ({ name, paths, color: "" })), existing);
    report.created.push(...outcome.created);
    report.skipped.push(...outcome.skipped);
    report.failed.push(...outcome.failed);
    const settled = new Set([...outcome.created, ...outcome.skipped].map((item) => item.name));
    for (const plan of ready) if (!settled.has(plan.name)) waiting.push({ plan, untrusted: [] });
  }
  return { report, waiting };
}

export interface ImportRunState {
  progress: { done: number; total: number } | null;
  running: boolean;
  opened: OpenReposResult | null;
  report: ImportReport | null;
  waiting: WaitingGroup[];
  error: string | null;
}

export interface ImportRunPort {
  openRepos: (
    entries: readonly OpenReposEntry[],
    onProgress: (done: number, total: number) => void,
  ) => Promise<OpenReposResult>;
  save?: SaveGroupsIO;
}

export interface ImportRun extends Readable<ImportRunState> {
  open: (rows: readonly ImportRow[], keepGroups: boolean, port: ImportRunPort) => Promise<OpenReposResult | null>;
  /** Tries the waiting groups again, without members that could not be opened. */
  saveWaiting: (io?: SaveGroupsIO) => Promise<void>;
}

export function createImportRun(): ImportRun {
  const state = writable<ImportRunState>({
    progress: null, running: false, opened: null, report: null, waiting: [], error: null,
  });
  const patch = (next: Partial<ImportRunState>) => state.update((now) => ({ ...now, ...next }));

  async function save(leaveOutFailed: boolean, io?: SaveGroupsIO) {
    try {
      patch({ error: null, ...(await saveGroups(get(state).waiting.map((item) => item.plan), leaveOutFailed, io)) });
    } catch (err) {
      patch({ error: `Workspaces not saved: ${formatError(err)}` });
    }
  }

  return {
    subscribe: state.subscribe,
    open: async (rows, keepGroups, port) => {
      if (get(state).running || rows.length === 0) return null;
      patch({ running: true, progress: { done: 0, total: rows.length }, opened: null, report: null, error: null });
      try {
        const opened = await port.openRepos(
          rows.map((row) => ({ path: row.path, group: keepGroups ? (row.groups[0]?.name ?? null) : null })),
          (done, total) => patch({ progress: { done, total } }),
        );
        patch({ opened, progress: null });
        if (keepGroups) {
          const now = get(state).waiting;
          const plans = mergePlans(
            now.map((item) => item.plan),
            groupPlans(rows, new Set(opened.failed.map((entry) => entry.path))),
          );
          patch({ waiting: plans.map((plan) => ({ plan, untrusted: [] })) });
          await save(false, port.save);
        }
        return opened;
      } catch (err) {
        patch({ error: formatError(err) });
        return null;
      } finally {
        patch({ running: false, progress: null });
      }
    },
    saveWaiting: async (io) => {
      if (get(state).running) return;
      patch({ running: true });
      try {
        await save(true, io);
      } finally {
        patch({ running: false });
      }
    },
  };
}

/** The app's one import run. */
export const importRun = createImportRun();

function count(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/** What opening did, in one sentence per fact. */
export function openSummary(result: OpenReposResult): string {
  const parts = [`Opened ${count(result.opened.length, "repository", "repositories")}.`];
  if (result.alreadyOpen.length > 0) {
    parts.push(`${count(result.alreadyOpen.length, "was", "were")} already open.`);
  }
  const asking = result.opened.filter((entry) => entry.needsTrust).length;
  if (asking > 0) {
    parts.push(`${asking} ${asking === 1 ? "asks" : "ask"} for your trust when you open ${asking === 1 ? "its tab" : "their tabs"}.`);
  }
  return parts.join(" ");
}

/** Why a group is not a workspace yet. */
export function waitingReason({ plan, untrusted }: WaitingGroup): string {
  const reasons: string[] = [];
  if (untrusted.length > 0) reasons.push(`${untrusted.length} of ${plan.paths.length} still need your trust`);
  if (plan.failed.length > 0) reasons.push(`${count(plan.failed.length, "folder", "folders")} couldn't be opened and will be left out if you save now`);
  return reasons.length > 0 ? reasons.join("; ") : "saving it failed";
}
