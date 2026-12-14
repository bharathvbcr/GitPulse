import { get } from "svelte/store";
import { listen } from "@tauri-apps/api/event";
import { isTauri } from "../platform";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import { sessionByNativeId, terminalSessions } from "../terminal/sessionRegistry";
import { focusTerminalSession } from "../terminal/sessionFocus";
import { requestReveal } from "../files/revealRequests";
import { composeMaviThread } from "../mavi/navigate";
import {
  broadcastDiffSelection,
  POPOUT_FOCUS_MAIN_EVENT,
  type PopoutFocusAction,
} from "./popout";

/**
 * Installs main-window coordination for detached popout windows:
 * 1. Broadcasts active diff selection changes via the Rust coordinator so
 *    detached DiffViewer windows with `Follow main` stay in sync.
 * 2. Listens for `waylode:popout-focus-main` cross-surface navigation requests
 *    routed from detached windows.
 */
export function installMainPopoutCoordinator(
  onError?: (error: unknown) => void,
): () => void {
  let disposed = false;
  let unlistenTauri: (() => void) | null = null;
  let lastBroadcastSig = "";

  const unsubRepo = repoStore.subscribe((state) => {
    if (!state.currentPath) return;
    const sig = JSON.stringify([
      state.currentPath,
      state.selectedFilePath,
      state.selectedCommitId,
      state.selectedCompareBase,
      state.selectedIsStaged,
      state.selectionKind,
      state.selectedIgnoreWhitespace,
    ]);
    if (sig === lastBroadcastSig) return;
    lastBroadcastSig = sig;
    if (!state.selectedFilePath && !state.selectedCommitId && !state.selectedCompareBase) {
      return;
    }
    void broadcastDiffSelection({
      repoPath: state.currentPath,
      filePath: state.selectedFilePath,
      commitId: state.selectedCommitId,
      compareBase: state.selectedCompareBase,
      isStaged: state.selectedIsStaged,
      selectionKind: state.selectionKind,
      ignoreWhitespace: state.selectedIgnoreWhitespace,
    });
  });

  const handlePopoutFocusAction = async (action: PopoutFocusAction | null | undefined) => {
    if (!action) return;
    if (action.repoPath && get(repoStore).currentPath !== action.repoPath) {
      await repoStore.openRepo(action.repoPath);
    }
    if (action.surface === "agents") {
      interfaceStore.setGlobalSurface("agents");
      return;
    }
    if (action.surface === "fleet") {
      interfaceStore.setGlobalSurface("fleet");
      return;
    }
    if (action.surface === "tasks") {
      interfaceStore.setGlobalSurface("tasks");
      return;
    }
    if (action.tab === "mavi") {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab("mavi");
      if (action.maviPrompt) composeMaviThread(action.maviPrompt);
      return;
    }
    if (action.tab === "code") {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab("code");
      if (action.filePath) {
        requestReveal(action.filePath, action.line ?? null);
      }
      return;
    }
    if (action.tab) {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab(action.tab);
    }
    if (action.sessionId) {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setTerminalOpen(true);
      const record = sessionByNativeId(get(terminalSessions), action.sessionId);
      if (record) {
        await focusTerminalSession(record);
      }
    }
  };

  const onWindowFocusMain = (event: Event) => {
    const detail = (event as CustomEvent<PopoutFocusAction | null | undefined>).detail;
    void handlePopoutFocusAction(detail);
  };
  window.addEventListener(POPOUT_FOCUS_MAIN_EVENT, onWindowFocusMain);

  if (isTauri()) {
    void listen<PopoutFocusAction>(POPOUT_FOCUS_MAIN_EVENT, (event) => {
      void handlePopoutFocusAction(event.payload);
    }).then(
      (unlisten) => {
        if (disposed) unlisten();
        else unlistenTauri = unlisten;
      },
      (error) => onError?.(error),
    );
  }

  return () => {
    disposed = true;
    unsubRepo();
    window.removeEventListener(POPOUT_FOCUS_MAIN_EVENT, onWindowFocusMain);
    unlistenTauri?.();
  };
}
