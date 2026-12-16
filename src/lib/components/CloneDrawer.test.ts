import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import CloneDrawer from "./CloneDrawer.svelte";
import { cloneStore } from "../stores/cloneStore";

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(() => new Promise(() => {})),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

describe("CloneDrawer", () => {
  beforeEach(() => {
    cloneStore.reset();
  });

  it("renders nothing when there are no clone jobs", () => {
    const { body } = render(CloneDrawer);
    expect(body).not.toContain('data-testid="clone-drawer"');
  });

  it("renders compact activity bar and Cancel control for an active clone", () => {
    cloneStore.startClone({
      url: "https://github.com/acme/gitpulse.git",
      targetDir: "/tmp/repos",
      options: { branch: null, depth: null, recurse_submodules: false },
    });

    const { body } = render(CloneDrawer);
    expect(body).toContain('data-testid="clone-drawer"');
    expect(body).toContain("Cloning gitpulse");
    expect(body).toContain("Starting clone…");
    expect(body).toContain("Cancel");
  });

  it("renders expanded job list with Cancel button for active clones", () => {
    cloneStore.startClone({
      url: "https://github.com/acme/waylode.git",
      targetDir: "/tmp/repos",
      options: { branch: null, depth: null, recurse_submodules: false },
    });
    cloneStore.setDrawerExpanded(true);

    const { body } = render(CloneDrawer);
    expect(body).toContain('id="clone-drawer-list"');
    expect(body).toContain('data-testid="clone-job-running"');
    expect(body).toContain("waylode");
    expect(body).toContain("/tmp/repos");
    expect(body).toContain("Cancel");
  });
});
