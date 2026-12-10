import { readFileSync } from "node:fs";
import type { Component } from "svelte";
import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import LazyMount from "./LazyMount.svelte";
import {
  createLazyMountRetryAction,
  lazyMountFailureMessage,
  reportLazyMountFailure,
} from "./lazyMountRetry";
import { diagnostics } from "../diagnostics/diagnostics";
import { toastStore } from "../stores/toastStore";

const FakeComponent = (() => {}) as unknown as Component;

describe("LazyMount (server render & contracts)", () => {
  const source = readFileSync(new URL("./LazyMount.svelte", import.meta.url), "utf8");

  it("renders nothing while the chunk has not resolved", () => {
    const { body } = render(LazyMount, {
      props: { load: () => Promise.resolve({ default: FakeComponent }), name: "Settings" },
    });
    // Svelte 5 SSR emits only hydration anchor comments when nothing is rendered.
    expect(body).toMatch(/^(?:\s|<!--[^<>]*-->)*$/);
  });

  it("tracks an internal retry counter matching LazyView's pattern", () => {
    expect(source).toContain("let attempt = $state(0);");
    const effect = source.slice(source.indexOf("$effect(() => {"));
    expect(effect.slice(0, effect.indexOf("loader().then"))).toContain("void attempt;");
    expect(source).toContain("attempt += 1;");
  });

  it("keeps the MountLoader SvelteMap identity cache unchanged", () => {
    expect(source).toContain("const resolved = new SvelteMap<MountLoader, Component<any>>();");
    expect(source).toContain("export async function preloadMountForTests(loader: MountLoader)");
  });

  it("accepts optional onError and onRetry callbacks and omits chunk/restart jargon", () => {
    expect(source).toContain("onError?: (error: unknown) => void;");
    expect(source).toContain("onRetry?: () => void;");
    expect(source).not.toContain("reopening the window retries it");
    expect(source).not.toContain("ships as its own chunk");
  });
});

describe("lazyMountFailureMessage", () => {
  it("uses plain user language without chunk jargon or window-restart advice", () => {
    const msg = lazyMountFailureMessage("Settings");
    expect(msg).toBe("Settings couldn't be loaded.");
    expect(msg.toLowerCase()).not.toContain("chunk");
    expect(msg.toLowerCase()).not.toContain("reopen");
    expect(msg.toLowerCase()).not.toContain("restart");
  });
});

describe("reportLazyMountFailure & createLazyMountRetryAction", () => {
  beforeEach(() => {
    toastStore.clear();
    diagnostics.clear();
  });

  it("logs to diagnostics.error, invokes onError, and emits a sticky Try again error toast", () => {
    const onError = vi.fn();
    const boom = new Error("network timeout");

    reportLazyMountFailure(boom, {
      name: "Settings",
      load: () => Promise.reject(boom),
      isResolved: () => false,
      setResolved: vi.fn(),
      isMounted: () => false,
      retryMounted: () => Promise.resolve(false),
      onError,
    });

    expect(onError).toHaveBeenCalledTimes(1);
    expect(onError).toHaveBeenCalledWith(boom);

    const entries = get(diagnostics);
    expect(entries.some((e) => e.severity === "error" && e.source === "lazy-mount:Settings")).toBe(true);

    const toasts = get(toastStore);
    expect(toasts).toHaveLength(1);
    expect(toasts[0].kind).toBe("error");
    expect(toasts[0].duration).toBe(0);
    expect(toasts[0].message).toBe("Settings couldn't be loaded.");
    expect(toasts[0].action?.label).toBe("Try again");
  });

  it("retries unmounted overlays on Try again, keeps toast on repeated failure, and opens on success", async () => {
    let shouldFail = true;
    const load = vi.fn(async () => {
      if (shouldFail) throw new Error("still offline");
      return { default: FakeComponent };
    });
    let cached: Component | null = null;
    const onRetry = vi.fn();

    reportLazyMountFailure(new Error("initial failure"), {
      name: "The command palette",
      load,
      isResolved: () => cached !== null,
      setResolved: (c) => {
        cached = c;
      },
      isMounted: () => false,
      retryMounted: () => Promise.resolve(false),
      onRetry,
    });

    const toast = get(toastStore)[0];
    expect(toast.action).toBeDefined();

    // Retry while chunk still fails -> returns false so ToastContainer keeps the toast visible, no duplicate toast.
    const firstRetry = await toast.action!.onClick();
    expect(firstRetry).toBe(false);
    expect(load).toHaveBeenCalledTimes(1);
    expect(cached).toBeNull();
    expect(onRetry).not.toHaveBeenCalled();
    expect(get(toastStore)).toHaveLength(1);

    // Retry once chunk becomes available -> caches component, calls onRetry, returns true to dismiss toast.
    shouldFail = false;
    const secondRetry = await toast.action!.onClick();
    expect(secondRetry).toBe(true);
    expect(load).toHaveBeenCalledTimes(2);
    expect(cached).toBe(FakeComponent);
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("delegates to retryMounted when the LazyMount instance is still mounted", async () => {
    const retryMounted = vi.fn<() => Promise<boolean>>()
      .mockResolvedValueOnce(false)
      .mockResolvedValueOnce(true);
    const load = vi.fn();

    const action = createLazyMountRetryAction({
      name: "Status-bar slots",
      load,
      isResolved: () => false,
      setResolved: vi.fn(),
      isMounted: () => true,
      retryMounted,
    });

    expect(await action.onClick()).toBe(false);
    expect(await action.onClick()).toBe(true);
    expect(retryMounted).toHaveBeenCalledTimes(2);
    expect(load).not.toHaveBeenCalled();
  });

  it("deduplicates concurrent Try again clicks while a retry is in flight", async () => {
    let resolveLoad!: (value: { default: Component }) => void;
    const load = vi.fn(
      () =>
        new Promise<{ default: Component }>((resolve) => {
          resolveLoad = resolve;
        }),
    );
    const setResolved = vi.fn();
    const onRetry = vi.fn();

    const action = createLazyMountRetryAction({
      name: "Settings",
      load,
      isResolved: () => false,
      setResolved,
      isMounted: () => false,
      retryMounted: () => Promise.resolve(false),
      onRetry,
    });

    const p1 = action.onClick();
    const p2 = action.onClick();
    expect(load).toHaveBeenCalledTimes(1);

    resolveLoad({ default: FakeComponent });
    expect(await Promise.all([p1, p2])).toEqual([true, true]);
    expect(setResolved).toHaveBeenCalledWith(FakeComponent);
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it("dismisses a stale toast and invokes onRetry if the chunk was already cached", async () => {
    const load = vi.fn();
    const onRetry = vi.fn();

    const action = createLazyMountRetryAction({
      name: "Diagnostics",
      load,
      isResolved: () => true,
      setResolved: vi.fn(),
      isMounted: () => false,
      retryMounted: () => Promise.resolve(false),
      onRetry,
    });

    expect(await action.onClick()).toBe(true);
    expect(load).not.toHaveBeenCalled();
    expect(onRetry).toHaveBeenCalledTimes(1);
  });
});
