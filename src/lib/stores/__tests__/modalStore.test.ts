import { afterEach, describe, expect, it, vi } from "vitest";
import {
  askChoice,
  askConfirm,
  askText,
  cancelPrompt,
  completePrompt,
  getPromptHostCount,
  isPromptOpen,
  promptError,
  promptState,
  registerPromptHost,
} from "../modalStore";
import { diagnostics } from "../../diagnostics/diagnostics";
import { get } from "svelte/store";

describe("modalStore prompts", () => {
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

describe("modalStore prompt host guard", () => {
  afterEach(() => {
    cancelPrompt();
    vi.unstubAllGlobals();
    diagnostics.clear();
  });

  it("resolves askConfirm, askText, and askChoice immediately as cancelled when no host is mounted in a browser document", async () => {
    vi.stubGlobal("document", {});
    diagnostics.clear();
    expect(getPromptHostCount()).toBe(0);

    await expect(askConfirm({ title: "Paste 5 lines?" })).resolves.toBe(false);
    await expect(askText({ title: "Save split layout" })).resolves.toBeNull();
    await expect(
      askChoice({ title: "Stop running sessions?", alternateLabel: "Stop" }),
    ).resolves.toBeNull();
    expect(get(promptState)).toBeNull();

    const entries = get(diagnostics);
    expect(entries.some((e) => e.source === "modal" && e.severity === "warning")).toBe(true);
  });

  it("allows prompts while a host is registered and cancels an open prompt if the last host unmounts", async () => {
    vi.stubGlobal("document", {});
    diagnostics.clear();

    const unregister = registerPromptHost();
    expect(getPromptHostCount()).toBe(1);

    const pending = askConfirm({ title: "Close running terminal?" });
    expect(isPromptOpen()).toBe(true);

    // Simulates PromptModal unmounting inside its error boundary while a prompt is active.
    unregister();
    expect(getPromptHostCount()).toBe(0);
    await expect(pending).resolves.toBe(false);
    expect(isPromptOpen()).toBe(false);

    const entries = get(diagnostics);
    expect(
      entries.some(
        (e) =>
          e.source === "modal" &&
          e.severity === "warning" &&
          e.message.includes("Close running terminal?"),
      ),
    ).toBe(true);
  });

  it("treats double-unregister as idempotent without underflowing other hosts", async () => {
    vi.stubGlobal("document", {});
    const unregisterFirst = registerPromptHost();
    const unregisterSecond = registerPromptHost();
    expect(getPromptHostCount()).toBe(2);

    unregisterFirst();
    unregisterFirst();
    expect(getPromptHostCount()).toBe(1);

    const pending = askText({ title: "Layout name" });
    expect(isPromptOpen()).toBe(true);
    completePrompt("dev-split");
    await expect(pending).resolves.toBe("dev-split");

    unregisterSecond();
    expect(getPromptHostCount()).toBe(0);
  });
});
