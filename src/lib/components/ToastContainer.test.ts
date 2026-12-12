import { readFileSync } from "node:fs";
import { describe, expect, it, beforeEach, afterEach } from "vitest";
import { render } from "svelte/server";
import ToastContainer from "./ToastContainer.svelte";
import { askConfirm, cancelPrompt } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";

describe("ToastContainer", () => {
  beforeEach(() => {
    toastStore.clear();
    cancelPrompt();
  });

  afterEach(() => {
    toastStore.clear();
    cancelPrompt();
  });

  it("renders toast container with region, aria attributes, and LAYERS.TOAST z-index", () => {
    const { body } = render(ToastContainer);
    expect(body).toContain('role="region"');
    expect(body).toContain('aria-label="Notifications"');
    expect(body).toContain("z-index: 65;");
  });

  it("renders active toasts with proper roles and content", () => {
    toastStore.success("Repository cloned successfully");
    toastStore.error("Failed to push to remote", {
      label: "Retry",
      onClick: () => {},
    });

    const { body } = render(ToastContainer);
    expect(body).toContain('role="status"');
    expect(body).toContain('aria-live="polite"');
    expect(body).toContain("Repository cloned successfully");
    expect(body).toContain("Failed to push to remote");
    expect(body).toContain("Retry");
  });

  it("collapses several toasts onto the newest card", () => {
    toastStore.info("Oldest notice");
    toastStore.warning("Middle notice");
    toastStore.success("Newest notice");

    const { body } = render(ToastContainer);
    const pile = body.slice(body.indexOf('data-testid="toast-pile"'));
    expect(pile.match(/role="presentation"/g)).toHaveLength(1);
    expect(pile.match(/class="[^"]*\bpeek\b/g)).toHaveLength(2);
    expect(pile).toContain("Newest notice");
    expect(pile).not.toContain("Oldest notice");
    expect(pile).not.toContain("Middle notice");
    expect(body).toContain("Oldest notice");
    expect(body).toContain("Middle notice");
  });

  it("draws a single toast as one card", () => {
    toastStore.info("Only notice");
    const { body } = render(ToastContainer);
    const pile = body.slice(body.indexOf('data-testid="toast-pile"'));
    expect(pile.match(/role="presentation"/g)).toHaveLength(1);
    expect(pile).not.toContain("peek");
    expect(pile).toContain("Only notice");
  });

  it("renders the current Waylode badge Logo inside aria-hidden without trapping interactive buttons", () => {
    toastStore.info("Build finished", { label: "Inspect", onClick: () => {} });
    const { body } = render(ToastContainer);
    const pile = body.slice(body.indexOf('data-testid="toast-pile"'));
    expect(pile).toContain("M23.8 9.0A10.5 10.5 0 1 0 26.5 16.0H21.0L16.2 11.6L11.4 18.8");
    expect(pile).toMatch(/<circle[^>]*cx="23\.8"[^>]*cy="9(?:\.0)?"[^>]*r="2\.8"/);
    expect(pile).toMatch(/id="wl-[a-z0-9]+-badge"/);
    expect(pile).toMatch(/<div[^>]*aria-hidden="true"[^>]*>[\s\S]*?<svg[^>]*aria-label="Waylode"/);
  });

  it("shows the Focus / DND toggle by default when toasts are active", () => {
    toastStore.info("Layout saved");
    const { body } = render(ToastContainer);
    expect(body).toContain('data-testid="toast-dnd-toggle"');
    expect(body).toContain("Focus / DND");
  });

  it("hides the Focus / DND toggle when showDndToggle is false while keeping toasts and actions", () => {
    toastStore.success("Copied patch to clipboard", { label: "Undo", onClick: () => {} });
    const { body } = render(ToastContainer, { props: { showDndToggle: false } });
    expect(body).not.toContain('data-testid="toast-dnd-toggle"');
    expect(body).not.toContain("Focus / DND");
    expect(body).toContain('role="region"');
    expect(body).toContain("Copied patch to clipboard");
    expect(body).toContain("Undo");
    expect(body).toContain('aria-label="Dismiss: Copied patch to clipboard"');
  });

  it("keeps toast text readable above prompts while disabling pointer interaction on controls", async () => {
    toastStore.success("Saved split layout", { label: "Undo", onClick: () => {} });

    const beforePrompt = render(ToastContainer).body;
    expect(beforePrompt).toContain("z-index: 65;");
    expect(beforePrompt).toContain("pile pointer-events-auto");
    expect(beforePrompt).not.toContain("inert");

    const promptPromise = askConfirm({ title: "Paste 5 lines?", confirmLabel: "Paste" });
    const duringPrompt = render(ToastContainer).body;
    expect(duringPrompt).toContain("z-index: 65;");
    expect(duringPrompt).toContain("Saved split layout");
    expect(duringPrompt).toContain("pile pointer-events-none");
    expect(duringPrompt).toContain("inert");
    expect(duringPrompt).not.toContain("pointer-events-auto");

    cancelPrompt();
    await expect(promptPromise).resolves.toBe(false);

    const afterPrompt = render(ToastContainer).body;
    expect(afterPrompt).toContain("pile pointer-events-auto");
    expect(afterPrompt).not.toContain("inert");
  });
});

