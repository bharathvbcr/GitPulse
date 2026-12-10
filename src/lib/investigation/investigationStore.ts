import { writable, derived } from "svelte/store";
import type {
  InspectorTab,
  InvestigationMode,
  InvestigationSeed,
  InvestigationStep,
  NormalizedBlameFlags,
} from "./types";

export interface InvestigationDraft {
  mode: InvestigationMode;
  query: string;
  filePath: string;
  revision: string;
  lineStart: number;
  lineEnd: number;
  ignoreCase: boolean;
  followRenames: boolean;
  blameFlags: NormalizedBlameFlags;
  selectedCommitId: string | null;
  selectedPath: string | null;
  inspectorTab: InspectorTab;
}

export interface RepoInvestigationState {
  draft: InvestigationDraft;
  steps: InvestigationStep[];
  /** Index of the active step in `steps`, or -1 when no step has been recorded yet. */
  cursor: number;
  /** Incremented whenever a deep-link seed asks the workbench to auto-run. */
  pendingRunNonce: number;
}

export const DEFAULT_BLAME_FLAGS: NormalizedBlameFlags = {
  ignore_whitespace: false,
  detect_moved: false,
  detect_copied: false,
  ignore_revs_file: "",
};

export function createDefaultDraft(): InvestigationDraft {
  return {
    mode: "pickaxe_s",
    query: "",
    filePath: "",
    revision: "",
    lineStart: 1,
    lineEnd: 40,
    ignoreCase: false,
    followRenames: true,
    blameFlags: { ...DEFAULT_BLAME_FLAGS },
    selectedCommitId: null,
    selectedPath: null,
    inspectorTab: "diff",
  };
}

export function createEmptyRepoState(): RepoInvestigationState {
  return {
    draft: createDefaultDraft(),
    steps: [],
    cursor: -1,
    pendingRunNonce: 0,
  };
}

export function describeStepLabel(draft: InvestigationDraft): string {
  const shortRev = draft.revision.trim() ? `@${draft.revision.trim().slice(0, 7)}` : "";
  const file = draft.filePath.trim();
  const baseName = file ? (file.split("/").pop() ?? file) : "";
  const commit = draft.selectedCommitId ? ` · ${draft.selectedCommitId.slice(0, 7)}` : "";
  switch (draft.mode) {
    case "pickaxe_s":
      return `-S "${draft.query.trim() || "…"}"${shortRev}${commit}`;
    case "pickaxe_g":
      return `-G /${draft.query.trim() || "…"}/${shortRev}${commit}`;
    case "file_history":
      return `${draft.followRenames ? "--follow " : ""}${baseName || "file"}${shortRev}${commit}`;
    case "line_history":
      return `-L ${draft.lineStart},${draft.lineEnd} ${baseName || "file"}${shortRev}${commit}`;
    case "blame": {
      const flags = [
        draft.blameFlags.ignore_whitespace && "-w",
        draft.blameFlags.detect_moved && "-M",
        draft.blameFlags.detect_copied && "-C",
        draft.blameFlags.ignore_revs_file.trim() && "--ignore-revs",
      ].filter(Boolean);
      const flagSuffix = flags.length > 0 ? ` (${flags.join(" ")})` : "";
      return `blame ${baseName || "file"}${shortRev}${flagSuffix}`;
    }
  }
}

function draftFromStep(step: InvestigationStep): InvestigationDraft {
  return {
    mode: step.mode,
    query: step.query,
    filePath: step.filePath,
    revision: step.revision,
    lineStart: step.lineStart,
    lineEnd: step.lineEnd,
    ignoreCase: step.ignoreCase,
    followRenames: step.followRenames,
    blameFlags: { ...step.blameFlags },
    selectedCommitId: step.selectedCommitId,
    selectedPath: step.selectedPath,
    inspectorTab: step.inspectorTab,
  };
}

