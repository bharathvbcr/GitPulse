import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviPopoverDialog, { shouldRestoreFocusOnDismiss } from "./MaviPopoverDialog.svelte";
import MaviModePicker, { nextModeFocusIndex } from "./MaviModePicker.svelte";
import MaviTriggerMenu from "./MaviTriggerMenu.svelte";
import MaviHunks from "./MaviHunks.svelte";
import MaviChanges from "./MaviChanges.svelte";
import ManviClaudeModel from "../ManviClaudeModel.svelte";
import { createTriggerComboboxIds, triggerComboboxAttrs } from "../../mavi/triggerCombobox";
import { trapFocus } from "../../ui/focusTrap";
import type { ThreadState } from "../../mavi/types";

const popoverShellSource = readFileSync(
  new URL("./MaviPopoverDialog.svelte", import.meta.url),
  "utf8",
);
const modePickerSource = readFileSync(
  new URL("./MaviModePicker.svelte", import.meta.url),
  "utf8",
);
const composerSource = readFileSync(
  new URL("./MaviComposer.svelte", import.meta.url),
  "utf8",
);
const newThreadSource = readFileSync(
  new URL("./MaviNewThread.svelte", import.meta.url),
  "utf8",
);
const manviClaudeSource = readFileSync(
  new URL("../ManviClaudeModel.svelte", import.meta.url),
  "utf8",
);

const content = (text: string) =>
  createRawSnippet(() => ({ render: () => `<button type="button">${text}</button>` }));

describe("MaviPopoverDialog shell", () => {
  it("compiles cleanly without Svelte or a11y warnings", () => {
    const { warnings } = compile(popoverShellSource, {
      generate: "client",
      filename: "MaviPopoverDialog.svelte",
    });
    expect(warnings).toEqual([]);
  });

  it("renders nothing when closed and dialog semantics when open", () => {
    const closed = render(MaviPopoverDialog, {
      props: {
        open: false,
        anchor: null,
        label: "Customize Mavi",
        children: content("Reset"),
      },
    } as never).body;
    expect(closed).not.toContain('role="dialog"');

    const opened = render(MaviPopoverDialog, {
      props: {
        open: true,
        anchor: null,
        label: "Customize Mavi",
        widthClass: "w-72",
        maxHeight: "min(72vh, 26rem)",
        testId: "mavi-test-popover",
        children: content("Reset"),
      },
    } as never).body;
    expect(opened).toContain('role="dialog"');
    expect(opened).toContain('aria-label="Customize Mavi"');
    expect(opened).toContain('tabindex="-1"');
    expect(opened).toContain("w-72");
    expect(opened).toContain("max-height: min(72vh, 26rem)");
    expect(opened).toContain("overflow-y-auto");
    expect(opened).toContain('data-testid="mavi-test-popover"');
  });

  it("restores focus on Escape and programmatic close, not on outside pointer/scroll/resize", () => {
    expect(shouldRestoreFocusOnDismiss("escape")).toBe(true);
    expect(shouldRestoreFocusOnDismiss("programmatic")).toBe(true);
    expect(shouldRestoreFocusOnDismiss("pointer")).toBe(false);
    expect(shouldRestoreFocusOnDismiss("contextmenu")).toBe(false);
    expect(shouldRestoreFocusOnDismiss("scroll")).toBe(false);
    expect(shouldRestoreFocusOnDismiss("resize")).toBe(false);
  });

  it("encapsulates portal, popover, trapFocus, popupEnter, popoverExit, and restoreFocusTo", () => {
    expect(popoverShellSource).toContain('use:portal={"body"}');
    expect(popoverShellSource).toContain("use:popover={popoverOptions}");
    expect(popoverShellSource).toContain("use:trapped");
    expect(popoverShellSource).toContain("in:popupEnter");
    expect(popoverShellSource).toContain("out:popoverExit");
    expect(popoverShellSource).toContain("restoreFocusTo(anchor)");
  });
});

