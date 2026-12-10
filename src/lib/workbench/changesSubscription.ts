import { listen } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import { createWorkbenchChanges, type WorkbenchSubscriber } from "./changes";
import { explainError } from "./workbenchError";

const workbenchChanges = createWorkbenchChanges({ listen, explain: (cause) => explainError(cause) });

/**
 * Follow the host's `workbench-changed` events through the one shared
 * subscription (`changes.ts`): each write reaches a subscriber once. Outside
 * the desktop host there is no event, and nothing is subscribed.
 */
export function subscribeWorkbenchChanges(subscriber: WorkbenchSubscriber): () => void {
  return isTauri() ? workbenchChanges.subscribe(subscriber) : () => {};
}
