import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const tauriWindow = vi.hoisted(() => ({
  created: [] as Array<{ label: string; options: Record<string, unknown> }>,
  outcome: { kind: "created" } as { kind: "created" } | { kind: "error"; error: unknown },
}));

const mountHooks = vi.hoisted(() => [] as Array<() => void>);

const repoStoreMock = vi.hoisted(() => {
  type State = { currentPath: string | null; openTabs: Array<{ path: string; name: string }> };
  let state: State = { currentPath: null, openTabs: [] };
  const listeners = new Set<(value: State) => void>();
  const openRepo = vi.fn(async (repoPath: string) => {
    state = { ...state, currentPath: repoPath };
    for (const listener of listeners) listener(state);
  });
  return {
    openRepo,
    setState(next: State) {
      state = next;
      for (const listener of listeners) listener(state);
    },
    store: {
      subscribe(run: (value: State) => void) {
        run(state);
        listeners.add(run);
        return () => listeners.delete(run);
      },
      openRepo,
    },
  };
});

vi.mock("svelte", async (importOriginal) => {
  const actual = await importOriginal<typeof import("svelte")>();
  return {
    ...actual,
    onMount: (fn: () => void) => {
      mountHooks.push(fn);
    },
  };
});

vi.mock("../stores/repoStore", () => ({
  repoStore: repoStoreMock.store,
}));

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    private readonly handlers = new Map<string, (payload?: unknown) => void>();
    constructor(label: string, options: Record<string, unknown>) {
      tauriWindow.created.push({ label, options });
      // The real window reports its outcome after the listeners are attached.
      queueMicrotask(() => {
        const outcome = tauriWindow.outcome;
        if (outcome.kind === "created") this.handlers.get("tauri://created")?.();
        else this.handlers.get("tauri://error")?.(outcome.error);
      });
    }
    once(event: string, handler: (payload?: unknown) => void): Promise<() => void> {
      this.handlers.set(event, handler);
      return Promise.resolve(() => {});
    }
  },
}));

import PopoutShell from "../components/PopoutShell.svelte";
import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Tauri's own WebviewWindow", () => {
  beforeEach(() => {
    tauriWindow.created.length = 0;
    tauriWindow.outcome = { kind: "created" };
  });

  it("opens a sized, titled window at the popout URL once Tauri reports it created", async () => {
    const result = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(tauriWindow.created).toEqual([
      {
        label: result.label,
        options: { url: result.url, title: "Waylode Diff — app", width: 1180, height: 820 },
      },
    ]);
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({ kind: "diff", repoPath: "/work/app" });

    const terminal = await openPopoutWindow("terminal", null, { tauri: true, baseHref: "http://localhost:1420/" });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).not.toBe(result.label);
    expect(tauriWindow.created[1].options).toMatchObject({ title: "Waylode Terminal", width: 960, height: 620 });
  });

  it("reports the window as not opened, with Tauri's reason, when creation fails", async () => {
    tauriWindow.outcome = { kind: "error", error: new Error("a window with that label already exists") };
    const failed = await openPopoutWindow("terminal", "/work/app", { tauri: true, baseHref: "http://localhost/" });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    tauriWindow.outcome = { kind: "error", error: "denied by capability" };
    const refused = await openPopoutWindow("diff", null, { tauri: true, baseHref: "http://localhost/" });
    expect(refused).toMatchObject({ opened: false, mode: "tauri", reason: "denied by capability" });
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
  });
});

describe("PopoutShell.svelte boot and lifecycle", () => {
  const originalWindow = globalThis.window;

  function setSearch(search: string) {
    Object.defineProperty(globalThis, "window", {
      value: { location: { search } },
      configurable: true,
      writable: true,
    });
  }

  beforeEach(() => {
    mountHooks.length = 0;
    repoStoreMock.openRepo.mockClear();
    repoStoreMock.setState({ currentPath: null, openTabs: [] });
  });

  afterEach(() => {
    if (originalWindow === undefined) {
      // @ts-expect-error restoring Node global without window
      delete globalThis.window;
    } else {
      Object.defineProperty(globalThis, "window", {
        value: originalWindow,
        configurable: true,
        writable: true,
      });
    }
  });

  it("parses ?popout=diff&repo=..., renders Detached Diff view, and calls repoStore.openRepo on mount", () => {
    setSearch("?popout=diff&repo=%2Fwork%2Frepo-alpha");
    const { body } = render(PopoutShell);

    expect(body).toContain('data-testid="popout-header"');
    expect(body).toContain("Detached Diff");
    expect(body).toContain("/work/repo-alpha");
    expect(body).toContain('aria-label="Loading Detached Diff"');

    expect(mountHooks).toHaveLength(1);
    mountHooks[0]();
    expect(repoStoreMock.openRepo).toHaveBeenCalledTimes(1);
    expect(repoStoreMock.openRepo).toHaveBeenCalledWith("/work/repo-alpha");
  });

  it("parses ?popout=terminal&repo=..., renders Detached Terminal view, and initializes repoStore", () => {
    repoStoreMock.setState({
      currentPath: "/work/other",
      openTabs: [{ path: "/work/repo-term", name: "repo-term" }],
    });
    setSearch("?popout=terminal&repo=%2Fwork%2Frepo-term");
    const { body } = render(PopoutShell);

    expect(body).toContain('data-testid="popout-header"');
    expect(body).toContain("Detached Terminal");
    expect(body).toContain("/work/repo-term");
    expect(body).toContain('aria-label="Loading Detached Terminal"');

    expect(mountHooks).toHaveLength(1);
    mountHooks[0]();
    expect(repoStoreMock.openRepo).toHaveBeenCalledTimes(1);
    expect(repoStoreMock.openRepo).toHaveBeenCalledWith("/work/repo-term");
  });

  it("skips repoStore.openRepo when the target repo is already active", () => {
    repoStoreMock.setState({ currentPath: "/work/already-open", openTabs: [] });
    setSearch("?popout=diff&repo=%2Fwork%2Falready-open");
    const { body } = render(PopoutShell);
    expect(body).toContain("Detached Diff");

    expect(mountHooks).toHaveLength(1);
    mountHooks[0]();
    expect(repoStoreMock.openRepo).not.toHaveBeenCalled();
  });

  it("falls back to $repoStore.currentPath in the header when ?repo is absent", () => {
    repoStoreMock.setState({ currentPath: "/work/from-store", openTabs: [] });
    setSearch("?popout=terminal");
    const { body } = render(PopoutShell);

    expect(body).toContain("Detached Terminal");
    expect(body).toContain("/work/from-store");
    mountHooks[0]();
    expect(repoStoreMock.openRepo).not.toHaveBeenCalled();
  });

  it("renders nothing and skips repo initialization for invalid or missing popout queries", () => {
    setSearch("?popout=unknown&repo=%2Fwork%2Fignored");
    const invalid = render(PopoutShell);
    expect(invalid.body).not.toContain('data-testid="popout-header"');
    mountHooks[0]();
    expect(repoStoreMock.openRepo).not.toHaveBeenCalled();

    mountHooks.length = 0;
    setSearch("");
    const empty = render(PopoutShell);
    expect(empty.body).not.toContain('data-testid="popout-header"');
    mountHooks[0]();
    expect(repoStoreMock.openRepo).not.toHaveBeenCalled();
  });
});
