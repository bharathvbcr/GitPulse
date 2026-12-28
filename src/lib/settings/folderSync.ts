// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable, type Readable } from "svelte/store";

/**
 * Keeps settings in step between computers through one file in a folder the
 * person chose. Rust owns both files (`src-tauri/src/settings_folder.rs`); this
 * decides what goes in, what comes out, and what is a conflict.
 *
 * What may travel is the profile export's allow-list and nothing else, so no
 * secret, path, approval or protection is ever in the file, and a file cannot
 * set one: what comes in passes the same check as a pasted profile.
 */

export const SETTINGS_SYNC_SCHEMA = "waylode-settings/1";

/** Mirrors `SettingsFolderStatus` in src-tauri/src/settings_folder.rs. */
export interface SettingsFolderStatus {
  folder: string | null;
  text: string | null;
  revision: string | null;
  base: string | null;
  computer: string;
  problem: string | null;
}

/** Mirrors `SettingsFolderCommit` in src-tauri/src/settings_folder.rs. */
export interface SettingsFolderCommit {
  stale: boolean;
  status: SettingsFolderStatus;
}

export type SettingValues = Readonly<Record<string, unknown>>;

/**
 * What the file and this computer each held for one setting when they last
 * agreed. They can differ: a shortcut this computer cannot use stays in the
 * file for the others, and is not a change made here.
 */
export interface Agreed {
  file: string;
  local: string;
  /** How many of this computer's own writes `file` followed from. */
  writes: number;
  /**
   * The highest number this computer has given a write. Not the same as
   * `writes`: a sync app may put back a file from before the last one, and a
   * number used twice would hide that the later write was dropped.
   */
  used: number;
  /** What this computer could not use of `file`, in words. */
  refused?: readonly string[];
}
export type AgreedValues = Readonly<Record<string, Agreed>>;

/**
 * For each setting, how many writes by each computer led to its value.
 *
 * Two computers that both write while apart each have their own copy of the
 * file, and the sync app keeps one of them. Without this, the other computer
 * would see an ordinary newer value and its own change would be lost without a
 * word. With it, a value that does not follow from this computer's own last
 * write is a conflict.
 */
export type WriteHistory = Readonly<Record<string, Readonly<Record<string, number>>>>;

/** Lists where only what is in them counts, not the order. */
const UNORDERED = new Set(["disabledFeatures", "hiddenViews", "hiddenSections", "hiddenSurfaces"]);

/** Kept in files that Rust reads, and not with the page's own preferences. */
const IN_OWN_FILE = new Set(["disabledFeatures", "keybindings"]);

/**
 * What is never taken from the file without asking, because others may be able
 * to write to the folder. A shortcut can approve what an agent asks for, or
 * push. A feature that was turned off here may use the network or run on its
 * own, so turning it back on is the person's to say; turning more off is not.
 */
function asksFirst(key: string, local: unknown, file: unknown): boolean {
  if (key === "keybindings") return true;
  if (key !== "disabledFeatures" || !Array.isArray(local) || !Array.isArray(file)) return false;
  return local.some((id) => !file.includes(id));
}

export interface SettingConflict {
  key: string;
  local: unknown;
  file: unknown;
  /** Not changed here: it is only that this change is never taken unasked. */
  onlyFile?: true;
}

export interface MergePlan {
  /** To set here, from the file. */
  incoming: Record<string, unknown>;
  /** To put in the file, from here. */
  outgoing: Record<string, unknown>;
  /** One side would lose something the other never saw. Neither is touched. */
  conflicts: SettingConflict[];
}

/** One spelling per value, whatever order its keys were written in. */
export function canonical(value: unknown): string {
  return JSON.stringify(value, (_key, inner: unknown) =>
    inner !== null && typeof inner === "object" && !Array.isArray(inner)
      ? Object.fromEntries(Object.entries(inner).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))
      : inner,
  ) ?? "null";
}

/** How a setting is compared. */
function spelling(key: string, value: unknown): string {
  return canonical(UNORDERED.has(key) && Array.isArray(value) ? value.map(String).sort() : value);
}

const has = (values: object, key: string) => Object.prototype.hasOwnProperty.call(values, key);

