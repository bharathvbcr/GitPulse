import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import Dialog, { closesOnKey, preferredFocus, sheetOffset, sheetSlide } from "./Dialog.svelte";
import { BACKDROP_IN_MS, BACKDROP_OUT_MS, CARD_IN_MS, CARD_OUT_MS } from "../ui/transitions";
import { setReduceMotionOverride, type MediaMatch } from "../motion/easing";
import { nativeDialog } from "../ui/nativeDialog";

const source = readFileSync(new URL("./Dialog.svelte", import.meta.url), "utf8");
const appCss = readFileSync(new URL("../../app.css", import.meta.url), "utf8");

const text = (value: string) => createRawSnippet(() => ({ render: () => `<p>${value}</p>` }));

function dialog(props: Record<string, unknown> = {}): string {
  return render(Dialog, {
    props: { open: true, title: "Delete branch?", children: text("body text"), ...props },
  } as never).body;
}

const media = (matches: boolean): MediaMatch => ({ matchMedia: () => ({ matches }) as MediaQueryList });

afterEach(() => setReduceMotionOverride(false));

describe("Dialog markup", () => {
  it("compiles without warnings", () => {
    const { warnings } = compile(source, { generate: "client", filename: "Dialog.svelte" });
    expect(warnings).toEqual([]);
  });

  it("renders nothing while closed", () => {
    expect(dialog({ open: false })).not.toContain("<dialog");
  });

  it("is a native modal dialog named by its title", () => {
    const html = dialog();
    expect(html).toContain("<dialog");
    expect(html).toContain('aria-modal="true"');
    const labelledBy = /aria-labelledby="([^"]+)"/.exec(html)?.[1];
    expect(labelledBy).toBeTruthy();
    // Svelte's server output brackets dynamic text in <!--[0--> comments.
    expect(html).toMatch(new RegExp(`<h2 id="${labelledBy}"[^>]*>(?:<!--[^>]*-->)*Delete branch\\?`));
    // aria-modal is the marker isModalOccupied() looks for alongside dialog[open].
    expect(html.match(/aria-modal="true"/g)).toHaveLength(1);
  });

  it("promotes the card via native top-layer <dialog> without a manual scrim or z-index", () => {
    const html = dialog();
    expect(html).toContain("gp-dialog");
    expect(html).toContain("gp-card");
    expect(html).not.toContain("gp-scrim");
    expect(source).toContain("use:nativeDialog");
    expect(source).not.toMatch(/z-\[|\bz-\d+\b|z-index:\s*\d/);
  });

  it("accepts a snippet as the title", () => {
    const html = dialog({ title: createRawSnippet(() => ({ render: () => "<span>Rebase <b>main</b></span>" })) });
    expect(html).toContain("<span>Rebase <b>main</b></span>");
  });

  it("renders the body and, only when given, the footer", () => {
    const withFooter = dialog({ footer: text("footer buttons") });
    expect(withFooter).toContain("body text");
    expect(withFooter).toContain("data-dialog-footer");
    expect(withFooter).toContain("footer buttons");
    expect(dialog()).not.toContain("data-dialog-footer");
  });

  describe("sizes", () => {
    it("md is 480 wide and lg is 720, centred in the top layer", () => {
      const md = dialog({ size: "md" });
      expect(md).toContain('data-dialog-size="md"');
      expect(md).toContain("max-w-120");
      expect(md).not.toContain("data-dialog-edge=");
      const lg = dialog({ size: "lg" });
      expect(lg).toContain('data-dialog-size="lg"');
      expect(lg).toContain("max-w-180");
      // Tailwind's spacing unit is 4px: 120 * 4 = 480, 180 * 4 = 720.
      expect(120 * 4).toBe(480);
      expect(180 * 4).toBe(720);
    });

    it("sheet is a full-height panel anchored to the chosen edge", () => {
      const right = dialog({ size: "sheet" });
      expect(right).toContain('data-dialog-size="sheet"');
      expect(right).toContain('data-dialog-edge="right"');
      expect(right).toContain("h-full");
      expect(right).toContain("var(--gp-r-xl) 0 0 var(--gp-r-xl)");
      const left = dialog({ size: "sheet", edge: "left" });
      expect(left).toContain('data-dialog-edge="left"');
      expect(left).toContain("0 var(--gp-r-xl) var(--gp-r-xl) 0");
    });

    it("rounds md and lg with the xl radius token, never a literal", () => {
      expect(dialog()).toContain("border-radius: var(--gp-r-xl)");
      expect(source).not.toMatch(/rounded-\[|rounded-3xl|\d+px\s*\)?;?"/);
    });
  });

  describe("dismissal", () => {
    it("shows a labelled close button when it can be dismissed", () => {
      expect(dialog()).toMatch(/<button[^>]*aria-label="Close"/);
    });

    it("drops the close button when dismissable is false", () => {
      expect(dialog({ dismissable: false })).not.toContain('aria-label="Close"');
    });

    it("closes on Escape only when dismissable", () => {
      expect(closesOnKey({ key: "Escape" }, true)).toBe(true);
      expect(closesOnKey({ key: "Escape" }, false)).toBe(false);
    });

    it("ignores every other key", () => {
      for (const key of ["Enter", " ", "Tab", "a", "ArrowDown", "Backspace"]) {
        expect(closesOnKey({ key }, true), key).toBe(false);
      }
    });

    it("does not close on the Escape that cancels an IME composition", () => {
      expect(closesOnKey({ key: "Escape", isComposing: true }, true)).toBe(false);
      expect(closesOnKey({ key: "Escape", keyCode: 229 }, true)).toBe(false);
    });

    it("guards close() itself, so no path closes a non-dismissable dialog", () => {
      expect(source).toMatch(/function close\(\) \{\s*if \(!dismissable\) return;/);
    });

    it("delegates native cancel and backdrop dismissal to nativeDialog and closesOnKey", () => {
      expect(source).toContain("oncancel={onCancel}");
      expect(source).toContain('if (closesOnKey({ key: "Escape" }, dismissable))');
      expect(source).toContain("use:nativeDialog={{");
      expect(source).toContain("onDismiss: close");
    });
  });
});

describe("Dialog enter and exit", () => {
  it("delegates top-layer enter and exit transitions to CSS @starting-style and allow-discrete", () => {
    expect(source).not.toMatch(/\b(?:in|out):/);
    expect(appCss).toContain("dialog.gp-dialog");
    expect(appCss).toContain("dialog.gp-dialog::backdrop");
    expect(appCss).toContain("@starting-style");
    expect(appCss).toContain("transition-behavior: allow-discrete");
  });

  it("carries no literal duration or easing of its own", () => {
    expect(source).not.toMatch(/\b\d+ms\b|duration:\s*\d|cubic-bezier|\bdelay:\s*\d/);
  });

  describe("sheetSlide", () => {
    const node = {} as Element;

    it("enters on the card's slow token and exits on its shorter exit token", () => {
      const enter = sheetSlide(node, { edge: "right", media: media(false) });
      const exit = sheetSlide(node, { edge: "right", outro: true, media: media(false) });
      expect(enter.duration).toBe(CARD_IN_MS);
      expect(exit.duration).toBe(CARD_OUT_MS);
      expect(exit.duration as number).toBeLessThan(enter.duration as number);
      // The scrim obeys the same rule, which is what the card is paired with.
      expect(BACKDROP_OUT_MS).toBeLessThan(BACKDROP_IN_MS);
    });

    it("slides from the right edge in and back out", () => {
      const enter = sheetSlide(node, { edge: "right", media: media(false) });
      expect(enter.css?.(0, 1)).toBe("transform: translateX(100%);");
      expect(enter.css?.(1, 0)).toBe("transform: translateX(0%);");
      const exit = sheetSlide(node, { edge: "right", outro: true, media: media(false) });
      expect(exit.css?.(0, 1)).toBe("transform: translateX(100%); opacity: 0;");
      expect(exit.css?.(1, 0)).toBe("transform: translateX(0%); opacity: 1;");
    });

    it("slides from the left edge the other way", () => {
      const enter = sheetSlide(node, { edge: "left", media: media(false) });
      expect(enter.css?.(0, 1)).toBe("transform: translateX(-100%);");
      expect(sheetOffset(0.5, "left")).toBe(-50);
      expect(sheetOffset(0.5, "right")).toBe(50);
    });

    it("never overshoots the edge it is anchored to, even when the spring does", () => {
      expect(sheetOffset(1.09, "right")).toBe(0);
      expect(sheetOffset(1.09, "left")).toBe(0);
      expect(sheetOffset(-0.2, "right")).toBe(100);
      const enter = sheetSlide(node, { edge: "right", media: media(false) });
      expect(enter.css?.(1.09, -0.09)).toBe("transform: translateX(0%);");
    });

    it("uses transform and opacity only", () => {
      const enter = sheetSlide(node, { edge: "right", media: media(false) });
      const exit = sheetSlide(node, { edge: "right", outro: true, media: media(false) });
      for (const css of [enter.css?.(0.5, 0.5) ?? "", exit.css?.(0.5, 0.5) ?? ""]) {
        for (const property of css.split(";").map((part) => part.split(":")[0].trim()).filter(Boolean)) {
          expect(["transform", "opacity"], property).toContain(property);
        }
      }
    });

    it("drops to zero duration under the system's reduce-motion preference", () => {
      expect(sheetSlide(node, { edge: "right", media: media(true) }).duration).toBe(0);
      expect(sheetSlide(node, { edge: "right", outro: true, media: media(true) }).duration).toBe(0);
    });

    it("drops to zero duration under the in-app reduce-motion switch, whatever the system says", () => {
      setReduceMotionOverride(true);
      expect(sheetSlide(node, { edge: "right", media: media(false) }).duration).toBe(0);
    });
  });
});

describe("Dialog focus", () => {
  type FakeNode = { querySelector: (s: string) => FakeRegion | null };
  type FakeRegion = { querySelectorAll: (s: string) => FakeFocusable[] };
  type FakeFocusable = { id: string; hasAttribute: (n: string) => boolean; getAttribute: (n: string) => string | null };

  const focusable = (id: string): FakeFocusable => ({ id, hasAttribute: () => false, getAttribute: () => null });
  const card = (body: FakeFocusable[], footer: FakeFocusable[]): FakeNode => ({
    querySelector: (selector) => {
      if (selector === "[data-dialog-body]") return { querySelectorAll: () => body };
      if (selector === "[data-dialog-footer]") return { querySelectorAll: () => footer };
      return null;
    },
  });

  it("lands on the first control in the body, not on the header's Close button", () => {
    const field = focusable("branch-name");
    expect(preferredFocus(card([field, focusable("second")], [focusable("ok")]))).toBe(field);
  });

  it("falls to the footer when the body has nothing focusable", () => {
    const ok = focusable("ok");
    expect(preferredFocus(card([], [ok, focusable("cancel")]))).toBe(ok);
  });

  it("falls to the card itself when only the Close button exists", () => {
    const empty = card([], []);
    expect(preferredFocus(empty)).toBe(empty);
  });

  it("is wired into nativeDialog, with initialFocus taking precedence", () => {
    expect(source).toContain("use:nativeDialog={{");
    expect(source).toMatch(/function resolveInitialFocus\(dialogEl: HTMLElement\): HTMLElement \{\s*const requested = initialFocus \? initialFocus\(\) : null;\s*if \(requested\) return requested;/);
    expect(source).toContain("preferredFocus(dialogEl)");
  });
});

/**
 * The shell's top-layer lifecycle, as Dialog wires it: nativeDialog calls
 * showModal(), moves focus to preferredFocus / initialFocus, blocks cancel
 * when dismissable is false, and restores focus to the opener on destroy.
 */
describe("Dialog top-layer behavior through nativeDialog", () => {
  class FakeDialog {
    open = false;
    listeners = new Map<string, Set<(e: unknown) => void>>();
    isConnected = true;
    showModalCalls = 0;
    closeCalls = 0;
    constructor(readonly name: string) {}
    showModal() {
      this.open = true;
      this.showModalCalls += 1;
    }
    close() {
      this.open = false;
      this.closeCalls += 1;
    }
    focus() {
      (globalThis as unknown as { document: { activeElement: unknown } }).document.activeElement = this;
    }
    addEventListener(type: string, fn: (e: unknown) => void) {
      let set = this.listeners.get(type);
      if (!set) {
        set = new Set();
        this.listeners.set(type, set);
      }
      set.add(fn);
    }
    removeEventListener(type: string, fn: (e: unknown) => void) {
      this.listeners.get(type)?.delete(fn);
    }
    querySelectorAll() {
      return [];
    }
    dispatch(type: string, event: Record<string, unknown>) {
      for (const fn of this.listeners.get(type) ?? []) fn(event);
    }
  }

  const g = globalThis as unknown as Record<string, unknown>;
  afterEach(() => {
    delete g.document;
    delete g.HTMLElement;
  });

  function setup() {
    g.HTMLElement = FakeDialog;
    const opener = new FakeDialog("opener");
    g.document = { activeElement: opener };
    const field = new FakeDialog("field");
    const node = new FakeDialog("dialog");
    return { opener, field, node };
  }

  const active = () => (g.document as { activeElement: FakeDialog }).activeElement;

  it("opens via showModal() and moves focus to the element Dialog asks for", () => {
    const { node, field } = setup();
    const action = nativeDialog(node as unknown as HTMLDialogElement, {
      initialFocus: () => field as unknown as HTMLElement,
    });
    expect(node.showModalCalls).toBe(1);
    expect(node.open).toBe(true);
    expect(active()).toBe(field);
    action.destroy();
  });

  it("closes via onDismiss on native cancel only when dismissable", () => {
    const { node } = setup();
    let dismissed = 0;
    const action = nativeDialog(node as unknown as HTMLDialogElement, {
      dismissable: false,
      onDismiss: () => {
        dismissed += 1;
      },
    });
    let prevented = false;
    node.dispatch("cancel", { preventDefault: () => (prevented = true) });
    expect(prevented).toBe(true);
    expect(dismissed).toBe(0);

    action.update({
      dismissable: true,
      onDismiss: () => {
        dismissed += 1;
      },
    });
    node.dispatch("cancel", { preventDefault: () => {} });
    expect(dismissed).toBe(1);
    action.destroy();
  });

  it("returns focus to the opener and closes the dialog on destroy", () => {
    const { node, field, opener } = setup();
    const action = nativeDialog(node as unknown as HTMLDialogElement, {
      initialFocus: () => field as unknown as HTMLElement,
    });
    expect(active()).toBe(field);
    action.destroy();
    expect(node.closeCalls).toBe(1);
    expect(active()).toBe(opener);
  });

  it("does not steal focus back to an opener that left the page", () => {
    const { node, field, opener } = setup();
    const action = nativeDialog(node as unknown as HTMLDialogElement, {
      initialFocus: () => field as unknown as HTMLElement,
    });
    opener.isConnected = false;
    action.destroy();
    expect(active()).toBe(field);
  });
});
