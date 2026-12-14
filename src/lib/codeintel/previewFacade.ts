/**
 * Lazy startup facade for `previewStore` and `previewSummary` used by
 * `CommitComposer.svelte`.
 *
 * Before any working-tree preview is requested, subscribers receive an idle
 * empty snapshot without statically pulling `previewStore.ts`,
 * `previewSummary.ts`, `walkIncomplete.ts`, `blastCompose.ts`, or
 * `previewNormalize.ts` into the startup bundle.
 */
import { writable, type Readable } from "svelte/store";
import type { PreviewStoreState } from "./previewStore";
import type { PreviewCommitSummary } from "./previewSummary";

const IDLE_STATE: PreviewStoreState = {
  repoPath: null,
  pathsKey: "",
  loading: false,
  outcome: null,
  files: [],
  error: null,
};

const stateStore = writable<PreviewStoreState>(IDLE_STATE);
const summaryStore = writable<PreviewCommitSummary | null>(null);

let loadedModule: Promise<typeof import("./previewStore")> | null = null;
let wired = false;

function ensureLoaded(): Promise<typeof import("./previewStore")> {
  if (!loadedModule) {
    loadedModule = import("./previewStore").then((mod) => {
      if (!wired) {
        wired = true;
        mod.previewStore.subscribe((value) => stateStore.set(value));
        mod.previewSummary.subscribe((value) => summaryStore.set(value));
      }
      return mod;
    });
  }
  return loadedModule;
}

export const previewStoreFacade: Readable<PreviewStoreState> & {
  refresh(repoPath: string | null, paths: readonly string[]): Promise<void>;
  reset(): void;
} = {
  subscribe: stateStore.subscribe,
  async refresh(repoPath: string | null, paths: readonly string[]): Promise<void> {
    if (!repoPath || paths.length === 0) {
      if (wired) {
        const mod = await ensureLoaded();
        await mod.previewStore.refresh(repoPath, [...paths]);
      } else {
        stateStore.set(IDLE_STATE);
        summaryStore.set(null);
      }
      return;
    }
    const mod = await ensureLoaded();
    await mod.previewStore.refresh(repoPath, [...paths]);
  },
  reset(): void {
    if (wired) {
      void ensureLoaded().then((mod) => mod.previewStore.reset());
    } else {
      stateStore.set(IDLE_STATE);
      summaryStore.set(null);
    }
  },
};

export const previewSummaryFacade: Readable<PreviewCommitSummary | null> = {
  subscribe: summaryStore.subscribe,
};