export function planMerge(
  agreed: AgreedValues,
  local: SettingValues,
  file: SettingValues,
  history: WriteHistory = {},
  computer = "",
  /** The preferences here may be defaults that replaced lost ones: a difference is not an edit. */
  lost = false,
): MergePlan {
  const plan: MergePlan = { incoming: {}, outgoing: {}, conflicts: [] };
  for (const key of Object.keys(local)) {
    if (!has(file, key)) {
      // A file from an older version, or a new one: it has no say on this.
      plan.outgoing[key] = local[key];
      continue;
    }
    const here = spelling(key, local[key]);
    const there = spelling(key, file[key]);
    if (here === there) continue;
    const before = has(agreed, key) ? agreed[key] : null;
    const changedHere = before === null || before.local !== here;
    const changedThere = before === null || before.file !== there;
    // This computer's own last write was replaced by one that never saw it.
    const lostWrite = before !== null && writesBy(history, key, computer) < before.writes;
    // The file holds more than this computer could use, such as a shortcut for
    // another system: writing over it would take that away from the others.
    const partial = before !== null && before.file !== before.local;
    if ((changedHere && (changedThere || partial)) || (changedThere && lostWrite) || (changedHere && lost && !IN_OWN_FILE.has(key))) {
      plan.conflicts.push({ key, local: local[key], file: file[key] });
    } else if (changedThere && asksFirst(key, local[key], file[key])) {
      plan.conflicts.push({ key, local: local[key], file: file[key], onlyFile: true });
    } else if (changedThere) plan.incoming[key] = file[key];
    else if (changedHere) plan.outgoing[key] = local[key];
  }
  return plan;
}

function writesBy(history: WriteHistory, key: string, computer: string): number {
  const counts = has(history, key) ? history[key] : {};
  return has(counts, computer) ? counts[computer] : 0;
}

function record(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : null;
}

interface SharedFile {
  /** The whole document, so that what a newer version added to it is kept. */
  doc: Record<string, unknown>;
  settings: Record<string, unknown>;
  history: Record<string, Record<string, number>>;
}

const EMPTY_FILE: SharedFile = { doc: {}, settings: {}, history: {} };

/** Throws, in words for the person, when it is not a settings file. */
export function parseSharedFile(text: string): SharedFile {
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    throw new Error("The settings file is not valid JSON. It may still be syncing, or an edit broke it.");
  }
  const doc = record(raw);
  const settings = record(doc?.settings);
  if (doc === null || doc.schema !== SETTINGS_SYNC_SCHEMA || settings === null) {
    throw new Error("The settings file is from a newer version of Waylode, or is not a Waylode settings file.");
  }
  const history: Record<string, Record<string, number>> = {};
  for (const [key, counts] of Object.entries(record(doc.history) ?? {})) {
    history[key] = Object.fromEntries(
      Object.entries(record(counts) ?? {}).filter((entry): entry is [string, number] => Number.isSafeInteger(entry[1])),
    );
  }
  return { doc, settings, history };
}

function parseAgreed(text: string | null): Record<string, Agreed> {
  if (text === null) return {};
  try {
    const out: Record<string, Agreed> = {};
    for (const [key, value] of Object.entries(record(JSON.parse(text)) ?? {})) {
      const entry = record(value);
      if (typeof entry?.file !== "string" || typeof entry.local !== "string") continue;
      out[key] = {
        file: entry.file,
        local: entry.local,
        writes: Number.isSafeInteger(entry.writes) ? (entry.writes as number) : 0,
        used: Number.isSafeInteger(entry.used) ? (entry.used as number) : 0,
        ...(Array.isArray(entry.refused) ? { refused: entry.refused.map(String) } : {}),
      };
    }
    return out;
  } catch {
    // Nothing is known to be agreed, so every difference is asked about.
    return {};
  }
}

/** Keys this version does not know are kept, for a computer that does. */
function sharedText(file: SharedFile, outgoing: SettingValues, computer: string, writes: (key: string) => number): string {
  const history = { ...file.history };
  for (const key of Object.keys(outgoing)) history[key] = { ...history[key], [computer]: writes(key) };
  const doc = {
    ...file.doc,
    schema: SETTINGS_SYNC_SCHEMA,
    settings: byName({ ...file.settings, ...outgoing }),
    history: byName(history),
  };
  return `${JSON.stringify(doc, null, 2)}\n`;
}

const byName = (values: object) => Object.fromEntries(Object.entries(values).sort(([a], [b]) => (a < b ? -1 : 1)));

