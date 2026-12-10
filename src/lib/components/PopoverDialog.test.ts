import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createRawSnippet } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import PopoverDialog, {
  isFocusInside,
  popoverFocus,
  resolveRestoreTarget,
} from "./PopoverDialog.svelte";
import { LAYERS } from "../ui/layers";

const source = readFileSync(new URL("./PopoverDialog.svelte", import.meta.url), "utf8");

const content = (html = "<button type=\"button\">Inside</button>") =>
  createRawSnippet(() => ({ render: () => html }));

function renderPopover(props: Record<string, unknown> = {}): string {
  return render(PopoverDialog, {
    props: { open: true, label: "Test popover", children: content(), ...props },
  } as never).body;
}

describe("PopoverDialog markup and contract", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "PopoverDialog.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders nothing while closed", () => {
    expect(renderPopover({ open: false })).not.toContain('role="dialog"');
  });

  it("renders a non-modal role=dialog with tabindex=-1 and aria-label", () => {
    const html = renderPopover({ label: "Workspace status" });
    expect(html).toContain('role="dialog"');
    expect(html).not.toContain('aria-modal="true"');
    expect(html).toContain('tabindex="-1"');
    expect(html).toContain('aria-label="Workspace status"');
    expect(html).toContain(`z-index: ${LAYERS.MENU}`);
  });

  it("supports aria-labelledby instead of aria-label", () => {
    const html = renderPopover({ label: undefined, labelledBy: "popover-heading" });
    expect(html).toContain('aria-labelledby="popover-heading"');
    expect(html).not.toContain("aria-label=");
  });

  it("forwards class, style, dataAttrs, testId, and children", () => {
    const html = renderPopover({
      class: "fixed gp-menu w-80",
      style: "width: 286px;",
      dataAttrs: { "data-sample-pop": "abc" },
      testId: "sample-popover",
      children: content("<p>Hello popover</p>"),
    });
    expect(html).toContain('class="fixed gp-menu w-80"');
    expect(html).toContain("width: 286px");
    expect(html).toContain(`z-index: ${LAYERS.MENU}`);
    expect(html).toContain('data-sample-pop="abc"');
    expect(html).toContain('data-testid="sample-popover"');
    expect(html).toContain("<p>Hello popover</p>");
  });

  it("portals to body before measuring/placing and before focusing, and carries shared enter/exit transitions", () => {
    const dialogTag = source.slice(source.indexOf("<div", source.indexOf("{#if open}")));
    const portalAt = dialogTag.indexOf('use:portal={"body"}');
    const popoverAt = dialogTag.indexOf("use:popover={popoverConfig}");
    const focusAt = dialogTag.indexOf("use:manageFocus");
    expect(portalAt).toBeGreaterThan(-1);
    expect(popoverAt).toBeGreaterThan(portalAt);
    expect(focusAt).toBeGreaterThan(popoverAt);
    expect(dialogTag).toContain("in:popupEnter");
    expect(dialogTag).toContain("out:popoverExit");
    expect(source).toContain("LAYERS.MENU");
    expect(source).not.toMatch(/z-\[|\bz-\d+\b|z-index:\s*\d/);
  });

  it("enforces accessible naming (label or labelledBy) at the TypeScript prop level", () => {
    expect(source).toContain("{ label: string; labelledBy?: never }");
    expect(source).toContain("{ labelledBy: string; label?: never }");
  });
});

describe("resolveRestoreTarget", () => {
  it("prefers explicit restoreTo over anchor.element", () => {
    const explicit = { name: "explicit" } as unknown as HTMLElement;
    const anchorEl = { name: "anchor" } as unknown as HTMLElement;
    expect(resolveRestoreTarget(explicit, { kind: "element", element: anchorEl })).toBe(explicit);
  });

  it("falls back to anchor.element when restoreTo is omitted", () => {
    const anchorEl = { name: "anchor" } as unknown as HTMLElement;
    expect(resolveRestoreTarget(undefined, { kind: "element", element: anchorEl })).toBe(anchorEl);
  });

  it("returns null for point anchors or missing elements", () => {
    expect(resolveRestoreTarget(undefined, { kind: "point", x: 10, y: 20 })).toBeNull();
    expect(resolveRestoreTarget(undefined, undefined)).toBeNull();
  });
});

