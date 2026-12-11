import { beforeEach, describe, expect, it, vi } from "vitest";

interface MockWindowRecord {
  label: string;
  options: Record<string, unknown>;
  unminimize: ReturnType<typeof vi.fn>;
  show: ReturnType<typeof vi.fn>;
  setFocus: ReturnType<typeof vi.fn>;
}

const tauriWindow = vi.hoisted(() => ({
  created: [] as Array<{ label: string; options: Record<string, unknown> }>,
  existing: new Map<string, MockWindowRecord>(),
  getByLabelCalls: [] as string[],
  outcome: { kind: "created" } as { kind: "created" } | { kind: "error"; error: unknown },
}));

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    static async getByLabel(label: string) {
      tauriWindow.getByLabelCalls.push(label);
      return tauriWindow.existing.get(label) ?? null;
    }

    private readonly handlers = new Map<string, (payload?: unknown) => void>();
    readonly unminimize = vi.fn().mockResolvedValue(undefined);
    readonly show = vi.fn().mockResolvedValue(undefined);
    readonly setFocus = vi.fn().mockResolvedValue(undefined);

    constructor(label: string, options: Record<string, unknown>) {
      tauriWindow.created.push({ label, options });
      // The real window reports its outcome after the listeners are attached.
      queueMicrotask(() => {
        const outcome = tauriWindow.outcome;
        if (outcome.kind === "created") {
          tauriWindow.existing.set(label, {
            label,
            options,
            unminimize: this.unminimize,
            show: this.show,
            setFocus: this.setFocus,
          });
          this.handlers.get("tauri://created")?.();
        } else {
          this.handlers.get("tauri://error")?.(outcome.error);
        }
      });
    }

    once(event: string, handler: (payload?: unknown) => void): Promise<() => void> {
      this.handlers.set(event, handler);
      return Promise.resolve(() => {});
    }
  },
}));

import {
  buildPopoutUrl,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowLabel,
  popoutWindowTitle,
} from "./popout";