export interface FolderSyncState {
  folder: string | null;
  /** Rust has answered, so `folder: null` means that sync is off. */
  loaded: boolean;
  busy: boolean;
  conflicts: SettingConflict[];
  /** Settings in the file that this computer could not use. */
  notUsed: readonly string[];
  /** Why something is not syncing now. */
  problem: string | null;
  /** The file was there before and is gone: the person says whether to write it again. */
  missing: boolean;
  lastSyncedAt: number | null;
}

export interface FolderSyncDeps {
  status(): Promise<SettingsFolderStatus>;
  chooseFolder(): Promise<SettingsFolderStatus>;
  stop(): Promise<SettingsFolderStatus>;
  commit(args: { folder: string; revision: string | null; text: string | null; base: string }): Promise<SettingsFolderCommit>;
  /**
   * Settings as they are here now, and saved here: one that a restart would
   * undo must not be sent out or noted as agreed. One that is not loaded yet,
   * or not readable, is left out.
   */
  read(): Record<string, unknown> | Promise<Record<string, unknown>>;
  /** Whether the preferences here are still those that `computer` last synced. */
  kept(computer: string): boolean;
  /** Notes with the preferences that they are in step as `computer`. */
  keep(computer: string): void;
  /** Sets these here, and saves them before it answers. */
  apply(settings: SettingValues): Promise<Applied>;
  now(): number;
}

export interface Applied {
  /**
   * What each setting became here, read as it was set: a change the person
   * makes a moment later is theirs, not part of this. A setting that is not
   * here could not be saved, and is tried again next time.
   */
  values: Record<string, unknown>;
  /** What this computer cannot use, in words, each starting with its setting. */
  refused: readonly string[];
  /** Why something could not be saved. */
  problem: string | null;
}

export type ConflictSide = "local" | "file";

export interface FolderSync extends Readable<FolderSyncState> {
  /** Reads the file and brings both sides together. Runs one at a time. */
  sync(): Promise<void>;
  chooseFolder(): Promise<void>;
  stop(): Promise<void>;
  /** Settles these conflicts as they were shown; one that has changed since is shown again. */
  resolve(conflicts: readonly SettingConflict[], side: ConflictSide): Promise<void>;
  /** Writes a file that has gone from the folder again. */
  writeAgain(): Promise<void>;
}

/** Another computer writing at the same moment is merged again this often. */
const MAX_ROUNDS = 4;

