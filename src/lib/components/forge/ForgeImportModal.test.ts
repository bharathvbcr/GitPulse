import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import ForgeImportModal from "./ForgeImportModal.svelte";
import { parseHostPlatform } from "../../platform";
import { resetHostPlatformForTests } from "../../stores/platformStore";

afterEach(() => {
  resetHostPlatformForTests();
});

describe("ForgeImportModal", () => {
  it("renders nothing when closed", () => {
    const { body } = render(ForgeImportModal, { props: { isOpen: false } });
    expect(body).not.toContain('data-testid="forge-import-modal"');
  });

  it("renders GitLab/Bitbucket forge controls when open on forge tab", () => {
    resetHostPlatformForTests(parseHostPlatform({ os: "macos" }));
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge" },
    });
    expect(body).toContain('data-testid="forge-import-modal"');
    expect(body).toContain('aria-labelledby="forge-import-modal-title"');
    expect(body).toContain('data-testid="forge-discover-btn"');
    expect(body).toContain('data-testid="forge-load-btn"');
    expect(body).toContain("GitLab");
    expect(body).toContain("Bitbucket");
    expect(body).not.toContain('data-testid="forge-windows-token-note"');
  });

  it("renders environment-variable forge token guidance on Windows", () => {
    resetHostPlatformForTests(parseHostPlatform({ os: "windows" }));
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "forge" },
    });
    expect(body).toContain('data-testid="forge-windows-token-note"');
    expect(body).toContain("GITHUB_TOKEN");
    expect(body).toContain("GITLAB_TOKEN");
  });

  it("renders Linear/Jira tracker controls when open on trackers tab", () => {
    const { body } = render(ForgeImportModal, {
      props: { isOpen: true, initialTab: "trackers", repositoryId: "repo-1" },
    });
    expect(body).toContain('data-testid="tracker-fetch-btn"');
    expect(body).toContain('data-testid="linear-team-input"');
    expect(body).toContain("Linear");
    expect(body).toContain("Jira");
  });
});
