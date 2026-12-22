// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * `scrollFeel.ts` reads private xterm fields to shift rows by a fraction. Its
 * other tests hand it an object of the shape it expects, which is how a wrong
 * name (`viewport` for `_viewport`) shipped as a feature that never ran. This
 * holds the names to the xterm the app is built with.
 */
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { describe, expect, it } from "vitest";

const require = createRequire(import.meta.url);
const bundle = readFileSync(require.resolve("@xterm/xterm").replace(/\.js$/, ".mjs"), "utf8");
const source = readFileSync(new URL("./scrollFeel.ts", import.meta.url), "utf8");

describe("the xterm internals scrollFeel reads", () => {
  it("assigns the viewport to the field the shift subscribes through", () => {
    // `this._viewport = this._register(createInstance(Viewport, ...))`, minified.
    expect(bundle).toMatch(/this\._viewport=this\._register\(/);
    expect(source).toContain("core?._viewport?._scrollableElement");
  });

  it("keeps the scrollable element and the synchronous redraw the shift needs", () => {
    expect(bundle).toMatch(/this\._scrollableElement=this\._register\(/);
    expect(bundle).toMatch(/refreshRows\(\w+,\w+,\w+=!1,\w+=!1\)/);
  });

  it("keeps the queued draw a glide drops, and the scroll position it rests", () => {
    expect(bundle).toMatch(/this\._renderDebouncer=new /);
    // With no rows queued, the frame draws nothing and still runs what else waits for it.
    for (const form of [
      /this\._rowStart===void 0\|\|this\._rowEnd===void 0\|\|this\._rowCount===void 0\)\{this\._runRefreshCallbacks\(\);return\}/,
      /setScrollPosition\(\w+\)\{\w+\.reuseAnimation\?/,
      /setScrollDimensions\(\w+\)\{/,
      /inSmoothScrolling:/,
      // Read while a full history drops lines.
      /this\._isSyncing=!0/,
      /this\._smoothScrolling=null/,
      /setSmoothScrollDuration\(\w+\)\{this\._smoothScrollDuration=/,
      /getScrollDimensions\(\)\{/,
      /getScrollPosition\(\)\{/,
      /this\.to=\w+,this\.duration=\w+,this\.startTime=/,
    ]) expect(form.test(bundle), String(form)).toBe(true);
  });
});