function sameDraftSubject(a: InvestigationDraft, b: InvestigationDraft): boolean {
  return (
    a.mode === b.mode &&
    a.query === b.query &&
    a.filePath === b.filePath &&
    a.revision === b.revision &&
    a.lineStart === b.lineStart &&
    a.lineEnd === b.lineEnd &&
    a.ignoreCase === b.ignoreCase &&
    a.followRenames === b.followRenames &&
    a.selectedCommitId === b.selectedCommitId &&
    a.selectedPath === b.selectedPath &&
    a.inspectorTab === b.inspectorTab &&
    a.blameFlags.ignore_whitespace === b.blameFlags.ignore_whitespace &&
    a.blameFlags.detect_moved === b.blameFlags.detect_moved &&
    a.blameFlags.detect_copied === b.blameFlags.detect_copied &&
    a.blameFlags.ignore_revs_file === b.blameFlags.ignore_revs_file
  );
}

const MAX_TRAIL_STEPS = 100;

interface StoreState {
  activeRepo: string | null;
  byRepo: Record<string, RepoInvestigationState>;
}

let stepSeq = 0;

function createInvestigationStore() {
  const { subscribe, update } = writable<StoreState>({
    activeRepo: null,
    byRepo: {},
  });

  function ensureRepo(state: StoreState, repoPath: string): RepoInvestigationState {
    return state.byRepo[repoPath] ?? createEmptyRepoState();
  }

  return {
    subscribe,

    bindRepo(repoPath: string | null) {
      update((state) => {
        if (state.activeRepo === repoPath) return state;
        if (!repoPath) return { ...state, activeRepo: null };
        const existing = state.byRepo[repoPath] ?? createEmptyRepoState();
        return {
          activeRepo: repoPath,
          byRepo: { ...state.byRepo, [repoPath]: existing },
        };
      });
    },

    updateDraft(repoPath: string | null, patch: Partial<InvestigationDraft>) {
      if (!repoPath) return;
      update((state) => {
        const current = ensureRepo(state, repoPath);
        const nextDraft: InvestigationDraft = {
          ...current.draft,
          ...patch,
          blameFlags: patch.blameFlags
            ? { ...current.draft.blameFlags, ...patch.blameFlags }
            : current.draft.blameFlags,
        };
        return {
          ...state,
          activeRepo: repoPath,
          byRepo: {
            ...state.byRepo,
            [repoPath]: { ...current, draft: nextDraft },
          },
        };
      });
    },

    pushStep(repoPath: string | null, overrides?: Partial<InvestigationDraft>, label?: string) {
      if (!repoPath) return;
      update((state) => {
        const current = ensureRepo(state, repoPath);
        const nextDraft: InvestigationDraft = {
          ...current.draft,
          ...(overrides ?? {}),
          blameFlags: overrides?.blameFlags
            ? { ...current.draft.blameFlags, ...overrides.blameFlags }
            : { ...current.draft.blameFlags },
        };
        const activeStep = current.cursor >= 0 ? current.steps[current.cursor] : null;
        if (activeStep && sameDraftSubject(draftFromStep(activeStep), nextDraft)) {
          return {
            ...state,
            activeRepo: repoPath,
            byRepo: {
              ...state.byRepo,
              [repoPath]: { ...current, draft: nextDraft },
            },
          };
        }
        const prefix = current.cursor >= 0 ? current.steps.slice(0, current.cursor + 1) : [];
        const step: InvestigationStep = {
          id: `inv-${++stepSeq}`,
          ...nextDraft,
          blameFlags: { ...nextDraft.blameFlags },
          label: label ?? describeStepLabel(nextDraft),
          createdAt: Date.now(),
        };
        const nextSteps = [...prefix, step].slice(-MAX_TRAIL_STEPS);
        return {
          ...state,
          activeRepo: repoPath,
          byRepo: {
            ...state.byRepo,
            [repoPath]: {
              ...current,
              draft: nextDraft,
              steps: nextSteps,
              cursor: nextSteps.length - 1,
            },
          },
        };
      });
    },

    goBack(repoPath: string | null) {
      if (!repoPath) return;
      update((state) => {
        const current = ensureRepo(state, repoPath);
        if (current.cursor <= 0) return state;
        const nextCursor = current.cursor - 1;
        const step = current.steps[nextCursor];
        if (!step) return state;
        return {
          ...state,
          byRepo: {
            ...state.byRepo,
            [repoPath]: {
              ...current,
              cursor: nextCursor,
              draft: draftFromStep(step),
            },
          },
        };
      });
    },

    goForward(repoPath: string | null) {
      if (!repoPath) return;
      update((state) => {
        const current = ensureRepo(state, repoPath);
        if (current.cursor < 0 || current.cursor >= current.steps.length - 1) return state;
        const nextCursor = current.cursor + 1;
        const step = current.steps[nextCursor];
        if (!step) return state;
        return {
          ...state,
          byRepo: {
            ...state.byRepo,
            [repoPath]: {
              ...current,
              cursor: nextCursor,
              draft: draftFromStep(step),
            },
          },
        };
      });
    },

    jumpToStep(repoPath: string | null, index: number) {
      if (!repoPath) return;
      update((state) => {
        const current = ensureRepo(state, repoPath);
        if (index < 0 || index >= current.steps.length) return state;
        const step = current.steps[index];
        if (!step) return state;
        return {
          ...state,
          byRepo: {
            ...state.byRepo,
            [repoPath]: {
              ...current,
              cursor: index,
              draft: draftFromStep(step),
            },
          },
        };
      });
    },

    seed(repoPath: string | null, seed: InvestigationSeed) {
      if (!repoPath) return;
      update((state) => {
        const current = ensureRepo(state, repoPath);
        const nextMode = seed.mode ?? current.draft.mode;
        const nextDraft: InvestigationDraft = {
          ...current.draft,
          mode: nextMode,
          query: seed.query !== undefined ? seed.query : current.draft.query,
          filePath: seed.filePath !== undefined ? seed.filePath : current.draft.filePath,
          revision: seed.revision !== undefined ? (seed.revision ?? "") : current.draft.revision,
          lineStart: seed.lineStart != null && seed.lineStart >= 1 ? seed.lineStart : current.draft.lineStart,
          lineEnd:
            seed.lineEnd != null && seed.lineEnd >= 1
              ? Math.max(seed.lineEnd, seed.lineStart ?? current.draft.lineStart)
              : current.draft.lineEnd,
          ignoreCase: seed.ignoreCase !== undefined ? seed.ignoreCase : current.draft.ignoreCase,
          followRenames: seed.followRenames !== undefined ? seed.followRenames : current.draft.followRenames,
          blameFlags: seed.blameOptions
            ? {
                ignore_whitespace: seed.blameOptions.ignore_whitespace ?? current.draft.blameFlags.ignore_whitespace,
                detect_moved: seed.blameOptions.detect_moved ?? current.draft.blameFlags.detect_moved,
                detect_copied: seed.blameOptions.detect_copied ?? current.draft.blameFlags.detect_copied,
                ignore_revs_file:
                  seed.blameOptions.ignore_revs_file ?? current.draft.blameFlags.ignore_revs_file,
              }
            : { ...current.draft.blameFlags },
          selectedCommitId:
            seed.selectedCommitId !== undefined ? seed.selectedCommitId : current.draft.selectedCommitId,
          selectedPath: seed.filePath !== undefined ? seed.filePath || null : current.draft.selectedPath,
          inspectorTab:
            seed.inspectorTab ?? (nextMode === "blame" ? "blame" : "diff"),
        };
        return {
          ...state,
          activeRepo: repoPath,
          byRepo: {
            ...state.byRepo,
            [repoPath]: {
              ...current,
              draft: nextDraft,
              pendingRunNonce: seed.autoRun ? current.pendingRunNonce + 1 : current.pendingRunNonce,
            },
          },
        };
      });
    },

    clearTrail(repoPath: string | null) {
      if (!repoPath) return;
      update((state) => {
        const current = ensureRepo(state, repoPath);
        return {
          ...state,
          byRepo: {
            ...state.byRepo,
            [repoPath]: {
              ...current,
              steps: [],
              cursor: -1,
            },
          },
        };
      });
    },
  };
}

export const investigationStore = createInvestigationStore();

export const activeInvestigation = derived(investigationStore, ($store) => {
  if (!$store.activeRepo) return createEmptyRepoState();
  return $store.byRepo[$store.activeRepo] ?? createEmptyRepoState();
});
