export type WindowOverlayMode = "main" | "popout";

interface OverlayHostClaim {
  token: symbol;
  onOwnershipChange?: (isOwner: boolean) => void;
}

const documentHostQueues = new WeakMap<object, OverlayHostClaim[]>();

/**
 * Claims overlay host ownership for a webview document so at most one
 * `WindowOverlayHost` renders `ToastContainer`, `Tooltip`, and `PromptModal`
 * per document.
 *
 * When the active owner unmounts and releases its claim, the next mounted host
 * for that document is promoted automatically. Outside a browser document
 * (SSR / Node unit tests without a document), ownership is always granted.
 */
export function claimWindowOverlayHost(
  doc: object | null | undefined,
  onOwnershipChange?: (isOwner: boolean) => void,
): { isOwner: () => boolean; release: () => void } {
  if (!doc) {
    return {
      isOwner: () => true,
      release: () => {},
    };
  }

  const token = Symbol("window-overlay-host");
  const entry: OverlayHostClaim = { token, onOwnershipChange };
  let queue = documentHostQueues.get(doc);
  if (!queue) {
    queue = [];
    documentHostQueues.set(doc, queue);
  }
  queue.push(entry);

  let released = false;

  return {
    isOwner: () => {
      if (released) return false;
      const current = documentHostQueues.get(doc);
      return current !== undefined && current[0]?.token === token;
    },
    release: () => {
      if (released) return;
      released = true;
      const current = documentHostQueues.get(doc);
      if (!current) return;
      const idx = current.findIndex((candidate) => candidate.token === token);
      if (idx === -1) return;
      const wasOwner = idx === 0;
      current.splice(idx, 1);
      if (current.length === 0) {
        documentHostQueues.delete(doc);
        return;
      }
      if (wasOwner) {
        current[0]?.onOwnershipChange?.(true);
      }
    },
  };
}
