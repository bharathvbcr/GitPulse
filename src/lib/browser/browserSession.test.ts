import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Listener = (event: { payload: unknown }) => void;
let pageListener: Listener | null = null;
const listen = vi.fn(async (channel: string, listener: Listener) => {
  if (channel === "browser-pane") pageListener = listener;
  return () => {};
});
vi.mock("@tauri-apps/api/event", () => ({ listen: (...args: [string, Listener]) => listen(...args) }));

const invoke = vi.fn(async () => undefined);
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...(args as [])) }));

const {
  DEFAULT_ADDRESS,
  browserIpc,
  computeElementCropBox,
  createSnapshotDriftRefresher,
  formatPickedElementReference,
  hasPickSnapshotDrifted,
  isLoopbackUrl,
  isOccluded,
  lastAddress,
  normalizeAddress,
  onPageEvents,
  overlapsRect,
  paneShown,
  parsePageEvent,
  rememberAddress,
  sameBounds,
  samplePoints,
  toWindowPoints,
  unreachableMessage,
} = await import("./browserSession");

describe("page events from the backend", () => {
  it("reads every kind the backend sends", () => {
    expect(parsePageEvent({ id: "t1", kind: "loading", url: "http://localhost:3000/" })).toEqual({ id: "t1", kind: "loading", url: "http://localhost:3000/" });
    expect(parsePageEvent({ id: "t1", kind: "loaded", url: "http://localhost:3000/a" })).toEqual({ id: "t1", kind: "loaded", url: "http://localhost:3000/a" });
    expect(parsePageEvent({ id: "t1", kind: "title", title: "Home" })).toEqual({ id: "t1", kind: "title", title: "Home" });
    expect(parsePageEvent({ id: "t1", kind: "refused", url: "https://example.com/" })).toEqual({ id: "t1", kind: "refused", url: "https://example.com/" });
    expect(parsePageEvent({ id: "t1", kind: "subresource_blocked", host: "example.com:443" })).toEqual({ id: "t1", kind: "subresource_blocked", host: "example.com:443" });
    expect(parsePageEvent({ id: "t1", kind: "unreachable", url: "http://localhost:5173/" })).toEqual({ id: "t1", kind: "unreachable", url: "http://localhost:5173/" });
  });

  it("lets a load wait until the page-event listener is registered", async () => {
    vi.resetModules();
    let release: () => void = () => {};
    listen.mockImplementationOnce(
      () => new Promise<() => void>((resolve) => {
        release = () => resolve(() => {});
      }),
    );
    const fresh = await import("./browserSession");
    fresh.onPageEvents("late", () => {});
    let ready = false;
    const waiting = fresh.pageEventsReady().then(() => {
      ready = true;
    });
    for (let turn = 0; turn < 5; turn++) await Promise.resolve();
    expect(ready).toBe(false);
    release();
    await waiting;
    expect(ready).toBe(true);
  });

  it("ignores an unreachable event with no url", () => {
    expect(parsePageEvent({ id: "t1", kind: "unreachable" })).toBeNull();
    expect(parsePageEvent({ id: "t1", kind: "subresource_blocked" })).toBeNull();
    expect(parsePageEvent({ id: "t1", kind: "subresource_blocked", host: "   " })).toBeNull();
  });

  it("says where nothing answered, by host and port, and what to do", () => {
    expect(unreachableMessage("http://localhost:5173/app")).toBe("Nothing is answering at localhost:5173. Start the server, then reload.");
    expect(unreachableMessage("http://[::1]:4000/")).toBe("Nothing is answering at [::1]:4000. Start the server, then reload.");
    expect(unreachableMessage("not a url")).toBe("Nothing is answering at not a url. Start the server, then reload.");
    expect(unreachableMessage("x".repeat(5_000)).length).toBeLessThan(300);
  });

  it.each([
    ["nothing", undefined],
    ["a string", "loaded"],
    ["no id", { kind: "loaded", url: "x" }],
    ["an empty id", { id: "", kind: "loaded", url: "x" }],
    ["an unknown kind", { id: "t1", kind: "crashed", url: "x" }],
    ["a load with no url", { id: "t1", kind: "loaded" }],
    ["a title that is not text", { id: "t1", kind: "title", title: 7 }],
  ])("ignores %s", (_label, payload) => {
    expect(parsePageEvent(payload)).toBeNull();
  });

  it("caps page text, which the page controls", () => {
    const parsed = parsePageEvent({ id: "t1", kind: "title", title: "x".repeat(10_000) });
    expect(parsed?.kind === "title" && parsed.title.length).toBe(2048);
  });

  it("hands each session only its own events, through one listener", async () => {
    const seenA: unknown[] = [];
    const seenB: unknown[] = [];
    const stopA = onPageEvents("a", (e) => seenA.push(e));
    onPageEvents("b", (e) => seenB.push(e));
    await Promise.resolve();
    expect(listen).toHaveBeenCalledTimes(1);
    pageListener?.({ payload: { id: "a", kind: "title", title: "A" } });
    pageListener?.({ payload: { id: "b", kind: "title", title: "B" } });
    pageListener?.({ payload: { id: "c", kind: "title", title: "nobody" } });
    pageListener?.({ payload: { id: "a", kind: "bogus" } });
    expect(seenA).toEqual([{ id: "a", kind: "title", title: "A" }]);
    expect(seenB).toEqual([{ id: "b", kind: "title", title: "B" }]);
    stopA();
    pageListener?.({ payload: { id: "a", kind: "title", title: "after" } });
    expect(seenA).toHaveLength(1);
  });
});