describe("popout window through Tauri's own WebviewWindow", () => {
  beforeEach(() => {
    tauriWindow.created.length = 0;
    tauriWindow.existing.clear();
    tauriWindow.getByLabelCalls.length = 0;
    tauriWindow.outcome = { kind: "created" };
  });

  it("builds deterministic Tauri-safe labels normalized by trailing slashes, separators, and case", () => {
    const a = popoutWindowLabel("diff", "/work/App");
    const b = popoutWindowLabel("diff", "/work/app/");
    const c = popoutWindowLabel("diff", "\\work\\APP\\\\");
    expect(a).toBe(b);
    expect(b).toBe(c);
    expect(a).toMatch(/^waylode-popout-diff-[0-9a-f]{16}$/);

    expect(popoutWindowLabel("terminal", "/work/app")).not.toBe(a);
    expect(popoutWindowLabel("diff", "/work/other")).not.toBe(a);
    expect(popoutWindowLabel("diff", null)).toBe("waylode-popout-diff-default");
    expect(popoutWindowLabel("terminal", "   ")).toBe("waylode-popout-terminal-default");
    expect(popoutWindowLabel("diff", "/")).not.toBe("waylode-popout-diff-default");
  });

  it("opens a sized, titled window at the popout URL once Tauri reports it created", async () => {
    const result = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.label).toBe(popoutWindowLabel("diff", "/work/app"));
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
    expect(terminal.label).toBe("waylode-popout-terminal-default");
    expect(terminal.label).not.toBe(result.label);
    expect(tauriWindow.created[1].options).toMatchObject({ title: "Waylode Terminal", width: 960, height: 620 });
  });

  it("focuses an existing detached window via WebviewWindow.getByLabel instead of creating a duplicate", async () => {
    const first = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(first.opened).toBe(true);
    expect(tauriWindow.created).toHaveLength(1);

    const second = await openPopoutWindow("diff", "/work/app/", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(second).toEqual({
      opened: true,
      mode: "tauri",
      label: first.label,
      url: "http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp%2F",
    });
    expect(tauriWindow.created).toHaveLength(1);
    const existing = tauriWindow.existing.get(first.label);
    expect(existing?.unminimize).toHaveBeenCalledTimes(1);
    expect(existing?.show).toHaveBeenCalledTimes(1);
    expect(existing?.setFocus).toHaveBeenCalledTimes(1);
  });

  it("survives a simulated main-window reload by re-focusing an already-live popout without label collision", async () => {
    const label = popoutWindowLabel("terminal", "/work/app");
    const preReloadWindow: MockWindowRecord = {
      label,
      options: {},
      unminimize: vi.fn().mockResolvedValue(undefined),
      show: vi.fn().mockResolvedValue(undefined),
      setFocus: vi.fn().mockResolvedValue(undefined),
    };
    tauriWindow.existing.set(label, preReloadWindow);

    const result = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result.opened).toBe(true);
    expect(result.label).toBe(label);
    expect(tauriWindow.created).toHaveLength(0);
    expect(preReloadWindow.unminimize).toHaveBeenCalledTimes(1);
    expect(preReloadWindow.show).toHaveBeenCalledTimes(1);
    expect(preReloadWindow.setFocus).toHaveBeenCalledTimes(1);
  });

  it("falls through once to create a fresh window if a stale handle rejects during focus", async () => {
    const label = popoutWindowLabel("diff", "/work/app");
    const staleHandle: MockWindowRecord = {
      label,
      options: {},
      unminimize: vi.fn().mockResolvedValue(undefined),
      show: vi.fn().mockResolvedValue(undefined),
      setFocus: vi.fn().mockRejectedValue(new Error("window closed")),
    };
    tauriWindow.existing.set(label, staleHandle);

    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result.opened).toBe(true);
    expect(result.label).toBe(label);
    expect(staleHandle.setFocus).toHaveBeenCalledTimes(1);
    expect(tauriWindow.created).toHaveLength(1);
    expect(tauriWindow.created[0].label).toBe(label);
  });

  it("surfaces errors when both focusing an existing handle and fallback creation fail", async () => {
    const label = popoutWindowLabel("diff", "/work/app");
    tauriWindow.existing.set(label, {
      label,
      options: {},
      unminimize: vi.fn().mockResolvedValue(undefined),
      show: vi.fn().mockResolvedValue(undefined),
      setFocus: vi.fn().mockRejectedValue(new Error("focus denied")),
    });
    tauriWindow.outcome = { kind: "error", error: new Error("a window with that label already exists") };

    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result).toMatchObject({
      opened: false,
      mode: "tauri",
      label,
      reason: "a window with that label already exists",
    });
  });

  it("supports an injectable getWebviewWindow hook in PopoutWindowDeps", async () => {
    const unminimize = vi.fn().mockResolvedValue(undefined);
    const show = vi.fn().mockResolvedValue(undefined);
    const setFocus = vi.fn().mockResolvedValue(undefined);
    const getWebviewWindow = vi.fn().mockResolvedValue({ unminimize, show, setFocus });
    const createWebviewWindow = vi.fn().mockResolvedValue(undefined);

    const result = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      getWebviewWindow,
      createWebviewWindow,
    });
    expect(result.opened).toBe(true);
    expect(getWebviewWindow).toHaveBeenCalledWith(popoutWindowLabel("terminal", "/work/app"));
    expect(unminimize).toHaveBeenCalledTimes(1);
    expect(show).toHaveBeenCalledTimes(1);
    expect(setFocus).toHaveBeenCalledTimes(1);
    expect(createWebviewWindow).not.toHaveBeenCalled();
  });

  it("deduplicates concurrent in-flight opens for the same label so rapid double-clicks do not race", async () => {
    const [first, second] = await Promise.all([
      openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" }),
      openPopoutWindow("diff", "/work/app/", { tauri: true, baseHref: "http://localhost:1420/" }),
    ]);
    expect(first.opened).toBe(true);
    expect(second).toEqual(first);
    expect(tauriWindow.created).toHaveLength(1);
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
