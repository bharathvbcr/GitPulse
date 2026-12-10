import { beforeEach, describe, expect, it, vi } from "vitest";

const toastError = vi.fn();
const diagnosticsError = vi.fn();
vi.mock("../stores/toastStore", () => ({ toastStore: { error: (m: string) => toastError(m) } }));
vi.mock("../diagnostics/diagnostics", () => ({
  diagnostics: { error: (...a: unknown[]) => diagnosticsError(...a) },
}));

import {
  createLazyMenuCommands,
  LAZY_MENU_COMMAND_NAMES,
  type LazyMenuCommands,
} from "./menuCommandsLazy";

/**
 * The commands that take arguments, with a representative argument list for each.
 * Typed from LazyMenuCommands: a command that gains a parameter must be listed
 * here (the table fails to compile without it), and a command that is listed
 * here must take exactly these arguments.
 */
type ArgTaking = {
  [
    K in keyof LazyMenuCommands as Parameters<LazyMenuCommands[K]> extends [] ? never : K
  ]: Parameters<LazyMenuCommands[K]>;
};
const ARGUMENTS: ArgTaking = { activateRepo: ["/repo/x"] };
const argsOf = (name: string): string[] =>
  (ARGUMENTS as Record<string, string[] | undefined>)[name] ?? [];

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