describe("the commands", () => {
  it("names each command and its arguments as the backend registers them", async () => {
    const bounds = { x: 1, y: 2, width: 3, height: 4 };
    const repoPath = "/tmp/worktree";
    await browserIpc.open("t1", "http://localhost:3000/", bounds, repoPath);
    await browserIpc.setBounds("t1", bounds);
    await browserIpc.setVisible("t1", false);
    await browserIpc.navigate("t1", "http://localhost:3000/b", repoPath);
    await browserIpc.go("t1", "back", repoPath);
    await browserIpc.close("t1");
    await browserIpc.snapshot("t1", repoPath);
    await browserIpc.snapshotPreview("t1", repoPath);
    await browserIpc.inspectPoint("t1", 120, 80, 640, 480, repoPath);
    await browserIpc.inspectPoint("t1", 120, 80, 640, 480, repoPath, { stackIndex: 2, ancestorDepth: 1 });
    await browserIpc.inspectPoint("t1", 120, 80, 640, 480, repoPath, { stackIndex: 0 });
    await browserIpc.inspectPoint("t1", 0, 0, 640, 480, repoPath, {
      selector: "button#save",
      query: "@button Save",
      frameUrl: "http://localhost:5173/frame",
      shadowHost: "my-widget",
    });
    expect(invoke.mock.calls).toEqual([
      ["cmd_browser_open", { id: "t1", url: "http://localhost:3000/", bounds, repoPath }],
      ["cmd_browser_set_bounds", { id: "t1", bounds }],
      ["cmd_browser_set_visible", { id: "t1", visible: false }],
      ["cmd_browser_navigate", { id: "t1", url: "http://localhost:3000/b", repoPath }],
      ["cmd_browser_go", { id: "t1", to: "back", repoPath }],
      ["cmd_browser_close", { id: "t1" }],
      ["cmd_browser_snapshot", { id: "t1", repoPath }],
      ["cmd_browser_snapshot_preview", { id: "t1", repoPath }],
      ["cmd_browser_inspect_point", { id: "t1", x: 120, y: 80, viewportWidth: 640, viewportHeight: 480, repoPath }],
      [
        "cmd_browser_inspect_point",
        { id: "t1", x: 120, y: 80, viewportWidth: 640, viewportHeight: 480, repoPath, stackIndex: 2, ancestorDepth: 1 },
      ],
      [
        "cmd_browser_inspect_point",
        { id: "t1", x: 120, y: 80, viewportWidth: 640, viewportHeight: 480, repoPath, stackIndex: 0 },
      ],
      [
        "cmd_browser_inspect_point",
        {
          id: "t1",
          x: 0,
          y: 0,
          viewportWidth: 640,
          viewportHeight: 480,
          repoPath,
          selector: "button#save",
          query: "@button Save",
          frameUrl: "http://localhost:5173/frame",
          shadowHost: "my-widget",
        },
      ],
    ]);
  });
});

