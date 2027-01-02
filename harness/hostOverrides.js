// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// Host values a harness page fakes: a window size, a hidden document, the clipboard, the platform.
//
// Loaded as a classic script, before any module on the page runs. A page fakes one of these with
// `window.__gpStubs.set(key, value)` and gives back the real one with `clear(key)`. It never
// redefines the property itself.
//
// Why: redefining one of these properties in the middle of a run is not enough. WebKit's JIT
// keeps reading the real value in code it has already optimised. The window-zoom check in
// terminal.html failed every run on WKWebView once svelte 5.59 changed which functions were hot
// by then, and passed with the JIT off. So each property is replaced once, here, by an accessor
// that answers the override when one is set and the real value otherwise, and it never changes
// shape again.
(() => {
  const overrides = new Map();
  const keys = new Set();
  /** Replaces `target[name]` with an accessor that answers `overrides.get(key)` when set. */
  const wrap = (target, name, key) => {
    let owner = target;
    let real;
    while (owner && !(real = Object.getOwnPropertyDescriptor(owner, name))) owner = Object.getPrototypeOf(owner);
    // An engine without the property (no ClipboardItem, say) reads as undefined until a page sets it.
    const read = real?.get ? () => real.get.call(target) : () => real?.value;
    Object.defineProperty(target, name, {
      configurable: true,
      enumerable: real?.enumerable ?? false,
      get() { return overrides.has(key) ? overrides.get(key) : read(); },
    });
    keys.add(key);
  };
  wrap(window, "innerWidth", "innerWidth");
  wrap(window, "innerHeight", "innerHeight");
  wrap(document, "hidden", "hidden");
  wrap(navigator, "clipboard", "clipboard");
  wrap(navigator, "platform", "platform");
  wrap(window, "ClipboardItem", "ClipboardItem");
  const known = (key) => {
    if (!keys.has(key)) throw new Error(`hostOverrides has no ${JSON.stringify(key)}; it fakes ${[...keys].join(", ")}`);
    return key;
  };
  window.__gpStubs = Object.freeze({
    set(key, value) { overrides.set(known(key), value); },
    clear(key) { overrides.delete(known(key)); },
  });
})();
