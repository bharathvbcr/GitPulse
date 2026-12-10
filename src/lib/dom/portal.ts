export type PortalTarget = string | HTMLElement;

/**
 * Selector for the top-level protected sibling host in `App.svelte` that sits
 * outside every `data-waylode-moddable="true"` ancestor and mounts modal
 * supervision overlays (such as the terminal bypass acknowledgement dialog).
 */
export const SUPERVISION_OVERLAY_HOST_SELECTOR = '[data-waylode-supervision-host="true"]';

/**
 * Resolves the top-level protected supervision overlay host when mounted in
 * `App.svelte`, falling back to `"body"` in standalone harnesses that do not
 * render the full app shell.
 */
export function resolveSupervisionOverlayTarget(): PortalTarget {
  if (typeof document === "undefined") return SUPERVISION_OVERLAY_HOST_SELECTOR;
  const host = document.querySelector(SUPERVISION_OVERLAY_HOST_SELECTOR);
  return host instanceof HTMLElement ? host : "body";
}

/**
 * Resolve a portal destination without assuming a DOM exists. Under SSR or a
 * bare Node test environment (`typeof document === "undefined"`) there is
 * nowhere to move the node, so callers keep it in place instead of crashing.
 */
export function resolvePortalTarget(target: PortalTarget): HTMLElement | null {
  if (typeof document === "undefined") return null;
  const resolved =
    typeof target === "string" ? document.querySelector(target) : target;
  return resolved instanceof HTMLElement ? resolved : null;
}

/**
 * Svelte action: relocate a node to a high-level container (document.body by
 * default) on mount, and unmount it on destroy.
 *
 * Viewport-fixed popovers must live outside paint-contained subtrees such as
 * `.gp-pane`: `contain: paint` turns those elements into containing blocks for
 * `position: fixed` descendants (clipping the popover to the pane) and into
 * stacking contexts (trapping the popover below sibling panes regardless of
 * its own z-index). Rendering through the body sidesteps both.
 *
 * Destroy must *remove* the node, not put it back at the original parent.
 * Svelte 5's `destroy_effect()` walks `nodes.start..end` at the original
 * location *before* action teardown; a portaled node is no longer in that
 * range, so the walk misses it. Re-parenting to home would resurrect a
 * leftover overlay after the component has already closed it — a dropdown
 * that cannot dismiss, because closed state no longer owns the node.
 */
export function portal(node: HTMLElement, target: PortalTarget = "body") {
  const attach = (next: PortalTarget) => {
    const destination = resolvePortalTarget(next);
    if (destination && destination !== node.parentElement) {
      destination.appendChild(node);
    }
  };
  attach(target);
  return {
    update(next: PortalTarget) {
      target = next;
      attach(target);
    },
    destroy() {
      node.remove();
    },
  };
}
