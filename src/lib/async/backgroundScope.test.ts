import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import { resetForegroundFocus } from "../runtime/foreground";
import {
  createFileDerivedTargets,
  EMPTY_BACKGROUND_SCOPE,
  installBackgroundScope,
} from "./backgroundScope";
import { sectionDisabled } from "../features/clamp";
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

it("reacts to featureStore toggles, passing empty scope when Code Map is disabled and resuming immediately on re-enable", () => {
  const workspace = writable({ currentPath: "/repo", openTabs: [{ path: "/repo" }] });
  const features = writable<{ disabled: readonly string[] }>({ disabled: [] });
  const target = new Visibility();
  const liveIndexScopes: BackgroundScope[] = [];
  const autoInitScopes: BackgroundScope[] = [];
  const docsScopes: BackgroundScope[] = [];

  const dispose = installBackgroundScope({
    subscribe: workspace.subscribe,
    subscribeFeatures: features.subscribe,
    target,
    apply: (scope, disabled = []) => {
      const codeMapScope = sectionDisabled("code", "map", disabled) ? EMPTY_BACKGROUND_SCOPE : scope;
      liveIndexScopes.push(codeMapScope);
      autoInitScopes.push(codeMapScope);
      docsScopes.push(codeMapScope);
    },
  });

  expect(liveIndexScopes.at(-1)).toEqual({ activeKey: "/repo", retainedKeys: ["/repo"], visible: true });

  // Turning off view:code immediately suppresses liveIndex, autoInit, and docsVault.
  features.set({ disabled: ["view:code"] });
  expect(liveIndexScopes.at(-1)).toEqual(EMPTY_BACKGROUND_SCOPE);
  expect(autoInitScopes.at(-1)).toEqual(EMPTY_BACKGROUND_SCOPE);
  expect(docsScopes.at(-1)).toEqual(EMPTY_BACKGROUND_SCOPE);

  // Turning off section:code:map alone also suppresses them.
  features.set({ disabled: ["section:code:map"] });
  expect(liveIndexScopes.at(-1)).toEqual(EMPTY_BACKGROUND_SCOPE);

  // Re-enabling immediately restores the active repository scope.
  features.set({ disabled: [] });
  expect(liveIndexScopes.at(-1)).toEqual({ activeKey: "/repo", retainedKeys: ["/repo"], visible: true });
  expect(autoInitScopes.at(-1)).toEqual({ activeKey: "/repo", retainedKeys: ["/repo"], visible: true });
  expect(docsScopes.at(-1)).toEqual({ activeKey: "/repo", retainedKeys: ["/repo"], visible: true });

  dispose();
});

it("fileDerivedTargets suppresses codeIndex and docs when Code Map or bg:devmap-live-refresh is off and resumes on re-enable", () => {
  let disabled: readonly string[] = [];
  const invalidateMetrics = vi.fn();
  const onCodeIndexChanged = vi.fn();
  const onDocsChanged = vi.fn();
  const targets = createFileDerivedTargets({
    disabledFeatures: () => disabled,
    invalidateMetrics,
    onCodeIndexChanged,
    onDocsChanged,
  });

  disabled = ["view:code"];
  targets.codeIndex("/repo");
  targets.docs("/repo");
  expect(onCodeIndexChanged).not.toHaveBeenCalled();
  expect(onDocsChanged).not.toHaveBeenCalled();

  disabled = ["section:code:map"];
  targets.codeIndex("/repo");
  targets.docs("/repo");
  expect(onCodeIndexChanged).not.toHaveBeenCalled();
  expect(onDocsChanged).not.toHaveBeenCalled();

  // bg:devmap-live-refresh stops codeIndex only; docs still follows Code Map.
  disabled = ["bg:devmap-live-refresh"];
  targets.codeIndex("/repo");
  targets.docs("/repo");
  expect(onCodeIndexChanged).not.toHaveBeenCalled();
  expect(onDocsChanged).toHaveBeenCalledTimes(1);

  // Re-enabling resumes both immediately.
  disabled = [];
  targets.codeIndex("/repo");
  targets.docs("/repo");
  targets.metrics("/repo", null);
  expect(onCodeIndexChanged).toHaveBeenCalledExactlyOnceWith("/repo");
  expect(onDocsChanged).toHaveBeenCalledTimes(2);
  expect(invalidateMetrics).toHaveBeenCalledExactlyOnceWith("/repo", null, []);
});
