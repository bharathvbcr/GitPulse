import { afterEach, describe, expect, it, vi } from "vitest";
import {
  MOD_STYLE_ELEMENT_ID,
  SHADOW_HOST_RESET_CSS,
  SUPERVISION_SHADOW_HOST_ATTR,
  collectAppStyleTexts,
  isModStyleNode,
  queryShadowAware,
  registerShadowHost,
  resetShadowStylesForTests,
  syncAllShadowHosts,
  syncThemeClasses,
} from "./shadowStyles";
import { resolveSupervisionOverlayTarget, SUPERVISION_OVERLAY_HOST_SELECTOR } from "../dom/portal";
import { popover } from "./popover";

afterEach(() => {
  resetShadowStylesForTests();
  vi.unstubAllGlobals();
});

describe("shadowStyles helpers", () => {
  it("identifies mod stylesheet nodes and excludes #waylode-mod-styles when collecting app styles", () => {
    const modNode = {
      id: MOD_STYLE_ELEMENT_ID,
      getAttribute: () => null,
      hasAttribute: () => false,
    } as unknown as Element;
    const taggedModNode = {
      id: "other",
      getAttribute: () => "true",
      hasAttribute: (name: string) => name === "data-waylode-mod",
    } as unknown as Element;
    const appNode = {
      id: "app-styles",
      getAttribute: () => null,
      hasAttribute: () => false,
    } as unknown as Element;

    expect(isModStyleNode(null)).toBe(false);
    expect(isModStyleNode(modNode)).toBe(true);
    expect(isModStyleNode(taggedModNode)).toBe(true);
    expect(isModStyleNode(appNode)).toBe(false);

    const fakeDoc = {
      styleSheets: [
        {
          ownerNode: appNode,
          cssRules: [{ cssText: ".gp-card { border-radius: 8px; }" }],
        },
        {
          ownerNode: modNode,
          cssRules: [{ cssText: ".gp-card { background: hotpink !important; }" }],
        },
        {
          ownerNode: appNode,
          get cssRules() {
            throw new Error("SecurityError: cross-origin");
          },
        },
        {
          ownerNode: appNode,
          cssRules: [],
        },
      ],
    } as unknown as Pick<Document, "styleSheets">;

    const collected = collectAppStyleTexts(fakeDoc);
    expect(collected).toEqual([".gp-card { border-radius: 8px; }"]);
  });

  it("mirrors dark, light, and macos classes onto shadow content wrappers", () => {
    const sourceClasses = new Set<string>(["dark", "macos"]);
    const targetClasses = new Set<string>(["light"]);
    const makeClassList = (set: Set<string>) =>
      ({
        contains: (name: string) => set.has(name),
        toggle: (name: string, force?: boolean) => {
          if (force) set.add(name);
          else set.delete(name);
          return set.has(name);
        },
      }) as unknown as DOMTokenList;

    syncThemeClasses(
      { classList: makeClassList(sourceClasses) },
      { classList: makeClassList(targetClasses) },
    );

    expect(targetClasses.has("dark")).toBe(true);
    expect(targetClasses.has("macos")).toBe(true);
    expect(targetClasses.has("light")).toBe(false);

    // Null-safe no-op
    syncThemeClasses(null, null);
  });

  it("queries elements across both light DOM and open supervision shadow hosts", () => {
    const lightEl = { id: "light-approval" } as unknown as HTMLElement;
    const shadowEl = { id: "shadow-approval" } as unknown as HTMLElement;
    const host = {
      shadowRoot: {
        querySelectorAll: (sel: string) => (sel === ".mavi-approval" ? [shadowEl] : []),
      },
    } as unknown as HTMLElement;
    const closedHost = { shadowRoot: null } as unknown as HTMLElement;

    const root = {
      querySelectorAll: (sel: string) => {
        if (sel === ".mavi-approval") return [lightEl];
        if (sel === `[${SUPERVISION_SHADOW_HOST_ATTR}="true"]`) return [host, closedHost];
        return [];
      },
    } as unknown as ParentNode;

    const found = queryShadowAware(root, ".mavi-approval");
    expect(found).toEqual([lightEl, shadowEl]);
  });

  it("adopts non-mod stylesheets into registered shadow roots and synchronizes updates", () => {
    class FakeCSSStyleSheet {
      text = "";
      replaceSync(css: string) {
        this.text = css;
      }
    }
    vi.stubGlobal("CSSStyleSheet", FakeCSSStyleSheet);

    const rootClasses = new Set<string>(["dark"]);
    const contentClasses = new Set<string>();
    const makeClassList = (set: Set<string>) =>
      ({
        contains: (name: string) => set.has(name),
        toggle: (name: string, force?: boolean) => {
          if (force) set.add(name);
          else set.delete(name);
          return set.has(name);
        },
      }) as unknown as DOMTokenList;

    const appNode = { id: "app", getAttribute: () => null, hasAttribute: () => false };
    const modNode = { id: MOD_STYLE_ELEMENT_ID, getAttribute: () => null, hasAttribute: () => false };
    const fakeDoc = {
      documentElement: { classList: makeClassList(rootClasses) },
      head: null,
      styleSheets: [
        { ownerNode: appNode, cssRules: [{ cssText: ".gp-btn { color: rgb(var(--c-text)); }" }] },
        { ownerNode: modNode, cssRules: [{ cssText: "* { color: magenta !important; }" }] },
      ],
    } as unknown as Document;
    vi.stubGlobal("document", fakeDoc);

    const shadowRoot = { adoptedStyleSheets: [] as FakeCSSStyleSheet[] } as unknown as ShadowRoot;
    const contentEl = { classList: makeClassList(contentClasses) } as unknown as HTMLElement;

    const unregister = registerShadowHost(shadowRoot, contentEl);
    const adopted = shadowRoot.adoptedStyleSheets as unknown as FakeCSSStyleSheet[];
    expect(adopted.length).toBe(2);
    expect(adopted[0].text).toBe(SHADOW_HOST_RESET_CSS);
    expect(adopted[1].text).toContain(".gp-btn");
    expect(adopted.some((s) => s.text.includes("magenta"))).toBe(false);
    expect(contentClasses.has("dark")).toBe(true);

    // Theme switch updates mirrored classes and re-syncs adoptedStyleSheets
    rootClasses.delete("dark");
    rootClasses.add("light");
    syncAllShadowHosts(fakeDoc);
    expect(contentClasses.has("dark")).toBe(false);
    expect(contentClasses.has("light")).toBe(true);

    unregister();
  });

  it("observes document.head and documentElement mutations while ignoring #waylode-mod-styles", async () => {
    class FakeCSSStyleSheet {
      text = "";
      replaceSync(css: string) {
        this.text = css;
      }
    }
    vi.stubGlobal("CSSStyleSheet", FakeCSSStyleSheet);

    const observerCallbacks: Array<(mutations: MutationRecord[]) => void> = [];
    const disconnected: number[] = [];
    class FakeMutationObserver {
      cb: (mutations: MutationRecord[]) => void;
      idx: number;
      constructor(cb: (mutations: MutationRecord[]) => void) {
        this.cb = cb;
        this.idx = observerCallbacks.length;
        observerCallbacks.push(cb);
      }
      observe() {}
      disconnect() {
        disconnected.push(this.idx);
      }
    }
    vi.stubGlobal("MutationObserver", FakeMutationObserver);

    const rootClasses = new Set<string>(["dark"]);
    const contentClasses = new Set<string>();
    const makeClassList = (set: Set<string>) =>
      ({
        contains: (name: string) => set.has(name),
        toggle: (name: string, force?: boolean) => {
          if (force) set.add(name);
          else set.delete(name);
          return set.has(name);
        },
      }) as unknown as DOMTokenList;

    const appNode = { id: "app", getAttribute: () => null, hasAttribute: () => false };
    const modNode = {
      nodeType: 1,
      id: MOD_STYLE_ELEMENT_ID,
      getAttribute: () => null,
      hasAttribute: () => false,
    };
    let loadHandler: (() => void) | null = null;
    const linkNode = {
      nodeType: 1,
      tagName: "LINK",
      id: "chunk-css",
      getAttribute: () => null,
      hasAttribute: () => false,
      addEventListener: (type: string, fn: () => void) => {
        if (type === "load") loadHandler = fn;
      },
    };
    const sheets = [
      { ownerNode: appNode, cssRules: [{ cssText: ".a { color: red; }" }] },
    ];
    const fakeDoc = {
      documentElement: { classList: makeClassList(rootClasses) },
      head: { nodeType: 1 },
      styleSheets: sheets,
    } as unknown as Document;
    vi.stubGlobal("document", fakeDoc);

    const shadowRoot = { adoptedStyleSheets: [] as FakeCSSStyleSheet[] } as unknown as ShadowRoot;
    const contentEl = { classList: makeClassList(contentClasses) } as unknown as HTMLElement;

    const unregister = registerShadowHost(shadowRoot, contentEl);
    expect(observerCallbacks.length).toBe(2);

    // Mod-only mutations are ignored
    observerCallbacks[0]([
      {
        type: "childList",
        target: fakeDoc.head as unknown as Node,
        addedNodes: [modNode] as unknown as NodeList,
        removedNodes: [] as unknown as NodeList,
      } as MutationRecord,
      {
        type: "characterData",
        target: { nodeType: 3, parentElement: modNode } as unknown as Node,
        addedNodes: [] as unknown as NodeList,
        removedNodes: [] as unknown as NodeList,
      } as MutationRecord,
    ]);

    // Adding a real <link> stylesheet schedules sync and binds load handler
    sheets.push({ ownerNode: linkNode, cssRules: [{ cssText: ".b { color: blue; }" }] });
    observerCallbacks[0]([
      {
        type: "childList",
        target: fakeDoc.head as unknown as Node,
        addedNodes: [linkNode] as unknown as NodeList,
        removedNodes: [] as unknown as NodeList,
      } as MutationRecord,
    ]);
    await Promise.resolve();
    expect((shadowRoot.adoptedStyleSheets as unknown as FakeCSSStyleSheet[]).length).toBe(3);
    expect(loadHandler).not.toBeNull();
    loadHandler!();
    await Promise.resolve();

    // Root class mutation mirrors theme class immediately
    rootClasses.delete("dark");
    rootClasses.add("light");
    observerCallbacks[1]([]);
    expect(contentClasses.has("light")).toBe(true);
    expect(contentClasses.has("dark")).toBe(false);

    unregister();
    expect(disconnected).toEqual([0, 1]);
  });

  it("falls back to injecting a <style> element when adoptedStyleSheets is unavailable", () => {
    vi.stubGlobal("CSSStyleSheet", undefined);
    const created: Array<{ attrs: Record<string, string>; textContent: string }> = [];
    const prepended: unknown[] = [];
    const fakeDoc = {
      documentElement: {
        classList: { contains: () => false, toggle: () => false },
      },
      head: null,
      styleSheets: [
        {
          ownerNode: { id: "app", getAttribute: () => null, hasAttribute: () => false },
          cssRules: [{ cssText: ".gp-chip { display: inline-flex; }" }],
        },
      ],
      createElement: () => {
        const el = {
          attrs: {} as Record<string, string>,
          textContent: "",
          setAttribute(k: string, v: string) {
            this.attrs[k] = v;
          },
        };
        created.push(el);
        return el;
      },
    } as unknown as Document;
    vi.stubGlobal("document", fakeDoc);

    const shadowRoot = {
      querySelector: () => created[0] ?? null,
      prepend: (el: unknown) => prepended.push(el),
    } as unknown as ShadowRoot;

    const unregister = registerShadowHost(shadowRoot, null);
    expect(prepended.length).toBe(1);
    expect(created[0].textContent).toContain(SHADOW_HOST_RESET_CSS);
    expect(created[0].textContent).toContain(".gp-chip");
    unregister();
  });
});