export function createFolderSync(deps: FolderSyncDeps): FolderSync {
  const idle: FolderSyncState = {
    folder: null, loaded: false, busy: false, conflicts: [], notUsed: [], problem: null, missing: false, lastSyncedAt: null,
  };
  const state = writable<FolderSyncState>(idle);
  let queue: Promise<void> = Promise.resolve();

  function serial(run: () => Promise<void>): Promise<void> {
    queue = queue.then(async () => {
      state.update((now) => ({ ...now, busy: true }));
      try {
        await run();
      } catch (error) {
        state.update((now) => ({ ...now, problem: error instanceof Error ? error.message : String(error) }));
      } finally {
        state.update((now) => ({ ...now, busy: false }));
      }
    });
    return queue;
  }

  async function bringTogether(
    first: SettingsFolderStatus,
    options: { settle?: { conflicts: readonly SettingConflict[]; side: ConflictSide }; writeAgain?: boolean } = {},
  ): Promise<void> {
    let status = first;
    // What an earlier round took from the file, which nothing on disk says yet.
    let taken: Record<string, Agreed> = {};
    for (let round = 0; round < MAX_ROUNDS; round += 1) {
      const { folder, computer } = status;
      if (folder === null || status.problem !== null) {
        state.update((now) => ({ ...idle, loaded: true, busy: now.busy, folder, problem: status.problem, lastSyncedAt: folder === null ? null : now.lastSyncedAt }));
        return;
      }
      state.update((now) => ({ ...now, loaded: true, folder, conflicts: now.folder === folder ? now.conflicts : [] }));
      const saved = parseAgreed(status.base);
      const agreed = { ...saved, ...taken };
      if (status.text === null && Object.keys(agreed).length > 0 && !options.writeAgain) {
        state.update((now) => ({ ...now, loaded: true, folder, conflicts: [], problem: null, missing: true }));
        return;
      }
      // The page's storage was cleared or damaged since the last sync, so the
      // preferences here may be defaults. What was agreed stands in for what
      // the file lacks, so that they are shown and never published unasked.
      const lost = Object.keys(saved).length > 0 && !deps.kept(computer);
      const read = status.text === null ? EMPTY_FILE : parseSharedFile(status.text);
      const restored = lost ? Object.keys(saved).filter((key) => !has(read.settings, key)) : [];
      const shared: SharedFile = {
        ...read,
        settings: { ...read.settings, ...Object.fromEntries(restored.map((key) => [key, JSON.parse(saved[key].file) as unknown])) },
      };
      const file = shared.settings;
      const before = await deps.read();
      const plan = planMerge(agreed, before, file, shared.history, computer, lost);
      const settled = new Set<string>();
      for (const { key, local, file: theirs } of options.settle?.conflicts ?? []) {
        const now = plan.conflicts.find((conflict) => conflict.key === key);
        // Only what the person saw is settled by what they pressed.
        if (!now || canonical(now.local) !== canonical(local) || canonical(now.file) !== canonical(theirs)) continue;
        settled.add(key);
        if (options.settle?.side === "file") plan.incoming[key] = now.file;
        else plan.outgoing[key] = now.local;
      }
      const conflicts = plan.conflicts.filter(({ key }) => !settled.has(key));

      const applied: Applied = Object.keys(plan.incoming).length > 0
        ? await deps.apply(plan.incoming)
        : { values: {}, refused: [], problem: null };
      const writes = (key: string) => Math.max(writesBy(shared.history, key, computer), agreed[key]?.used ?? 0) + 1;
      const next: Record<string, Agreed> = { ...agreed };
      const open = new Set(conflicts.map(({ key }) => key));
      for (const key of Object.keys(before)) {
        const came = has(plan.incoming, key);
        if (open.has(key) || (came && !has(applied.values, key))) continue;
        const wrote = has(plan.outgoing, key);
        const entry = {
          file: spelling(key, wrote ? plan.outgoing[key] : file[key]),
          local: spelling(key, came ? applied.values[key] : before[key]),
        };
        const seen = writesBy(shared.history, key, computer);
        // Kept for as long as the two differ, over a restart too: the file still
        // holds something that this computer does not use.
        const refused = came
          ? applied.refused.filter((words) => words.split(":", 1)[0] === key)
          : entry.file === entry.local ? [] : agreed[key]?.refused ?? [];
        next[key] = {
          ...entry,
          writes: wrote ? writes(key) : seen,
          used: wrote ? writes(key) : Math.max(seen, agreed[key]?.used ?? 0),
          ...(refused.length > 0 ? { refused } : {}),
        };
      }
      taken = { ...taken, ...Object.fromEntries(Object.keys(plan.incoming).flatMap((key) => (next[key] ? [[key, next[key]]] : []))) };
      const base = canonical(next);
      const changed = Object.keys(plan.outgoing).length > 0 || restored.length > 0;
      if (changed || base !== canonical(saved)) {
        const answer = await deps.commit({
          folder,
          revision: status.revision,
          text: changed ? sharedText(shared, plan.outgoing, computer, writes) : null,
          base,
        });
        if (answer.stale) {
          if (answer.status.folder !== folder) taken = {};
          status = answer.status;
          continue;
        }
      }
      // Once the person has settled every difference, what is here is theirs again.
      if (!lost || conflicts.every(({ key }) => IN_OWN_FILE.has(key))) deps.keep(computer);
      state.update((now) => ({
        ...now, loaded: true, folder, conflicts, problem: applied.problem, missing: false, lastSyncedAt: deps.now(),
        notUsed: Object.keys(next).flatMap((key) => (open.has(key) ? [] : next[key].refused ?? [])),
      }));
      return;
    }
    throw new Error("The settings file keeps changing. Waylode will try again.");
  }

  return {
    subscribe: state.subscribe,
    sync: () => serial(async () => bringTogether(await deps.status())),
    chooseFolder: () => serial(async () => bringTogether(await deps.chooseFolder())),
    stop: () => serial(async () => bringTogether(await deps.stop())),
    resolve: (conflicts, side) => serial(async () => bringTogether(await deps.status(), { settle: { conflicts, side } })),
    writeAgain: () => serial(async () => bringTogether(await deps.status(), { writeAgain: true })),
  };
}
