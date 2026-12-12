import { describe, expect, it, vi } from "vitest";
import { createSessionLifecycle } from "./sessionLifecycle";
import { createSessionRegistry } from "./sessionRegistry";
import { createResizeLog } from "./resizeLog";

const flush = async () => {
  for (let i = 0; i < 30; i++) await Promise.resolve();
};

function fixture(resize: () => Promise<void> = async () => {}) {
  const log = createResizeLog({ now: () => 7 });
  const transport = {
    spawn: vi.fn(async () => ({ id: "native-r", shell: "/bin/sh", cwd: "/repo" })),
    write: vi.fn(async () => {}),
    resize: vi.fn(resize),
    kill: vi.fn(async () => {}),
    detach: vi.fn(async () => true),
  };
  const hooks = {
    state: vi.fn(),
    started: vi.fn(),
    output: vi.fn(),
    exit: vi.fn(),
    reset: vi.fn(),
    warning: vi.fn(),
  };
  let renderer = "webgl";
  const owner = createSessionLifecycle({
    key: "tab-r",
    repoPath: "/repo",
    label: "Shell",
    registry: createSessionRegistry(),
    transport,
    hooks,
    bus: {
      prepare: async () => () => {},
      pendingCount: () => 0,
      openOutput: () => ({ channel: {}, bind: () => {}, release: () => {} }),
      subscribe: () => () => {},
    },
    resizeLog: log,
    renderer: () => renderer,
  });
  return {
    owner,
    log,
    transport,
    setRenderer: (name: string) => {
      renderer = name;
    },
  };
}

describe("resizes in the log", () => {
  it("records each resize it sends with the cause, the previous size and the renderer", async () => {
    const f = fixture();
    await f.owner.start();
    f.owner.resize(30, 100, "reveal");
    await flush();
    f.setRenderer("dom");
    f.owner.resize(30, 98, "swap");
    await flush();
    const resizes = f.log.entries().filter((entry) => entry.kind === "resize");
    expect(resizes).toMatchObject([
      {
        sessionId: "native-r",
        cause: "reveal",
        from: null,
        to: { cols: 100, rows: 30 },
        renderer: "webgl",
      },
      {
        sessionId: "native-r",
        cause: "swap",
        from: { cols: 100, rows: 30 },
        to: { cols: 98, rows: 30 },
        renderer: "dom",
      },
    ]);
    expect(f.transport.resize).toHaveBeenCalledTimes(2);
    f.owner.dispose();
    await flush();
  });

  it("logs the size actually sent when requests coalesce, not each request", async () => {
    let release!: () => void;
    const f = fixture(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    await f.owner.start();
    f.owner.resize(30, 100, "observer");
    f.owner.resize(30, 101, "font");
    f.owner.resize(30, 102, "dpr");
    release();
    await flush();
    release();
    await flush();
    const sent = f.log.entries().filter((entry) => entry.kind === "resize");
    expect(sent).toHaveLength(2);
    expect(sent[1]).toMatchObject({ cause: "dpr", to: { cols: 102 } });
    f.owner.dispose();
    await flush();
  });

  it("holds a resize made before the session has an id and sends it once the start finishes", async () => {
    // Why TerminalSession's spawn does not queue the fit it makes to the grid a tab starts at:
    // the lifecycle would send the new PTY the size it began with, a SIGWINCH for a program nobody is looking at.
    const f = fixture();
    f.owner.resize(16, 190, "spawn");
    await flush();
    expect(f.transport.resize).not.toHaveBeenCalled();
    await f.owner.start();
    await flush();
    expect(f.transport.resize).toHaveBeenCalledTimes(1);
    expect(f.transport.resize).toHaveBeenCalledWith("native-r", 16, 190);
    f.owner.dispose();
    await flush();
  });

  it("names a resize that did not say why as unknown, and logs nothing for a refused size", async () => {
    const f = fixture();
    await f.owner.start();
    f.owner.resize(0, 0);
    f.owner.resize(24, 80);
    await flush();
    expect(f.log.entries().filter((entry) => entry.kind === "resize")).toMatchObject([
      { cause: "unknown", to: { cols: 80, rows: 24 } },
    ]);
    f.owner.dispose();
    await flush();
  });
});