describe("MaviPopoverDialog focus trap behavior", () => {
  class FakeEl {
    attrs = new Map<string, string>();
    listeners = new Map<string, (e: unknown) => void>();
    children: FakeEl[] = [];
    isConnected = true;
    constructor(readonly name: string, attrs: Record<string, string> = {}) {
      for (const [k, v] of Object.entries(attrs)) this.attrs.set(k, v);
    }
    getAttribute(name: string) {
      return this.attrs.get(name) ?? null;
    }
    hasAttribute(name: string) {
      return this.attrs.has(name);
    }
    focus() {
      (globalThis as unknown as { document: { activeElement: unknown } }).document.activeElement = this;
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
    delete g.document;
    delete g.HTMLElement;
  });

  it("enters focus, traps Tab/Shift+Tab inside the popover, and restores trigger focus on close", () => {
    g.HTMLElement = FakeEl;
    const trigger = new FakeEl("trigger");
    const first = new FakeEl("first");
    const last = new FakeEl("last");
    const dialog = new FakeEl("dialog", { tabindex: "-1" });
    dialog.children = [first, last];
    g.document = { activeElement: trigger };

    const action = trapFocus(dialog as unknown as HTMLElement);
    expect((g.document as { activeElement: FakeEl }).activeElement).toBe(first);

    const dispatchTab = (shiftKey: boolean) =>
      dialog.listeners.get("keydown")?.({ key: "Tab", shiftKey, preventDefault() {} });

    dispatchTab(false);
    expect((g.document as { activeElement: FakeEl }).activeElement).toBe(last);
    dispatchTab(false);
    expect((g.document as { activeElement: FakeEl }).activeElement).toBe(first);
    dispatchTab(true);
    expect((g.document as { activeElement: FakeEl }).activeElement).toBe(last);

    action.destroy();
    expect((g.document as { activeElement: FakeEl }).activeElement).toBe(trigger);
  });
});

describe("MaviModePicker keyboard navigation and bypass focus", () => {
  it("steps across mode buttons with ArrowDown, ArrowUp, Home, and End", () => {
    expect(nextModeFocusIndex("ArrowDown", -1, 6)).toBe(0);
    expect(nextModeFocusIndex("ArrowDown", 0, 6)).toBe(1);
    expect(nextModeFocusIndex("ArrowDown", 5, 6)).toBe(0);
    expect(nextModeFocusIndex("ArrowUp", 0, 6)).toBe(5);
    expect(nextModeFocusIndex("ArrowUp", -1, 6)).toBe(5);
    expect(nextModeFocusIndex("ArrowUp", 3, 6)).toBe(2);
    expect(nextModeFocusIndex("Home", 4, 6)).toBe(0);
    expect(nextModeFocusIndex("End", 1, 6)).toBe(5);
    expect(nextModeFocusIndex("Enter", 1, 6)).toBeNull();
    expect(nextModeFocusIndex("ArrowDown", 0, 0)).toBeNull();
  });

  it("compiles cleanly and moves focus to Checkbox on confirmingBypass and back to Bypass on Cancel", () => {
    const { warnings } = compile(modePickerSource, {
      generate: "client",
      filename: "MaviModePicker.svelte",
    });
    expect(warnings).toEqual([]);
    expect(modePickerSource).toContain("panelEl?.querySelector<HTMLInputElement>('input[type=\"checkbox\"]')?.focus()");
    expect(modePickerSource).toContain("panelEl?.querySelector<HTMLButtonElement>('[data-mode=\"bypass\"]')?.focus()");
    expect(modePickerSource).toContain("revision={`${confirmingBypass}:${localError ?? \"\"}`}");

    const { body } = render(MaviModePicker, {
      props: { mode: "ask", onSelect: () => {} },
    });
    expect(body).toContain('aria-haspopup="dialog"');
  });
});

