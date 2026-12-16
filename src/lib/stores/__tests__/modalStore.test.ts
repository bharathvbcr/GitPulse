import { describe, expect, it } from "vitest";
import {
  askConfirm,
  askText,
  cancelPrompt,
  completePrompt,
  isPromptOpen,
  promptError,
  promptState,
} from "../modalStore";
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

  it("askTag resolves tag name and optional message and honors validate", async () => {
    const { askTag } = await import("../modalStore");
    const pending = askTag({
      title: "Create tag",
      validate: ({ name }) => (name.trim() ? null : "Name required"),
    });
    completePrompt({ name: "  " });
    expect(get(promptError)).toBe("Name required");
    expect(isPromptOpen()).toBe(true);
    completePrompt({ name: "v1.0.0", message: "Release v1.0.0" });
    await expect(pending).resolves.toEqual({ name: "v1.0.0", message: "Release v1.0.0" });
  });

  it("askSelect resolves selected option value or null on cancel", async () => {
    const { askSelect } = await import("../modalStore");
    const pending = askSelect({
      title: "Choose remote",
      options: [
        { value: "origin", label: "origin" },
        { value: "upstream", label: "upstream" },
      ],
    });
    completePrompt("upstream");
    await expect(pending).resolves.toBe("upstream");

    const cancelled = askSelect({
      title: "Choose remote",
      options: [{ value: "origin", label: "origin" }],
    });
    cancelPrompt();
    await expect(cancelled).resolves.toBeNull();
  });
});