describe("the address bar", () => {
  it.each([
    ["3000", "http://localhost:3000"],
    ["5173/app?x=1", "http://localhost:5173/app?x=1"],
    ["localhost:5173", "http://localhost:5173"],
    ["LOCALHOST", "http://LOCALHOST"],
    ["127.0.0.1:8080/x", "http://127.0.0.1:8080/x"],
    ["[::1]:4000", "http://[::1]:4000"],
    ["  http://localhost:3000/  ", "http://localhost:3000/"],
    // Not shortened forms: passed on for the backend to refuse.
    ["example.com", "example.com"],
    ["https://example.com/", "https://example.com/"],
    ["localhost.evil.com", "localhost.evil.com"],
    ["123456", "123456"],
    ["", ""],
  ])("reads %j as %j", (typed, url) => {
    expect(normalizeAddress(typed)).toBe(url);
  });

  it("allows only http(s) loopback URLs in isLoopbackUrl", () => {
    for (const ok of [
      "http://localhost:3000/",
      "https://localhost:8443/app",
      "http://LOCALHOST:5173/path?a=1",
      "http://127.0.0.1:8080/",
      "https://127.42.0.1/status",
      "http://127.1.2.3/path",
      "http://[::1]:4000/",
      "https://[::1]/",
    ]) {
      expect(isLoopbackUrl(ok), ok).toBe(true);
    }
    for (const bad of [
      "https://example.com/",
      "http://localhost.example.com/",
      "http://evil.localhost/",
      "http://localhost@example.com/",
      "http://0.0.0.0:3000/",
      "http://10.0.0.1:8080/",
      "file:///etc/passwd",
      "javascript:alert(1)",
      "ws://localhost:5173/",
      "http://[::ffff:7f00:1]/",
      "about:blank",
      "not a url",
      "",
    ]) {
      expect(isLoopbackUrl(bad), bad).toBe(false);
    }
  });

  describe("the last address", () => {
    const store = new Map<string, string>();
    beforeEach(() => {
      store.clear();
      vi.stubGlobal("localStorage", {
        getItem: (k: string) => store.get(k) ?? null,
        setItem: (k: string, v: string) => void store.set(k, v),
      });
    });
    afterEach(() => vi.unstubAllGlobals());

    it("is remembered and offered next time", () => {
      expect(lastAddress()).toBe(DEFAULT_ADDRESS);
      rememberAddress("http://localhost:5173/");
      expect(lastAddress()).toBe("http://localhost:5173/");
    });

    it("never stores or offers an oversized one", () => {
      rememberAddress(`http://localhost/${"x".repeat(5000)}`);
      expect(lastAddress()).toBe(DEFAULT_ADDRESS);
      store.set("gitpulse.browser.lastAddress", "y".repeat(5000));
      expect(lastAddress()).toBe(DEFAULT_ADDRESS);
    });

    it("works without storage", () => {
      vi.stubGlobal("localStorage", {
        getItem: () => {
          throw new Error("denied");
        },
        setItem: () => {
          throw new Error("denied");
        },
      });
      expect(lastAddress()).toBe(DEFAULT_ADDRESS);
      expect(() => rememberAddress("http://localhost:1/")).not.toThrow();
    });
  });
});

