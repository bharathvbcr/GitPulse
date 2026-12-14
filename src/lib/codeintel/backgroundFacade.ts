/**
 * Lazy startup facade for background code-intelligence coordinators
 * (`liveIndex` and `autoInit`).
 *
 * Startup callers (`App.svelte`, `repoStore.ts`, `externalTools.ts`) forward
 * repository scope and file-change notifications through this facade so the
 * heavy background indexers load asynchronously after first paint rather than
 * entering the initial preload graph. Once registered (including in unit tests
 * that import `autoInit` / `liveIndex` directly), calls dispatch synchronously.
 */
import type { LiveIndexController } from "./liveIndex";
import type { AutoInitController } from "./autoInit";

let registeredLiveIndex: LiveIndexController | null = null;
let registeredAutoInit: AutoInitController | null = null;
let liveIndexPromise: Promise<LiveIndexController> | null = null;
let autoInitPromise: Promise<AutoInitController> | null = null;

export function registerLiveIndex(ctrl: LiveIndexController): void {
  registeredLiveIndex = ctrl;
}

export function registerAutoInit(ctrl: AutoInitController): void {
  registeredAutoInit = ctrl;
}

function loadLiveIndex(): Promise<LiveIndexController> {
  if (registeredLiveIndex) return Promise.resolve(registeredLiveIndex);
  if (!liveIndexPromise) {
    liveIndexPromise = import("./liveIndex").then((m) => {
      registeredLiveIndex = m.liveIndex;
      return m.liveIndex;
    });
  }
  return liveIndexPromise;
}

function loadAutoInit(): Promise<AutoInitController> {
  if (registeredAutoInit) return Promise.resolve(registeredAutoInit);
  if (!autoInitPromise) {
    autoInitPromise = import("./autoInit").then((m) => {
      registeredAutoInit = m.autoInit;
      return m.autoInit;
    });
  }
  return autoInitPromise;
}

export const liveIndexFacade = {
  setScope(scope: Parameters<LiveIndexController["setScope"]>[0]): void {
    if (registeredLiveIndex) {
      registeredLiveIndex.setScope(scope);
      return;
    }
    void loadLiveIndex().then((ctrl) => ctrl.setScope(scope));
  },
  onRepoChanged(repoPath: string): void {
    if (registeredLiveIndex) {
      registeredLiveIndex.onRepoChanged(repoPath);
      return;
    }
    void loadLiveIndex().then((ctrl) => ctrl.onRepoChanged(repoPath));
  },
  onBuildProgress(repoPath: string, stage: number, totalStages: number): void {
    if (registeredLiveIndex) {
      registeredLiveIndex.onBuildProgress(repoPath, stage, totalStages);
      return;
    }
    void loadLiveIndex().then((ctrl) => ctrl.onBuildProgress(repoPath, stage, totalStages));
  },
};

export const autoInitFacade = {
  setScope(scope: Parameters<AutoInitController["setScope"]>[0]): void {
    if (registeredAutoInit) {
      registeredAutoInit.setScope(scope);
      return;
    }
    void loadAutoInit().then((ctrl) => ctrl.setScope(scope));
  },
  onToolsChanged(): void {
    if (registeredAutoInit) {
      registeredAutoInit.onToolsChanged();
      return;
    }
    void loadAutoInit().then((ctrl) => ctrl.onToolsChanged());
  },
};
