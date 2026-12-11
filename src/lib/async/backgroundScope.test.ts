import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import { resetForegroundFocus } from "../runtime/foreground";
import {
  applyFeatureGatedBackgroundScope,
  createFeatureGatedFileTargets,
  EMPTY_BACKGROUND_SCOPE,
  installBackgroundScope,
} from "./backgroundScope";
import { createPacedQueue, type BackgroundScope } from "./pacedQueue";

class Visibility extends EventTarget {
  visibilityState: DocumentVisibilityState = "visible";
  set(value: DocumentVisibilityState) {
    this.visibilityState = value;
    this.dispatchEvent(new Event("visibilitychange"));
  }
}

beforeEach(() => { resetForegroundFocus(); vi.useFakeTimers(); });
afterEach(() => { resetForegroundFocus(); vi.useRealTimers(); });

it("updates both queue consumers on workspace/visibility changes and unwires on teardown", () => {
  const workspace = writable({ currentPath: "/a", openTabs: [{ path: "/a" }, { path: "/b" }] });
  const target = new Visibility();
  const apply = vi.fn<(scope: BackgroundScope) => void>();
  const dispose = installBackgroundScope({ subscribe: workspace.subscribe, target, apply });
  expect(apply).toHaveBeenCalledExactlyOnceWith({ activeKey: "/a", retainedKeys: ["/a", "/b"], visible: true });
  for (let i = 0; i < 10_000; i++) workspace.update((state) => ({ ...state }));
  expect(apply).toHaveBeenCalledTimes(1);
  target.set("hidden");
  expect(apply).toHaveBeenLastCalledWith({ activeKey: "/a", retainedKeys: ["/a", "/b"], visible: false });
  workspace.update((state) => ({ ...state, currentPath: "/b" }));
  expect(apply).toHaveBeenCalledTimes(3);
  target.set("visible");
  expect(apply).toHaveBeenCalledTimes(4);
  dispose();
  dispose();
  expect(apply).toHaveBeenLastCalledWith({ activeKey: null, retainedKeys: [], visible: false });
  workspace.update((state) => ({ ...state, currentPath: "/a" }));
  target.set("hidden");
  expect(apply).toHaveBeenCalledTimes(5);
  expect(vi.getTimerCount()).toBe(0);
});

it("keeps two independent queues dormant through a 50,000-event background storm", async () => {
  const target = new Visibility();
  target.set("hidden");
  const workspace = writable({ currentPath: "/a", openTabs: [{ path: "/a" }, { path: "/b" }] });
  const calls = vi.fn<(key: string, isCurrent: () => boolean) => Promise<void>>(async () => {});
  const queues = Array.from({ length: 2 }, () => createPacedQueue({
    debounceMs: 200, maxWaitMs: 1_000, restMs: 1_000, capacity: 64,
    run: calls, onError: vi.fn(), onOverflow: vi.fn(),
  }));
  const dispose = installBackgroundScope({ subscribe: workspace.subscribe, target,
    apply: (scope) => { for (const queue of queues) queue.setScope(scope); },
  });
  for (let i = 0; i < 50_000; i++) {
    for (const queue of queues) queue.enqueue(i % 2 ? "/a" : "/b");
  }
  await vi.advanceTimersByTimeAsync(120_000);
  expect(calls).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
  target.set("visible");
  await vi.advanceTimersByTimeAsync(200);
  expect(calls.mock.calls.map(([key]) => key)).toEqual(["/a", "/a"]);
  dispose();
  await vi.advanceTimersByTimeAsync(120_000);
  expect(calls).toHaveBeenCalledTimes(2);
  expect(queues.every((queue) => !queue.isPending("/b"))).toBe(true);
});

it("keeps queues paused when the window blurs while visibility stays visible", () => {
  const workspace = writable({ currentPath: "/a", openTabs: [{ path: "/a" }] });
  const target = new Visibility();
  const frame = new EventTarget();
  const apply = vi.fn<(scope: BackgroundScope) => void>();
  const dispose = installBackgroundScope({ subscribe: workspace.subscribe, target, frame, apply });
  expect(target.visibilityState).toBe("visible");
  expect(apply).toHaveBeenLastCalledWith({ activeKey: "/a", retainedKeys: ["/a"], visible: true });
  frame.dispatchEvent(new Event("blur"));
  expect(target.visibilityState).toBe("visible");
  expect(apply).toHaveBeenLastCalledWith({ activeKey: "/a", retainedKeys: ["/a"], visible: false });
  workspace.update((state) => ({ ...state, currentPath: "/c", openTabs: [{ path: "/c" }] }));
  expect(apply).toHaveBeenLastCalledWith({ activeKey: "/c", retainedKeys: ["/c"], visible: false });
  frame.dispatchEvent(new Event("focus"));
  expect(apply).toHaveBeenLastCalledWith({ activeKey: "/c", retainedKeys: ["/c"], visible: true });
  dispose();
  frame.dispatchEvent(new Event("blur"));
  expect(apply).toHaveBeenLastCalledWith({ activeKey: null, retainedKeys: [], visible: false });
});