describe("placement", () => {
  it("scales CSS pixels to window points by the page zoom in effect", () => {
    const rect = { left: 10, top: 20, width: 300, height: 200 };
    expect(toWindowPoints(rect, 1)).toEqual({ x: 10, y: 20, width: 300, height: 200 });
    expect(toWindowPoints(rect, 1.25)).toEqual({ x: 12.5, y: 25, width: 375, height: 250 });
    // A zoom that is not a real, positive number is treated as none.
    for (const zoom of [0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(toWindowPoints(rect, zoom)).toEqual({ x: 10, y: 20, width: 300, height: 200 });
    }
    expect(toWindowPoints({ left: 0, top: 0, width: -5, height: -5 }, 1)).toEqual({ x: 0, y: 0, width: 0, height: 0 });
  });

  it("treats sub-point jitter as no move", () => {
    const a = { x: 10, y: 10, width: 100, height: 100 };
    expect(sameBounds(a, { ...a, x: 10.4 })).toBe(true);
    expect(sameBounds(a, { ...a, width: 100.6 })).toBe(false);
    expect(sameBounds(null, null)).toBe(true);
    expect(sameBounds(a, null)).toBe(false);
  });

  it("samples a grid at most 64px apart, inset from the border, at most 10 a side", () => {
    const small = samplePoints({ left: 0, top: 0, width: 100, height: 60 });
    expect(small).toContainEqual({ x: 3, y: 3 });
    expect(small).toContainEqual({ x: 97, y: 57 });
    expect(small).toContainEqual({ x: 50, y: 3 });
    const page = { left: 10, top: 20, width: 600, height: 400 };
    const grid = samplePoints(page);
    const xs = [...new Set(grid.map((p) => p.x))].sort((a, b) => a - b);
    const ys = [...new Set(grid.map((p) => p.y))].sort((a, b) => a - b);
    // At most 64px apart, or a ninth of the sampled span on a larger page.
    expect(xs.every((x, i) => i === 0 || x - xs[i - 1] <= Math.max(64, 594 / 9) + 1e-9)).toBe(true);
    expect(ys.every((y, i) => i === 0 || y - ys[i - 1] <= 64)).toBe(true);
    expect(xs[0]).toBe(13);
    expect(xs.at(-1)).toBe(607);
    // A 200px menu tucked 8px inside the top-right corner falls on the grid.
    const menu = { left: 10 + 600 - 208, top: 20 + 8, width: 200, height: 220 };
    expect(grid.some((p) => p.x >= menu.left && p.x <= menu.left + menu.width && p.y >= menu.top && p.y <= menu.top + menu.height)).toBe(true);
    // A huge page is sampled more coarsely, never with more than 100 points.
    expect(samplePoints({ left: 0, top: 0, width: 5000, height: 3000 })).toHaveLength(100);
    expect(samplePoints({ left: 0, top: 0, width: 4, height: 100 })).toEqual([]);
  });

  it("counts any overlap by a real box, and ignores a sliver", () => {
    const pane = { left: 0, top: 0, width: 100, height: 100 };
    expect(overlapsRect(pane, { left: 90, top: 90, width: 20, height: 20 })).toBe(true);
    expect(overlapsRect(pane, { left: 100, top: 0, width: 20, height: 20 })).toBe(false);
    expect(overlapsRect(pane, { left: -30, top: 10, width: 20, height: 20 })).toBe(false);
    expect(overlapsRect(pane, { left: 50, top: 50, width: 1, height: 1 })).toBe(false);
    expect(overlapsRect(pane, { left: 50, top: 50, width: 0, height: 40 })).toBe(false);
  });

  describe("occlusion", () => {
    const host = { contains: (el: unknown) => el === child } as unknown as Element;
    const child = {} as Element;
    const overlay = {} as Element;
    const points = [{ x: 1, y: 1 }, { x: 2, y: 2 }];

    it("is clear when the area or what is inside it is on top everywhere", () => {
      expect(isOccluded(host, points, () => host)).toBe(false);
      expect(isOccluded(host, points, (x) => (x === 1 ? child : host))).toBe(false);
      // Off screen: nothing to be drawn over.
      expect(isOccluded(host, points, () => null)).toBe(false);
    });

    it("is covered when anything else is on top at any point", () => {
      expect(isOccluded(host, points, (x) => (x === 2 ? overlay : host))).toBe(true);
    });
  });

  it("shows the view only when opened, on screen, uncovered, not picking, and of real size", () => {
    const bounds = { x: 0, y: 0, width: 10, height: 10 };
    const base = { opened: true, onscreen: true, occluded: false, bounds };
    expect(paneShown(base)).toBe(true);
    expect(paneShown({ ...base, picking: false })).toBe(true);
    expect(paneShown({ ...base, picking: true })).toBe(false);
    expect(paneShown({ ...base, opened: false })).toBe(false);
    expect(paneShown({ ...base, onscreen: false })).toBe(false);
    expect(paneShown({ ...base, occluded: true })).toBe(false);
    expect(paneShown({ ...base, bounds: null })).toBe(false);
    expect(paneShown({ ...base, bounds: { ...bounds, width: 0.5 } })).toBe(false);
  });
});

describe("element picker formatting and cropping", () => {
  it("formats picked element context cleanly for coding agents and strips control characters", () => {
    expect(
      formatPickedElementReference("/tmp/captures/crop-1.png", {
        selector: "button#deploy.cta.primary",
        tag: "button",
        id: "deploy",
        classes: ["cta", "primary"],
        text: "Deploy\n  now\t\"prod\"",
        url: "http://localhost:5173/dashboard",
        rect: { x: 10, y: 20, width: 100, height: 36 },
        viewport_width: 800,
        viewport_height: 600,
      }),
    ).toBe('@/tmp/captures/crop-1.png [untrusted-browser-element-context: http://localhost:5173/dashboard <button#deploy.cta.primary> "Deploy now \'prod\'"] ');

    expect(
      formatPickedElementReference("/tmp/with space/crop.png", {
        selector: "svg.icon",
        tag: "svg",
        id: "",
        classes: ["icon"],
        text: "   ",
        url: "http://localhost:3000/",
        rect: { x: 0, y: 0, width: 16, height: 16 },
        viewport_width: 400,
        viewport_height: 300,
      }),
    ).toBe('@"/tmp/with space/crop.png" [untrusted-browser-element-context: http://localhost:3000/ <svg.icon>] ');

    const hostile = formatPickedElementReference("/tmp/crop.png", {
      selector: "div.card\x9b31m",
      tag: "div",
      id: "",
      classes: ["card"],
      text: "Hello \x9d0;pwn\x07 [breakout]",
      url: "http://localhost:5173/\x9bapp",
      rect: { x: 0, y: 0, width: 50, height: 20 },
      viewport_width: 800,
      viewport_height: 600,
    });
    expect(hostile).not.toMatch(/[\x00-\x1f\x7f-\x9f]/);
    expect(hostile).toBe('@/tmp/crop.png [untrusted-browser-element-context: http://localhost:5173/ app <div.card 31m> "Hello 0;pwn breakout"] ');
  });

  it("scales viewport element rects to Retina image pixels with clamped padding", () => {
    const box = computeElementCropBox(
      { x: 350, y: 280, width: 100, height: 40 },
      800,
      600,
      1600,
      1200,
      8,
    );
    expect(box).toEqual({ sx: 684, sy: 544, sw: 232, sh: 112 });

    const edgeBox = computeElementCropBox(
      { x: 2, y: 2, width: 50, height: 30 },
      400,
      300,
      400,
      300,
      10,
    );
    expect(edgeBox).toEqual({ sx: 0, sy: 0, sw: 62, sh: 42 });

    expect(computeElementCropBox({ x: 0, y: 0, width: 0, height: 20 }, 400, 300, 800, 600)).toBeNull();
  });
});

describe("termination event and local server discovery", () => {
  it("parses web content process termination events", () => {
    expect(parsePageEvent({ id: "t1", kind: "terminated" })).toEqual({
      id: "t1",
      kind: "terminated",
    });
  });

  it("invokes cmd_browser_discover_local_servers with optional repoPath", async () => {
    invoke.mockClear();
    await browserIpc.discoverLocalServers("/tmp/repo");
    await browserIpc.discoverLocalServers();
    expect(invoke.mock.calls).toEqual([
      ["cmd_browser_discover_local_servers", { repoPath: "/tmp/repo" }],
      ["cmd_browser_discover_local_servers", { repoPath: null }],
    ]);
  });

  it("invokes staged live-preview edit commands with expected payloads", async () => {
    invoke.mockClear();
    const edits = [
      {
        id: "e1",
        selector: "button#deploy",
        kind: "text" as const,
        value: "Ship now",
        original_value: "Deploy now",
      },
      {
        id: "e2",
        selector: "button#deploy",
        kind: "style" as const,
        property: "padding-left",
        value: "16px",
        original_value: "12px",
      },
    ];
    const manifest = {
      version: 1,
      page_url: "http://localhost:5173/dashboard",
      targets: [
        {
          selector: "button#deploy",
          short_selector: "button#deploy",
          tag: "button",
        },
      ],
      edits,
      snapshot_path: "/tmp/repo/.gitpulse/browser-edits/snap.png",
      note: "Tighten CTA copy",
    };

    await browserIpc.applyEditBatch("t1", edits, "/tmp/repo");
    await browserIpc.resetEdits("t1", "/tmp/repo");
    await browserIpc.saveEditManifest("/tmp/repo", "t1", manifest);

    expect(invoke.mock.calls).toEqual([
      ["cmd_browser_apply_edit_batch", { id: "t1", edits, repoPath: "/tmp/repo" }],
      ["cmd_browser_reset_edits", { id: "t1", repoPath: "/tmp/repo" }],
      ["cmd_browser_save_edit_manifest", { repoPath: "/tmp/repo", id: "t1", manifest }],
    ]);
  });
});

describe("snapshot drift detection and debounced auto-refresh", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("detects drift from dom_revision, scroll offset, and viewport dimensions", () => {
    const baseline = {
      domRevision: 5,
      scrollX: 0,
      scrollY: 100,
      viewportWidth: 1280,
      viewportHeight: 800,
    };
    const samePick = {
      dom_revision: 5,
      scroll_x: 0.4,
      scroll_y: 100.3,
      viewport_width: 1280,
      viewport_height: 800,
    };
    expect(hasPickSnapshotDrifted(null, samePick)).toBe(false);
    expect(hasPickSnapshotDrifted(baseline, samePick)).toBe(false);
    expect(hasPickSnapshotDrifted(baseline, { ...samePick, dom_revision: 6 })).toBe(true);
    expect(hasPickSnapshotDrifted(baseline, { ...samePick, scroll_x: 12 })).toBe(true);
    expect(hasPickSnapshotDrifted(baseline, { ...samePick, scroll_y: 145 })).toBe(true);
    expect(hasPickSnapshotDrifted(baseline, { ...samePick, viewport_width: 1024 })).toBe(true);
    expect(hasPickSnapshotDrifted(baseline, { ...samePick, viewport_height: 700 })).toBe(true);
    // Missing or zero dom_revision does not spuriously trigger drift on its own.
    expect(hasPickSnapshotDrifted({ domRevision: 0 }, { ...samePick, dom_revision: 4 })).toBe(false);
    expect(hasPickSnapshotDrifted({ domRevision: 5 }, { ...samePick, dom_revision: 0 })).toBe(false);
  });

  it("debounces drift refreshes by 250ms, enforces an in-flight lock, and respects 1s cooldown", async () => {
    vi.useFakeTimers();
    let nowMs = 10_000;
    const pendingChanges: boolean[] = [];
    let resolveRefresh = null as (() => void) | null;
    const onRefresh = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          resolveRefresh = resolve;
        }),
    );

    const refresher = createSnapshotDriftRefresher({
      debounceMs: 250,
      cooldownMs: 1000,
      now: () => nowMs,
      onRefresh,
      onPendingChange: (pending) => pendingChanges.push(pending),
    });

    // Rapid drift signals coalesce into one 250ms debounced refresh.
    refresher.notifyDrift();
    expect(refresher.isPending()).toBe(true);
    vi.advanceTimersByTime(150);
    nowMs += 150;
    refresher.notifyDrift();
    vi.advanceTimersByTime(249);
    nowMs += 249;
    expect(onRefresh).not.toHaveBeenCalled();

    vi.advanceTimersByTime(1);
    nowMs += 1;
    expect(onRefresh).toHaveBeenCalledTimes(1);
    expect(refresher.isPending()).toBe(false);

    // Drift while a refresh is in flight is ignored by the in-flight lock.
    refresher.notifyDrift();
    expect(refresher.isPending()).toBe(false);
    vi.advanceTimersByTime(500);
    nowMs += 500;
    expect(onRefresh).toHaveBeenCalledTimes(1);

    // Finish the first auto-refresh; the next auto-refresh must wait for the 1s cooldown.
    resolveRefresh?.();
    await Promise.resolve();
    await Promise.resolve();

    refresher.notifyDrift();
    expect(refresher.isPending()).toBe(true);
    vi.advanceTimersByTime(999);
    nowMs += 999;
    expect(onRefresh).toHaveBeenCalledTimes(1);

    vi.advanceTimersByTime(1);
    nowMs += 1;
    expect(onRefresh).toHaveBeenCalledTimes(2);

    resolveRefresh?.();
    await Promise.resolve();
    await Promise.resolve();

    // Manual refresh cancels pending auto-refresh and runs immediately.
    refresher.notifyDrift();
    expect(refresher.isPending()).toBe(true);
    const manualPromise = refresher.runManual();
    expect(refresher.isPending()).toBe(false);
    expect(onRefresh).toHaveBeenCalledTimes(3);
    resolveRefresh?.();
    await manualPromise;

    // Dispose cancels pending timers without firing refresh.
    refresher.notifyDrift();
    refresher.dispose();
    expect(refresher.isPending()).toBe(false);
    vi.advanceTimersByTime(2000);
    expect(onRefresh).toHaveBeenCalledTimes(3);
    expect(pendingChanges[0]).toBe(true);
  });
});
