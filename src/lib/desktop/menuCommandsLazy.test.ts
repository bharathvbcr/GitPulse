import { beforeEach, describe, expect, it, vi } from "vitest";

const toastError = vi.fn();
const diagnosticsError = vi.fn();
vi.mock("../stores/toastStore", () => ({ toastStore: { error: (m: string) => toastError(m) } }));
vi.mock("../diagnostics/diagnostics", () => ({ diagnostics: { error: (...a: unknown[]) => diagnosticsError(...a) } }));

import { createLazyMenuCommands } from "./menuCommandsLazy";

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

function fakeModule() {
  const fetchCmd = vi.fn();
  const activateRepo = vi.fn();
  const pushCmd = vi.fn();
  const createBranchCmd = vi.fn();
  const checkUpdatesFromMenu = vi.fn(async () => undefined);
  const createMenuCommands = vi.fn(() => ({ fetch: fetchCmd, activateRepo, push: pushCmd, createBranch: createBranchCmd }));
  return { fetchCmd, activateRepo, pushCmd, createBranchCmd, checkUpdatesFromMenu, createMenuCommands };
}

beforeEach(() => {
  toastError.mockClear();
  diagnosticsError.mockClear();
});

describe("createLazyMenuCommands", () => {
  it("loads nothing until a command is picked, then builds exactly one command set", async () => {
    const mod = fakeModule();
    const load = vi.fn(async () => mod as never);
    const commands = createLazyMenuCommands(load);
    expect(load).not.toHaveBeenCalled();

    commands.fetch();
    commands.fetch();
    commands.activateRepo("/repo");
    await flush();

    expect(load).toHaveBeenCalledTimes(1);
    expect(mod.createMenuCommands).toHaveBeenCalledTimes(1);
    expect(mod.fetchCmd).toHaveBeenCalledTimes(2);
    expect(mod.activateRepo).toHaveBeenCalledWith("/repo");
  });

  it("forwards the update check to the loaded module", async () => {
    const mod = fakeModule();
    createLazyMenuCommands(async () => mod as never).checkUpdates();
    await flush();
    expect(mod.checkUpdatesFromMenu).toHaveBeenCalledTimes(1);
  });

  it("surfaces a chunk that fails to load, and retries on the next pick", async () => {
    const mod = fakeModule();
    const load = vi.fn().mockRejectedValueOnce(new Error("chunk 404")).mockResolvedValue(mod as never);
    const commands = createLazyMenuCommands(load);

    commands.fetch();
    await flush();
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(toastError.mock.calls[0][0]).toContain("chunk 404");
    expect(diagnosticsError).toHaveBeenCalledTimes(1);
    expect(mod.fetchCmd).not.toHaveBeenCalled();

    commands.fetch();
    await flush();
    expect(load).toHaveBeenCalledTimes(2);
    expect(mod.fetchCmd).toHaveBeenCalledTimes(1);
  });

  it("reports one failed load once, however many picks were waiting on it", async () => {
    const load = vi.fn().mockRejectedValue(new Error("chunk 404"));
    const commands = createLazyMenuCommands(load);
    commands.fetch();
    commands.pull();
    commands.checkUpdates();
    await flush();
    expect(load).toHaveBeenCalledTimes(1);
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(diagnosticsError).toHaveBeenCalledTimes(1);
  });

  it("does not call a command-set failure a missing chunk", async () => {
    const mod = fakeModule();
    mod.createMenuCommands.mockImplementation(() => {
      throw new Error("boom in factory");
    });
    createLazyMenuCommands(async () => mod as never).fetch();
    await flush();
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(toastError.mock.calls[0][0]).toContain("boom in factory");
    expect(toastError.mock.calls[0][0]).not.toContain("install is incomplete");
  });

  it("drops a pick whose workspace changed while the chunk was loading, and says so", async () => {
    const mod = fakeModule();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    let repo = "/repo/a";
    const commands = createLazyMenuCommands(
      async () => {
        await gate;
        return mod as never;
      },
      () => {
        const picked = repo;
        return () => repo === picked;
      },
    );
    commands.push();
    repo = "/repo/b";
    release();
    await flush();
    expect(mod.createMenuCommands).toHaveBeenCalledTimes(1);
    // The command that was picked is the one that must not run.
    expect(mod.pushCmd).not.toHaveBeenCalled();
    expect(mod.fetchCmd).not.toHaveBeenCalled();
    expect(toastError).toHaveBeenCalledTimes(1);
    expect(toastError.mock.calls[0][0]).toContain("while that menu command was loading, so it did not run");
    expect(toastError.mock.calls[0][0]).toContain("a quit was asked for");
  });

  it("drops a dropped update check too, instead of running it against the new context", async () => {
    const mod = fakeModule();
    createLazyMenuCommands(async () => mod as never, () => () => false).checkUpdates();
    await flush();
    expect(mod.checkUpdatesFromMenu).not.toHaveBeenCalled();
    expect(toastError).toHaveBeenCalledTimes(1);
  });

  it.each(["checkUpdates", "fetch"] as const)(
    "reads the %s pick's context at the pick and tests it only once the chunk lands",
    async (name) => {
      const mod = fakeModule();
      let release!: () => void;
      const gate = new Promise<void>((resolve) => (release = resolve));
      let quitRequested = false;
      const tests: string[] = [];
      const guard = vi.fn((picked: string) => {
        const quitAtPick = quitRequested;
        return () => {
          tests.push(picked);
          return quitRequested === quitAtPick;
        };
      });
      const commands = createLazyMenuCommands(async () => {
        await gate;
        return mod as never;
      }, guard);
      commands[name]();
      // The context is captured synchronously at the pick, before the chunk arrives...
      expect(guard.mock.calls.map((call) => call[0])).toEqual([name]);
      // ...and its test has not run yet: deciding now would miss a quit asked for during the load.
      expect(tests).toEqual([]);
      quitRequested = true;
      release();
      await flush();
      expect(tests).toEqual([name]);
      expect(mod.checkUpdatesFromMenu).not.toHaveBeenCalled();
      expect(mod.fetchCmd).not.toHaveBeenCalled();
      expect(toastError).toHaveBeenCalledTimes(1);
    },
  );

  it("hands the guard the name of the command that was picked", async () => {
    const mod = fakeModule();
    const guard = vi.fn((_name: string) => () => true);
    const commands = createLazyMenuCommands(async () => mod as never, guard);
    commands.createBranch();
    commands.fetch();
    await flush();
    expect(guard.mock.calls.map((call) => call[0])).toEqual(["createBranch", "fetch"]);
  });

  it("drops a command that starts a prompt when a prompt opened while its chunk was loading", async () => {
    const mod = fakeModule();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    let promptOpen = false;
    const startsPrompt = (name: string) => name === "createBranch";
    const commands = createLazyMenuCommands(
      async () => {
        await gate;
        return mod as never;
      },
      (name) => () => !(promptOpen && startsPrompt(name)),
    );
    commands.createBranch();
    commands.fetch();
    promptOpen = true;
    release();
    await flush();
    expect(mod.createBranchCmd).not.toHaveBeenCalled();
    expect(mod.fetchCmd).toHaveBeenCalledTimes(1);
    expect(toastError).toHaveBeenCalledTimes(1);
  });

  it("runs a pick whose context is unchanged when the chunk lands", async () => {
    const mod = fakeModule();
    const commands = createLazyMenuCommands(async () => mod as never, () => () => true);
    commands.fetch();
    commands.checkUpdates();
    await flush();
    expect(mod.fetchCmd).toHaveBeenCalledTimes(1);
    expect(mod.checkUpdatesFromMenu).toHaveBeenCalledTimes(1);
    expect(toastError).not.toHaveBeenCalled();
  });
});
