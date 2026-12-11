import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { formatError } from "../ui/formatError";
import { shortHash } from "../format";
import type { GreenRefStatus } from "./types";

export interface GreenRefsState {
  byBranch: Record<string, GreenRefStatus>;
  byOid: Record<string, GreenRefStatus[]>;
  loading: boolean;
  error: string;
}

export interface GreenRefsStoreDeps {
  invoke?: typeof invoke;
}

/** Short label matching the approved watermark pill: `green 9f2c4a1 · 2 behind`. */
export function formatGreenWatermark(ref: GreenRefStatus): string {
  const short = shortHash(ref.verified_oid, 7);
  if (ref.commits_ahead !== null && ref.commits_ahead > 0) {
    return `green ${short} · ${ref.commits_ahead} behind`;
  }
  return `green ${short}`;
}

/** Accessible tooltip explaining the verified green-ref watermark. */
export function greenWatermarkDetail(ref: GreenRefStatus): string {
  const short = shortHash(ref.verified_oid, 7);
  if (ref.commits_ahead === 0) {
    return `Last verified commit on ${ref.branch} is ${short} (at branch tip).`;
  }
  if (ref.commits_ahead !== null && ref.commits_ahead > 0) {
    const unit = ref.commits_ahead === 1 ? "commit" : "commits";
    return `Last verified commit on ${ref.branch} is ${short} — branch tip is ${ref.commits_ahead} ${unit} ahead.`;
  }
  return `Last verified commit on ${ref.branch} is ${short}.`;
}

export function createGreenRefsStore(deps: GreenRefsStoreDeps = {}) {
  const invokeFn = deps.invoke ?? invoke;
  const { subscribe, set, update } = writable<GreenRefsState>({
    byBranch: {},
    byOid: {},
    loading: false,
    error: "",
  });

  let repo: string | null = null;
  let epoch = 0;
  let inflight: Promise<void> | null = null;

  function forRepo(repoPath: string | null) {
    if (repoPath === repo) return;
    repo = repoPath;
    epoch += 1;
    inflight = null;
    set({ byBranch: {}, byOid: {}, loading: false, error: "" });
  }

  function load(repoPath: string): Promise<void> {
    if (!repoPath) return Promise.resolve();
    forRepo(repoPath);
    if (inflight) return inflight;

    const mineEpoch = epoch;
    update((s) => ({ ...s, loading: true, error: "" }));

    const run = invokeFn<GreenRefStatus[]>("cmd_list_green_refs", { repoPath })
      .then((rows) => {
        if (mineEpoch !== epoch) return;
        const byBranch: Record<string, GreenRefStatus> = {};
        const byOid: Record<string, GreenRefStatus[]> = {};
        for (const row of rows) {
          byBranch[row.branch] = row;
          const list = byOid[row.verified_oid] ?? [];
          list.push(row);
          byOid[row.verified_oid] = list;
        }
        set({ byBranch, byOid, loading: false, error: "" });
      })
      .catch((cause) => {
        if (mineEpoch !== epoch) return;
        update((s) => ({ ...s, loading: false, error: formatError(cause) }));
      })
      .finally(() => {
        if (mineEpoch === epoch) inflight = null;
      });

    inflight = run;
    return run;
  }

  return { subscribe, forRepo, load };
}

export const greenRefsStore = createGreenRefsStore();