function fakeModule() {
  const fetchCmd = vi.fn();
  const activateRepo = vi.fn();
  const pushCmd = vi.fn();
  const createBranchCmd = vi.fn();
  const checkUpdatesFromMenu = vi.fn(async () => undefined);
  const createMenuCommands = vi.fn(() => ({
    fetch: fetchCmd,
    activateRepo,
    push: pushCmd,
    createBranch: createBranchCmd,
  }));
  return {
    fetchCmd,
    activateRepo,
    pushCmd,
    createBranchCmd,
    checkUpdatesFromMenu,
    createMenuCommands,
  };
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

  it("passes each pick its own arguments, before and after the chunk lands", async () => {
    const mod = fakeModule();
    const commands = createLazyMenuCommands(
      async () => mod as never,
      () => () => true,
    );
    commands.activateRepo("/repo/a");
    commands.activateRepo("/repo/b");
    await flush();
    commands.activateRepo("/repo/c");
    await flush();
    expect(mod.activateRepo.mock.calls).toEqual([["/repo/a"], ["/repo/b"], ["/repo/c"]]);
  });

  it("forwards the update check to the loaded module", async () => {
    const mod = fakeModule();
    createLazyMenuCommands(async () => mod as never).checkUpdates();
    await flush();
    expect(mod.checkUpdatesFromMenu).toHaveBeenCalledTimes(1);
  });

  it("surfaces a chunk that fails to load, and retries on the next pick", async () => {
    const mod = fakeModule();
    const load = vi
      .fn()
      .mockRejectedValueOnce(new Error("chunk 404"))
      .mockResolvedValue(mod as never);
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

  it("reports and retries every failed load, not only the first", async () => {
    const load = vi.fn().mockRejectedValue(new Error("chunk 404"));
    const commands = createLazyMenuCommands(load);
    for (let pick = 1; pick <= 4; pick++) {
      commands.fetch();
      await flush();
      expect(load).toHaveBeenCalledTimes(pick);
      expect(toastError).toHaveBeenCalledTimes(pick);
      expect(diagnosticsError).toHaveBeenCalledTimes(pick);
    }
    const mod = fakeModule();
    load.mockResolvedValue(mod as never);
    commands.fetch();
    await flush();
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
    expect(toastError.mock.calls[0][0]).toContain(
      "while that menu command was loading, so it did not run",
    );
    expect(toastError.mock.calls[0][0]).toContain("a quit was asked for");
  });

  it("drops a dropped update check too, instead of running it against the new context", async () => {
    const mod = fakeModule();
    createLazyMenuCommands(
      async () => mod as never,
      () => () => false,
    ).checkUpdates();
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
    const commands = createLazyMenuCommands(
      async () => mod as never,
      () => () => true,
    );
    commands.fetch();
    commands.checkUpdates();
    await flush();
    expect(mod.fetchCmd).toHaveBeenCalledTimes(1);
    expect(mod.checkUpdatesFromMenu).toHaveBeenCalledTimes(1);
    expect(toastError).not.toHaveBeenCalled();
  });

  it("builds one command set for picks made after the load settled too", async () => {
    const mod = fakeModule();
    const load = vi.fn(async () => mod as never);
    const commands = createLazyMenuCommands(load);
    commands.fetch();
    await flush();
    commands.fetch();
    commands.push();
    await flush();
    expect(load).toHaveBeenCalledTimes(1);
    expect(mod.createMenuCommands).toHaveBeenCalledTimes(1);
    expect(mod.fetchCmd).toHaveBeenCalledTimes(2);
    expect(mod.pushCmd).toHaveBeenCalledTimes(1);
  });

  it("still guards and drops an update check picked while another pick's load is in flight", async () => {
    const mod = fakeModule();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    let quitRequested = false;
    const guard = vi.fn((name: string) => {
      const quitAtPick = quitRequested;
      return () => (name === "checkUpdates" ? quitRequested === quitAtPick : true);
    });
    const commands = createLazyMenuCommands(async () => {
      await gate;
      return mod as never;
    }, guard);
    commands.fetch();
    commands.checkUpdates();
    expect(guard.mock.calls.map((call) => call[0])).toEqual(["fetch", "checkUpdates"]);
    quitRequested = true;
    release();
    await flush();
    expect(mod.fetchCmd).toHaveBeenCalledTimes(1);
    expect(mod.checkUpdatesFromMenu).not.toHaveBeenCalled();
    expect(toastError).toHaveBeenCalledTimes(1);
  });

  it("guards a pick made after the load settled as well", async () => {
    const mod = fakeModule();
    const guard = vi.fn((_name: string) => () => false);
    const commands = createLazyMenuCommands(async () => mod as never, guard);
    commands.fetch();
    await flush();
    commands.fetch();
    commands.checkUpdates();
    await flush();
    expect(guard.mock.calls.map((call) => call[0])).toEqual(["fetch", "fetch", "checkUpdates"]);
    expect(mod.fetchCmd).not.toHaveBeenCalled();
    expect(mod.checkUpdatesFromMenu).not.toHaveBeenCalled();
    expect(toastError).toHaveBeenCalledTimes(3);
  });

  it.each(["fetch", "checkUpdates"] as const)(
    "gives one toast, the load failure, when a failed load meets a moved context (%s)",
    async (name) => {
      const load = vi.fn().mockRejectedValue(new Error("chunk 404"));
      const commands = createLazyMenuCommands(load, () => () => false);
      commands[name]();
      await flush();
      expect(toastError).toHaveBeenCalledTimes(1);
      expect(toastError.mock.calls[0][0]).toContain("chunk 404");
      expect(toastError.mock.calls[0][0]).not.toContain("did not run");
    },
  );

  it("writes a command-set build failure to Diagnostics and retries on the next pick", async () => {
    const mod = fakeModule();
    mod.createMenuCommands.mockImplementationOnce(() => {
      throw new Error("boom in factory");
    });
    const commands = createLazyMenuCommands(async () => mod as never);
    commands.fetch();
    await flush();
    expect(diagnosticsError).toHaveBeenCalledTimes(1);
    expect(String(diagnosticsError.mock.calls[0][1])).toContain("boom in factory");
    commands.fetch();
    await flush();
    expect(mod.fetchCmd).toHaveBeenCalledTimes(1);
  });

  it("lets the update check share the one load: a failed load then a retry loads once per pick that needed it", async () => {
    const unhandled: unknown[] = [];
    const onUnhandled = (reason: unknown) => unhandled.push(reason);
    process.on("unhandledRejection", onUnhandled);
    try {
      const mod = fakeModule();
      // A second, unshared load would hit the rejection after the successful one.
      const load = vi
        .fn()
        .mockRejectedValueOnce(new Error("chunk 404"))
        .mockResolvedValueOnce(mod as never)
        .mockRejectedValue(new Error("second load"));
      const commands = createLazyMenuCommands(load);
      commands.fetch();
      await flush();
      commands.checkUpdates();
      await flush();
      commands.checkUpdates();
      await flush();
      expect(load).toHaveBeenCalledTimes(2);
      expect(mod.checkUpdatesFromMenu).toHaveBeenCalledTimes(2);
      expect(toastError).toHaveBeenCalledTimes(1);
      await flush();
      expect(unhandled).toEqual([]);
    } finally {
      process.off("unhandledRejection", onUnhandled);
    }
  });

  describe("every command", () => {
    function fullModule() {
      const fns = Object.fromEntries(
        LAZY_MENU_COMMAND_NAMES.filter((name) => name !== "checkUpdates").map((name) => [
          name,
          vi.fn(),
        ]),
      );
      const checkUpdatesFromMenu = vi.fn(async () => undefined);
      return { fns, checkUpdatesFromMenu, createMenuCommands: vi.fn(() => fns) };
    }
    type Picks = Record<string, (...args: string[]) => void>;
    const ran = (mod: ReturnType<typeof fullModule>): string[] => [
      ...Object.entries(mod.fns)
        .filter(([, fn]) => fn.mock.calls.length > 0)
        .map(([name]) => name),
      ...(mod.checkUpdatesFromMenu.mock.calls.length > 0 ? ["checkUpdates"] : []),
    ];

    it("lists every command once", () => {
      expect(new Set(LAZY_MENU_COMMAND_NAMES).size).toBe(LAZY_MENU_COMMAND_NAMES.length);
    });

    it("lists the update check alongside the command set", () => {
      expect(LAZY_MENU_COMMAND_NAMES).toContain("checkUpdates");
      expect(LAZY_MENU_COMMAND_NAMES.length).toBeGreaterThan(20);
    });

    it.each(LAZY_MENU_COMMAND_NAMES)(
      "%s is guarded by its own name and never runs when dropped",
      async (name) => {
        const mod = fullModule();
        const guard = vi.fn((_picked: string) => () => false);
        const commands = createLazyMenuCommands(
          async () => mod as never,
          guard,
        ) as unknown as Picks;
        commands[name](...argsOf(name));
        await flush();
        expect(guard.mock.calls.map((call) => call[0])).toEqual([name]);
        expect(ran(mod)).toEqual([]);
        expect(toastError).toHaveBeenCalledTimes(1);
        expect(toastError.mock.calls[0][0]).toContain("did not run");
      },
    );

    const timesRun = (mod: ReturnType<typeof fullModule>, name: string): number =>
      name === "checkUpdates"
        ? mod.checkUpdatesFromMenu.mock.calls.length
        : mod.fns[name].mock.calls.length;

    // The pick reads its context at the pick and is tested only once the chunk has
    // landed, exactly once, whether its load is still in flight or already settled.
    it.each(
      LAZY_MENU_COMMAND_NAMES.flatMap((name) =>
        (["in flight", "settled"] as const).map((when) => [name, when] as const),
      ),
    )(
      "%s picked while the load is %s is tested once, after the chunk lands, and dropped if a quit came first",
      async (name, when) => {
        const mod = fullModule();
        let release!: () => void;
        const gate = new Promise<void>((resolve) => (release = resolve));
        let quit = false;
        const tests: string[] = [];
        const guard = (picked: string) => {
          const quitAtPick = quit;
          return () => {
            tests.push(picked);
            return picked !== name || quit === quitAtPick;
          };
        };
        const commands = createLazyMenuCommands(async () => {
          await gate;
          return mod as never;
        }, guard) as unknown as Picks;
        const anchor = name === "fetch" ? "pull" : "fetch";
        if (when === "settled") {
          release();
          commands[anchor](...argsOf(anchor));
          await flush();
          tests.length = 0;
        } else {
          commands[anchor](...argsOf(anchor));
        }
        commands[name](...argsOf(name));
        // Neither pick has been decided: deciding at the pick would miss what happens during the load.
        expect(tests).toEqual([]);
        quit = true;
        if (when === "in flight") release();
        await flush();
        // The anchor was tested once, either now (in flight) or before the pick under test (settled).
        expect(tests).toEqual(when === "in flight" ? [anchor, name] : [name]);
        expect(ran(mod)).toEqual([anchor]);
        expect(toastError).toHaveBeenCalledTimes(1);
        expect(toastError.mock.calls[0][0]).toContain("did not run");
      },
    );

    // Each pick is judged against the context it was made in, not the first pick's.
    it.each(LAZY_MENU_COMMAND_NAMES)(
      "%s: a later pick is judged by its own context, not the first pick's",
      async (name) => {
        const mod = fullModule();
        let context = "a";
        const guard = (_picked: string) => {
          const atPick = context;
          return () => context === atPick;
        };
        const commands = createLazyMenuCommands(
          async () => mod as never,
          guard,
        ) as unknown as Picks;
        commands[name](...argsOf(name));
        await flush();
        context = "b";
        commands[name](...argsOf(name));
        await flush();
        expect(timesRun(mod, name)).toBe(2);
        expect(toastError).not.toHaveBeenCalled();
      },
    );

    it.each(LAZY_MENU_COMMAND_NAMES)(
      "%s runs exactly itself when its guard holds",
      async (name) => {
        const mod = fullModule();
        const commands = createLazyMenuCommands(
          async () => mod as never,
          () => () => true,
        ) as unknown as Picks;
        commands[name](...argsOf(name));
        await flush();
        expect(ran(mod)).toEqual([name]);
        // The pick's own arguments reach the command, unchanged.
        if (name !== "checkUpdates") expect(mod.fns[name].mock.calls).toEqual([argsOf(name)]);
        expect(toastError).not.toHaveBeenCalled();
      },
    );

    // A failed load is one toast, the load failure, however the context moved and
    // whether the pick was alone or queued behind another pick's load.
    it.each(LAZY_MENU_COMMAND_NAMES)(
      "%s: a failed load meeting a moved context gives one toast, the load failure",
      async (name) => {
        const load = vi.fn().mockRejectedValue(new Error("chunk 404"));
        const commands = createLazyMenuCommands(load, () => () => false) as unknown as Picks;
        commands[name](...argsOf(name));
        await flush();
        expect(load).toHaveBeenCalledTimes(1);
        expect(toastError).toHaveBeenCalledTimes(1);
        expect(toastError.mock.calls[0][0]).toContain("chunk 404");
        expect(toastError.mock.calls[0][0]).not.toContain("did not run");
      },
    );

    it.each(LAZY_MENU_COMMAND_NAMES)(
      "%s picked while another pick's load is in flight and fails: one toast, the load failure",
      async (name) => {
        const anchor = name === "fetch" ? "pull" : "fetch";
        let fail!: () => void;
        const gate = new Promise<void>(
          (_, reject) => (fail = () => reject(new Error("chunk 404"))),
        );
        const load = vi.fn(() => gate as never);
        const commands = createLazyMenuCommands(load, () => () => false) as unknown as Picks;
        commands[anchor](...argsOf(anchor));
        commands[name](...argsOf(name));
        fail();
        await flush();
        expect(load).toHaveBeenCalledTimes(1);
        expect(toastError).toHaveBeenCalledTimes(1);
        expect(toastError.mock.calls[0][0]).toContain("chunk 404");
        expect(toastError.mock.calls[0][0]).not.toContain("did not run");
      },
    );
  });
});
