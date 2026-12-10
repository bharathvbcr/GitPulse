/**
 * Shared pure logic for `MaviComposerSurface.svelte`.
 *
 * Kept framework-free so the reconciled keyboard guards, trigger dismissal
 * semantics, and async listing helpers can be verified directly in Vitest
 * without a browser DOM.
 */
import type { ActiveTrigger } from "./composerTriggers";

export interface ComposerKeyEventLike {
  readonly key: string;
  readonly keyCode?: number;
  readonly isComposing?: boolean;
  readonly shiftKey?: boolean;
  readonly metaKey?: boolean;
  readonly ctrlKey?: boolean;
  readonly altKey?: boolean;
}

export interface ComposerKeydownContext {
  readonly activeTrigger: ActiveTrigger | null;
  readonly itemCount: number;
  readonly sendKey: "enter" | "mod_enter";
  readonly working: boolean;
  readonly text: string;
  readonly attachmentCount: number;
}

export type ComposerKeydownAction =
  | { readonly kind: "ignore" }
  | { readonly kind: "nav_down" }
  | { readonly kind: "nav_up" }
  | { readonly kind: "dismiss_trigger"; readonly dismissedKey: string }
  | { readonly kind: "select_trigger" }
  | { readonly kind: "submit" }
  | { readonly kind: "escape_empty" };

/**
 * Stable identity for a trigger token so dismissing via Escape or blur keeps
 * that specific token closed while the user continues editing its query.
 */
export function triggerKey(trigger: ActiveTrigger): string {
  return `${trigger.kind}:${trigger.start}`;
}

/**
 * Returns `rawTrigger` unless its `kind:start` identity matches `dismissedKey`.
 */
export function resolveActiveTrigger(
  rawTrigger: ActiveTrigger | null,
  dismissedKey: string | null,
): ActiveTrigger | null {
  if (!rawTrigger) return null;
  return triggerKey(rawTrigger) === dismissedKey ? null : rawTrigger;
}

/**
 * Classifies a textarea `keydown` event for both Mavi composer surfaces.
 *
 * Guard order:
 * 1. IME composition (`isComposing` or WebKit `keyCode === 229`) always wins
 *    so confirming an IME candidate never selects a trigger item or submits.
 * 2. Active trigger navigation/dismissal/selection (plain Enter only, never
 *    with Shift/Meta/Ctrl/Alt).
 * 3. Submit on Enter (`enter` requires no modifiers; `mod_enter` requires
 *    Meta or Ctrl without Shift or Alt).
 * 4. Escape when idle-empty while the agent is working interrupts the turn.
 */
export function classifyComposerKeydown(
  event: ComposerKeyEventLike,
  ctx: ComposerKeydownContext,
): ComposerKeydownAction {
  // keyCode 229 is the Enter that confirms an IME composition in WebKit.
  if (event.isComposing || event.keyCode === 229) {
    return { kind: "ignore" };
  }

  const noModifiers = !event.shiftKey && !event.metaKey && !event.ctrlKey && !event.altKey;

  if (ctx.activeTrigger) {
    if (event.key === "ArrowDown" && ctx.itemCount > 0) {
      return { kind: "nav_down" };
    }
    if (event.key === "ArrowUp" && ctx.itemCount > 0) {
      return { kind: "nav_up" };
    }
    if (event.key === "Escape") {
      return { kind: "dismiss_trigger", dismissedKey: triggerKey(ctx.activeTrigger) };
    }
    if (ctx.itemCount > 0 && (event.key === "Tab" || (event.key === "Enter" && noModifiers))) {
      return { kind: "select_trigger" };
    }
  }

  if (event.key === "Enter") {
    if (ctx.sendKey === "mod_enter") {
      if ((event.metaKey || event.ctrlKey) && !event.shiftKey && !event.altKey) {
        return { kind: "submit" };
      }
    } else if (noModifiers) {
      return { kind: "submit" };
    }
  } else if (event.key === "Escape" && ctx.working && !ctx.text && ctx.attachmentCount === 0) {
    return { kind: "escape_empty" };
  }

  return { kind: "ignore" };
}

/**
 * Seeds a repo file list from `peek` when available and refreshes via `list`,
 * retaining the seeded or previously held list if `list` rejects.
 */
export async function fetchRepoFilesRetainingCache(
  path: string,
  deps: {
    readonly peek: (repoPath: string) => readonly string[] | null | undefined;
    readonly list: (repoPath: string) => Promise<readonly string[]>;
    readonly onSeed: (files: readonly string[]) => void;
    readonly onResolved: (files: readonly string[]) => void;
    readonly onLoadingChange: (loading: boolean) => void;
    readonly isCurrentPath: (repoPath: string) => boolean;
  },
): Promise<void> {
  const cached = deps.peek(path);
  if (cached) {
    deps.onSeed(cached);
  }
  deps.onLoadingChange(true);
  try {
    const files = await deps.list(path);
    if (deps.isCurrentPath(path)) {
      deps.onResolved(files);
    }
  } catch {
    /* keep whatever listing is already held */
  } finally {
    if (deps.isCurrentPath(path)) {
      deps.onLoadingChange(false);
    }
  }
}

/**
 * Fires both agent model catalog requests and absorbs rejections so neither
 * trigger popups nor toolbar popovers surface unhandled promise rejections.
 */
export function requestAgentModelCatalogs(
  load: (launcher: "claude" | "agy") => Promise<unknown>,
): Promise<void> {
  return Promise.all([
    Promise.resolve()
      .then(() => load("claude"))
      .catch(() => {}),
    Promise.resolve()
      .then(() => load("agy"))
      .catch(() => {}),
  ]).then(() => {});
}