describe("the live region exists before the content lands in it", () => {
  const source = readFileSync(new URL("./ToastContainer.svelte", import.meta.url), "utf8");

  it("puts aria-live on a persistent wrapper, not on each inserted toast", () => {
    // A live region has to be in the DOM before content arrives to be watched;
    // a region inserted together with its content is mostly not announced.
    const cards = source.slice(source.indexOf('data-testid="toast-pile"'));
    expect(cards).not.toContain("aria-live");
    expect(source).toContain('aria-live="assertive"');
    expect(source).toContain('aria-live="polite"');
    expect(source.indexOf('aria-live="assertive"')).toBeLessThan(source.indexOf('data-testid="toast-pile"'));
  });

  it("announces errors assertively and everything else politely", () => {
    // One region cannot be both, and flipping politeness at runtime is not
    // reliably honoured.
    expect(source).toContain('$toastStore.filter((t) => t.kind === "error")');
    expect(source).toContain('$toastStore.filter((t) => t.kind !== "error")');
  });

  it("keeps the pile and its buttons exposed, hiding only the text the live regions already read", () => {
    toastStore.clear();
    toastStore.info("Created branch topic", { label: "Undo", onClick: () => {} });
    const { body } = render(ToastContainer);
    const html = body;

    // Walk the rendered markup with an ancestor stack: a button whose ancestor
    // is aria-hidden is focusable-but-invisible to assistive tech.
    const VOID = new Set(["br", "hr", "img", "input", "meta", "link", "path", "circle", "line", "rect", "polyline"]);
    const stack: { tag: string; hidden: boolean }[] = [];
    const buttonsUnderHidden: string[] = [];
    const hiddenText: string[] = [];
    for (const m of html.matchAll(/<!--[\s\S]*?-->|<(\/?)([a-zA-Z][\w-]*)([^>]*?)(\/?)>|([^<]+)/g)) {
      if (m[0].startsWith("<!--")) continue;
      if (m[5] !== undefined) {
        if (stack.some((s) => s.hidden) && m[5].trim()) hiddenText.push(m[5].trim());
        continue;
      }
      const [, closing, tag, attrs, selfClose] = m;
      if (closing) {
        while (stack.length && stack.pop()!.tag !== tag);
        continue;
      }
      const hidden = /aria-hidden="true"/.test(attrs);
      if (tag === "button" && (hidden || stack.some((s) => s.hidden))) buttonsUnderHidden.push(attrs);
      if (!selfClose && !VOID.has(tag)) stack.push({ tag, hidden });
    }
    expect(buttonsUnderHidden).toEqual([]);
    // The duplicated message is hidden; the controls' names are not.
    expect(hiddenText).toContain("Created branch topic");
    expect(hiddenText).not.toContain("Undo");

    const pile = body.slice(body.indexOf('data-testid="toast-pile"'));
    expect(body.slice(body.lastIndexOf("<div", body.indexOf('data-testid="toast-pile"')), body.indexOf('data-testid="toast-pile"'))).not.toContain("aria-hidden");
    expect(pile).toContain('aria-label="Undo: Created branch topic"');
    // Stacked toasts must not offer identical, context-free Dismiss buttons.
    expect(pile).toContain('aria-label="Dismiss: Created branch topic"');
    expect(pile).not.toContain('aria-label="Dismiss notification"');
    expect(body).toContain("Created branch topic — Undo available");
  });

  it("does not mention an action that is not there", () => {
    toastStore.clear();
    toastStore.error("Push failed");
    const { body } = render(ToastContainer);
    expect(body).toContain("Push failed");
    expect(body).not.toContain("available");
  });

  it("pauses countdowns on hover and focus, and stays paused while focus remains inside", () => {
    expect(source).toContain("onmouseenter={engage}");
    expect(source).toContain("onmouseleave={release}");
    expect(source).toContain("onfocusin={engage}");
    expect(source).toContain("onfocusout={release}");
    expect(source).toContain("toastStore.pauseAll()");
    expect(source).toContain("toastStore.resumeAll()");
    expect(source).toContain('event.type === "focusout" && focusStayedInside(pile, event.relatedTarget)');
    expect(source).toContain('event.type === "mouseleave" && focusStayedInside(pile, active)');
    expect(source).toContain("toasts.slice(-stack.shown)");
    const style = source.slice(source.indexOf("<style>"));
    expect(style).not.toMatch(/background(?:-color)?:\s*rgb\(var\(--c-(?:bg|surface|surface-hover)\)\)/);
  });

  it("keeps an action's toast when the action reports it did not complete", () => {
    const handler = source.slice(source.indexOf("async function handleAction"), source.indexOf("let expanded"));
    expect(handler).toContain("=== false");
    expect(handler).toMatch(/if \(!keep\)\s*{?\s*toastStore\.dismiss\(toast\.id\)/);
  });
});
