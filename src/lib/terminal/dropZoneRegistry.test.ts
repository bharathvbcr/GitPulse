// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import {
  classifyDropRegion,
  createDropZoneRegistry,
  nativeDropToCssPoint,
  routePageFileDrags,
  type DropRegion,
} from "./dropZoneRegistry";

/** As much of an element as the registry asks about: what it contains, and what it is inside. */
function fakeElement(options: { inside?: Element[]; modal?: boolean; tree?: boolean } = {}): Element {
  const node = {
    contains: (other: unknown) => other === node || (other as { inside?: unknown[] }).inside?.includes(node) === true,
    closest: (selector: string) =>
      (options.modal && selector.includes("aria-modal")) || (options.tree && selector.includes("tree")) ? node : null,
    inside: options.inside ?? [],
  };
  return node as unknown as Element;
}

const WHOLE = { left: 0, top: 0, width: 200, height: 200 };

describe("dropZoneRegistry", () => {
  it("divides by the display scale only on Windows, where the drop position is in pixels", () => {
    const at = { x: 600, y: 300 };
    expect(nativeDropToCssPoint(at, { os: "windows", scaleFactor: 2, zoom: 1.5 })).toEqual({ x: 200, y: 100 });
    // A Retina Mac reports points: dividing again put the drop at half its distance.
    expect(nativeDropToCssPoint(at, { os: "macos", scaleFactor: 2, zoom: 1 })).toEqual(at);
    expect(nativeDropToCssPoint(at, { os: "linux", scaleFactor: 2, zoom: 1.5 })).toEqual({ x: 400, y: 200 });
    expect(nativeDropToCssPoint(at, { os: "windows", scaleFactor: Number.NaN, zoom: 0 })).toEqual(at);
  });

  it("classifies center vs left/right/top/bottom split drop bands", () => {
    const rect = { left: 100, top: 200, width: 400, height: 200 };
    expect(classifyDropRegion({ x: 50, y: 250 }, rect)).toBeNull();
    expect(classifyDropRegion({ x: 300, y: 300 }, rect)).toBe("center");
    expect(classifyDropRegion({ x: 115, y: 300 }, rect)).toBe("left");
    expect(classifyDropRegion({ x: 490, y: 300 }, rect)).toBe("right");
    expect(classifyDropRegion({ x: 300, y: 210 }, rect)).toBe("top");
    expect(classifyDropRegion({ x: 300, y: 392 }, rect)).toBe("bottom");
    expect(classifyDropRegion({ x: 115, y: 300 }, rect, false)).toBe("center");
  });

  it("notifies hover transitions, skips hidden/occluded zones, and dispatches drops", () => {
    const zone = fakeElement();
    const dialog = fakeElement({ modal: true });
    let top = zone;
    const registry = createDropZoneRegistry({ elementAt: () => top });
    const hoversA: Array<DropRegion | null> = [];
    const dropsA = vi.fn(() => true);

    const unregisterA = registry.register({
      id: "pane-a",
      getRect: () => ({ left: 0, top: 0, width: 200, height: 200 }),
      isVisible: () => true,
      element: () => zone,
      onHover: (region) => hoversA.push(region),
      onDrop: dropsA,
    });

    expect(registry.hoverCssPoint({ x: 100, y: 100 }, ["/repo/a.ts"])).toEqual({
      id: "pane-a",
      region: "center",
    });
    expect(registry.hoverCssPoint({ x: 195, y: 100 }, ["/repo/a.ts"])).toEqual({
      id: "pane-a",
      region: "right",
    });
    expect(registry.hoverCssPoint({ x: 500, y: 500 }, ["/repo/a.ts"])).toBeNull();
    expect(hoversA).toEqual(["center", "right", null]);

    top = dialog;
    expect(registry.blockedAt({ x: 100, y: 100 })).toBe(true);
    expect(registry.hoverCssPoint({ x: 100, y: 100 }, ["/repo/a.ts"])).toBeNull();
    top = zone;
    expect(registry.blockedAt({ x: 100, y: 100 })).toBe(false);

    expect(registry.dropAtCssPoint({ x: 195, y: 100 }, ["/repo/a.ts"])).toBe(true);
    expect(dropsA).toHaveBeenCalledWith(["/repo/a.ts"], "right", true);

    unregisterA();
    expect(registry.dropAtCssPoint({ x: 100, y: 100 }, ["/repo/a.ts"])).toBe(false);
  });

  it("tracks in-app explorer file drag payloads and clears them on dragend", () => {
    const registry = createDropZoneRegistry();
    expect(registry.currentInAppDrag()).toBeNull();
    registry.beginInAppDrag(["/repo/src/lib.rs"], true);
    expect(registry.currentInAppDrag()).toEqual({ paths: ["/repo/src/lib.rs"], filesOnly: true, origin: "files" });
    registry.endInAppDrag();
    expect(registry.currentInAppDrag()).toBeNull();
  });

  it("gives a point to the innermost zone, and none to a part the zone excludes", () => {
    const strip = fakeElement();
    const tab = fakeElement({ inside: [strip] });
    const tree = fakeElement({ inside: [strip], tree: true });
    let top = tab;
    const registry = createDropZoneRegistry({ elementAt: () => top });
    const zone = (id: string, element: Element, excludes?: string) =>
      registry.register({ id, excludes, element: () => element, getRect: () => WHOLE, isVisible: () => true, canSplitEdges: () => false, onDrop: () => true });
    zone("tab", tab);
    zone("strip", strip, '[role="tree"]');
    expect(registry.hoverCssPoint({ x: 9, y: 9 }, ["/a"])?.id).toBe("tab");
    top = strip;
    expect(registry.hoverCssPoint({ x: 9, y: 9 }, ["/a"])?.id).toBe("strip");
    top = tree;
    expect(registry.hoverCssPoint({ x: 9, y: 9 }, ["/a"])).toBeNull();
  });

  it("tells the zone again when it learns that what is held is a file", () => {
    const registry = createDropZoneRegistry();
    const heard: boolean[] = [];
    registry.register({ id: "p", getRect: () => WHOLE, isVisible: () => true, onHover: (_r, _p, filesOnly) => heard.push(filesOnly), onDrop: () => true });
    registry.hoverCssPoint({ x: 100, y: 100 }, ["/a"], false);
    registry.hoverCssPoint({ x: 100, y: 100 }, ["/a"], false);
    registry.hoverCssPoint({ x: 100, y: 100 }, ["/a"], true);
    expect(heard).toEqual([false, true]);
  });

  it("publishes a page drag only once its dragstart is over", () => {
    vi.useFakeTimers();
    try {
      const registry = createDropZoneRegistry();
      const seen: unknown[] = [];
      registry.drag.subscribe((value) => seen.push(value));
      registry.beginInAppDrag(["/a"], true, "dock");
      expect(seen).toEqual([null]);
      vi.runAllTimers();
      expect(seen.at(-1)).toEqual({ paths: ["/a"], filesOnly: true, origin: "dock" });
      // The window reports the page's own drag as well; it must not replace it.
      registry.setNativeDrag(["/b"]);
      registry.setNativeDrag(null);
      expect(seen).toHaveLength(2);
      registry.endInAppDrag();
      expect(seen.at(-1)).toBeNull();
      registry.beginInAppDrag(["/a"]);
      registry.endInAppDrag();
      vi.runAllTimers();
      expect(seen.at(-1)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("routePageFileDrags", () => {
  function setup() {
    const win = new EventTarget();
    const registry = createDropZoneRegistry();
    const onDrop = vi.fn(() => true);
    const onHover = vi.fn();
    registry.register({ id: "pane", getRect: () => WHOLE, isVisible: () => true, onHover, onDrop });
    const stop = routePageFileDrags(win as unknown as Window, registry);
    const send = (type: string, x = 100, data: Record<string, string> = {}, prevented = false) => {
      const event = new Event(type, { cancelable: true });
      const dataTransfer = { types: Object.keys(data), getData: (key: string) => data[key] ?? "", dropEffect: "none" };
      Object.assign(event, { clientX: x, clientY: 100, dataTransfer });
      if (prevented) event.preventDefault();
      win.dispatchEvent(event);
      return { taken: event.defaultPrevented, effect: dataTransfer.dropEffect };
    };
    return { registry, onDrop, onHover, send, stop };
  }

  it("offers and hands a zone the files a tree is dragging", () => {
    const { registry, onDrop, onHover, send } = setup();
    registry.beginInAppDrag(["/repo/a", "/repo/b"], false);
    expect(send("dragover")).toEqual({ taken: true, effect: "copy" });
    expect(send("dragover", 900).taken).toBe(false);
    expect(onHover).toHaveBeenLastCalledWith(null, [], false);
    expect(send("drop").taken).toBe(true);
    expect(onDrop).toHaveBeenCalledWith(["/repo/a", "/repo/b"], "center", false);
    expect(registry.currentInAppDrag()).toBeNull();
  });

  it("leaves other drags, and drags another surface has taken, alone", () => {
    const { registry, onDrop, onHover, send } = setup();
    expect(send("dragover", 100, { "text/plain": "x" }).taken).toBe(false);
    registry.beginInAppDrag(["/repo/a"]);
    send("dragover");
    send("dragover", 100, {}, true);
    expect(onHover).toHaveBeenLastCalledWith(null, [], false);
    send("drop", 100, {}, true);
    expect(onDrop).not.toHaveBeenCalled();
  });

  it("leaves what the window highlighted for another app's files, which Linux also reports to the page", () => {
    const { registry, onHover, send } = setup();
    registry.setNativeDrag(["/tmp/a"]);
    registry.hoverCssPoint({ x: 100, y: 100 }, ["/tmp/a"], true);
    onHover.mockClear();
    send("dragover", 100, { "text/uri-list": "" });
    send("dragleave");
    registry.endInAppDrag();
    expect(onHover).not.toHaveBeenCalled();
    expect(get(registry.drag)?.origin).toBe("native");
  });

  it("takes a path whose source recorded no drag, and stops when told", () => {
    const { onDrop, send, stop } = setup();
    send("drop", 100, { "application/x-waylode-filepath": "/repo/a" });
    expect(onDrop).toHaveBeenCalledWith(["/repo/a"], "center", true);
    stop();
    send("drop", 100, { "application/x-waylode-filepath": "/repo/a" });
    expect(onDrop).toHaveBeenCalledTimes(1);
  });
});
