import { bindForegroundChanges, isBackgroundDocument, type ForegroundDocument } from "../runtime/foreground";
import { isFeatureDisabled, sectionDisabled } from "../features/clamp";
import type { RepoChange } from "../repos/events";
import type { BackgroundScope } from "./pacedQueue";

interface WorkspaceScope {
  currentPath: string | null;
  openTabs: ReadonlyArray<{ path: string }>;
}

interface FeatureScope {
  disabled: readonly string[];
}

/** Inactive scope passed to background queues whose owning feature is disabled. */
export const EMPTY_BACKGROUND_SCOPE: BackgroundScope = Object.freeze({
  activeKey: null,
  retainedKeys: [],
  visible: false,
});

function sameStringList(a: readonly string[], b: readonly string[]): boolean {
  return a.length === b.length && a.every((value, index) => value === b[index]);
}

/** One lifecycle adapter for all background queues, with no idle timer. */
export function installBackgroundScope(options: {
  subscribe: (listener: (workspace: WorkspaceScope) => void) => () => void;
  subscribeFeatures?: (listener: (features: FeatureScope) => void) => () => void;
  target: ForegroundDocument & EventTarget;
  /** Focus and blur land here. Omitted uses `window` only when `target` is `document`. */
  frame?: EventTarget | null;
  apply: (scope: BackgroundScope, disabledFeatures?: readonly string[]) => void;
}): () => void {
  let workspace: WorkspaceScope = { currentPath: null, openTabs: [] };
  let disabledFeatures: readonly string[] = [];
  let previous: BackgroundScope | null = null;
  let previousDisabled: readonly string[] | null = null;
  let disposed = false;
  const invokeApply = (scope: BackgroundScope, disabled: readonly string[]) => {
    if (options.subscribeFeatures) {
      options.apply(scope, disabled);
    } else {
      options.apply(scope);
    }
  };
  function update(): void {
    if (disposed) return;
    const next: BackgroundScope = {
      activeKey: workspace.currentPath,
      retainedKeys: workspace.openTabs.map((tab) => tab.path),
      visible: !isBackgroundDocument(options.target),
    };
    if (
      previous &&
      previousDisabled &&
      previous.activeKey === next.activeKey &&
      previous.visible === next.visible &&
      sameStringList(previous.retainedKeys, next.retainedKeys) &&
      sameStringList(previousDisabled, disabledFeatures)
    ) {
      return;
    }
    previous = next;
    previousDisabled = [...disabledFeatures];
    invokeApply(next, previousDisabled);
  }
  const frame = options.frame !== undefined
    ? options.frame
    : options.target === (typeof document === "undefined" ? null : document) && typeof window !== "undefined"
      ? window
      : null;
  const unsubscribe = options.subscribe((next) => { workspace = next; update(); });
  const unsubscribeFeatures = options.subscribeFeatures?.((next) => {
    disabledFeatures = next.disabled;
    update();
  });
  const unbind = bindForegroundChanges(options.target, frame, update);
  update();
  return () => {
    if (disposed) return;
    disposed = true;
    unsubscribe();
    unsubscribeFeatures?.();
    unbind();
    invokeApply(EMPTY_BACKGROUND_SCOPE, disabledFeatures);
  };
}

/**
 * File-derived watcher targets gated by the current disabled feature set.
 * Suppresses Code Map indexing, docs refresh, and Insights metric invalidations
 * whenever their owning views, sections, or background flags are turned off.
 */
export function createFileDerivedTargets(deps: {
  disabledFeatures: () => readonly string[];
  invalidateMetrics: (repo: string, touched: RepoChange | null, disabled: readonly string[]) => void;
  onCodeIndexChanged: (repo: string) => void;
  onDocsChanged: (repo: string) => void;
}) {
  return {
    metrics: (repo: string, touched: RepoChange | null) => {
      deps.invalidateMetrics(repo, touched, deps.disabledFeatures());
    },
    codeIndex: (repo: string) => {
      const disabled = deps.disabledFeatures();
      if (
        sectionDisabled("code", "map", disabled) ||
        isFeatureDisabled("bg:devmap-live-refresh", disabled)
      ) {
        return;
      }
      deps.onCodeIndexChanged(repo);
    },
    docs: (repo: string) => {
      const disabled = deps.disabledFeatures();
      if (sectionDisabled("code", "map", disabled)) return;
      deps.onDocsChanged(repo);
    },
  };
}
