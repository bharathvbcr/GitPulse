import { bindForegroundChanges, isBackgroundDocument, type ForegroundDocument } from "../runtime/foreground";
import type { BackgroundScope } from "./pacedQueue";

interface WorkspaceScope {
  currentPath: string | null;
  openTabs: ReadonlyArray<{ path: string }>;
}

interface FeatureScope {
  disabled: readonly string[];
}

export const EMPTY_BACKGROUND_SCOPE: BackgroundScope = {
  activeKey: null,
  retainedKeys: [],
  visible: false,
};

/** One lifecycle adapter for all background queues, with no idle timer. */
export function installBackgroundScope(options: {
  subscribe: (listener: (workspace: WorkspaceScope) => void) => () => void;
  /** Optional feature-store subscription so disabling a view or section clears its queues immediately. */
  subscribeFeatures?: (listener: (features: FeatureScope) => void) => () => void;
  target: ForegroundDocument & EventTarget;
  /** Focus and blur land here. Omitted uses `window` only when `target` is `document`. */
  frame?: EventTarget | null;
  apply: (scope: BackgroundScope, disabled: readonly string[]) => void;
}): () => void {
  let workspace: WorkspaceScope = { currentPath: null, openTabs: [] };
  let disabled: readonly string[] = [];
  let previous: BackgroundScope | null = null;
  let previousDisabled: readonly string[] | null = null;
  let disposed = false;
  function update(): void {
    if (disposed) return;
    const next: BackgroundScope = {
      activeKey: workspace.currentPath,
      retainedKeys: workspace.openTabs.map((tab) => tab.path),
      visible: !isBackgroundDocument(options.target),
    };
    const sameScope =
      previous !== null &&
      previous.activeKey === next.activeKey &&
      previous.visible === next.visible &&
      previous.retainedKeys.length === next.retainedKeys.length &&
      previous.retainedKeys.every((key, i) => key === next.retainedKeys[i]);
    const sameDisabled =
      previousDisabled !== null &&
      previousDisabled.length === disabled.length &&
      previousDisabled.every((id, i) => id === disabled[i]);
    if (sameScope && sameDisabled) return;
    previous = next;
    previousDisabled = [...disabled];
    if (options.subscribeFeatures) {
      options.apply(next, disabled);
    } else {
      (options.apply as (scope: BackgroundScope) => void)(next);
    }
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
    if (options.subscribeFeatures) {
      options.apply(EMPTY_BACKGROUND_SCOPE, disabled);
    } else {
      (options.apply as (scope: BackgroundScope) => void)(EMPTY_BACKGROUND_SCOPE);
    }
  };
}