describe("supervision overlay target and shadow-aware popover dismissal", () => {
  it("resolves supervision overlay host selector under SSR and falls back to body when absent", () => {
    expect(resolveSupervisionOverlayTarget()).toBe(SUPERVISION_OVERLAY_HOST_SELECTOR);

    class FakeHTMLElement {}
    const hostEl = new FakeHTMLElement();
    vi.stubGlobal("HTMLElement", FakeHTMLElement);
    vi.stubGlobal("document", {
      querySelector: (sel: string) => (sel === SUPERVISION_OVERLAY_HOST_SELECTOR ? hostEl : null),
    });
    expect(resolveSupervisionOverlayTarget()).toBe(hostEl);

    vi.stubGlobal("document", { querySelector: () => null });
    expect(resolveSupervisionOverlayTarget()).toBe("body");
  });

  it("keeps popover open when pointerdown originates from a trigger inside an open ShadowRoot", () => {
    const listeners = new Map<string, EventListener>();
    vi.stubGlobal("window", {
      addEventListener: (type: string, handler: EventListener) => listeners.set(type, handler),
      removeEventListener: (type: string) => listeners.delete(type),
    });
    const onDismiss = vi.fn();
    const panelNode = { contains: () => false } as unknown as HTMLElement;
    const action = popover(panelNode, {
      dismiss: { inside: "[data-manvi-menu], [data-manvi-chip]", pointer: "pointerdown" },
      onDismiss,
    });

    const shadowHost = { closest: () => null };
    const innerChip = {
      closest: (sel: string) => (sel.includes("[data-manvi-chip]") ? innerChip : null),
    };
    const handler = listeners.get("pointerdown");
    expect(handler).toBeDefined();

    // Event target is retargeted to shadowHost, but composedPath() includes innerChip.
    handler!({
      target: shadowHost,
      composedPath: () => [innerChip, shadowHost],
    } as unknown as Event);
    expect(onDismiss).not.toHaveBeenCalled();

    // Outside click still dismisses.
    handler!({
      target: shadowHost,
      composedPath: () => [shadowHost],
    } as unknown as Event);
    expect(onDismiss).toHaveBeenCalledWith("pointer");

    action.destroy();
  });
});
