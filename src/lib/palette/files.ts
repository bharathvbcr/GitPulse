// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The palette's file search: a client of the native index
 * (`src-tauri/src/palette/`). The page never holds the file list; it asks for
 * one page of answers per query.
 */
import { get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { currentHeadTip } from "../stores/headTip";
import { currentRepoPath, repoStore } from "../stores/repoStore";
import { statusPathKey } from "../files/fileStatus";
import { describeError } from "../ui/copy/describeFailure";

/** What the person is working on (Rust `PaletteContext`). */
export interface PaletteContext {
  open_file?: string | null;
  recent?: string[];
  changed?: string[];
}

/** One matching file (Rust `PaletteFileHit`). */
export interface PaletteFileHit {
  path: string;
  score: number;
  /** UTF-16 offsets into `path`, ascending. */
  positions: number[];
  reason: string | null;
}

/** One page of matching files (Rust `PaletteFileReport`). */
export interface PaletteFileReport {
  hits: PaletteFileHit[];
  total: number;
  indexed: number;
  corrected: string | null;
  stale: boolean;
}

export interface FileRequest {
  repoPath: string;
  text: string;
  context: PaletteContext;
  offset: number;
  limit: number;
}

export interface FileAnswer {
  /** The query `report` answers; rows of an older one are not yet the answer. */
  request: FileRequest | null;
  report: PaletteFileReport | null;
  /** Why there is no report or, beside one, why it may be out of date. */
  error: string | null;
  /** The report is from an earlier listing, and one from the current listing is on its way. */
  refreshing: boolean;
}

export const NO_FILES: FileAnswer = { request: null, report: null, error: null, refreshing: false };

const nonce = Math.random().toString(36).slice(2, 10);
let revisions = 0;
/** As many as the native side keeps indexes for, so returning to a tab finds its own. */
const MAX_LISTINGS = 4;
const listings = new Map<string, { head: string; content: string; statuses: unknown; paths: string; name: string }>();

/**
 * A short name for the state a repository's listing depends on: HEAD, the set
 * of changed paths, and a full hydrate (as `files/repoListing.ts` keys its own).
 * Two calls get the same name exactly when a listing could not have changed.
 */
export function listingRevision(repoPath: string): string {
  const state = get(repoStore);
  const head = get(currentRepoPath) === repoPath ? get(currentHeadTip) : "";
  const content = get(repoStore.contentRevisions)[repoPath] ?? "";
  const last = listings.get(repoPath);
  if (last && last.head === head && last.content === content) {
    if (last.statuses === state.statuses) return last.name;
    const paths = statusPathKey(state.statuses);
    if (paths === last.paths) {
      last.statuses = state.statuses;
      return last.name;
    }
  }
  const name = `${nonce}:${++revisions}`;
  listings.delete(repoPath);
  listings.set(repoPath, { head, content, statuses: state.statuses, paths: statusPathKey(state.statuses), name });
  if (listings.size > MAX_LISTINGS) listings.delete(listings.keys().next().value ?? "");
  return name;
}

export const fileDependencies = {
  revision: listingRevision,
  search: (request: FileRequest, revision: string) =>
    invoke<PaletteFileReport>("cmd_palette_files", {
      repoPath: request.repoPath,
      revision,
      query: request.text,
      context: request.context,
      offset: request.offset,
      limit: request.limit,
    }),
  warm: (repoPath: string, revision: string) => invoke<number>("cmd_palette_warm", { repoPath, revision }),
};

/** Lists and indexes a repository ahead of the first query. A failure is the query's to report. */
export async function warmFiles(repoPath: string, deps = fileDependencies): Promise<void> {
  await deps.warm(repoPath, deps.revision(repoPath)).catch(() => undefined);
}

/**
 * One file search at a time, always for the newest request.
 *
 * Nothing is debounced: the index answers in milliseconds. While one answer is
 * on its way only the latest request waits, so typing ahead of a slow answer
 * (the first, which has to list the repository) cannot pile up work.
 */
export function createFileSearch(publish: (answer: FileAnswer) => void, deps = fileDependencies) {
  let wanted: FileRequest | null = null;
  let running = false;
  /** The newest request that was answered, while it still is the newest. */
  let shown: { request: FileRequest; report: PaletteFileReport } | null = null;
  /** The listing being brought up to date, as repository and revision. */
  let refreshing: string | null = null;

  const refreshKey = (repoPath: string) => `${repoPath}\0${deps.revision(repoPath)}`;

  /**
   * Brings the listing up to date beside the searches, which go on being
   * answered from the one at hand. When it is done the request on screen is
   * asked again. When it fails the answer on screen stays: it is older, not wrong.
   */
  async function refresh(repoPath: string) {
    const key = refreshKey(repoPath);
    if (refreshing === key) return;
    refreshing = key;
    let failure: string | null = null;
    try {
      await deps.warm(repoPath, deps.revision(repoPath));
    } catch (error) {
      failure = `New files may be missing: ${describeError(error, "palette:files")}`;
    }
    if (refreshing !== key) return;
    refreshing = null;
    if (wanted || shown?.request.repoPath !== repoPath || !shown.report.stale) return;
    if (failure) publish({ ...shown, error: failure, refreshing: false });
    else send(shown.request, true);
  }

  async function run(settled: boolean) {
    running = true;
    while (wanted) {
      const request = wanted;
      const { repoPath } = request;
      let answer: FileAnswer;
      try {
        const report = await deps.search(request, deps.revision(repoPath));
        // One refresh per answer: a listing that moved again is the next query's.
        answer = { request, report, error: null, refreshing: report.stale && !settled };
      } catch (error) {
        answer = { request, report: null, error: `Couldn't search files: ${describeError(error, "palette:files")}`, refreshing: false };
      }
      settled = false;
      if (wanted !== request) continue;
      wanted = null;
      shown = answer.report && { request, report: answer.report };
      publish(answer);
      if (answer.refreshing) void refresh(repoPath);
    }
    running = false;
  }

  function send(request: FileRequest, settled = false) {
    wanted = request;
    if (!running) void run(settled);
  }

  return {
    ask: (request: FileRequest) => send(request),
    /** Drops the pending request and any answer still on its way. */
    cancel() {
      wanted = null;
      shown = null;
    },
  };
}