it("passes empty scopes to code-map or insights controllers when their owning feature is disabled", () => {
  const active: BackgroundScope = { activeKey: "/repo", retainedKeys: ["/repo"], visible: true };

  const capture = (disabled: readonly string[]) => {
    const liveIndex = vi.fn<(scope: BackgroundScope) => void>();
    const autoInit = vi.fn<(scope: BackgroundScope) => void>();
    const docsVault = vi.fn<(scope: BackgroundScope) => void>();
    const repoMetrics = vi.fn<(scope: BackgroundScope) => void>();
    applyFeatureGatedBackgroundScope(active, disabled, { liveIndex, autoInit, docsVault, repoMetrics });
    return {
      liveIndex: liveIndex.mock.calls[0]?.[0],
      autoInit: autoInit.mock.calls[0]?.[0],
      docsVault: docsVault.mock.calls[0]?.[0],
      repoMetrics: repoMetrics.mock.calls[0]?.[0],
    };
  };

  expect(capture([])).toEqual({
    liveIndex: active,
    autoInit: active,
    docsVault: active,
    repoMetrics: active,
  });

  expect(capture(["view:code"])).toEqual({
    liveIndex: EMPTY_BACKGROUND_SCOPE,
    autoInit: EMPTY_BACKGROUND_SCOPE,
    docsVault: EMPTY_BACKGROUND_SCOPE,
    repoMetrics: active,
  });

  expect(capture(["section:code:map"])).toEqual({
    liveIndex: EMPTY_BACKGROUND_SCOPE,
    autoInit: EMPTY_BACKGROUND_SCOPE,
    docsVault: EMPTY_BACKGROUND_SCOPE,
    repoMetrics: active,
  });

  expect(capture(["view:insights"])).toEqual({
    liveIndex: active,
    autoInit: active,
    docsVault: active,
    repoMetrics: EMPTY_BACKGROUND_SCOPE,
  });

  expect(capture(["view:code", "view:insights"])).toEqual({
    liveIndex: EMPTY_BACKGROUND_SCOPE,
    autoInit: EMPTY_BACKGROUND_SCOPE,
    docsVault: EMPTY_BACKGROUND_SCOPE,
    repoMetrics: EMPTY_BACKGROUND_SCOPE,
  });
});

it("re-applies background scopes immediately when feature toggles change", () => {
  const workspace = writable({ currentPath: "/repo", openTabs: [{ path: "/repo" }] });
  const features = writable<{ disabled: readonly string[] }>({ disabled: ["view:code"] });
  const target = new Visibility();
  const liveIndex = vi.fn<(scope: BackgroundScope) => void>();
  const autoInit = vi.fn<(scope: BackgroundScope) => void>();
  const docsVault = vi.fn<(scope: BackgroundScope) => void>();
  const repoMetrics = vi.fn<(scope: BackgroundScope) => void>();

  let currentDisabled: readonly string[] = ["view:code"];
  const unsub = features.subscribe((s) => { currentDisabled = s.disabled; });

  const dispose = installBackgroundScope({
    subscribe: workspace.subscribe,
    subscribeFeatures: features.subscribe,
    target,
    apply: (scope) => {
      applyFeatureGatedBackgroundScope(scope, currentDisabled, {
        liveIndex,
        autoInit,
        docsVault,
        repoMetrics,
      });
    },
  });

  const expectedActive: BackgroundScope = { activeKey: "/repo", retainedKeys: ["/repo"], visible: true };
  expect(liveIndex).toHaveBeenLastCalledWith(EMPTY_BACKGROUND_SCOPE);
  expect(autoInit).toHaveBeenLastCalledWith(EMPTY_BACKGROUND_SCOPE);
  expect(docsVault).toHaveBeenLastCalledWith(EMPTY_BACKGROUND_SCOPE);
  expect(repoMetrics).toHaveBeenLastCalledWith(expectedActive);

  // Turning view:code back on resumes background scope wiring immediately.
  features.set({ disabled: [] });
  expect(liveIndex).toHaveBeenLastCalledWith(expectedActive);
  expect(autoInit).toHaveBeenLastCalledWith(expectedActive);
  expect(docsVault).toHaveBeenLastCalledWith(expectedActive);
  expect(repoMetrics).toHaveBeenLastCalledWith(expectedActive);

  // Turning view:insights off immediately passes empty scope to repoMetrics only.
  features.set({ disabled: ["view:insights"] });
  expect(liveIndex).toHaveBeenLastCalledWith(expectedActive);
  expect(autoInit).toHaveBeenLastCalledWith(expectedActive);
  expect(docsVault).toHaveBeenLastCalledWith(expectedActive);
  expect(repoMetrics).toHaveBeenLastCalledWith(EMPTY_BACKGROUND_SCOPE);

  dispose();
  unsub();
});

it("skips file-derived target callbacks when their owning view or section is disabled", () => {
  let disabled: readonly string[] = [];
  const metrics = vi.fn();
  const codeIndex = vi.fn();
  const docs = vi.fn();
  const targets = createFeatureGatedFileTargets(() => disabled, { metrics, codeIndex, docs });

  targets.metrics("/repo", null);
  targets.codeIndex("/repo");
  targets.docs("/repo");
  expect(metrics).toHaveBeenCalledTimes(1);
  expect(codeIndex).toHaveBeenCalledTimes(1);
  expect(docs).toHaveBeenCalledTimes(1);

  disabled = ["section:code:map"];
  targets.metrics("/repo", null);
  targets.codeIndex("/repo");
  targets.docs("/repo");
  expect(metrics).toHaveBeenCalledTimes(2);
  expect(codeIndex).toHaveBeenCalledTimes(1);
  expect(docs).toHaveBeenCalledTimes(1);

  disabled = ["view:code"];
  targets.codeIndex("/repo");
  targets.docs("/repo");
  expect(codeIndex).toHaveBeenCalledTimes(1);
  expect(docs).toHaveBeenCalledTimes(1);

  disabled = ["view:insights"];
  targets.metrics("/repo", null);
  targets.codeIndex("/repo");
  targets.docs("/repo");
  expect(metrics).toHaveBeenCalledTimes(2);
  expect(codeIndex).toHaveBeenCalledTimes(2);
  expect(docs).toHaveBeenCalledTimes(2);
});