describe("Shared combobox ARIA synchronization", () => {
  it("renders matching listbox and option IDs in MaviTriggerMenu", () => {
    const ids = createTriggerComboboxIds("sync-1");
    const attrs = triggerComboboxAttrs({
      uid: "sync-1",
      open: true,
      itemCount: 2,
      activeIndex: 1,
    });
    const { body } = render(MaviTriggerMenu, {
      props: {
        trigger: { kind: "/", start: 0, end: 1, query: "" },
        listboxId: ids.listboxId,
        optionId: ids.optionId,
        commands: [
          { id: "new", command: "/new", label: "New thread", description: "Start fresh", kind: "action" },
          { id: "diff", command: "/diff", label: "Review diff", description: "Inspect changes", kind: "prompt", insertText: "Review diff" },
        ],
        files: [],
        agentModels: [],
        selectedIndex: 1,
        onSelectCommand: () => {},
        onSelectFile: () => {},
        onSelectAgentModel: () => {},
        onHoverIndex: () => {},
        onClose: () => {},
      },
    });
    expect(body).toContain(`id="${attrs["aria-controls"]}"`);
    expect(body).toContain(`id="${ids.optionId(0)}"`);
    expect(body).toContain(`id="${attrs["aria-activedescendant"]}"`);
  });

  it("wires createTriggerComboboxIds and triggerComboboxAttrs into both composers", () => {
    for (const src of [composerSource, newThreadSource]) {
      expect(src).toContain("createTriggerComboboxIds");
      expect(src).toContain("triggerComboboxAttrs");
      expect(src).toContain("listboxId={comboboxIds.listboxId}");
      expect(src).toContain("optionId={comboboxIds.optionId}");
      expect(src).toContain("{...comboboxAttrs}");
    }
  });
});

describe("MaviHunks, MaviChanges, and ManviClaudeModel ARIA semantics", () => {
  it("renders hunk header, sign, and text as semantic table cells in MaviHunks", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: [
          {
            oldStart: 1,
            oldLines: 2,
            newStart: 1,
            newLines: 2,
            lines: ["-const oldVal = 1;", "+const newVal = 2;"],
          },
        ],
      },
    });
    // MaviHunks renders a native <table> (no ARIA table roles): the hunk
    // header is a colgroup <th>, and each line's sign and text are <td> cells
    // with a visually hidden added/removed label.
    expect(body).toMatch(/<table[^>]*aria-label="Changes"[^>]*>/);
    expect(body).toMatch(/<th[^>]*scope="colgroup"[^>]*>@@ −1,2 \+1,2<\/th>/);
    expect(body).toContain('<span class="sr-only">removed</span>');
    expect(body).toContain('<span class="sr-only">added</span>');
    expect(body.match(/<td\b/g)?.length).toBeGreaterThanOrEqual(4);
  });

  it("renders aria-pressed on Turn/Thread scope toggles and Turn chip buttons in MaviChanges", () => {
    const thread: ThreadState = {
      items: [
        {
          kind: "tool",
          id: "t1",
          turn: 1,
          name: "Edit",
          input: { file_path: "/repo/a.ts", old_string: "a", new_string: "b" },
          partialInput: "",
          status: "ok",
          result: "",
          patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ["-a", "+b"] }],
          parentId: null,
          approval: null,
          background: false,
          startedAt: null,
        },
        {
          kind: "tool",
          id: "t2",
          turn: 2,
          name: "Edit",
          input: { file_path: "/repo/b.ts", old_string: "c", new_string: "d" },
          partialInput: "",
          status: "ok",
          result: "",
          patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ["-c", "+d"] }],
          parentId: null,
          approval: null,
          background: false,
          startedAt: null,
        },
      ],
      turn: 2,
      conversationId: null,
      model: null,
      permissionMode: null,
      cwd: "/repo",
      agentVersion: null,
      activity: null,
      rateLimit: null,
      wait: null,
      turnStartedAt: null,
      lastEventAt: null,
      costUsd: 0,
      backgroundTasks: [],
      lineAt: null,
      turnFiles: {},
      stderr: [],
      ended: null,
      lastSeq: 2,
    };

    const { body } = render(MaviChanges, {
      props: { thread, root: "/repo", sessionId: "s1", onHide: () => {} },
    });
    expect(body).toContain('aria-pressed="true"');
    expect(body).toContain('aria-pressed="false"');
    expect(body.match(/aria-pressed="/g)?.length).toBe(4);
  });

  it("labels the password input and marks errors with role=\"alert\" in ManviClaudeModel", () => {
    const { warnings } = compile(manviClaudeSource, {
      generate: "client",
      filename: "ManviClaudeModel.svelte",
    });
    expect(warnings).toEqual([]);
    // #373 labels the key input through FormField (a visible <label for>), which supersedes #698's aria-label.
    expect(manviClaudeSource).toContain('<FormField label={keySaved ? "Replace Anthropic API key" : "Anthropic API key"}');
    expect(manviClaudeSource).toContain('<p class="text-danger" role="alert">{error}</p>');

    const { body } = render(ManviClaudeModel, { props: {} });
    expect(body).toContain("Manvi's model");
  });
});
