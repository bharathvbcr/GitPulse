import { beforeEach, describe, expect, it, vi } from "vitest";
import type { LiveIndexController } from "./liveIndex";
import type { AutoInitController } from "./autoInit";

const liveIndexMock = vi.hoisted(() => ({
  setScope: vi.fn(),
  onRepoChanged: vi.fn(),
  onBuildProgress: vi.fn(),
}));

const autoInitMock = vi.hoisted(() => ({
  setScope: vi.fn(),
  onToolsChanged: vi.fn(),
}));

vi.mock("./liveIndex", () => ({
  liveIndex: liveIndexMock,
}));

vi.mock("./autoInit", () => ({
  autoInit: autoInitMock,
}));

describe("codeintel backgroundFacade", () => {
  beforeEach(() => {
    vi.resetModules();
    vi.clearAllMocks();
  });

  it("lazily loads liveIndex and autoInit when called before registration", async () => {
    const { liveIndexFacade, autoInitFacade } = await import("./backgroundFacade");

    const scope = { activeKey: "/repo", retainedKeys: ["/repo"], visible: true };
    liveIndexFacade.setScope(scope);
    liveIndexFacade.onRepoChanged("/repo");
    liveIndexFacade.onBuildProgress("/repo", 1, 3);

    autoInitFacade.setScope(scope);
    autoInitFacade.onToolsChanged();

    await vi.waitFor(() => {
      expect(liveIndexMock.setScope).toHaveBeenCalledWith(scope);
      expect(liveIndexMock.onRepoChanged).toHaveBeenCalledWith("/repo");
      expect(liveIndexMock.onBuildProgress).toHaveBeenCalledWith("/repo", 1, 3);
      expect(autoInitMock.setScope).toHaveBeenCalledWith(scope);
      expect(autoInitMock.onToolsChanged).toHaveBeenCalledTimes(1);
    });
  });

  it("dispatches synchronously once controllers are registered", async () => {
    const { liveIndexFacade, autoInitFacade, registerLiveIndex, registerAutoInit } =
      await import("./backgroundFacade");

    const customLive = {
      setScope: vi.fn(),
      onRepoChanged: vi.fn(),
      onBuildProgress: vi.fn(),
    } as unknown as LiveIndexController;
    const customAuto = {
      setScope: vi.fn(),
      onToolsChanged: vi.fn(),
    } as unknown as AutoInitController;

    registerLiveIndex(customLive);
    registerAutoInit(customAuto);

    const scope = { activeKey: "/a", retainedKeys: ["/a"], visible: true };
    liveIndexFacade.setScope(scope);
    liveIndexFacade.onRepoChanged("/a");
    liveIndexFacade.onBuildProgress("/a", 2, 4);
    autoInitFacade.setScope(scope);
    autoInitFacade.onToolsChanged();

    expect(customLive.setScope).toHaveBeenCalledWith(scope);
    expect(customLive.onRepoChanged).toHaveBeenCalledWith("/a");
    expect(customLive.onBuildProgress).toHaveBeenCalledWith("/a", 2, 4);
    expect(customAuto.setScope).toHaveBeenCalledWith(scope);
    expect(customAuto.onToolsChanged).toHaveBeenCalledTimes(1);
  });
});
