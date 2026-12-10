import { themeStore } from "../stores/themeStore";

/** Element id used by modStore.ts for document-level community mod CSS. */
export const MOD_STYLE_ELEMENT_ID = "waylode-mod-styles";

/** Attribute marking Shadow DOM host elements that encapsulate supervision UI. */
export const SUPERVISION_SHADOW_HOST_ATTR = "data-waylode-shadow-host";

/**
 * Resets every inheritable CSS property that the mod CSS sanitizer allows
 * (`src-tauri/src/mods/css_sanitizer.rs`) on `:host` back to Waylode's own
 * base values (never `initial`, which would fall back to browser defaults).
 * Inherited values set by mod rules on moddable ancestors therefore cannot
 * leak across the shadow boundary.
 */
export const SHADOW_HOST_RESET_CSS = `:host {
  color: rgb(var(--c-text));
  font-family: var(--font-sans);
  font-weight: 400;
  font-style: normal;
  letter-spacing: normal;
  line-height: var(--text-xs--line-height);
  text-shadow: none;
  caret-color: auto;
  accent-color: rgb(var(--c-accent));
}`;

const THEME_MIRROR_CLASSES = ["dark", "light", "macos"] as const;

interface RegisteredShadowHost {
  shadowRoot: ShadowRoot;
  contentEl: HTMLElement | null;
}

const registeredHosts = new Set<RegisteredShadowHost>();
let cachedResetSheet: CSSStyleSheet | null = null;
let cachedAppSheets: CSSStyleSheet[] = [];
let headObserver: MutationObserver | null = null;
let rootObserver: MutationObserver | null = null;
let themeUnsubscribe: (() => void) | null = null;
let syncScheduled = false;

/** Returns true when a document stylesheet node belongs to a community mod. */
export function isModStyleNode(node: Element | ProcessingInstruction | null | undefined): boolean {
  if (!node || !("getAttribute" in node)) return false;
  const el = node as Element;
  return el.id === MOD_STYLE_ELEMENT_ID || el.hasAttribute("data-waylode-mod");
}

function supportsAdoptedStyleSheets(shadowRoot: ShadowRoot): boolean {
  return (
    typeof CSSStyleSheet !== "undefined" &&
    typeof CSSStyleSheet.prototype?.replaceSync === "function" &&
    "adoptedStyleSheets" in shadowRoot
  );
}

/**
 * Extracts CSS text from every non-mod document stylesheet.
 * Skips `#waylode-mod-styles` and any stylesheet whose rules cannot be read
 * (for example cross-origin sheets).
 */
export function collectAppStyleTexts(doc: Pick<Document, "styleSheets">): string[] {
  const texts: string[] = [];
  const sheets = doc.styleSheets;
  if (!sheets) return texts;
  for (let i = 0; i < sheets.length; i++) {
    const sheet = sheets[i];
    if (!sheet || isModStyleNode(sheet.ownerNode)) continue;
    try {
      const rules = sheet.cssRules;
      if (!rules || rules.length === 0) continue;
      const parts: string[] = [];
      for (let j = 0; j < rules.length; j++) {
        parts.push(rules[j].cssText);
      }
      const css = parts.join("\n");
      if (css.trim().length > 0) {
        texts.push(css);
      }
    } catch {
      // Cross-origin or unreadable stylesheet; skip safely.
    }
  }
  return texts;
}

function buildAdoptedStyleSheets(doc: Pick<Document, "styleSheets">): CSSStyleSheet[] {
  if (!cachedResetSheet) {
    cachedResetSheet = new CSSStyleSheet();
    cachedResetSheet.replaceSync(SHADOW_HOST_RESET_CSS);
  }
  const appTexts = collectAppStyleTexts(doc);
  const sheets: CSSStyleSheet[] = [cachedResetSheet];
  for (const text of appTexts) {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(text);
    sheets.push(sheet);
  }
  cachedAppSheets = sheets;
  return sheets;
}

/**
 * Mirrors documentElement's theme and platform classes (`dark`, `light`, `macos`)
 * onto the shadow root's inner wrapper so Tailwind v4 `@custom-variant dark`
 * and `.macos` rules match identically inside the shadow tree.
 */
export function syncThemeClasses(
  sourceRoot: Pick<Element, "classList"> | null | undefined,
  targetEl: Pick<Element, "classList"> | null | undefined,
): void {
  if (!sourceRoot || !targetEl) return;
  for (const cls of THEME_MIRROR_CLASSES) {
    targetEl.classList.toggle(cls, sourceRoot.classList.contains(cls));
  }
}

function applyStylesToHost(entry: RegisteredShadowHost, doc: Document): void {
  syncThemeClasses(doc.documentElement, entry.contentEl);
  if (supportsAdoptedStyleSheets(entry.shadowRoot)) {
    entry.shadowRoot.adoptedStyleSheets = cachedAppSheets;
    return;
  }
  // Fallback for environments without constructable stylesheets.
  let fallback = entry.shadowRoot.querySelector("style[data-waylode-shadow-fallback]");
  if (!fallback) {
    fallback = doc.createElement("style");
    fallback.setAttribute("data-waylode-shadow-fallback", "true");
    entry.shadowRoot.prepend(fallback);
  }
  fallback.textContent = [SHADOW_HOST_RESET_CSS, ...collectAppStyleTexts(doc)].join("\n");
}

