import { bindForegroundChanges, isBackgroundDocument, type ForegroundDocument } from "../runtime/foreground";
import { sectionDisabled, viewDisabled } from "../features/clamp";
import type { RepoChange } from "../repos/events";
import type { BackgroundScope } from "./pacedQueue";

/** Scope passed to background controllers while their owning view or section is disabled. */
export const EMPTY_BACKGROUND_SCOPE: BackgroundScope = {
  activeKey: null,
  retainedKeys: [],
  visible: false,
};

export interface BackgroundScopeTargets {
  liveIndex(scope: BackgroundScope): void;
  autoInit(scope: BackgroundScope): void;
  docsVault(scope: BackgroundScope): void;
  repoMetrics(scope: BackgroundScope): void;
}

/**
 * Applies `scope` to each background controller, substituting
 * {@link EMPTY_BACKGROUND_SCOPE} for controllers whose owning view or section
 * is disabled in Settings → Features.
 */
export function applyFeatureGatedBackgroundScope(
  scope: BackgroundScope,
  disabled: readonly string[],
  targets: BackgroundScopeTargets,
): void {
  const codeMapScope = sectionDisabled("code", "map", disabled)
    ? EMPTY_BACKGROUND_SCOPE
    : scope;
  const insightsScope = viewDisabled("insights", disabled)
    ? EMPTY_BACKGROUND_SCOPE
    : scope;
  targets.liveIndex(codeMapScope);
  targets.autoInit(codeMapScope);
  targets.docsVault(codeMapScope);
  targets.repoMetrics(insightsScope);
}

export interface FileDerivedTargets {
  metrics(repo: string, touched: RepoChange | null): void;
  codeIndex(repo: string): void;
  docs(repo: string): void;
}

/**
 * Wraps file-derived repo-change targets so watcher and poll events do not
 * wake controllers whose owning view or section is disabled.
 */
export function createFeatureGatedFileTargets(
  getDisabled: () => readonly string[],
  targets: FileDerivedTargets,
): FileDerivedTargets {
  return {
    metrics: (repo, touched) => {
      if (viewDisabled("insights", getDisabled())) return;
      targets.metrics(repo, touched);
    },
    codeIndex: (repo) => {
      if (sectionDisabled("code", "map", getDisabled())) return;
      targets.codeIndex(repo);
    },
    docs: (repo) => {
      if (sectionDisabled("code", "map", getDisabled())) return;
      targets.docs(repo);
    },
  };
}

interface WorkspaceScope {
  currentPath: string | null;
  openTabs: ReadonlyArray<{ path: string }>;
}

/** One lifecycle adapter for all background queues, with no idle timer. */
export function installBackgroundScope(options: {
  subscribe: (listener: (workspace: WorkspaceScope) => void) => () => void;
  /** Optional feature-state store; when provided, disabled-set changes re-apply the current scope immediately. */
  subscribeFeatures?: (listener: (features: { disabled: readonly string[] }) => void) => () => void;
  target: ForegroundDocument & EventTarget;
  /** Focus and blur land here. Omitted uses `window` only when `target` is `document`. */
  frame?: EventTarget | null;
  apply: (scope: BackgroundScope) => void;
}): () => void {
  let workspace: WorkspaceScope = { currentPath: null, openTabs: [] };
  let previous: BackgroundScope | null = null;
  let previousDisabled: readonly string[] | null = null;
  let disabled: readonly string[] = [];
  let disposed = false;
  function update(): void {
    if (disposed) return;
    const next: BackgroundScope = {
      activeKey: workspace.currentPath,
      retainedKeys: workspace.openTabs.map((tab) => tab.path),
      visible: !isBackgroundDocument(options.target),
    };
    const scopeUnchanged = previous !== null &&
      previous.activeKey === next.activeKey &&
      previous.visible === next.visible &&
      previous.retainedKeys.length === next.retainedKeys.length &&
      previous.retainedKeys.every((key, i) => key === next.retainedKeys[i]);
    const featuresUnchanged = previousDisabled !== null &&
      previousDisabled.length === disabled.length &&
      previousDisabled.every((id, i) => id === disabled[i]);
    if (scopeUnchanged && featuresUnchanged) return;
    previous = next;
    previousDisabled = disabled;
    options.apply(next);
  }
  const frame = options.frame !== undefined
    ? options.frame
    : options.target === (typeof document === "undefined" ? null : document) && typeof window !== "undefined"
      ? window
      : null;
  const unsubscribe = options.subscribe((next) => { workspace = next; update(); });
  const unsubscribeFeatures = options.subscribeFeatures
    ? options.subscribeFeatures((next) => { disabled = next.disabled; update(); })
    : () => {};
  const unbind = bindForegroundChanges(options.target, frame, update);
  update();
  return () => {
    if (disposed) return;
    disposed = true;
    unsubscribe();
    unsubscribeFeatures();
    unbind();
    options.apply(EMPTY_BACKGROUND_SCOPE);
  };
}
