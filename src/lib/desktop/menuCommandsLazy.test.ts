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
  const checkUpdatesFromMenu = vi.fn(async () => undefined);
  const createMenuCommands = vi.fn(() => ({ fetch: fetchCmd, activateRepo }));
  return { fetchCmd, activateRepo, checkUpdatesFromMenu, createMenuCommands };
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
});
