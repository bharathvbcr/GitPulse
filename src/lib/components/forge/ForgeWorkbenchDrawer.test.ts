import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeWorkbenchDrawer from "./ForgeWorkbenchDrawer.svelte";
import type { ForgeRepoRef } from "../../forge/client";

const BITBUCKET_REPO: ForgeRepoRef = {
  kind: "bitbucket",
  host: "bitbucket.org",
  owner: "acme",
  name: "web",
  full_path: "acme/web",
};

describe("ForgeWorkbenchDrawer", () => {
  it("renders nothing when closed", () => {
    const { body } = render(ForgeWorkbenchDrawer, {
      props: { isOpen: false, repo: BITBUCKET_REPO },
    });
    expect(body).not.toContain('data-testid="bitbucket-workbench-drawer"');
  });

  it("renders the docked Bitbucket drawer header and refresh control when open", () => {
    const { body } = render(ForgeWorkbenchDrawer, {
      props: { isOpen: true, repo: BITBUCKET_REPO },
    });
    expect(body).toContain('data-testid="bitbucket-workbench-drawer"');
    expect(body).toContain('aria-labelledby="bitbucket-drawer-title"');
    expect(body).toContain("Bitbucket Workbench");
    expect(body).toContain("acme/web");
    expect(body).toContain('data-testid="bitbucket-drawer-refresh-btn"');
    expect(body).toContain('data-testid="bitbucket-drawer-close-btn"');
  });

  it("renders an informative notice when opened without a Bitbucket repo", () => {
    const { body } = render(ForgeWorkbenchDrawer, {
      props: { isOpen: true, repo: null },
    });
    expect(body).toContain("No Bitbucket remote detected");
  });
});
