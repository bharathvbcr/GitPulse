import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  ALTERNATE_ANSWER,
  askChoice,
  askConfirm,
  askText,
  cancelPrompt,
  completePrompt,
  createPromptFallbackAdapter,
  hasPromptHost,
  isPromptOpen,
  promptError,
  promptState,
  registerPromptFallback,
  registerPromptHost,
} from "../modalStore";
import { diagnostics } from "../../diagnostics/diagnostics";
import { get } from "svelte/store";

describe("modalStore prompts", () => {
  let unregisterHost: (() => void) | null = null;

  beforeEach(() => {
    unregisterHost = registerPromptHost();
  });

  afterEach(() => {
    cancelPrompt();
    unregisterHost?.();
    unregisterHost = null;
  });

  it("askText resolves the confirmed string", async () => {
    const pending = askText({ title: "Rename branch" });
    expect(get(promptState)?.options.title).toBe("Rename branch");
    completePrompt("feat/x");
    await expect(pending).resolves.toBe("feat/x");
    expect(get(promptState)).toBeNull();
  });

  it("askText resolves null on Escape / backdrop / explicit null", async () => {
    const escaped = askText({ title: "t" });
    cancelPrompt();
    await expect(escaped).resolves.toBeNull();

    const nulled = askText({ title: "t" });
    completePrompt(null);
    await expect(nulled).resolves.toBeNull();

    // A non-string answer (host bug) must not leak through as a string.
    const coerced = askText({ title: "t" });
    completePrompt(true);
    await expect(coerced).resolves.toBeNull();
  });

  it("askConfirm resolves true only on explicit confirm and false on cancel", async () => {
    const yes = askConfirm({ title: "Delete branch?" });
    expect(get(promptState)?.options.mode).toBe("confirm");
    completePrompt(true);
    await expect(yes).resolves.toBe(true);

    const noEscape = askConfirm({ title: "Delete branch?" });
    cancelPrompt();
    await expect(noEscape).resolves.toBe(false);

    const noNull = askConfirm({ title: "Delete branch?" });
    completePrompt(null);
    await expect(noNull).resolves.toBe(false);
  });

  it("a newer prompt retires the older one as cancelled instead of deadlocking it", async () => {
    const first = askText({ title: "first" });
    const second = askText({ title: "second" });
    await expect(first).resolves.toBeNull();
    expect(get(promptState)?.options.title).toBe("second");
    completePrompt("ok");
    await expect(second).resolves.toBe("ok");
  });

  it("passes a destructive confirm through so the prompt can use the danger control", async () => {
    const pending = askConfirm({ title: "Delete tasks?", destructive: true, confirmLabel: "Delete task" });
    expect(get(promptState)?.options).toMatchObject({ mode: "confirm", destructive: true, confirmLabel: "Delete task" });
    completePrompt(true);
    await expect(pending).resolves.toBe(true);
  });

  it("completing with no open prompt is a no-op", () => {
    expect(() => completePrompt("x")).not.toThrow();
    expect(() => cancelPrompt()).not.toThrow();
    expect(get(promptState)).toBeNull();
  });

  it("a validator that throws shows its message in the prompt instead of escaping", async () => {
    const pending = askText({ title: "t", validate: () => { throw new Error("bad validator"); } });
    expect(() => completePrompt("x")).not.toThrow();
    expect(get(promptError)).toContain("bad validator");
    expect(isPromptOpen()).toBe(true);
    cancelPrompt();
    await pending;
  });

  it("isPromptOpen follows the open prompt", async () => {
    expect(isPromptOpen()).toBe(false);
    const pending = askConfirm({ title: "t" });
    expect(isPromptOpen()).toBe(true);
    completePrompt(true);
    await pending;
    expect(isPromptOpen()).toBe(false);
  });
});