/** Rebuilds shared app stylesheets (excluding `#waylode-mod-styles`) and pushes them to all active shadow hosts. */
export function syncAllShadowHosts(doc: Document | undefined = typeof document !== "undefined" ? document : undefined): void {
  if (!doc || registeredHosts.size === 0) return;
  if (typeof CSSStyleSheet !== "undefined" && typeof CSSStyleSheet.prototype?.replaceSync === "function") {
    buildAdoptedStyleSheets(doc);
  }
  for (const entry of registeredHosts) {
    applyStylesToHost(entry, doc);
  }
}

function scheduleSync(): void {
  if (syncScheduled || typeof document === "undefined") return;
  syncScheduled = true;
  queueMicrotask(() => {
    syncScheduled = false;
    syncAllShadowHosts(document);
  });
}

function isModStyleMutation(mutation: MutationRecord): boolean {
  const targetEl =
    mutation.target.nodeType === 1
      ? (mutation.target as Element)
      : mutation.target.parentElement;
  if (isModStyleNode(targetEl)) return true;
  if (mutation.type === "childList") {
    const nodes = [...Array.from(mutation.addedNodes), ...Array.from(mutation.removedNodes)];
    if (nodes.length > 0 && nodes.every((n) => n.nodeType === 1 && isModStyleNode(n as Element))) {
      return true;
    }
  }
  return false;
}

function ensureObservers(): void {
  if (typeof document === "undefined") return;
  if (!headObserver && typeof MutationObserver !== "undefined" && document.head) {
    headObserver = new MutationObserver((mutations) => {
      let relevant = false;
      for (const mutation of mutations) {
        if (isModStyleMutation(mutation)) continue;
        relevant = true;
        for (const node of Array.from(mutation.addedNodes)) {
          if (node.nodeType === 1 && (node as Element).tagName === "LINK") {
            node.addEventListener("load", scheduleSync, { once: true });
          }
        }
      }
      if (relevant) scheduleSync();
    });
    headObserver.observe(document.head, {
      childList: true,
      subtree: true,
      characterData: true,
      attributes: true,
    });
  }
  if (!rootObserver && typeof MutationObserver !== "undefined" && document.documentElement) {
    rootObserver = new MutationObserver(() => {
      for (const entry of registeredHosts) {
        syncThemeClasses(document.documentElement, entry.contentEl);
      }
      scheduleSync();
    });
    rootObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "style", "data-theme", "data-motion"],
    });
  }
  if (!themeUnsubscribe) {
    themeUnsubscribe = themeStore.subscribe(() => {
      scheduleSync();
    });
  }
}

function teardownObserversIfIdle(): void {
  if (registeredHosts.size > 0) return;
  headObserver?.disconnect();
  headObserver = null;
  rootObserver?.disconnect();
  rootObserver = null;
  themeUnsubscribe?.();
  themeUnsubscribe = null;
}

/**
 * Registers a supervision ShadowRoot with the shared stylesheet synchronizer.
 * Immediately adopts Waylode's compiled app styles (without `#waylode-mod-styles`)
 * and mirrors theme classes, and returns an unregister cleanup function.
 */
export function registerShadowHost(
  shadowRoot: ShadowRoot,
  contentEl: HTMLElement | null,
): () => void {
  const entry: RegisteredShadowHost = { shadowRoot, contentEl };
  registeredHosts.add(entry);
  ensureObservers();
  if (typeof document !== "undefined") {
    if (
      cachedAppSheets.length === 0 &&
      typeof CSSStyleSheet !== "undefined" &&
      typeof CSSStyleSheet.prototype?.replaceSync === "function"
    ) {
      buildAdoptedStyleSheets(document);
    }
    applyStylesToHost(entry, document);
  }
  return () => {
    registeredHosts.delete(entry);
    teardownObserversIfIdle();
  };
}

/**
 * Queries `selector` across both light DOM and any open supervision shadow
 * hosts under `root`. Used by callers such as MaviPane's IntersectionObserver
 * and keyboard focus jump so shadow encapsulation does not break navigation.
 */
export function queryShadowAware<T extends Element = HTMLElement>(
  root: ParentNode,
  selector: string,
): T[] {
  const results: T[] = [];
  const seen = new Set<T>();
  const add = (el: T) => {
    if (!seen.has(el)) {
      seen.add(el);
      results.push(el);
    }
  };
  for (const el of Array.from(root.querySelectorAll<T>(selector))) {
    add(el);
  }
  for (const host of Array.from(root.querySelectorAll(`[${SUPERVISION_SHADOW_HOST_ATTR}="true"]`))) {
    const sr = (host as HTMLElement).shadowRoot;
    if (!sr) continue;
    for (const el of Array.from(sr.querySelectorAll<T>(selector))) {
      add(el);
    }
  }
  return results;
}

/** Test-only reset for cached stylesheet state between runs. */
export function resetShadowStylesForTests(): void {
  registeredHosts.clear();
  cachedResetSheet = null;
  cachedAppSheets = [];
  teardownObserversIfIdle();
}