describe("popoverFocus", () => {
  class FakeElement {
    attrs = new Map<string, string>();
    listeners = new Map<string, (e: unknown) => void>();
    children: FakeElement[] = [];
    isConnected = true;
    focusCalls = 0;

    constructor(readonly name: string, attrs: Record<string, string> = {}) {
      for (const [k, v] of Object.entries(attrs)) this.attrs.set(k, v);
    }

    getAttribute(n: string) {
      return this.attrs.get(n) ?? null;
    }

    hasAttribute(n: string) {
      return this.attrs.has(n);
    }

    focus() {
      this.focusCalls += 1;
      (globalThis as unknown as { document: { activeElement: unknown } }).document.activeElement = this;
    }

    contains(target: unknown): boolean {
      return target === this || this.children.includes(target as FakeElement);
    }

    addEventListener(type: string, fn: (e: unknown) => void) {
      this.listeners.set(type, fn);
    }

    removeEventListener(type: string) {
      this.listeners.delete(type);
    }

    querySelectorAll() {
      return this.children;
    }
  }

  const g = globalThis as unknown as Record<string, unknown>;

  afterEach(() => {
    vi.useRealTimers();
    delete g.document;
    delete g.window;
    delete g.HTMLElement;
  });

  function setup() {
    vi.useFakeTimers();
    g.HTMLElement = FakeElement;
    g.window = { setTimeout: globalThis.setTimeout.bind(globalThis) };
    const trigger = new FakeElement("trigger");
    g.document = { activeElement: trigger };
    const first = new FakeElement("first");
    const second = new FakeElement("second");
    const last = new FakeElement("last");
    const dialog = new FakeElement("dialog", { tabindex: "-1" });
    dialog.children = [first, second, last];
    return { trigger, first, second, last, dialog };
  }

  const active = () => (g.document as { activeElement: FakeElement }).activeElement;

  it("moves initial focus to the first focusable descendant by default", () => {
    const { dialog, first } = setup();
    const action = popoverFocus(dialog as unknown as HTMLElement);
    expect(active()).toBe(first);
    expect(isFocusInside(dialog)).toBe(true);
    action.destroy();
  });

  it("moves initial focus to initial() when provided", () => {
    const { dialog, second } = setup();
    const action = popoverFocus(dialog as unknown as HTMLElement, {
      initial: () => second as unknown as HTMLElement,
    });
    expect(active()).toBe(second);
    action.destroy();
  });

  it("falls back to the dialog container when no focusable descendants exist", () => {
    const { dialog } = setup();
    dialog.children = [];
    const action = popoverFocus(dialog as unknown as HTMLElement);
    expect(active()).toBe(dialog);
    action.destroy();
  });

  it("wraps Tab and Shift+Tab inside the popover dialog", () => {
    const { dialog, first, second, last } = setup();
    const action = popoverFocus(dialog as unknown as HTMLElement);
    let prevented = 0;
    const pressTab = (shiftKey: boolean) =>
      dialog.listeners.get("keydown")?.({
        key: "Tab",
        shiftKey,
        preventDefault() {
          prevented += 1;
        },
      });

    expect(active()).toBe(first);
    pressTab(false);
    expect(active()).toBe(second);
    pressTab(false);
    expect(active()).toBe(last);
    pressTab(false);
    expect(active()).toBe(first);
    pressTab(true);
    expect(active()).toBe(last);
    expect(prevented).toBe(4);
    action.destroy();
  });

  it("restores focus to restoreTo on close when shouldRestore is true (Escape / internal close)", () => {
    const { dialog, trigger, first } = setup();
    const explicitTrigger = new FakeElement("explicit-trigger");
    const action = popoverFocus(dialog as unknown as HTMLElement, {
      restoreTo: () => explicitTrigger as unknown as HTMLElement,
      shouldRestore: () => true,
    });
    expect(active()).toBe(first);
    action.destroy();
    // restoreFocusTo is deferred via setTimeout(..., 0)
    expect(active()).toBe(first);
    vi.runAllTimers();
    expect(active()).toBe(explicitTrigger);
    expect(trigger.focusCalls).toBe(0);
  });

  it("skips focus restoration when shouldRestore returns false (outside pointer click)", () => {
    const { dialog, trigger } = setup();
    const outsideTarget = new FakeElement("outside-input");
    const action = popoverFocus(dialog as unknown as HTMLElement, {
      restoreTo: () => trigger as unknown as HTMLElement,
      shouldRestore: () => false,
    });
    outsideTarget.focus();
    action.destroy();
    vi.runAllTimers();
    expect(active()).toBe(outsideTarget);
    expect(trigger.focusCalls).toBe(0);
  });

  it("does not restore focus to a disconnected trigger", () => {
    const { dialog, trigger, first } = setup();
    const action = popoverFocus(dialog as unknown as HTMLElement, {
      restoreTo: () => trigger as unknown as HTMLElement,
      shouldRestore: () => true,
    });
    trigger.isConnected = false;
    action.destroy();
    vi.runAllTimers();
    expect(active()).toBe(first);
    expect(trigger.focusCalls).toBe(0);
  });
});