describe("prompt host lifecycle and fail-safe fallback", () => {
  beforeEach(() => {
    diagnostics.clear();
  });

  afterEach(() => {
    cancelPrompt();
    registerPromptFallback(null);
    diagnostics.clear();
  });

  it("settles askConfirm, askText, and askChoice deterministically with zero hosts", async () => {
    expect(hasPromptHost()).toBe(false);

    await expect(askConfirm({ title: "Close active tab?" })).resolves.toBe(false);
    await expect(askText({ title: "Save layout name" })).resolves.toBeNull();
    await expect(
      askChoice({ title: "Leave terminals running?", alternateLabel: "Stop Them" }),
    ).resolves.toBeNull();

    expect(get(promptState)).toBeNull();
    const entries = get(diagnostics);
    expect(entries.some((e) => e.source === "modal:fallback" && e.message.includes("Close active tab?"))).toBe(true);
    expect(entries.some((e) => e.source === "modal:fallback" && e.message.includes("Save layout name"))).toBe(true);
    expect(entries.some((e) => e.source === "modal:fallback" && e.message.includes("Leave terminals running?"))).toBe(true);
  });

  it("tracks host registration and unregistration idempotently", () => {
    expect(hasPromptHost()).toBe(false);
    const unregisterA = registerPromptHost();
    const unregisterB = registerPromptHost();
    expect(hasPromptHost()).toBe(true);

    unregisterA();
    unregisterA(); // idempotent: must not decrement twice
    expect(hasPromptHost()).toBe(true);

    unregisterB();
    expect(hasPromptHost()).toBe(false);
  });

  it("settles an in-flight prompt via fallback when the last host unmounts or crashes", async () => {
    const unregisterHost = registerPromptHost();
    const pending = askConfirm({ title: "Close running terminal?" });
    expect(isPromptOpen()).toBe(true);

    // Simulates PromptModal unmounting due to a render crash inside <svelte:boundary>.
    unregisterHost();

    await expect(pending).resolves.toBe(false);
    expect(isPromptOpen()).toBe(false);
    expect(hasPromptHost()).toBe(false);
    expect(
      get(diagnostics).some(
        (e) => e.source === "modal:fallback" && e.message.includes("Close running terminal?"),
      ),
    ).toBe(true);
  });

  it("supports a configurable fallback adapter with optional native confirm capability", async () => {
    const nativeConfirm = vi.fn().mockResolvedValue(true);
    const restore = registerPromptFallback(
      createPromptFallbackAdapter({
        allowNativeConfirm: true,
        nativeConfirm,
      }),
    );

    try {
      await expect(askConfirm({ title: "Paste 12 lines?" })).resolves.toBe(true);
      expect(nativeConfirm).toHaveBeenCalledTimes(1);

      // Text and 3-way choice prompts still cancel safely rather than delegating to native confirm.
      await expect(askText({ title: "Rename branch" })).resolves.toBeNull();
      await expect(askChoice({ title: "Quit?", alternateLabel: "Stop" })).resolves.toBeNull();
      expect(nativeConfirm).toHaveBeenCalledTimes(1);
    } finally {
      restore();
    }
  });

  it("falls back safely when a native confirm bridge or custom fallback throws", async () => {
    const restoreNative = registerPromptFallback(
      createPromptFallbackAdapter({
        allowNativeConfirm: true,
        nativeConfirm: () => {
          throw new Error("dialog capability denied");
        },
      }),
    );
    try {
      await expect(askConfirm({ title: "Confirm action" })).resolves.toBe(false);
      expect(
        get(diagnostics).some(
          (e) => e.source === "modal:fallback" && e.message.includes("dialog capability denied"),
        ),
      ).toBe(true);
    } finally {
      restoreNative();
    }

    const restoreCustom = registerPromptFallback(() => {
      throw new Error("custom fallback exploded");
    });
    try {
      await expect(askChoice({ title: "Choose", alternateLabel: "Alt" })).resolves.toBeNull();
      expect(
        get(diagnostics).some(
          (e) => e.source === "modal:fallback" && e.message.includes("custom fallback exploded"),
        ),
      ).toBe(true);
    } finally {
      restoreCustom();
    }
  });

  it("allows custom fallback adapters to return alternate choice answers", async () => {
    const restore = registerPromptFallback(() => ALTERNATE_ANSWER);
    try {
      await expect(askChoice({ title: "Quit?", alternateLabel: "Stop" })).resolves.toBe("alternate");
    } finally {
      restore();
    }
  });
});
