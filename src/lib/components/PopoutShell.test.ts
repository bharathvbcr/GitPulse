import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PopoutShell from "./PopoutShell.svelte";
import { toastStore } from "../stores/toastStore";
import { askConfirm, askText, cancelPrompt } from "../stores/modalStore";

describe("PopoutShell", () => {
  const source = readFileSync(new URL("./PopoutShell.svelte", import.meta.url), "utf8");

  it("mounts ToastContainer and PromptModal inside a full-viewport shell", () => {
    expect(source).toContain('import ToastContainer from "./ToastContainer.svelte";');
    expect(source).toContain('import PromptModal from "./PromptModal.svelte";');
    expect(source).toContain("<ToastContainer />");
    expect(source).toContain("<PromptModal />");
    expect(source).toContain("gp-shell h-screen w-screen flex flex-col");
  });

  it("renders toast feedback and confirmation/text prompts locally", () => {
    toastStore.clear();
    const id = toastStore.success("Patch copied to clipboard");
    const confirmPromise = askConfirm({
      title: "Close terminal tab?",
      message: "A command is still running in this tab.",
      confirmLabel: "Close Tab",
    });

    try {
      const { body } = render(PopoutShell);
      expect(body).toContain("Patch copied to clipboard");
      expect(body).toContain("Close terminal tab?");
      expect(body).toContain("A command is still running in this tab.");
    } finally {
      toastStore.dismiss(id);
      cancelPrompt();
    }

    return expect(confirmPromise).resolves.toBe(false).then(() => {
      const textPromise = askText({
        title: "Save split recipe",
        message: "Name this diff split recipe",
        placeholder: "e.g. review-split",
      });
      try {
        const { body } = render(PopoutShell);
        expect(body).toContain("Save split recipe");
      } finally {
        cancelPrompt();
      }
      return expect(textPromise).resolves.toBeNull();
    });
  });
});
